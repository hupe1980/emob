//! `billd`: the service that closes a month.
//!
//! `emob-billing` decides what a document says: rounding, VAT treatment, the EN
//! 16931 invoice, and postings addressed by role. This crate decides what no
//! single document can:
//!
//! 1. Which number it carries. `[UStG §14(4) Nr. 4]` requires *"eine
//!    fortlaufende Nummer mit einer oder mehreren Zahlenreihen, die zur
//!    Identifizierung der Rechnung vom Rechnungsaussteller einmalig vergeben
//!    wird"*.
//! 2. When a period is closed, and that each record is billed once. A record
//!    that arrives after its month closed goes on a supplement: a further
//!    invoice with its own number that states the month of supply
//!    `[UStG §14(4) Nr. 6]`.
//! 3. Which account a role lands in, because a chart of accounts is the
//!    operator's own ([`ChartOfAccounts`]).
//!
//! # Issued, accepted, booked
//!
//! [`Billd::issue`] produces a document and spends a number for good.
//! [`Billd::accepted`] records that the recipient's platform took it, and only
//! then does [`Billd::book`] post it, so the books never hold a document the
//! recipient does not have.
//!
//! # No I/O here
//!
//! [`Billd`] opens no socket and reads no clock; every date is an argument, so
//! two runs of one closing give the same bytes. [`Books`] keeps its decisions
//! in a journal, and [`daemon`] runs it.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

pub mod books;
pub mod cancel;
pub mod daemon;
pub mod deliver;
pub mod handover;
pub mod invoice_page;
pub mod receive;
pub mod retail;

use cancel::Cases;

pub use books::{Books, BooksError, Event};

use std::collections::{BTreeMap, BTreeSet};

use doubleentry::{
    AccountKind, AccountPath, Amount, Currency as LedgerCurrency, Entry, Journal, LedgerId,
    Recorded,
};
use emob_billing::Specification;
use emob_billing::invoice::Invoice;
use emob_billing::postings::{Postings, Role, Side};

/// The precision of every amount in the books: two decimal places, because the
/// document has already rounded each figure to the currency's minor unit.
pub const SCALE: u8 = 2;

/// Where a document has got to.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Submission {
    /// Numbered and built, and not yet sent.
    Issued,
    /// The recipient's platform took it, and said where it lives.
    Accepted {
        /// When.
        #[serde(with = "emob_core::wire::date")]
        at: time::Date,
        /// The reference the platform returned, when it returned one.
        reference: Option<String>,
    },
    /// The recipient's platform refused it, and said why.
    ///
    /// The number stays spent `[UStG §14(4) Nr. 4]`.
    Rejected {
        /// When.
        #[serde(with = "emob_core::wire::date")]
        at: time::Date,
        /// What the platform said.
        reason: String,
    },
}

impl Submission {
    /// Whether the recipient has it.
    #[must_use]
    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }
}

/// One issued document, and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The document.
    pub invoice: Invoice,
    /// Where it has got to.
    pub submission: Submission,
    /// Whether it has been booked.
    pub booked: bool,
    /// The specification it was issued in, and is served and delivered in.
    /// Fixed at issue: a later change of the partner's configuration does not
    /// reach it.
    pub specification: Specification,
    /// XML syntax selected when this document was issued.
    pub delivery_syntax: emob_billing::Syntax,
    /// The `[[subscribers]]` its `de.emob.invoice.issued` event is owed to,
    /// fixed at issue.
    pub owed_to: Vec<String>,
    /// What each of them answered: `None` taken, `Some(reason)` refused.
    pub answered: std::collections::BTreeMap<String, Option<String>>,
    /// The closing it was issued for, `<CC*PID>/<YYYY-MM>[/<n>]`; empty on a
    /// cancellation, which closes nothing.
    pub period: String,
    /// The records it bills, those without a line among them.
    pub records: Vec<String>,
    /// The cancellation that reversed it.
    pub cancelled_by: Option<String>,
    /// The invoice issued in its place.
    pub replaced_by: Option<String>,
    /// On a cancellation: the review it was confirmed with.
    pub review: Option<String>,
}

impl Issued {
    fn new(
        invoice: Invoice,
        specification: Specification,
        delivery_syntax: emob_billing::Syntax,
        period: String,
        records: Vec<String>,
    ) -> Self {
        Self {
            invoice,
            submission: Submission::Issued,
            booked: false,
            specification,
            delivery_syntax,
            owed_to: Vec::new(),
            answered: BTreeMap::new(),
            period,
            records,
            cancelled_by: None,
            replaced_by: None,
            review: None,
        }
    }

    /// Whose invoice it is, and the month it bills: `(partner, YYYY-MM)`.
    #[must_use]
    pub fn closes(&self) -> Option<(emob_core::PartyId, &str)> {
        let mut parts = self.period.split('/');
        let partner = parts.next()?.parse().ok()?;
        Some((partner, parts.next()?))
    }

    /// The subscribers still owed its event.
    pub fn unannounced(&self) -> impl Iterator<Item = &str> {
        self.owed_to
            .iter()
            .filter(|name| !self.answered.contains_key(name.as_str()))
            .map(String::as_str)
    }
}

/// Why a closing could not be made.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ClosingError {
    /// The document itself could not be built.
    #[error(transparent)]
    Billing(#[from] emob_billing::BillingError),

    /// A period that is already closed was closed again. The second closing
    /// would bill the same records twice.
    #[error("{period} is already closed by invoice {number}")]
    AlreadyClosed {
        /// Which period.
        period: String,
        /// The invoice that closed it.
        number: String,
    },

    /// An answer or a booking names an invoice this service never issued.
    #[error("invoice {number} was not issued by this service")]
    NotIssued {
        /// Which number.
        number: String,
    },

    /// The books refused the entry.
    #[error("the journal refused the entry for {number}: {source}")]
    Journal {
        /// Which document.
        number: String,
        /// What the journal said.
        #[source]
        source: Box<doubleentry::Error>,
    },

    /// A document was booked before the recipient had it, so the books would
    /// disagree with the recipient's own.
    #[error(
        "invoice {number} has not been accepted by its recipient, so it is not a document to \
         book: a submission that was refused is money that never moved"
    )]
    NotAccepted {
        /// Which number.
        number: String,
    },

    /// A document was booked twice.
    #[error("invoice {number} is already in the books")]
    AlreadyBooked {
        /// Which number.
        number: String,
    },

    /// The recipient refused a document that is already in the books.
    ///
    /// A platform may acknowledge receipt and reject after validation. The
    /// books do not un-post; the answer is a correction.
    #[error(
        "invoice {number} is already in the books, so a refusal is a correction rather than a \
         submission outcome: the books do not un-post"
    )]
    RefusedAfterBooking {
        /// Which number.
        number: String,
    },

    /// A cancellation reverses an entry, so its original is booked first.
    #[error("invoice {original}, which {number} cancels, is not in the books")]
    OriginalNotBooked {
        /// The cancellation.
        number: String,
        /// The invoice it cancels.
        original: String,
    },

    /// The document's number is not one the journal can key an entry on.
    ///
    /// Refused and not replaced: under another key a replayed closing would
    /// post the entry a second time.
    #[error("invoice {number} is not a number the books can key an entry on: {source}")]
    Field {
        /// Which document.
        number: String,
        /// What the ledger said.
        #[source]
        source: Box<doubleentry::Error>,
    },

    /// An amount on the document is not one the journal can hold.
    #[error("an amount on {number} is not one the books can carry: {source}")]
    Money {
        /// Which document.
        number: String,
        /// What the ledger said.
        #[source]
        source: Box<doubleentry::Error>,
    },
}

/// An amount in the currency's minor unit.
///
/// The document has already rounded every figure, so the multiplication is
/// exact. An amount that does not fit is refused, because a posting of zero in
/// its place would still balance.
fn minor_units(amount: rust_decimal::Decimal, number: &str) -> Result<i128, ClosingError> {
    use rust_decimal::prelude::ToPrimitive as _;
    (amount * rust_decimal::Decimal::from(100))
        .round()
        .to_i128()
        .ok_or_else(|| ClosingError::Money {
            number: number.to_owned(),
            source: Box::new(doubleentry::error::AmountError::Overflow.into()),
        })
}

/// How a document's number is made: one series per year of the invoice date.
/// `[UStG §14(4) Nr. 4]` permits one or more series, and each number once.
#[derive(Debug, Clone)]
pub struct Numbering {
    prefix: String,
    width: usize,
    /// The next number of each year a document was issued in.
    next: BTreeMap<i32, u32>,
}

impl Numbering {
    /// A series per year of the invoice date, each starting at one.
    #[must_use]
    pub fn series(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            width: 4,
            next: BTreeMap::new(),
        }
    }

    /// Resume a series that has already issued numbers, from the last one
    /// issued. Starting at one again would give two documents the same number
    /// `[UStG §14(4) Nr. 4]`.
    #[must_use]
    pub fn resuming_after(mut self, year: i32, issued: u32) -> Self {
        self.next.insert(year, issued + 1);
        self
    }

    /// Advance the counter past a number the journal says was issued.
    ///
    /// A number of another series, for example one imported from a predecessor
    /// system, moves nothing.
    pub(crate) fn resume_past(&mut self, number: &str) {
        let own = number
            .strip_prefix(&self.prefix)
            .and_then(|rest| rest.strip_prefix('-')?.split_once('-'))
            .and_then(|(year, n)| Some((year.parse().ok()?, n.parse::<u32>().ok()?)));
        if let Some((year, issued)) = own {
            let next = self.next.entry(year).or_insert(1);
            *next = (*next).max(issued.saturating_add(1));
        }
    }

    /// The number `ahead` of the next one of `year`. Spent by
    /// [`Self::resume_past`], once a document carries it.
    pub(crate) fn upcoming(&self, year: i32, ahead: u32) -> String {
        let next = self.next.get(&year).copied().unwrap_or(1) + ahead;
        format!("{}-{year}-{next:0width$}", self.prefix, width = self.width)
    }
}

/// Which account a role's postings land in.
///
/// `emob-billing` addresses a posting by what it is for: a receivable, energy
/// revenue, the VAT owed in a country at a rate. The chart is the operator's
/// own (SKR 03, SKR 04), so the translation is here. The default spells
/// accounts as paths that say the same, such as `assets:receivable` and
/// `liabilities:vat:DE:19`.
#[derive(Debug, Clone)]
pub struct ChartOfAccounts {
    accounts: BTreeMap<String, AccountPath>,
}

impl Default for ChartOfAccounts {
    fn default() -> Self {
        Self::new()
    }
}

impl ChartOfAccounts {
    /// The default chart: paths that say what each account is for.
    #[must_use]
    pub fn new() -> Self {
        Self {
            accounts: BTreeMap::new(),
        }
    }

    /// Map one role to an account of the operator's own choosing.
    ///
    /// A path that does not parse is ignored and not replaced, so the role
    /// keeps its account.
    #[must_use]
    pub fn mapping(mut self, role: &Role, path: &str) -> Self {
        if let Ok(path) = path.parse::<AccountPath>() {
            self.accounts.insert(role.to_string(), path);
        }
        self
    }

    /// The account a role posts to.
    fn path_for(&self, role: &Role) -> AccountPath {
        if let Some(path) = self.accounts.get(&role.to_string()) {
            return path.clone();
        }
        let default = match role {
            Role::Receivable => "assets:receivable".to_owned(),
            Role::EnergyRevenue => "income:energy".to_owned(),
            Role::ServiceRevenue => "income:service".to_owned(),
            // One account per authority and rate: a document may owe tax in two
            // countries, and the operator files two returns.
            Role::VatPayable {
                rate,
                place_of_supply,
            } => format!("liabilities:vat:{place_of_supply}:{rate}"),
            _ => "equity:unclassified".to_owned(),
        };
        default
            .parse()
            .unwrap_or_else(|_| unreachable!("a literal path this crate wrote"))
    }

    /// Which reporting classification an account of this role has.
    const fn kind_for(role: &Role) -> AccountKind {
        match role {
            Role::Receivable => AccountKind::Asset,
            Role::EnergyRevenue | Role::ServiceRevenue => AccountKind::Income,
            Role::VatPayable { .. } => AccountKind::Liability,
            _ => AccountKind::Equity,
        }
    }
}

/// A record `csmsd` delivered, and whom it is owed by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Received {
    /// Commercial authorization attached to the signed private delivery.
    pub retail: Option<retail::Binding>,
    /// For a charge at a partner CPO's point: who ran it and what it says the
    /// charge came to.
    pub roamed: Option<Roamed>,
    /// What the driver is paid, for a record of energy fed back.
    pub feed_back: Option<emob_cdr::FeedBackCredit>,
    /// The record.
    pub cdr: emob_cdr::Cdr,
    /// Who pays it.
    pub partner: emob_core::PartyId,
    /// The closing it belongs to.
    pub period: String,
    /// The driver's receipt link, when `csmsd` sent one.
    pub receipt: Option<String>,
    /// A partner's signed values that verified, empty once erased.
    pub signed_values: Vec<SignedValue>,
}

/// One signed value of a partner's record, as OCPI carries it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SignedValue {
    /// `Start`, `End` or `Intermediate`.
    pub nature: String,
    /// The signed record, as the partner sent it (OCMF).
    pub signed_data: String,
}

/// A partner CPO's record of a charge by this provider's driver, as `roamd`
/// handed it over. The retail line is rated from emob's own offer, and the
/// partner's stated amount is kept beside it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Roamed {
    /// The CPO whose record it is.
    pub cpo: emob_core::PartyId,
    /// What its record says the charge came to, before tax.
    #[serde(with = "rust_decimal::serde::str")]
    pub stated_net: rust_decimal::Decimal,
    /// The same with its tax, where the record states one.
    #[serde(default, with = "rust_decimal::serde::str_option")]
    pub stated_gross: Option<rust_decimal::Decimal>,
    /// In this currency.
    pub currency: emob_core::Currency,
}

/// The closing key of a partner's month: `<CC*PID>/<YYYY-MM>`.
#[must_use]
pub fn period_key(partner: &emob_core::PartyId, year: i32, month: time::Month) -> String {
    format!("{partner}/{year:04}-{:02}", u8::from(month))
}

/// The closing a record belongs to: the month it ended in, on the clocks of the
/// billing time zone.
#[must_use]
pub fn period_of(
    partner: &emob_core::PartyId,
    ended_at: time::OffsetDateTime,
    zone: &emob_core::TimeZone,
) -> String {
    let ended = zone.local(ended_at).date;
    period_key(partner, ended.year(), ended.month())
}

/// `YYYY-MM`, as a period key holds it.
pub(crate) fn month_of(text: &str) -> Option<(i32, time::Month)> {
    let (year, month) = text.split_once('-')?;
    let month = time::Month::try_from(month.parse::<u8>().ok()?).ok()?;
    Some((year.parse().ok()?, month))
}

/// Everything one closing needs beside the records.
#[derive(Debug, Clone)]
pub struct Closing {
    /// Who pays.
    pub partner: emob_core::PartyId,
    /// The month.
    pub year: i32,
    /// The month.
    pub month: time::Month,
    /// The invoice date.
    pub issued_on: time::Date,
    /// The operator.
    pub seller: emob_billing::Counterparty,
    /// The partner.
    pub buyer: emob_billing::Counterparty,
    /// The standard VAT rate where the energy was supplied.
    pub vat_rate: rust_decimal::Decimal,
    /// The specification the partner's documents are written in (BT-24).
    pub specification: Specification,
    /// How the partner pays (BG-16), when the estate says.
    pub payment: Option<emob_billing::PaymentDetails>,
    /// The partner's reference for our invoices (BT-10).
    pub buyer_reference: Option<String>,
}

/// The service: a number series, the documents it has issued, and the books.
pub struct Billd {
    /// Records delivered, by key.
    received: BTreeMap<String, Received>,
    retail: retail::Ledger,
    /// The billing time zone.
    zone: emob_core::TimeZone,
    /// Which record is billed where, and what is proposed for cancellation.
    cases: Cases,
    numbering: Numbering,
    delivery_syntax: emob_billing::Syntax,
    chart: ChartOfAccounts,
    /// Keyed by invoice number, which `[UStG §14(4) Nr. 4]` makes unique.
    issued: BTreeMap<String, Issued>,
    /// Which document closed which period: `<period>`, and `<period>/2`, … for
    /// its supplements.
    closed: BTreeMap<String, String>,
    /// The records on no document yet, by period.
    unbilled: BTreeMap<String, BTreeSet<String>>,
    journal: Journal<{ SCALE }>,
}

impl Billd {
    /// A service with a billing time zone, a number series and an empty journal.
    #[must_use]
    pub fn new(ledger: &str, zone: emob_core::TimeZone, numbering: Numbering) -> Self {
        Self {
            received: BTreeMap::new(),
            retail: retail::Ledger::default(),
            zone,
            cases: Cases::default(),
            numbering,
            delivery_syntax: emob_billing::Syntax::Ubl,
            chart: ChartOfAccounts::new(),
            issued: BTreeMap::new(),
            closed: BTreeMap::new(),
            unbilled: BTreeMap::new(),
            journal: Journal::new(
                LedgerId::new(ledger.to_owned())
                    .unwrap_or_else(|_| unreachable!("a ledger name this crate accepted")),
            ),
        }
    }

    /// The time zone months, invoice dates and numbers' years are read in.
    #[must_use]
    pub const fn zone(&self) -> &emob_core::TimeZone {
        &self.zone
    }

    /// The records delivered, by key.
    pub fn received(&self) -> impl Iterator<Item = &Received> {
        self.received.values()
    }

    /// How many records were delivered.
    #[must_use]
    pub fn received_count(&self) -> usize {
        self.received.len()
    }

    /// Post to an operator's own chart of accounts rather than the default one.
    #[must_use]
    pub fn posting_to(mut self, chart: ChartOfAccounts) -> Self {
        self.chart = chart;
        self
    }

    /// The books.
    #[must_use]
    pub const fn journal(&self) -> &Journal<{ SCALE }> {
        &self.journal
    }

    /// What this service has issued, by number.
    #[must_use]
    pub fn issued(&self, number: &str) -> Option<&Issued> {
        self.issued.get(number)
    }

    /// Every document, in the order of their numbers.
    #[must_use]
    pub fn documents(
        &self,
    ) -> impl DoubleEndedIterator<Item = &Issued> + ExactSizeIterator<Item = &Issued> {
        self.issued.values()
    }

    /// Owe a document's event to these subscribers.
    pub(crate) fn owe(&mut self, number: &str, to: &[String]) {
        if let Some(document) = self.issued.get_mut(number) {
            document.owed_to = to.to_vec();
        }
    }

    /// Record a subscriber's answer to a document's event.
    pub(crate) fn answer(&mut self, number: &str, to: &str, refused: Option<String>) {
        if let Some(document) = self.issued.get_mut(number) {
            document.answered.insert(to.to_owned(), refused);
        }
    }

    /// The document that closed a period.
    #[must_use]
    pub fn closes(&self, period: &str) -> Option<&Issued> {
        self.issued.get(self.closed.get(period)?)
    }

    /// The months `partner` has records of that no document bills, oldest first.
    #[must_use]
    pub fn open_months(&self, partner: &emob_core::PartyId) -> Vec<(i32, time::Month)> {
        // The month was decided when the record came in.
        self.unbilled
            .keys()
            .filter_map(|period| period.rsplit_once('/'))
            .filter(|(whose, _)| *whose == partner.to_string())
            .filter_map(|(_, month)| month_of(month))
            .collect()
    }

    /// The records of `period` that no document bills.
    pub(crate) fn unbilled(&self, period: &str) -> impl Iterator<Item = &Received> {
        self.unbilled
            .get(period)
            .into_iter()
            .flatten()
            .filter_map(|key| self.received.get(key))
    }

    /// Take a record off the open ones.
    pub(crate) fn close_record(&mut self, key: &str) {
        let Some(period) = self.received.get(key).map(|record| &record.period) else {
            return;
        };
        if let Some(open) = self.unbilled.get_mut(period) {
            open.remove(key);
            if open.is_empty() {
                self.unbilled.remove(period);
            }
        }
    }

    /// The key the next document of `period` closes under, and those before it.
    pub(crate) fn next_closing(&self, period: &str) -> (String, Vec<&Issued>) {
        let mut key = period.to_owned();
        let mut before = Vec::new();
        for n in 2.. {
            let Some(document) = self.closes(&key) else {
                break;
            };
            before.push(document);
            key = format!("{period}/{n}");
        }
        (key, before)
    }

    /// Issue the invoice that closes a period: give the document `emob-billing`
    /// assembled its number, and record that the period is closed.
    ///
    /// # Errors
    ///
    /// [`ClosingError::AlreadyClosed`] for a period this service has closed
    /// before.
    pub fn issue(
        &mut self,
        period: &str,
        issued_on: time::Date,
        invoice: impl FnOnce(String) -> Result<Invoice, emob_billing::BillingError>,
    ) -> Result<&Issued, ClosingError> {
        self.issue_as(period, issued_on, Specification::Core, Vec::new(), invoice)
    }

    /// [`Self::issue`], in a stated EN 16931 specification (BT-24).
    ///
    /// # Errors
    ///
    /// As [`Self::issue`].
    pub fn issue_as(
        &mut self,
        period: &str,
        issued_on: time::Date,
        specification: Specification,
        records: Vec<String>,
        invoice: impl FnOnce(String) -> Result<Invoice, emob_billing::BillingError>,
    ) -> Result<&Issued, ClosingError> {
        if let Some(number) = self.closed.get(period) {
            return Err(ClosingError::AlreadyClosed {
                period: period.to_owned(),
                number: number.clone(),
            });
        }
        // Spent only once a document carries it, so that one that could not be
        // built leaves no gap in the series.
        let number = self.numbering.upcoming(issued_on.year(), 0);
        let invoice = invoice(number.clone())?;
        let document = Issued::new(
            invoice,
            specification,
            self.delivery_syntax,
            period.to_owned(),
            records,
        );
        self.enter(&number, document);
        Ok(&self.issued[&number])
    }

    /// Enter a numbered document: its number is spent, its period closed and
    /// its records billed.
    pub(crate) fn enter(&mut self, number: &str, document: Issued) {
        self.numbering.resume_past(number);
        if !document.period.is_empty() {
            self.closed
                .insert(document.period.clone(), number.to_owned());
            for record in &document.records {
                self.cases.billed(record, number);
            }
            for record in &document.records {
                self.settle(record);
            }
        }
        self.issued.insert(number.to_owned(), document);
    }

    /// Record that the recipient's platform took a document.
    ///
    /// # Errors
    ///
    /// [`ClosingError::NotIssued`] for a number this service never issued.
    pub fn accepted(
        &mut self,
        number: &str,
        at: time::Date,
        reference: Option<String>,
    ) -> Result<(), ClosingError> {
        self.submitted(number, Submission::Accepted { at, reference })
    }

    /// Record that the recipient's platform refused one, and what it said.
    ///
    /// # Errors
    ///
    /// [`ClosingError::NotIssued`] for a number this service never issued, and
    /// [`ClosingError::RefusedAfterBooking`] for one already in the books.
    pub fn rejected(
        &mut self,
        number: &str,
        at: time::Date,
        reason: impl Into<String>,
    ) -> Result<(), ClosingError> {
        self.submitted(
            number,
            Submission::Rejected {
                at,
                reason: reason.into(),
            },
        )
    }

    /// Post an accepted document into the journal: translate the roles of
    /// `emob-billing`'s postings to accounts, and seal the entry.
    ///
    /// Booking one number twice is [`ClosingError::AlreadyBooked`]. A replay
    /// after a crash between the journal's write and this service's own record
    /// is not: the entry is keyed on the invoice number, so the one already
    /// written is returned with [`Recorded::replayed`] set.
    ///
    /// # Errors
    ///
    /// [`ClosingError::NotIssued`], [`ClosingError::NotAccepted`],
    /// [`ClosingError::AlreadyBooked`] and [`ClosingError::Journal`].
    pub fn book(&mut self, number: &str) -> Result<Recorded, ClosingError> {
        let Some(document) = self.issued.get(number) else {
            return Err(ClosingError::NotIssued {
                number: number.to_owned(),
            });
        };
        if !document.submission.is_accepted() {
            return Err(ClosingError::NotAccepted {
                number: number.to_owned(),
            });
        }
        if document.booked {
            return Err(ClosingError::AlreadyBooked {
                number: number.to_owned(),
            });
        }
        if let Some(cancelled) = &document.invoice.cancels
            && !self.issued.get(&cancelled.number).is_some_and(|d| d.booked)
        {
            return Err(ClosingError::OriginalNotBooked {
                number: number.to_owned(),
                original: cancelled.number.clone(),
            });
        }
        let postings = emob_billing::postings::postings_for(&document.invoice);
        let entry = self.entry_for(&postings, number)?;
        let recorded = self
            .journal
            .record(entry)
            .map_err(|source| ClosingError::Journal {
                number: number.to_owned(),
                source: Box::new(source),
            })?;
        if let Some(document) = self.issued.get_mut(number) {
            document.booked = true;
        }
        Ok(recorded)
    }

    /// One document's postings as a journal entry, with every account opened.
    fn entry_for(
        &mut self,
        postings: &Postings,
        number: &str,
    ) -> Result<Entry<{ SCALE }>, ClosingError> {
        let currency = LedgerCurrency::new(postings.currency.as_str()).map_err(|source| {
            ClosingError::Money {
                number: number.to_owned(),
                source: Box::new(source.into()),
            }
        })?;
        let opened = self.calendar_through(postings.booked_on, number)?;
        self.journal
            .declare_currency(currency, SCALE, opened)
            .map_err(|source| ClosingError::Journal {
                number: number.to_owned(),
                source: Box::new(source),
            })?;
        // The idempotency key is the invoice number, unique by
        // `[UStG §14(4) Nr. 4]`, so a replayed closing records the entry once.
        let key = doubleentry::IdempotencyKey::try_from(number).map_err(|source| {
            ClosingError::Field {
                number: number.to_owned(),
                source: Box::new(source.into()),
            }
        })?;
        // No memo: an unsalted one is salted from the OS random source, so two
        // replays of one journal would give two different ledgers.
        let mut entry = Entry::<{ SCALE }>::new(key, postings.booked_on);

        for posting in &postings.postings {
            let account = self.account_for(&posting.role, opened, number)?;
            let amount = Amount::<{ SCALE }>::from_minor(minor_units(posting.amount, number)?)
                .map_err(|source| ClosingError::Money {
                    number: number.to_owned(),
                    source: Box::new(source.into()),
                })?;
            entry = match posting.side {
                Side::Debit => entry.debit(account, amount, currency),
                Side::Credit => entry.credit(account, amount, currency),
            };
        }
        Ok(entry)
    }

    /// The month calendar, extended to cover `on`; returns the day it opens.
    ///
    /// The journal books only into a defined period, and periods are defined
    /// back to back. The first booking opens the calendar at January of its
    /// year, so an earlier date in that year still has a period; later bookings
    /// extend it. The journal refuses a date before the calendar opened
    /// (`[300]`).
    fn calendar_through(
        &mut self,
        on: time::Date,
        number: &str,
    ) -> Result<time::Date, ClosingError> {
        let journal_error = |source| ClosingError::Journal {
            number: number.to_owned(),
            source: Box::new(source),
        };
        let periods = self.journal.periods().map_err(journal_error)?;
        let (Some(first), Some(last)) = (periods.first(), periods.last()) else {
            self.journal
                .define_months(on.year(), 1..=u8::from(on.month()))
                .map_err(journal_error)?;
            return Ok(
                time::Date::from_calendar_date(on.year(), time::Month::January, 1).unwrap_or(on),
            );
        };
        let opened = first.start;
        let mut next = last.end.next_day();
        while let Some(start) = next.filter(|start| *start <= on) {
            self.journal
                .define_months(
                    start.year(),
                    u8::from(start.month())..=u8::from(start.month()),
                )
                .map_err(journal_error)?;
            next = time::Date::from_calendar_date(start.year(), start.month(), 1)
                .ok()
                .and_then(|month| month.checked_add(time::Duration::days(31)))
                .and_then(|later| {
                    time::Date::from_calendar_date(later.year(), later.month(), 1).ok()
                });
        }
        Ok(opened)
    }

    /// The account a role posts to, opened on first use, so that the first VAT
    /// of another country does not stop a closing. Opening is idempotent.
    fn account_for(
        &mut self,
        role: &Role,
        on: time::Date,
        number: &str,
    ) -> Result<AccountPath, ClosingError> {
        let path = self.chart.path_for(role);
        self.journal
            .open(path.to_string(), ChartOfAccounts::kind_for(role), on)
            .map_err(|source| ClosingError::Journal {
                number: number.to_owned(),
                source: Box::new(source),
            })?;
        Ok(path)
    }

    /// Record one submission outcome. A refusal that arrives after the booking
    /// is an error and changes nothing: the books do not un-post, and the
    /// answer is a correction.
    fn submitted(&mut self, number: &str, outcome: Submission) -> Result<(), ClosingError> {
        let Some(document) = self.issued.get_mut(number) else {
            return Err(ClosingError::NotIssued {
                number: number.to_owned(),
            });
        };
        if document.booked && !outcome.is_accepted() {
            return Err(ClosingError::RefusedAfterBooking {
                number: number.to_owned(),
            });
        }
        document.submission = outcome;
        Ok(())
    }
}
