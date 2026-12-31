//! Hostile stations against the running `csmsd`.
//!
//! A message that parses can still break a handler, a session state or a billing rule.
//! `emob-sim`'s hostile generator writes sequences of messages for OCPP 1.6, 2.0.1 and 2.1
//! (schema, datatype and sequence mutations of compliant traffic). A raw WebSocket station
//! sends them to `csmsd`, started by its own `daemon::run` over the demo estate, with `empd` as
//! the card authority. In addition `ocpp-kit`'s `testkit::Gen` generates every action a station
//! sends, valid and broken.
//!
//! After every sequence the following holds, or the run stops with the seed and the sequence:
//!
//! - nothing panicked, and a second station still boots and heartbeats;
//! - every CALL with a fresh id got a CALLRESULT or a CALLERROR, or the connection was closed;
//!   a compliant sequence got only results, and no close;
//! - a transaction that ended never reopens, a refused start is never in flight, and no record
//!   bills a transaction whose start was refused;
//! - every record conserves its energy, no period runs backwards, and no signed reading is
//!   billed by two records.
//!
//! `EMOB_FUZZ_SECONDS` (default 3) bounds the run, `EMOB_FUZZ_SEED` (default a fixed constant,
//! `random` for a fresh one) starts it. A failure is written to `target/hostile/`; the ones
//! committed in `tests/hostile/` are replayed by [`every_committed_regression_still_holds`] on
//! every run.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use csmsd::Key;
use emob_service::estate::{self, Env};
use emob_service::{Identity, Shutdown};
use emob_sim::hostile::{Cards, Dialect, Hostile, SESSION, Sequence, resolve};
use emob_sim::{Rng, VirtualStation};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;

static DEMO: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    emob_service::idp::shared().in_estate(include_str!("../../../deploy/estate.example.toml"))
});
/// The fixed seed a run starts from unless told otherwise.
const SEED: u64 = 0x0060_F022;
const ACCEPTED: &[&str] = &["04A1B2C3D4E5F6", "04C0FFEE000002"];
const REFUSED: &[&str] = &["04DEADBEEF0001"];
/// The demo station's 1.6 `AuthorizationKey`, hex of "mock-station-secret".
const KEY_1_6: &str = "6d6f636b2d73746174696f6e2d736563726574";
/// The 2.x stations' `BasicAuthPassword`.
const PASSWORD_2X: &str = "hostile-station-secret";
const PROBE: &str = "HX-PROBE";
/// How long a CALL may go unanswered.
const ANSWER_WITHIN: Duration = Duration::from_secs(10);

fn identity_of(dialect: Dialect) -> &'static str {
    match dialect {
        Dialect::V1_6 => "CP-1",
        Dialect::V2_0_1 => "HX-201",
        Dialect::V2_1 => "HX-21",
    }
}

fn version_of(dialect: Dialect) -> ocpp_kit::Version {
    match dialect {
        Dialect::V1_6 => ocpp_kit::Version::V1_6,
        Dialect::V2_0_1 => ocpp_kit::Version::V2_0_1,
        Dialect::V2_1 => ocpp_kit::Version::V2_1,
    }
}

// ── panics ──────────────────────────────────────────────────────────────────

/// Every panic message in this binary since it started, wherever it happened —
/// a handler's task included, which tokio would otherwise swallow.
fn panics() -> &'static Mutex<Vec<String>> {
    static PANICS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    PANICS.get_or_init(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(list) = PANICS.get() {
                list.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(info.to_string());
            }
            previous(info);
        }));
        Mutex::new(Vec::new())
    })
}

fn panicked() -> Option<String> {
    panics()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .first()
        .cloned()
}

// ── the estate ──────────────────────────────────────────────────────────────

fn env() -> Env {
    static SIGNING: OnceLock<[(&str, String); 2]> = OnceLock::new();
    let signing = SIGNING.get_or_init(|| {
        ["CSMSD_SIGNING_KEY", "EMPD_SIGNING_KEY"]
            .map(|name| (name, emob_service::head::SigningKey::generate()))
    });
    let values: BTreeMap<&str, String> = [
        (
            "EMOB_WEBHOOK_SECRET",
            "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        ),
        (
            "WAREHOUSE_SIGNING_KEY",
            "whsec_c3Vic2NyaWJlci1rZXktZm9yLXRoZS10ZXN0",
        ),
        ("EMOB_SERVICE_TOKEN", "service-token"),
        ("SITED_BETRIEBSHOF_TOKEN", "the-betriebshof-token"),
        (
            "EMPD_DATA_KEY",
            "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
        ),
        (
            "CSMSD_DATA_KEY",
            "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=",
        ),
        ("EMOB_PARTNER_DE_MSP_TOKEN_A", "token-a-for-de-msp"),
    ]
    .into_iter()
    .map(|(name, value)| (name, value.to_owned()))
    .chain(signing.iter().cloned())
    .collect();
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

/// The demo estate on loopback without TLS, with a station for every
/// version, a probe, and no message budget a fuzzer would spend.
fn estate_text(empd: SocketAddr) -> String {
    static HASHES: OnceLock<(String, String)> = OnceLock::new();
    let (h201, h21) = HASHES.get_or_init(|| {
        (
            csmsd::edge::hash_password(ocpp_kit::Version::V2_0_1, PASSWORD_2X).unwrap(),
            csmsd::edge::hash_password(ocpp_kit::Version::V2_1, PASSWORD_2X).unwrap(),
        )
    });
    let location = DEMO
        .lines()
        .find(|line| line.starts_with("location = { id = \"LOC-1\""))
        .expect("the demo station's location");
    let station = |identity: &str, ocpp: &str, hash: &str, evse: u32| {
        format!(
            "[[stations]]\npublicly_accessible = true\nidentity = \"{identity}\"\nocpp = \"{ocpp}\"\n\
             security_profile = 1\npassword_hash = \"{hash}\"\nevse = \"DE*ABC*E{evse:05}\"\n\
             rated_power_kw = \"150\"\ntariff = \"ad-hoc\"\nconnector = \"iec62196_t2_combo\"\n{location}\n\n"
        )
    };
    let extra = [
        station("HX-201", "2.0.1", h201, 2),
        station("HX-21", "2.1", h21, 3),
        station(PROBE, "2.0.1", h201, 4),
    ]
    .concat();
    DEMO.replace("http://127.0.0.1:9585", &format!("http://{empd}"))
        .replace("retry_secs = 5", "retry_secs = 60")
        .replace("security_profile = 2", "security_profile = 1")
        .replace(r#"tls_cert = "../target/dev-tls/server.pem""#, "")
        .replace(r#"tls_key = "../target/dev-tls/server.key""#, "")
        .replace(r#"client_ca = "../target/dev-tls/ca.pem""#, "")
        .replace("messages_per_minute = 120", "messages_per_minute = 1000000")
        + "\n"
        + &extra
}

/// `csmsd` and the `empd` it asks, each over a journal in a scratch directory.
struct Estate {
    csmsd: csmsd::daemon::Running,
    _empd: empd::daemon::Running,
}

async fn start(name: &str) -> Estate {
    let dir = std::env::temp_dir().join(format!(
        "emob-hostile-{name}-{}-{}",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let empd_addr = free_port();
    let text = estate_text(empd_addr);
    let empd = empd::daemon::run(empd::daemon::Options {
        http: empd_addr,
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: dir.join("journals/empd"),
        custody: dir.join("custody"),
        estate: estate::from_str(&text).expect("the estate"),
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("empd", "test"),
    })
    .await
    .expect("empd starts");
    let csmsd = csmsd::daemon::run(csmsd::daemon::Options {
        ocpp: "127.0.0.1:0".parse().unwrap(),
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: dir.join("journals/csmsd"),
        estate: estate::from_str(&text).expect("the estate"),
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("csmsd", "test"),
        clock: emob_service::system_clock(),
    })
    .await
    .expect("csmsd starts");
    Estate { csmsd, _empd: empd }
}

/// The demo estate's meter: `emob-sim`'s first virtual station.
fn meter() -> VirtualStation {
    VirtualStation::new(1, &mut Rng::stream(2026, "estate"))
}

// ── a station that sends anything ───────────────────────────────────────────

/// A WebSocket client with nothing between the test and the socket: it sends
/// any text, a reused message id and an answer nobody asked for included.
struct Wire {
    stream: TcpStream,
    buffer: Vec<u8>,
    masks: u32,
}

enum Heard {
    Text(String),
    Closed,
    Silent,
}

impl Wire {
    async fn connect(addr: SocketAddr, identity: &str, dialect: Dialect) -> Result<Self, String> {
        use base64::Engine as _;
        let version = version_of(dialect);
        let secret = match dialect {
            Dialect::V1_6 => KEY_1_6,
            _ => PASSWORD_2X,
        };
        let password = ocpp_kit::transport::BasicAuthPassword::for_version(version, secret)
            .map_err(|e| e.to_string())?;
        let authorization = ocpp_kit::transport::basic_auth_header(
            &ocpp_kit::types::Identity::new(identity).map_err(|e| e.to_string())?,
            &password,
        );
        let key = base64::engine::general_purpose::STANDARD
            .encode(identity.as_bytes().repeat(16).get(..16).unwrap_or_default());
        let mut stream = TcpStream::connect(addr).await.map_err(|e| e.to_string())?;
        let request = format!(
            "GET /ocpp/{identity} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\n\
             Connection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\
             Sec-WebSocket-Protocol: {}\r\nAuthorization: {authorization}\r\n\r\n",
            dialect.subprotocol()
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let mut head = Vec::new();
        let mut byte = [0_u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            let read = tokio::time::timeout(ANSWER_WITHIN, stream.read(&mut byte))
                .await
                .map_err(|_| "no upgrade answer".to_owned())?
                .map_err(|e| e.to_string())?;
            if read == 0 {
                return Err(format!(
                    "closed during the upgrade: {}",
                    String::from_utf8_lossy(&head)
                ));
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        if !head.starts_with("HTTP/1.1 101") {
            return Err(format!("the upgrade was refused: {head}"));
        }
        Ok(Self {
            stream,
            buffer: Vec::new(),
            masks: 0x5EED_0000,
        })
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> std::io::Result<()> {
        self.masks = self
            .masks
            .wrapping_mul(0x0101_0101)
            .wrapping_add(0x9E37_79B9);
        let mask = self.masks.to_be_bytes();
        let mut out = Vec::with_capacity(payload.len() + 14);
        out.push(0x80 | opcode);
        match payload.len() {
            n if n < 126 => out.push(0x80 | u8::try_from(n).unwrap()),
            n if n <= 0xFFFF => {
                out.push(0x80 | 126);
                out.extend_from_slice(&u16::try_from(n).unwrap().to_be_bytes());
            }
            n => {
                out.push(0x80 | 127);
                out.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        out.extend_from_slice(&mask);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&out).await
    }

    async fn send(&mut self, text: &str) -> std::io::Result<()> {
        self.write_frame(0x1, text.as_bytes()).await
    }

    async fn close(&mut self) {
        let _ = self.write_frame(0x8, &1000_u16.to_be_bytes()).await;
        let _ = tokio::time::timeout(Duration::from_secs(2), async {
            let mut sink = [0_u8; 1024];
            while matches!(self.stream.read(&mut sink).await, Ok(n) if n > 0) {}
        })
        .await;
    }

    /// The next whole message, answering pings on the way.
    async fn hear(&mut self, within: Duration) -> Heard {
        let deadline = tokio::time::Instant::now() + within;
        let mut message: Vec<u8> = Vec::new();
        loop {
            if let Some((fin, opcode, payload, used)) = parse_frame(&self.buffer) {
                self.buffer.drain(..used);
                match opcode {
                    0x8 => return Heard::Closed,
                    0x9 => {
                        if self.write_frame(0xA, &payload).await.is_err() {
                            return Heard::Closed;
                        }
                    }
                    0xA => {}
                    _ => {
                        message.extend_from_slice(&payload);
                        if fin {
                            return Heard::Text(String::from_utf8_lossy(&message).into_owned());
                        }
                    }
                }
                continue;
            }
            let mut chunk = [0_u8; 16 * 1024];
            match tokio::time::timeout_at(deadline, self.stream.read(&mut chunk)).await {
                Err(_) => return Heard::Silent,
                Ok(Ok(0) | Err(_)) => return Heard::Closed,
                Ok(Ok(n)) => self.buffer.extend_from_slice(&chunk[..n]),
            }
        }
    }
}

/// One frame off the front of `bytes`: fin, opcode, payload, bytes used.
fn parse_frame(bytes: &[u8]) -> Option<(bool, u8, Vec<u8>, usize)> {
    let (&b0, &b1) = (bytes.first()?, bytes.get(1)?);
    let masked = b1 & 0x80 != 0;
    let (length, mut at) = match b1 & 0x7F {
        126 => (
            usize::from(u16::from_be_bytes([*bytes.get(2)?, *bytes.get(3)?])),
            4,
        ),
        127 => (
            usize::try_from(u64::from_be_bytes(bytes.get(2..10)?.try_into().ok()?)).ok()?,
            10,
        ),
        n => (usize::from(n), 2),
    };
    let mask = if masked {
        let mask: [u8; 4] = bytes.get(at..at + 4)?.try_into().ok()?;
        at += 4;
        Some(mask)
    } else {
        None
    };
    let mut payload = bytes.get(at..at + length)?.to_vec();
    if let Some(mask) = mask {
        payload
            .iter_mut()
            .enumerate()
            .for_each(|(i, b)| *b ^= mask[i % 4]);
    }
    Some((b0 & 0x80 != 0, b0 & 0x0F, payload, at + length))
}

// ── running a sequence ──────────────────────────────────────────────────────

/// What a sequence came to on the wire.
#[derive(Debug, Default)]
struct Ran {
    messages: usize,
    closed: bool,
    /// The errors it was answered with, by action and code.
    errors: BTreeMap<String, usize>,
    /// The errors a compliant sequence was answered with, by action and code.
    compliant_errors: BTreeMap<String, usize>,
    /// Every CALL answered, by message id: `None` for a CALLRESULT, the code
    /// of a CALLERROR.
    answers: BTreeMap<String, Option<String>>,
}

/// The CALL a frame makes, when it is one the CSMS has to answer: a
/// well-formed `[2, id, action, payload]` whose id this connection has not
/// used.
fn expectation(text: &str, used: &mut BTreeSet<String>) -> Option<(String, String)> {
    let value: Value = serde_json::from_str(text).ok()?;
    let items = value.as_array()?;
    if items.len() != 4 || items[0] != json!(2) || !items[3].is_object() {
        return None;
    }
    let id = items[1].as_str()?.to_owned();
    let action = items[2].as_str()?.to_owned();
    if id.is_empty() || id.chars().count() > 36 || !used.insert(id.clone()) {
        return None;
    }
    Some((id, action))
}

/// Whether a compliant `action` may be declined with `code`: an optional
/// action `csmsd` does not take, as not supported. A session's actions never.
fn declined(action: &str, code: &str) -> bool {
    matches!(code, "NotSupported" | "NotImplemented") && !SESSION.contains(&action)
}

/// Send `sequence` frame by frame over `wire`, waiting for every answer it is
/// owed before the next frame.
async fn run(wire: &mut Wire, sequence: &Sequence) -> Result<Ran, String> {
    let compliant = sequence.mutations.is_empty();
    let mut ran = Ran::default();
    let mut allocated: Vec<i64> = Vec::new();
    let mut used = BTreeSet::new();
    for raw in &sequence.frames {
        let text = resolve(raw, &allocated);
        let expected = expectation(&text, &mut used);
        if wire.send(&text).await.is_err() {
            ran.closed = true;
            break;
        }
        ran.messages += 1;
        let Some((id, action)) = expected else {
            continue;
        };
        loop {
            match wire.hear(ANSWER_WITHIN).await {
                Heard::Text(answer) => {
                    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&answer) else {
                        return Err(format!(
                            "the CSMS sent something that is not OCPP-J: {answer}"
                        ));
                    };
                    match (items.first().and_then(Value::as_i64), items.get(1)) {
                        (Some(3), Some(answered)) if answered.as_str() == Some(&id) => {
                            if let Some(code) = sequence.refused.get(raw) {
                                return Err(format!(
                                    "{action} ({id}) was accepted; ocpp-kit's strict decoder \
                                     refuses it with {code}: {}",
                                    excerpt(&text)
                                ));
                            }
                            if action == "StartTransaction"
                                && let Some(tx) = items
                                    .get(2)
                                    .and_then(|p| p.get("transactionId"))
                                    .and_then(Value::as_i64)
                            {
                                allocated.push(tx);
                            }
                            ran.answers.insert(id.clone(), None);
                            break;
                        }
                        (Some(4), Some(answered)) if answered.as_str() == Some(&id) => {
                            let code = items.get(2).and_then(Value::as_str).unwrap_or_default();
                            if let Some(expected) = sequence.refused.get(raw)
                                && expected != code
                            {
                                return Err(format!(
                                    "{action} ({id}) was refused with {code}; ocpp-kit's strict \
                                     decoder refuses it with {expected}: {}",
                                    excerpt(&text)
                                ));
                            }
                            ran.answers.insert(id.clone(), Some(code.to_owned()));
                            *ran.errors.entry(format!("{action}:{code}")).or_default() += 1;
                            if compliant {
                                *ran.compliant_errors
                                    .entry(format!("{action}:{code}"))
                                    .or_default() += 1;
                            }
                            if compliant && !declined(&action, code) {
                                return Err(format!(
                                    "a compliant {action} was answered with an error: {answer}"
                                ));
                            }
                            break;
                        }
                        (Some(2), Some(asked)) => {
                            // The CSMS asks the station something: decline.
                            let reply = format!("[4,{asked},\"NotImplemented\",\"\",{{}}]");
                            if wire.send(&reply).await.is_err() {
                                ran.closed = true;
                                return Ok(ran);
                            }
                        }
                        // An answer to a frame that owed none.
                        _ => {}
                    }
                }
                Heard::Closed => {
                    if compliant {
                        return Err(format!("the CSMS closed a compliant station at {action}"));
                    }
                    ran.closed = true;
                    return Ok(ran);
                }
                Heard::Silent => {
                    return Err(format!("{action} ({id}) was never answered"));
                }
            }
        }
    }
    Ok(ran)
}

// ── the oracles ─────────────────────────────────────────────────────────────

/// What the oracles remember between sequences.
#[derive(Default)]
struct Watch {
    inflight: BTreeSet<Key>,
    ended: BTreeSet<Key>,
}

/// The session states the protocol allows, read from `csmsd`'s own state.
fn sessions_hold(
    csmsd: &csmsd::Csmsd<csmsd::daemon::Journal>,
    watch: &mut Watch,
) -> Result<(), String> {
    csmsd.with_state(|state| {
        let now: BTreeSet<Key> = state.inflight.keys().cloned().collect();
        for key in &now {
            if watch.ended.contains(key) {
                return Err(format!("the ended transaction {key:?} is in flight again"));
            }
        }
        for key in state.refused.keys() {
            if now.contains(key) {
                return Err(format!("the refused start {key:?} is in flight"));
            }
        }
        let refused_records: BTreeSet<String> = state
            .refused
            .keys()
            .map(|(station, tx)| csmsd::record_id(station, tx))
            .collect();
        let mut digests: BTreeMap<[u8; 32], String> = BTreeMap::new();
        for cdr in state.cdrs.iter() {
            let key = cdr.key.to_string();
            if refused_records.contains(cdr.key.id.as_str()) {
                return Err(format!("{key} bills a transaction whose start was refused"));
            }
            if !cdr.conserves() {
                return Err(format!("{key} does not conserve its energy"));
            }
            if cdr.total_energy.wh() < rust_decimal::Decimal::ZERO
                || cdr
                    .periods
                    .iter()
                    .any(|p| p.energy.wh() < rust_decimal::Decimal::ZERO || p.end < p.start)
            {
                return Err(format!("{key} has a period that runs backwards"));
            }
            if cdr.supersedes.is_none()
                && let Some(evidence) = &cdr.evidence
            {
                for digest in &evidence.payload_digests {
                    if let Some(other) = digests.insert(*digest, key.clone())
                        && other != key
                    {
                        return Err(format!("{key} and {other} bill the same signed reading"));
                    }
                }
            }
        }
        watch.ended.extend(watch.inflight.difference(&now).cloned());
        watch.inflight = now;
        Ok(())
    })
}

/// A station that has done nothing wrong still boots and heartbeats.
async fn still_answers(addr: SocketAddr, probe: &mut Option<Wire>) -> Result<(), String> {
    if probe.is_none() {
        *probe = Some(Wire::connect(addr, PROBE, Dialect::V2_0_1).await?);
    }
    let wire = probe.as_mut().expect("connected");
    let boot = Sequence {
        dialect: Dialect::V2_0_1,
        mutations: Vec::new(),
        refused: BTreeMap::new(),
        frames: vec![format!(
            "[2,\"probe-{}\",\"Heartbeat\",{{}}]",
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        )],
    };
    match run(wire, &boot).await {
        Ok(ran) if !ran.closed => Ok(()),
        other => {
            *probe = None;
            Err(format!("the probe station is not answered: {other:?}"))
        }
    }
}

/// A compliant `BootNotification` payload.
fn boot(dialect: Dialect) -> &'static str {
    if dialect == Dialect::V1_6 {
        r#"{"chargePointVendor":"HostileWorks","chargePointModel":"HX-1"}"#
    } else {
        r#"{"reason":"PowerUp","chargingStation":{"model":"HX-1","vendorName":"HostileWorks"}}"#
    }
}

/// A fresh connection for every version boots and heartbeats.
async fn every_version_connects(addr: SocketAddr) -> Result<(), String> {
    for dialect in Dialect::ALL {
        let mut wire = Wire::connect(addr, identity_of(dialect), dialect).await?;
        let sequence = Sequence {
            dialect,
            mutations: Vec::new(),
            refused: BTreeMap::new(),
            frames: vec![
                format!("[2,\"fresh-boot\",\"BootNotification\",{}]", boot(dialect)),
                "[2,\"fresh-beat\",\"Heartbeat\",{}]".to_owned(),
            ],
        };
        let ran = run(&mut wire, &sequence).await?;
        if ran.closed {
            return Err(format!(
                "a fresh {} station was closed",
                dialect.subprotocol()
            ));
        }
        wire.close().await;
    }
    Ok(())
}

// ── the run ─────────────────────────────────────────────────────────────────

/// One estate and one connection per version, fed sequences.
struct Bench {
    estate: Estate,
    wires: BTreeMap<Dialect, Wire>,
    probe: Option<Wire>,
    watch: Watch,
}

impl Bench {
    async fn new(name: &str) -> Self {
        let _ = panics();
        Self {
            estate: start(name).await,
            wires: BTreeMap::new(),
            probe: None,
            watch: Watch::default(),
        }
    }

    /// Feed one sequence and hold every oracle after it.
    async fn feed(&mut self, sequence: &Sequence) -> Result<Ran, String> {
        let addr = self.estate.csmsd.ocpp;
        let dialect = sequence.dialect;
        let wire = match self.wires.entry(dialect) {
            std::collections::btree_map::Entry::Occupied(open) => open.into_mut(),
            std::collections::btree_map::Entry::Vacant(closed) => {
                closed.insert(Wire::connect(addr, identity_of(dialect), dialect).await?)
            }
        };
        let ran = run(wire, sequence).await;
        if ran.as_ref().map_or(true, |ran| ran.closed) {
            // The next sequence starts on a fresh connection.
            if let Some(mut wire) = self.wires.remove(&dialect) {
                wire.close().await;
            }
        }
        let ran = ran?;
        if let Some(panic) = panicked() {
            return Err(format!("csmsd panicked: {panic}"));
        }
        sessions_hold(&self.estate.csmsd.csmsd, &mut self.watch)?;
        still_answers(addr, &mut self.probe).await?;
        Ok(ran)
    }

    async fn stop(mut self) {
        for (_, mut wire) in std::mem::take(&mut self.wires) {
            wire.close().await;
        }
        self.estate.csmsd.kill().await;
    }
}

fn seconds() -> u64 {
    std::env::var("EMOB_FUZZ_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
}

fn seed() -> u64 {
    match std::env::var("EMOB_FUZZ_SEED").ok().as_deref() {
        None | Some("") => SEED,
        Some("random") => {
            let mut bytes = [0_u8; 8];
            getrandom::fill(&mut bytes).expect("the system RNG");
            u64::from_be_bytes(bytes)
        }
        Some(text) => text
            .strip_prefix("0x")
            .map_or_else(|| text.parse(), |hex| u64::from_str_radix(hex, 16))
            .expect("EMOB_FUZZ_SEED is a number"),
    }
}

/// Where a failure is written for a person to commit.
fn failures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/hostile")
}

/// The failing sequences, and the shortest prefix-free form of the last one
/// that still fails on a fresh estate.
async fn minimise(seed: u64, history: &[Sequence], why: &str) -> Value {
    let last = history.last().expect("a failing sequence").clone();
    // Alone, on a fresh estate: does it fail without what came before?
    let fails_alone = |frames: Vec<String>| {
        let candidate = Sequence {
            frames,
            ..last.clone()
        };
        async move {
            let mut bench = Bench::new("minimise").await;
            let failed = bench.feed(&candidate).await.is_err();
            bench.stop().await;
            failed
        }
    };
    let sequences = if fails_alone(last.frames.clone()).await {
        let mut frames = last.frames.clone();
        let mut index = 0;
        while index < frames.len() && frames.len() > 1 {
            let mut shorter = frames.clone();
            shorter.remove(index);
            if fails_alone(shorter.clone()).await {
                frames = shorter;
            } else {
                index += 1;
            }
        }
        vec![Sequence { frames, ..last }]
    } else {
        history.to_vec()
    };
    json!({
        "seed": seed,
        "failure": why,
        "sequences": sequences.iter().map(|s| s.to_json(seed)).collect::<Vec<_>>(),
    })
}

/// Hostile stations of every version, for `EMOB_FUZZ_SECONDS`, from
/// `EMOB_FUZZ_SEED`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_stations_break_no_session() {
    let seed = seed();
    let budget = Duration::from_secs(seconds());
    println!("hostile stations: seed {seed:#x}, {} s", budget.as_secs());
    let mut bench = Bench::new("fuzz").await;
    let mut meter = meter();
    let mut sources: Vec<Hostile> = Dialect::ALL
        .into_iter()
        .map(|dialect| Hostile::new(seed, dialect))
        .collect();
    let cards = Cards {
        accepted: ACCEPTED,
        refused: REFUSED,
    };
    let base = time::macros::datetime!(2026-12-18 06:00 UTC);
    let started = Instant::now();
    let (mut sequences, mut messages, mut closed) = (0_usize, 0_usize, 0_usize);
    let mut history: Vec<Sequence> = Vec::new();
    let mut errors: BTreeMap<String, usize> = BTreeMap::new();
    let mut compliant_errors: BTreeMap<String, usize> = BTreeMap::new();
    while started.elapsed() < budget {
        let source = &mut sources[sequences % 3];
        let at = base + time::Duration::minutes(i64::try_from(sequences).unwrap() * 97);
        let sequence = source.sequence(at, cards, Some(&mut meter));
        history.push(sequence.clone());
        if history.len() > 8 {
            history.remove(0);
        }
        match bench.feed(&sequence).await {
            Ok(ran) => {
                sequences += 1;
                messages += ran.messages;
                closed += usize::from(ran.closed);
                for (code, n) in ran.errors {
                    *errors.entry(code).or_default() += n;
                }
                for (code, n) in ran.compliant_errors {
                    *compliant_errors.entry(code).or_default() += n;
                }
            }
            Err(why) => {
                bench.stop().await;
                let report = minimise(seed, &history, &why).await;
                let dir = failures();
                std::fs::create_dir_all(&dir).unwrap();
                let file = dir.join(format!("csmsd-{seed:x}-{sequences}.json"));
                std::fs::write(&file, serde_json::to_string_pretty(&report).unwrap()).unwrap();
                panic!(
                    "sequence {sequences} from seed {seed:#x} broke csmsd: {why}\n\
                     written to {}\n{}",
                    file.display(),
                    serde_json::to_string_pretty(&report).unwrap()
                );
            }
        }
    }
    every_version_connects(bench.estate.csmsd.ocpp)
        .await
        .expect("every version still connects");
    let millis = u64::try_from(started.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let per_second = |count: usize| u64::try_from(count).unwrap_or(u64::MAX) * 1000 / millis;
    println!(
        "hostile stations: {sequences} sequences, {messages} messages in {millis} ms \
         ({} sequences/s, {} messages/s), {closed} closed by csmsd",
        per_second(sequences),
        per_second(messages),
    );
    let outcomes = bench.estate.csmsd.csmsd.outcomes();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for outcome in &outcomes {
        let kind = serde_json::to_value(outcome).unwrap()["outcome"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        *kinds.entry(kind).or_default() += 1;
    }
    println!("hostile stations: outcomes {kinds:?}");
    println!("hostile stations: errors {errors:?}");
    println!("hostile stations: errors on compliant sequences {compliant_errors:?}");
    assert!(sequences > 0, "the budget fed at least one sequence");
    bench.stop().await;
}

/// The first 300 characters of a payload, for a failure message.
fn excerpt(text: &str) -> String {
    match text.char_indices().nth(300) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// Every action a station sends, in every version, as `ocpp-kit` generates it: once valid, and
/// twice broken in one place with the kit's own verdict.
///
/// A payload the kit's strict decoder refuses is answered with the CALLERROR it names, or the
/// connection is closed. A valid one is never refused for its form. The conditions of the
/// sequences hold after each.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_generated_action_of_every_version_is_answered() {
    use ocpp_kit::message::{MessageKind, Origin};
    use ocpp_kit::testkit::{Gen, Verdict};
    /// The codes that say a payload's form is wrong.
    const FORM: &[&str] = &[
        "FormatViolation",
        "FormationViolation",
        "ProtocolError",
        "TypeConstraintViolation",
        "PropertyConstraintViolation",
        "OccurrenceConstraintViolation",
        "OccurenceConstraintViolation",
    ];
    let mut bench = Bench::new("generated").await;
    let mut generator = Gen::new(seed());
    let (mut sent, mut refused) = (0_usize, 0_usize);
    for dialect in Dialect::ALL {
        let version = version_of(dialect);
        let actions: Vec<&str> = match dialect {
            Dialect::V1_6 => ocpp_kit::v1_6::Action::ALL
                .iter()
                .map(|a| a.as_str())
                .collect(),
            Dialect::V2_0_1 => ocpp_kit::v2_0_1::Action::ALL
                .iter()
                .map(|a| a.as_str())
                .collect(),
            Dialect::V2_1 => ocpp_kit::v2_1::Action::ALL
                .iter()
                .map(|a| a.as_str())
                .collect(),
        };
        for action in actions {
            if ocpp_kit::actions::origin(version, action) == Some(Origin::Csms) {
                continue;
            }
            // A SEND (2.1) is never answered: only the liveness oracles judge it.
            let kind = match ocpp_kit::actions::kind(version, action) {
                Some(MessageKind::Send) => 6,
                _ => 2,
            };
            let valid = generator.request(version, action).expect("a request");
            let hostile: Vec<_> = (0..2)
                .map(|_| {
                    generator
                        .hostile_request(version, action)
                        .expect("a mutation")
                })
                .collect();
            let mut frames = vec![
                format!("[2,\"boot\",\"BootNotification\",{}]", boot(dialect)),
                format!("[{kind},\"valid\",\"{action}\",{}]", valid.get()),
            ];
            frames.extend(hostile.iter().enumerate().map(|(n, h)| {
                format!("[{kind},\"hostile-{n}\",\"{action}\",{}]", h.payload.get())
            }));
            let sequence = Sequence {
                dialect,
                mutations: vec!["ocpp-kit generated".to_owned()],
                refused: BTreeMap::new(),
                frames,
            };
            let ran = match bench.feed(&sequence).await {
                Ok(ran) => ran,
                Err(why) => {
                    bench.stop().await;
                    panic!(
                        "{} {action} broke csmsd: {why}\n{}",
                        dialect.subprotocol(),
                        excerpt(&serde_json::to_string(&sequence.to_json(seed())).unwrap())
                    );
                }
            };
            sent += ran.messages;
            if let Some(Some(code)) = ran.answers.get("valid") {
                assert!(
                    !FORM.contains(&code.as_str()),
                    "{} {action}: a valid payload was refused with {code}: {}",
                    dialect.subprotocol(),
                    excerpt(valid.get())
                );
            }
            for (n, h) in hostile.iter().enumerate() {
                let Verdict::Invalid(_) = &h.verdict else {
                    continue;
                };
                let expected = h
                    .verdict
                    .error_code()
                    .expect("a code")
                    .as_wire(version)
                    .to_owned();
                match ran.answers.get(&format!("hostile-{n}")) {
                    Some(Some(code)) => {
                        refused += 1;
                        assert!(
                            FORM.contains(&code.as_str()),
                            "{} {action}: {:?} at {} wants {expected}, got {code}: {}",
                            dialect.subprotocol(),
                            h.mutation.kind,
                            h.mutation.pointer,
                            excerpt(h.payload.get())
                        );
                    }
                    Some(None) => panic!(
                        "{} {action}: {:?} at {} was accepted; the kit refuses it with {expected}: {}",
                        dialect.subprotocol(),
                        h.mutation.kind,
                        h.mutation.pointer,
                        excerpt(h.payload.get())
                    ),
                    // Closed before it was answered.
                    None => {}
                }
            }
        }
    }
    println!("generated: {sent} messages, {refused} refused for their form");
    assert!(refused > 0, "the kit's mutations reached csmsd");
    bench.stop().await;
}

/// Every failure once found, kept in `tests/hostile/`, replayed on a fresh
/// estate.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_committed_regression_still_holds() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/hostile");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|path| path.extension().is_some_and(|e| e == "json"));
    files.sort();
    for file in files {
        let report: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let mut bench = Bench::new("replay").await;
        for sequence in report["sequences"].as_array().expect("sequences") {
            let sequence = Sequence::from_json(sequence).expect("a sequence");
            if let Err(why) = bench.feed(&sequence).await {
                panic!("{} fails again: {why}", file.display());
            }
        }
        bench.stop().await;
    }
}
