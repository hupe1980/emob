//! What a service holds an agent to before it acts on its call: who asked, how
//! often, and whether a person paused it.
//!
//! # Every call is signed by the agent itself
//!
//! The bearer token says who may call. The signature says who did, and what
//! exactly: an agent signs each call with its own Ed25519 key, the estate names
//! the public half (`[[agents]] public_key`), and the service keeps the
//! [`Proof`] in the fact. No service holds a private key, so none could have
//! made the record itself.
//!
//! It is one profile of HTTP Message Signatures `[RFC 9421]` with the body bound
//! by `Content-Digest` `[RFC 9530]`:
//!
//! ```text
//! Idempotency-Key: 7f3a…
//! Content-Digest: sha-256=:<base64>:
//! Signature-Input: sig=("@method" "@path" "content-digest" "idempotency-key");created=1767178800;keyid="support";alg="ed25519"
//! Signature: sig=:<base64>:
//! ```
//!
//! What is signed is these lines, joined by one line feed and without one at the
//! end:
//!
//! ```text
//! "@method": POST
//! "@path": /v1/csmsd/agent/calls
//! "content-digest": sha-256=:<base64>:
//! "idempotency-key": 7f3a…
//! "@signature-params": ("@method" "@path" "content-digest" "idempotency-key");created=1767178800;keyid="support";alg="ed25519"
//! ```
//!
//! The four components, `created` and `keyid` are required and in this order of
//! components; `alg` may be left out, and any other parameter is refused. A
//! signature counts for [`WINDOW`] around `created`, by the system clock.

use core::fmt;
use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use aws_lc_rs::signature::{ED25519, Ed25519KeyPair, KeyPair as _, UnparsedPublicKey};
use axum::http::HeaderMap;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;

use crate::config::Secret;

#[cfg(feature = "agents")]
pub mod manifest;

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

/// The header that makes a call safe to ask again: the same key each time one
/// call is tried.
pub const ONCE_HEADER: &str = "idempotency-key";
/// The digest of the body.
const DIGEST_HEADER: &str = "content-digest";
/// What is signed, by whom and when.
const INPUT_HEADER: &str = "signature-input";
/// The signature.
const SIGNATURE_HEADER: &str = "signature";

/// The components every signature covers.
const COVERED: &str = r#"("@method" "@path" "content-digest" "idempotency-key")"#;

/// How far `created` may be from the service's own clock, either way.
pub const WINDOW: time::Duration = time::Duration::minutes(5);

/// The most characters of an [`ONCE_HEADER`].
pub const KEY: usize = 64;

/// The most calls one agent is answered in an hour by one service, taken or
/// refused: this bounds what a token can make a service keep.
pub const CALLS_PER_HOUR: usize = 120;

/// The public half of an agent's key: 32 bytes, base64 in the estate.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicKey([u8; 32]);

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&B64.encode(self.0))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({self})")
    }
}

impl From<PublicKey> for String {
    fn from(key: PublicKey) -> Self {
        key.to_string()
    }
}

impl TryFrom<String> for PublicKey {
    type Error = String;
    fn try_from(text: String) -> Result<Self, String> {
        text.parse()
    }
}

impl core::str::FromStr for PublicKey {
    type Err = String;
    fn from_str(text: &str) -> Result<Self, String> {
        bytes(text).map(Self)
    }
}

fn bytes(text: &str) -> Result<[u8; 32], String> {
    let bytes = B64
        .decode(text.trim())
        .map_err(|_| "not base64: expected 32 bytes, base64".to_owned())?;
    bytes
        .as_slice()
        .try_into()
        .map_err(|_| format!("{} bytes: expected 32, base64", bytes.len()))
}

/// An agent's private key. Only what runs the agent holds it.
pub struct AgentKey(Ed25519KeyPair);

impl fmt::Debug for AgentKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AgentKey({})", self.public())
    }
}

impl AgentKey {
    /// The key whose seed is `seed`: 32 random bytes, base64.
    ///
    /// # Errors
    ///
    /// Text that is not one. The reason never repeats it.
    pub fn read(seed: &str) -> Result<Self, String> {
        Ed25519KeyPair::from_seed_unchecked(&bytes(seed)?)
            .map(Self)
            .map_err(|_| "not an Ed25519 seed".to_owned())
    }

    /// The public half, which the estate names.
    #[must_use]
    pub fn public(&self) -> PublicKey {
        PublicKey(
            self.0
                .public_key()
                .as_ref()
                .try_into()
                .unwrap_or_else(|_| unreachable!("an Ed25519 public key is 32 bytes")),
        )
    }

    /// The four headers that make `call` the call of `agent` at `at`.
    #[must_use]
    pub fn sign(
        &self,
        agent: &str,
        call: &Call<'_>,
        at: OffsetDateTime,
    ) -> [(&'static str, String); 4] {
        let input = format!(
            "{COVERED};created={};keyid=\"{agent}\";alg=\"ed25519\"",
            at.unix_timestamp()
        );
        let signature = self.0.sign(call.base(&input).as_bytes());
        [
            (ONCE_HEADER, call.once.to_owned()),
            (DIGEST_HEADER, digest(call.body)),
            (INPUT_HEADER, format!("sig={input}")),
            (
                SIGNATURE_HEADER,
                format!("sig=:{}:", B64.encode(signature.as_ref())),
            ),
        ]
    }
}

fn digest(body: &[u8]) -> String {
    format!("sha-256=:{}:", B64.encode(Sha256::digest(body)))
}

/// What a signature is over: a `POST` to `path`, under a key, of these bytes.
#[derive(Debug, Clone, Copy)]
pub struct Call<'a> {
    /// The path as the service receives it, without a query.
    pub path: &'a str,
    /// The `Idempotency-Key`.
    pub once: &'a str,
    /// The body, byte for byte.
    pub body: &'a [u8],
}

impl Call<'_> {
    /// The signature base `[RFC 9421 §2.5]`.
    fn base(&self, input: &str) -> String {
        format!(
            "\"@method\": POST\n\"@path\": {}\n\"content-digest\": {}\n\"idempotency-key\": {}\n\"@signature-params\": {input}",
            self.path,
            digest(self.body),
            self.once
        )
    }
}

/// Why a signature does not count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsigned {
    /// A signature header is missing.
    Missing,
    /// Not the agent's key over this call, or not in the form asked for.
    Invalid,
    /// The agent's, and older or newer than [`WINDOW`].
    Expired,
}

impl Unsigned {
    /// The stable name of the refusal.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Missing => "signature_missing",
            Self::Invalid => "signature_invalid",
            Self::Expired => "signature_expired",
        }
    }
}

/// An agent's signature, as the fact keeps it: with the body beside it, anybody
/// can check it again, whatever key the estate names by then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Proof {
    /// The path called.
    pub path: String,
    /// The `Idempotency-Key`.
    pub once: String,
    /// The signature parameters: what is covered, when, and whose key.
    pub input: String,
    /// The signature, base64.
    pub signature: String,
    /// The public key the estate named.
    pub public_key: PublicKey,
}

impl Proof {
    /// Whether the signature is this key's over `body` and what the proof names.
    #[must_use]
    pub fn holds(&self, body: &[u8]) -> bool {
        let call = Call {
            path: &self.path,
            once: &self.once,
            body,
        };
        B64.decode(&self.signature).is_ok_and(|signature| {
            UnparsedPublicKey::new(&ED25519, self.public_key.0)
                .verify(call.base(&self.input).as_bytes(), &signature)
                .is_ok()
        })
    }
}

/// Check that `agent` signed `call` with the key the estate names, at `now` by
/// the system clock.
///
/// # Errors
///
/// [`Unsigned`]: why the call is refused.
pub fn check(
    agent: &str,
    public_key: Option<PublicKey>,
    headers: &HeaderMap,
    call: &Call<'_>,
    now: OffsetDateTime,
) -> Result<Proof, Unsigned> {
    let one = |name: &str| {
        let mut values = headers.get_all(name).iter();
        let first = values.next().ok_or(Unsigned::Missing)?;
        match (first.to_str(), values.next()) {
            (Ok(text), None) => Ok(text),
            _ => Err(Unsigned::Invalid),
        }
    };
    let (sent, input, signature) = (
        one(DIGEST_HEADER)?,
        one(INPUT_HEADER)?,
        one(SIGNATURE_HEADER)?,
    );
    let public_key = public_key.ok_or(Unsigned::Invalid)?;
    let parsed = || {
        let (label, input) = input.split_once('=')?;
        let signature = signature
            .strip_prefix(label)?
            .strip_prefix("=:")?
            .strip_suffix(':')?;
        let (created, by) = parameters(input.strip_prefix(COVERED)?)?;
        (by == agent && sent == digest(call.body)).then_some((input, signature, created))
    };
    let (input, signature, created) = parsed().ok_or(Unsigned::Invalid)?;
    let proof = Proof {
        path: call.path.to_owned(),
        once: call.once.to_owned(),
        input: input.to_owned(),
        signature: signature.to_owned(),
        public_key,
    };
    if !proof.holds(call.body) {
        return Err(Unsigned::Invalid);
    }
    if (now - created).abs() > WINDOW {
        return Err(Unsigned::Expired);
    }
    Ok(proof)
}

/// `created` and `keyid` out of `;created=…;keyid="…"`, each once, with an `alg`
/// that is `ed25519` or none.
fn parameters(text: &str) -> Option<(OffsetDateTime, &str)> {
    let (mut created, mut keyid, mut alg) = (None, None, None);
    for parameter in text.strip_prefix(';')?.split(';') {
        let (name, value) = parameter.split_once('=')?;
        let held = match name {
            "created" => &mut created,
            "keyid" => &mut keyid,
            "alg" => &mut alg,
            _ => return None,
        };
        if held.replace(value).is_some() {
            return None;
        }
    }
    if alg.is_some_and(|alg| alg != "\"ed25519\"") {
        return None;
    }
    let created = created?
        .parse()
        .ok()
        .and_then(|at| OffsetDateTime::from_unix_timestamp(at).ok())?;
    let keyid = keyid?.strip_prefix('"')?.strip_suffix('"')?;
    Some((created, keyid))
}

/// The key of [`ONCE_HEADER`]: 1 to [`KEY`] visible ASCII characters, once.
#[must_use]
pub fn once(headers: &HeaderMap) -> Option<&str> {
    let mut keys = headers.get_all(ONCE_HEADER).iter();
    let first = keys.next()?.to_str().ok()?;
    let fits = (1..=KEY).contains(&first.len()) && first.bytes().all(|b| b.is_ascii_graphic());
    (fits && keys.next().is_none()).then_some(first)
}

/// When one agent called in the last hour.
#[derive(Debug, Default)]
pub struct Hour(Mutex<VecDeque<OffsetDateTime>>);

impl Hour {
    /// Count a call at `now`; `false` past [`CALLS_PER_HOUR`].
    #[must_use]
    pub fn takes(&self, now: OffsetDateTime) -> bool {
        let mut calls = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while calls
            .front()
            .is_some_and(|earlier| now - *earlier >= time::Duration::HOUR)
        {
            calls.pop_front();
        }
        let takes = calls.len() < CALLS_PER_HOUR;
        if takes {
            calls.push_back(now);
        }
        takes
    }
}

/// `GET /v1/csmsd/agents/{agent}/standing`: whether a person paused an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    /// The agent asked about.
    pub agent: String,
    /// Whether it is paused.
    pub paused: bool,
}

/// How another service learns a pause: it asks `csmsd`, whose journal is the one
/// place a pause is decided, each time it matters.
pub struct Pauses {
    http: reqwest::Client,
    csmsd: String,
    token: Secret,
}

impl fmt::Debug for Pauses {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pauses({})", self.csmsd)
    }
}

impl Pauses {
    /// Ask the `csmsd` at `csmsd` with the estate's service token.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn new(csmsd: &str, token: Secret) -> Result<Self, reqwest::Error> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(Duration::from_secs(2))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            csmsd: csmsd.trim_end_matches('/').to_owned(),
            token,
        })
    }

    /// Whether `agent` is paused.
    ///
    /// # Errors
    ///
    /// Nobody can know: `csmsd` did not answer within two seconds, answered
    /// something other than `200`, or not about this agent. The caller then does
    /// nothing in the agent's name.
    pub async fn paused(&self, agent: &str) -> Result<bool, String> {
        let unknown = |why: String| format!("csmsd does not say whether {agent} is paused: {why}");
        let gone = |error: reqwest::Error| unknown(error.without_url().to_string());
        let answer = self
            .http
            .get(format!("{}/v1/csmsd/agents/{agent}/standing", self.csmsd))
            .bearer_auth(self.token.expose())
            .send()
            .await
            .map_err(gone)?;
        if answer.status() != reqwest::StatusCode::OK {
            return Err(unknown(format!("it answered {}", answer.status())));
        }
        let body = answer.bytes().await.map_err(gone)?;
        serde_json::from_slice::<Standing>(&body)
            .ok()
            .filter(|standing| standing.agent == agent)
            .map(|standing| standing.paused)
            .ok_or_else(|| unknown("its answer is not about this agent".to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: OffsetDateTime = time::macros::datetime!(2026-12-31 12:00 UTC);
    const CALL: Call<'static> = Call {
        path: "/v1/csmsd/agent/calls",
        once: "run-1/2",
        body: br#"{"case":"T-1"}"#,
    };

    fn key(byte: u8) -> AgentKey {
        AgentKey::read(&B64.encode([byte; 32])).unwrap()
    }

    fn headers(signed: &[(&'static str, String)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in signed {
            headers.append(*name, value.parse().unwrap());
        }
        headers
    }

    fn judged(
        headers: &HeaderMap,
        call: &Call<'_>,
        now: OffsetDateTime,
    ) -> Result<Proof, Unsigned> {
        check("support", Some(key(1).public()), headers, call, now)
    }

    // 071-agents-do-the-work/SR-499
    #[test]
    fn sr_499_a_signature_is_one_agents_over_one_call_and_checks_again_from_the_record() {
        let signed = headers(&key(1).sign("support", &CALL, AT));
        let proof = judged(&signed, &CALL, AT).unwrap();
        // The record alone: what was kept, and the body beside it.
        let kept: Proof = serde_json::from_str(&serde_json::to_string(&proof).unwrap()).unwrap();
        assert!(kept.holds(CALL.body));
        assert!(!kept.holds(b"{}"));

        let other = |call: Call<'_>| judged(&signed, &call, AT);
        assert_eq!(
            other(Call {
                path: "/v1/x",
                ..CALL
            }),
            Err(Unsigned::Invalid)
        );
        assert_eq!(other(Call { once: "k", ..CALL }), Err(Unsigned::Invalid));
        assert_eq!(
            other(Call {
                body: b"{}",
                ..CALL
            }),
            Err(Unsigned::Invalid)
        );
        // Another agent's key, and the agent's key in another's name.
        for signed in [
            key(2).sign("support", &CALL, AT),
            key(1).sign("field", &CALL, AT),
        ] {
            assert_eq!(judged(&headers(&signed), &CALL, AT), Err(Unsigned::Invalid));
        }
        assert_eq!(
            check("support", None, &signed, &CALL, AT),
            Err(Unsigned::Invalid)
        );
    }

    // 071-agents-do-the-work/SR-499
    #[test]
    fn sr_499_a_signature_counts_for_five_minutes_and_a_missing_or_loose_one_never() {
        let signed = key(1).sign("support", &CALL, AT);
        for (minutes, expected) in [(5, true), (-5, true), (6, false), (-6, false)] {
            let judged = judged(
                &headers(&signed),
                &CALL,
                AT + time::Duration::minutes(minutes),
            );
            assert_eq!(judged.is_ok(), expected, "{minutes}");
            assert!(expected || judged == Err(Unsigned::Expired));
        }
        for missing in 1..4 {
            let mut some = signed.to_vec();
            some.remove(missing);
            assert_eq!(judged(&headers(&some), &CALL, AT), Err(Unsigned::Missing));
        }
        let mut twice = headers(&signed);
        twice.append(SIGNATURE_HEADER, "sig=:AAAA:".parse().unwrap());
        assert_eq!(judged(&twice, &CALL, AT), Err(Unsigned::Invalid));

        // Signed over exactly what it says, and still not what is asked for.
        for input in [
            r#"("@method" "@path");created=1798718400;keyid="support""#.to_owned(),
            format!(r#"{COVERED};keyid="support""#),
            format!("{COVERED};created=1798718400"),
            format!(r#"{COVERED};created=1798718400;keyid="support";alg="rsa-v1_5-sha256""#),
            format!(r#"{COVERED};created=1798718400;keyid="support";tag="x""#),
            format!(r#"{COVERED};created=1798718400;created=1798718400;keyid="support""#),
        ] {
            let signature = key(1).0.sign(CALL.base(&input).as_bytes());
            let loose = [
                (DIGEST_HEADER, digest(CALL.body)),
                (INPUT_HEADER, format!("sig={input}")),
                (SIGNATURE_HEADER, format!("sig=:{}:", B64.encode(signature))),
            ];
            assert_eq!(
                judged(&headers(&loose), &CALL, AT),
                Err(Unsigned::Invalid),
                "{input}"
            );
        }
    }

    // 071-agents-do-the-work/SR-495
    #[test]
    fn sr_495_a_key_is_one_bounded_word() {
        let of = |keys: &[&str]| {
            let mut headers = HeaderMap::new();
            for key in keys {
                headers.append(ONCE_HEADER, key.parse().unwrap());
            }
            once(&headers).map(str::to_owned)
        };
        assert_eq!(of(&["run-1/2"]).as_deref(), Some("run-1/2"));
        let long = "k".repeat(KEY + 1);
        for wrong in [vec![], vec![""], vec!["a b"], vec![&*long], vec!["a", "b"]] {
            assert_eq!(of(&wrong), None, "{wrong:?}");
        }
    }

    // 071-agents-do-the-work/SR-496
    #[test]
    fn sr_496_an_agents_hour_is_bounded_and_ends() {
        let hour = Hour::default();
        assert!((0..CALLS_PER_HOUR).all(|_| hour.takes(AT)));
        assert!(!hour.takes(AT));
        assert!(hour.takes(AT + time::Duration::HOUR));
    }
}
