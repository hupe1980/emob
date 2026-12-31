//! The bounded views Heute shows, as `deskd` reads them.
//!
//! They mirror the daemons' types, because depending on `csmsd` would put `ocpp-kit` and
//! `ocpi-kit` under the desk. Only the fields the page shows are named, and unknown fields are
//! ignored. The end-to-end test reads the real daemons and keeps the two in step. Rates and
//! findings are the domain's own types.

use emob_eichrecht::Finding;
use emob_session::success::Rate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// One page of a list, newest first, and the cursor for the older ones.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "PageOf{T}")]
pub struct Page<T> {
    /// The whole list's length.
    pub total: u64,
    /// The rows on this page.
    pub items: Vec<T>,
    /// The cursor for the next page, when there is one.
    pub older: Option<u64>,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Self {
            total: 0,
            items: Vec::new(),
            older: None,
        }
    }
}

/// `GET /v1/csmsd/today`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Csmsd {
    /// Currently registered stations, including those which have never charged.
    pub station_count: usize,
    /// The success rate, today and over the week.
    pub success: Windows,
    /// The newest refused sessions.
    pub refused: Page<Refusal>,
    /// The silent stations.
    pub silent: Page<Station>,
    /// The mobile networks silent stations are on, the most silent first.
    #[serde(default)]
    pub networks: Vec<NetworkShare>,
    /// Agents' commands no station has answered.
    #[serde(default)]
    pub agent_holds: Page<AgentHold>,
    /// The station certificates that need somebody.
    #[serde(default)]
    pub certificates: Certificates,
    /// What the THG-Quote needs before its next deadline.
    #[serde(default)]
    pub quota: Option<crate::quota::QuotaReminder>,
    /// The closed feed-back months that wait for somebody, one per site.
    #[serde(default)]
    pub feed_back: Vec<crate::feed_back::FeedBackReminder>,
}

/// Which station certificates to renew.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Certificates {
    /// How many stations still present one on P-256.
    pub p256: u64,
    /// Those that expire within 30 days, the soonest first.
    pub expiring: Page<ExpiringCertificate>,
}

/// A station whose certificate expires soon, or has.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ExpiringCertificate {
    /// The station.
    pub identity: String,
    /// The key's curve.
    pub key: String,
    /// When it expires.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires: time::OffsetDateTime,
}

/// An agent's command a station has not answered: it holds the station.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct AgentHold {
    /// The station.
    pub station: String,
    /// `reset`, `unlock_connector` or `trigger_message`.
    pub tool: String,
    /// Who asked.
    pub agent: String,
    /// When it was sent.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
}

/// One mobile network with a silent station.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct NetworkShare {
    /// MCC-MNC.
    pub network: String,
    /// Who runs it.
    #[serde(default)]
    pub carrier: Option<String>,
    /// Its silent stations.
    pub silent: u64,
    /// Its stations.
    pub stations: u64,
}

/// The two windows.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Windows {
    /// Each civil day in the owner's reporting zone, oldest first.
    pub days: Vec<Daily>,
    /// Today.
    pub today: Window,
    /// The seven days ending today.
    pub week: Window,
}

/// One of the seven civil-day totals.
#[derive(Debug, Clone, Deserialize)]
pub struct Daily {
    /// Reporting date as YYYY-MM-DD.
    pub from: String,
    /// The billed/attempted counts.
    pub estate: Rate,
}

/// The rate over a span of days.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Window {
    /// The estate.
    pub estate: Rate,
    /// The weakest points, lowest rate first.
    pub worst: Vec<Point>,
}

/// One point's rate.
#[derive(Debug, Clone, Deserialize)]
pub struct Point {
    /// Its identity.
    pub point: String,
    /// Its rate.
    pub rate: Rate,
}

/// One refused session.
#[derive(Debug, Clone, Deserialize)]
pub struct Refusal {
    /// Stable outcome position within this estate.
    pub position: u64,
    /// Additional findings beyond the owner's display limit.
    #[serde(default)]
    pub omitted_findings: usize,
    /// Additional diagnostic reasons beyond the owner's display limit.
    #[serde(default)]
    pub omitted_reasons: usize,
    /// The station.
    pub identity: String,
    /// The transaction.
    pub transaction: String,
    /// The chain's sentences.
    pub reasons: Vec<String>,
    /// The chain's typed findings.
    pub findings: Vec<Finding>,
}

/// One silent station.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Station {
    /// Its OCPP identity.
    pub identity: String,
    /// The point it is.
    pub evse: String,
    /// Its heartbeat interval.
    pub heartbeat_secs: i32,
    /// Since when it has been silent.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub silent_since: time::OffsetDateTime,
    /// Its mobile network, MCC-MNC.
    #[serde(default)]
    pub network: Option<String>,
    /// Who runs it.
    #[serde(default)]
    pub carrier: Option<String>,
    /// Its newest note.
    #[serde(default)]
    pub note: Option<String>,
    /// `14:30` when the silent point is held for a driver.
    #[serde(default)]
    pub reserved_until: Option<String>,
}

/// `GET /v1/billd/today`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Billd {
    /// Documents their recipient has not accepted.
    pub invoices: Page<Document>,
    /// Handovers the account system refused or has not taken for a day.
    #[serde(default)]
    pub handovers: Page<Handover>,
    /// Invoices proposed for cancellation: a record on them was corrected, or
    /// an agent prepared it.
    #[serde(default)]
    pub cancellations: Page<Proposed>,
}

/// One invoice proposed for cancellation.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Proposed {
    /// The proposal's id.
    pub proposal: String,
    /// The invoice.
    pub number: String,
    /// Whose it is.
    pub partner: String,
    /// How many of its records were corrected.
    pub corrections: u64,
    /// The agent that prepared it, `agent:<name>`.
    pub prepared_by: Option<String>,
}

/// One handover to the account system.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Handover {
    /// Its identity at the account system.
    pub reference: String,
    /// The contract account.
    pub account: String,
    /// `holder`, `month`, `credit`, `invoice` or `cancellation`.
    pub kind: String,
    /// `YYYY-MM`, for a month and a credit.
    pub period: Option<String>,
    /// `refused`, `waiting` or `due`.
    pub state: String,
    /// What the account system said.
    pub reason: Option<String>,
}

/// One document.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Document {
    /// Its number.
    pub number: String,
    /// The gross total, as the document states it.
    pub total: String,
    /// Where it stands with its recipient.
    pub submission: Submission,
}

/// `billd`'s `Submission`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Submission {
    /// Not yet accepted.
    Issued,
    /// Taken.
    Accepted {},
    /// Refused, and why.
    Rejected {
        /// What the platform said.
        reason: String,
    },
}

/// `GET /v1/roamd/today`.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Roamd {
    /// Consignments a partner has not accepted.
    pub consignments: Page<Consignment>,
    /// Card uids two partners hold.
    pub collisions: Page<Collision>,
}

/// One uid two or more partners hold. `roamd` never sends the uid.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Collision {
    /// The uid's keyed digest.
    pub card: String,
    /// The uid's last four characters.
    pub last4: String,
    /// Every partner that holds it.
    pub holders: Vec<String>,
    /// When the second holder appeared.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub since: time::OffsetDateTime,
    /// The last tap.
    pub last: Option<Tap>,
}

/// What came of a tap on a shared uid.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Tap {
    /// `accepted` or `refused`.
    pub outcome: String,
    /// The partner whose card it was, when accepted.
    pub party: Option<String>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
}

/// One consignment.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Consignment {
    /// The record.
    pub key: String,
    /// To whom.
    pub recipient: String,
    /// `pending` or `refused`.
    pub delivery: String,
    /// The refusal's reason.
    pub reason: Option<String>,
}

/// Direct dynamic-offer receipt and cumulative delivery evidence from poid.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "Delivery")]
pub struct Publication {
    /// Static table delivery attempts including retries, when counted.
    pub static_attempts: Option<u64>,
    /// Start of the latest static table attempt.
    #[serde(with = "time::serde::rfc3339::option", default)]
    #[schemars(with = "Option<String>")]
    pub static_last_attempt: Option<time::OffsetDateTime>,
    /// Most recent direct static table acknowledgement.
    #[serde(with = "time::serde::rfc3339::option", default)]
    #[schemars(with = "Option<String>")]
    pub static_accepted_at: Option<time::OffsetDateTime>,
    /// Last acknowledged complete snapshot.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub snapshot_at: Option<time::OffsetDateTime>,
    /// Last acknowledged dynamic delivery, whether snapshot or delta.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub accepted_at: Option<time::OffsetDateTime>,
    /// Oldest observed change still awaiting receiver acknowledgement.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub pending_since: Option<time::OffsetDateTime>,
    /// Oldest changed source fact in the most recent measured delivery.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub last_source_change: Option<time::OffsetDateTime>,
    /// Receiver acknowledgement paired with that source fact.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub last_measured_at: Option<time::OffsetDateTime>,
    /// Dynamic delivery attempts including retries, when the publisher counts them.
    pub attempts: Option<u64>,
    /// Start of the last dynamic attempt, independent of its outcome.
    #[serde(with = "time::serde::rfc3339::option", default)]
    #[schemars(with = "Option<String>")]
    pub last_attempt: Option<time::OffsetDateTime>,
    /// Delta messages acknowledged since the last complete snapshot.
    pub changes: usize,
    /// Deliveries with at least one new source change older than sixty seconds.
    pub missed_deadlines: u64,
    /// The publisher's latest source or delivery problem.
    pub problem: Option<String>,
}
