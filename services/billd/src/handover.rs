//! Closed retail months, handed to the account system that issues their bills,
//! and partner invoices, handed to it to be collected.
//!
//! A handover is a holder (`account-holder@1`, over REST), a month (its
//! sections, then its lines, as one signed batch) or a credit (one negative
//! line). Per account they go strictly in the order they became due, and a
//! close makes the holder due before its month, because the account system
//! bills nobody it does not know. Everything sent is derived from journalled
//! facts at send time, so a retry sends the same bytes under the same key.
//!
//! An invoice billd numbered goes there as a receivable (`receivable`): billd
//! keeps the document, the account system collects it by its mandate, handles
//! returns and reminds. An invoice and its cancellation go one after the other;
//! no invoice waits for another one.
//!
//! The two event types follow contracts of the Open Utility Stack. They are
//! declared here, by their sender, and not in the published catalogue.

pub mod feed;
pub(crate) mod holder;
pub(crate) mod http;
mod receivable;
pub(crate) mod receiver;

pub use http::Item;
pub use receivable::Receivable;
pub(crate) use receivable::invoice_reference;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, PoisonError};

use emob_billing::handover as lines;
use emob_events::envelope::Cause;
use emob_events::{Classification, EventType};
use emob_service::Actor;
use emob_service::cloudevent::Emitter;
use emob_service::journal::Journal;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::{Billd, Books, Event};

/// The URN of the `rated-charge@1` role contract.
pub const RATED_CHARGE: &str = "urn:open-utility-stack:rated-charge:1";

/// The URN of the `bill-section@1` role contract.
pub const BILL_SECTION: &str = "urn:open-utility-stack:bill-section:1";

/// One line of a closed month; `data` is `rated-charge@1`.
pub static RATED: EventType = EventType::role(
    "de.emob.charge.rated",
    RATED_CHARGE,
    Classification::PERSONAL,
    "billd",
);

/// The section a month's lines are shown under; `data` is `bill-section@1`.
pub static STATED: EventType = EventType::role(
    "de.emob.bill-section.stated",
    BILL_SECTION,
    Classification::PERSONAL,
    "billd",
);

/// The URN of the `account-holder@1` role contract.
pub const ACCOUNT_HOLDER: &str = "urn:open-utility-stack:account-holder:1";

/// The URN of the `payment-outcome@1` role contract.
pub const PAYMENT_OUTCOME: &str = "urn:open-utility-stack:payment-outcome:1";

/// Why a line of energy fed back carries no VAT (BT-120).
const NOT_SUBJECT: &str =
    "Rückspeisung einer Privatperson: nicht steuerbar, § 1 Abs. 1 Nr. 1, § 2 Abs. 1 UStG";

/// The contracts of the handover, vendored unchanged, as `(id, text)` for
/// `emob_service::dataschema::validator_among`.
pub const CONTRACTS: &[(&str, &str)] = &[
    (
        RATED_CHARGE,
        include_str!("../../../schemas/contracts/rated-charge@1.schema.json"),
    ),
    (
        BILL_SECTION,
        include_str!("../../../schemas/contracts/bill-section@1.schema.json"),
    ),
    (
        ACCOUNT_HOLDER,
        include_str!("../../../schemas/contracts/account-holder@1.schema.json"),
    ),
    (
        PAYMENT_OUTCOME,
        include_str!("../../../schemas/contracts/payment-outcome@1.schema.json"),
    ),
    (
        "urn:open-utility-stack:common:money:1",
        include_str!("../../../schemas/contracts/common-money.schema.json"),
    ),
    (
        "urn:open-utility-stack:common:time:1",
        include_str!("../../../schemas/contracts/common-time.schema.json"),
    ),
    (
        "urn:open-utility-stack:common:reference:1",
        include_str!("../../../schemas/contracts/common-reference.schema.json"),
    ),
];

/// Every role event `billd` sends.
pub static ALL: &[&EventType] = &[&RATED, &STATED];

/// A charging bill states its price per kWh `[PAngV §14]`.
const LEGAL_BASIS: &str = "PAngV §14";

/// The longest reason kept of an answer.
const REASON: usize = 500;

/// What is handed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Who the bills go to.
    Holder,
    /// A closed month.
    Month,
    /// A credit on one handed-over line.
    Credit,
    /// A partner invoice, to be collected.
    Invoice,
    /// The cancellation of one.
    Cancellation,
}

/// A handover became due. It names no line, section, agreement or person.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Due {
    /// Its identity: the `Idempotency-Key` of a holder, the `webhook-id` of a batch.
    pub reference: String,
    /// The contract account.
    pub account: String,
    /// What is handed over.
    pub kind: Kind,
    /// `YYYY-MM`, for a month and a credit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<String>,
    /// Which close of the month.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<u32>,
    /// For a holder: the day it became due, `YYYY-MM-DD`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    /// For a holder: the keyed digest of what was to be sent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_digest: Option<String>,
    /// For a partner invoice and its cancellation: what is owed under which contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receivable: Option<Receivable>,
    /// When it became due.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// What goes strictly in order: an account's months, or an invoice and its
/// cancellation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Lane<'a> {
    Account(&'a str),
    Invoice(&'a str),
}

impl Lane<'_> {
    fn owned(self) -> (bool, String) {
        match self {
            Self::Account(name) => (false, name.to_owned()),
            Self::Invoice(number) => (true, number.to_owned()),
        }
    }
}

impl Due {
    fn lane(&self) -> Lane<'_> {
        self.receivable
            .as_ref()
            .map_or(Lane::Account(&self.account), |r| {
                Lane::Invoice(r.cancels.as_ref().unwrap_or(&r.number))
            })
    }
}

/// Where a handover has got to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Not sent yet.
    Due,
    /// Sent, or tried, and not answered for good.
    Waiting,
    /// The account system took it.
    Accepted,
    /// The account system refused it: a clerk reads why and sends it again.
    Refused,
    /// It does not go any more: a holder that changed before it was sent, or an
    /// invoice cancelled after the account system had refused it.
    Superseded,
}

impl State {
    /// The word of the read model.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Due => "due",
            Self::Waiting => "waiting",
            Self::Accepted => "accepted",
            Self::Refused => "refused",
            Self::Superseded => "superseded",
        }
    }
}

/// An answer to a handover, bounded: nothing of the answer's body but its reason.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    /// Which handover.
    pub reference: String,
    /// Where it stands now.
    pub state: State,
    /// The HTTP status, where there was an answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// Why, in at most 500 characters. Of the account system's answer only
    /// the problem's title: its detail may quote a person or a line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// For a holder: what the account system does with it
    /// (`now`, `later`, `outdated`, `other_holder`).
    #[serde(default, rename = "use", skip_serializing_if = "Option::is_none")]
    pub usage: Option<String>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// A handover and its last answer.
#[derive(Clone, Debug)]
pub struct Handover {
    /// What became due.
    pub due: Due,
    /// Where it stands.
    pub state: State,
    /// The last HTTP status.
    pub status: Option<u16>,
    /// The last reason.
    pub reason: Option<String>,
    /// What the account system does with a holder.
    pub usage: Option<String>,
    /// When it last changed.
    pub at: OffsetDateTime,
    /// Its place in the account's order: where it became due, or where the
    /// holder it replaces did.
    turn: usize,
}

/// Every handover in the order it became due, and what the feed said.
#[derive(Debug, Default)]
pub(crate) struct Queue {
    list: Vec<Handover>,
    index: BTreeMap<String, usize>,
    delivery: BTreeMap<String, feed::DeliveryChange>,
    /// What was paid per month, by `<account>/<period>`.
    settled: BTreeMap<String, Decimal>,
    reported: BTreeSet<(String, String, String)>,
    cursor: Option<String>,
    /// The page at the cursor was too large; said once.
    blocked: bool,
}

impl Queue {
    pub(crate) fn due(&mut self, due: Due) {
        self.push(due, self.list.len());
    }

    /// The holder due in place of the superseded `of` goes in its turn:
    /// before the month that waited behind it.
    pub(crate) fn due_instead(&mut self, of: &str, due: Due) {
        let turn = self.get(of).map_or(self.list.len(), |h| h.turn);
        self.push(due, turn);
    }

    fn push(&mut self, due: Due, turn: usize) {
        if self.index.contains_key(&due.reference) {
            return;
        }
        self.index.insert(due.reference.clone(), self.list.len());
        self.list.push(Handover {
            at: due.at,
            due,
            state: State::Due,
            status: None,
            reason: None,
            usage: None,
            turn,
        });
    }

    pub(crate) fn answered(&mut self, answer: Answered) {
        if let Some(handover) = self
            .index
            .get(&answer.reference)
            .and_then(|at| self.list.get_mut(*at))
        {
            handover.state = answer.state;
            handover.status = answer.status;
            handover.reason = answer.reason;
            handover.usage = answer.usage;
            handover.at = answer.at;
        }
    }

    pub(crate) fn resent(&mut self, reference: &str) {
        if let Some(handover) = self
            .index
            .get(reference)
            .and_then(|at| self.list.get_mut(*at))
        {
            handover.state = State::Due;
        }
    }

    pub(crate) fn get(&self, reference: &str) -> Option<&Handover> {
        self.list.get(*self.index.get(reference)?)
    }

    /// In the order they became due, each with its position.
    pub(crate) fn all(&self) -> impl DoubleEndedIterator<Item = (u64, &Handover)> {
        self.list
            .iter()
            .enumerate()
            .map(|(at, handover)| (at as u64, handover))
    }

    /// The account's holder that stands: the last one not superseded.
    pub(crate) fn holder(&self, account: &str) -> Option<&Handover> {
        self.list.iter().rev().find(|h| {
            h.due.kind == Kind::Holder && h.due.account == account && h.state != State::Superseded
        })
    }

    /// Per account, or invoice, the handover that goes next: its first open
    /// one. Where that one is refused none goes, whatever came due after.
    fn heads(&self) -> Vec<&Handover> {
        let mut heads: BTreeMap<Lane<'_>, &Handover> = BTreeMap::new();
        let open = |h: &&Handover| !matches!(h.state, State::Accepted | State::Superseded);
        for handover in self.list.iter().filter(open) {
            let head = heads.entry(handover.due.lane()).or_insert(handover);
            if handover.turn < head.turn {
                *head = handover;
            }
        }
        let mut heads: Vec<_> = heads
            .into_values()
            .filter(|h| h.state != State::Refused)
            .collect();
        heads.sort_by_key(|h| h.turn);
        heads
    }

    /// What the payment outcomes say was paid for a month's lines.
    pub(crate) fn settled(&self, account: &str, period: &str) -> Decimal {
        self.settled
            .get(&format!("{account}/{period}"))
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn delivery(&self, account: &str) -> Option<&feed::DeliveryChange> {
        self.delivery.get(account)
    }

    pub(crate) fn delivery_changed(&mut self, change: feed::DeliveryChange) {
        self.delivery.insert(change.account.clone(), change);
    }

    pub(crate) fn paid(&mut self, payment: &feed::Payment) {
        let once = (
            payment.payment.clone(),
            payment.charge.clone(),
            payment.state.clone(),
        );
        if !self.reported.insert(once) {
            return;
        }
        let Some((month, _)) = payment.charge.rsplit_once('/') else {
            return;
        };
        let amount: Decimal = payment.amount.parse().unwrap_or_default();
        let settled = self.settled.entry(month.to_owned()).or_default();
        // Saturating: no fact already in a journal stops the fold.
        *settled = match payment.state.as_str() {
            "booked" | "set_off" => settled.saturating_add(amount),
            "returned" => settled.saturating_sub(amount),
            _ => *settled,
        };
    }

    fn was_reported(&self, payment: &feed::Payment) -> bool {
        self.reported.contains(&(
            payment.payment.clone(),
            payment.charge.clone(),
            payment.state.clone(),
        ))
    }

    pub(crate) fn ignored(&mut self, ignored: &feed::Ignored) {
        self.blocked |= ignored.why == feed::Why::TooLarge;
    }

    pub(crate) fn read_to(&mut self, after: String) {
        self.cursor = Some(after);
        self.blocked = false;
    }
}

/// The account system as `billd` reaches it.
pub struct System {
    pub(crate) receiver: receiver::Receiver,
    pub(crate) emitter: Emitter,
    pub(crate) holders: holder::Holders,
    pub(crate) provider: emob_core::PartyId,
}

impl core::fmt::Debug for System {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("System").finish_non_exhaustive()
    }
}

/// How a pass ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Passed {
    /// Everything that could go went.
    Through,
    /// The account system answered, and something is to be tried again: back off.
    Waiting,
    /// The account system did not answer, or not as itself: back off.
    Stopped,
}

enum Prepared {
    Holder(Value),
    Receivable(Value),
    /// Batches, each with its `webhook-id`.
    Events(Vec<(String, String)>),
    Answer(Box<Answered>, Option<Due>),
}

fn lock<J: Journal>(books: &Mutex<Books<J>>) -> std::sync::MutexGuard<'_, Books<J>> {
    books.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refused(handover: &Handover, why: impl Into<String>, at: OffsetDateTime) -> Prepared {
    Prepared::Answer(
        Box::new(Answered {
            reference: handover.due.reference.clone(),
            state: State::Refused,
            status: None,
            reason: Some(why.into()),
            usage: None,
            at,
        }),
        None,
    )
}

fn amount(value: Decimal) -> Value {
    json!({ "currency": "EUR", "value": format!("{value:.2}"), "scale": 2 })
}

impl System {
    /// The account system from the estate's section, with a client of its own.
    ///
    /// # Errors
    /// A base URL that cannot be one, or the HTTP client could not be built.
    pub fn new(
        url: &str,
        credentials: emob_service::estate::AccountCredentials,
        emitter: Emitter,
        accounts: Vec<emob_service::estate::RetailAccount>,
        key: std::sync::Arc<emob_service::vault::DataKey>,
        provider: emob_core::PartyId,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            receiver: receiver::Receiver::new(url, credentials)?,
            emitter,
            holders: holder::Holders::new(accounts, key),
            provider,
        })
    }

    fn charge(&self, line: &lines::Line, zone: &str, at: OffsetDateTime) -> Option<Value> {
        let (from, to) = line.service;
        let mut data = json!({
            "profile": "rated-charge@1",
            "client_reference": line.reference,
            "source_reference": line.contract,
            "account": line.account,
            "product": line.product.as_str(),
            "section": line.section,
            "service_period": { "from": from.to_string(), "to": to.to_string(), "zone": zone },
            "gross_amount": amount(line.gross),
            "description": line.description,
            "rating_evidence_digest": line.evidence,
        });
        if line.product == lines::Product::FeedBack {
            // `[billing] feed_back_vat = "not_subject"`, the only word there is.
            data["tax_category"] = json!("O");
            data["tax_exemption"] = json!({ "code": "VATEX-EU-O", "text": NOT_SUBJECT });
        } else {
            data["tax_category"] = json!("S");
            data["tax_rate"] = json!(line.tax_rate.to_string());
        }
        if let Some(original) = &line.corrects {
            data["corrects"] = json!(original);
        }
        let event = self
            .emitter
            .event(
                line.reference.clone(),
                &RATED,
                format!("account/{}", line.account),
                &Cause::by(&Actor::Timer),
                at,
                data,
            )
            .ok()?;
        serde_json::to_value(event).ok()
    }

    fn section(
        &self,
        month: &crate::retail::Closed,
        reference: &str,
        section: &crate::retail::Section,
    ) -> Option<Value> {
        let data = json!({
            "profile": "bill-section@1",
            "key": section.key,
            "producer": "emob",
            "contract": lines::contract(&section.agreement),
            "title": section.title,
            "legal_basis": [LEGAL_BASIS],
            "blocks": [],
        });
        let event = self
            .emitter
            .event(
                format!("{reference}/{}", section.key),
                &STATED,
                format!("account/{}", month.account()),
                &Cause::by(&Actor::Timer),
                month.at,
                data,
            )
            .ok()?;
        serde_json::to_value(event).ok()
    }

    fn month(&self, state: &Billd, handover: &Handover, now: OffsetDateTime) -> Prepared {
        let due = &handover.due;
        let ledger = &state.retail;
        let (Some(period), Some(revision)) = (&due.period, due.revision) else {
            return refused(handover, "the handover names no month", now);
        };
        let Some(month) = ledger.month(&self.provider, &due.account, period, Some(revision)) else {
            return refused(
                handover,
                "the month was erased: nothing is left to send",
                now,
            );
        };
        let new = month.lines();
        if let Err(error) = lines::balanced(&new, month.payable()) {
            return refused(handover, error.to_string(), now);
        }
        // A re-close first takes back what stands of the close before it.
        let mut all = Vec::new();
        if revision > 1 {
            let Some(previous) =
                ledger.month(&self.provider, &due.account, period, Some(revision - 1))
            else {
                return refused(handover, "the close before this one was erased", now);
            };
            all = lines::reversal(&ledger.standing(previous));
        }
        all.extend(new);
        all.extend(month.carried());
        let sections: Option<Vec<Value>> = month
            .sections()
            .iter()
            .map(|section| self.section(month, &due.reference, section))
            .collect();
        let charges: Option<Vec<Value>> = all
            .iter()
            .map(|line| self.charge(line, state.zone().name(), month.at))
            .collect();
        let (Some(sections), Some(charges)) = (sections, charges) else {
            return refused(handover, "an event could not be built", now);
        };
        Prepared::Events(
            lines::batches(sections, charges)
                .into_iter()
                .enumerate()
                .map(|(n, batch)| {
                    let id = if n == 0 {
                        due.reference.clone()
                    } else {
                        format!("{}/{}", due.reference, n + 1)
                    };
                    (id, Value::Array(batch).to_string())
                })
                .collect(),
        )
    }

    fn credit(&self, state: &Billd, handover: &Handover, now: OffsetDateTime) -> Prepared {
        let due = &handover.due;
        let ledger = &state.retail;
        let Some(credit) = ledger.credit(&due.reference) else {
            return refused(
                handover,
                "the credit was erased: nothing is left to send",
                now,
            );
        };
        let original = ledger
            .month(
                &self.provider,
                credit.account(),
                credit.period(),
                Some(credit.revision),
            )
            .and_then(|month| {
                month
                    .lines()
                    .into_iter()
                    .find(|line| line.reference == credit.line())
            });
        let Some(original) = original else {
            return refused(handover, "the credited month was erased", now);
        };
        // What was confirmed is what is sent: the amount was held to what was left then.
        let line = lines::credit(&original, credit.amount(), credit.amount(), credit.review());
        match line
            .ok()
            .and_then(|line| self.charge(&line, state.zone().name(), credit.at))
        {
            Some(event) => Prepared::Events(vec![(
                due.reference.clone(),
                Value::Array(vec![event]).to_string(),
            )]),
            None => refused(handover, "the credit's line could not be built", now),
        }
    }

    fn holder(&self, state: &Billd, handover: &Handover, now: OffsetDateTime) -> Prepared {
        let due = &handover.due;
        let queue = &state.retail.handovers;
        let contracts: Vec<String> = state
            .retail
            .sections(&due.account)
            .iter()
            .map(|(agreement, _)| agreement.clone())
            .collect();
        let valid_from = due.valid_from.as_deref().unwrap_or_default();
        let Some(composed) = self.holders.compose(
            &due.account,
            &contracts,
            queue.delivery(&due.account),
            valid_from,
        ) else {
            return refused(
                handover,
                "the holder cannot be composed: the account is not in the estate, or its contracts were erased",
                now,
            );
        };
        if Some(&composed.digest) != due.holder_digest.as_ref() {
            // What became due is no longer who the holder is: never under the old key.
            let today = state.zone().local(now).date.to_string();
            let next = self
                .holders
                .compose(
                    &due.account,
                    &contracts,
                    queue.delivery(&due.account),
                    &today,
                )
                .map(|next| next.due(&due.account, today, now));
            return Prepared::Answer(
                Box::new(Answered {
                    reference: due.reference.clone(),
                    state: State::Superseded,
                    status: None,
                    reason: None,
                    usage: None,
                    at: now,
                }),
                next,
            );
        }
        Prepared::Holder(composed.body)
    }

    fn prepare(&self, state: &Billd, handover: &Handover, now: OffsetDateTime) -> Prepared {
        match handover.due.kind {
            Kind::Holder => self.holder(state, handover, now),
            Kind::Month => self.month(state, handover, now),
            Kind::Credit => self.credit(state, handover, now),
            Kind::Invoice | Kind::Cancellation => receivable::prepare(state, handover, now),
        }
    }

    /// Whether there is still something to send for `handover`.
    pub(crate) fn sendable(&self, state: &Billd, handover: &Handover) -> bool {
        !matches!(
            self.prepare(state, handover, handover.at),
            Prepared::Answer(answer, _) if answer.state == State::Refused
        )
    }

    async fn send(&self, handover: &Handover, prepared: Prepared, now: OffsetDateTime) -> Sent {
        let due = &handover.due;
        let holder = due.kind == Kind::Holder;
        let reply = match prepared {
            Prepared::Answer(answer, next) => {
                return Sent {
                    answer: *answer,
                    next,
                    stop: false,
                };
            }
            Prepared::Holder(body) => {
                self.receiver
                    .holder(&due.account, &due.reference, &body)
                    .await
            }
            Prepared::Receivable(body) => self.receiver.receivable(&body).await,
            Prepared::Events(batches) => {
                // Accepted when the last batch is; the first other answer decides.
                let mut reply = None;
                for (id, body) in batches {
                    reply = self.receiver.events(&id, body, now).await;
                    if !reply
                        .as_ref()
                        .is_some_and(|r| (200..300).contains(&r.status))
                    {
                        break;
                    }
                }
                reply
            }
        };
        let status = reply.as_ref().map(|r| r.status);
        let body: Option<Value> = reply
            .as_ref()
            .and_then(|r| serde_json::from_str(&r.text).ok());
        let field = |name: &str| {
            body.as_ref()
                .and_then(|b| b.get(name)?.as_str().map(str::to_owned))
        };
        // A contract the account system does not count as emob's is a mistake
        // in the estate, not a token being changed: it is said, and only this
        // handover stops.
        let foreign = field("type").is_some_and(|t| t.ends_with(":foreign_contract"));
        let (state, stop) = match &reply {
            None => (State::Waiting, true),
            Some(r) => match r.status {
                200..=299 => (State::Accepted, false),
                403 if foreign => (State::Refused, false),
                401 | 403 | 429 | 502..=504 => (State::Waiting, true),
                408 | 425 | 500..=599 => (State::Waiting, false),
                409 if r.retry_after => (State::Waiting, false),
                _ => (State::Refused, false),
            },
        };
        let reason = match (&reply, state) {
            (_, State::Accepted) => None,
            (None, _) => Some("no answer".to_owned()),
            // A detail, or a body that is no problem, may quote what was
            // sent, a person or a line: the title only.
            (Some(_), _) => field("title").map(|title| bounded(&title)),
        };
        Sent {
            answer: Answered {
                reference: due.reference.clone(),
                state,
                status,
                reason: reason.filter(|r| !r.is_empty()),
                usage: (holder && state == State::Accepted)
                    .then(|| field("use"))
                    .flatten()
                    .map(|u| bounded(&u)),
                at: now,
            },
            next: None,
            stop,
        }
    }
}

struct Sent {
    answer: Answered,
    next: Option<Due>,
    stop: bool,
}

/// At most [`REASON`] characters, none of them a control character.
fn bounded(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(REASON)
        .collect()
}

/// Hand over what is due, once. Every change of state is one journal fact
/// and one log line; an answer that changes nothing is neither.
pub async fn pass<J: Journal>(
    books: &Mutex<Books<J>>,
    system: &System,
    now: OffsetDateTime,
) -> Passed {
    // Accounts and invoices whose next handover stays open for this pass.
    let mut held = BTreeSet::new();
    let mut waiting = false;
    loop {
        let (handover, prepared) = {
            let books = lock(books);
            if books.is_halted() {
                return Passed::Stopped;
            }
            let state = books.state();
            let Some(handover) = state
                .retail
                .handovers
                .heads()
                .into_iter()
                .find(|h| !held.contains(&h.due.lane().owned()))
                .cloned()
            else {
                return if waiting {
                    Passed::Waiting
                } else {
                    Passed::Through
                };
            };
            let prepared = system.prepare(state, &handover, now);
            (handover, prepared)
        };
        let Sent { answer, next, stop } = system.send(&handover, prepared, now).await;
        if !matches!(answer.state, State::Accepted | State::Superseded) {
            held.insert(handover.due.lane().owned());
            waiting |= answer.state == State::Waiting;
        }
        let reference = answer.reference.clone();
        if (answer.state, answer.status) != (handover.state, handover.status) {
            match answer.state {
                State::Accepted => tracing::info!(%reference, "a handover was accepted"),
                State::Refused => tracing::error!(
                    %reference,
                    status = answer.status,
                    "the account system refused a handover: a clerk reads why and sends it again"
                ),
                State::Superseded => {
                    tracing::info!(%reference, "a handover does not go any more");
                }
                _ => tracing::warn!(%reference, status = answer.status, "a handover is waiting"),
            }
            let recorded = lock(books).record(
                &Actor::Timer,
                Event::HandoverAnswered { answer, next },
                &reference,
            );
            if let Err(error) = recorded {
                tracing::error!(%reference, %error, "an answer could not be recorded");
                return Passed::Stopped;
            }
        }
        if stop {
            return Passed::Stopped;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_types_follow_a_role_contract() {
        for entry in ALL {
            assert!(entry.is_contract(), "{}", entry.kind);
            assert!(entry.kind.starts_with("de.emob."));
        }
        assert_eq!(RATED.dataschema, RATED_CHARGE);
        assert_eq!(STATED.dataschema, BILL_SECTION);
    }

    /// A closed month of `lines` fees on one agreement, due as revision 1.
    fn state_with(lines: usize) -> (System, Billd, Handover) {
        let line = |n: usize| {
            json!({
                "kind": "session", "agreement": "a".repeat(64), "section": "laden",
                "source": format!("DE*ABC/S-{n}"), "offer": "o", "description": format!("Laden {n}"),
                "evidence": format!("sha256:{}", "0".repeat(64)),
                "net": "0.84", "tax": "0.16", "gross": "1.00"
            })
        };
        let month: crate::retail::Closed = serde_json::from_value(json!({
            "provider": "DE*MSP", "revision": 1, "content": "c", "confirmation": "k",
            "confirmed_by": "operator:finance", "at": "2026-07-01T00:00:00Z",
            "summary": {
                "account": "PAYER-1", "period": "2026-06", "state": "closed", "review": null,
                "revision": 1, "currency": "EUR", "tax_rate": "0.19",
                "net": "0", "tax": "0", "gross": "0", "rounding": "0.00",
                "payable": format!("{lines}.00"),
                "lines": (0..lines).map(line).collect::<Vec<_>>(),
                "sections": [{"key": "laden", "agreement": "a".repeat(64), "title": "Laden"}],
                "withheld": []
            }
        }))
        .unwrap();
        let due = Due {
            reference: lines::reference("PAYER-1", "2026-06", 1),
            account: "PAYER-1".into(),
            kind: Kind::Month,
            period: Some("2026-06".into()),
            revision: Some(1),
            valid_from: None,
            holder_digest: None,
            receivable: None,
            at: month.at,
        };
        let mut state = Billd::new(
            "emob",
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            crate::Numbering::series("RE"),
        );
        state.retail.apply(Some(month), Vec::new());
        state.retail.due(due.clone());
        let handover = state.retail.handovers.get(&due.reference).unwrap().clone();
        let key = emob_service::vault::DataKey::from_bytes(&[7; 32]);
        let system = System::new(
            "http://127.0.0.1:9/v1",
            emob_service::estate::AccountCredentials {
                signing: emob_service::webhook::Secret::standard(
                    "whsec_a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ==",
                )
                .unwrap(),
                token: emob_service::Secret::new("token"),
            },
            Emitter::new(
                &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
                "billd",
            ),
            Vec::new(),
            std::sync::Arc::new(key),
            "DE*MSP".parse().unwrap(),
        )
        .unwrap();
        (system, state, handover)
    }

    // 064-the-estate-among-others/SR-464
    #[test]
    fn a_month_over_1000_events_goes_in_batches_named_alike_on_every_try() {
        let (system, state, handover) = state_with(1_000);
        let batches = |now| match system.prepare(&state, &handover, now) {
            Prepared::Events(batches) => batches,
            _ => panic!("the month has something to send"),
        };
        let first = batches(handover.at);
        // One section and 1 000 lines: 1 001 events, cut at 1 000, the section first.
        let ids: Vec<&str> = first.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(
            ids,
            ["month/PAYER-1/2026-06/1", "month/PAYER-1/2026-06/1/2"]
        );
        let events = |body: &str| serde_json::from_str::<Vec<Value>>(body).unwrap();
        let (head, tail) = (events(&first[0].1), events(&first[1].1));
        assert_eq!((head.len(), tail.len()), (1_000, 1));
        assert_eq!(head[0]["type"], STATED.kind);
        assert!(
            head[1..]
                .iter()
                .chain(&tail)
                .all(|e| e["type"] == RATED.kind)
        );
        // Killed between the two: a day later both go again, byte for byte.
        assert_eq!(batches(handover.at + time::Duration::days(1)), first);
    }

    // 064-the-estate-among-others/SR-424
    #[test]
    fn a_month_whose_lines_do_not_sum_to_its_payable_is_not_sent() {
        let (system, mut state, handover) = state_with(2);
        // A summary that claims another payable than its lines give.
        let month: crate::retail::Closed = {
            let closed = state
                .retail
                .month(&system.provider, "PAYER-1", "2026-06", Some(1))
                .unwrap();
            let mut value = serde_json::to_value(closed).unwrap();
            value["summary"]["payable"] = json!("2.01");
            value["revision"] = json!(2);
            serde_json::from_value(value).unwrap()
        };
        state.retail.apply(Some(month), Vec::new());
        let mut second = handover;
        second.due.revision = Some(2);
        match system.prepare(&state, &second, second.at) {
            Prepared::Answer(answer, None) => {
                assert_eq!(answer.state, State::Refused);
                let reason = answer.reason.unwrap();
                assert!(
                    reason.contains("2.00") && reason.contains("2.01"),
                    "{reason}"
                );
            }
            _ => panic!("an unbalanced month is refused before sending"),
        }
    }

    // 064-the-estate-among-others/SR-426
    #[test]
    fn payments_already_in_a_journal_never_stop_the_fold() {
        let mut queue = Queue::default();
        let paid = |payment: &str, state: &str| feed::Payment {
            payment: payment.into(),
            charge: "PAYER-1/2026-06/0000000000000000".into(),
            state: state.into(),
            amount: Decimal::MAX.to_string(),
            on: "2026-07-05".into(),
        };
        queue.paid(&paid("p1", "booked"));
        queue.paid(&paid("p2", "booked"));
        assert_eq!(queue.settled("PAYER-1", "2026-06"), Decimal::MAX);
        for payment in ["p1", "p2", "p3"] {
            queue.paid(&paid(payment, "returned"));
        }
        assert_eq!(queue.settled("PAYER-1", "2026-06"), Decimal::MIN);
    }

    // 064-the-estate-among-others/SR-424
    #[test]
    fn a_holder_due_in_place_of_a_superseded_one_goes_before_the_month_behind_it() {
        let due = |reference: &str, kind| Due {
            reference: reference.into(),
            account: "PAYER-1".into(),
            kind,
            period: None,
            revision: None,
            valid_from: None,
            holder_digest: None,
            receivable: None,
            at: OffsetDateTime::UNIX_EPOCH,
        };
        let answer = |reference: &str, state| Answered {
            reference: reference.into(),
            state,
            status: None,
            reason: None,
            usage: None,
            at: OffsetDateTime::UNIX_EPOCH,
        };
        let head = |queue: &Queue| queue.heads().first().map(|h| h.due.reference.clone());
        let mut queue = Queue::default();
        queue.due(due("holder/1", Kind::Holder));
        queue.due(due("month/1", Kind::Month));
        queue.answered(answer("holder/1", State::Superseded));
        queue.due_instead("holder/1", due("holder/2", Kind::Holder));
        assert_eq!(head(&queue).as_deref(), Some("holder/2"));
        queue.answered(answer("holder/2", State::Accepted));
        // A holder that only became due later does not pass a refused month.
        queue.answered(answer("month/1", State::Refused));
        queue.due(due("holder/3", Kind::Holder));
        assert_eq!(head(&queue), None);
        queue.resent("month/1");
        assert_eq!(head(&queue).as_deref(), Some("month/1"));
    }

    #[test]
    fn a_reason_is_bounded_and_has_no_control_character() {
        let long = "a\u{1b}[31m\n".repeat(400);
        let kept = bounded(&long);
        assert_eq!(kept.chars().count(), REASON);
        assert!(!kept.chars().any(char::is_control));
    }
}
