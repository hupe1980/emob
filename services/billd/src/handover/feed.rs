//! The account system's feed, read by cursor. Two things are taken from it:
//! how a payer of an account emob leads wants bills delivered, and what was
//! paid for a line emob handed over. Everything else is ignored by name.

use std::sync::Mutex;

use emob_service::Actor;
use emob_service::estate::Delivery;
use emob_service::journal::{Journal, Personal};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use super::{System, lock};
use crate::{Books, Event};

const HOLDER_CHANGED: &str = "de.konto.holder.changed";
const PAYMENT_OUTCOME: &str = "de.konto.payment.outcome";

/// The states of `payment-outcome@1`.
const STATES: [&str; 5] = ["booked", "released", "paid_out", "set_off", "returned"];

/// The most pages one read follows.
const PAGES: usize = 10;

/// A payer changed in the account system's portal how bills reach them.
/// Party and address in the entry are not taken: the estate states those.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeliveryChange {
    /// The contract account.
    pub account: String,
    /// `post`, `email` or `portal`.
    pub channel: Delivery,
    /// The day the payer agreed to electronic bills `[UStG §14(1)]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consented_on: Option<String>,
    /// Where e-mail goes; it names the payer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<Personal<String>>,
    /// The account system's reference for the change.
    pub client_reference: String,
    /// When it was read.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

impl DeliveryChange {
    /// The address, unless it was erased.
    pub(crate) fn email(&self) -> Option<String> {
        self.email.clone().and_then(Personal::into_value)
    }
}

/// One settled charge of a payment outcome.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Payment {
    /// The account system's id of the payment.
    pub payment: String,
    /// The handed-over line it covers.
    pub charge: String,
    /// `booked`, `released`, `paid_out`, `set_off` or `returned`.
    pub state: String,
    /// The part of the line it covered: to the cent, never negative, at
    /// most the line.
    pub amount: String,
    /// The day of the outcome.
    pub on: String,
}

/// Why a feed entry was not taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// It is about an account emob does not lead.
    ForeignAccount,
    /// It names a charge emob did not hand over.
    UnknownCharge,
    /// Its type, or its content, is not one emob reads.
    UnknownType,
    /// The page was larger than emob reads.
    TooLarge,
}

/// A feed entry that was not taken.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Ignored {
    /// The entry's id.
    pub event: String,
    /// Its type.
    pub r#type: String,
    /// Why.
    pub why: Why,
}

fn text<'a>(value: &'a Value, name: &str) -> Option<&'a str> {
    value.get(name)?.as_str()
}

fn bounded(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(128).collect()
}

const DAY: &[time::format_description::BorrowedFormatItem<'static>] =
    time::macros::format_description!("[year]-[month]-[day]");

/// `YYYY-MM-DD`, as it is sent on.
fn day(text: &str) -> Option<String> {
    time::Date::parse(text, DAY).ok().map(|day| day.to_string())
}

/// An address `account-holder@1` can carry.
fn email(text: &str) -> bool {
    let plain = |part: &str| {
        !part.is_empty()
            && !part.contains(|c: char| c == '@' || c.is_whitespace() || c.is_control())
    };
    text.len() <= 254
        && text
            .rsplit_once('@')
            .is_some_and(|(local, domain)| plain(local) && plain(domain))
}

/// A delivery that can be sent back in a holder as it is: `email` with its
/// address, a consent that is a day and not on `post`. `peppol` is never
/// chosen in the portal, and no id is kept for it.
fn delivery(data: &Value, account: &str, now: OffsetDateTime) -> Option<DeliveryChange> {
    let stated = &data["delivery"];
    let channel = text(stated, "channel")
        .and_then(Delivery::parse)
        .filter(|channel| *channel != Delivery::Peppol)?;
    let address = match data["contact"].get("email") {
        None => None,
        Some(address) => Some(address.as_str().filter(|a| email(a))?),
    };
    let consented_on = match stated.get("consented_on") {
        None => None,
        Some(on) => Some(on.as_str().and_then(day)?),
    };
    if (channel == Delivery::Email && address.is_none())
        || (channel == Delivery::Post && consented_on.is_some())
    {
        return None;
    }
    Some(DeliveryChange {
        account: account.to_owned(),
        channel,
        consented_on,
        email: address.map(|address| Personal::new(account, address.to_owned())),
        client_reference: bounded(text(data, "client_reference").unwrap_or_default()),
        at: now,
    })
}

/// A settled part as `payment-outcome@1` states it: euro, to the cent, never
/// negative and at most the line's `gross`. Its canonical text.
fn part(stated: &Value, gross: Decimal) -> Option<String> {
    let value = text(stated, "value")?;
    let amount: Decimal = value
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'.')
        .then(|| value.parse().ok())??;
    (text(stated, "currency") == Some("EUR") && amount.scale() <= 2 && amount <= gross)
        .then(|| format!("{amount:.2}"))
}

fn cursor(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) => Some(bounded(text)),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

impl System {
    /// The facts one entry gives.
    fn entry(&self, state: &crate::Billd, entry: &Value, now: OffsetDateTime) -> Vec<Event> {
        let id = bounded(text(entry, "id").unwrap_or_default());
        let kind = bounded(text(entry, "type").unwrap_or_default());
        let ignored = |why| {
            vec![Event::FeedIgnored(Ignored {
                event: id.clone(),
                r#type: kind.clone(),
                why,
            })]
        };
        let Some(data) = entry.get("data") else {
            return ignored(Why::UnknownType);
        };
        match kind.as_str() {
            HOLDER_CHANGED => {
                let account = text(data, "holder").and_then(|h| h.strip_prefix("emob:holder/"));
                let Some(account) = account.filter(|a| self.holders.leads(a)) else {
                    return ignored(Why::ForeignAccount);
                };
                match delivery(data, account, now) {
                    Some(change) => vec![Event::DeliveryChanged(change)],
                    None => ignored(Why::UnknownType),
                }
            }
            PAYMENT_OUTCOME => {
                if !text(data, "account").is_some_and(|a| self.holders.leads(a)) {
                    return ignored(Why::ForeignAccount);
                }
                let outcome = text(data, "state").filter(|state| STATES.contains(state));
                let (Some(payment), Some(outcome), Some(on)) = (
                    text(data, "payment"),
                    outcome,
                    text(data, "on").and_then(day),
                ) else {
                    return ignored(Why::UnknownType);
                };
                let parts = data["settled"].as_array().map_or(&[][..], Vec::as_slice);
                let mut facts = Vec::new();
                for settled in parts {
                    let known = text(settled, "charge").and_then(|charge| {
                        Some((charge, state.retail.handed_over(&self.provider, charge)?))
                    });
                    let Some((charge, gross)) = known else {
                        return ignored(Why::UnknownCharge);
                    };
                    // An amount that is none is never journalled, nor folded.
                    let Some(amount) = part(&settled["amount"], gross) else {
                        return ignored(Why::UnknownType);
                    };
                    let payment = Payment {
                        payment: bounded(payment),
                        charge: charge.to_owned(),
                        state: outcome.to_owned(),
                        amount,
                        on: on.clone(),
                    };
                    // A page read twice reports nothing twice.
                    if !state.retail.handovers.was_reported(&payment) {
                        facts.push(Event::PaymentReported(payment));
                    }
                }
                if parts.is_empty() {
                    return ignored(Why::UnknownCharge);
                }
                facts
            }
            _ => ignored(Why::UnknownType),
        }
    }
}

/// Read the feed from the journalled cursor, a bounded number of pages.
pub async fn read<J: Journal>(books: &Mutex<Books<J>>, system: &System, now: OffsetDateTime) {
    for _ in 0..PAGES {
        let (after, blocked) = {
            let books = lock(books);
            let queue = &books.state().retail.handovers;
            (
                queue.cursor.clone().unwrap_or_else(|| "0".to_owned()),
                queue.blocked,
            )
        };
        let Some(reply) = system.receiver.feed(&after).await else {
            return;
        };
        let record = |facts: Vec<Event>| {
            let mut books = lock(books);
            for fact in facts {
                if let Err(error) = books.retail(&Actor::Timer, fact, "feed") {
                    tracing::error!(%error, "a feed entry could not be recorded");
                    return false;
                }
            }
            true
        };
        let page: Option<Value> = serde_json::from_str(&reply.text).ok();
        let next = page.as_ref().and_then(|page| cursor(page.get("next")));
        match reply.status {
            // The entries after the cursor are gone: go on where the feed says.
            410 => {
                let Some(after) = next else { return };
                tracing::warn!(%after, "the account system's feed no longer holds what was not read");
                if !record(vec![Event::FeedRead { after }]) {
                    return;
                }
            }
            200 if reply.cut => {
                // The cursor stays: nothing of a page that was not read whole is taken.
                if !blocked {
                    tracing::error!(%after, "a feed page is larger than 1 MiB and was not read");
                    record(vec![Event::FeedIgnored(Ignored {
                        event: String::new(),
                        r#type: String::new(),
                        why: Why::TooLarge,
                    })]);
                }
                return;
            }
            200 => {
                let entries = page
                    .as_ref()
                    .and_then(|page| page["events"].as_array())
                    .map_or(&[][..], Vec::as_slice);
                let mut facts: Vec<Event> = {
                    let books = lock(books);
                    entries
                        .iter()
                        .flat_map(|entry| system.entry(books.state(), entry, now))
                        .collect()
                };
                let Some(next) = next.filter(|next| *next != after) else {
                    return;
                };
                facts.push(Event::FeedRead { after: next });
                if !record(facts) || entries.is_empty() {
                    return;
                }
            }
            status => {
                tracing::debug!(status, "the account system's feed was not read");
                return;
            }
        }
    }
}
