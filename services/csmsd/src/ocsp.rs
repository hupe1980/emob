//! OCPP's `GetCertificateStatus`, relayed to an OCSP responder the estate
//! names (spec 054).
//!
//! A station that staples OCSP responses to its ISO 15118 handshake asks the
//! CSMS for them `[OCPP 2.0.1 Part 2 §M06]`. `csmsd` builds the RFC 6960
//! request from the station's `OCSPRequestData` with
//! `iso15118::pnc::pki::CertId`, POSTs it, and returns the DER base64-encoded.
//! It does not judge the answer: the vehicle checks who signed it and how long
//! it is good for `[V2G2-875]`, under -20 alike. `csmsd` checks only that the
//! bytes are an OCSP response.
//!
//! # Only to responders the estate names
//!
//! The station chooses `responderURL`. Relayed anywhere, it would let a station
//! make `csmsd` send requests to hosts inside its network. So `csmsd` sends only
//! to a URL that a `[[csms.plug_and_charge]]` pool lists under `ocsp`. It
//! follows no redirect, waits at most five seconds, and reads no more than the
//! station's `ocspResult` can carry.

use base64::Engine as _;
use iso15118::pnc::pki::{CertId, HashAlgorithm, OcspResponse};
use std::time::Duration;

/// How long a responder may take.
const TIMEOUT: Duration = Duration::from_secs(5);

/// Why a status request was not answered: the OCPP `StatusInfo` reason code and
/// the sentence beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The `reasonCode`.
    pub code: &'static str,
    /// The `additionalInfo`.
    pub reason: String,
}

impl Failure {
    fn new(code: &'static str, reason: impl Into<String>) -> Self {
        // OCPP's `additionalInfo` holds 512 characters.
        let reason: String = reason.into().chars().take(512).collect();
        Self { code, reason }
    }
}

/// The OCSP responders `csmsd` relays to, and the client it relays with.
#[derive(Debug, Clone)]
pub struct Responders {
    allowed: Vec<reqwest::Url>,
    client: reqwest::Client,
}

impl Default for Responders {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl Responders {
    /// Relay to exactly `allowed`.
    ///
    /// # Panics
    ///
    /// When the TLS backend cannot start, as `reqwest::Client::new` does.
    #[must_use]
    pub fn new(allowed: Vec<reqwest::Url>) -> Self {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .build()
            .expect("the HTTP client starts");
        Self { allowed, client }
    }

    /// Whether any responder is named.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.allowed.is_empty()
    }

    /// The responder `url` names, when the estate names it.
    ///
    /// # Errors
    ///
    /// `ResponderNotAllowed` naming the URL, or `NoOCSPResponder` when no
    /// pool names one.
    pub fn allowed(&self, url: &str) -> Result<&reqwest::Url, Failure> {
        if self.allowed.is_empty() {
            return Err(Failure::new(
                "NoOCSPResponder",
                "no [[csms.plug_and_charge]] pool names an ocsp responder",
            ));
        }
        let wanted = reqwest::Url::parse(url.trim()).map_err(|error| {
            Failure::new(
                "ResponderNotAllowed",
                format!("responderURL {url:?}: {error}"),
            )
        })?;
        self.allowed
            .iter()
            .find(|allowed| **allowed == wanted)
            .ok_or_else(|| {
                Failure::new(
                    "ResponderNotAllowed",
                    format!("responderURL {url:?} is not named by any pool"),
                )
            })
    }

    /// Ask `responder` about `id`; the response DER, base64-encoded, at most
    /// `max_len` characters.
    ///
    /// # Errors
    ///
    /// `ResponderUnreachable` when the responder cannot be reached or answers
    /// other than 2xx (a redirect included), `BadResponse` when the body is not
    /// an OCSP response or does not fit `max_len`, `ResponderRefused` when the
    /// response is not `successful`.
    pub async fn ask(
        &self,
        responder: &reqwest::Url,
        id: &CertId,
        max_len: usize,
    ) -> Result<String, Failure> {
        let unreachable = |error: &dyn std::fmt::Display| {
            Failure::new("ResponderUnreachable", format!("{responder}: {error}"))
        };
        let mut response = self
            .client
            .post(responder.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/ocsp-request")
            .header(reqwest::header::ACCEPT, "application/ocsp-response")
            .body(id.to_request())
            .send()
            .await
            .map_err(|error| unreachable(&error))?;
        if !response.status().is_success() {
            return Err(unreachable(&response.status()));
        }
        // Base64 is four characters for three bytes.
        let max_der = max_len / 4 * 3;
        let mut der = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|error| unreachable(&error))?
        {
            der.extend_from_slice(&chunk);
            if der.len() > max_der {
                return Err(Failure::new(
                    "BadResponse",
                    format!(
                        "{responder} answered more than the {max_der} bytes ocspResult carries"
                    ),
                ));
            }
        }
        let parsed = OcspResponse::parse(&der).map_err(|error| {
            Failure::new(
                "BadResponse",
                format!("{responder} answered no OCSP response: {error}"),
            )
        })?;
        if parsed.status() != 0 {
            // malformedRequest(1) internalError(2) tryLater(3) sigRequired(5)
            // unauthorized(6): nothing a vehicle could check.
            return Err(Failure::new(
                "ResponderRefused",
                format!("{responder} answered responseStatus {}", parsed.status()),
            ));
        }
        Ok(base64::engine::general_purpose::STANDARD.encode(der))
    }
}

/// A station's `OCSPRequestData`: the responder, the hash algorithm as OCPP
/// spells it, and the two hashes and the serial in hex.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    /// `responderURL`.
    pub responder: &'a str,
    /// `hashAlgorithm`.
    pub hash: &'a str,
    /// `issuerNameHash`.
    pub issuer_name_hash: &'a str,
    /// `issuerKeyHash`.
    pub issuer_key_hash: &'a str,
    /// `serialNumber`.
    pub serial: &'a str,
}

impl Request<'_> {
    /// The `CertID` it names.
    ///
    /// # Errors
    ///
    /// `BadRequestData` naming the field that is not what it should be.
    pub fn cert_id(&self) -> Result<CertId, Failure> {
        cert_id(
            self.hash,
            self.issuer_name_hash,
            self.issuer_key_hash,
            self.serial,
        )
    }
}

/// The `CertID` a station's `OCSPRequestData` names: the hash algorithm as
/// OCPP spells it, and the two hashes and the serial in hex.
///
/// # Errors
///
/// `BadRequestData` naming the field that is not what it should be.
pub fn cert_id(
    hash: &str,
    issuer_name_hash: &str,
    issuer_key_hash: &str,
    serial: &str,
) -> Result<CertId, Failure> {
    let bad = |reason: String| Failure::new("BadRequestData", reason);
    let algorithm = match hash {
        "SHA256" => HashAlgorithm::Sha256,
        "SHA384" => HashAlgorithm::Sha384,
        "SHA512" => HashAlgorithm::Sha512,
        other => {
            return Err(bad(format!(
                "hashAlgorithm {other:?} is not SHA256, SHA384 or SHA512"
            )));
        }
    };
    let decode = |field: &str, value: &str| {
        // OCPP's serial is hex; some stations send an odd number of digits.
        let even = if value.len() % 2 == 1 {
            format!("0{value}")
        } else {
            value.to_owned()
        };
        hex::decode(even).map_err(|error| bad(format!("{field} {value:?} is not hex: {error}")))
    };
    CertId::new(
        algorithm,
        &decode("issuerNameHash", issuer_name_hash)?,
        &decode("issuerKeyHash", issuer_key_hash)?,
        &decode("serialNumber", serial)?,
    )
    .map_err(|error| bad(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn responders(urls: &[&str]) -> Responders {
        Responders::new(urls.iter().map(|url| url.parse().unwrap()).collect())
    }

    #[test]
    fn a_station_chosen_responder_is_refused_unless_a_pool_names_it() {
        let named = responders(&["http://ocsp.pool.example/"]);
        assert!(
            named.allowed("HTTP://OCSP.pool.example").is_ok(),
            "normalised"
        );
        let refused = named.allowed("http://169.254.169.254/latest").unwrap_err();
        assert_eq!(refused.code, "ResponderNotAllowed");
        assert!(
            refused.reason.contains("169.254.169.254"),
            "{}",
            refused.reason
        );
        assert_eq!(
            Responders::default()
                .allowed("http://ocsp.pool.example/")
                .unwrap_err()
                .code,
            "NoOCSPResponder"
        );
    }

    #[test]
    fn the_request_data_becomes_the_rfc_6960_request() {
        let id = cert_id("SHA256", &"11".repeat(32), &"22".repeat(32), "80").unwrap();
        assert_eq!(id.serial(), [0x00, 0x80]);
        assert_eq!(id.to_request().len(), 97);
        assert!(
            cert_id("SHA256", "11", &"22".repeat(32), "01")
                .unwrap_err()
                .reason
                .contains("hash")
        );
        assert!(
            cert_id("MD5", "", "", "")
                .unwrap_err()
                .reason
                .contains("MD5")
        );
        assert!(
            cert_id("SHA256", &"11".repeat(32), &"22".repeat(32), "zz")
                .unwrap_err()
                .reason
                .contains("serialNumber")
        );
        assert_eq!(
            cert_id("SHA256", &"11".repeat(32), &"22".repeat(32), "abc")
                .unwrap()
                .serial(),
            [0x0a, 0xbc]
        );
    }

    /// A responder on a loopback port: answers `status` and `body`, and hands
    /// back what it was sent.
    async fn responder(
        status: u16,
        body: Vec<u8>,
    ) -> (
        reqwest::Url,
        tokio::sync::mpsc::UnboundedReceiver<(String, Vec<u8>)>,
    ) {
        let (sent, seen) = tokio::sync::mpsc::unbounded_channel();
        let app = axum::Router::new().fallback(
            move |headers: axum::http::HeaderMap, got: axum::body::Bytes| {
                let sent = sent.clone();
                let body = body.clone();
                async move {
                    let kind = headers
                        .get("content-type")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    sent.send((kind, got.to_vec())).unwrap();
                    let mut response = axum::response::Response::new(axum::body::Body::from(body));
                    *response.status_mut() = axum::http::StatusCode::from_u16(status).unwrap();
                    response
                        .headers_mut()
                        .insert("location", "http://169.254.169.254/".parse().unwrap());
                    response
                }
            },
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/ocsp", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        (url.parse().unwrap(), seen)
    }

    /// The station's `OCSPRequestData` for the fixture leaf.
    fn fixture_id() -> CertId {
        cert_id(
            "SHA256",
            "cf77e7204c7bd7914b2808022797f94886601f0bf26c5c1d2321c3d8cb936a2e",
            "D235BB2EAC941CFF41E4C02C4897B60280FA61927762796B4ECA8DA3693CC184",
            "4711",
        )
        .unwrap()
    }

    const GOOD: &[u8] = include_bytes!("../tests/fixtures/ocsp/good.der");

    // 054-ocsp-relay/SR-405
    #[tokio::test]
    async fn the_station_gets_the_responders_answer_as_ocpp_carries_it() {
        let (url, mut seen) = responder(200, GOOD.to_vec()).await;
        let relay = Responders::new(vec![url.clone()]);
        let id = fixture_id();
        let result = relay
            .ask(relay.allowed(url.as_str()).unwrap(), &id, 5500)
            .await
            .unwrap();
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(result)
                .unwrap(),
            GOOD
        );
        let (kind, body) = seen.recv().await.unwrap();
        assert_eq!(kind, "application/ocsp-request");
        assert_eq!(
            body,
            include_bytes!("../tests/fixtures/ocsp/request.der"),
            "what openssl sends"
        );
    }

    // 054-ocsp-relay/SR-406
    #[tokio::test]
    async fn a_responder_that_redirects_refuses_or_answers_junk_is_not_relayed() {
        let id = fixture_id();
        for (status, body, code) in [
            (302, Vec::new(), "ResponderUnreachable"),
            (200, vec![0x30, 0x03, 0x0a, 0x01, 0x03], "ResponderRefused"),
            (200, b"<html>".to_vec(), "BadResponse"),
            (200, GOOD.to_vec(), "BadResponse"),
        ] {
            let (url, _seen) = responder(status, body).await;
            let relay = Responders::new(vec![url.clone()]);
            // The last case: a good response that 2.0.1's 5500 characters
            // would hold, refused at a smaller bound.
            let max = if code == "BadResponse" && status == 200 {
                400
            } else {
                5500
            };
            let failure = relay.ask(&url, &id, max).await.unwrap_err();
            assert_eq!(failure.code, code, "{status}: {}", failure.reason);
        }
    }
}
