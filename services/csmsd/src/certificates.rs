//! Station certificates: read at admission, signed on request.
//!
//! A station asks for a certificate with `SignCertificate` on its own
//! authenticated connection and is answered with `CertificateSigned`
//! `[OCPP 2.0.1 Part 2 §A02]`, in OCPP 1.6 with the messages of the security
//! whitepaper. `csmsd` takes the public key from the request and nothing else:
//! the certificate names the identity the station authenticated as.
//!
//! OCA-SecAdv-2026-001 recommends P-384 in place of P-256. A P-256 request is
//! still signed, because some stations can make no other, and the desk lists
//! the stations that use one; `[csms] p384_only` ends that.

use std::path::Path;

use emob_service::estate::{Csms, EstateError, Ocpp};
use ocpp_kit::transport::{ClientTls, Handle};
use ocpp_kit::{v1_6, v2_0_1, v2_1};
use rcgen::{
    CertificateParams, DistinguishedName, DnType, DnValue, ExtendedKeyUsagePurpose, Issuer,
    KeyPair, KeyUsagePurpose, PublicKeyData, SerialNumber, SignatureAlgorithm,
};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, CertificateSigningRequestDer};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use x509_parser::oid_registry::{OID_EC_P256, OID_NIST_EC_P384, OID_NIST_EC_P521};
use x509_parser::prelude::{
    FromDer as _, SubjectPublicKeyInfo, X509Certificate, X509CertificationRequest, X509Name,
};

use crate::display::{TIMEOUT, failure_name, wire};

/// The curve station certificates should be on.
pub const P384: &str = "P-384";
/// The curve being left behind.
pub const P256: &str = "P-256";

/// How long before its expiry a certificate is listed on the desk.
pub const RENEW_BEFORE: time::Duration = time::Duration::days(30);

/// The most certificates one station is signed in a day.
pub const PER_DAY: usize = 10;

/// What a certificate says that the operator has to know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationCertificate {
    /// The key's curve (`P-384`), or `RSA`.
    pub key: String,
    /// The serial number, in hex.
    pub serial: String,
    /// When it expires.
    #[serde(with = "time::serde::rfc3339")]
    pub expires: OffsetDateTime,
}

/// The certificate a station presented, and the last Common Name in it. The
/// handshake has verified it against `client_ca`; this only reads it.
#[must_use]
pub fn read(der: &[u8]) -> Option<(String, StationCertificate)> {
    let (_, certificate) = X509Certificate::from_der(der).ok()?;
    let name = common_name(certificate.subject())?;
    Some((name, describe(&certificate)))
}

fn describe(certificate: &X509Certificate<'_>) -> StationCertificate {
    StationCertificate {
        key: curve(certificate.public_key()).unwrap_or("RSA").to_owned(),
        serial: hex::encode(certificate.raw_serial()),
        expires: certificate.validity().not_after.to_datetime(),
    }
}

fn common_name(name: &X509Name<'_>) -> Option<String> {
    let last = name.iter_common_name().last()?;
    last.as_str().ok().map(ToOwned::to_owned)
}

fn curve(key: &SubjectPublicKeyInfo<'_>) -> Option<&'static str> {
    let oid = key.algorithm.parameters.as_ref()?.as_oid().ok()?;
    [
        (OID_EC_P256, P256),
        (OID_NIST_EC_P384, P384),
        (OID_NIST_EC_P521, "P-521"),
    ]
    .into_iter()
    .find_map(|(known, name)| (known == oid).then_some(name))
}

/// The key a request asks a certificate for.
struct RequestedKey {
    point: Vec<u8>,
    algorithm: &'static SignatureAlgorithm,
}

impl PublicKeyData for RequestedKey {
    fn der_bytes(&self) -> &[u8] {
        &self.point
    }

    fn algorithm(&self) -> &'static SignatureAlgorithm {
        self.algorithm
    }
}

/// A certificate signed for a station.
#[derive(Debug, Clone)]
pub struct Signed {
    /// It and the CA that signed it, PEM, as `CertificateSigned` carries them.
    pub chain: String,
    /// What it says.
    pub certificate: StationCertificate,
}

/// `[csms.station_ca]`: the CA `csmsd` signs station certificates with.
pub struct StationCa {
    issuer: Issuer<'static, KeyPair>,
    certificate: String,
    /// The operator's name, as the CA carries it.
    organisation: Option<String>,
    expires: OffsetDateTime,
    lifetime: time::Duration,
    p384_only: bool,
}

impl core::fmt::Debug for StationCa {
    /// Never the key.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StationCa")
            .field("organisation", &self.organisation)
            .field("expires", &self.expires)
            .finish_non_exhaustive()
    }
}

impl StationCa {
    /// The estate's station CA, when it names one, checked by signing a
    /// certificate and verifying it the way the listener will.
    ///
    /// # Errors
    ///
    /// [`EstateError::Invalid`] naming the key: a file that cannot be read, a
    /// key that is not the certificate's, an expired CA, or one whose
    /// certificates `client_ca` does not admit.
    pub fn from_estate(csms: &Csms, now: OffsetDateTime) -> Result<Option<Self>, EstateError> {
        let Some(named) = &csms.station_ca else {
            return Ok(None);
        };
        let invalid = |field: &str, reason: String| EstateError::Invalid {
            key: format!("csms.{field}"),
            reason,
        };
        let text = |field: &str, path: &Path| {
            let path = csms.path(path);
            std::fs::read_to_string(&path)
                .map_err(|error| invalid(field, format!("{}: {error}", path.display())))
        };
        let Some(roots) = &csms.client_ca else {
            return Err(invalid(
                "client_ca",
                "station_ca signs certificates and no client_ca admits them".to_owned(),
            ));
        };
        let roots = text("client_ca", roots)?;
        let certificate = text("station_ca.cert", &named.cert)?;
        let key = KeyPair::from_pem(&text("station_ca.key", &named.key)?)
            // The library's error names no key material.
            .map_err(|error| invalid("station_ca.key", error.to_string()))?;
        let refused = |why: String| invalid("station_ca.cert", why);
        let der = CertificateDer::from_pem_slice(certificate.as_bytes())
            .map_err(|error| refused(error.to_string()))?;
        let (_, parsed) =
            X509Certificate::from_der(&der).map_err(|error| refused(error.to_string()))?;
        if parsed.public_key().subject_public_key.data.as_ref() != key.der_bytes() {
            return Err(invalid(
                "station_ca.key",
                "is not the key of station_ca.cert".to_owned(),
            ));
        }
        let ca = Self {
            organisation: parsed
                .subject()
                .iter_organization()
                .next()
                .and_then(|name| name.as_str().ok())
                .map(ToOwned::to_owned),
            expires: parsed.validity().not_after.to_datetime(),
            lifetime: time::Duration::days(i64::from(named.days)),
            p384_only: csms.p384_only,
            issuer: Issuer::from_ca_cert_der(&der, key)
                .map_err(|error| refused(error.to_string()))?,
            certificate: certificate.clone(),
        };
        if ca.lifetime <= RENEW_BEFORE {
            return Err(invalid(
                "station_ca.days",
                "must be more than 30: a certificate is due for renewal 30 days before it expires"
                    .to_owned(),
            ));
        }
        let probe = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384)
            .map_err(|error| refused(error.to_string()))?;
        let signed = ca.issue("probe", &probe, P384, now).map_err(refused)?;
        ClientTls::builder()
            .webpki_roots()
            .build()
            .and_then(|tls| {
                tls.verify_station_certificate(signed.chain.as_bytes(), roots.as_bytes())
            })
            .map_err(|error| {
                refused(format!(
                    "client_ca does not admit what it signs ({error}); name a CA below client_ca"
                ))
            })?;
        Ok(Some(ca))
    }

    /// Sign the key in `csr` for the station `identity`, which says its serial
    /// number is `serial`.
    ///
    /// # Errors
    ///
    /// Why the request is refused: it does not parse, its signature is not by
    /// its own key, it names somebody else, or its key is on a curve
    /// this CA does not sign.
    pub fn sign(
        &self,
        identity: &str,
        serial: Option<&str>,
        csr: &str,
        now: OffsetDateTime,
    ) -> Result<Signed, String> {
        let der = CertificateSigningRequestDer::from_pem_slice(csr.as_bytes())
            .map_err(|_| "not a PEM certificate request".to_owned())?;
        let (_, request) = X509CertificationRequest::from_der(&der)
            .map_err(|_| "not a certificate request".to_owned())?;
        let info = &request.certification_request_info;
        let (key, algorithm) = match curve(&info.subject_pki) {
            Some(P384) => (P384, &rcgen::PKCS_ECDSA_P384_SHA384),
            Some(P256) if !self.p384_only => (P256, &rcgen::PKCS_ECDSA_P256_SHA256),
            Some(P256) => return Err("the key is on P-256 and p384_only is set".to_owned()),
            _ => return Err("the key is on neither P-384 nor P-256".to_owned()),
        };
        request
            .verify_signature()
            .map_err(|_| "the request is not signed by its own key".to_owned())?;
        // The identity it authenticated as, or its serial number
        // `[OCPP 2.0.1 Part 2 A00.FR.511]`.
        let named = common_name(&info.subject);
        if named.as_deref() != Some(identity) && (named.is_none() || named.as_deref() != serial) {
            return Err("the request names another station".to_owned());
        }
        let requested = RequestedKey {
            point: info.subject_pki.subject_public_key.data.to_vec(),
            algorithm,
        };
        self.issue(identity, &requested, key, now)
    }

    fn issue(
        &self,
        identity: &str,
        requested: &impl PublicKeyData,
        key: &str,
        now: OffsetDateTime,
    ) -> Result<Signed, String> {
        if now >= self.expires {
            return Err(format!("the station CA expired on {}", self.expires.date()));
        }
        let mut serial = [0_u8; 16];
        aws_lc_rs::rand::fill(&mut serial).map_err(|_| "the system RNG failed".to_owned())?;
        // Positive and without a leading zero `[RFC 5280 §4.1.2.2]`.
        serial[0] = (serial[0] & 0x7f) | 0x40;
        let mut params = CertificateParams::default();
        let mut subject = DistinguishedName::new();
        if let Some(name) = &self.organisation {
            subject.push(DnType::OrganizationName, DnValue::Utf8String(name.clone()));
        }
        subject.push(DnType::CommonName, DnValue::Utf8String(identity.to_owned()));
        params.distinguished_name = subject;
        params.serial_number = Some(SerialNumber::from_slice(&serial));
        // A station's clock may run behind.
        params.not_before = now - time::Duration::hours(1);
        params.not_after = (now + self.lifetime).min(self.expires);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        params.use_authority_key_identifier_extension = true;
        let expires = params
            .not_after
            .replace_nanosecond(0)
            .unwrap_or(params.not_after);
        let signed = params
            .signed_by(requested, &self.issuer)
            .map_err(|error| error.to_string())?;
        Ok(Signed {
            chain: format!("{}{}", signed.pem(), self.certificate),
            certificate: StationCertificate {
                key: key.to_owned(),
                serial: hex::encode(serial),
                expires,
            },
        })
    }
}

/// How a certificate goes to the station that asked: the request it answers.
#[derive(Debug, Clone, Copy)]
pub enum Reply {
    /// OCPP 1.6 with the security whitepaper's messages.
    V1_6,
    /// OCPP 2.0.1.
    V2_0_1,
    /// OCPP 2.1, with the `requestId` the station gave.
    V2_1(Option<i32>),
}

/// Send `chain` and give the station's word for it.
///
/// # Errors
///
/// No answer, or a `CALLERROR`.
pub async fn send(session: &Handle, reply: Reply, chain: String) -> Result<String, String> {
    let answer = async {
        match reply {
            Reply::V1_6 => session
                .call(v1_6::CertificateSignedRequest::new(chain))
                .await
                .map(|answer| wire(&answer.status)),
            Reply::V2_0_1 => session
                .call(
                    v2_0_1::CertificateSignedRequest::new(chain).with_certificate_type(
                        v2_0_1::CertificateSigningUse::ChargingStationCertificate,
                    ),
                )
                .await
                .map(|answer| wire(&answer.status)),
            Reply::V2_1(id) => {
                let mut request = v2_1::CertificateSignedRequest::new(chain)
                    .with_certificate_type(v2_1::CertificateSigningUse::ChargingStationCertificate);
                request.request_id = id;
                session
                    .call(request)
                    .await
                    .map(|answer| wire(&answer.status))
            }
        }
    };
    said(tokio::time::timeout(TIMEOUT, answer).await)
}

/// Ask a station to request a new certificate; its word.
///
/// # Errors
///
/// No answer, or a `CALLERROR`.
pub async fn ask(session: &Handle, ocpp: Ocpp) -> Result<String, String> {
    let answer = async {
        match ocpp {
            Ocpp::V1_6 => session
                .call(v1_6::ExtendedTriggerMessageRequest::new(
                    v1_6::ExtendedMessageTrigger::SignChargePointCertificate,
                ))
                .await
                .map(|answer| wire(&answer.status)),
            Ocpp::V2_0_1 => session
                .call(v2_0_1::TriggerMessageRequest::new(
                    v2_0_1::MessageTrigger::SignChargingStationCertificate,
                ))
                .await
                .map(|answer| wire(&answer.status)),
            Ocpp::V2_1 => session
                .call(v2_1::TriggerMessageRequest::new(
                    v2_1::MessageTrigger::SignChargingStationCertificate,
                ))
                .await
                .map(|answer| wire(&answer.status)),
        }
    };
    said(tokio::time::timeout(TIMEOUT, answer).await)
}

fn said(
    answer: Result<Result<String, ocpp_kit::engine::CallFailure>, tokio::time::error::Elapsed>,
) -> Result<String, String> {
    match answer {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(failure)) => Err(failure_name(&failure).to_owned()),
        Err(_) => Err("no answer".to_owned()),
    }
}
