//! What `csmsd` decided, as facts, and the state that is their fold.
//!
//! Each fact is appended before the station is answered, so a restart loses no session, record
//! or 1.6 transaction id. A transaction also keeps the `seqNo`s it has seen, so a message sent
//! again is recognised after a restart as before one.

mod connector;

use std::collections::{BTreeMap, BTreeSet};

use emob_cdr::{Cdr, CdrLedger};
use emob_core::{ContractId, EvseId, PartyId};
use emob_ocpp::{Transaction, TransactionEvent};
use emob_service::journal::{Kinded, Personal};
use serde::{Deserialize, Serialize};

use emob_core::TimeZone;
use emob_session::success::{Cause, Daily, Ending, cause_of_refusal};

use crate::Outcome;
use crate::authorize::Answer;
use crate::certificates::StationCertificate;
use crate::station::{MeterIdentity, Report, StationIdentity};

/// A transaction, by the station that runs it and the id it carries.
pub type Key = (String, String);

/// One fact `csmsd` decided.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "fact", rename_all = "snake_case")]
pub enum Event {
    /// Direct response to the current OCPP 2.1 station tariff.
    StationTariff {
        /// Station the CSMS addressed.
        station: String,
        /// What was attempted and observed.
        delivery: StationTariff,
    },
    /// Public terms activated by an estate configuration change.
    PublicOfferPublished {
        /// The reproducible terms.
        snapshot: Box<emob_service::estate::RetailTerms>,
    },
    /// The daemon restarted and pre-restart connector availability became unknown.
    PublicationRestarted {
        /// Restart time on the source clock.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A timestamped connector status from the registered single-point station.
    ConnectorObserved {
        /// Reporting station.
        station: String,
        /// Receipt time on the CSMS clock. Earlier journals filtered future timestamps before append.
        #[serde(with = "time::serde::rfc3339::option", default)]
        received_at: Option<time::OffsetDateTime>,
        /// Source status and time.
        observation: Option<emob_service::publication::ConnectorObservation>,
        /// The error code it named with it, when it named one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fault: Option<String>,
    },
    /// A 1.6 transaction id was handed out.
    Allocated {
        /// The id.
        id: i32,
        /// The station it was handed to.
        station: String,
        /// The start it answers, so the same start sent again gets the same id.
        start: Start,
    },
    /// What `empd` answered on whether a token may charge. No answer is recorded as `Invalid`.
    Authorized {
        /// Which station asked.
        station: String,
        /// The transaction it was asked for, when it was asked at a start.
        transaction: Option<String>,
        /// What was answered, with its reason. It names the card: kept in
        /// the spool under the contract it bills, erased with it.
        answer: Personal<Box<Answer>>,
        /// The generation of an accepted Plug & Charge contract, outside the
        /// personal answer: the point's AFIR evidence outlives the eMAID.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plug_and_charge: Option<emob_pnc::Generation>,
        /// When `csmsd` decided it — the instant that dates the attempt it
        /// ends.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A billable transaction event was accepted.
    Observed {
        /// Which station.
        station: String,
        /// Which transaction.
        transaction: String,
        /// The point it was provisioned as.
        evse: EvseId,
        /// The event.
        event: TransactionEvent,
        /// Its `seqNo`, which OCPP 1.6 has none of.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<i32>,
    },
    /// A message the station had already delivered arrived again.
    Retried {
        /// Which station.
        station: String,
        /// Which transaction.
        transaction: String,
    },
    /// Live updates owed to `roamd` and subscribers: a partner's session, a
    /// point's status.
    Announced {
        /// What is owed.
        deliveries: Vec<Delivery>,
    },
    /// A transaction reached a record. When somebody pays for it, the deliveries it owes are in the
    /// same fact, so no restart can separate them.
    Settled {
        /// Which station.
        station: String,
        /// Which transaction.
        transaction: String,
        /// The record.
        cdr: Box<Cdr>,
        /// What it meant for the operator queue.
        outcome: Outcome,
        /// The deliveries the record owes.
        deliveries: Vec<Delivery>,
        /// When `csmsd` decided it — the instant that dates the attempt it
        /// ends.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// The station's payment terminal reported a card payment `[AFIR Art. 5(1)]` (OCPP 2.1
    /// `NotifySettlement`). Recorded once per PSP reference.
    Paid {
        /// Which station.
        station: String,
        /// What the payment says.
        payment: Payment,
        /// When `csmsd` heard it.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// An operator published a month's success rate. Once per
    /// month: the first publication stands.
    ReliabilityPublished {
        /// Which month.
        month: emob_session::reliability::Month,
        /// What was published, by whom, from which cut.
        publication: crate::reliability::Publication,
    },
    /// Something about the year's THG-Quote was stated, made or filed.
    Quota {
        /// What.
        entry: Box<crate::quota::Entry>,
    },
    /// A car fed energy back, was planned to, or a month of it was settled.
    FeedBack {
        /// What.
        entry: Box<crate::feed_back::Entry>,
    },
    /// A receipt was issued for a transaction about to settle or be refused.
    ///
    /// Recorded before the verdict fact, and idempotent: the token is a function of the
    /// transaction's key, so a retried settlement issues the same receipt again.
    Receipted {
        /// Which station.
        station: String,
        /// Which transaction.
        transaction: String,
        /// What the page rests on.
        receipt: Receipt,
    },
    /// Something an operator has to read that settled nothing.
    Noted {
        /// The transaction it closes, when it closes one.
        closes: Option<Key>,
        /// What happened.
        outcome: Outcome,
        /// When `csmsd` decided it — the instant that dates the attempt it
        /// ends.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A receiver answered `2xx`.
    Delivered {
        /// The delivery id (the CDR key).
        id: String,
        /// To whom.
        to: Target,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A receiver refused the delivery for good; a person reads why.
    Refused {
        /// The delivery id.
        id: String,
        /// To whom.
        to: Target,
        /// What the receiver said.
        reason: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A station was heard while the fold held it offline or unknown
    /// — a transition, never a heartbeat.
    Online {
        /// Which station.
        station: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A station was silent past the heartbeat interval, found by the sweep.
    Offline {
        /// Which station.
        station: String,
        /// When it was last heard from.
        #[serde(with = "time::serde::rfc3339")]
        last_heard: time::OffsetDateTime,
        /// When the sweep found it.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A station booted and said what it is.
    Booted {
        /// Which station.
        station: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
        /// Why, in the station's word (`PowerUp`, `RemoteReset`, …).
        reason: String,
        /// What it says it is.
        identity: StationIdentity,
    },
    /// A station presented another certificate than the last one.
    CertificatePresented {
        /// Which station.
        station: String,
        /// What it says.
        certificate: StationCertificate,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A certificate was signed for a station, before it is sent.
    CertificateSigned {
        /// Which station.
        station: String,
        /// What it says.
        certificate: StationCertificate,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A billed session's signed records name a meter other than the one the
    /// fold holds for that point.
    Metered {
        /// Which station.
        station: String,
        /// The point.
        evse: String,
        /// What the meter signed about itself.
        meter: MeterIdentity,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A station joined the registry — from the estate at start,
    /// or from an operator. Only the password's hash is ever in it.
    StationRegistered {
        /// Newly applicable public provider terms, atomic with the assignment.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        offers: Vec<emob_service::estate::RetailTerms>,
        /// The record, as the estate spells a station.
        station: Box<emob_service::estate::Station>,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A registered station's record was replaced.
    StationUpdated {
        /// Newly applicable public provider terms.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        offers: Vec<emob_service::estate::RetailTerms>,
        /// The new record.
        station: Box<emob_service::estate::Station>,
        /// Why, in the operator's words.
        reason: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A station left the registry; its next connection is refused.
    StationRetired {
        /// Which.
        identity: String,
        /// Why.
        reason: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// An operator's note on a station.
    StationNoted {
        /// Which station.
        identity: String,
        /// Its number on that station, from 1.
        number: u64,
        /// Who wrote it, as the actor reads.
        by: String,
        /// What it says, cleaned and bounded.
        text: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A note taken off a station; the fact that wrote it stays.
    NoteRemoved {
        /// Which station.
        identity: String,
        /// Which note.
        number: u64,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A point held for one card until a time. The card is its
    /// provider's reference and a masked tail, never the UID.
    Reserved {
        /// Which station.
        station: String,
        /// Its number on that station, from 1 — the `reservationId` sent.
        number: u64,
        /// The provider's keyed digest of the card's UID.
        reference: String,
        /// The UID's last two characters, for a person to recognise it.
        card: String,
        /// Held until.
        #[serde(with = "time::serde::rfc3339")]
        until: time::OffsetDateTime,
        /// Who asked, as the actor reads.
        by: String,
        /// Why.
        reason: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A remote start was admitted on its station's feeder: the feeder holds
    /// `limit_kw` for it until its transaction ends, the start is released, or nobody
    /// plugged in within [`ADMISSION_LAPSES`] after its delay.
    Admitted {
        /// Which station.
        station: String,
        /// Which feeder.
        feeder: String,
        /// The most the start may draw.
        limit_kw: rust_decimal::Decimal,
        /// How long it waits before drawing.
        delay_seconds: u32,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A station of a § 14a site confirmed what it may draw when nobody steers
    /// it, or left the site (`None`). Put back after every boot.
    StandingLimit {
        /// Which station.
        station: String,
        /// The limit, in kW.
        kw: Option<rust_decimal::Decimal>,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// An agent called the gate: what it named, before anything was decided.
    AgentCalled {
        /// The agent.
        agent: String,
        /// The call's id, which the answer carries.
        call: String,
        /// The case it named, when the call could be read.
        case: Option<String>,
        /// The tool it named.
        tool: Option<String>,
        /// The station it named.
        station: Option<String>,
        /// The body as sent, at most 4 KiB of it.
        sent: String,
        /// SHA-256 of the manifest it was judged under.
        manifest: String,
        /// The agent's signature over `sent`; none when it does not count.
        signed: Option<emob_service::agent::Proof>,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// An agent's call was refused; nothing was sent.
    AgentRefused {
        /// The agent.
        agent: String,
        /// The call.
        call: String,
        /// Why, as the answer says it.
        reason: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// An agent's command is about to be handed to the station.
    AgentSent {
        /// The agent.
        agent: String,
        /// The call.
        call: String,
        /// The case it acts in.
        case: String,
        /// Which station.
        station: String,
        /// Which tool.
        tool: String,
        /// The key the agent asked under: asked again, the first answer stands.
        once: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// The desk paused an agent: the gate sends nothing for it.
    AgentPaused {
        /// The agent.
        agent: String,
        /// Who paused it, as the desk names them.
        by: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// The desk let a paused agent act again.
    AgentResumed {
        /// The agent.
        agent: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// What came of an agent's command; `unknown` holds the station.
    AgentAnswered {
        /// The agent.
        agent: String,
        /// The call.
        call: String,
        /// Which station.
        station: String,
        /// Which tool.
        tool: String,
        /// `accepted`, `rejected`, `scheduled`, `not_supported`, `unknown` or `refused`.
        outcome: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// The desk decided an agent's unanswered command: the hold ends.
    AgentSettled {
        /// Which station.
        station: String,
        /// Which tool's hold.
        tool: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// An admitted start did not happen: the station refused it or did not answer.
    Released {
        /// Which station.
        station: String,
        /// Why, as the station or the CSMS said it.
        why: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A reservation is over.
    ReservationEnded {
        /// Which station.
        station: String,
        /// Which reservation.
        number: u64,
        /// How.
        how: Ended,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A station's firmware or security report.
    Reported {
        /// Which station.
        station: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
        /// What it reported.
        report: Report,
    },
}

impl Kinded for Event {
    fn kind(&self) -> &'static str {
        match self {
            Self::PublicOfferPublished { .. } => "public_offer_published",
            Self::Allocated { .. } => "allocated",
            Self::Authorized { .. } => "authorized",
            Self::Observed { .. } => "observed",
            Self::Retried { .. } => "retried",
            Self::Settled { .. } => "settled",
            Self::Announced { .. } => "announced",
            Self::Receipted { .. } => "receipted",
            Self::Paid { .. } => "paid",
            Self::ReliabilityPublished { .. } => "reliability_published",
            Self::Quota { .. } => "quota",
            Self::FeedBack { .. } => "feed_back",
            Self::Noted { .. } => "noted",
            Self::Delivered { .. } => "delivered",
            Self::Refused { .. } => "refused",
            Self::Online { .. } => "online",
            Self::Offline { .. } => "offline",
            Self::Booted { .. } => "booted",
            Self::CertificatePresented { .. } => "certificate_presented",
            Self::CertificateSigned { .. } => "certificate_signed",
            Self::Metered { .. } => "metered",
            Self::Reported { .. } => "reported",
            Self::StationTariff { .. } => "station_tariff",
            Self::PublicationRestarted { .. } => "publication_restarted",
            Self::ConnectorObserved { .. } => "connector_observed",
            Self::StationRegistered { .. } => "station_registered",
            Self::StationUpdated { .. } => "station_updated",
            Self::StationRetired { .. } => "station_retired",
            Self::StationNoted { .. } => "station_noted",
            Self::NoteRemoved { .. } => "note_removed",
            Self::Reserved { .. } => "reserved",
            Self::ReservationEnded { .. } => "reservation_ended",
            Self::Admitted { .. } => "admitted",
            Self::Released { .. } => "released",
            Self::StandingLimit { .. } => "standing_limit",
            Self::AgentCalled { .. } => "agent_called",
            Self::AgentRefused { .. } => "agent_refused",
            Self::AgentSent { .. } => "agent_sent",
            Self::AgentAnswered { .. } => "agent_answered",
            Self::AgentSettled { .. } => "agent_settled",
            Self::AgentPaused { .. } => "agent_paused",
            Self::AgentResumed { .. } => "agent_resumed",
        }
    }
}

/// What a driver's receipt rests on: the signed records the chain
/// read, and the SHA-256 of the token that opens it — never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    /// `hex(SHA-256(token))`.
    pub digest: String,
    /// The point the session ran at.
    pub evse: EvseId,
    /// The instant the key registry is consulted for — the session's start —
    /// or `None` when no signed value reached the chain.
    #[serde(with = "time::serde::rfc3339::option")]
    pub at: Option<time::OffsetDateTime>,
    /// The OCMF records the chain read, verbatim.
    pub signed: Vec<String>,
}

/// What a receipt says about its session, once the session is decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Billed: the record in the ledger.
    Billed(emob_cdr::CdrKey),
    /// Refused, with the chain's sentences and its typed findings.
    Refused {
        /// One sentence per problem.
        reasons: Vec<String>,
        /// The findings, each with the paragraph it rests on.
        findings: Vec<emob_eichrecht::Finding>,
    },
}

/// One issued receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The transaction.
    pub key: Key,
    /// What it rests on.
    pub receipt: Receipt,
    /// `None` between the receipt and the verdict; such a receipt is not shown.
    pub verdict: Option<Verdict>,
}

/// Whom a delivery is owed to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// The invoice.
    Billd,
    /// The partner.
    Roamd,
    /// The agents emob brings.
    Agentd,
    /// A system outside the estate, by its `[[subscribers]] name`.
    Subscriber(String),
}

impl Target {
    /// The two receivers of a record, in the order they are queued.
    pub const ESTATE: [Self; 2] = [Self::Billd, Self::Roamd];

    /// Its name.
    #[must_use]
    pub fn name(&self) -> &str {
        match self {
            Self::Billd => "billd",
            Self::Roamd => "roamd",
            Self::Agentd => "agentd",
            Self::Subscriber(name) => name,
        }
    }
}

/// An authorisation answer as the journal keeps it: about the contract the
/// card bills against.
#[must_use]
pub fn answered(answer: Answer) -> Personal<Box<Answer>> {
    let subject = answer
        .token
        .as_ref()
        .map(|token| token.contract_id.to_string())
        .unwrap_or_default();
    Personal::new(subject, Box::new(answer))
}

/// One event owed to one daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    /// The event's `id`, the `webhook-id` and the receiver's idempotency key:
    /// for a record, its CDR key.
    pub id: String,
    /// To whom.
    pub to: Target,
    /// The event's `type`. A record (`de.emob.cdr.issued`) is kept after it is
    /// delivered, so it can be fetched again; any other type is a live update,
    /// gone from the outbox once delivered or refused.
    #[serde(default = "record_kind", skip_serializing_if = "is_record")]
    pub kind: String,
    /// The `CloudEvent`, already encoded, so every attempt sends the same bytes.
    /// It carries the card's UID: kept in the spool for the record's
    /// retention, and empty once erased.
    #[serde(with = "emob_service::journal::kept")]
    pub body: String,
}

fn record_kind() -> String {
    emob_events::cdr::ISSUED.kind.to_owned()
}

/// A record's delivery is written as it always was: the type is implied.
fn is_record(kind: &str) -> bool {
    kind == emob_events::cdr::ISSUED.kind
}

impl Delivery {
    /// Whether it is a live update rather than a record.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        self.kind != emob_events::cdr::ISSUED.kind
    }
}

/// Where a delivery stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum DeliveryState {
    /// Owed, and retried until answered.
    Pending,
    /// Answered `2xx`.
    Delivered {
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// Refused for good.
    Refused {
        /// Why.
        reason: String,
    },
}

/// The token a transaction bills against, as `empd` presented it.
///
/// Travels to `billd` and `roamd`, which rebuild `emob_roam::RoamingToken`
/// through its validating constructor rather than trusting this shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Presented {
    /// The provider that issued it.
    pub issuer: PartyId,
    /// The uid the card carries.
    pub uid: String,
    /// What was presented.
    pub token_type: emob_roam::TokenType,
    /// The contract it bills against.
    pub contract_id: ContractId,
}

/// What identifies an OCPP 1.6 `StartTransaction` until the CSMS has answered it
/// with an id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Start {
    /// The connector.
    pub connector: i32,
    /// The meter's register, as the station wrote it.
    pub meter: i64,
    /// When the station says it started.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// Two bytes of the card's digest: enough to tell two cards at one instant
    /// apart, too few to say which card it was. This outlives the driver's data.
    pub card: u16,
}

impl Start {
    /// The start `card` made.
    #[must_use]
    pub fn new(connector: i32, meter: i64, at: time::OffsetDateTime, card: &str) -> Self {
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(card.as_bytes());
        Self {
            connector,
            meter,
            at,
            card: u16::from_be_bytes([digest[0], digest[1]]),
        }
    }
}

/// The `seqNo`s that arrived, as sorted inclusive ranges that do not touch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Seen(Vec<[i32; 2]>);

impl Seen {
    fn contains(&self, seq: i32) -> bool {
        let at = self.0.partition_point(|[_, to]| *to < seq);
        self.0.get(at).is_some_and(|[from, _]| *from <= seq)
    }

    fn insert(&mut self, seq: i32) {
        if self.contains(seq) {
            return;
        }
        let at = self.0.partition_point(|[_, to]| *to < seq);
        let after = self.0.get(at).is_some_and(|[from, _]| from - 1 == seq);
        let before = at > 0 && self.0[at - 1][1] + 1 == seq;
        match (before, after) {
            (true, true) => {
                self.0[at - 1][1] = self.0[at][1];
                self.0.remove(at);
            }
            (true, false) => self.0[at - 1][1] = seq,
            (false, true) => self.0[at][0] = seq,
            (false, false) => self.0.insert(at, [seq, seq]),
        }
    }

    /// What is missing between 0, where a transaction starts counting
    /// `[OCPP 2.1 Part 2 E01.FR.07]`, and the highest that arrived.
    fn missing(&self) -> Vec<[i32; 2]> {
        let mut next = 0;
        let mut missing = Vec::new();
        for &[from, to] in &self.0 {
            if from > next {
                missing.push([next, from - 1]);
            }
            next = next.max(to.saturating_add(1));
        }
        missing
    }
}

/// What a message about a transaction is, against everything already recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arrival {
    /// It has not been here before.
    New,
    /// The station sent it again.
    Repeated,
    /// Its transaction is already closed.
    AfterEnd,
}

/// What is kept of a closed transaction, to know a late message as one.
#[derive(Debug, Clone, Default)]
pub(crate) struct Closed {
    seen: Seen,
    started: Option<time::OffsetDateTime>,
    ended: Option<time::OffsetDateTime>,
    /// Closed without a record: its id cannot bill a later charge.
    refused: bool,
}

/// A transaction a station has opened and not yet closed.
#[derive(Debug, Clone)]
pub struct Open {
    /// What `emob-ocpp` assembles.
    pub transaction: Transaction,
    /// The station as it was registered when the transaction opened. A tariff
    /// or a point changed during a charge prices the next one
    /// `[AFIR Art. 5(4)]`.
    pub station: Option<Box<emob_service::estate::Station>>,
    /// The `seqNo`s that arrived.
    seen: Seen,
    /// When the station started another transaction without ending this one.
    pub superseded: Option<time::OffsetDateTime>,
    /// Messages delivered twice.
    pub retried_messages: usize,
    /// The `seqNo`s that have not arrived, as inclusive ranges.
    pub missing_messages: Vec<[i32; 2]>,
}

/// `csmsd`'s state: the fold of its journal.
#[derive(Debug)]
pub struct State {
    /// Every closed transaction, so a message about it is not a new charge.
    pub(crate) closed: BTreeMap<Key, Closed>,
    /// The last 1.6 start of each station and the id it was given.
    starts: BTreeMap<String, (Start, i32)>,
    /// The deliveries still owed, among all of [`Self::outbox`].
    owed: BTreeSet<(String, Target)>,
    pub(crate) investigations: crate::investigation::Investigations,
    /// Revision used for consistent paged publication.
    pub publication_revision: u64,
    /// Site revisions across changes of station membership and metadata.
    pub site_versions: BTreeMap<String, u32>,
    /// Transactions open now.
    pub inflight: BTreeMap<Key, Open>,
    /// The billable view.
    pub cdrs: CdrLedger,
    /// Everything that happened, in order.
    pub outcomes: Vec<Outcome>,
    /// The next 1.6 transaction id.
    pub next_1_6: i32,
    /// The answer each transaction started under.
    pub authorized: BTreeMap<Key, Answer>,
    /// Index of each refused start in `answers`, for idempotent station retries.
    pub refused: BTreeMap<Key, usize>,
    /// Every authorisation answer, in order, for the operator's question why a card was turned
    /// away.
    pub answers: Vec<(String, Answer)>,
    /// The outbox.
    pub outbox: BTreeMap<(String, Target), (Delivery, DeliveryState)>,
    /// The zone an attempt's day is read in — the estate's `[desk] time_zone`.
    pub zone: TimeZone,
    /// The charging success rate per day in [`State::zone`], folded from the
    /// same facts that bill.
    pub success: Daily,
    /// The position in [`State::outcomes`] of every refusal, ascending — what
    /// the operator view pages without scanning the outcomes.
    pub refusals: Vec<u64>,
    /// The transaction each billed record's receipt is filed under, by CDR
    /// key.
    pub receipt_for: BTreeMap<String, Key>,
    /// Receipts by the digest of their token.
    pub receipts: BTreeMap<String, Issued>,
    /// The digest each transaction's receipt is filed under.
    pub receipt_of: BTreeMap<Key, String>,
    /// What the platform knows of each station it has heard from.
    pub stations: BTreeMap<String, Known>,
    /// Who may connect, and as what: the registered stations, by
    /// identity. A retired one is not here.
    pub registry: BTreeMap<String, emob_service::estate::Station>,
    /// Live point to registry identity, rebuilt on replay.
    pub evse_registry: BTreeMap<String, String>,
    /// Public offer versions retained for drivers.
    pub offer_archive: crate::provider_price::Archive,
    /// Card payments the stations reported, by station and PSP reference.
    pub payments: BTreeMap<Key, Payment>,
    /// The months published, each once.
    pub published: BTreeMap<emob_session::reliability::Month, crate::reliability::Publication>,
    /// The THG-Quote of each obligation year.
    pub quota: crate::quota::Quota,
    /// What cars fed back.
    pub feed_back: crate::feed_back::FeedBack,
    /// Starts admitted on a feeder, by station.
    pub admitted: BTreeMap<String, Admitted>,
    /// What each station of a § 14a site may draw when nobody steers it, in kW.
    pub standing: BTreeMap<String, rust_decimal::Decimal>,
    /// What the agents' gate decides on: cases, sends and holds.
    pub agents: crate::agent::guard::Agents,
}

/// How long an admitted start may wait for its transaction after its delay.
pub const ADMISSION_LAPSES: time::Duration = time::Duration::minutes(10);

/// A start a feeder holds power for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Admitted {
    /// Which feeder.
    pub feeder: String,
    /// What it holds.
    pub limit_kw: rust_decimal::Decimal,
    /// When the hold lapses unless a transaction started.
    #[serde(with = "time::serde::rfc3339")]
    pub lapses: time::OffsetDateTime,
}

/// A card payment the station's terminal settled, or failed to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payment {
    /// The payment service provider's reference.
    pub psp_ref: String,
    /// `Settled`, `Canceled`, `Rejected` or `Failed`, as the station said.
    pub status: String,
    /// What the card was charged, in the station's currency.
    pub amount: rust_decimal::Decimal,
    /// When the terminal settled it.
    #[serde(with = "time::serde::rfc3339")]
    pub settled_at: time::OffsetDateTime,
    /// The transaction it paid for, when the station named one.
    pub transaction: Option<String>,
}

impl Payment {
    /// Whether the money moved.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        self.status == "Settled"
    }
}

impl State {
    /// The settled card payment for a transaction, if the station reported one.
    #[must_use]
    pub fn paid_for(&self, key: &Key) -> Option<&Payment> {
        self.payments.iter().find_map(|((station, _), payment)| {
            (station == &key.0
                && payment.is_settled()
                && payment.transaction.as_deref() == Some(key.1.as_str()))
            .then_some(payment)
        })
    }
}

/// One attempt to install the effective tariff on a station.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StationTariff {
    /// Full tariff fingerprint.
    pub version: String,
    /// Identity of this registration.
    pub facility_version: u32,
    /// Monotone boot count, including two boots at the same clock instant. Zero denotes a legacy receipt.
    #[serde(default)]
    pub boot_generation: u64,
    /// The boot answered before sending the request.
    #[serde(with = "time::serde::rfc3339")]
    pub boot: time::OffsetDateTime,
    /// When the attempt ended.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// Station response or local representation/transport failure.
    pub outcome: String,
    /// A later attempt may succeed after a transport failure.
    pub retry: bool,
}

/// What a point has shown, in operation, of the duties that bind from 1 January 2027: a settled
/// card payment `[AFIR Art. 5(1)]` and a Plug & Charge contract under each ISO 15118 generation
/// `[DA-656 Anh. 2.1.2]`, each with its first and last time.
///
/// It is evidence, not a verdict: whether a duty binds this point is for the obligation
/// calendar.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Afir {
    /// Settled payments its own terminal reported (`NotifySettlement`).
    pub card: Shown,
    /// Accepted contracts verified under ISO 15118-2 rules.
    pub iso15118_2: Shown,
    /// Accepted contracts verified under ISO 15118-20 rules.
    pub iso15118_20: Shown,
}

/// How often something was shown, first and last.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Shown {
    /// How many times.
    pub count: u64,
    /// The first time.
    #[serde(with = "time::serde::rfc3339::option")]
    pub first: Option<time::OffsetDateTime>,
    /// The last time.
    #[serde(with = "time::serde::rfc3339::option")]
    pub last: Option<time::OffsetDateTime>,
}

impl Shown {
    fn saw(&mut self, at: time::OffsetDateTime) {
        self.count = self.count.saturating_add(1);
        self.first = Some(self.first.map_or(at, |first| first.min(at)));
        self.last = Some(self.last.map_or(at, |last| last.max(at)));
    }
}

impl Afir {
    fn contract(&mut self, generation: emob_pnc::Generation, at: time::OffsetDateTime) {
        match generation {
            emob_pnc::Generation::Iso2 => self.iso15118_2.saw(at),
            emob_pnc::Generation::Iso20 => self.iso15118_20.saw(at),
        }
    }
}

/// One station, as the facts describe it. Every list is bounded
/// ([`crate::station::KEPT`]).
#[derive(Debug, Clone, Default)]
pub struct Known {
    /// Current boot and registry version’s tariff delivery.
    pub station_tariff: Option<StationTariff>,
    /// Monotone revision of this identity, including re-registration.
    pub facility_version: u32,
    /// The latest registration or change.
    pub registered_at: Option<time::OffsetDateTime>,
    /// Last boot still eligible for tariff deliveries on the current registration.
    pub tariff_boot: Option<time::OffsetDateTime>,
    /// Number of boot facts folded for this station, including repeated timestamps.
    pub boot_generation: u64,
    /// Device observation and the source boundaries that can invalidate it.
    connector: connector::ConnectorState,
    /// The error code of the fault its last report named, dated or not.
    pub fault_named: Option<String>,
    /// Online since, or offline since and last heard.
    pub presence: Option<Presence>,
    /// The certificate it presented last, and since when.
    pub certificate: Option<(StationCertificate, time::OffsetDateTime)>,
    /// The certificates last signed for it, newest last.
    pub signed: Vec<(time::OffsetDateTime, StationCertificate)>,
    /// What it said at its last boot, and when.
    pub identity: Option<(StationIdentity, time::OffsetDateTime)>,
    /// The meter each point's records named last, and since when.
    pub meters: BTreeMap<String, (MeterIdentity, time::OffsetDateTime)>,
    /// Firmware changes, newest last — the intervention record.
    pub firmware: Vec<FirmwareChange>,
    /// Firmware and security reports, newest last.
    pub reports: Vec<(time::OffsetDateTime, Report)>,
    /// Its last boots, newest last.
    pub boots: Vec<time::OffsetDateTime>,
    /// Its last sessions, newest last ([`RECENT`]).
    pub recent: Vec<Recent>,
    /// Its notes, newest last ([`NOTES`]).
    pub notes: Vec<Note>,
    /// How many notes were ever written on it — the next one's number.
    pub notes_written: u64,
    /// The reservation holding it, if one is open.
    pub reservation: Option<Reservation>,
    /// What it has shown of the AFIR 2027 duties in operation.
    pub afir: Afir,
    /// How many reservations were ever made on it — the next one's number.
    pub reservations_made: u64,
}

impl Known {
    /// An existing station report might have to become unknown at daemon startup.
    pub(crate) fn has_connector_report(&self) -> bool {
        self.connector.has_report()
    }

    /// A sweeper journals the end later; publication changes at the actual reservation deadline.
    pub(crate) fn projected_expiry(
        &self,
        now: time::OffsetDateTime,
    ) -> Option<time::OffsetDateTime> {
        let until = self.reservation.as_ref()?.until;
        (until <= now && self.connector.reserved_as_of(until)).then_some(until)
    }

    /// The error code of the fault the station reports now, when it names one.
    #[must_use]
    pub fn fault(&self) -> Option<&str> {
        self.connector.fault()
    }

    /// Current public connector evidence and the time the effective source state last changed.
    pub(crate) fn public_status(
        &self,
        now: time::OffsetDateTime,
    ) -> (
        Option<emob_service::publication::ConnectorObservation>,
        Option<time::OffsetDateTime>,
    ) {
        self.projected_expiry(now)
            .map_or_else(|| self.connector.projection(), |end| (None, Some(end)))
    }
}

/// A point held for one card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reservation {
    /// Its number on the station.
    pub number: u64,
    /// The provider's reference for the card; never serialised to a view.
    #[serde(skip)]
    pub reference: String,
    /// The card's masked tail, `…F6`.
    pub card: String,
    /// Held until.
    #[serde(with = "time::serde::rfc3339")]
    pub until: time::OffsetDateTime,
    /// Who asked.
    pub by: String,
}

/// How a reservation ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ended {
    /// The reserved card started charging.
    Honoured,
    /// The operator cancelled it.
    Cancelled,
    /// Its time passed.
    Expired,
    /// The station ended it (2.x `ReservationStatusUpdate` `Removed`).
    Removed,
}

/// How many notes a station's page and fold keep.
pub const NOTES: usize = 10;

/// An operator's note on a station.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Note {
    /// Its number on the station.
    pub number: u64,
    /// Who wrote it.
    pub by: String,
    /// What it says.
    pub text: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
}

/// How many sessions a station's page lists.
pub const RECENT: usize = 20;

/// One session, as a station's page lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Recent {
    /// The immutable outcome position.
    pub position: u64,
    /// The transaction.
    pub transaction: String,
    /// When it was decided.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// Whether it billed.
    pub billed: bool,
}

impl State {
    fn remember(
        &mut self,
        station: &str,
        transaction: &str,
        at: time::OffsetDateTime,
        billed: bool,
    ) {
        let recent = &mut self.stations.entry(station.to_owned()).or_default().recent;
        recent.push(Recent {
            position: self.outcomes.len() as u64,
            transaction: transaction.to_owned(),
            at,
            billed,
        });
        if recent.len() > RECENT {
            recent.remove(0);
        }
    }
}

/// Whether a station is reachable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// Heard from since the instant.
    Online(time::OffsetDateTime),
    /// Silent since `since`, last heard at `last_heard`.
    Offline {
        /// When the sweep found it.
        since: time::OffsetDateTime,
        /// When it was last heard from.
        last_heard: time::OffsetDateTime,
    },
}

/// One firmware change `[MessEG §31(2) Nr. 4]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FirmwareChange {
    /// When it was first seen.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// `station` (its boot) or the point whose meter signed it.
    pub component: String,
    /// The version before, when one was known.
    pub from: Option<String>,
    /// The version after.
    pub to: String,
}

fn keep_last<T>(list: &mut Vec<T>, item: T) {
    list.push(item);
    if list.len() > crate::station::KEPT {
        list.remove(0);
    }
}

impl State {
    /// An empty state — what a fresh journal folds from — whose days are
    /// read in `zone`.
    #[must_use]
    pub fn new(zone: TimeZone) -> Self {
        Self {
            closed: BTreeMap::new(),
            starts: BTreeMap::new(),
            owed: BTreeSet::new(),
            investigations: Default::default(),
            publication_revision: 0,
            site_versions: BTreeMap::new(),
            inflight: BTreeMap::new(),
            cdrs: CdrLedger::new(),
            outcomes: Vec::new(),
            next_1_6: 1,
            authorized: BTreeMap::new(),
            refused: BTreeMap::new(),
            answers: Vec::new(),
            outbox: BTreeMap::new(),
            zone,
            success: Daily::default(),
            refusals: Vec::new(),
            receipts: BTreeMap::new(),
            receipt_of: BTreeMap::new(),
            payments: BTreeMap::new(),
            published: BTreeMap::new(),
            quota: crate::quota::Quota::default(),
            feed_back: crate::feed_back::FeedBack::default(),
            admitted: BTreeMap::new(),
            standing: BTreeMap::new(),
            agents: crate::agent::guard::Agents::default(),
            receipt_for: BTreeMap::new(),
            stations: BTreeMap::new(),
            registry: BTreeMap::new(),
            evse_registry: BTreeMap::new(),
            offer_archive: crate::provider_price::Archive::default(),
        }
    }

    /// Record one attempt, on the day `at` falls on in the estate's zone.
    fn attempt(&mut self, at: time::OffsetDateTime, point: &str, ending: Ending) {
        let day = self.zone.local(at).date;
        self.success.record(day, point, ending);
    }

    /// Keep an outcome, indexing it when it is a refusal.
    fn keep(&mut self, outcome: Outcome) {
        if matches!(outcome, Outcome::Refused { .. }) {
            self.refusals.push(self.outcomes.len() as u64);
        }
        self.outcomes.push(outcome);
    }

    /// Deliveries still owed.
    pub fn pending(&self) -> impl Iterator<Item = &Delivery> {
        self.owed
            .iter()
            .filter_map(|key| self.outbox.get(key).map(|(delivery, _)| delivery))
    }

    /// How many deliveries are still owed.
    #[must_use]
    pub fn owed(&self) -> usize {
        self.owed.len()
    }

    fn owe(&mut self, delivery: Delivery) {
        let key = (delivery.id.clone(), delivery.to.clone());
        self.owed.insert(key.clone());
        self.outbox.insert(key, (delivery, DeliveryState::Pending));
    }

    /// An answer ended a delivery: one that carries no lasting record is dropped.
    fn answered(&mut self, id: String, to: Target, state: DeliveryState) {
        let key = (id, to);
        self.owed.remove(&key);
        if self
            .outbox
            .get(&key)
            .is_some_and(|(sent, _)| sent.is_transient())
        {
            self.outbox.remove(&key);
        } else if let Some(entry) = self.outbox.get_mut(&key) {
            entry.1 = state;
        }
    }

    /// Whether a vehicle is charging at a station: a transaction is open there
    /// that no later one took the place of.
    #[must_use]
    pub fn charging(&self, station: &str) -> bool {
        self.open_at(station)
            .any(|(_, open)| open.superseded.is_none())
    }

    /// The open transactions of one station.
    pub fn open_at<'a>(&'a self, station: &'a str) -> impl Iterator<Item = (&'a Key, &'a Open)> {
        self.inflight
            .range((station.to_owned(), String::new())..)
            .take_while(move |((at, _), _)| at == station)
    }

    /// The id a 1.6 start was already given, when it is the same start again. A
    /// station that has ended a transaction was given its id, so an equal start
    /// after that (a clock counts whole seconds) is a new one.
    pub(crate) fn allocated(&self, station: &str, start: &Start) -> Option<i32> {
        let (known, id) = self.starts.get(station)?;
        let key = (station.to_owned(), id.to_string());
        // A refusal because nobody answered is asked again under its id.
        let refused = (self.refused.get(&key)).is_some_and(|at| !self.answers[*at].1.unanswered);
        (known == start && !refused && !self.closed.contains_key(&key)).then_some(*id)
    }

    /// What `event` is against everything recorded about its transaction.
    pub(crate) fn arrival(&self, key: &Key, seq: Option<i32>, event: &TransactionEvent) -> Arrival {
        if let Some(open) = self.inflight.get(key) {
            let repeated = match seq {
                Some(seq) => open.seen.contains(seq),
                None => open.transaction.events.contains(event),
            };
            return if repeated {
                Arrival::Repeated
            } else {
                Arrival::New
            };
        }
        let Some(closed) = self.closed.get(key) else {
            return Arrival::New;
        };
        let started = event.kind == emob_ocpp::EventKind::Started;
        if started && closed.started != Some(event.at) {
            // The id in use again for another charge.
            return Arrival::New;
        }
        let repeated = match seq {
            Some(seq) => closed.seen.contains(seq),
            None => {
                started
                    || (event.kind == emob_ocpp::EventKind::Ended && closed.ended == Some(event.at))
            }
        };
        if repeated {
            Arrival::Repeated
        } else {
            Arrival::AfterEnd
        }
    }

    /// A transaction of `station` closed without a record that ran between two
    /// instants. Its energy is known to nobody.
    pub(crate) fn closed_without_record(
        &self,
        station: &str,
        from: time::OffsetDateTime,
        to: time::OffsetDateTime,
    ) -> Option<&str> {
        self.closed
            .range((station.to_owned(), String::new())..)
            .take_while(|((at, _), _)| at == station)
            .find(|(_, closed)| {
                closed.refused
                    && closed.started.is_some_and(|started| started < to)
                    && closed.ended.is_none_or(|ended| ended > from)
            })
            .map(|((_, transaction), _)| transaction.as_str())
    }

    /// Whether the id of `key` belongs to a transaction closed without a record.
    pub(crate) fn closed_refused(&self, key: &Key) -> bool {
        self.closed.get(key).is_some_and(|closed| closed.refused)
    }

    fn close(&mut self, key: Key, open: Option<&Open>, refused: bool) {
        let events = open.map_or(&[][..], |open| &open.transaction.events[..]);
        let at = |kind| {
            events
                .iter()
                .find(|event| event.kind == kind)
                .map(|event| event.at)
        };
        self.closed.insert(
            key,
            Closed {
                seen: open.map(|open| open.seen.clone()).unwrap_or_default(),
                started: at(emob_ocpp::EventKind::Started),
                ended: at(emob_ocpp::EventKind::Ended),
                refused,
            },
        );
    }
}

/// Fold one fact.
pub fn apply(state: &mut State, event: Event) {
    state.quota.hear(&event, &state.cdrs, &state.feed_back);
    state.feed_back.hear(&event);
    match event {
        Event::Quota { .. } => {}
        Event::FeedBack { entry } => {
            for delivery in entry.deliveries() {
                state.owe(delivery);
            }
        }
        Event::StationTariff { station, delivery } => {
            if !state.registry.contains_key(&station) {
                return;
            }
            let known = state.stations.entry(station).or_default();
            if known.facility_version == delivery.facility_version
                && known.tariff_boot == Some(delivery.boot)
                && (delivery.boot_generation == 0
                    || known.boot_generation == delivery.boot_generation)
            {
                known.station_tariff = Some(delivery);
            }
        }
        Event::PublicationRestarted { at } => {
            for known in state.stations.values_mut() {
                if let Some(expiry) = known.projected_expiry(at) {
                    known.connector.release(expiry);
                }
                known.connector.invalidate(at, false);
            }
            state.publication_revision += 1;
        }
        Event::ConnectorObserved {
            station,
            received_at,
            observation,
            fault,
        } => {
            // A status report answers an unlock and a trigger, not a reset.
            for tool in ["unlock_connector", "trigger_message"] {
                state.agents.settle(&station, Some(tool));
            }
            if state.registry.contains_key(&station)
                && let Some(known) = state.stations.get_mut(&station)
                && !matches!(known.presence, Some(Presence::Offline { .. }))
            {
                known.fault_named.clone_from(&fault);
                let expiry = received_at
                    .or_else(|| observation.as_ref().map(|report| report.at))
                    .and_then(|now| known.projected_expiry(now));
                if let Some(at) = expiry {
                    known.connector.release(at);
                }
                let changed = match observation {
                    Some(report) => known.connector.observe(
                        report,
                        fault,
                        received_at,
                        known.reservation.as_ref().map(|r| r.until),
                    ),
                    None => received_at.is_some_and(|at| known.connector.lose_clock(at)),
                };
                if changed || expiry.is_some() {
                    state.publication_revision += 1;
                }
            }
        }
        Event::PublicOfferPublished { snapshot } => state.offer_archive.insert(*snapshot),
        Event::StationRegistered {
            station,
            at,
            offers,
        }
        | Event::StationUpdated {
            station,
            at,
            offers,
            ..
        } => {
            state.publication_revision += 1;
            let known = state.stations.entry(station.identity.clone()).or_default();
            known.facility_version = known.facility_version.saturating_add(1);
            known.registered_at = Some(at);
            if !state.registry.contains_key(&station.identity) {
                known.tariff_boot = None;
            }
            known.station_tariff = None;
            known.connector.invalidate(at, true);
            let site = station.location.id.clone();
            *state.site_versions.entry(site.clone()).or_default() += 1;
            let identity = station.identity.clone();
            let evse = station.evse.to_string();
            if let Some(old) = state.registry.insert(identity.clone(), *station) {
                if old.location.id != site {
                    *state
                        .site_versions
                        .entry(old.location.id.clone())
                        .or_default() += 1;
                }
                state.evse_registry.remove(&old.evse.to_string());
            }
            state.evse_registry.insert(evse, identity);
            for offer in offers {
                state.offer_archive.insert(offer);
            }
        }
        Event::StationRetired { identity, .. } => {
            state.publication_revision += 1;
            if let Some(known) = state.stations.get_mut(&identity) {
                known.tariff_boot = None;
                known.station_tariff = None;
            }
            if let Some(old) = state.registry.remove(&identity) {
                *state
                    .site_versions
                    .entry(old.location.id.clone())
                    .or_default() += 1;
                state.evse_registry.remove(&old.evse.to_string());
            }
        }
        Event::StationNoted {
            identity,
            number,
            by,
            text,
            at,
        } => {
            let known = state.stations.entry(identity).or_default();
            known.notes_written = known.notes_written.max(number);
            known.notes.push(Note {
                number,
                by,
                text,
                at,
            });
            if known.notes.len() > NOTES {
                known.notes.remove(0);
            }
        }
        Event::Reserved {
            station,
            number,
            reference,
            card,
            until,
            by,
            at,
            ..
        } => {
            let known = state.stations.entry(station).or_default();
            known.reservations_made = known.reservations_made.max(number);
            known.connector.reserve(at);
            state.publication_revision += 1;
            known.reservation = Some(Reservation {
                number,
                reference,
                card,
                until,
                by,
            });
        }
        Event::Admitted {
            station,
            feeder,
            limit_kw,
            delay_seconds,
            at,
        } => {
            state.admitted.insert(
                station,
                Admitted {
                    feeder,
                    limit_kw,
                    lapses: at
                        + time::Duration::seconds(i64::from(delay_seconds))
                        + ADMISSION_LAPSES,
                },
            );
        }
        Event::Released { station, .. } => {
            state.admitted.remove(&station);
        }
        Event::StandingLimit { station, kw, .. } => match kw {
            Some(kw) => {
                state.standing.insert(station, kw);
            }
            None => {
                state.standing.remove(&station);
            }
        },
        // Only a call that reached a station is kept.
        Event::AgentCalled { .. } | Event::AgentRefused { .. } => {}
        Event::AgentSent {
            agent,
            call,
            station,
            tool,
            once,
            at,
            ..
        } => {
            state.agents.sent(crate::agent::guard::Act {
                agent,
                call,
                station,
                tool,
                once,
                outcome: None,
                at,
            });
        }
        Event::AgentPaused { agent, by, at } => {
            state
                .agents
                .paused
                .insert(agent, crate::agent::guard::Pause { by, at });
        }
        Event::AgentResumed { agent, .. } => {
            state.agents.paused.remove(&agent);
        }
        Event::AgentAnswered {
            call,
            station,
            tool,
            outcome,
            ..
        } => {
            state.agents.answered(&call, &outcome);
            if outcome != crate::agent::guard::UNKNOWN {
                state.agents.settle(&station, Some(&tool));
            }
        }
        Event::AgentSettled { station, tool, .. } => state.agents.settle(&station, Some(&tool)),
        Event::ReservationEnded {
            station,
            number,
            at,
            ..
        } => {
            if let Some(known) = state.stations.get_mut(&station)
                && let Some(held) = known
                    .reservation
                    .as_ref()
                    .filter(|held| held.number == number)
            {
                known.connector.release(at.min(held.until));
                state.publication_revision += 1;
                known.reservation = None;
            }
        }
        Event::NoteRemoved {
            identity, number, ..
        } => {
            if let Some(known) = state.stations.get_mut(&identity) {
                known.notes.retain(|note| note.number != number);
            }
        }
        Event::Online { station, at } => {
            state.publication_revision += 1;
            state.stations.entry(station).or_default().presence = Some(Presence::Online(at));
        }
        Event::Offline {
            station,
            last_heard,
            at,
        } => {
            state.publication_revision += 1;
            let known = state.stations.entry(station).or_default();
            known.connector.invalidate(at, false);
            known.presence = Some(Presence::Offline {
                since: at,
                last_heard,
            });
        }
        Event::CertificatePresented {
            station,
            certificate,
            at,
        } => {
            state.stations.entry(station).or_default().certificate = Some((certificate, at));
        }
        Event::CertificateSigned {
            station,
            certificate,
            at,
        } => {
            let known = state.stations.entry(station).or_default();
            keep_last(&mut known.signed, (at, certificate));
        }
        Event::Booted {
            station,
            at,
            identity,
            ..
        } => {
            // A station that booted has answered whatever an agent last asked it.
            state.agents.settle(&station, None);
            let known = state.stations.entry(station).or_default();
            let before = known
                .identity
                .as_ref()
                .and_then(|(i, _)| i.firmware.clone());
            if let Some(to) = identity.firmware.clone()
                && known.identity.is_some()
                && before.as_deref() != Some(to.as_str())
            {
                keep_last(
                    &mut known.firmware,
                    FirmwareChange {
                        at,
                        component: "station".to_owned(),
                        from: before,
                        to,
                    },
                );
            }
            known.identity = Some((identity, at));
            known.presence = Some(Presence::Online(at));
            known.station_tariff = None;
            known.connector.invalidate(at, false);
            state.publication_revision += 1;
            known.tariff_boot = Some(at);
            known.boot_generation = known.boot_generation.saturating_add(1);
            keep_last(&mut known.boots, at);
        }
        Event::Metered {
            station,
            evse,
            meter,
            at,
        } => {
            let known = state.stations.entry(station).or_default();
            let before = known
                .meters
                .get(&evse)
                .and_then(|(m, _)| m.firmware_label().map(ToOwned::to_owned));
            if let Some(to) = meter.firmware_label()
                && known.meters.contains_key(&evse)
                && before.as_deref() != Some(to)
            {
                keep_last(
                    &mut known.firmware,
                    FirmwareChange {
                        at,
                        component: evse.clone(),
                        from: before,
                        to: to.to_owned(),
                    },
                );
            }
            known.meters.insert(evse, (meter, at));
        }
        Event::Reported {
            station,
            at,
            report,
        } => keep_last(
            &mut state.stations.entry(station).or_default().reports,
            (at, report),
        ),
        Event::Allocated { id, station, start } => {
            state.next_1_6 = id.saturating_add(1);
            state.starts.insert(station, (start, id));
        }
        Event::Authorized {
            station,
            transaction,
            answer,
            plug_and_charge,
            at,
        } => {
            if let Some(generation) = plug_and_charge {
                state
                    .stations
                    .entry(station.clone())
                    .or_default()
                    .afir
                    .contract(generation, at);
            }
            // Past its retention the answer is erased and nothing remains to fold.
            let Some(answer) = answer.into_value().map(|answer| *answer) else {
                return;
            };
            if let Some(transaction) = transaction {
                let key = (station.clone(), transaction);
                if answer.is_accepted() {
                    // A 2.x transaction may open before its token is
                    // presented; the authorisation reaches it either way.
                    if let Some(open) = state.inflight.get_mut(&key) {
                        open.transaction.authorization = answer.authorization();
                    }
                    state.refused.remove(&key);
                    state.authorized.insert(key, answer.clone());
                } else {
                    // One attempt per transaction the provider turned away. The
                    // 1.6 pre-start `Authorize` carries no transaction and is not
                    // counted: the start that follows asks again.
                    if !state.refused.contains_key(&key) {
                        state.attempt(at, &key.0, Ending::Failed(Cause::Authorisation));
                    }
                    // A 2.x transaction may open before its token is presented:
                    // the refusal closes it, since nothing sent under its id
                    // afterwards is taken, its end included.
                    if state.inflight.remove(&key).is_some() {
                        state.admitted.remove(&key.0);
                    }
                    state.refused.insert(key, state.answers.len());
                }
            }
            state.answers.push((station, answer));
        }
        Event::Observed {
            station,
            transaction,
            evse,
            event,
            seq,
        } => {
            let key = (station, transaction);
            // Recorded while the refusal was being decided.
            if state.refused.contains_key(&key) {
                return;
            }
            // Journalled only after the id parsed; a record that does not is
            // not one this build wrote, and the chain check has already
            // refused an edited file.
            let Ok(id) = key.1.parse::<emob_core::SessionId>() else {
                return;
            };
            let authorization = state
                .authorized
                .get(&key)
                .map_or_else(emob_session::Authorization::ad_hoc, Answer::authorization);
            if !state.inflight.contains_key(&key) {
                // One vehicle at a time: what is still open here was never ended.
                let earlier: Vec<Key> = state.open_at(&key.0).map(|(key, _)| key.clone()).collect();
                for earlier in earlier {
                    if let Some(open) = state.inflight.get_mut(&earlier) {
                        open.superseded.get_or_insert(event.at);
                    }
                }
                // A remote start nobody took up says nothing about this charge.
                if state
                    .admitted
                    .get(&key.0)
                    .is_some_and(|admitted| admitted.lapses < event.at)
                {
                    state.admitted.remove(&key.0);
                }
            }
            let station = state.registry.get(&key.0).cloned().map(Box::new);
            let open = state.inflight.entry(key).or_insert_with(|| Open {
                transaction: Transaction::new(id, evse, authorization),
                station,
                seen: Seen::default(),
                superseded: None,
                retried_messages: 0,
                missing_messages: Vec::new(),
            });
            if let Some(seq) = seq {
                open.seen.insert(seq);
                open.missing_messages = open.seen.missing();
            }
            open.transaction.events.push(event);
        }
        Event::Paid {
            station,
            payment,
            at,
        } => {
            let entry = state
                .payments
                .entry((station.clone(), payment.psp_ref.clone()));
            if let std::collections::btree_map::Entry::Vacant(vacant) = entry {
                if payment.is_settled() {
                    state.stations.entry(station).or_default().afir.card.saw(at);
                }
                vacant.insert(payment);
            }
        }
        Event::ReliabilityPublished { month, publication } => {
            state.published.entry(month).or_insert(publication);
        }
        Event::Retried {
            station,
            transaction,
        } => {
            if let Some(open) = state.inflight.get_mut(&(station, transaction)) {
                open.retried_messages += 1;
            }
        }
        Event::Receipted {
            station,
            transaction,
            receipt,
        } => {
            let key = (station, transaction);
            // A capability already handed to a driver must always open the
            // same signed evidence. An unfinished receipt, on the other hand,
            // follows the evidence the retried decision is actually about.
            if state
                .receipt_of
                .get(&key)
                .and_then(|digest| state.receipts.get(digest))
                .is_none_or(|issued| issued.verdict.is_none())
            {
                state.receipt_of.insert(key.clone(), receipt.digest.clone());
                state.receipts.insert(
                    receipt.digest.clone(),
                    Issued {
                        key,
                        receipt,
                        verdict: None,
                    },
                );
            }
        }
        Event::Settled {
            station,
            transaction,
            cdr,
            outcome,
            deliveries,
            at,
        } => {
            let key = (station.clone(), transaction.clone());
            let issued = state
                .receipt_of
                .get(&key)
                .and_then(|digest| state.receipts.get_mut(digest))
                .filter(|issued| issued.verdict.is_none());
            let has_receipt = issued.is_some();
            if let Some(issued) = issued {
                match &outcome {
                    Outcome::Settled { .. } => {
                        issued.verdict = Some(Verdict::Billed(cdr.key.clone()));
                        state.receipt_for.insert(cdr.key.to_string(), key.clone());
                    }
                    Outcome::Refused {
                        reasons, findings, ..
                    } => {
                        issued.verdict = Some(Verdict::Refused {
                            reasons: reasons.clone(),
                            findings: findings.clone(),
                        });
                    }
                    _ => {}
                }
            }
            let open = state.inflight.remove(&key);
            state.admitted.remove(&key.0);
            state.authorized.remove(&key);
            if matches!(outcome, Outcome::Settled { .. } | Outcome::Refused { .. }) {
                state.investigations.record(
                    state.outcomes.len() as u64,
                    &key,
                    at,
                    matches!(outcome, Outcome::Settled { .. }),
                    open.as_ref(),
                    has_receipt,
                );
            }
            // A record stored is a success; a retry the ledger already held is not a second
            // attempt; a conflict may not be billed.
            match &outcome {
                Outcome::Settled { .. } => {
                    state.attempt(at, &station, Ending::Billed);
                    state.remember(&station, &key.1, at, true);
                }
                Outcome::Refused { .. } => {
                    state.attempt(at, &station, Ending::Failed(Cause::Evidence));
                    state.remember(&station, &key.1, at, false);
                }
                _ => {}
            }
            let refused = !matches!(outcome, Outcome::Settled { .. });
            if refused && state.closed.contains_key(&key) {
                // An id used again: what is known of the first charge stays.
            } else {
                state.close(key, open.as_ref(), refused);
            }
            let _ = state.cdrs.accept(*cdr);
            state.keep(outcome);
            for delivery in deliveries {
                state.owe(delivery);
            }
        }
        Event::Noted {
            closes,
            outcome,
            at,
        } => {
            let mut has_receipt = false;
            if let Outcome::Refused {
                identity,
                transaction,
                reasons,
                findings,
            } = &outcome
            {
                if let Some(key) = &closes
                    && let Some(issued) = state
                        .receipt_of
                        .get(key)
                        .and_then(|digest| state.receipts.get_mut(digest))
                        .filter(|issued| issued.verdict.is_none())
                {
                    issued.verdict = Some(Verdict::Refused {
                        reasons: reasons.clone(),
                        findings: findings.clone(),
                    });
                    has_receipt = true;
                }
                let key = (identity.clone(), transaction.clone());
                let open = state.inflight.get(&key);
                state.investigations.record(
                    state.outcomes.len() as u64,
                    &key,
                    at,
                    false,
                    open,
                    has_receipt,
                );
            }
            if let Some(key) = closes {
                state.authorized.remove(&key);
                let open = state.inflight.remove(&key);
                state.admitted.remove(&key.0);
                if let Outcome::Refused { findings, .. } = &outcome {
                    let events = open
                        .as_ref()
                        .map_or(&[][..], |open| &open.transaction.events[..]);
                    let stopped = events.iter().rev().find_map(|event| event.stopped_because);
                    let nothing_measured = events.iter().all(|event| event.signed.is_empty())
                        || (!findings.is_empty()
                            && findings
                                .iter()
                                .all(|f| f.kind == emob_eichrecht::FindingKind::NoEnergy));
                    let cause = cause_of_refusal(stopped, nothing_measured);
                    state.attempt(at, &key.0, Ending::Failed(cause));
                    state.remember(&key.0, &key.1, at, false);
                    if !state.closed.contains_key(&key) {
                        state.close(key, open.as_ref(), true);
                    }
                }
            }
            state.keep(outcome);
        }
        Event::Delivered { id, to, at } => {
            state.answered(id, to, DeliveryState::Delivered { at });
        }
        Event::Refused { id, to, reason, .. } => {
            state.answered(id, to, DeliveryState::Refused { reason });
        }
        Event::Announced { deliveries } => {
            for delivery in deliveries {
                state.owe(delivery);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    const AT: time::OffsetDateTime = datetime!(2026-11-18 10:00 UTC);

    fn berlin() -> State {
        State::new(TimeZone::new("Europe/Berlin").unwrap())
    }

    fn registered_point() -> State {
        let mut state = berlin();
        let mut estate: crate::estate::Estate =
            emob_service::estate::from_str(include_str!("../../../deploy/estate.example.toml"))
                .unwrap();
        apply(
            &mut state,
            Event::StationRegistered {
                station: Box::new(estate.stations.remove(0)),
                at: AT,
                offers: vec![],
            },
        );
        state
    }

    fn at(seconds: i64) -> time::OffsetDateTime {
        AT + time::Duration::seconds(seconds)
    }

    // 063-hostile-stations-from-the-kit/SR-120
    /// A gap that a late message filled is closed, and a lost `seqNo` is not counted again with
    /// every later event.
    #[test]
    fn sr_120_a_transaction_keeps_its_gaps_as_ranges() {
        let mut state = berlin();
        let key = ("CP-1".to_owned(), "7".to_owned());
        let observed = |seq: i32| Event::Observed {
            station: key.0.clone(),
            transaction: key.1.clone(),
            evse: "DE*ABC*E00001".parse().unwrap(),
            event: emob_ocpp::TransactionEvent::updated(at(i64::from(seq % 60)), vec![]),
            seq: Some(seq),
        };
        let gaps = |state: &State| state.inflight[&key].missing_messages.clone();
        for (seq, expected) in [
            (0, vec![]),
            (2, vec![[1, 1]]),
            (i32::MAX, vec![[1, 1], [3, i32::MAX - 1]]),
            (4, vec![[1, 1], [3, 3], [5, i32::MAX - 1]]),
            (3, vec![[1, 1], [5, i32::MAX - 1]]),
            (1, vec![[5, i32::MAX - 1]]),
        ] {
            apply(&mut state, observed(seq));
            assert_eq!(gaps(&state), expected, "after {seq}");
        }
    }

    #[test]
    fn a_message_about_a_closed_transaction_is_known_for_what_it_is() {
        use emob_ocpp::TransactionEvent;
        let mut state = berlin();
        let key = ("CP-1".to_owned(), "7".to_owned());
        let start = TransactionEvent::started(at(0), vec![]);
        let end = TransactionEvent::ended(at(60), vec![], emob_session::EndReason::Local);
        for (seq, event) in [(0, &start), (1, &end)] {
            assert_eq!(state.arrival(&key, Some(seq), event), Arrival::New);
            apply(
                &mut state,
                Event::Observed {
                    station: key.0.clone(),
                    transaction: key.1.clone(),
                    evse: "DE*ABC*E00001".parse().unwrap(),
                    event: event.clone(),
                    seq: Some(seq),
                },
            );
            assert_eq!(state.arrival(&key, Some(seq), event), Arrival::Repeated);
        }
        apply(
            &mut state,
            Event::Noted {
                closes: Some(key.clone()),
                outcome: Outcome::Refused {
                    identity: key.0.clone(),
                    transaction: key.1.clone(),
                    reasons: vec!["no signed value".to_owned()],
                    findings: vec![],
                },
                at: at(61),
            },
        );
        assert_eq!(state.arrival(&key, Some(1), &end), Arrival::Repeated);
        assert_eq!(state.arrival(&key, None, &end), Arrival::Repeated, "1.6");
        let late = TransactionEvent::updated(at(30), vec![]);
        assert_eq!(state.arrival(&key, Some(2), &late), Arrival::AfterEnd);
        // The same id for another charge is not the old one's retry.
        let again = TransactionEvent::started(at(600), vec![]);
        assert_eq!(state.arrival(&key, Some(0), &again), Arrival::New);
        assert!(state.closed_refused(&key));
    }

    #[test]
    fn a_charge_keeps_the_station_it_opened_on_and_the_next_one_replaces_it() {
        let mut state = registered_point();
        let observe = |state: &mut State, transaction: &str, seconds: i64| {
            apply(
                state,
                Event::Observed {
                    station: "CP-1".into(),
                    transaction: transaction.into(),
                    evse: "DE*ABC*E00001".parse().unwrap(),
                    event: emob_ocpp::TransactionEvent::started(at(seconds), vec![]),
                    seq: Some(0),
                },
            );
        };
        observe(&mut state, "a", 0);
        let mut changed = *state.inflight[&("CP-1".to_owned(), "a".to_owned())]
            .station
            .clone()
            .expect("the registered station");
        let shown = changed.tariff.clone();
        changed.tariff = "another".to_owned();
        apply(
            &mut state,
            Event::StationUpdated {
                station: Box::new(changed),
                reason: "a new tariff from today".into(),
                at: at(10),
                offers: vec![],
            },
        );
        let open = |state: &State, transaction: &str| {
            state.inflight[&("CP-1".to_owned(), transaction.to_owned())].clone()
        };
        assert_eq!(open(&state, "a").station.unwrap().tariff, shown);
        observe(&mut state, "b", 60);
        assert_eq!(open(&state, "b").station.unwrap().tariff, "another");
        assert_eq!(open(&state, "a").superseded, Some(at(60)));
        assert!(state.charging("CP-1"));
    }

    // 058-afir-evidence/SR-418
    // 058-afir-evidence/SR-419
    #[test]
    fn a_point_shows_card_payments_and_each_generation() {
        let mut state = berlin();
        let paid = |psp: &str, status: &str, at: time::OffsetDateTime| Event::Paid {
            station: "CP-1".into(),
            payment: Payment {
                psp_ref: psp.into(),
                status: status.into(),
                amount: rust_decimal::Decimal::TEN,
                settled_at: at,
                transaction: None,
            },
            at,
        };
        apply(&mut state, paid("P-1", "Settled", at(60)));
        // A repeat of the same reference and a refused payment show nothing.
        apply(&mut state, paid("P-1", "Settled", at(120)));
        apply(&mut state, paid("P-2", "Rejected", at(180)));
        apply(&mut state, paid("P-3", "Settled", at(240)));
        let contract = |generation, at| Event::Authorized {
            station: "CP-1".into(),
            transaction: None,
            // An erased answer leaves the evidence: it never named the driver.
            answer: Personal::Erased,
            plug_and_charge: generation,
            at,
        };
        apply(
            &mut state,
            contract(Some(emob_pnc::Generation::Iso20), at(300)),
        );
        apply(&mut state, contract(None, at(360)));
        let afir = state.stations["CP-1"].afir;
        assert_eq!(afir.card.count, 2);
        assert_eq!(afir.card.first, Some(at(60)));
        assert_eq!(afir.card.last, Some(at(240)));
        assert_eq!(afir.iso15118_20.count, 1);
        assert_eq!(afir.iso15118_20.last, Some(at(300)));
        assert_eq!(afir.iso15118_2, Shown::default());
    }

    fn report(state: &mut State, status: &str, reported: i64, received: i64) {
        apply(
            state,
            Event::ConnectorObserved {
                station: "CP-1".into(),
                received_at: Some(at(received)),
                observation: Some(emob_service::publication::ConnectorObservation {
                    status: status.into(),
                    at: at(reported),
                }),
                fault: None,
            },
        );
    }

    fn status(
        state: &State,
        now: i64,
    ) -> (
        Option<(String, time::OffsetDateTime)>,
        Option<time::OffsetDateTime>,
    ) {
        let (observation, changed) = state.stations["CP-1"].public_status(at(now));
        (observation.map(|o| (o.status, o.at)), changed)
    }

    #[test]
    fn sr_207_a_conflicted_or_future_station_clock_cannot_restore_availability_on_retry() {
        let mut state = registered_point();
        assert_eq!(status(&state, 0), (None, Some(AT)));
        report(&mut state, "Available", 10, 11);
        report(&mut state, "Available", 12, 13);
        assert_eq!(
            status(&state, 13),
            (Some(("Available".into(), at(12))), Some(at(10)))
        );
        let revision = state.publication_revision;
        report(&mut state, "Available", 12, 13);
        assert_eq!(state.publication_revision, revision);
        report(&mut state, "Faulted", 12, 14);
        report(&mut state, "Available", 12, 15);
        report(&mut state, "Faulted", 11, 16);
        assert_eq!(status(&state, 16), (None, Some(at(12))));
        report(&mut state, "Occupied", 17, 17);
        report(&mut state, "Available", 900, 18);
        assert_eq!(status(&state, 18), (None, Some(at(18))));
        report(&mut state, "Available", 17, 19);
        assert_eq!(status(&state, 19), (None, Some(at(18))));
        report(&mut state, "Faulted", 20, 20);
        assert_eq!(
            status(&state, 20),
            (Some(("Faulted".into(), at(20))), Some(at(20)))
        );
        apply(
            &mut state,
            Event::ConnectorObserved {
                station: "CP-1".into(),
                received_at: Some(at(21)),
                observation: None,
                fault: None,
            },
        );
        assert_eq!(status(&state, 21), (None, Some(at(21))));
    }

    #[test]
    fn sr_207_registration_boot_offline_and_restart_fence_delayed_status_and_preserve_the_deadline()
    {
        let mut state = registered_point();
        report(&mut state, "Available", -1, 1);
        assert_eq!(status(&state, 1), (None, Some(AT)));
        report(&mut state, "Occupied", 2, 2);
        apply(
            &mut state,
            Event::Booted {
                station: "CP-1".into(),
                at: at(3),
                reason: "PowerUp".into(),
                identity: Default::default(),
            },
        );
        report(&mut state, "Available", 3, 4);
        assert_eq!(status(&state, 4), (None, Some(at(3))));
        report(&mut state, "Available", 5, 5);
        apply(
            &mut state,
            Event::Offline {
                station: "CP-1".into(),
                last_heard: at(5),
                at: at(6),
            },
        );
        report(&mut state, "Available", 7, 7);
        assert_eq!(status(&state, 7), (None, Some(at(6))));
        apply(
            &mut state,
            Event::Online {
                station: "CP-1".into(),
                at: at(8),
            },
        );
        report(&mut state, "Available", 6, 8);
        assert_eq!(status(&state, 8), (None, Some(at(6))));
        report(&mut state, "Available", 9, 10);
        apply(&mut state, Event::PublicationRestarted { at: at(11) });
        apply(&mut state, Event::PublicationRestarted { at: at(12) });
        report(&mut state, "Available", 11, 13);
        assert_eq!(status(&state, 13), (None, Some(at(11))));
        report(&mut state, "Available", 14, 14);
        assert_eq!(
            status(&state, 14),
            (Some(("Available".into(), at(14))), Some(at(14)))
        );
    }

    #[test]
    fn sr_207_a_reservation_changes_availability_without_refreshing_the_device_observation() {
        let mut state = registered_point();
        report(&mut state, "Available", 4, 5);
        apply(
            &mut state,
            Event::Reserved {
                station: "CP-1".into(),
                number: 1,
                reference: "fixture".into(),
                card: "00".into(),
                until: at(20),
                by: "fixture".into(),
                reason: "test booking".into(),
                at: at(8),
            },
        );
        assert_eq!(
            status(&state, 8),
            (Some(("Reserved".into(), at(4))), Some(at(8)))
        );
        report(&mut state, "Available", 6, 9);
        report(&mut state, "Available", 12, 13);
        assert_eq!(
            status(&state, 13),
            (Some(("Reserved".into(), at(12))), Some(at(8)))
        );
        assert_eq!(status(&state, 20), (None, Some(at(20))));
        report(&mut state, "Occupied", 19, 22);
        assert_eq!(status(&state, 22), (None, Some(at(20))));
        apply(
            &mut state,
            Event::ReservationEnded {
                station: "CP-1".into(),
                number: 1,
                how: Ended::Expired,
                at: at(27),
            },
        );
        report(&mut state, "Available", 19, 28);
        assert_eq!(status(&state, 28), (None, Some(at(20))));
        report(&mut state, "Available", 29, 29);
        assert_eq!(
            status(&state, 29),
            (Some(("Available".into(), at(29))), Some(at(29)))
        );
    }

    fn refused(closes: Option<Key>, at: time::OffsetDateTime) -> Event {
        Event::Noted {
            closes,
            outcome: Outcome::Refused {
                identity: "CP-1".into(),
                transaction: "7".into(),
                reasons: vec!["record 2: the signature does not verify".into()],
                findings: Vec::new(),
            },
            at,
        }
    }

    fn today(state: &State) -> emob_session::success::Tally {
        state
            .success
            .window(date!(2026 - 11 - 18), date!(2026 - 11 - 18))
    }

    #[test]
    fn sr_058_one_driver_turned_away_is_one_attempt_and_a_note_is_none() {
        let mut state = berlin();
        // 1.6 asks before the start and again at it; one driver, one attempt.
        apply(
            &mut state,
            Event::Authorized {
                station: "CP-1".into(),
                transaction: None,
                answer: answered(Answer::invalid("blocked")),
                plug_and_charge: None,
                at: AT,
            },
        );
        apply(
            &mut state,
            Event::Authorized {
                station: "CP-1".into(),
                transaction: Some("6".into()),
                answer: answered(Answer::invalid("blocked")),
                plug_and_charge: None,
                at: AT,
            },
        );
        // A refusal noted mid-transaction closes nothing and is no attempt…
        apply(&mut state, refused(None, AT));
        assert_eq!(today(&state).estate.attempted, 1);
        // …and the one that closes a transaction is.
        apply(&mut state, refused(Some(("CP-1".into(), "7".into())), AT));
        let tally = today(&state);
        let rate = &tally.points["CP-1"];
        assert_eq!(rate.attempted, 2);
        assert_eq!(rate.billed, 0);
        assert_eq!(rate.failed_by(Cause::Authorisation), 1);
        // No events were observed for it and nobody said they stopped it, so the cause is the
        // evidence.
        assert_eq!(rate.failed_by(Cause::Evidence), 1);
        // Both refusals are indexed; the authorisation answer is no outcome.
        assert_eq!(state.refusals, [0, 1]);
    }

    #[test]
    fn sr_093_an_attempt_counts_once_on_its_day_in_the_estate_zone_and_replays_the_same() {
        // 23:30 UTC on the 18th is 00:30 on the 19th in Berlin.
        let late = datetime!(2026-11-18 23:30 UTC);
        let facts = vec![
            refused(Some(("CP-1".into(), "7".into())), AT),
            refused(Some(("CP-1".into(), "8".into())), late),
        ];
        let mut state = berlin();
        for fact in facts.clone() {
            apply(&mut state, fact);
        }
        assert_eq!(today(&state).estate.attempted, 1);
        let next = state
            .success
            .window(date!(2026 - 11 - 19), date!(2026 - 11 - 19));
        assert_eq!(next.estate.attempted, 1);
        let both = state
            .success
            .window(date!(2026 - 11 - 13), date!(2026 - 11 - 19));
        assert_eq!(
            both.estate.attempted, 2,
            "no attempt is counted in two days"
        );
        // In UTC the same facts fall on one day: the zone, not the host, decides.
        let mut utc = State::new(TimeZone::utc());
        let mut replay = berlin();
        for fact in facts {
            apply(&mut utc, fact.clone());
            apply(&mut replay, fact);
        }
        assert_eq!(utc.success.len(), 1);
        assert_eq!(replay.success, state.success);
    }
}
