//! Cancel an issued partner invoice, and issue it again.
//!
//! An issued invoice is never changed. A mistake is put right by a cancellation
//! in full, a document of its own that refers to the invoice specifically and
//! unambiguously `[UStDV §31(5)]`, and, where it is still owed, by a new
//! invoice from the records as they stand now. Both numbers come from the
//! series, and both documents are one fact of the journal.
//!
//! `Cases` knows which record is billed on which invoice and which record
//! corrects which. A record that corrects one already invoiced is not billed on
//! its own: it opens a proposal to cancel that invoice, which a person confirms
//! or dismisses. An agent may prepare a proposal and never issues.

pub mod agent;
pub(crate) mod http;

pub use http::Item;

use std::collections::{BTreeMap, BTreeSet};

use emob_billing::invoice::{Cancelled, Invoice};
use emob_service::Actor;
use emob_service::journal::Journal;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::daemon::Estate;
use crate::{Billd, Books, Event, Issued};

/// The longest reason on a cancellation, in characters.
pub const REASON_LIMIT: usize = 500;

/// The most sessions a preview names.
const CHANGES: usize = 100;

/// The number on a document that is only a draft.
const DRAFT: [&str; 2] = ["ENTWURF-1", "ENTWURF-2"];

/// Why a cancellation is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// A field breaks its rule.
    #[error("{0}")]
    Invalid(&'static str),
    /// The agent may not do this: its signature does not count, its manifest does
    /// not grant it or changed, or a person paused it.
    #[error("the agent may not do this: {0}")]
    Agent(&'static str),
    /// The agent is past its calls of this hour.
    #[error("too many calls in this hour")]
    Busy,
    /// No such invoice.
    #[error("there is no such invoice")]
    NotFound,
    /// An invoice is cancelled at most once.
    #[error("the invoice is already cancelled by {0}")]
    AlreadyCancelled(String),
    /// A cancellation is not cancelled.
    #[error("a cancellation cannot be cancelled")]
    IsACancellation,
    /// Another proposal of an agent stands.
    #[error("an agent's proposal already stands for this invoice")]
    AlreadyProposed,
    /// A person dismissed it, and nothing changed since.
    #[error("a person dismissed this, and no record on the invoice changed since")]
    Dismissed,
    /// Something changed since the preview.
    #[error("something changed since the preview: read it again")]
    Changed,
    /// The documents cannot be built.
    #[error("{0}")]
    NotBillable(String),
    /// The books are halted, or the journal refused.
    #[error("the books take nothing now")]
    Unavailable,
}

impl Refusal {
    /// The stable name of the refusal.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid",
            Self::Agent(reason) => reason,
            Self::Busy => "busy",
            Self::NotFound => "not_found",
            Self::AlreadyCancelled(_) => "already_cancelled",
            Self::IsACancellation => "is_a_cancellation",
            Self::AlreadyProposed => "already_proposed",
            Self::Dismissed => "dismissed",
            Self::Changed => "changed",
            Self::NotBillable(_) => "not_billable",
            Self::Unavailable => "unavailable",
        }
    }
}

/// What a person or an agent asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Why; it is printed on the cancellation.
    pub reason: String,
    /// Whether a new invoice is issued from the records as they stand.
    pub reissue: bool,
}

impl Request {
    /// # Errors
    ///
    /// [`Refusal::Invalid`] for a reason that is empty, too long or not plain text.
    pub(crate) fn checked(mut self) -> Result<Self, Refusal> {
        self.reason = self.reason.trim().to_owned();
        let length = self.reason.chars().count();
        if length == 0 || length > REASON_LIMIT || self.reason.chars().any(char::is_control) {
            return Err(Refusal::Invalid(
                "a reason has 1 to 500 characters and no line break",
            ));
        }
        Ok(self)
    }
}

/// A cancellation an agent prepared. It issues nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prepared {
    /// Which agent.
    pub by: Actor,
    /// The agent's case.
    pub case: String,
    /// The reason it offers.
    pub reason: String,
    /// Whether it proposes a new invoice.
    pub reissue: bool,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
}

/// The new invoice of a cancelled one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reissued {
    /// The closing it is issued for.
    pub period: String,
    /// The document.
    pub invoice: Box<Invoice>,
    /// The records it bills.
    pub records: Vec<String>,
    /// The specification it is issued in.
    pub specification: emob_billing::Specification,
    /// Its XML syntax.
    pub delivery_syntax: emob_billing::Syntax,
}

/// An invoice cancelled in full, with the one issued in its place.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Cancellation {
    /// The invoice cancelled.
    pub number: String,
    /// The review it was confirmed with.
    pub review: String,
    /// The cancellation document.
    pub cancellation: Box<Invoice>,
    /// The invoice in its place.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reissued: Option<Reissued>,
    /// The subscribers both events are owed to.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owed_to: Vec<String>,
    /// The original's handover the account system had refused: neither it nor
    /// the cancellation goes there again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<crate::handover::Answered>,
    /// The handovers now due.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub due: Vec<crate::handover::Due>,
}

/// Which record is billed where, which corrects which, and what is proposed.
#[derive(Debug, Default)]
pub(crate) struct Cases {
    /// The invoice in force that bills a record.
    on: BTreeMap<String, String>,
    /// Which record took a record's place: one line per session, in the order
    /// the corrections came in.
    corrected_by: BTreeMap<String, String>,
    /// The same the other way.
    corrects: BTreeMap<String, String>,
    /// Records whose invoice was cancelled for good: not billed again.
    withdrawn: BTreeSet<String>,
    /// Invoices that may have a proposal: a record on them was corrected, or an
    /// agent prepared one.
    open: BTreeSet<String>,
    prepared: BTreeMap<String, Prepared>,
    /// What a dismissed proposal stood on, by invoice.
    dismissed: BTreeMap<String, String>,
}

impl Cases {
    pub(crate) fn billed(&mut self, record: &str, number: &str) {
        self.on.insert(record.to_owned(), number.to_owned());
    }

    /// The record that stands for `key` now: itself, or its last correction.
    pub(crate) fn head<'a>(&'a self, key: &'a str) -> &'a str {
        let mut at = key;
        while let Some(next) = self.corrected_by.get(at) {
            at = next;
        }
        at
    }

    /// `by` takes the place of what stands for `record`.
    fn correct(&mut self, record: &str, by: &str) {
        let standing = self.head(record).to_owned();
        // A pair that corrects each other corrects nothing.
        if standing == by || self.head(by) == standing || self.corrects.contains_key(by) {
            return;
        }
        self.corrects.insert(by.to_owned(), standing.clone());
        self.corrected_by.insert(standing, by.to_owned());
    }

    /// Everything `key` stands for or was corrected by, the head first.
    fn line(&self, key: &str) -> Vec<String> {
        let mut line = vec![self.head(key).to_owned()];
        while let Some(before) = line.last().and_then(|at| self.corrects.get(at)) {
            line.push(before.clone());
        }
        line
    }
}

/// A record on an invoice that a later record corrects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Correction {
    /// The record billed.
    pub record: String,
    /// The one that corrects it.
    pub by: String,
}

/// A standing proposal to cancel an invoice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    /// Its id: the digest of the invoice and its records as they stand.
    pub id: String,
    /// The records corrected since.
    pub corrections: Vec<Correction>,
    /// What an agent prepared.
    pub prepared: Option<Prepared>,
}

/// Net, tax and total, signed as money the partner owes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Sums {
    /// BT-109.
    pub net: String,
    /// BT-110.
    pub tax: String,
    /// BT-115.
    pub total: String,
    /// How many sessions.
    pub sessions: i64,
}

/// A session whose net changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Change {
    /// The record billed.
    pub record: String,
    /// The record that corrects it.
    pub by: Option<String>,
    /// Its net on the original.
    pub before: String,
    /// Its net on the new invoice; nothing where that does not carry it.
    pub after: Option<String>,
}

/// What a cancellation would issue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    /// The invoice to cancel.
    pub number: String,
    /// Whose it is.
    pub partner: String,
    /// ISO 4217.
    pub currency: String,
    /// Whether a new invoice is issued.
    pub reissue: bool,
    /// The date both documents would carry.
    pub issued_on: String,
    /// What was invoiced.
    pub original: Sums,
    /// What the cancellation takes back.
    pub cancellation: Sums,
    /// The new invoice.
    pub invoice: Option<Sums>,
    /// What the partner owes more, or less, afterwards.
    pub difference: Sums,
    /// The sessions that change, at most 100.
    pub changes: Vec<Change>,
    /// How many more change.
    pub changes_omitted: usize,
    /// What else differs on the new invoice.
    pub terms: Vec<&'static str>,
}

/// The two documents, and the closing the second is issued for.
pub(crate) struct Documents {
    pub cancellation: Invoice,
    pub reissued: Option<Reissued>,
}

fn sums(invoice: &Invoice) -> [Decimal; 3] {
    [
        invoice.taxable_total().amount(),
        invoice.tax_total().amount(),
        invoice.payable_total().amount(),
    ]
}

fn shown(amounts: [Decimal; 3], sessions: usize, sign: i64, digits: u32) -> Sums {
    let [net, tax, total] = amounts.map(|amount| money(amount * Decimal::from(sign), digits));
    Sums {
        net,
        tax,
        total,
        sessions: i64::try_from(sessions).unwrap_or(i64::MAX),
    }
}

fn money(amount: Decimal, digits: u32) -> String {
    let mut amount = amount.round_dp(digits);
    // No "-0.00".
    if amount.is_zero() {
        amount = Decimal::ZERO;
    }
    format!("{amount:.0$}", digits as usize)
}

/// What an invoice charges for each record, net, bounds included.
fn per_record(invoice: &Invoice) -> BTreeMap<String, Decimal> {
    let mut nets: BTreeMap<String, Decimal> = BTreeMap::new();
    for line in &invoice.lines {
        if let Some(key) = &line.cdr {
            *nets.entry(key.to_string()).or_default() += line.net;
        }
    }
    for bound in &invoice.adjustments {
        *nets.entry(bound.cdr.to_string()).or_default() += bound.kind.sign() * bound.amount;
    }
    nets
}

/// `03.08.2026`, as a German document writes a date.
fn german(day: time::Date) -> String {
    format!(
        "{:02}.{:02}.{:04}",
        day.day(),
        u8::from(day.month()),
        day.year()
    )
}

fn digest(value: &impl Serialize) -> String {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    hex::encode(Sha256::digest(bytes))
}

impl Billd {
    /// Take in that `key` corrects `corrects`, where it says so, and put the
    /// session's records where they belong.
    pub(crate) fn placed(&mut self, key: &str, corrects: Option<&str>) {
        if let Some(record) = corrects {
            self.cases.correct(record, key);
        }
        self.settle(key);
    }

    /// Of one session's records only the last correction is open for billing,
    /// and none while an invoice in force bills one of them, or after its
    /// invoice was cancelled for good.
    pub(crate) fn settle(&mut self, key: &str) {
        let line = self.cases.line(key);
        let mut taken = false;
        for (position, record) in line.iter().enumerate() {
            self.close_record(record);
            let on = self.cases.on.get(record).cloned();
            taken |= on.is_some() || self.cases.withdrawn.contains(record);
            if position > 0
                && let Some(number) = on
            {
                self.cases.open.insert(number);
            }
        }
        if !taken && let Some(received) = self.received.get(&line[0]) {
            self.unbilled
                .entry(received.period.clone())
                .or_default()
                .insert(line[0].clone());
        }
    }

    /// An invoice that can still be cancelled.
    pub(crate) fn cancellable(&self, number: &str) -> Result<&Issued, Refusal> {
        let document = self.issued(number).ok_or(Refusal::NotFound)?;
        if document.invoice.kind.is_credit_note() {
            return Err(Refusal::IsACancellation);
        }
        if let Some(by) = &document.cancelled_by {
            return Err(Refusal::AlreadyCancelled(by.clone()));
        }
        Ok(document)
    }

    /// The digest of an invoice's records as they stand.
    fn basis(&self, document: &Issued) -> String {
        let records: Vec<_> = document
            .records
            .iter()
            .map(|record| (record, self.cases.head(record)))
            .collect();
        digest(&("cancellation-basis/1", &document.invoice.number, records))
    }

    fn corrections(&self, document: &Issued) -> Vec<Correction> {
        document
            .records
            .iter()
            .map(|record| (record, self.cases.head(record)))
            .filter(|(record, by)| record != by)
            .map(|(record, by)| Correction {
                record: record.clone(),
                by: by.to_owned(),
            })
            .collect()
    }

    /// The proposal that stands for an invoice.
    #[must_use]
    pub fn proposal(&self, number: &str) -> Option<Proposal> {
        let document = self.cancellable(number).ok()?;
        let id = self.basis(document);
        let prepared = self.cases.prepared.get(number).cloned();
        let corrections = self.corrections(document);
        let dismissed = self.cases.dismissed.get(number) == Some(&id);
        (prepared.is_some() || (!corrections.is_empty() && !dismissed)).then_some(Proposal {
            id,
            corrections,
            prepared,
        })
    }

    /// Every standing proposal, by invoice number.
    pub fn proposals(&self) -> impl Iterator<Item = (&Issued, Proposal)> {
        self.cases
            .open
            .iter()
            .filter_map(|number| Some((self.issued(number)?, self.proposal(number)?)))
    }

    /// The records a new invoice in place of `original` bills: each as it
    /// stands now, still owed by the same partner and on no other invoice.
    fn standing(&self, original: &Issued) -> Vec<String> {
        let partner = original.closes().map(|(partner, _)| partner);
        let mut seen = BTreeSet::new();
        original
            .records
            .iter()
            .map(|record| self.cases.head(record))
            .filter(|head| {
                self.cases
                    .on
                    .get(*head)
                    .is_none_or(|number| *number == original.invoice.number)
            })
            .filter(|head| {
                self.received
                    .get(*head)
                    .is_some_and(|received| Some(&received.partner) == partner.as_ref())
            })
            .filter(|head| seen.insert(*head))
            .map(str::to_owned)
            .collect()
    }

    /// Build the cancellation of `original` and, where asked, the invoice in
    /// its place, under the two `numbers`.
    fn drawn_up(
        &self,
        estate: &Estate,
        original: &Issued,
        request: &Request,
        issued_on: time::Date,
        numbers: [&str; 2],
    ) -> Result<Documents, Refusal> {
        let unbillable =
            |error: emob_billing::BillingError| Refusal::NotBillable(error.to_string());
        let before = &original.invoice;
        let named = format!(
            "Rechnung {} vom {}",
            before.number,
            german(before.issued_on)
        );
        let cancellation = before
            .cancellation(
                numbers[0],
                issued_on,
                format!("Storno der {named}: {}", request.reason),
            )
            .map_err(unbillable)?;
        emob_billing::en16931::write(
            &cancellation,
            original.specification,
            original.delivery_syntax,
        )
        .map_err(unbillable)?;
        if !request.reissue {
            return Ok(Documents {
                cancellation,
                reissued: None,
            });
        }
        let unknown = || Refusal::NotBillable("its partner is no longer in the estate".to_owned());
        let (partner, month) = original.closes().ok_or_else(unknown)?;
        let (year, month) = crate::month_of(month).ok_or_else(unknown)?;
        let partner = estate
            .partners
            .iter()
            .find(|p| p.party == partner)
            .ok_or_else(unknown)?;
        let closing = crate::daemon::closing(estate, partner, year, month, issued_on);
        let records = self.standing(original);
        let invoice = self
            .document(
                numbers[1],
                &closing,
                &records,
                Some(Cancelled {
                    number: before.number.clone(),
                    issued_on: before.issued_on,
                }),
                Some(format!("Ersetzt {named}, storniert mit {}", numbers[0])),
            )
            .map_err(|error| match error {
                emob_billing::BillingError::NoLines => Refusal::NotBillable(
                    "no session with a price is left on it: cancel it without a new invoice"
                        .to_owned(),
                ),
                other => unbillable(other),
            })?;
        let (period, _) = self.next_closing(&crate::period_key(&partner.party, year, month));
        Ok(Documents {
            cancellation,
            reissued: Some(Reissued {
                period,
                invoice: Box::new(invoice),
                records,
                specification: closing.specification,
                delivery_syntax: self.delivery_syntax,
            }),
        })
    }

    /// What cancelling `number` would issue on `today`, and the digest a
    /// confirmation has to carry: over who asks, what for, and both documents.
    ///
    /// # Errors
    ///
    /// [`Refusal`] for an invoice that cannot be cancelled, or a new invoice
    /// that cannot be built.
    pub fn preview(
        &self,
        estate: &Estate,
        by: &Actor,
        number: &str,
        request: &Request,
        today: time::Date,
    ) -> Result<(Preview, String), Refusal> {
        let original = self.cancellable(number)?;
        let issued_on = today.max(original.invoice.issued_on);
        let documents = self.drawn_up(estate, original, request, issued_on, DRAFT)?;
        let review = digest(&(
            "cancellation-review/1",
            by,
            request,
            self.basis(original),
            &documents.cancellation,
            &documents.reissued,
        ));
        Ok((
            self.compared(original, request, issued_on, &documents),
            review,
        ))
    }

    fn compared(
        &self,
        original: &Issued,
        request: &Request,
        issued_on: time::Date,
        documents: &Documents,
    ) -> Preview {
        let before = &original.invoice;
        let digits = before.currency.minor_unit_digits();
        let after = documents.reissued.as_ref();
        let sessions = before.records().len();
        let was = sums(before);
        let now = after.map_or([Decimal::ZERO; 3], |r| sums(&r.invoice));
        let kept = after.map_or(0, |r| r.invoice.records().len());
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        let difference = Sums {
            net: money(now[0] - was[0], digits),
            tax: money(now[1] - was[1], digits),
            total: money(now[2] - was[2], digits),
            sessions: count(kept) - count(sessions),
        };
        let mut changes = Vec::new();
        if let Some(after) = after {
            let (old, new) = (per_record(before), per_record(&after.invoice));
            for record in &original.records {
                let head = self.cases.head(record);
                let was = old.get(record).copied().unwrap_or_default();
                let now = after
                    .records
                    .iter()
                    .any(|r| r == head)
                    .then(|| new.get(head).copied().unwrap_or_default());
                // The rounding of a VAT group may land on another of its lines.
                let rounding = Decimal::new(1, digits);
                let same = now.is_some_and(|now| (now - was).abs() <= rounding);
                if !same || head != record {
                    changes.push(Change {
                        record: record.clone(),
                        by: (head != record).then(|| head.to_owned()),
                        before: money(was, digits),
                        after: now.map(|amount| money(amount, digits)),
                    });
                }
            }
        }
        let changes_omitted = changes.len().saturating_sub(CHANGES);
        changes.truncate(CHANGES);
        Preview {
            number: before.number.clone(),
            partner: original
                .closes()
                .map(|(partner, _)| partner.to_string())
                .unwrap_or_default(),
            currency: before.currency.as_str().to_owned(),
            reissue: request.reissue,
            issued_on: issued_on.to_string(),
            original: shown(was, sessions, 1, digits),
            cancellation: shown(was, sessions, -1, digits),
            invoice: after.map(|_| shown(now, kept, 1, digits)),
            difference,
            changes,
            changes_omitted,
            terms: after
                .map(|after| terms(original, after))
                .unwrap_or_default(),
        }
    }

    /// Fold a cancellation.
    pub(crate) fn cancelled(&mut self, fact: Cancellation) {
        let Cancellation {
            number,
            review,
            cancellation,
            reissued,
            owed_to,
            withdrawn,
            due,
        } = fact;
        let Some(original) = self.issued.get_mut(&number) else {
            return;
        };
        let by = cancellation.number.clone();
        original.cancelled_by = Some(by.clone());
        original.replaced_by = reissued.as_ref().map(|r| r.invoice.number.clone());
        let records = original.records.clone();
        let mut document = Issued::new(
            *cancellation,
            original.specification,
            original.delivery_syntax,
            String::new(),
            Vec::new(),
        );
        document.review = Some(review);
        document.owed_to.clone_from(&owed_to);
        for record in &records {
            self.cases.on.remove(record);
            if reissued.is_none() {
                self.cases.withdrawn.insert(record.clone());
            }
        }
        self.enter(&by, document);
        if let Some(reissued) = reissued {
            let number = reissued.invoice.number.clone();
            let mut document = Issued::new(
                *reissued.invoice,
                reissued.specification,
                reissued.delivery_syntax,
                reissued.period,
                reissued.records,
            );
            document.owed_to = owed_to;
            self.enter(&number, document);
        }
        for record in &records {
            self.settle(record);
        }
        self.cases.open.remove(&number);
        self.cases.prepared.remove(&number);
        self.cases.dismissed.remove(&number);
        if let Some(answer) = withdrawn {
            self.retail.handovers.answered(answer);
        }
        for due in due {
            self.retail.due(due);
        }
    }

    /// Fold an agent's preparation.
    pub(crate) fn proposed(&mut self, number: String, prepared: Prepared) {
        self.cases.open.insert(number.clone());
        self.cases.prepared.insert(number, prepared);
    }

    /// Fold a dismissal.
    pub(crate) fn dismissed(&mut self, number: String, proposal: String) {
        self.cases.prepared.remove(&number);
        self.cases.dismissed.insert(number, proposal);
    }
}

/// What differs on the new invoice beside its sessions.
fn terms(original: &Issued, after: &Reissued) -> Vec<&'static str> {
    let (was, now) = (&original.invoice, &after.invoice);
    let vat = |invoice: &Invoice| -> BTreeSet<String> {
        invoice
            .tax
            .iter()
            .map(|t| format!("{:?}/{:?}/{}", t.category, t.rate, t.place_of_supply))
            .collect()
    };
    [
        ("seller", was.seller != now.seller),
        ("buyer", was.buyer != now.buyer),
        ("payment", was.payment != now.payment),
        (
            "buyer_reference",
            was.buyer_reference != now.buyer_reference,
        ),
        (
            "specification",
            original.specification != after.specification,
        ),
        ("vat", vat(was) != vat(now)),
    ]
    .into_iter()
    .filter_map(|(name, differs)| differs.then_some(name))
    .collect()
}

/// What a confirmation issued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Done {
    /// The invoice cancelled.
    pub number: String,
    /// The cancellation's number.
    pub cancellation: String,
    /// The new invoice's number.
    pub invoice: Option<String>,
}

impl<J: Journal> Books<J> {
    /// Cancel an invoice in full and, where asked, issue the one in its place:
    /// two numbers, one fact. `review` is the digest of the preview; repeated
    /// with it, a confirmation is answered with what it issued.
    ///
    /// # Errors
    ///
    /// [`Refusal::Changed`] when the preview no longer holds, and what
    /// [`Billd::preview`] refuses.
    pub fn cancel(
        &mut self,
        by: &Actor,
        estate: &Estate,
        number: &str,
        request: &Request,
        review: &str,
        today: time::Date,
    ) -> Result<Done, Refusal> {
        if self.is_halted() {
            return Err(Refusal::Unavailable);
        }
        let state = self.state();
        if let Some(original) = state.issued(number)
            && let Some(cancellation) = &original.cancelled_by
            && state
                .issued(cancellation)
                .is_some_and(|d| d.review.as_deref() == Some(review))
        {
            return Ok(Done {
                number: number.to_owned(),
                cancellation: cancellation.clone(),
                invoice: original.replaced_by.clone(),
            });
        }
        let (preview, now) = state.preview(estate, by, number, request, today)?;
        if now != review {
            return Err(Refusal::Changed);
        }
        let original = state.cancellable(number)?;
        let issued_on = today.max(original.invoice.issued_on);
        debug_assert_eq!(preview.issued_on, issued_on.to_string());
        let numbers = [0, 1].map(|ahead| state.numbering.upcoming(issued_on.year(), ahead));
        let documents = state.drawn_up(
            estate,
            original,
            request,
            issued_on,
            [&numbers[0], &numbers[1]],
        )?;
        let (withdrawn, due) = self.collected_after(original, &documents);
        let done = Done {
            number: number.to_owned(),
            cancellation: documents.cancellation.number.clone(),
            invoice: documents
                .reissued
                .as_ref()
                .map(|r| r.invoice.number.clone()),
        };
        let event = Event::Cancelled(Box::new(Cancellation {
            number: number.to_owned(),
            review: review.to_owned(),
            cancellation: Box::new(documents.cancellation),
            reissued: documents.reissued,
            owed_to: self.subscribers().to_vec(),
            withdrawn,
            due,
        }));
        self.record(by, event, number)
            .map_err(|_| Refusal::Unavailable)?;
        Ok(done)
    }

    /// Keep what an agent prepared. Returns whether it is new.
    ///
    /// # Errors
    ///
    /// [`Refusal`] for an invoice that cannot be cancelled, another agent's
    /// standing proposal, and one a person dismissed.
    pub fn propose(
        &mut self,
        estate: &Estate,
        number: &str,
        prepared: Prepared,
        signed: agent::Signed,
        today: time::Date,
    ) -> Result<bool, Refusal> {
        if self.is_halted() {
            return Err(Refusal::Unavailable);
        }
        let state = self.state();
        let document = state.cancellable(number)?;
        if let Some(standing) = state.cases.prepared.get(number) {
            let same = Prepared {
                at: standing.at,
                ..prepared
            } == *standing;
            return if same {
                Ok(false)
            } else {
                Err(Refusal::AlreadyProposed)
            };
        }
        if state.cases.dismissed.get(number) == Some(&state.basis(document)) {
            return Err(Refusal::Dismissed);
        }
        let request = Request {
            reason: prepared.reason.clone(),
            reissue: prepared.reissue,
        };
        // What cannot be issued is not proposed.
        state.preview(estate, &prepared.by, number, &request, today)?;
        let by = prepared.by.clone();
        let event = Event::CancellationProposed {
            number: number.to_owned(),
            prepared,
            signed,
        };
        self.record(&by, event, number)
            .map_err(|_| Refusal::Unavailable)?;
        Ok(true)
    }

    /// Keep that an agent asked for what it may not do.
    ///
    /// # Errors
    ///
    /// [`Refusal::Unavailable`] when the fact could not be recorded.
    pub(crate) fn agent_refused(
        &mut self,
        by: &Actor,
        number: &str,
        reason: &'static str,
        body: &[u8],
        at: time::OffsetDateTime,
    ) -> Result<(), Refusal> {
        if self.is_halted() {
            return Err(Refusal::Unavailable);
        }
        // As the path named it, of any length.
        let number: String = number.chars().take(64).collect();
        let event = Event::AgentRefused {
            number: number.clone(),
            reason: reason.to_owned(),
            sent: String::from_utf8_lossy(body).into_owned(),
            at,
        };
        self.record(by, event, &number)
            .map_err(|_| Refusal::Unavailable)
    }

    /// Put a proposal aside. It comes back when another record on the invoice
    /// is corrected.
    ///
    /// # Errors
    ///
    /// [`Refusal::Changed`] when `proposal` is not the one that stands.
    pub fn dismiss(&mut self, by: &Actor, number: &str, proposal: &str) -> Result<(), Refusal> {
        if self.is_halted() {
            return Err(Refusal::Unavailable);
        }
        let state = self.state();
        state.cancellable(number)?;
        if state.cases.dismissed.get(number).map(String::as_str) == Some(proposal)
            && state.proposal(number).is_none()
        {
            return Ok(());
        }
        if state.proposal(number).is_none_or(|p| p.id != proposal) {
            return Err(Refusal::Changed);
        }
        let event = Event::ProposalDismissed {
            number: number.to_owned(),
            proposal: proposal.to_owned(),
        };
        self.record(by, event, number)
            .map_err(|_| Refusal::Unavailable)
    }

    /// The handovers a cancellation makes due at once, and the original's
    /// where the account system had refused it: then neither goes there.
    fn collected_after(
        &self,
        original: &Issued,
        documents: &Documents,
    ) -> (Option<crate::handover::Answered>, Vec<crate::handover::Due>) {
        let withdrawn = self.refused_handover(&original.invoice.number);
        if !self.collects_at_issue() {
            return (withdrawn, Vec::new());
        }
        let cancellation = Issued::new(
            documents.cancellation.clone(),
            original.specification,
            original.delivery_syntax,
            String::new(),
            Vec::new(),
        );
        let reissued = documents.reissued.as_ref().map(|r| {
            Issued::new(
                (*r.invoice).clone(),
                r.specification,
                r.delivery_syntax,
                r.period.clone(),
                Vec::new(),
            )
        });
        let due = [Some(cancellation).filter(|_| withdrawn.is_none()), reissued]
            .into_iter()
            .flatten()
            .filter_map(|document| self.receivable(&document))
            .collect();
        (withdrawn, due)
    }
}
