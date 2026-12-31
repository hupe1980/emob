//! A station moves from P-256 to P-384 over OCPP, and only for itself.
//!
//! The real `csmsd` (`daemon::run`) signs with a CA made for the run; the
//! station is `ocpp-kit`'s own, with its own TLS client and renewal.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use csmsd::certificates::{P256, P384, StationCa};
use csmsd::daemon::{Options, Running, run};
use emob_service::estate::{self, Csms, Env, Ocpp, SecurityProfile, StationCaFiles};
use emob_service::{Identity, Shutdown};
use ocpp_kit::engine::{Backoff, IncomingRequest};
use ocpp_kit::rpc::CallError;
use ocpp_kit::transport::{
    BoxFuture, ClientTls, Ctx, Handle, Handler, SecurityProfile as Wire, Station,
};
use ocpp_kit::{RawValue, Version, v1_6, v2_1};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384, SignatureAlgorithm,
};

const STATION: &str = "CP-1";

static ESTATE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    emob_service::idp::shared().in_estate(include_str!("../../../deploy/estate.example.toml"))
});

fn named(name: &str) -> CertificateParams {
    let mut params = CertificateParams::default();
    params.distinguished_name = rcgen::DistinguishedName::new();
    params
        .distinguished_name
        .push(DnType::OrganizationName, "Test CSO");
    params.distinguished_name.push(DnType::CommonName, name);
    params
}

fn authority(name: &str) -> CertificateParams {
    let mut params = named(name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign];
    params
}

/// A root, the station CA below it, a server certificate and a P-256
/// certificate for the station, as files.
struct Pki {
    dir: PathBuf,
}

impl Pki {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "emob-067-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let key =
            |algorithm: &'static SignatureAlgorithm| KeyPair::generate_for(algorithm).unwrap();
        let write = |name: &str, certificate: &str, key: &KeyPair| {
            std::fs::write(dir.join(format!("{name}.pem")), certificate).unwrap();
            std::fs::write(dir.join(format!("{name}.key")), key.serialize_pem()).unwrap();
        };
        let (root, root_key) = (authority("root"), key(&PKCS_ECDSA_P384_SHA384));
        write(
            "root",
            &root.self_signed(&root_key).unwrap().pem(),
            &root_key,
        );
        let issuer = Issuer::from_params(&root, &root_key);

        let ca_key = key(&PKCS_ECDSA_P384_SHA384);
        let ca = authority("station CA").signed_by(&ca_key, &issuer).unwrap();
        write("ca", &ca.pem(), &ca_key);

        let mut server = named("csms");
        server.subject_alt_names = vec![rcgen::SanType::IpAddress([127, 0, 0, 1].into())];
        let server_key = key(&PKCS_ECDSA_P384_SHA384);
        let server = server.signed_by(&server_key, &issuer).unwrap();
        write("server", &server.pem(), &server_key);

        let old_key = key(&PKCS_ECDSA_P256_SHA256);
        let old = named(STATION).signed_by(&old_key, &issuer).unwrap();
        write("old", &old.pem(), &old_key);
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    fn text(&self, name: &str) -> String {
        std::fs::read_to_string(self.path(name)).unwrap()
    }

    fn csms(&self) -> Csms {
        Csms {
            tls_cert: Some(self.path("server.pem")),
            tls_key: Some(self.path("server.key")),
            client_ca: Some(self.path("root.pem")),
            station_ca: Some(StationCaFiles {
                cert: self.path("ca.pem"),
                key: self.path("ca.key"),
                days: 365,
            }),
            ..Csms::default()
        }
    }
}

fn env() -> Env {
    let values: BTreeMap<&str, String> = [
        (
            "EMOB_WEBHOOK_SECRET",
            "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw".to_owned(),
        ),
        ("EMOB_SERVICE_TOKEN", "service-token".to_owned()),
        (
            "SITED_BETRIEBSHOF_TOKEN",
            "the-betriebshof-token".to_owned(),
        ),
        ("CSMSD_DATA_KEY", emob_service::vault::DataKey::generate()),
        (
            "CSMSD_SIGNING_KEY",
            emob_service::head::SigningKey::generate(),
        ),
    ]
    .into_iter()
    .collect();
    Arc::new(move |name| values.get(name).cloned())
}

async fn start(pki: &Pki, ocpp: Ocpp) -> Running {
    let mut estate: csmsd::estate::Estate = estate::from_str(&ESTATE).unwrap();
    estate.csms = pki.csms();
    estate.stations[0].security_profile = SecurityProfile::TlsClientCertificate;
    estate.stations[0].password_hash = None;
    estate.stations[0].ocpp = ocpp;
    run(Options {
        ocpp: "127.0.0.1:0".parse().unwrap(),
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: pki.path("csmsd"),
        estate,
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("csmsd", "test"),
        clock: emob_service::system_clock(),
    })
    .await
    .expect("csmsd starts")
}

/// A station that asks for a new certificate when told to, and changes to it.
struct Renewing {
    tls: ClientTls,
    root: String,
    key: Mutex<Option<KeyPair>>,
}

impl Renewing {
    fn request(&self, name: &str) -> String {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384).unwrap();
        let csr = named(name).serialize_request(&key).unwrap();
        *self.key.lock().unwrap() = Some(key);
        csr.pem().unwrap()
    }

    fn adopt(&self, chain: &str) -> bool {
        let Some(key) = self.key.lock().unwrap().take() else {
            return false;
        };
        let next = self
            .tls
            .verify_station_certificate(chain.as_bytes(), self.root.as_bytes())
            .and_then(|()| {
                ClientTls::builder()
                    .root_pem(self.root.as_bytes())?
                    .client_certificate_pem(chain.as_bytes(), key.serialize_pem().as_bytes())?
                    .build()
            });
        next.map(|next| self.tls.renew(&next)).is_ok()
    }
}

struct Shared(Arc<Renewing>);

impl Handler for Shared {
    fn on_request(
        &self,
        ctx: Ctx,
        request: IncomingRequest,
    ) -> BoxFuture<'_, Result<Box<RawValue>, CallError>> {
        Box::pin(async move {
            if ctx.version() == Version::V1_6 {
                return match ctx.decode::<v1_6::CsmsRequest>(&request)? {
                    v1_6::CsmsRequest::ExtendedTriggerMessage(_) => {
                        let (handle, csr) = (ctx.handle(), self.0.request(STATION));
                        tokio::spawn(async move {
                            handle.call(v1_6::SignCertificateRequest::new(csr)).await
                        });
                        ctx.reply(&v1_6::ExtendedTriggerMessageResponse::new(
                            v1_6::TriggerMessageStatus::Accepted,
                        ))
                    }
                    v1_6::CsmsRequest::CertificateSigned(signed) => {
                        ctx.reply(&v1_6::CertificateSignedResponse::new(
                            if self.0.adopt(&signed.certificate_chain) {
                                v1_6::CertificateSignedStatus::Accepted
                            } else {
                                v1_6::CertificateSignedStatus::Rejected
                            },
                        ))
                    }
                    other => Err(CallError::not_supported(other.action().as_str())),
                };
            }
            match ctx.decode::<v2_1::CsmsRequest>(&request)? {
                v2_1::CsmsRequest::TriggerMessage(asked)
                    if asked.requested_message
                        == v2_1::MessageTrigger::SignChargingStationCertificate =>
                {
                    let (handle, csr) = (ctx.handle(), self.0.request(STATION));
                    tokio::spawn(async move {
                        handle.call(v2_1::SignCertificateRequest::new(csr)).await
                    });
                    ctx.reply(&v2_1::TriggerMessageResponse::new(
                        v2_1::TriggerMessageStatus::Accepted,
                    ))
                }
                v2_1::CsmsRequest::CertificateSigned(signed) => {
                    ctx.reply(&v2_1::CertificateSignedResponse::new(
                        if self.0.adopt(&signed.certificate_chain) {
                            v2_1::CertificateSignedStatus::Accepted
                        } else {
                            v2_1::CertificateSignedStatus::Rejected
                        },
                    ))
                }
                other => Err(CallError::not_supported(other.action().as_str())),
            }
        })
    }
}

fn station(running: &Running, pki: &Pki, version: Version) -> (Handle, Arc<Renewing>) {
    let tls = ClientTls::builder()
        .root_pem(pki.text("root.pem").as_bytes())
        .unwrap()
        .client_certificate(pki.path("old.pem"), pki.path("old.key"))
        .unwrap()
        .build()
        .unwrap();
    let side = Arc::new(Renewing {
        tls: tls.clone(),
        root: pki.text("root.pem"),
        key: Mutex::new(None),
    });
    let handle = Station::builder()
        .identity(STATION)
        .unwrap()
        .url(format!("wss://127.0.0.1:{}/ocpp", running.ocpp.port()))
        .versions([version])
        .security_profile(Wire::TlsClientCertificate)
        .tls(tls)
        .backoff(Backoff::immediate())
        .handler(Shared(Arc::clone(&side)))
        .build()
        .unwrap()
        .spawn()
        .unwrap();
    (handle, side)
}

async fn boot(handle: &Handle, version: Version) {
    let boot = async {
        handle.wait_connected().await.unwrap();
        if version == Version::V1_6 {
            handle
                .call(v1_6::BootNotificationRequest::new("Model-1", "ACME"))
                .await
                .map(drop)
        } else {
            handle
                .call(v2_1::BootNotificationRequest::new(
                    v2_1::ChargingStation::new("Model-1", "ACME"),
                    v2_1::BootReason::PowerUp,
                ))
                .await
                .map(drop)
        }
    };
    tokio::time::timeout(Duration::from_secs(10), boot)
        .await
        .expect("the station boots")
        .unwrap();
}

/// What csmsd serves staff at `path`, or answers a write there.
async fn asked(running: &Running, path: &str, write: bool) -> (u16, serde_json::Value) {
    let url = format!("http://{}{path}", running.http);
    let http = reqwest::Client::new();
    let request = if write { http.post(url) } else { http.get(url) };
    let answer = request
        .bearer_auth(emob_service::idp::bearer("leitstelle", &["read", "write"]))
        .send()
        .await
        .unwrap();
    let status = answer.status().as_u16();
    let body = answer.bytes().await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or_default())
}

async fn presents(running: &Running, curve: &str) -> serde_json::Value {
    for _ in 0..200 {
        let (_, page) = asked(running, "/v1/csmsd/stations/CP-1", false).await;
        if page["certificate"]["key"] == curve {
            return page["certificate"].clone();
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the station never presented a {curve} certificate");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_station_moves_from_p256_to_p384_and_stays_connected() {
    for (ocpp, version) in [(Ocpp::V1_6, Version::V1_6), (Ocpp::V2_1, Version::V2_1)] {
        let pki = Pki::new();
        let running = start(&pki, ocpp).await;
        let (handle, _side) = station(&running, &pki, version);
        boot(&handle, version).await;
        presents(&running, P256).await;

        // The desk finds it by its curve, and counts it.
        let (_, found) = asked(&running, "/v1/csmsd/stations?q=p-256", false).await;
        assert_eq!(found["total"], 1, "{found}");
        let (_, today) = asked(&running, "/v1/csmsd/today", false).await;
        assert_eq!(today["certificates"]["p256"], 1);
        assert_eq!(today["certificates"]["expiring"]["total"], 0);

        let (status, _) = asked(&running, "/v1/csmsd/stations/CP-1/certificate", true).await;
        assert_eq!(status, 204);
        let now = presents(&running, P384).await;
        assert_eq!(now["signed_unused"], serde_json::Value::Null);

        // It still talks, on the new certificate, and without another boot.
        tokio::time::timeout(Duration::from_secs(10), async {
            if version == Version::V1_6 {
                handle.call(v1_6::HeartbeatRequest::new()).await.map(drop)
            } else {
                handle.call(v2_1::HeartbeatRequest::new()).await.map(drop)
            }
        })
        .await
        .expect("an answer")
        .unwrap();
        let (_, today) = asked(&running, "/v1/csmsd/today", false).await;
        assert_eq!(today["certificates"]["p256"], 0);
        running.kill().await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn sr_478_a_request_for_another_station_is_refused_and_recorded() {
    let pki = Pki::new();
    let running = start(&pki, Ocpp::V2_1).await;
    let (handle, side) = station(&running, &pki, Version::V2_1);
    boot(&handle, Version::V2_1).await;
    let answer = handle
        .call(v2_1::SignCertificateRequest::new(side.request("CP-2")))
        .await
        .unwrap();
    assert_eq!(answer.status, v2_1::GenericStatus::Rejected);
    let (_, page) = asked(&running, "/v1/csmsd/stations/CP-1", false).await;
    assert!(
        page["reports"].to_string().contains("another station"),
        "{page}"
    );

    // Ten a day, then no more.
    for asked in 0..=csmsd::certificates::PER_DAY {
        let answer = handle
            .call(v2_1::SignCertificateRequest::new(side.request(STATION)))
            .await
            .unwrap();
        let expected = if asked < csmsd::certificates::PER_DAY {
            v2_1::GenericStatus::Accepted
        } else {
            v2_1::GenericStatus::Rejected
        };
        assert_eq!(answer.status, expected, "request {asked}");
    }
    running.kill().await;
}

#[test]
fn the_station_ca_signs_what_the_listener_admits_or_csmsd_does_not_start() {
    let pki = Pki::new();
    let now = time::OffsetDateTime::now_utc();
    let ca = StationCa::from_estate(&pki.csms(), now).unwrap().unwrap();
    assert!(!format!("{ca:?}").contains("PRIVATE"), "SR-479");

    let csr = |algorithm: &'static SignatureAlgorithm, name: &str| {
        let key = KeyPair::generate_for(algorithm).unwrap();
        named(name).serialize_request(&key).unwrap().pem().unwrap()
    };
    let old = csr(&PKCS_ECDSA_P256_SHA256, STATION);
    let signed = ca.sign(STATION, None, &old, now).unwrap();
    assert_eq!(signed.certificate.key, P256);
    assert_eq!(
        signed.certificate.expires.date(),
        (now + time::Duration::days(365)).date()
    );
    // By the serial number it booted with, and the certificate names the identity.
    let by_serial = csr(&PKCS_ECDSA_P384_SHA384, "SN-42");
    let signed = ca.sign(STATION, Some("SN-42"), &by_serial, now).unwrap();
    let der = {
        use rustls::pki_types::pem::PemObject as _;
        rustls::pki_types::CertificateDer::from_pem_slice(signed.chain.as_bytes()).unwrap()
    };
    let (name, read) = csmsd::certificates::read(&der).unwrap();
    assert_eq!((name.as_str(), &read), (STATION, &signed.certificate));
    assert!(ca.sign(STATION, None, &by_serial, now).is_err());
    assert!(ca.sign(STATION, None, "no request", now).is_err());

    let mut strict = pki.csms();
    strict.p384_only = true;
    let ca = StationCa::from_estate(&strict, now).unwrap().unwrap();
    assert!(
        ca.sign(STATION, None, &old, now)
            .unwrap_err()
            .contains("p384_only")
    );

    let refused = |change: fn(&mut Csms, &Path)| {
        let mut csms = pki.csms();
        change(&mut csms, &pki.dir);
        StationCa::from_estate(&csms, now).unwrap_err().to_string()
    };
    assert!(refused(|csms, _| csms.client_ca = None).contains("client_ca"));
    assert!(
        refused(|csms, dir| csms.station_ca.as_mut().unwrap().key = dir.join("root.key"))
            .contains("not the key")
    );
    assert!(
        refused(|csms, dir| {
            let ca = csms.station_ca.as_mut().unwrap();
            (ca.cert, ca.key) = (dir.join("server.pem"), dir.join("server.key"));
        })
        .contains("does not admit"),
        "a certificate that is no CA"
    );
    assert!(refused(|csms, _| csms.station_ca.as_mut().unwrap().days = 30).contains("30"));
}
