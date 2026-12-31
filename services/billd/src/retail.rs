//! Retail months. A clerk closes a month; the account system issues its bill.

mod adjustment;
mod calculation;
mod customer;
mod http;
mod withdrawal;
pub use adjustment::Credit;
pub(crate) use http::router;

use std::collections::{BTreeMap, BTreeSet};

use emob_billing::handover;
use emob_billing::invoice::Invoice;
use emob_core::{Currency, Money, PartyId, TimeZone};
use emob_service::estate::{RetailAccount, RetailOffer};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::{Date, Month, OffsetDateTime};

/// Evidence attached to a CDR received by the private billing receiver.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// Captured agreement, empty on an ordinary card.
    pub agreement: String,
    /// Full retail offer digest at authorization.
    pub reference: String,
    /// Contract carried by the same signed delivery.
    pub emaid: String,
}

#[derive(Deserialize)]
struct Profile {
    account: RetailAccount,
    agreements: Vec<Agreement>,
}

#[derive(Deserialize)]
struct Agreement {
    #[serde(rename = "agreement")]
    id: String,
    emaid: String,
    account: String,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    ended_at: Option<OffsetDateTime>,
    offer: RetailOffer,
}

/// One billed item of a month, at its agreed gross; negative for energy fed back.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Line {
    /// The handed-over line's reference, once the revision is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    kind: String,
    agreement: String,
    /// The agreement's section key on the account.
    section: String,
    source: String,
    offer: String,
    description: String,
    /// `sha256:<hex>` over what the line was rated from.
    evidence: String,
    net: String,
    tax: String,
    gross: String,
    /// For a charge at a partner CPO's point: that CPO, and what its own record
    /// says the charge came to, gross where it states a tax.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpo_net: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cpo_gross: Option<String>,
    /// What was credited on the same item in the close before this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    credited: Option<Carried>,
}

/// Credits a re-close carries onto an item's new line.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Carried {
    /// The line of the close before.
    line: String,
    /// Gross, to the cent.
    amount: String,
}

/// An agreement's section of the bill.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Section {
    pub(crate) key: String,
    pub(crate) agreement: String,
    /// The offer's name.
    pub(crate) title: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Hold {
    source: String,
    reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Summary {
    account: String,
    period: String,
    state: String,
    review: Option<String>,
    /// 1 for the first close, one more for each re-close.
    revision: Option<u32>,
    currency: Currency,
    /// The VAT rate as a fraction, `0.19`.
    tax_rate: String,
    net: String,
    tax: String,
    gross: String,
    rounding: String,
    payable: String,
    /// What the account's cars fed back earned, positive: its lines are
    /// negative, carry no VAT and are in `payable` and in no other sum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fed_back: Option<String>,
    lines: Vec<Line>,
    /// The sections the lines are shown under.
    #[serde(default)]
    sections: Vec<Section>,
    withheld: Vec<Hold>,
    /// Partner records not billed this month, each with its reason. Unlike
    /// `withheld`, they do not stop the month: a partner's claim is not this
    /// provider's charge until its evidence holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    set_aside: Vec<Hold>,
}

impl Summary {
    fn empty(account: &str, period: &str) -> Self {
        Self {
            account: account.to_owned(),
            period: period.to_owned(),
            state: "held".into(),
            review: None,
            revision: None,
            currency: Currency::EUR,
            tax_rate: String::new(),
            net: money(Decimal::ZERO),
            tax: money(Decimal::ZERO),
            gross: money(Decimal::ZERO),
            rounding: money(Decimal::ZERO),
            payable: money(Decimal::ZERO),
            fed_back: None,
            lines: Vec::new(),
            sections: Vec::new(),
            withheld: Vec::new(),
            set_aside: Vec::new(),
        }
    }
    fn set_aside(&mut self, source: &str, reason: &str) {
        self.set_aside.push(Hold {
            source: source.to_owned(),
            reason: reason.to_owned(),
        });
    }

    fn hold(&mut self, source: &str, reason: &str) {
        self.withheld.push(Hold {
            source: source.to_owned(),
            reason: reason.to_owned(),
        });
    }

    /// The month as the lines an account system bills, or nothing for a
    /// summary this build did not write.
    fn handed_over(&self, revision: u32) -> Option<Vec<handover::Line>> {
        let period = Period::parse(&self.period)?;
        let items = self
            .lines
            .iter()
            .map(|line| {
                Some(handover::Item {
                    product: match (line.kind.as_str(), &line.cpo) {
                        ("monthly", _) => handover::Product::Fee,
                        ("feed_back", _) => handover::Product::FeedBack,
                        (_, Some(_)) => handover::Product::Roaming,
                        _ => handover::Product::Charging,
                    },
                    source: line.source.clone(),
                    agreement: line.agreement.clone(),
                    section: line.section.clone(),
                    gross: line.gross.parse().ok()?,
                    description: line.description.clone(),
                    evidence: line.evidence.clone(),
                })
            })
            .collect::<Option<Vec<_>>>()?;
        Some(handover::lines(&handover::Month {
            account: &self.account,
            period: &self.period,
            revision,
            service: (period.start, period.end()),
            tax_rate: self.tax_rate.parse().ok()?,
            items: &items,
        }))
    }
}

fn money(amount: Decimal) -> String {
    format!(
        "{:.2}",
        Money::new(amount, Currency::EUR)
            .round_to_minor_unit()
            .amount()
    )
}

/// A closed retail month: what the payer owes, as a clerk confirmed it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Closed {
    provider: PartyId,
    pub(crate) revision: u32,
    summary: Summary,
    content: String,
    confirmation: String,
    confirmed_by: emob_service::Actor,
    /// The close's instant: the `time` of every event handed over for it.
    #[serde(with = "time::serde::rfc3339")]
    pub(crate) at: OffsetDateTime,
}

impl Closed {
    /// The bill-to account: whom the month names.
    pub(crate) fn account(&self) -> &str {
        &self.summary.account
    }

    pub(crate) fn period(&self) -> &str {
        &self.summary.period
    }

    /// What the payer owes for the month.
    pub(crate) fn payable(&self) -> Decimal {
        self.summary.payable.parse().unwrap_or_default()
    }

    /// The month's lines, as they were handed over.
    pub(crate) fn lines(&self) -> Vec<handover::Line> {
        self.summary.handed_over(self.revision).unwrap_or_default()
    }

    /// The lines that carry the credits of the close before.
    pub(crate) fn carried(&self) -> Vec<handover::Line> {
        let credited: Vec<_> = self
            .summary
            .lines
            .iter()
            .zip(self.lines())
            .filter_map(|(shown, line)| Some((line, shown.credited.as_ref()?.amount.parse().ok()?)))
            .collect();
        handover::carried(&credited)
    }

    /// The sections its lines are shown under.
    pub(crate) fn sections(&self) -> &[Section] {
        &self.summary.sections
    }
}

/// An agreement's section key on its account, given once.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SectionKey {
    pub(crate) account: String,
    pub(crate) agreement: String,
    pub(crate) key: String,
}

#[derive(Default, Debug)]
pub(crate) struct Ledger {
    /// Every close of a month in order; the last one stands.
    months: BTreeMap<(String, String), Vec<Closed>>,
    /// Closes per month, counted from facts an erasure leaves.
    revisions: BTreeMap<(String, String), u32>,
    /// Per account, its agreements' section keys in the order they were given.
    sections: BTreeMap<String, Vec<(String, String)>>,
    credits: adjustment::Credits,
    pub(crate) handovers: crate::handover::Queue,
    agreement_receipts: BTreeMap<String, BTreeSet<(OffsetDateTime, String)>>,
    // A partner's records by the authorization reference emob gave it.
    roamed_receipts: BTreeMap<String, BTreeSet<(OffsetDateTime, String)>>,
}

impl Ledger {
    pub(crate) fn apply(&mut self, month: Option<Closed>, sections: Vec<SectionKey>) {
        for SectionKey {
            account,
            agreement,
            key,
        } in sections
        {
            self.sections
                .entry(account)
                .or_default()
                .push((agreement, key));
        }
        if let Some(month) = month {
            for line in &month.summary.lines {
                if let (Some(reference), Some(credited)) = (&line.reference, &line.credited) {
                    self.credits.carry(reference, credited);
                }
            }
            self.months
                .entry((month.account().to_owned(), month.period().to_owned()))
                .or_default()
                .push(month);
        }
    }

    /// A handover became due; a month's counts as its close.
    pub(crate) fn due(&mut self, due: crate::handover::Due) {
        if let (Some(period), Some(revision)) = (&due.period, due.revision)
            && due.kind == crate::handover::Kind::Month
        {
            self.revisions
                .insert((due.account.clone(), period.clone()), revision);
        }
        self.handovers.due(due);
    }

    pub(crate) fn index_receipt(&mut self, binding: &Binding, end: OffsetDateTime, key: String) {
        self.agreement_receipts
            .entry(binding.agreement.clone())
            .or_default()
            .insert((end, key));
    }

    pub(crate) fn index_roamed(&mut self, reference: &str, end: OffsetDateTime, key: String) {
        self.roamed_receipts
            .entry(reference.to_owned())
            .or_default()
            .insert((end, key));
    }

    /// The account's section keys, in the order they were given.
    pub(crate) fn sections(&self, account: &str) -> &[(String, String)] {
        self.sections.get(account).map_or(&[], Vec::as_slice)
    }

    /// How often the month was closed.
    fn revision(&self, account: &str, period: &str) -> u32 {
        self.revisions
            .get(&(account.to_owned(), period.to_owned()))
            .copied()
            .unwrap_or(0)
    }

    /// One close of a month; the last one without `revision`.
    pub(crate) fn month(
        &self,
        provider: &PartyId,
        account: &str,
        period: &str,
        revision: Option<u32>,
    ) -> Option<&Closed> {
        let closes = self.months.get(&(account.to_owned(), period.to_owned()))?;
        match revision {
            Some(revision) => closes.iter().find(|month| month.revision == revision),
            None => closes.last(),
        }
        .filter(|month| &month.provider == provider)
    }

    /// The handed-over line `reference` names, in the close that stands.
    fn line(
        &self,
        provider: &PartyId,
        account: &str,
        period: &str,
        reference: &str,
    ) -> Option<(&Closed, handover::Line)> {
        let month = self.month(provider, account, period, None)?;
        let line = month
            .lines()
            .into_iter()
            .find(|line| line.reference == reference)?;
        Some((month, line))
    }

    /// The amount of the line or credit `reference` names, unsigned, if
    /// emob handed it over.
    pub(crate) fn handed_over(&self, provider: &PartyId, reference: &str) -> Option<Decimal> {
        let mut parts = reference.rsplitn(3, '/');
        let (_, period, account) = (parts.next()?, parts.next()?, parts.next()?);
        self.months
            .get(&(account.to_owned(), period.to_owned()))
            .into_iter()
            .flatten()
            .filter(|month| &month.provider == provider)
            .flat_map(|month| month.lines().into_iter().chain(month.carried()))
            .find(|line| line.reference == reference)
            .map(|line| line.gross.abs())
            .or_else(|| self.credits.amount(reference))
    }

    /// Put the credits given on `previous` on the lines that bill the same
    /// items again, or hold the re-close naming each one it has no room for.
    fn carry(&self, previous: &Closed, summary: &mut Summary) {
        for (given_on, line) in previous.summary.lines.iter().zip(previous.lines()) {
            let credited = self.credits.credited(&line.reference);
            if credited <= Decimal::ZERO {
                continue;
            }
            let again = summary.lines.iter_mut().find(|new| {
                (&new.kind, &new.source, &new.agreement)
                    == (&given_on.kind, &given_on.source, &given_on.agreement)
                    && new
                        .gross
                        .parse()
                        .is_ok_and(|gross: Decimal| credited <= gross)
            });
            if let Some(again) = again {
                again.credited = Some(Carried {
                    line: line.reference,
                    amount: money(credited),
                });
            } else {
                summary.hold(&given_on.source, "credit_not_carried");
                "held".clone_into(&mut summary.state);
            }
        }
    }

    /// A month's lines with what stands on each after its credits.
    pub(crate) fn standing(&self, month: &Closed) -> Vec<(handover::Line, Decimal)> {
        month
            .lines()
            .into_iter()
            .map(|line| {
                let left = line.gross - self.credits.credited(&line.reference);
                (line, left)
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
struct Period {
    start: Date,
    next: Date,
}

impl Period {
    fn parse(value: &str) -> Option<Self> {
        if value.len() != 7
            || value.as_bytes()[4] != b'-'
            || !value
                .bytes()
                .take(4)
                .chain(value.bytes().skip(5))
                .all(|b| b.is_ascii_digit())
        {
            return None;
        }
        let year: i32 = value[..4].parse().ok()?;
        if !(1..=9998).contains(&year) {
            return None;
        }
        let month = Month::try_from(value[5..].parse::<u8>().ok()?).ok()?;
        let start = Date::from_calendar_date(year, month, 1).ok()?;
        let next =
            Date::from_calendar_date(year + i32::from(month == Month::December), month.next(), 1)
                .ok()?;
        Some(Self { start, next })
    }
    fn end(self) -> Date {
        self.next
            .previous_day()
            .expect("a calendar month follows its first day")
    }
    /// The month's first instant and the next month's, on `zone`'s clocks.
    fn bounds(self, zone: &TimeZone) -> (OffsetDateTime, OffsetDateTime) {
        let midnight = |day: Date| {
            zone.instant_at(day, time::Time::MIDNIGHT)
                .unwrap_or_else(|| day.midnight().assume_utc())
        };
        (midnight(self.start), midnight(self.next))
    }
}
