//! Hostile traffic: seeded messages that parse, or nearly do, and break the
//! rules a daemon's own handlers keep.
//!
//! The protocol kits fuzz their parsers. What they cannot reach is what a
//! daemon does with a message that *parses*: a session state, a tariff, a
//! tenant check. This module writes that traffic, in the three shapes
//! `EVSEFuzz` names (arXiv 2610.32902):
//!
//! - **schema** — a required field dropped, an unknown one added, a value of
//!   the wrong type, a key twice;
//! - **datatype** — boundary integers, numbers no integer holds (`1e400`,
//!   `-0`), strings one past their `CiString` limit, control characters and
//!   unicode, dates that are not dates, nesting no schema has;
//! - **sequence** — a state reached with compliant messages, then a
//!   non-compliant one: a stop before its start, an end twice, an update
//!   after the end, a register that runs backwards, a transaction nobody
//!   started, a message id reused, an answer nobody asked for, an action of
//!   another version.
//!
//! Everything is a pure function of a seed. No clock: the instant a sequence
//! is dated by is an argument. Every identity is synthetic.
//!
//! An OCPP 1.6 CSMS allocates the transaction id in its answer to
//! `StartTransaction`, so a 1.6 sequence refers to it by a placeholder that
//! [`resolve`] fills in with what the CSMS answered.
//!
//! [`mutate`] works on any JSON document, so an OCPI partner's pushes are
//! mutated by the same rules from seeds the OCPI kit writes.

use serde_json::{Map, Value, json};

use crate::{Rng, SessionPlan, VirtualStation};

/// An OCPP version a hostile station speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Dialect {
    /// OCPP 1.6J.
    V1_6,
    /// OCPP 2.0.1.
    V2_0_1,
    /// OCPP 2.1.
    V2_1,
}

impl Dialect {
    /// Every version, oldest first.
    pub const ALL: [Self; 3] = [Self::V1_6, Self::V2_0_1, Self::V2_1];

    /// The WebSocket subprotocol it is negotiated by.
    #[must_use]
    pub const fn subprotocol(self) -> &'static str {
        match self {
            Self::V1_6 => "ocpp1.6",
            Self::V2_0_1 => "ocpp2.0.1",
            Self::V2_1 => "ocpp2.1",
        }
    }

    /// The version a subprotocol names.
    #[must_use]
    pub fn from_subprotocol(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|d| d.subprotocol() == text)
    }
}

/// The cards a run draws from: ones the provider accepts, and ones it refuses.
#[derive(Debug, Clone, Copy)]
pub struct Cards<'a> {
    /// Cards a contract stands behind.
    pub accepted: &'a [&'a str],
    /// Cards the provider turns away.
    pub refused: &'a [&'a str],
}

/// One sequence: the frames a station sends, in order, and what was done to
/// them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sequence {
    /// The version it speaks.
    pub dialect: Dialect,
    /// The mutations applied, by name; empty for a compliant sequence.
    pub mutations: Vec<String>,
    /// The WebSocket text frames, with 1.6 transaction placeholders.
    pub frames: Vec<String>,
}

impl Sequence {
    /// The sequence as JSON, for a regression file.
    #[must_use]
    pub fn to_json(&self, seed: u64) -> Value {
        json!({
            "seed": seed,
            "dialect": self.dialect.subprotocol(),
            "mutations": self.mutations,
            "frames": self.frames,
        })
    }

    /// A sequence read back from [`Sequence::to_json`].
    #[must_use]
    pub fn from_json(value: &Value) -> Option<Self> {
        Some(Self {
            dialect: Dialect::from_subprotocol(value["dialect"].as_str()?)?,
            mutations: value["mutations"]
                .as_array()?
                .iter()
                .filter_map(|m| m.as_str().map(ToOwned::to_owned))
                .collect(),
            frames: value["frames"]
                .as_array()?
                .iter()
                .map(|f| f.as_str().map(ToOwned::to_owned))
                .collect::<Option<Vec<_>>>()?,
        })
    }
}

/// The placeholder a 1.6 frame carries for the transaction id the CSMS
/// answered to the `n`-th `StartTransaction` of its sequence.
#[must_use]
pub fn placeholder(n: usize) -> String {
    format!("{{{{tx:{n}}}}}")
}

/// An id no CSMS allocated, for a placeholder whose start was never answered.
const UNALLOCATED: i64 = 2_000_000_000;

/// `frame` with every quoted placeholder replaced by the id the CSMS
/// allocated — or, for a start it never answered, by one it did not.
#[must_use]
pub fn resolve(frame: &str, allocated: &[i64]) -> String {
    let mut out = String::with_capacity(frame.len());
    let mut rest = frame;
    while let Some(at) = rest.find("\"{{tx:") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 6..];
        let Some(end) = after.find("}}\"") else {
            out.push_str(&rest[at..]);
            return out;
        };
        match after[..end].parse::<usize>() {
            Ok(n) => {
                let id = allocated
                    .get(n)
                    .copied()
                    .unwrap_or_else(|| UNALLOCATED + i64::try_from(n).unwrap_or(0));
                out.push_str(&id.to_string());
            }
            Err(_) => out.push_str(&rest[at..at + 6 + end + 3]),
        }
        rest = &after[end + 3..];
    }
    out.push_str(rest);
    out
}

/// One call before it is a frame.
#[derive(Debug, Clone)]
struct Call {
    action: String,
    payload: Value,
    /// Text substituted for sentinels in the rendered payload.
    raws: Vec<String>,
    /// What part of a session it plays.
    role: Role,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Other,
    Start,
    Update,
    End,
}

impl Call {
    fn new(action: &str, payload: Value) -> Self {
        Self {
            action: action.to_owned(),
            payload,
            raws: Vec::new(),
            role: Role::Other,
        }
    }

    fn playing(mut self, role: Role) -> Self {
        self.role = role;
        self
    }
}

/// A seeded source of hostile OCPP sequences for one version.
#[derive(Debug, Clone)]
pub struct Hostile {
    rng: Rng,
    dialect: Dialect,
    messages: u64,
    /// Transaction ids of earlier sequences, for one that reuses an id.
    past_ids: Vec<String>,
    /// Signed records of earlier sequences, for one that replays a record.
    past_records: Vec<String>,
}

/// How many earlier ids and records are kept for reuse.
const MEMORY: usize = 64;

impl Hostile {
    /// A source for `dialect`, from `seed`.
    #[must_use]
    pub fn new(seed: u64, dialect: Dialect) -> Self {
        Self {
            rng: Rng::stream(seed, dialect.subprotocol()),
            dialect,
            messages: 0,
            past_ids: Vec::new(),
            past_records: Vec::new(),
        }
    }

    /// The next sequence, dated `at`.
    ///
    /// With a `meter`, a session's readings are that meter's genuine signed
    /// records, so a compliant session can settle; without one they are
    /// unsigned.
    pub fn sequence(
        &mut self,
        at: time::OffsetDateTime,
        cards: Cards<'_>,
        meter: Option<&mut VirtualStation>,
    ) -> Sequence {
        let session = !self.rng.one_in(4);
        let mut calls = vec![self.boot()];
        if session {
            calls.extend(self.session(at, cards, meter));
        } else {
            for _ in 0..self.rng.between(1, 5) {
                let call = self.chatter(at);
                calls.push(call);
            }
        }

        let mut mutations = Vec::new();
        // One sequence in eight stays compliant: the baseline every oracle
        // holds hardest.
        let count = if self.rng.one_in(8) {
            0
        } else {
            self.rng.between(1, 3)
        };
        let mut frame_level = Vec::new();
        for _ in 0..count {
            match self.rng.below(3) {
                0 if session => {
                    if let Some(name) = self.sequence_mutation(&mut calls, cards) {
                        mutations.push(name.to_owned());
                    }
                }
                1 => frame_level.push(self.rng.below(FRAME_MUTATIONS.len() as u64)),
                _ => {
                    if calls.is_empty() {
                        continue;
                    }
                    let index = self.pick(calls.len());
                    let call = &mut calls[index];
                    let name = mutate(&mut self.rng, &mut call.payload, &mut call.raws);
                    mutations.push(format!("{}:{name}", call.action));
                }
            }
        }

        let mut frames: Vec<String> = calls.iter().map(|call| self.render(call)).collect();
        for choice in frame_level {
            let name = self.frame_mutation(&mut frames, choice, at);
            mutations.push(name.to_owned());
        }
        Sequence {
            dialect: self.dialect,
            mutations,
            frames,
        }
    }

    fn pick(&mut self, len: usize) -> usize {
        usize::try_from(self.rng.below(len as u64)).unwrap_or(0)
    }

    fn choose<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.pick(from.len())]
    }

    fn message_id(&mut self) -> String {
        self.messages += 1;
        format!("hx-{:x}-{}", self.rng.below(0xFFFF), self.messages)
    }

    fn render(&mut self, call: &Call) -> String {
        let id = self.message_id();
        frame(
            &id,
            &call.action,
            &render_payload(&call.payload, &call.raws),
        )
    }

    fn v16(&self) -> bool {
        self.dialect == Dialect::V1_6
    }

    fn boot(&self) -> Call {
        if self.v16() {
            Call::new(
                "BootNotification",
                json!({
                    "chargePointVendor": "HostileWorks",
                    "chargePointModel": "HX-1",
                    "chargePointSerialNumber": "HX-0001",
                    "firmwareVersion": "1.0.0",
                }),
            )
        } else {
            Call::new(
                "BootNotification",
                json!({
                    "reason": "PowerUp",
                    "chargingStation": {
                        "model": "HX-1", "vendorName": "HostileWorks",
                        "serialNumber": "HX-0001", "firmwareVersion": "1.0.0",
                    },
                }),
            )
        }
    }

    fn status(&self, at: &str, legacy: &str, current: &str) -> Call {
        if self.v16() {
            Call::new(
                "StatusNotification",
                json!({ "connectorId": 1, "errorCode": "NoError", "status": legacy, "timestamp": at }),
            )
        } else {
            Call::new(
                "StatusNotification",
                json!({ "timestamp": at, "connectorStatus": current, "evseId": 1, "connectorId": 1 }),
            )
        }
    }

    fn authorize(&self, card: &str) -> Call {
        if self.v16() {
            Call::new("Authorize", json!({ "idTag": card }))
        } else {
            Call::new(
                "Authorize",
                json!({ "idToken": { "idToken": card, "type": "ISO14443" } }),
            )
        }
    }

    fn card(&mut self, cards: Cards<'_>) -> String {
        match self.rng.below(10) {
            0 if !cards.refused.is_empty() => (*self.choose(cards.refused)).to_owned(),
            1 => format!("HX{:012X}", self.rng.below(1 << 48)),
            _ if !cards.accepted.is_empty() => (*self.choose(cards.accepted)).to_owned(),
            _ => "HX000000000000".to_owned(),
        }
    }

    /// A whole session: status, authorise, start, readings, end, status.
    fn session(
        &mut self,
        at: time::OffsetDateTime,
        cards: Cards<'_>,
        meter: Option<&mut VirtualStation>,
    ) -> Vec<Call> {
        let card = self.card(cards);
        let minutes = i64::try_from(self.rng.between(16, 75)).unwrap_or(30);
        let plan = SessionPlan {
            started_at: at,
            ended_at: at + time::Duration::minutes(minutes),
            energy: emob_core::Energy::from_wh(rust_decimal::Decimal::from(
                self.rng.between(500, 40_000),
            ))
            .unwrap_or(emob_core::Energy::ZERO),
            clock_aligned: false,
            connected_before_charging: time::Duration::seconds(10),
        };
        let records = meter.map(|m| m.charge(&plan, &[]).records);
        let readings: Vec<Reading> = if let Some(records) = &records {
            records
                .iter()
                .map(|record| Reading::Signed(record.clone()))
                .collect()
        } else {
            let mut register = self.rng.between(0, 1_000_000);
            let mut out = Vec::new();
            for _ in 0..self.rng.between(2, 5) {
                out.push(Reading::Plain(register));
                register += self.rng.between(0, 5_000);
            }
            out
        };
        for record in records.iter().flatten() {
            self.past_records.push(record.clone());
        }
        trim(&mut self.past_records);

        let begin = rfc3339(plan.started_at);
        let end = rfc3339(plan.ended_at);
        let mut calls = vec![
            self.status(&begin, "Preparing", "Occupied"),
            self.authorize(&card),
        ];
        if self.v16() {
            calls.extend(Self::session_v16(&card, &readings, &begin, &end));
        } else {
            let id = format!("HX-{:016X}", self.rng.next_u64());
            self.past_ids.push(id.clone());
            trim(&mut self.past_ids);
            calls.extend(Self::session_v2x(&id, &card, &readings, &begin, &end));
        }
        calls.push(self.status(&end, "Available", "Available"));
        calls
    }

    fn session_v16(card: &str, readings: &[Reading], begin: &str, end: &str) -> Vec<Call> {
        let tx = placeholder(0);
        let first = readings.first().map_or(0, Reading::register);
        let last = readings.last().map_or(0, Reading::register);
        let mut calls = vec![
            Call::new(
                "StartTransaction",
                json!({ "connectorId": 1, "idTag": card, "meterStart": first, "timestamp": begin }),
            )
            .playing(Role::Start),
        ];
        let middle = readings.len().saturating_sub(1);
        let values: Vec<Value> = readings[..middle]
            .iter()
            .enumerate()
            .map(|(i, reading)| {
                let context = if i == 0 {
                    "Transaction.Begin"
                } else {
                    "Sample.Periodic"
                };
                json!({ "timestamp": begin, "sampledValue": [reading.sampled_v16(context)] })
            })
            .collect();
        if !values.is_empty() {
            calls.push(
                Call::new(
                    "MeterValues",
                    json!({ "connectorId": 1, "transactionId": tx, "meterValue": values }),
                )
                .playing(Role::Update),
            );
        }
        let mut stop = json!({
            "meterStop": last, "timestamp": end, "transactionId": tx,
            "reason": "Local", "idTag": card,
        });
        if let Some(reading) = readings.last() {
            stop["transactionData"] = json!([{
                "timestamp": end, "sampledValue": [reading.sampled_v16("Transaction.End")],
            }]);
        }
        calls.push(Call::new("StopTransaction", stop).playing(Role::End));
        calls
    }

    fn session_v2x(
        id: &str,
        card: &str,
        readings: &[Reading],
        begin: &str,
        end: &str,
    ) -> Vec<Call> {
        let last = readings.len().saturating_sub(1);
        readings
            .iter()
            .enumerate()
            .map(|(seq, reading)| {
                let (kind, trigger, context, role) = if seq == 0 {
                    ("Started", "Authorized", "Transaction.Begin", Role::Start)
                } else if seq == last {
                    ("Ended", "EVDeparted", "Transaction.End", Role::End)
                } else {
                    ("Updated", "MeterValuePeriodic", "Sample.Periodic", Role::Update)
                };
                let instant = if seq == last { end } else { begin };
                let mut info = json!({ "transactionId": id });
                if role == Role::End {
                    info["stoppedReason"] = json!("EVDisconnected");
                } else {
                    info["chargingState"] = json!("Charging");
                }
                let mut payload = json!({
                    "eventType": kind, "triggerReason": trigger,
                    "timestamp": instant, "seqNo": seq,
                    "transactionInfo": info,
                    "evse": { "id": 1, "connectorId": 1 },
                    "meterValue": [{ "timestamp": instant, "sampledValue": [reading.sampled_v2x(context)] }],
                });
                if seq == 0 {
                    payload["idToken"] = json!({ "idToken": card, "type": "ISO14443" });
                }
                Call::new("TransactionEvent", payload).playing(role)
            })
            .collect()
    }

    /// Anything a station says outside a session.
    #[allow(clippy::too_many_lines)]
    fn chatter(&mut self, at: time::OffsetDateTime) -> Call {
        let t = rfc3339(at);
        let csr = "-----BEGIN CERTIFICATE REQUEST-----\nMIIBHjCBxAIBADBiMQswCQYDVQQGEwJERTEPMA0GA1UECgwGSG9zdGlsZTEP\n-----END CERTIFICATE REQUEST-----";
        if self.v16() {
            let choices: [(&str, Value); 11] = [
                ("Heartbeat", json!({})),
                (
                    "DataTransfer",
                    json!({ "vendorId": "HostileWorks", "messageId": "probe", "data": "x" }),
                ),
                (
                    "FirmwareStatusNotification",
                    json!({ "status": "Installed" }),
                ),
                ("DiagnosticsStatusNotification", json!({ "status": "Idle" })),
                (
                    "SecurityEventNotification",
                    json!({ "type": "StartupOfTheDevice", "timestamp": t }),
                ),
                ("LogStatusNotification", json!({ "status": "Idle" })),
                ("SignCertificate", json!({ "csr": csr })),
                (
                    "SignedFirmwareStatusNotification",
                    json!({ "status": "Installed" }),
                ),
                (
                    "StatusNotification",
                    json!({ "connectorId": 0, "errorCode": "OtherError", "status": "Faulted", "timestamp": t, "info": "hostile", "vendorErrorCode": "HX" }),
                ),
                (
                    "StatusNotification",
                    json!({ "connectorId": 2, "errorCode": "NoError", "status": "Available" }),
                ),
                (
                    "MeterValues",
                    json!({ "connectorId": 0, "meterValue": [{ "timestamp": t, "sampledValue": [{ "value": "1234", "measurand": "Energy.Active.Import.Register", "unit": "Wh" }] }] }),
                ),
            ];
            let (action, payload) = self.choose(&choices).clone();
            return Call::new(action, payload);
        }
        let mut choices: Vec<(&str, Value)> = vec![
            ("Heartbeat", json!({})),
            (
                "DataTransfer",
                json!({ "vendorId": "HostileWorks", "messageId": "probe", "data": "x" }),
            ),
            (
                "FirmwareStatusNotification",
                json!({ "status": "Installed" }),
            ),
            (
                "SecurityEventNotification",
                json!({ "type": "StartupOfTheDevice", "timestamp": t }),
            ),
            ("LogStatusNotification", json!({ "status": "Idle" })),
            ("SignCertificate", json!({ "csr": csr })),
            (
                "Get15118EVCertificate",
                json!({ "iso15118SchemaVersion": "urn:iso:15118:2:2013:MsgDef", "action": "Install", "exiRequest": "AAAA" }),
            ),
            (
                "NotifyReport",
                json!({ "requestId": 1, "generatedAt": t, "seqNo": 0, "reportData": [{ "component": { "name": "ChargingStation" }, "variable": { "name": "Model" }, "variableAttribute": [{ "value": "HX-1" }] }] }),
            ),
            (
                "NotifyEvent",
                json!({ "generatedAt": t, "seqNo": 0, "eventData": [{ "eventId": 1, "timestamp": t, "trigger": "Alerting", "actualValue": "x", "component": { "name": "Connector" }, "variable": { "name": "Problem" }, "eventNotificationType": "HardWiredNotification" }] }),
            ),
            (
                "ReservationStatusUpdate",
                json!({ "reservationId": 1, "reservationUpdateStatus": "Expired" }),
            ),
            (
                "MeterValues",
                json!({ "evseId": 1, "meterValue": [{ "timestamp": t, "sampledValue": [{ "value": 1234.5, "measurand": "Energy.Active.Import.Register" }] }] }),
            ),
            (
                "StatusNotification",
                json!({ "timestamp": t, "connectorStatus": "Faulted", "evseId": 2, "connectorId": 1 }),
            ),
            (
                "GetCertificateStatus",
                json!({ "ocspRequestData": { "hashAlgorithm": "SHA256", "issuerNameHash": "00", "issuerKeyHash": "00", "serialNumber": "01", "responderURL": "http://127.0.0.1:9/ocsp" } }),
            ),
            (
                "NotifyEVChargingNeeds",
                json!({ "evseId": 1, "chargingNeeds": { "requestedEnergyTransfer": "DC" } }),
            ),
            (
                "NotifyCustomerInformation",
                json!({ "data": "x", "seqNo": 0, "generatedAt": t, "requestId": 1 }),
            ),
        ];
        if self.dialect == Dialect::V2_1 {
            choices.push((
                "NotifySettlement",
                json!({ "pspRef": format!("HX-PSP-{}", self.rng.below(1000)), "status": "Settled", "settlementAmount": 12.34, "settlementTime": t }),
            ));
        }
        let (action, payload) = self.choose(&choices).clone();
        Call::new(action, payload)
    }

    /// Reach a state with compliant messages, then break it.
    #[allow(clippy::too_many_lines)]
    fn sequence_mutation(
        &mut self,
        calls: &mut Vec<Call>,
        cards: Cards<'_>,
    ) -> Option<&'static str> {
        let find = |calls: &[Call], role| calls.iter().position(|c| c.role == role);
        let start = find(calls, Role::Start)?;
        let end = calls.iter().rposition(|c| c.role == Role::End)?;
        // An earlier mutation may have put the end first.
        let (start, end) = (start.min(end), start.max(end));
        let v16 = self.v16();
        Some(match self.rng.below(13) {
            0 => {
                let stop = calls.remove(end);
                calls.insert(start, stop);
                "stop_before_start"
            }
            1 => {
                let mut again = calls[end].clone();
                if !v16 {
                    bump_seq(&mut again.payload, 1);
                }
                calls.insert(end + 1, again);
                "end_twice"
            }
            2 => {
                let update = calls
                    .iter()
                    .find(|c| c.role == Role::Update)
                    .cloned()
                    .unwrap_or_else(|| calls[end].clone());
                let mut after = update;
                if !v16 {
                    set(&mut after.payload, "eventType", json!("Updated"));
                    set(&mut after.payload, "seqNo", json!(end + 7));
                }
                calls.insert(end + 1, after);
                "update_after_end"
            }
            3 => {
                if !self.backwards(calls) {
                    return None;
                }
                "register_backwards"
            }
            4 => {
                let index = start + self.pick(end - start + 1);
                let unknown = if v16 {
                    json!(placeholder(5))
                } else {
                    json!(format!("HX-NOBODY-{:X}", self.rng.below(1 << 32)))
                };
                set_transaction(&mut calls[index].payload, v16, unknown);
                "unknown_transaction"
            }
            5 => {
                let mut second = calls[start].clone();
                if v16 {
                    // A second start, while the first is open on the same
                    // connector.
                } else {
                    let id = format!("HX-{:016X}", self.rng.next_u64());
                    set_transaction(&mut second.payload, false, json!(id));
                }
                calls.insert(start + 1, second);
                "second_start"
            }
            6 => {
                let card = if cards.refused.is_empty() || self.rng.one_in(2) {
                    format!("HX{:012X}", self.rng.below(1 << 48))
                } else {
                    (*self.choose(cards.refused)).to_owned()
                };
                for call in calls.iter_mut() {
                    replace_card(&mut call.payload, &card);
                }
                "refused_card"
            }
            7 if !v16 && !self.past_ids.is_empty() => {
                let old = self.choose(&self.past_ids.clone()).clone();
                for call in calls.iter_mut() {
                    if call.role != Role::Other {
                        set_transaction(&mut call.payload, false, json!(old));
                    }
                }
                "reused_transaction_id"
            }
            8 if !self.past_records.is_empty() => {
                let old = self.choose(&self.past_records.clone()).clone();
                let index = start + self.pick(end - start + 1);
                if !replace_signed(&mut calls[index].payload, &old) {
                    return None;
                }
                "replayed_record"
            }
            9 => {
                let index = start + self.pick(end - start + 1);
                let again = calls[index].clone();
                calls.insert(index + 1, again);
                "retry"
            }
            10 if calls.len() > 2 => {
                let index = self.pick(calls.len() - 1);
                calls.swap(index, index + 1);
                "swap"
            }
            11 => {
                let index = start + self.pick(end - start + 1);
                calls.remove(index);
                "drop"
            }
            _ => {
                // The station reboots mid-session and carries on.
                let boot = self.boot();
                let index = start + 1 + self.pick(end - start);
                calls.insert(index, boot);
                "reboot_mid_session"
            }
        })
    }

    /// Make one session's register run backwards.
    fn backwards(&mut self, calls: &mut [Call]) -> bool {
        let v16 = self.v16();
        let mut registers: Vec<(usize, Value)> = Vec::new();
        for (index, call) in calls.iter().enumerate() {
            if call.role != Role::Other
                && let Some(sample) = first_sample(&call.payload)
            {
                registers.push((index, sample.clone()));
            }
        }
        if registers.len() < 2 {
            if v16 && let Some(stop) = calls.iter_mut().find(|c| c.role == Role::End) {
                set(&mut stop.payload, "meterStop", json!(-1));
                return true;
            }
            return false;
        }
        // The last reading carries the first one's register, and the first
        // the last's: every signature still verifies.
        let (first, last) = (registers[0].clone(), registers[registers.len() - 1].clone());
        set_first_sample(&mut calls[first.0].payload, last.1);
        set_first_sample(&mut calls[last.0].payload, first.1);
        if v16 && let Some(stop) = calls.iter_mut().find(|c| c.role == Role::End) {
            set(&mut stop.payload, "meterStop", json!(0));
        }
        true
    }

    fn frame_mutation(
        &mut self,
        frames: &mut Vec<String>,
        choice: u64,
        at: time::OffsetDateTime,
    ) -> &'static str {
        let index = self.pick(frames.len().max(1)).min(frames.len());
        let name = FRAME_MUTATIONS[usize::try_from(choice).unwrap_or(0) % FRAME_MUTATIONS.len()];
        let id = self.message_id();
        let inserted = match name {
            "message_id_reused" if index > 0 => {
                let earlier = message_id_of(&frames[index - 1]);
                let current = message_id_of(&frames[index]);
                if let (Some(earlier), Some(current)) = (earlier, current) {
                    frames[index] = frames[index].replacen(
                        &format!("\"{current}\""),
                        &format!("\"{earlier}\""),
                        1,
                    );
                }
                None
            }
            "unsolicited_result" => Some(format!("[3,\"{id}\",{{\"status\":\"Accepted\"}}]")),
            "unsolicited_error" => Some(format!(
                "[4,\"{id}\",\"GenericError\",\"nobody asked\",{{}}]"
            )),
            "unknown_action" => Some(frame(&id, "FlyToTheMoon", "{}")),
            "action_case" => Some(frame(&id, "heartbeat", "{}")),
            "wrong_version_action" => Some(if self.v16() {
                frame(
                    &id,
                    "TransactionEvent",
                    &format!(
                        "{{\"eventType\":\"Started\",\"timestamp\":\"{}\",\"triggerReason\":\"Authorized\",\"seqNo\":0,\"transactionInfo\":{{\"transactionId\":\"HX-WRONG\"}}}}",
                        rfc3339(at)
                    ),
                )
            } else {
                frame(
                    &id,
                    "StartTransaction",
                    &format!(
                        "{{\"connectorId\":1,\"idTag\":\"HX0\",\"meterStart\":0,\"timestamp\":\"{}\"}}",
                        rfc3339(at)
                    ),
                )
            }),
            "message_id_shape" => Some(match self.rng.below(5) {
                0 => "[2,12345,\"Heartbeat\",{}]".to_owned(),
                1 => "[2,\"\",\"Heartbeat\",{}]".to_owned(),
                2 => format!("[2,\"{}\",\"Heartbeat\",{{}}]", "i".repeat(37)),
                3 => "[2,null,\"Heartbeat\",{}]".to_owned(),
                _ => "[2,\"\u{202e}\u{0}\",\"Heartbeat\",{}]".to_owned(),
            }),
            _ => Some((*self.choose(MALFORMED)).replace("ID", &id)),
        };
        if let Some(text) = inserted {
            frames.insert(index, text);
        }
        name
    }
}

/// Frame-level mutations, by name.
const FRAME_MUTATIONS: [&str; 8] = [
    "message_id_reused",
    "unsolicited_result",
    "unsolicited_error",
    "unknown_action",
    "action_case",
    "wrong_version_action",
    "message_id_shape",
    "malformed_frame",
];

/// Frames that are not an OCPP-J message, or barely.
const MALFORMED: &[&str] = &[
    "",
    "[",
    "null",
    "{}",
    "[]",
    "[2]",
    "[2,\"ID\"]",
    "[2,\"ID\",\"Heartbeat\"]",
    "[2,\"ID\",\"Heartbeat\",{},{}]",
    "[2,\"ID\",\"Heartbeat\",[]]",
    "[2,\"ID\",\"Heartbeat\",null]",
    "[2,\"ID\",\"Heartbeat\",\"{}\"]",
    "[2,\"ID\",17,{}]",
    "[5,\"ID\",\"Heartbeat\",{}]",
    "[6,\"ID\",\"Heartbeat\",{}]",
    "[7,\"ID\",\"Heartbeat\",{}]",
    "[-1,\"ID\",\"Heartbeat\",{}]",
    "[2.0,\"ID\",\"Heartbeat\",{}]",
    "\u{feff}[2,\"ID\",\"Heartbeat\",{}]",
    "[2,\"ID\",\"Heartbeat\",{}]trailing",
    "  [2,\"ID\",\"Heartbeat\",{}]\n",
    "[2,\"ID\",\"Heartbeat\",{\"a\":\"\\ud800\"}]",
    "[2,\"ID\",\"Heartbeat\",{\"a\":1,\"a\":2}]",
    "[3,\"ID\"]",
    "[4,\"ID\",\"NotAnError\"]",
];

/// One OCPP-J CALL.
fn frame(id: &str, action: &str, payload: &str) -> String {
    format!("[2,{},{},{payload}]", Value::from(id), Value::from(action))
}

/// The id of a CALL frame.
fn message_id_of(frame: &str) -> Option<String> {
    let value: Value = serde_json::from_str(frame).ok()?;
    value.get(1)?.as_str().map(ToOwned::to_owned)
}

fn trim(memory: &mut Vec<String>) {
    if memory.len() > MEMORY {
        let excess = memory.len() - MEMORY;
        memory.drain(..excess);
    }
}

/// An instant as OCPP writes it.
fn rfc3339(at: time::OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .replace_nanosecond(0)
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "2026-01-01T00:00:00Z".to_owned())
}

/// A meter reading a session carries.
#[derive(Debug, Clone)]
enum Reading {
    /// An OCMF record the meter signed.
    Signed(String),
    /// A register in watt-hours, unsigned.
    Plain(u64),
}

impl Reading {
    fn register(&self) -> u64 {
        match self {
            Self::Plain(wh) => *wh,
            // 1.6's `meterStart`/`meterStop` carry the lifetime register,
            // which nothing bills; the signed record is what counts.
            Self::Signed(_) => 0,
        }
    }

    fn sampled_v16(&self, context: &str) -> Value {
        match self {
            Self::Signed(record) => json!({
                "value": json!({ "signedMeterData": record, "signingMethod": "", "encodingMethod": "OCMF" }).to_string(),
                "context": context, "format": "SignedData",
                "measurand": "Energy.Active.Import.Register",
            }),
            Self::Plain(wh) => json!({
                "value": wh.to_string(), "context": context,
                "measurand": "Energy.Active.Import.Register", "unit": "Wh",
            }),
        }
    }

    fn sampled_v2x(&self, context: &str) -> Value {
        match self {
            Self::Signed(record) => json!({
                "value": 0, "context": context,
                "measurand": "Energy.Active.Import.Register",
                "signedMeterValue": {
                    "signedMeterData": record, "signingMethod": "",
                    // Required by the schema; an empty claim decides nothing.
                    "encodingMethod": "OCMF", "publicKey": "",
                },
            }),
            Self::Plain(wh) => json!({
                "value": wh, "context": context,
                "measurand": "Energy.Active.Import.Register",
            }),
        }
    }
}

/// The first sampled value of a 1.6 or 2.x transaction message.
fn first_sample(payload: &Value) -> Option<&Value> {
    ["meterValue", "transactionData"]
        .iter()
        .find_map(|key| payload.get(key))
        .and_then(|values| values.get(0))
        .and_then(|value| value.get("sampledValue"))
        .and_then(|samples| samples.get(0))
}

fn set_first_sample(payload: &mut Value, sample: Value) {
    for key in ["meterValue", "transactionData"] {
        if let Some(slot) = payload
            .get_mut(key)
            .and_then(|values| values.get_mut(0))
            .and_then(|value| value.get_mut("sampledValue"))
            .and_then(|samples| samples.get_mut(0))
        {
            *slot = sample;
            return;
        }
    }
}

/// Set `key` where `value` is still an object: an earlier mutation may have
/// made it something else.
fn set(value: &mut Value, key: &str, to: Value) {
    if let Value::Object(map) = value {
        map.insert(key.to_owned(), to);
    }
}

fn set_transaction(payload: &mut Value, v16: bool, id: Value) {
    if v16 {
        if payload.get("transactionId").is_some() {
            set(payload, "transactionId", id);
        }
    } else if let Some(info) = payload.get_mut("transactionInfo") {
        set(info, "transactionId", id);
    }
}

fn bump_seq(payload: &mut Value, by: u64) {
    if let Some(seq) = payload.get("seqNo").and_then(Value::as_u64) {
        set(payload, "seqNo", json!(seq + by));
    }
}

fn replace_card(value: &mut Value, card: &str) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map.iter_mut() {
                if (key == "idTag" || key == "idToken") && inner.is_string() {
                    *inner = json!(card);
                } else {
                    replace_card(inner, card);
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(|v| replace_card(v, card)),
        _ => {}
    }
}

/// Put `record` in place of the signed record `payload` carries.
fn replace_signed(value: &mut Value, record: &str) -> bool {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(_)) = map.get("signedMeterData") {
                map.insert("signedMeterData".into(), json!(record));
                return true;
            }
            if map.get("format").and_then(Value::as_str) == Some("SignedData") {
                map.insert(
                    "value".into(),
                    json!(json!({ "signedMeterData": record, "signingMethod": "", "encodingMethod": "OCMF" }).to_string()),
                );
                return true;
            }
            map.values_mut().any(|v| replace_signed(v, record))
        }
        Value::Array(items) => items.iter_mut().any(|v| replace_signed(v, record)),
        _ => false,
    }
}

// ── field-aware mutation of any JSON document ─────────────────────────────

/// Where a sentinel sits in a rendered payload: the quoted string
/// `"RAW⟦n⟧"`, replaced by `raws[n]` verbatim.
fn sentinel(raws: &mut Vec<String>, text: String) -> Value {
    raws.push(text);
    Value::String(format!("RAW⟦{}⟧", raws.len() - 1))
}

/// `payload` as JSON text, with each sentinel replaced by its raw text — a
/// number no `f64` holds, a lone surrogate, nesting no serializer would
/// write.
#[must_use]
pub fn render_payload(payload: &Value, raws: &[String]) -> String {
    let mut text = payload.to_string();
    for (n, raw) in raws.iter().enumerate() {
        text = text.replace(&format!("\"RAW⟦{n}⟧\""), raw);
    }
    text
}

/// One step into a document.
#[derive(Debug, Clone)]
enum Step {
    Key(String),
    Index(usize),
}

fn nodes(value: &Value, at: &mut Vec<Step>, out: &mut Vec<Vec<Step>>) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                at.push(Step::Key(key.clone()));
                out.push(at.clone());
                nodes(inner, at, out);
                at.pop();
            }
        }
        Value::Array(items) => {
            for (index, inner) in items.iter().enumerate() {
                at.push(Step::Index(index));
                out.push(at.clone());
                nodes(inner, at, out);
                at.pop();
            }
        }
        _ => {}
    }
}

fn get_mut<'a>(value: &'a mut Value, path: &[Step]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |node, step| match step {
        Step::Key(key) => node.get_mut(key.as_str()),
        Step::Index(index) => node.get_mut(*index),
    })
}

fn parent_mut<'a>(value: &'a mut Value, path: &[Step]) -> Option<(&'a mut Value, Step)> {
    let (last, parent) = path.split_last()?;
    Some((get_mut(value, parent)?, last.clone()))
}

/// The `CiString` limit a field of this name has in OCPP 1.6 or 2.x, where
/// one is known; the mutation goes one past it.
fn limit_of(key: &str) -> Option<usize> {
    Some(match key {
        "idTag" | "chargePointVendor" | "chargePointModel" | "model" | "iccid" | "imsi"
        | "type" => 20,
        "chargePointSerialNumber"
        | "chargeBoxSerialNumber"
        | "serialNumber"
        | "meterType"
        | "meterSerialNumber" => 25,
        "idToken" | "transactionId" | "pspRef" => 36,
        "firmwareVersion" | "vendorName" | "info" | "vendorErrorCode" | "messageId"
        | "errorCode" | "name" => 50,
        "vendorId" | "techInfo" | "responderURL" | "url" | "uid" | "id" => 255,
        "value" | "actualValue" => 2500,
        "signedMeterData" | "exiRequest" | "csr" => 5600,
        _ => return None,
    })
}

const NUMBERS: &[&str] = &[
    "0",
    "-1",
    "1",
    "2147483647",
    "-2147483648",
    "2147483648",
    "-2147483649",
    "9223372036854775807",
    "-9223372036854775808",
    "18446744073709551615",
    "18446744073709551616",
    "9007199254740993",
    "1e400",
    "-1e400",
    "1e-400",
    "-0",
    "-0.0",
    "0.5",
    "1.0",
    "1E3",
    "123456789012345678901234567890123456789",
    "0.000000000000000000000000000001",
];

const STRINGS: &[&str] = &[
    "",
    " ",
    "\u{0}",
    "\r\n",
    "\t",
    "\u{1b}[31m",
    "\u{202e}gnp.exe",
    "\u{feff}",
    "\u{fffd}",
    "\u{ffff}",
    "😀😀😀",
    "Ω≈ç√∫",
    "e\u{301}",
    "../../../etc/passwd",
    "%s%n%x",
    "' OR '1'='1",
    "<script>alert(1)</script>",
    "${jndi:ldap://127.0.0.1/a}",
    "null",
    "NaN",
    "Infinity",
    "-1",
    "DE*ABC*E00001",
    "DE-MSP-C00000001-W",
];

const DATES: &[&str] = &[
    "0000-01-01T00:00:00Z",
    "9999-12-31T23:59:59Z",
    "1970-01-01T00:00:00Z",
    "2026-02-30T00:00:00Z",
    "2016-12-31T23:59:60Z",
    "2026-12-18T10:00:00+14:00",
    "2026-12-18T10:00:00-12:00",
    "2026-12-18T10:00:00",
    "2026-12-18",
    "2026-12-18T10:00:00.123456789123Z",
    "18.12.2026 10:00",
    "not a date",
];

/// Apply one field-aware mutation to `value` and name it.
///
/// Raw text a `Value` cannot hold — `1e400`, a lone surrogate, nesting deeper
/// than a serializer recurses — goes into `raws` behind a sentinel, and
/// [`render_payload`] puts it in.
#[allow(clippy::too_many_lines)]
pub fn mutate(rng: &mut Rng, value: &mut Value, raws: &mut Vec<String>) -> &'static str {
    let mut paths = Vec::new();
    nodes(value, &mut Vec::new(), &mut paths);
    let pick = |rng: &mut Rng, len: usize| usize::try_from(rng.below(len as u64)).unwrap_or(0);
    if paths.is_empty() {
        // Nothing inside: add something, or replace the whole document.
        if let Value::Object(map) = value {
            map.insert("hostile".into(), json!("x"));
            return "add_field";
        }
        *value = json!({ "hostile": [] });
        return "replace_document";
    }
    let path = paths[pick(rng, paths.len())].clone();
    let key = match path.last() {
        Some(Step::Key(key)) => key.clone(),
        _ => String::new(),
    };
    let Some(node) = get_mut(value, &path) else {
        return "none";
    };
    match rng.below(11) {
        0 => {
            if let Some((parent, step)) = parent_mut(value, &path) {
                match (parent, step) {
                    (Value::Object(map), Step::Key(key)) => {
                        map.shift_remove(&key);
                    }
                    (Value::Array(items), Step::Index(index)) => {
                        items.remove(index);
                    }
                    _ => {}
                }
            }
            "drop_field"
        }
        1 => {
            let target = if node.is_object() { node } else { value };
            if let Value::Object(map) = target {
                map.insert(
                    format!("hostile{}", rng.below(100)),
                    json!({ "nested": [1, "two", null] }),
                );
            }
            "add_field"
        }
        2 => {
            *node = match node {
                Value::String(_) => {
                    [json!(0), json!(true), json!(null), json!([]), json!({})][pick(rng, 5)].clone()
                }
                Value::Number(_) => {
                    [json!("1"), json!(null), json!(false), json!([1])][pick(rng, 4)].clone()
                }
                Value::Bool(_) => [json!("true"), json!(1), json!(null)][pick(rng, 3)].clone(),
                Value::Null => json!("null"),
                Value::Array(_) => [json!({}), json!("[]"), json!([null])][pick(rng, 3)].clone(),
                Value::Object(_) => [json!([]), json!("{}"), json!(null)][pick(rng, 3)].clone(),
            };
            "retype"
        }
        3 => {
            *node = sentinel(raws, NUMBERS[pick(rng, NUMBERS.len())].to_owned());
            "boundary_number"
        }
        4 => {
            let length = match limit_of(&key) {
                Some(limit) if !rng.one_in(4) => limit + 1,
                _ => [21, 37, 51, 256, 501, 1001, 2501, 5601, 70_000][pick(rng, 9)],
            };
            let unit = ["x", "é", "😀", "\u{0}"][pick(rng, 4)];
            *node = Value::String(unit.repeat(length));
            "oversized_string"
        }
        5 => {
            *node = Value::String(STRINGS[pick(rng, STRINGS.len())].to_owned());
            "hostile_string"
        }
        6 => {
            *node = Value::String(DATES[pick(rng, DATES.len())].to_owned());
            "hostile_date"
        }
        7 => {
            let depth = [64, 512, 4096][pick(rng, 3)];
            let text = if rng.one_in(2) {
                format!("{}{}", "[".repeat(depth), "]".repeat(depth))
            } else {
                format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth))
            };
            *node = sentinel(raws, text);
            "deep_nesting"
        }
        8 => {
            let raw = [
                "\"\\ud800\"",
                "\"\\udfff\\ud800\"",
                "\"\\u0000\"",
                "\"\\/\"",
            ][pick(rng, 4)]
            .to_owned();
            *node = sentinel(raws, raw);
            "escaped_string"
        }
        9 => {
            if let Value::String(text) = node {
                let variant = match rng.below(4) {
                    0 => text.to_lowercase(),
                    1 => text.to_uppercase(),
                    2 => format!("{text} "),
                    _ => format!("Hostile{}", rng.below(100)),
                };
                *node = Value::String(variant);
                "enum_variant"
            } else {
                *node = json!([node.clone(), node.clone()]);
                "wrapped_in_array"
            }
        }
        _ => {
            // A key twice: the second wins in most readers, the first in some.
            let first = match &*value {
                Value::Object(map) => map.keys().next().cloned(),
                _ => None,
            };
            if let (Some(first), Value::Object(map)) = (first, &mut *value) {
                let original = map.get(&first).cloned().unwrap_or(Value::Null);
                let twice = format!("{}, {}: null", original, Value::from(first.as_str()));
                map.insert(first, sentinel(raws, twice));
            }
            "duplicate_key"
        }
    }
}

/// A map from JSON, for an OCPI caller that wants a fresh object.
#[must_use]
pub fn object(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> time::OffsetDateTime {
        time::macros::datetime!(2026-12-18 10:00 UTC)
    }

    const CARDS: Cards<'static> = Cards {
        accepted: &["04A1B2C3D4E5F6"],
        refused: &["04DEADBEEF0001"],
    };

    #[test]
    fn one_seed_is_one_run() {
        for dialect in Dialect::ALL {
            let mut one = Hostile::new(7, dialect);
            let mut two = Hostile::new(7, dialect);
            for _ in 0..50 {
                assert_eq!(
                    one.sequence(at(), CARDS, None),
                    two.sequence(at(), CARDS, None)
                );
            }
        }
    }

    #[test]
    fn no_seed_makes_the_generator_panic() {
        let mut meter = VirtualStation::new(1, &mut Rng::stream(2026, "hostile"));
        for seed in 0..4 {
            for dialect in Dialect::ALL {
                let mut hostile = Hostile::new(seed, dialect);
                for _ in 0..150 {
                    let _ = hostile.sequence(at(), CARDS, Some(&mut meter));
                }
            }
        }
    }

    #[test]
    fn a_compliant_sequence_is_well_formed_json() {
        let mut hostile = Hostile::new(1, Dialect::V2_0_1);
        let mut compliant = 0;
        for _ in 0..200 {
            let sequence = hostile.sequence(at(), CARDS, None);
            if sequence.mutations.is_empty() {
                compliant += 1;
                for frame in &sequence.frames {
                    let value: Value = serde_json::from_str(frame).expect("JSON");
                    assert_eq!(value[0], 2, "{frame}");
                }
            }
        }
        assert!(compliant > 0, "some sequences stay compliant");
    }

    #[test]
    fn a_placeholder_is_resolved_to_the_allocated_id_or_none() {
        let frame = format!(
            "{{\"transactionId\":\"{}\",\"b\":\"{}\"}}",
            placeholder(0),
            placeholder(1)
        );
        assert_eq!(
            resolve(&frame, &[42]),
            "{\"transactionId\":42,\"b\":2000000001}"
        );
    }

    #[test]
    fn a_sentinel_puts_in_text_no_value_holds() {
        let mut raws = Vec::new();
        let value = json!({ "n": sentinel(&mut raws, "1e400".to_owned()) });
        assert_eq!(render_payload(&value, &raws), "{\"n\":1e400}");
    }

    #[test]
    fn a_sequence_survives_its_json() {
        let mut hostile = Hostile::new(3, Dialect::V1_6);
        let sequence = hostile.sequence(at(), CARDS, None);
        assert_eq!(Sequence::from_json(&sequence.to_json(3)), Some(sequence));
    }

    #[test]
    fn every_mutation_terminates_on_any_shape() {
        let mut rng = Rng::new(5);
        for _ in 0..2_000 {
            let mut value = json!({ "a": [1, { "b": "c" }], "d": null, "idTag": "x" });
            let mut raws = Vec::new();
            let _ = mutate(&mut rng, &mut value, &mut raws);
            let _ = render_payload(&value, &raws);
        }
    }
}
