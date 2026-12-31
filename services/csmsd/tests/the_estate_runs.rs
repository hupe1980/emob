//! The estate runs: one session, from a station's socket to the month's invoice and the
//! partner's platform, through the real daemons.
//!
//! `empd`, `billd`, `roamd` and `csmsd` are started in-process on loopback by their own
//! `daemon::run`, each with a journal file in a scratch directory and the demo estate
//! (`deploy/estate.example.toml`) pointed at the ports they got. The station is `ocpp-kit`'s
//! `MockStation`, the partner `ocpi-kit`'s `MockPeer`, the meter `emob-sim`'s first virtual
//! meter, whose public key the demo estate lists.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use csmsd::{DeliveryState, Event, Outcome, Status, Target};
use emob_core::Energy;
use emob_service::estate::{self, Env};
use emob_service::journal::Journal as _;
use emob_service::{Identity, Shutdown};
use emob_sim::{Fault, Rng, SessionPlan, VirtualStation};
use ocpi_kit::client::{ClientConfig, OcpiClient};
use ocpi_kit::server::{InMemoryTokenStore, OcpiRouter};
use ocpi_kit::testkit::MockPeer;
use ocpi_kit::transport::CredentialsToken;
use ocpi_kit::types::{CiString, OcpiString, PartyRef, Url as KitUrl};
use ocpp_kit::testkit::MockStation;
use ocpp_kit::types::DateTime;
use ocpp_kit::v1_6;
use rust_decimal::Decimal;

static DEMO: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    emob_service::idp::shared().in_estate(include_str!("../../../deploy/estate.example.toml"))
});
const GOOD_CARD: &str = "04A1B2C3D4E5F6";
const BLOCKED_CARD: &str = "04DEADBEEF0001";
/// A second driver on the same contract.
const OTHER_CARD: &str = "04C0FFEE000002";
fn operator() -> &'static str {
    emob_service::idp::bearer("leitstelle", &["read", "write"])
}
fn reader() -> &'static str {
    emob_service::idp::bearer("leser", &["read"])
}
const SUBSCRIBER_KEY: &str = "whsec_c3Vic2NyaWJlci1rZXktZm9yLXRoZS10ZXN0";
const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
/// The bootstrap token the demo estate hands the partner out of band.
const TOKEN_A: &str = "token-a-for-de-msp";
/// The token the partner's platform issues to this node.
const TOKEN_B: &str = "token-b-from-the-partner";

// ── the estate ──────────────────────────────────────────────────────────────

fn env() -> Env {
    let mut values: BTreeMap<&str, String> = [
        ("EMOB_WEBHOOK_SECRET", SECRET),
        ("WAREHOUSE_SIGNING_KEY", SUBSCRIBER_KEY),
        ("EMOB_SERVICE_TOKEN", "service-token"),
        ("SITED_BETRIEBSHOF_TOKEN", "the-betriebshof-token"),
        (
            "EMPD_DATA_KEY",
            "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
        ),
        (
            "ROAMD_DATA_KEY",
            "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=",
        ),
        (
            "CSMSD_DATA_KEY",
            "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=",
        ),
        (
            "BILLD_DATA_KEY",
            "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=",
        ),
        (
            "EMOB_KONTO_SIGNING_SECRET",
            "whsec_a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ==",
        ),
        ("EMOB_KONTO_PRODUCER_TOKEN", "konto-producer-token-0001"),
        ("EMOB_PARTNER_DE_MSP_TOKEN_A", TOKEN_A),
    ]
    .into_iter()
    .map(|(name, value)| (name, value.to_owned()))
    .collect();
    // Each daemon signs its journal's head, under one key for the
    // whole test binary, so a daemon restarted over its journal opens it.
    static SIGNING: std::sync::OnceLock<[(&str, String); 4]> = std::sync::OnceLock::new();
    let signing = SIGNING.get_or_init(|| {
        [
            "CSMSD_SIGNING_KEY",
            "BILLD_SIGNING_KEY",
            "ROAMD_SIGNING_KEY",
            "EMPD_SIGNING_KEY",
        ]
        .map(|name| (name, emob_service::head::SigningKey::generate()))
    });
    values.extend(signing.iter().cloned());
    Arc::new(move |name| values.get(name).cloned())
}

/// A port for a daemon to bind: below the range the system hands out itself, so
/// no other listener or connection is given it before the daemon has it.
fn free_port() -> SocketAddr {
    use std::sync::atomic::{AtomicU16, Ordering};
    static TAKEN: AtomicU16 = AtomicU16::new(0);
    // Each test process starts a hundred ports from the next.
    let first = u16::try_from(std::process::id() % 100 * 100).unwrap();
    loop {
        let port = 20_000 + (first + TAKEN.fetch_add(1, Ordering::Relaxed)) % 12_000;
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            return listener.local_addr().unwrap();
        }
    }
}

/// Where the four daemons listen, and where they keep their journals.
#[derive(Clone)]
struct Estate {
    dir: PathBuf,
    empd: SocketAddr,
    billd: SocketAddr,
    roamd: SocketAddr,
    csmsd_http: SocketAddr,
    /// The demo estate, pointed at these ports, retrying every second.
    text: String,
}

impl Estate {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "emob-estate-{name}-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        let (empd, billd, roamd) = (free_port(), free_port(), free_port());
        let text = DEMO
            .replace("http://127.0.0.1:9584", &format!("http://{billd}"))
            .replace("http://127.0.0.1:9585", &format!("http://{empd}"))
            .replace("http://127.0.0.1:9583", &format!("http://{roamd}"))
            .replace("retry_secs = 5", "retry_secs = 1")
            // `MockStation` speaks profile 1 over `ws://` with the demo
            // password, so this run is loopback without TLS; the TLS path is
            // `a_station_proves_who_it_is.rs`'s.
            .replace("security_profile = 2", "security_profile = 1")
            .replace(r#"tls_cert = "../target/dev-tls/server.pem""#, "")
            .replace(r#"tls_key = "../target/dev-tls/server.key""#, "")
            .replace(r#"client_ca = "../target/dev-tls/ca.pem""#, "");
        Self {
            dir,
            empd,
            billd,
            roamd,
            csmsd_http: free_port(),
            text,
        }
    }

    fn sections<T: serde::de::DeserializeOwned>(&self) -> T {
        estate::from_str(&self.text).expect("the demo estate is one every daemon runs on")
    }

    async fn empd(&self) -> empd::daemon::Running {
        self.empd_clocked(emob_service::system_clock()).await
    }

    async fn empd_clocked(&self, clock: emob_service::Clock) -> empd::daemon::Running {
        empd::daemon::run_with_clock(
            empd::daemon::Options {
                http: self.empd,
                ops: "127.0.0.1:0".parse().unwrap(),
                journal: self.dir.join("journals/empd"),
                custody: self.dir.join("custody"),
                estate: self.sections(),
                env: env(),
                shutdown: Shutdown::new(),
                identity: Identity::new("empd", "test"),
            },
            clock,
        )
        .await
        .expect("empd starts")
    }

    async fn billd(&self) -> billd::daemon::Running {
        billd::daemon::run(billd::daemon::Options {
            http: self.billd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: self.dir.join("journals/billd"),
            estate: self.sections(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("billd", "test"),
        })
        .await
        .expect("billd starts")
    }

    async fn roamd(&self) -> roamd::daemon::Running {
        roamd::daemon::run(roamd::daemon::Options {
            http: self.roamd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: self.dir.join("journals/roamd"),
            estate: self.sections(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("roamd", "test"),
        })
        .await
        .expect("roamd starts")
    }

    async fn csmsd_with(&self, estate: csmsd::estate::Estate) -> csmsd::daemon::Running {
        self.csmsd_clocked(estate, emob_service::system_clock())
            .await
    }

    async fn csmsd_clocked(
        &self,
        estate: csmsd::estate::Estate,
        clock: emob_service::Clock,
    ) -> csmsd::daemon::Running {
        csmsd::daemon::run(csmsd::daemon::Options {
            ocpp: "127.0.0.1:0".parse().unwrap(),
            http: self.csmsd_http,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: self.dir.join("journals/csmsd"),
            estate,
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("csmsd", "test"),
            clock,
        })
        .await
        .expect("csmsd starts")
    }

    async fn csmsd(&self) -> csmsd::daemon::Running {
        self.csmsd_with(self.sections()).await
    }
}

// ── the station ─────────────────────────────────────────────────────────────

/// The demo estate's meter: `emob-sim`'s first virtual station.
fn meter() -> VirtualStation {
    VirtualStation::new(1, &mut Rng::stream(2026, "estate"))
}

fn plan() -> SessionPlan {
    let started_at = time::macros::datetime!(2026-11-03 10:00 +1);
    SessionPlan {
        started_at,
        ended_at: started_at + time::Duration::minutes(30),
        energy: Energy::from_kwh(Decimal::from_str_exact("11.250").unwrap()).unwrap(),
        clock_aligned: false,
        connected_before_charging: time::Duration::seconds(20),
    }
}

fn at(instant: time::OffsetDateTime) -> DateTime {
    DateTime::parse(
        &instant
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap(),
    )
    .unwrap()
}

/// A signed record as 1.6 carries it: a `SignedMeterValue` document in the
/// sampled value's `value` `[OCA SMV §3.1]`.
fn sampled(record: &str, context: v1_6::ReadingContext) -> v1_6::SampledValue {
    let document = serde_json::json!({
        "signedMeterData": record,
        "signingMethod": "",
        "encodingMethod": "OCMF",
    });
    v1_6::SampledValue::new(document.to_string())
        .with_format(v1_6::ValueFormat::SignedData)
        .with_context(context)
        .with_measurand(v1_6::Measurand::EnergyActiveImportRegister)
}

/// A station that has booted, against `csmsd`'s OCPP socket.
async fn station(ocpp: SocketAddr) -> MockStation {
    let station = MockStation::builder("CP-1")
        .versions([ocpp_kit::Version::V1_6])
        .connect(&format!("ws://{ocpp}/ocpp"))
        .expect("a station");
    station
        .boot(ocpp_kit::Version::V1_6)
        .await
        .expect("the CSMS answers a boot");
    station
}

/// Authorise, start, send the signed begin, stop with the signed end — the
/// shape `[OCA SMV §3.1]` describes. Returns the start's answer.
async fn charge(
    station: &MockStation,
    card: &str,
    faults: &[Fault],
) -> v1_6::StartTransactionResponse {
    let plan = plan();
    let session = meter().charge(&plan, faults);
    let handle = station.handle();
    let authorized = handle
        .call(v1_6::AuthorizeRequest::new(card))
        .await
        .expect("the CSMS answers Authorize");
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            card.to_owned(),
            0,
            at(plan.started_at),
        ))
        .await
        .expect("the CSMS answers a start");
    assert_eq!(
        authorized.id_tag_info.status, started.id_tag_info.status,
        "the start is asked about too, and gets the same answer"
    );
    if started.id_tag_info.status != v1_6::AuthorizationStatus::Accepted {
        return started;
    }
    let (first, rest) = session.records.split_first().expect("a begin record");
    let (last, middle) = rest.split_last().expect("an end record");
    let mut values = vec![v1_6::MeterValue::new(
        at(plan.started_at),
        vec![sampled(first, v1_6::ReadingContext::TransactionBegin)],
    )];
    values.extend(middle.iter().map(|record| {
        v1_6::MeterValue::new(
            at(plan.started_at),
            vec![sampled(record, v1_6::ReadingContext::SamplePeriodic)],
        )
    }));
    handle
        .call(v1_6::MeterValuesRequest::new(1, values).with_transaction_id(started.transaction_id))
        .await
        .expect("the CSMS answers MeterValues");
    handle
        .call(
            v1_6::StopTransactionRequest::new(0, at(plan.ended_at), started.transaction_id)
                .with_reason(v1_6::Reason::Local)
                .with_transaction_data(vec![v1_6::MeterValue::new(
                    at(plan.ended_at),
                    vec![sampled(last, v1_6::ReadingContext::TransactionEnd)],
                )]),
        )
        .await
        .expect("the CSMS answers a stop");
    started
}

// ── the partner ─────────────────────────────────────────────────────────────

/// `ocpi-kit`'s `MockPeer`, standing in for the eMSP `DE*MSP`'s platform.
async fn partner() -> (MockPeer, SocketAddr) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = KitUrl::new_lenient(format!("http://{addr}/ocpi"));
    let peer = MockPeer::new(
        base.clone(),
        PartyRef::new("DE", "MSP").unwrap(),
        ocpi_kit::v2_3_0::types::Role::Emsp,
    );
    // The token this platform issues to the operator's node, speaking for the
    // operator's party — what its ownership check holds a push to.
    let tokens = Arc::new(InMemoryTokenStore::new());
    tokens.insert(
        CredentialsToken::new(TOKEN_B).unwrap(),
        ocpi_kit::testkit::registered_peer(
            "DE*ABC",
            vec![ocpi_kit::v2_3_0::credentials::PartyRole::new(
                PartyRef::new("DE", "ABC").unwrap(),
                ocpi_kit::v2_3_0::types::Role::Cpo,
            )],
        ),
    );
    let app = axum::Router::new().nest("/ocpi", peer.mount(OcpiRouter::new(base, tokens)).build());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (peer, addr)
}

/// The partner registers with `roamd` using the `Token A` from the estate.
async fn register(roamd: SocketAddr, partner: SocketAddr) {
    let client = OcpiClient::with_config(ClientConfig::for_testing()).unwrap();
    let theirs = ocpi_kit::v2_3_0::credentials::Credentials::builder()
        .token(OcpiString::<64>::new(TOKEN_B).unwrap())
        .url(KitUrl::new_lenient(format!(
            "http://{partner}/ocpi/versions"
        )))
        .roles(vec![
            ocpi_kit::v2_3_0::credentials::CredentialsRole::builder()
                .role(ocpi_kit::v2_3_0::types::Role::Emsp)
                .business_details(
                    ocpi_kit::v2_3_0::locations::BusinessDetails::builder()
                        .name("MSP Mobility GmbH")
                        .build(),
                )
                .party_id(CiString::new("MSP").unwrap())
                .country_code(CiString::new("DE").unwrap())
                .build(),
        ])
        .build();
    ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{roamd}/ocpi/versions")),
        CredentialsToken::new(TOKEN_A).unwrap(),
    )
    .discover(client.transport())
    .await
    .expect("roamd publishes its versions to a Token A")
    .select_best(client.transport())
    .await
    .expect("and the details")
    .register(client.transport(), &theirs)
    .await
    .expect("the handshake completes");
}

// ── waiting, and looking ────────────────────────────────────────────────────

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while !done() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn received(billd: &billd::daemon::Running) -> Vec<billd::Received> {
    billd
        .books
        .lock()
        .unwrap()
        .state()
        .received()
        .cloned()
        .collect()
}

fn consignments(roamd: &roamd::daemon::Running) -> Vec<roamd::Consignment> {
    roamd
        .node
        .lock()
        .unwrap()
        .state()
        .consignments()
        .cloned()
        .collect()
}

/// The records owed: the outbox without the live updates.
fn outbox(csmsd: &csmsd::daemon::Running) -> Vec<(Target, DeliveryState)> {
    csmsd.csmsd.with_state(|state| {
        state
            .outbox
            .values()
            .filter(|(delivery, _)| !delivery.is_transient())
            .map(|(delivery, state)| (delivery.to.clone(), state.clone()))
            .collect()
    })
}

fn delivered(csmsd: &csmsd::daemon::Running, to: Target) -> bool {
    outbox(csmsd)
        .iter()
        .any(|(target, state)| *target == to && matches!(state, DeliveryState::Delivered { .. }))
}

fn kwh(text: &str) -> Decimal {
    Decimal::from_str_exact(text.trim_matches('"'))
        .unwrap()
        .normalize()
}

async fn get(url: &str, token: Option<&str>) -> (u16, String) {
    let mut request = reqwest::Client::new().get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
}

// ── the story ───────────────────────────────────────────────────────────────

// OCA TC_004_1_CSMS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_becomes_an_invoice_line_and_a_consignment_with_the_same_energy() {
    // The whole story, in well under thirty seconds.
    tokio::time::timeout(Duration::from_secs(30), async {
        let estate = Estate::new("story");
        let (peer, peer_addr) = partner().await;
        let empd = estate.empd().await;
        let billd = estate.billd().await;
        let roamd = estate.roamd().await;
        register(estate.roamd, peer_addr).await;
        let csmsd = estate.csmsd().await;
        assert!(
            csmsd.readiness.is_ready(),
            "{:?}",
            csmsd.readiness.blockers()
        );

        let station = station(csmsd.ocpp).await;
        let started = charge(&station, GOOD_CARD, &[]).await;
        assert_eq!(
            started.id_tag_info.status,
            v1_6::AuthorizationStatus::Accepted
        );

        until("both deliveries", || {
            delivered(&csmsd, Target::Billd) && delivered(&csmsd, Target::Roamd)
        })
        .await;
        until("the partner's platform to hold the record", || {
            peer.cdrs.len() == 1
        })
        .await;
        until("roamd to record the partner's answer", || {
            consignments(&roamd)
                .iter()
                .all(|consignment| consignment.delivery.is_accepted())
        })
        .await;

        // One record in csmsd, received once by each.
        let cdr = csmsd
            .csmsd
            .with_cdrs(|ledger| ledger.iter().next().cloned())
            .expect("the session settled");
        let in_billd = received(&billd);
        let in_roamd = consignments(&roamd);
        assert_eq!(in_billd.len(), 1, "exactly once in billd");
        assert_eq!(in_roamd.len(), 1, "exactly once in roamd");
        assert_eq!(
            in_billd[0].cdr, cdr,
            "billd holds the record csmsd built, whole"
        );
        assert_eq!(in_roamd[0].key, cdr.key);
        assert_eq!(
            in_billd[0].partner.to_string(),
            "DE*MSP",
            "whose contract it was"
        );

        // The same decimal at the far end of both paths.
        let document = roamd
            .node
            .lock()
            .unwrap()
            .state()
            .document(&cdr.key)
            .cloned()
            .expect("the document the partner was sent");
        let roamd_energy = kwh(&serde_json::to_string(&document.value.total_energy).unwrap());
        let pushed = peer.cdrs.all();
        let peer_energy = kwh(&serde_json::to_string(&pushed[0].total_energy).unwrap());
        assert_eq!(roamd_energy, cdr.total_energy.kwh().normalize());
        assert_eq!(peer_energy, roamd_energy, "the partner holds what was sent");

        // billd's next closing carries it as a line.
        let number = {
            let mut books = billd.books.lock().unwrap();
            let partner = &billd.estate.partners[0];
            let closing = billd::daemon::closing(
                &billd.estate,
                partner,
                2026,
                time::Month::November,
                time::macros::date!(2026 - 12 - 01),
            );
            books
                .close(&emob_service::Actor::Timer, &closing)
                .expect("the month closes")
                .expect("a document")
        };
        let invoice = billd
            .books
            .lock()
            .unwrap()
            .state()
            .issued(&number)
            .expect("issued")
            .invoice
            .clone();
        assert_eq!(invoice.records(), vec![&cdr.key], "one line, the record");
        assert_eq!(
            in_billd[0].cdr.total_energy.kwh().normalize(),
            roamd_energy,
            "the same decimal in the invoice and the consignment"
        );

        // The invoice line carries the driver's receipt, and the
        // receipt opens on csmsd's shell with the CDR's own figures.
        let path = csmsd
            .csmsd
            .with_state(|state| {
                state
                    .receipts
                    .values()
                    .next()
                    .map(|issued| issued.key.clone())
            })
            .and_then(|key| csmsd.csmsd.receipt_path(&key))
            .expect("the settled session has a receipt");
        assert!(
            invoice.lines.iter().all(|line| line
                .receipt
                .as_deref()
                .is_some_and(|link| link.ends_with(&path))),
            "every line of the record links its receipt: {:?}",
            invoice.lines.iter().map(|l| &l.receipt).collect::<Vec<_>>()
        );
        let (status, page) = get(&format!("http://{}{path}", estate.csmsd_http), None).await;
        assert_eq!(status, 200, "a receipt needs no login");
        assert!(page.contains("Gemessen, signiert, geprüft"), "{page}");
        let energy = cdr.total_energy.kwh().to_string().replace('.', ",");
        assert!(page.contains(&format!("{energy} kWh")), "{energy}: {page}");
        let gross = cdr
            .cost
            .as_ref()
            .unwrap()
            .gross()
            .amount()
            .to_string()
            .replace('.', ",");
        assert!(page.contains(&format!("{gross}\u{a0}€")), "{gross}");
        // The receipt names the version that rated it by the Preisstand the point's price page
        // shows. The page is public, always fresh and not indexed, and an EVSE nobody runs is an
        // empty 404.
        let code = cdr.cost.as_ref().unwrap().tariff_fingerprint.code();
        assert!(page.contains(&format!("<strong>{code}</strong>")), "{page}");
        let evse = cdr.evse_id.to_string();
        let price = reqwest::get(format!("http://{}/p/{evse}", estate.csmsd_http))
            .await
            .unwrap();
        assert_eq!(price.status(), 200);
        assert_eq!(price.headers()["cache-control"], "no-store");
        assert_eq!(price.headers()["vary"], "Accept-Language");
        assert_eq!(price.headers()["x-robots-tag"], "noindex");
        let price = price.text().await.unwrap();
        assert!(
            price.contains(&format!("<strong>{code}</strong>")),
            "{price}"
        );
        assert!(price.contains("pro kWh"), "{price}");
        // A price and where it is, nothing about anyone's session.
        assert!(!price.contains(GOOD_CARD), "no card on a public page");
        assert!(
            !price.contains(&cdr.key.to_string()),
            "no transaction either"
        );
        let (status, body) = get(
            &format!("http://{}/p/DE*ZZZ*E99999", estate.csmsd_http),
            None,
        )
        .await;
        assert_eq!((status, body.as_str()), (404, ""));
        let feed = reqwest::get(format!("http://{}/p/{evse}.atom", estate.csmsd_http))
            .await
            .unwrap();
        assert!(
            feed.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/atom+xml")
        );
        assert!(
            feed.text()
                .await
                .unwrap()
                .contains(&format!("Preisstand {code}"))
        );
        // A burst past the window is answered 429, not served.
        let client = reqwest::Client::new();
        let mut limited = false;
        for _ in 0..(csmsd::price::PER_SECOND * 2) {
            let status = client
                .get(format!("http://{}/p/{evse}", estate.csmsd_http))
                .send()
                .await
                .unwrap()
                .status();
            if status == 429 {
                limited = true;
                break;
            }
        }
        assert!(limited, "the price page is rate-limited");
        let token = path.trim_start_matches("/r/");
        let journal =
            std::fs::read_to_string(estate.dir.join("journals/csmsd/journal.jsonl")).unwrap();
        assert!(
            !journal.contains(token),
            "SR-060: csmsd's journal never holds the token"
        );

        // The bounded views, behind the operator token; the
        // whole-history ones are gone.
        for (daemon, name) in [
            (estate.csmsd_http, "csmsd"),
            (estate.billd, "billd"),
            (estate.roamd, "roamd"),
        ] {
            let (status, _) = get(&format!("http://{daemon}/v1/{name}/today"), None).await;
            assert_eq!(status, 401, "{name}");
            let (status, _) = get(&format!("http://{daemon}/v1/{name}"), Some(operator())).await;
            assert_eq!(status, 404, "{name}: the unbounded view is removed");
            // A limit past the bound and an unknown parameter are refused, not clamped.
            for query in ["limit=201", "limit=0", "page=2"] {
                let (status, body) = get(
                    &format!("http://{daemon}/v1/{name}/today?{query}"),
                    Some(operator()),
                )
                .await;
                assert_eq!(status, 400, "{name}?{query}: {body}");
            }
        }
        // The invoice is issued and not yet accepted: it is waiting.
        let (status, view) = get(
            &format!("http://{}/v1/billd/today", estate.billd),
            Some(operator()),
        )
        .await;
        assert_eq!(status, 200);
        assert!(view.contains(&number), "{view}");
        assert!(view.contains(r#""received":1"#), "{view}");
        let (status, view) = get(
            &format!("http://{}/v1/csmsd/today", estate.csmsd_http),
            Some(operator()),
        )
        .await;
        assert_eq!(status, 200);
        assert!(!view.contains(GOOD_CARD), "no uid in a read model: {view}");
        assert!(view.contains(r#""billed":1"#), "today's success: {view}");
        // The station page — behind the operators, an unknown
        // station an empty 404 that does not echo it, and a known
        // one with what its meter signed.
        let (status, _) = get(
            &format!("http://{}/v1/csmsd/stations/CP-1", estate.csmsd_http),
            None,
        )
        .await;
        assert_eq!(status, 401);
        let (status, body) = get(
            &format!(
                "http://{}/v1/csmsd/stations/CP-%3Cscript%3E",
                estate.csmsd_http
            ),
            Some(operator()),
        )
        .await;
        assert_eq!((status, body.as_str()), (404, ""));
        let (status, view) = get(
            &format!("http://{}/v1/csmsd/stations/CP-1", estate.csmsd_http),
            Some(operator()),
        )
        .await;
        assert_eq!(status, 200, "{view}");
        assert!(view.contains(r#""state":"online""#), "{view}");
        assert!(
            view.contains(r#""meters":[{"#),
            "the meter that signed: {view}"
        );
        assert!(
            !view.contains(GOOD_CARD),
            "no uid on the station page: {view}"
        );
        let station_card: serde_json::Value = serde_json::from_str(&view).unwrap();
        let key = &station_card["meters"][0]["registered_key"];
        let estate_key = csmsd
            .csmsd
            .registry()
            .key_at(
                &emob_eichrecht::ComponentRef::Meter {
                    serial: station_card["meters"][0]["serial"].as_str().unwrap().into(),
                },
                csmsd.csmsd.now(),
            )
            .unwrap();
        let full_point = hex::decode(key["sec1"].as_str().unwrap()).unwrap();
        assert_eq!(full_point, estate_key.key.sec1_bytes());
        assert_eq!(key["curve"], estate_key.key.curve().name());
        // 062-http-as-the-rfcs-mean-it/SR-117: a change names the version it
        // was made on; one made on an older version overwrites nothing.
        let station_url = format!("http://{}/v1/csmsd/stations/CP-1", estate.csmsd_http);
        let client = reqwest::Client::new();
        let read = client
            .get(&station_url)
            .bearer_auth(operator())
            .send()
            .await
            .unwrap();
        let tag = read.headers()["etag"].to_str().unwrap().to_owned();
        assert_eq!(
            tag,
            format!("\"{}\"", station_card["version"].as_str().unwrap())
        );
        let mut record = serde_json::to_value(csmsd.csmsd.registered("CP-1").unwrap()).unwrap();
        record["location"]["name"] = "Depot Mitte, Halle 2".into();
        let change = serde_json::json!({"station": record, "reason": "the hall was renamed"});
        let put = |if_match: Option<&str>| {
            let mut request = client
                .put(&station_url)
                .bearer_auth(operator())
                .json(&change);
            if let Some(tag) = if_match {
                request = request.header("if-match", tag);
            }
            request.send()
        };
        let unconditional = put(None).await.unwrap();
        assert_eq!(unconditional.status().as_u16(), 428);
        assert_eq!(
            unconditional.headers()["content-type"],
            "application/problem+json"
        );
        for stale in ["\"0000\"", "W/\"0000\""] {
            assert_eq!(
                put(Some(stale)).await.unwrap().status().as_u16(),
                412,
                "{stale}"
            );
        }
        let changed = put(Some(&tag)).await.unwrap();
        assert_eq!(changed.status().as_u16(), 200);
        let fresh = changed.headers()["etag"].to_str().unwrap().to_owned();
        assert_ne!(fresh, tag, "a change is a new version");
        let lost = put(Some(&tag)).await.unwrap();
        assert_eq!(
            lost.status().as_u16(),
            412,
            "the second writer on the old version"
        );
        assert!(
            lost.text()
                .await
                .unwrap()
                .contains("was changed after version")
        );
        assert_eq!(put(Some("*")).await.unwrap().status().as_u16(), 200);
        let position = station_card["recent"][0]["position"].as_u64().unwrap();
        let (status, body) = get(
            &format!("http://{}/v1/csmsd/sessions/{position}", estate.csmsd_http),
            Some(operator()),
        )
        .await;
        assert_eq!(status, 200);
        let detail: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(detail["billed"], true);
        assert_eq!(detail["receipt"], station_card["recent"][0]["receipt"]);
        assert_eq!(detail["station_registered"], true);
        let (status, view) = get(
            &format!("http://{}/v1/roamd/today", estate.roamd),
            Some(operator()),
        )
        .await;
        assert_eq!(status, 200);
        assert!(view.contains(r#""registered":true"#), "{view}");

        // The card reached billd and roamd, and no journal holds it or the partner's tokens in the
        // clear.
        for journal in ["csmsd", "empd", "roamd", "billd"] {
            let text = std::fs::read_to_string(
                estate.dir.join(format!("journals/{journal}/journal.jsonl")),
            )
            .expect("the journal is on disk");
            assert!(
                !text.contains(GOOD_CARD),
                "{journal}'s journal holds the card's uid"
            );
            for token in [TOKEN_A, TOKEN_B] {
                assert!(!text.contains(token), "{journal}'s journal holds {token}");
            }
        }

        station.shutdown(Duration::from_secs(1)).await;
        csmsd.kill().await;
        roamd.kill().await;
        billd.kill().await;
        empd.kill().await;
    })
    .await
    .expect("SC-001: the story runs in under thirty seconds");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_031_a_receiver_that_was_down_gets_the_record_once_it_is_up() {
    // Billd is down when the session closes.
    let estate = Estate::new("billd-down");
    let empd = estate.empd().await;
    let roamd = estate.roamd().await;
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    charge(&station, GOOD_CARD, &[]).await;

    until("roamd's delivery", || delivered(&csmsd, Target::Roamd)).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(
        !delivered(&csmsd, Target::Billd),
        "nobody answered, so nothing was recorded"
    );

    let billd = estate.billd().await;
    until("billd's delivery", || delivered(&csmsd, Target::Billd)).await;
    assert_eq!(received(&billd).len(), 1, "it lands once");

    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    roamd.kill().await;
    billd.kill().await;
    empd.kill().await;
}

/// 068-audit-fixes/FR-017: `billd` takes the connection and never answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receiver_that_hangs_delays_no_other() {
    let estate = Estate::new("billd-hangs");
    let silent = tokio::net::TcpListener::bind(estate.billd).await.unwrap();
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = silent.accept().await {
            open.push(stream);
        }
    });
    let empd = estate.empd().await;
    let roamd = estate.roamd().await;
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    charge(&station, GOOD_CARD, &[]).await;

    let asked = std::time::Instant::now();
    until("roamd's delivery", || delivered(&csmsd, Target::Roamd)).await;
    assert!(
        asked.elapsed() < Duration::from_secs(4),
        "{:?}",
        asked.elapsed()
    );
    assert!(!delivered(&csmsd, Target::Billd));

    held.abort();
    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    roamd.kill().await;
    empd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_031_a_csmsd_killed_with_a_delivery_owed_delivers_it_after_the_restart() {
    // Kill csmsd after the session settled and before billd answered.
    let estate = Estate::new("csmsd-restart");
    let empd = estate.empd().await;
    let roamd = estate.roamd().await;
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    charge(&station, GOOD_CARD, &[]).await;
    until("roamd's delivery", || delivered(&csmsd, Target::Roamd)).await;
    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;

    let billd = estate.billd().await;
    let csmsd = estate.csmsd().await;
    assert_eq!(csmsd.csmsd.settled(), 1, "the record is still settled");
    until("billd's delivery from the restarted outbox", || {
        delivered(&csmsd, Target::Billd)
    })
    .await;
    assert_eq!(received(&billd).len(), 1);
    assert_eq!(
        consignments(&roamd).len(),
        1,
        "and roamd was not sent it twice"
    );

    csmsd.kill().await;
    roamd.kill().await;
    billd.kill().await;
    empd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_030_a_receiver_restarted_after_the_receipt_takes_a_redelivery_as_a_duplicate() {
    let estate = Estate::new("receiver-restart");
    let empd = estate.empd().await;
    let billd = estate.billd().await;
    let roamd = estate.roamd().await;
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    charge(&station, GOOD_CARD, &[]).await;
    until("both deliveries", || {
        delivered(&csmsd, Target::Billd) && delivered(&csmsd, Target::Roamd)
    })
    .await;
    billd.kill().await;
    roamd.kill().await;

    // Both come back from their journals, and the same delivery — signed now,
    // as a retry would be — changes nothing.
    let billd = estate.billd().await;
    let roamd = estate.roamd().await;
    assert_eq!(received(&billd).len(), 1, "billd folded its receipt");
    assert_eq!(
        consignments(&roamd).len(),
        1,
        "roamd folded its consignment"
    );
    let deliveries: Vec<csmsd::Delivery> = csmsd.csmsd.with_state(|state| {
        state
            .outbox
            .values()
            .map(|(d, _)| d.clone())
            .filter(|d| !d.is_transient())
            .collect()
    });
    let dispatcher = csmsd::outbox::Dispatcher::new(
        &format!("http://{}", estate.billd),
        &format!("http://{}", estate.roamd),
        emob_service::webhook::Secret::standard(SECRET).unwrap(),
        Duration::from_secs(5),
    )
    .unwrap();
    for delivery in &deliveries {
        assert_eq!(
            dispatcher
                .attempt(delivery, time::OffsetDateTime::now_utc())
                .await,
            csmsd::outbox::Attempt::Delivered
        );
    }
    assert_eq!(received(&billd).len(), 1, "a duplicate, not a second line");
    assert_eq!(
        consignments(&roamd).len(),
        1,
        "a duplicate, not a second consignment"
    );

    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    roamd.kill().await;
    billd.kill().await;
    empd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_029_a_delivery_signed_with_another_secret_is_refused_and_counted() {
    let estate = Estate::new("forged");
    let billd = estate.billd().await;
    let roamd = estate.roamd().await;
    let forger = csmsd::outbox::Dispatcher::new(
        &format!("http://{}", estate.billd),
        &format!("http://{}", estate.roamd),
        emob_service::webhook::Secret::raw("not the estate's secret").unwrap(),
        Duration::from_secs(5),
    )
    .unwrap();
    for to in Target::ESTATE {
        let attempt = forger
            .attempt(
                &csmsd::Delivery {
                    id: "DE*ABC/CP-1-1".to_owned(),
                    to,
                    kind: emob_events::cdr::ISSUED.kind.to_owned(),
                    body: "{}".to_owned(),
                },
                time::OffsetDateTime::now_utc(),
            )
            .await;
        assert!(
            matches!(&attempt, csmsd::outbox::Attempt::Again(why) if why.starts_with("401")),
            "{attempt:?}"
        );
    }
    assert!(
        received(&billd).is_empty(),
        "nothing a forger sends reaches the books"
    );
    assert!(consignments(&roamd).is_empty());
    for daemon in [estate.billd, estate.roamd] {
        let name = if daemon == estate.billd {
            "billd"
        } else {
            "roamd"
        };
        let (_, view) = get(
            &format!("http://{daemon}/v1/{name}/today"),
            Some(operator()),
        )
        .await;
        assert!(view.contains(r#""refused_deliveries":1"#), "{view}");
    }
    billd.kill().await;
    roamd.kill().await;
}

/// What an outside subscriber was posted: `webhook-id` and body.
type Seen = Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>;

/// A system outside the estate: keeps every signed body it is posted.
async fn outside_subscriber() -> (SocketAddr, Seen) {
    let seen: Seen = Arc::default();
    let held = Arc::clone(&seen);
    let router = axum::Router::new().route(
        "/events",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                let held = Arc::clone(&held);
                async move {
                    let secret = emob_service::webhook::Secret::standard(SUBSCRIBER_KEY).unwrap();
                    let id = emob_service::webhook::receive(
                        &headers,
                        &body,
                        &[secret],
                        time::OffsetDateTime::now_utc(),
                        time::Duration::minutes(5),
                    )
                    .expect("signed with the subscriber's secret");
                    assert_eq!(
                        headers.get("content-type").unwrap(),
                        emob_events::envelope::CONTENT_TYPE
                    );
                    held.lock().unwrap().push((id, body.to_vec()));
                    axum::http::StatusCode::NO_CONTENT
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (addr, seen)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subscriber_outside_the_estate_receives_the_issued_record_as_a_cloudevent() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let mut estate = Estate::new("subscriber");
        let (outside, seen) = outside_subscriber().await;
        estate.text.push_str(&format!(
            "\n[[subscribers]]\nname = \"warehouse\"\nurl = \"http://{outside}/events\"\n\
             secret_env = \"WAREHOUSE_SIGNING_KEY\"\ntypes = [\"de.emob.cdr.*\"]\n"
        ));
        let _empd = estate.empd().await;
        let _billd = estate.billd().await;
        let _roamd = estate.roamd().await;
        let csmsd = estate.csmsd().await;
        let station = station(csmsd.ocpp).await;
        charge(&station, GOOD_CARD, &[]).await;

        until("the subscriber's delivery", || {
            delivered(&csmsd, Target::Subscriber("warehouse".to_owned()))
        })
        .await;
        let seen = seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 1, "once");
        let (id, body) = &seen[0];
        let event: emob_events::envelope::CloudEvent<serde_json::Value> =
            emob_events::envelope::open_as(body, &emob_events::cdr::ISSUED).unwrap();
        assert_eq!(&event.id, id, "the event id is the webhook id");
        assert_eq!(
            event.source,
            "http://127.0.0.1/tenants/musterstadt/emob/csmsd"
        );
        assert_eq!(event.dataclassification.as_deref(), Some("confidential"));
        assert_eq!(event.subject.as_deref(), Some(format!("cdr/{id}").as_str()));
        assert!(event.time.is_some());
        assert!(event.data["cdr"].is_object() && event.data["signed"].is_array());
        // An already acknowledged event can be recovered without reopening the outbox.
        let query = serde_json::json!({"purpose": "recover", "subscriber": "warehouse", "type": event.kind, "id": id}).to_string();
        let now = time::OffsetDateTime::now_utc();
        let key = emob_service::webhook::Secret::standard(SUBSCRIBER_KEY).unwrap();
        let proof = emob_service::webhook::Delivery::new("read-1", now, query.as_bytes());
        let response = reqwest::Client::new().post(format!("http://{}/v1/subscriber-events/recover", csmsd.http))
            .header("webhook-id", "read-1")
            .header("webhook-timestamp", now.unix_timestamp())
            .header("webhook-signature", emob_service::webhook::sign(&proof, &key).unwrap())
            .body(query).send().await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.headers()["webhook-id"], id.as_str());
        let headers = response.headers().clone();
        let recovered = response.bytes().await.unwrap();
        assert_eq!(recovered.as_ref(), body);
        assert_eq!(emob_service::webhook::receive(&headers, &recovered, &[key], now, time::Duration::minutes(5)).unwrap(), *id);
        assert!(delivered(&csmsd, Target::Subscriber("warehouse".into())));
        // The published schemas describe what was sent.
        let sent: serde_json::Value = serde_json::from_slice(body).unwrap();
        let errors = emob_service::dataschema::errors(
            "https://hupe1980.github.io/emob/schemas/events/v1/envelope.json",
            &sent,
        );
        assert!(errors.is_empty(), "{errors:?}");
        let errors =
            emob_service::dataschema::errors(sent["dataschema"].as_str().unwrap(), &sent["data"]);
        assert!(errors.is_empty(), "{errors:?}");
        assert!(
            event.data["receipt"].is_string(),
            "the driver's receipt link travels too"
        );
    })
    .await
    .expect("within thirty seconds");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_038_an_oversized_delivery_is_refused_before_it_is_read() {
    let estate = Estate::new("oversized");
    let billd = estate.billd().await;
    // Headers announcing two MiB, and no body: the refusal has to come before
    // anything is read.
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let mut stream = tokio::net::TcpStream::connect(estate.billd).await.unwrap();
    stream
        .write_all(
            format!(
                "POST /v1/deliveries HTTP/1.1\r\nhost: {}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
                estate.billd,
                2 * 1024 * 1024
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut head = [0_u8; 12];
    stream.read_exact(&mut head).await.unwrap();
    assert_eq!(&head, b"HTTP/1.1 413");
    assert!(received(&billd).is_empty());
    billd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_whose_evidence_fails_never_leaves_csmsd_and_says_why() {
    // A digit changed after signing.
    let estate = Estate::new("tampered");
    let empd = estate.empd().await;
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    charge(&station, GOOD_CARD, &[Fault::TamperedValue]).await;
    station.shutdown(Duration::from_secs(1)).await;

    assert_eq!(csmsd.csmsd.settled(), 0);
    assert!(outbox(&csmsd).is_empty(), "no CDR leaves csmsd");
    let outcomes = csmsd.csmsd.outcomes();
    assert!(
        outcomes.iter().any(|outcome| matches!(
            outcome,
            Outcome::Refused { reasons, .. }
                if reasons.iter().any(|reason| reason.contains("signature does not verify"))
        )),
        "the refusal is journalled with its reasons: {outcomes:?}"
    );
    csmsd.kill().await;
    empd.kill().await;
}

// OCA TC_023_3_CSMS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_the_provider_blocked_is_answered_blocked_and_opens_no_transaction() {
    let estate = Estate::new("blocked");
    let empd = estate.empd().await;
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    let started = charge(&station, BLOCKED_CARD, &[]).await;
    assert_eq!(
        started.id_tag_info.status,
        v1_6::AuthorizationStatus::Blocked
    );
    station.shutdown(Duration::from_secs(1)).await;

    csmsd.csmsd.with_state(|state| {
        assert!(state.inflight.is_empty(), "no transaction opened");
        assert!(
            state
                .answers
                .iter()
                .all(|(_, answer)| answer.status == Status::Blocked)
        );
    });
    csmsd.kill().await;
    empd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_032_an_empd_that_does_not_answer_is_an_invalid_with_the_reason_journalled() {
    // Fail closed. Nobody listens on the estate's empd port.
    let estate = Estate::new("empd-down");
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    let started = charge(&station, GOOD_CARD, &[]).await;
    assert_eq!(
        started.id_tag_info.status,
        v1_6::AuthorizationStatus::Invalid
    );
    station.shutdown(Duration::from_secs(1)).await;

    let journalled = csmsd.csmsd.with_journal(|journal| {
        journal
            .records()
            .unwrap()
            .into_iter()
            .filter(|record| record.kind == "authorized")
            .map(|record| serde_json::from_str::<Event>(&record.body).unwrap())
            .collect::<Vec<_>>()
    });
    assert!(!journalled.is_empty());
    for event in journalled {
        let Event::Authorized { answer, .. } = event else {
            unreachable!("filtered by kind")
        };
        let answer = answer.into_value().expect("held");
        assert_eq!(answer.status, Status::Invalid);
        assert!(answer.reason.contains("empd"), "{}", answer.reason);
    }
    assert!(csmsd.csmsd.with_state(|state| state.inflight.is_empty()));
    csmsd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_036_an_estate_with_no_meter_keys_is_not_ready_and_says_why() {
    let estate = Estate::new("no-keys");
    let mut sections: csmsd::estate::Estate = estate.sections();
    sections.meter_keys.clear();
    let csmsd = estate.csmsd_with(sections).await;
    assert!(!csmsd.readiness.is_ready());
    let ops = csmsd.ops;
    let (status, body) = get(&format!("http://{ops}/readyz"), None).await;
    assert_eq!(status, 503);
    assert!(body.contains("key registry is empty"), "{body}");
    csmsd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_connection_under_an_identity_already_connected_supersedes_the_first() {
    // `ocpp-kit` closes the older session, so a station that reconnects after a partition is not
    // locked out by its own old connection. The credential check, not this, keeps an impostor out.
    let estate = Estate::new("twins");
    let empd = estate.empd().await;
    let csmsd = estate.csmsd().await;
    let first = station(csmsd.ocpp).await;
    let second = station(csmsd.ocpp).await;
    assert!(
        second
            .handle()
            .call(v1_6::HeartbeatRequest::new())
            .await
            .is_ok(),
        "the newer connection is the station"
    );
    let older = tokio::time::timeout(
        Duration::from_secs(8),
        first.handle().call(v1_6::HeartbeatRequest::new()),
    )
    .await;
    assert!(
        !matches!(older, Ok(Ok(_))),
        "and the older one no longer speaks for it"
    );
    second.shutdown(Duration::from_secs(1)).await;
    first.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    empd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_roamd_restarted_before_the_partner_registered_pushes_the_record_once_after() {
    // The consignment is a fact, so a restart between the
    // receipt and the push loses nothing and sends nothing twice.
    let estate = Estate::new("roamd-restart");
    let (peer, peer_addr) = partner().await;
    let empd = estate.empd().await;
    let billd = estate.billd().await;
    let roamd = estate.roamd().await;
    let csmsd = estate.csmsd().await;
    let station = station(csmsd.ocpp).await;
    charge(&station, GOOD_CARD, &[]).await;
    until("roamd's delivery", || delivered(&csmsd, Target::Roamd)).await;
    roamd.kill().await;

    let roamd = estate.roamd().await;
    register(estate.roamd, peer_addr).await;
    until("the partner to hold the record", || peer.cdrs.len() == 1).await;
    until("roamd to record the answer", || {
        consignments(&roamd)
            .iter()
            .all(|consignment| consignment.delivery.is_accepted())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(
        peer.cdrs.len(),
        1,
        "an accepted record is sealed and not pushed again"
    );

    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    roamd.kill().await;
    billd.kill().await;
    empd.kill().await;
}

/// A station that answers nothing, connecting as `identity` with `password`.
struct Quiet;

impl ocpp_kit::transport::Handler for Quiet {
    fn on_request(
        &self,
        _ctx: ocpp_kit::transport::Ctx,
        request: ocpp_kit::engine::IncomingRequest,
    ) -> ocpp_kit::transport::BoxFuture<'_, Result<Box<ocpp_kit::RawValue>, ocpp_kit::rpc::CallError>>
    {
        Box::pin(async move { Err(ocpp_kit::rpc::CallError::not_supported(&request.action)) })
    }
}

/// The IMSI every test station's SIM reports: Telekom Deutschland's network.
const IMSI: &str = "262011234567890";

async fn boots_as(ocpp: SocketAddr, identity: &str, password: &str) -> bool {
    let Ok(station) = ocpp_kit::transport::Station::builder()
        .identity(identity)
        .unwrap()
        .url(format!("ws://{ocpp}/ocpp"))
        .versions([ocpp_kit::Version::V1_6])
        .security_profile(ocpp_kit::transport::SecurityProfile::BasicAuth)
        .password(ocpp_kit::transport::BasicAuthPassword::hex(password).unwrap())
        .reconnect(false)
        .handler(Quiet)
        .build()
    else {
        return false;
    };
    let Ok(handle) = station.spawn() else {
        return false;
    };
    let booted = tokio::time::timeout(
        Duration::from_secs(3),
        handle.call(
            v1_6::BootNotificationRequest::new("M".to_owned(), "V".to_owned()).with_imsi(IMSI),
        ),
    )
    .await
    .is_ok_and(|answer| answer.is_ok());
    handle.shutdown(Duration::from_secs(1)).await;
    booted
}

async fn send(
    method: reqwest::Method,
    url: &str,
    token: Option<&str>,
    body: serde_json::Value,
) -> (u16, serde_json::Value) {
    let mut request = reqwest::Client::new().request(method, url).json(&body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.expect("csmsd answers");
    let status = response.status().as_u16();
    let body = response.json().await.unwrap_or(serde_json::Value::Null);
    (status, body)
}

fn new_station(identity: &str, evse: &str) -> serde_json::Value {
    serde_json::json!({
        "identity": identity,
        "security_profile": 1,
        "ocpp": "1.6",
        "evse": evse,
        "rated_power_kw": "22",
        "tariff": "ad-hoc",
        "connector": "iec62196_t2",
        "commissioned": "2026-11-20",
        "location": {
            "id": "LOC-NEW", "name": "Neuer Standort", "street": "Ringstraße",
            "house_number": "7", "postal_code": "52062", "city": "Aachen", "country": "DE",
            "latitude": "50.775346", "longitude": "6.083887", "time_zone": "Europe/Berlin"
        }
    })
}

/// A station registered over the API connects at once, without a restart, with the password
/// minted for it and shown once; retired, it is refused at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_144_sr_147_a_station_is_onboarded_and_retired_without_a_restart() {
    let estate = Estate::new("onboard");
    let csmsd = estate.csmsd().await;
    let base = format!("http://{}/v1/csmsd/stations", csmsd.http);

    // No token, no station.
    let (status, _) = send(
        reqwest::Method::POST,
        &base,
        None,
        new_station("CP-NEW", "DE*ABC*E00099"),
    )
    .await;
    assert_eq!(status, 401);

    assert_eq!(get(&base, Some(reader())).await.0, 200);
    let (status, _) = send(
        reqwest::Method::POST,
        &base,
        Some(reader()),
        new_station("CP-NEW", "DE*ABC*E00099"),
    )
    .await;
    assert_eq!(status, 403, "a background read cannot register a station");

    // A station with a tariff nobody defines is refused, naming the field.
    let mut wrong = new_station("CP-NEW", "DE*ABC*E00099");
    wrong["tariff"] = "nope".into();
    let (status, body) = send(reqwest::Method::POST, &base, Some(operator()), wrong).await;
    assert_eq!(
        (status, body["field"].as_str()),
        (422, Some("tariff")),
        "{body}"
    );

    let (status, body) = send(
        reqwest::Method::POST,
        &base,
        Some(operator()),
        new_station("CP-NEW", "DE*ABC*E00099"),
    )
    .await;
    assert_eq!(status, 201, "{body}");
    let password = body["password"]
        .as_str()
        .expect("minted, shown once")
        .to_owned();
    assert_eq!(password.len(), 40);

    // The same identity again is refused.
    let (status, body) = send(
        reqwest::Method::POST,
        &base,
        Some(operator()),
        new_station("CP-NEW", "DE*ABC*E00098"),
    )
    .await;
    assert_eq!(
        (status, body["field"].as_str()),
        (422, Some("identity")),
        "{body}"
    );

    // It connects with that password, now, without a restart.
    assert!(
        boots_as(csmsd.ocpp, "CP-NEW", &password).await,
        "the new station is admitted"
    );
    assert!(
        !boots_as(csmsd.ocpp, "CP-NEW", &"00".repeat(20)).await,
        "and only with its password"
    );

    // The journal holds the hash and never the password; the facts name the operator.
    let journal = std::fs::read_to_string(estate.dir.join("journals/csmsd/journal.jsonl")).unwrap();
    assert!(
        !journal.contains(&password),
        "the password is not journalled"
    );
    assert!(journal.contains("operator:"), "the operator is the actor");

    // Only the network of the boot's IMSI is kept, and the search finds the station by its
    // carrier. The journal is sealed, so what it holds is read through the view.
    assert!(!journal.contains(IMSI), "the IMSI is not journalled");
    let (status, view) = get(&format!("{base}/CP-NEW"), Some(operator())).await;
    assert_eq!(status, 200);
    assert!(!view.contains(IMSI), "{view}");
    assert!(view.contains("26201"), "{view}");
    let (status, found) = get(&format!("{base}?q=telekom"), Some(operator())).await;
    assert_eq!(status, 200);
    assert!(found.contains("CP-NEW"), "{found}");

    // The map is behind the operators and refuses a bad area.
    let map = format!("http://{}/v1/csmsd/map", csmsd.http);
    assert_eq!(get(&map, None).await.0, 401);
    let (status, body) = get(&format!("{map}?area=a,b"), Some(operator())).await;
    assert_eq!(status, 400, "{body}");
    let (status, body) = get(&map, Some(operator())).await;
    assert_eq!(status, 200);
    assert!(body.contains(r#""identity":"CP-NEW""#), "{body}");

    // A note, under the operator, bounded, found, removed.
    let notes = format!("{base}/CP-NEW/notes");
    let tor = serde_json::json!({"text": "Zugang über Tor 3, <b>Schlüssel</b> beim Pförtner"});
    let (status, _) = send(reqwest::Method::POST, &notes, None, tor.clone()).await;
    assert_eq!(status, 401, "SR-156: no token, no note");
    let (status, body) = send(
        reqwest::Method::POST,
        &notes,
        Some(operator()),
        serde_json::json!({"text": "x".repeat(501)}),
    )
    .await;
    assert_eq!(
        (status, body["field"].as_str()),
        (422, Some("text")),
        "SR-154"
    );
    let (status, body) = send(reqwest::Method::POST, &notes, Some(operator()), tor).await;
    assert_eq!((status, body["number"].as_u64()), (201, Some(1)), "{body}");
    let (_, view) = get(&format!("{base}/CP-NEW"), Some(operator())).await;
    let view: serde_json::Value = serde_json::from_str(&view).unwrap();
    assert_eq!(view["notes"][0]["number"], 1);
    assert!(
        view["notes"][0]["by"]
            .as_str()
            .unwrap()
            .starts_with("operator:"),
        "SR-156: the note names its author: {view}"
    );
    let (_, found) = get(&format!("{base}?q=tor+3"), Some(operator())).await;
    assert!(found.contains("CP-NEW"), "a note is searchable: {found}");
    let remove = format!("{notes}/1/remove");
    let (status, _) = send(
        reqwest::Method::POST,
        &remove,
        Some(operator()),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(status, 204);
    let (status, _) = send(
        reqwest::Method::POST,
        &remove,
        Some(operator()),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(status, 404, "a note is removed once");
    let (_, view) = get(&format!("{base}/CP-NEW"), Some(operator())).await;
    assert!(
        !view.contains("Tor 3"),
        "a removed note leaves the view: {view}"
    );

    // Retired with a reason: refused at once.
    let retire = format!("{base}/CP-NEW/retire");
    let (status, body) = send(
        reqwest::Method::POST,
        &retire,
        Some(operator()),
        serde_json::json!({"reason": "x"}),
    )
    .await;
    assert_eq!(
        (status, body["field"].as_str()),
        (422, Some("reason")),
        "{body}"
    );
    let (status, _) = send(
        reqwest::Method::POST,
        &retire,
        Some(operator()),
        serde_json::json!({"reason": "dismantled after the lease ended"}),
    )
    .await;
    assert_eq!(status, 204);
    assert!(
        !boots_as(csmsd.ocpp, "CP-NEW", &password).await,
        "a retired station is refused"
    );
    csmsd.kill().await;
}

// ── a point is held ───────────────────────────────────────────────

/// What a station that keeps reservations answers: `ReserveNow` with
/// `status`, `CancelReservation` `Accepted`; every request it saw, by action.
fn reserving(
    status: &'static str,
    seen: Arc<Mutex<Vec<String>>>,
) -> impl Fn(
    &ocpp_kit::transport::Ctx,
    &ocpp_kit::engine::IncomingRequest,
) -> Result<Box<ocpp_kit::RawValue>, ocpp_kit::rpc::CallError>
+ Send
+ Sync
+ 'static {
    move |_, request| {
        seen.lock().unwrap().push(request.action.clone());
        let body = match request.action.as_str() {
            "ReserveNow" => format!(r#"{{"status":"{status}"}}"#),
            "CancelReservation" => r#"{"status":"Accepted"}"#.to_owned(),
            other => return Err(ocpp_kit::rpc::CallError::not_supported(other)),
        };
        ocpp_kit::RawValue::from_string(body)
            .map_err(|e| ocpp_kit::rpc::CallError::internal(e.to_string()))
    }
}

async fn reserving_station(
    ocpp: SocketAddr,
    status: &'static str,
) -> (MockStation, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let station = MockStation::builder("CP-1")
        .versions([ocpp_kit::Version::V1_6])
        .answer(reserving(status, Arc::clone(&seen)))
        .connect(&format!("ws://{ocpp}/ocpp"))
        .expect("a station");
    station
        .boot(ocpp_kit::Version::V1_6)
        .await
        .expect("the CSMS answers a boot");
    (station, seen)
}

async fn reserve(
    csmsd: &csmsd::daemon::Running,
    card: &str,
    minutes: u32,
) -> (u16, serde_json::Value) {
    send(
        reqwest::Method::POST,
        &format!("http://{}/v1/csmsd/stations/CP-1/reservations", csmsd.http),
        Some(operator()),
        serde_json::json!({ "uid": card, "minutes": minutes, "reason": "fleet car due at nine" }),
    )
    .await
}

// OCA TC_046_CSMS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_178_a_held_point_charges_only_its_card_and_ends_honoured() {
    let estate = Estate::new("held");
    let empd = estate.empd().await;
    let csmsd = estate.csmsd().await;
    let (station, seen) = reserving_station(csmsd.ocpp, "Accepted").await;

    let (status, held) = reserve(&csmsd, GOOD_CARD, 30).await;
    assert_eq!(status, 201, "{held}");
    assert!(seen.lock().unwrap().contains(&"ReserveNow".to_owned()));
    let (status, again) = reserve(&csmsd, OTHER_CARD, 30).await;
    assert_eq!(status, 422, "one reservation per point: {again}");

    // The view names the card by its tail, never its UID.
    let (_, page) = get(
        &format!("http://{}/v1/csmsd/stations/CP-1", csmsd.http),
        Some(operator()),
    )
    .await;
    assert!(
        page.contains("\"card\":\"…F6\"") && !page.contains(GOOD_CARD),
        "{page}"
    );
    let (_, price) = get(&format!("http://{}/p/DE*ABC*E00001", csmsd.http), None).await;
    assert!(
        price.contains("Reserviert bis") && !price.contains("F6"),
        "{price}"
    );

    let other = charge(&station, OTHER_CARD, &[]).await;
    assert_eq!(
        other.id_tag_info.status,
        v1_6::AuthorizationStatus::Invalid,
        "another card is turned away at a held point, whatever the station did"
    );
    let reserved = charge(&station, GOOD_CARD, &[]).await;
    assert_eq!(
        reserved.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted
    );
    assert!(
        csmsd.csmsd.reservation("CP-1").is_none(),
        "the reserved card's start ends it honoured"
    );
    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    empd.kill().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_177_a_point_is_not_held_for_a_refused_card_a_refusing_station_or_too_long() {
    let estate = Estate::new("refused-hold");
    let empd = estate.empd().await;
    let csmsd = estate.csmsd().await;
    let (station, _) = reserving_station(csmsd.ocpp, "Occupied").await;

    let (status, body) = reserve(&csmsd, BLOCKED_CARD, 30).await;
    assert_eq!(
        (status, body["field"].as_str()),
        (422, Some("uid")),
        "{body}"
    );
    let (status, body) = reserve(&csmsd, GOOD_CARD, 3).await;
    assert_eq!(
        (status, body["field"].as_str()),
        (422, Some("minutes")),
        "{body}"
    );
    let (status, body) = reserve(&csmsd, GOOD_CARD, 30).await;
    assert_eq!(status, 422, "{body}");
    assert!(
        body["reason"]
            .as_str()
            .unwrap_or_default()
            .contains("Occupied"),
        "{body}"
    );
    assert!(
        csmsd.csmsd.reservation("CP-1").is_none(),
        "nothing journalled"
    );
    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    empd.kill().await;
}

// OCA TC_047_CSMS
// OCA TC_051_CSMS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_held_point_is_cancelled_on_the_station_and_expires_on_time() {
    let estate = Estate::new("cancel-hold");
    let empd = estate.empd().await;
    let shift = Arc::new(std::sync::atomic::AtomicI64::new(0));
    let clock: emob_service::Clock = {
        let shift = Arc::clone(&shift);
        Arc::new(move || {
            time::OffsetDateTime::now_utc()
                + time::Duration::minutes(shift.load(std::sync::atomic::Ordering::Relaxed))
        })
    };
    let csmsd = estate.csmsd_clocked(estate.sections(), clock).await;
    let (station, seen) = reserving_station(csmsd.ocpp, "Accepted").await;

    let (_, held) = reserve(&csmsd, GOOD_CARD, 30).await;
    let number = held["number"].as_u64().expect("a number");
    let (status, _) = send(
        reqwest::Method::POST,
        &format!(
            "http://{}/v1/csmsd/stations/CP-1/reservations/{number}/cancel",
            csmsd.http
        ),
        Some(operator()),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(status, 204);
    assert!(
        seen.lock()
            .unwrap()
            .contains(&"CancelReservation".to_owned())
    );
    assert!(csmsd.csmsd.reservation("CP-1").is_none());

    let (status, _) = reserve(&csmsd, GOOD_CARD, 5).await;
    assert_eq!(status, 201);
    shift.store(6, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        csmsd.csmsd.expire_reservations(),
        1,
        "past its time, it ends"
    );
    let other = charge(&station, OTHER_CARD, &[]).await;
    assert_eq!(
        other.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted,
        "and the point is free"
    );
    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    empd.kill().await;
}

/// Drive native and stop-only tokens through both TransactionEvent versions.
/// The CSMS must use the answer that opened charging, even across a restart.
// driver-monthly-invoice/SR-302
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn native_billing_attribution_survives_restart_and_excludes_stop_credentials() {
    use ocpp_kit::Version::{V2_0_1, V2_1};
    use serde_json::json;

    for (wire, version) in [(V2_0_1, "2.0.1"), (V2_1, "2.1")] {
        let estate = retail_estate(version).await;
        let clock: emob_service::Clock = Arc::new(|| plan().started_at);
        let provider = estate.empd_clocked(Arc::clone(&clock)).await;
        let start = estate
            .csmsd_clocked(estate.sections(), Arc::clone(&clock))
            .await;
        let (agreement, expected) = enrol_fleet_card(estate.empd).await;
        let station = station_2x(start.ocpp, wire).await;
        let mut frames = signed_events_2x("charge", "04AB0000000004");
        // A 2.1 station can start on cable insertion and identify the driver later.
        let mut start_count = 1;
        if wire == V2_1 {
            let mut identified = frames[0].clone();
            identified.as_object_mut().unwrap().remove("meterValue");
            identified["eventType"] = json!("Updated");
            frames[0].as_object_mut().unwrap().remove("idToken");
            frames[0]["triggerReason"] = json!("CablePluggedIn");
            frames.insert(1, identified);
            for (seq, frame) in frames.iter_mut().enumerate() {
                frame["seqNo"] = json!(seq);
            }
            tx_2x(&station, &frames[0]).await;
            start_count += 1;
        }
        let accepted = tx_2x(&station, &frames[start_count - 1]).await;
        assert_eq!(accepted["idTokenInfo"]["status"], "Accepted");
        let retry = tx_2x(&station, &frames[start_count - 1]).await;
        assert_eq!(retry, accepted);
        station.shutdown(Duration::from_secs(1)).await;
        start.kill().await;

        // The new process does not publish the withdrawn plan.
        let mut withdrawn: csmsd::estate::Estate = estate.sections();
        withdrawn.public_plans.clear();
        let restarted = estate.csmsd_clocked(withdrawn, clock).await;
        let station = station_2x(restarted.ocpp, wire).await;
        for frame in &frames[start_count..] {
            tx_2x(&station, frame).await;
        }
        restarted.csmsd.with_state(|state| {
            let records: Vec<_> = state
                .outbox
                .iter()
                .filter(|(_, (delivery, _))| !delivery.is_transient())
                .collect();
            assert_eq!(records.len(), 3);
            for ((_, target), (delivery, _)) in records {
                let body: serde_json::Value = serde_json::from_str(&delivery.body).unwrap();
                if *target == Target::Billd {
                    assert_eq!(body["data"]["retail"], expected);
                    assert_eq!(body["data"]["token"]["contract_id"], agreement["emaid"]);
                } else {
                    assert!(body["data"].get("retail").is_none());
                    assert!(
                        !delivery
                            .body
                            .contains(agreement["agreement"].as_str().unwrap())
                    );
                }
            }
        });
        let mut replay = frames[0].clone();
        replay["idToken"] = json!({"idToken": OTHER_CARD, "type": "ISO14443"});
        let closed = tx_2x(&station, &replay).await;
        assert_eq!(closed["idTokenInfo"]["status"], "Invalid");
        let key = ("CP-1".to_owned(), "charge".to_owned());
        assert!(
            restarted
                .csmsd
                .with_state(|s| !s.authorized.contains_key(&key))
        );
        let after_withdrawal = signed_events_2x("new-charge", "04AB0000000004");
        let denied = tx_2x(&station, &after_withdrawal[0]).await;
        assert_eq!(denied["idTokenInfo"]["status"], "Invalid");
        let mut stop_only = signed_events_2x("stop-only", GOOD_CARD);
        stop_only[0].as_object_mut().unwrap().remove("idToken");
        let end = stop_only.last_mut().unwrap();
        end["idToken"] = json!({"idToken":GOOD_CARD,"type":"ISO14443"});
        end["triggerReason"] = json!("StopAuthorized");
        for frame in &stop_only {
            tx_2x(&station, frame).await;
        }
        assert_eq!(
            restarted.csmsd.settled(),
            2,
            "{:?}",
            restarted.csmsd.outcomes()
        );
        assert_eq!(
            restarted.csmsd.with_state(|s| s
                .outbox
                .values()
                .filter(|(d, _)| !d.is_transient())
                .count()),
            3
        );
        station.shutdown(Duration::from_secs(1)).await;
        restarted.kill().await;
        provider.kill().await;
    }
}

async fn retail_estate(version: &str) -> Estate {
    let mut estate = Estate::new(&format!("retail-binding-{version}"));
    estate.text = estate
        .text
        .replace(
            "http://127.0.0.1:9001",
            &format!("http://{}", estate.csmsd_http),
        )
        .replace("ocpp = \"1.6\"", &format!("ocpp = \"{version}\""));
    let (outside, _) = outside_subscriber().await;
    estate.text.push_str(&format!(
            "\n[[subscribers]]\nname = \"warehouse\"\nurl = \"http://{outside}/events\"\nsecret_env = \"WAREHOUSE_SIGNING_KEY\"\ntypes = [\"de.emob.cdr.*\"]\n"
        ));
    estate
}

async fn enrol_fleet_card(empd: SocketAddr) -> (serde_json::Value, serde_json::Value) {
    use serde_json::json;
    let owner = format!("http://{empd}/v1/empd/contracts");
    let request = json!({
        "account": "PAYER-FLEET",
        "stock": "STOCK-1004",
        "point": "DE*ABC*E00001",
        "plan": "standard",
    });
    let (status, review) = send(
        reqwest::Method::POST,
        &format!("{owner}/preview"),
        Some(operator()),
        request,
    )
    .await;
    assert_eq!(status, 200, "{review}");
    let (status, agreement) = send(
        reqwest::Method::POST,
        &format!("{owner}/confirm"),
        Some(operator()),
        json!({"operation":review["operation"]}),
    )
    .await;
    assert_eq!(status, 200, "{agreement}");

    let binding =
        json!({"agreement":agreement["agreement"],"reference":review["offer"]["reference"]});
    (agreement, binding)
}

async fn station_2x(ocpp: SocketAddr, wire: ocpp_kit::Version) -> MockStation {
    let station = MockStation::builder("CP-1")
        .versions([wire])
        .connect(&format!("ws://{ocpp}/ocpp"))
        .unwrap();
    station.boot(wire).await.unwrap();
    station
}

async fn tx_2x(station: &MockStation, frame: &serde_json::Value) -> serde_json::Value {
    let raw = serde_json::value::RawValue::from_string(frame.to_string()).unwrap();
    let answer = station
        .handle()
        .call_raw(
            "TransactionEvent",
            raw,
            ocpp_kit::engine::CallOptions::default(),
        )
        .await
        .unwrap();
    serde_json::from_str(answer.payload().expect("a TransactionEvent response").get()).unwrap()
}

fn signed_events_2x(transaction: &str, card: &str) -> Vec<serde_json::Value> {
    use serde_json::json;
    let plan = plan();
    let signed = meter().charge(&plan, &[]).records;
    let last = signed.len() - 1;
    let mut events = Vec::with_capacity(signed.len());
    for (sequence, record) in signed.into_iter().enumerate() {
        let (kind, trigger, context) = if sequence == 0 {
            ("Started", "Authorized", "Transaction.Begin")
        } else if sequence == last {
            ("Ended", "EVDeparted", "Transaction.End")
        } else {
            ("Updated", "MeterValuePeriodic", "Sample.Periodic")
        };
        let instant = at(if sequence == last {
            plan.ended_at
        } else {
            plan.started_at
        });
        let signed = json!({
            "signedMeterData": record,
            "signingMethod": "",
            "encodingMethod": "OCMF",
            "publicKey": "",
        });
        let sample = json!({
            "value": 0, "context": context,
            "measurand": "Energy.Active.Import.Register", "signedMeterValue": signed,
        });
        let mut frame = json!({
            "eventType": kind, "triggerReason": trigger,
            "timestamp": instant, "seqNo": sequence,
            "transactionInfo": {"transactionId": transaction},
            "evse": {"id": 1, "connectorId": 1},
            "meterValue": [{"timestamp": instant, "sampledValue": [sample]}],
        });
        if sequence == 0 {
            frame["idToken"] = json!({"idToken": card, "type": "ISO14443"});
        }
        events.push(frame);
    }
    events
}

/// On a shared journal store a second instance stands by while the writer renews its lease. It
/// takes over once the writer is gone, with everything the writer acknowledged. An instance
/// whose journal another one took stops at its next decision.
// 047-journal-on-factlog/SR-120
// 047-journal-on-factlog/SR-121
// 047-journal-on-factlog/SR-126
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_120_sr_121_a_standby_takes_over_a_dead_writer_and_loses_nothing() {
    let estate = Estate::new("failover");
    let store = format!("file://{}", estate.dir.join("shared").display());
    let mut sections: csmsd::estate::Estate = estate.sections();
    sections.journal = Some(
        serde_json::from_value(serde_json::json!({ "store": store, "lease_seconds": 1 })).unwrap(),
    );
    let start = |sections: csmsd::estate::Estate| {
        csmsd::daemon::run(csmsd::daemon::Options {
            ocpp: "127.0.0.1:0".parse().unwrap(),
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: estate.dir.join("journals/unused"),
            estate: sections,
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("csmsd", "test"),
            clock: emob_service::system_clock(),
        })
    };
    let operator = emob_service::Actor::operator("leitstelle").unwrap();

    let first = start(sections.clone())
        .await
        .expect("the first instance writes");
    first
        .csmsd
        .note(&operator, "CP-1", "Kabel getauscht")
        .expect("a note is a decision");
    let held = first.csmsd.with_journal(|j| j.records().unwrap().len());
    assert!(held >= 1, "a decision was journalled");

    let second = tokio::spawn(start(sections.clone()));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(
        !second.is_finished(),
        "a standby while the writer renews its lease"
    );

    first.kill().await;
    let second = tokio::time::timeout(Duration::from_secs(10), second)
        .await
        .expect("the standby takes over within the lease")
        .unwrap()
        .expect("and starts");
    assert_eq!(
        second.csmsd.with_journal(|j| j.records().unwrap().len()),
        held,
        "nothing the first instance acknowledged is lost"
    );

    // A third claims the journal behind the second's back: the second stops
    // at its next decision.
    let env = env();
    let location = emob_service::journal::Location::parse(&store).of("csmsd");
    let third = emob_service::journal::Store::options()
        .signed(emob_service::head::SigningKey::for_daemon("csmsd", &env).unwrap())
        .sealed(
            Arc::new(emob_service::vault::DataKey::from_env("CSMSD_DATA_KEY", &env).unwrap()),
            "csmsd/journal",
        )
        .at(&location)
        .unwrap();
    assert!(
        second.csmsd.note(&operator, "CP-1", "noch einmal").is_err(),
        "the deposed writer decides nothing"
    );
    assert!(
        second.deposed.load(std::sync::atomic::Ordering::SeqCst),
        "the deposed writer knows it"
    );
    assert!(!second.readiness.is_ready(), "and is no longer ready");
    drop(third);
    second.kill().await;
}

/// The operations listener counts every request under its route template, never the path, which
/// can carry an identifier. The public port serves no probe and no metric.
// 048-stack-conformance/SR-130
// 048-stack-conformance/SR-131
// 048-stack-conformance/SR-132
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_130_metrics_name_routes_never_paths_and_only_on_the_ops_port() {
    let estate = Estate::new("metrics");
    let csmsd = estate.csmsd().await;
    let evse = "DE*EMO*E0001*1";
    let _ = get(&format!("http://{}/p/{evse}", estate.csmsd_http), None).await;
    let _ = get(
        &format!("http://{}/p/04A1B2C3D4E5F6", estate.csmsd_http),
        None,
    )
    .await;
    let _ = get(
        &format!("http://{}/no/such/04A1B2C3D4E5F6", estate.csmsd_http),
        None,
    )
    .await;
    let (status, metrics) = get(&format!("http://{}/metrics", csmsd.ops), None).await;
    assert_eq!(status, 200);
    assert!(metrics.contains("route=\"/p/{evse}\""), "{metrics}");
    assert!(metrics.contains("route=\"unmatched\""), "{metrics}");
    assert!(metrics.contains("emob_http_server_request_duration_seconds_bucket"));
    for raw in [evse, "04A1B2C3D4E5F6", "/no/such"] {
        assert!(!metrics.contains(raw), "a raw path reached a label: {raw}");
    }
    for path in ["/metrics", "/readyz", "/livez"] {
        let (status, _) = get(&format!("http://{}{path}", estate.csmsd_http), None).await;
        assert_eq!(status, 404, "{path} on the public port");
    }
    csmsd.kill().await;
}

/// Whether anything accepts a connection at `addr`.
async fn listening(addr: SocketAddr) -> bool {
    tokio::net::TcpStream::connect(addr).await.is_ok()
}

/// A standby waiting for the writer's lease binds none of its OCPP, public or operations ports
/// until it has taken the journal over; then all three answer.
// 047-journal-on-factlog/SR-121
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_121_a_standby_binds_no_port_until_it_writes() {
    let estate = Estate::new("standby-ports");
    let store = format!("file://{}", estate.dir.join("shared").display());
    let mut sections: csmsd::estate::Estate = estate.sections();
    sections.journal = Some(
        serde_json::from_value(serde_json::json!({ "store": store, "lease_seconds": 1 })).unwrap(),
    );
    let start = |sections: csmsd::estate::Estate,
                 (ocpp, http, ops): (SocketAddr, SocketAddr, SocketAddr)| {
        csmsd::daemon::run(csmsd::daemon::Options {
            ocpp,
            http,
            ops,
            journal: estate.dir.join("journals/unused"),
            estate: sections,
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("csmsd", "test"),
            clock: emob_service::system_clock(),
        })
    };
    let any: SocketAddr = "127.0.0.1:0".parse().unwrap();
    let writer = start(sections.clone(), (any, any, any))
        .await
        .expect("the first instance writes");

    let ports = (free_port(), free_port(), free_port());
    let standby = tokio::spawn(start(sections, ports));
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert!(!standby.is_finished(), "a standby while the writer renews");
    for (name, addr) in [
        ("OCPP", ports.0),
        ("public", ports.1),
        ("operations", ports.2),
    ] {
        assert!(
            !listening(addr).await,
            "the standby's {name} port {addr} is bound"
        );
    }
    let station = MockStation::builder("CP-1")
        .versions([ocpp_kit::Version::V1_6])
        .connect(&format!("ws://{}/ocpp", ports.0))
        .expect("a client");
    let booted = tokio::time::timeout(
        Duration::from_secs(2),
        station.boot(ocpp_kit::Version::V1_6),
    )
    .await;
    assert!(
        !matches!(booted, Ok(Ok(_))),
        "no station boots at a standby"
    );

    writer.kill().await;
    let standby = tokio::time::timeout(Duration::from_secs(10), standby)
        .await
        .expect("the standby takes over within the lease")
        .unwrap()
        .expect("and starts");
    for (name, addr) in [
        ("OCPP", ports.0),
        ("public", ports.1),
        ("operations", ports.2),
    ] {
        assert!(
            listening(addr).await,
            "the writer's {name} port {addr} answers"
        );
    }
    let (status, _) = get(&format!("http://{}/readyz", ports.2), None).await;
    assert_eq!(status, 200, "ready once it writes");
    standby.kill().await;
}

/// A daemon a failed test does not leave running.
struct Killed(std::process::Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The real `csmsd` binary, writing to a shared store, loses the journal to another instance:
/// the station's next Authorize is not accepted, an operator's HTTP decision is not taken, and
/// the process exits 75, so that an orchestrator restarts it as a standby.
// 047-journal-on-factlog/SR-120
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_120_a_deposed_csmsd_refuses_ocpp_and_http_and_exits_non_zero() {
    let estate = Estate::new("deposed-binary");
    let empd = estate.empd().await;
    std::fs::create_dir_all(&estate.dir).unwrap();
    let store = format!("file://{}", estate.dir.join("shared").display());
    let path = estate.dir.join("estate.toml");
    std::fs::write(
        &path,
        format!(
            "{}\n[journal]\nstore = \"{store}\"\nlease_seconds = 1\n",
            estate.text
        ),
    )
    .unwrap();
    let (ocpp, http, ops) = (free_port(), estate.csmsd_http, free_port());
    let values = env();
    let log = std::fs::File::create(estate.dir.join("csmsd.log")).unwrap();
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_csmsd"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .envs(
            [
                "EMOB_WEBHOOK_SECRET",
                "WAREHOUSE_SIGNING_KEY",
                "EMOB_SERVICE_TOKEN",
                "SITED_BETRIEBSHOF_TOKEN",
                "EMPD_DATA_KEY",
                "ROAMD_DATA_KEY",
                "CSMSD_DATA_KEY",
                "BILLD_DATA_KEY",
                "EMOB_PARTNER_DE_MSP_TOKEN_A",
                "CSMSD_SIGNING_KEY",
                "BILLD_SIGNING_KEY",
                "ROAMD_SIGNING_KEY",
                "EMPD_SIGNING_KEY",
            ]
            .map(|name| (name, values(name).expect(name))),
        )
        .env(emob_service::estate::PATH_VARIABLE, &path)
        .env("EMOB_JOURNAL_DIR", estate.dir.join("journals"))
        .env("CSMSD_BIND", ocpp.to_string())
        .env("CSMSD_HTTP_BIND", http.to_string())
        .env("CSMSD_OPS_BIND", ops.to_string())
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .expect("the csmsd binary runs");
    let mut child = Killed(child);
    let mut ready = false;
    for _ in 0..200 {
        if reqwest::get(format!("http://{ops}/readyz"))
            .await
            .is_ok_and(|r| r.status() == 200)
        {
            ready = true;
            break;
        }
        assert!(child.0.try_wait().unwrap().is_none(), "csmsd exited early");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(ready, "csmsd became ready");

    let station = station(ocpp).await;
    let handle = station.handle();
    let before = handle
        .call(v1_6::AuthorizeRequest::new(GOOD_CARD))
        .await
        .expect("the writer answers Authorize");
    assert_eq!(
        before.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted
    );

    // Another instance claims the journal.
    let location = emob_service::journal::Location::parse(&store).of("csmsd");
    let other = emob_service::journal::Store::options()
        .signed(emob_service::head::SigningKey::for_daemon("csmsd", &values).unwrap())
        .sealed(
            Arc::new(emob_service::vault::DataKey::from_env("CSMSD_DATA_KEY", &values).unwrap()),
            "csmsd/journal",
        )
        .at(&location)
        .unwrap();

    let after = handle.call(v1_6::AuthorizeRequest::new(GOOD_CARD)).await;
    assert!(
        !after
            .as_ref()
            .is_ok_and(|a| a.id_tag_info.status == v1_6::AuthorizationStatus::Accepted),
        "a deposed writer accepts no card: {after:?}"
    );
    let noted = reqwest::Client::new()
        .post(format!("http://{http}/v1/csmsd/stations/CP-1/notes"))
        .bearer_auth(operator())
        .json(&serde_json::json!({ "text": "nach der Übernahme" }))
        .send()
        .await;
    assert!(
        !noted.as_ref().is_ok_and(|r| r.status().is_success()),
        "a deposed writer takes no HTTP decision: {noted:?}"
    );

    let mut exit = None;
    // It stops at once and exits after the drain window, while the station
    // is still connected.
    for _ in 0..1200 {
        if let Some(status) = child.0.try_wait().unwrap() {
            exit = Some(status);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let Some(exit) = exit else {
        panic!(
            "a deposed csmsd kept running: {}",
            std::fs::read_to_string(estate.dir.join("csmsd.log")).unwrap_or_default()
        );
    };
    assert_eq!(
        exit.code(),
        Some(75),
        "{}",
        std::fs::read_to_string(estate.dir.join("csmsd.log")).unwrap_or_default()
    );
    drop(other);
    empd.kill().await;
}

/// A 2.1 station's own terminal takes the card `[AFIR Art. 5(1)]`. The session starts without a
/// provider and settles ad hoc, and the settlement is journalled once. Its answer carries the
/// receipt link, and the receipt shows what the card paid. The two certificate calls get a
/// defined `Failed`, not a protocol error.
// 053-afir-2027-at-the-station/SR-404
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_card_paid_at_the_station_settles_and_its_receipt_shows_the_payment() {
    use serde_json::json;

    let mut estate = Estate::new("card-payment");
    estate.text = estate
        .text
        .replace(
            "http://127.0.0.1:9001",
            &format!("http://{}", estate.csmsd_http),
        )
        .replace("ocpp = \"1.6\"", "ocpp = \"2.1\"");
    let csmsd = estate.csmsd().await;
    let station = station_2x(csmsd.ocpp, ocpp_kit::Version::V2_1).await;

    let mut frames = signed_events_2x("card", "PSP-4711");
    frames[0]["idToken"] = json!({"idToken": "PSP-4711", "type": "DirectPayment"});
    let started = tx_2x(&station, &frames[0]).await;
    assert_eq!(started["idTokenInfo"]["status"], "Accepted", "{started}");
    for frame in &frames[1..] {
        tx_2x(&station, frame).await;
    }
    assert_eq!(csmsd.csmsd.settled(), 1, "{:?}", csmsd.csmsd.outcomes());

    let settlement = json!({
        "pspRef": "PSP-4711", "status": "Settled", "settlementAmount": 1.23,
        "settlementTime": at(plan().ended_at), "transactionId": "card",
    });
    let mut answers = Vec::new();
    for _ in 0..2 {
        answers.push(call_2x(&station, "NotifySettlement", &settlement).await);
    }
    assert_eq!(answers[0], answers[1], "a repeat gets the same answer");
    let url = answers[0]["receiptUrl"].as_str().expect("a receipt link");
    let paid = csmsd.csmsd.with_state(|state| state.payments.len());
    assert_eq!(paid, 1, "journalled once");
    let page = reqwest::get(format!("{url}?lang=en"))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(page.contains("Paid by card"), "{page}");

    for (action, reason) in [
        ("Get15118EVCertificate", "NoContractService"),
        ("GetCertificateStatus", "NoOCSPResponder"),
    ] {
        let payload = if action == "GetCertificateStatus" {
            json!({"ocspRequestData": {"hashAlgorithm": "SHA256", "issuerNameHash": "00",
                   "issuerKeyHash": "00", "serialNumber": "01", "responderURL": "http://ocsp.example"}})
        } else {
            json!({"iso15118SchemaVersion": "urn:iso:std:iso:15118:-20:CommonMessages",
                   "action": "Install", "exiRequest": "AA=="})
        };
        let answer = call_2x(&station, action, &payload).await;
        assert_eq!(answer["status"], "Failed", "{action}: {answer}");
        assert_eq!(answer["statusInfo"]["reasonCode"], reason);
    }
    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
}

async fn call_2x(
    station: &MockStation,
    action: &str,
    payload: &serde_json::Value,
) -> serde_json::Value {
    let raw = serde_json::value::RawValue::from_string(payload.to_string()).unwrap();
    let answer = station
        .handle()
        .call_raw(action, raw, ocpp_kit::engine::CallOptions::default())
        .await
        .unwrap();
    serde_json::from_str(answer.payload().expect("a response").get()).unwrap()
}

// ── a start on a feeder ───────────────────────────────────────────

/// A 2.0.1 station that answers `RequestStartTransaction` with `status` when the
/// request carries a charging profile and `Accepted` when it does not; every start
/// request it saw, as JSON.
async fn starting_station(
    ocpp: SocketAddr,
    identity: &str,
    with_profile: &'static str,
) -> (MockStation, Arc<Mutex<Vec<serde_json::Value>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let station = MockStation::builder(identity)
        .versions([ocpp_kit::Version::V2_0_1])
        .answer(move |_, request| {
            let body = match request.action.as_str() {
                "RequestStartTransaction" => {
                    let payload: serde_json::Value =
                        serde_json::from_str(request.payload.get()).unwrap();
                    let profiled = payload.get("chargingProfile").is_some();
                    recorded.lock().unwrap().push(payload);
                    if profiled && with_profile == "Rejected" {
                        r#"{"status":"Rejected","statusInfo":{"reasonCode":"InvalidProfile"}}"#
                    } else {
                        r#"{"status":"Accepted"}"#
                    }
                }
                other => return Err(ocpp_kit::rpc::CallError::not_supported(other)),
            };
            ocpp_kit::RawValue::from_string(body.to_owned())
                .map_err(|e| ocpp_kit::rpc::CallError::internal(e.to_string()))
        })
        .connect(&format!("ws://{ocpp}/ocpp"))
        .expect("a station");
    station
        .boot(ocpp_kit::Version::V2_0_1)
        .await
        .expect("the CSMS answers a boot");
    (station, seen)
}

/// The demo estate with CP-1 and a second station, CP-2, on 2.0.1, both on feeder
/// F1 rated `rating_kw` with no margin.
fn on_a_feeder(estate: &Estate, rating_kw: &str) -> csmsd::estate::Estate {
    let mut sections: csmsd::estate::Estate = estate.sections();
    sections.stations[0].ocpp = emob_service::estate::Ocpp::V2_0_1;
    let mut second = sections.stations[0].clone();
    second.identity = "CP-2".into();
    second.evse = "DE*ABC*E00002".parse().unwrap();
    sections.stations.push(second);
    sections.feeders = vec![
        serde_json::from_value(serde_json::json!({
            "id": "F1", "rating_kw": rating_kw, "margin_percent": 0,
            "delay_seconds": 600, "stations": ["CP-1", "CP-2"],
        }))
        .unwrap(),
    ];
    sections
}

async fn remote_start(csmsd: &csmsd::daemon::Running, identity: &str) -> (u16, serde_json::Value) {
    send(
        reqwest::Method::POST,
        &format!("http://{}/v1/csmsd/stations/{identity}/start", csmsd.http),
        Some("service-token"),
        serde_json::json!({ "uid": GOOD_CARD, "partner": "DE*EMT" }),
    )
    .await
}

/// A station that cannot accept the start's charging profile answers `Rejected`
/// `[OCPP 2.0.1 F01.FR.26]`: the CSMS passes the word and the reason code on, and the
/// feeder no longer holds power for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_start_whose_profile_the_station_refuses_is_rejected_and_holds_nothing() {
    let estate = Estate::new("feeder-refused");
    let csmsd = estate.csmsd_with(on_a_feeder(&estate, "152")).await;
    let (station, seen) = starting_station(csmsd.ocpp, "CP-1", "Rejected").await;

    let (status, said) = remote_start(&csmsd, "CP-1").await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(said["status"], "Rejected", "{said}");
    assert_eq!(said["reason_code"], "InvalidProfile", "{said}");

    // What was asked: a TxProfile without a transaction id [F01.FR.09, F01.FR.11],
    // 150 kW (the EVSE's rating, under the feeder's 152), after the drawn delay.
    let asked = seen.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    let profile = &asked[0]["chargingProfile"];
    assert_eq!(profile["chargingProfilePurpose"], "TxProfile", "{profile}");
    assert!(profile.get("transactionId").is_none(), "{profile}");
    let periods = &profile["chargingSchedule"][0]["chargingSchedulePeriod"];
    let last = periods.as_array().unwrap().last().unwrap();
    assert_eq!(last["limit"].to_string(), "150000", "{profile}");
    let delay = last["startPeriod"].as_i64().unwrap();
    assert!((0..=600).contains(&delay), "{profile}");

    assert!(
        csmsd.csmsd.with_state(|state| state.admitted.is_empty()),
        "a refused start holds nothing on the feeder"
    );
    assert!(
        csmsd.csmsd.with_state(|state| state.inflight.is_empty()),
        "and opened no session"
    );
    station.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
}

/// The feeder's admissions are facts: a restarted CSMS holds the same power, and a
/// second start whose 6 A floor does not fit in what is left is refused with it named.
// OCA TC_K_37_CSMS
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_feeder_holds_its_admissions_across_a_restart() {
    let estate = Estate::new("feeder-restart");
    let sections = on_a_feeder(&estate, "152");
    let csmsd = estate.csmsd_with(sections.clone()).await;
    let (one, asked) = starting_station(csmsd.ocpp, "CP-1", "Accepted").await;
    let (status, said) = remote_start(&csmsd, "CP-1").await;
    assert_eq!(
        (status, said["status"].as_str()),
        (200, Some("Accepted")),
        "{said}"
    );
    // The start carried its profile: purpose TxProfile, no transaction id, a relative
    // schedule, so no startSchedule [F01.FR.08, F01.FR.09, F01.FR.11].
    let profile = asked.lock().unwrap()[0]["chargingProfile"].clone();
    assert_eq!(profile["chargingProfilePurpose"], "TxProfile", "{profile}");
    assert_eq!(profile["chargingProfileKind"], "Relative", "{profile}");
    assert!(profile.get("transactionId").is_none(), "{profile}");
    assert!(
        profile["chargingSchedule"][0]
            .get("startSchedule")
            .is_none(),
        "{profile}"
    );
    one.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;

    let csmsd = estate.csmsd_with(sections).await;
    assert!(
        csmsd
            .csmsd
            .with_state(|state| state.admitted.contains_key("CP-1")),
        "the admission is read back from the journal"
    );
    let (two, seen) = starting_station(csmsd.ocpp, "CP-2", "Accepted").await;
    let (status, said) = remote_start(&csmsd, "CP-2").await;
    assert_eq!(status, 409, "{said}");
    assert_eq!(said["field"], "feeder", "{said}");
    assert!(
        said["reason"]
            .as_str()
            .unwrap()
            .contains("2 kW free, 4.14 kW needed"),
        "{said}"
    );
    assert!(seen.lock().unwrap().is_empty(), "the station was not asked");
    two.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
}
