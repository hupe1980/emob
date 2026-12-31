//! [`Billd`] with a journal under it, so that what it decided survives a
//! restart.
//!
//! A number is spent once, a record is billed once, and a document is booked
//! after the recipient took it. Each is a fact about the past: a counter that
//! starts again at one would give a second document the number of the first,
//! which `[UStG §14(4) Nr. 4]` forbids.
//!
//! [`Books`] writes every decision into an [`emob_service::journal::Journal`]
//! and folds those facts at start. It records facts and not commands, because
//! replaying a command would decide again, under a tariff that may have changed
//! since.
//!
//! A fact is written after the decision and before the caller is told, so a
//! crash between the two loses both and nobody received the document. When the
//! journal refuses a write, the state is ahead of it, and every later call
//! answers [`BooksError::Halted`].

use std::collections::BTreeMap;

use emob_billing::invoice::{Cancelled, DocumentNote, Invoice};
use emob_service::Actor;
use emob_service::journal::{Folded, Journal, JournalError, Kinded, Personal};

use crate::{Billd, ChartOfAccounts, ClosingError, Issued, Numbering, Recorded, Submission};

/// One fact `billd` decided.
///
/// A variant carries everything the fold needs. [`Event::Issued`] holds the
/// document itself, because one rebuilt from records rated again since would
/// differ under the same number.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "fact", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    /// A document was numbered and built.
    Issued {
        /// The period it closes, `<period>/<n>` for its n-th document.
        period: String,
        /// The number `[UStG §14(4) Nr. 4]` spends once.
        number: String,
        /// The document.
        invoice: Box<Invoice>,
        /// The keys of the records it bills, those without a line among them.
        records: Vec<String>,
        /// The specification it was issued in.
        specification: emob_billing::Specification,
        /// The XML syntax chosen at issue, including after configuration changes.
        delivery_syntax: emob_billing::Syntax,
        /// The subscribers its `de.emob.invoice.issued` event is owed to.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        owed_to: Vec<String>,
        /// Its handover to the account system, where that is due at once.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<crate::handover::Due>,
    },
    /// An invoice was cancelled in full, and the one in its place issued.
    Cancelled(Box<crate::cancel::Cancellation>),
    /// An agent prepared a cancellation; nothing is issued.
    CancellationProposed {
        /// The invoice.
        number: String,
        /// What it prepared.
        prepared: crate::cancel::Prepared,
        /// The agent's own signature over it.
        signed: crate::cancel::agent::Signed,
    },
    /// An agent asked for what it may not do; nothing was kept of it but this.
    AgentRefused {
        /// The invoice its path named, 64 characters of it.
        number: String,
        /// `signature_missing`, `signature_invalid`, `signature_expired`,
        /// `not_granted`, `manifest_changed` or `paused`.
        reason: String,
        /// The body as sent.
        sent: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A person put a proposed cancellation aside.
    ProposalDismissed {
        /// The invoice.
        number: String,
        /// The proposal, by its id.
        proposal: String,
    },
    /// The recipient's platform answered.
    Submitted {
        /// Which document.
        number: String,
        /// What the platform said.
        submission: Submission,
        /// Its handover to the account system, now that the partner has it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        due: Option<crate::handover::Due>,
    },
    /// A subscriber answered a document's `de.emob.invoice.issued` event.
    Announced {
        /// Which document.
        number: String,
        /// Which subscriber.
        to: String,
        /// Why it refused; `None` when it took it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        refused: Option<String>,
    },
    /// A document was posted into the books.
    Booked {
        /// Which document.
        number: String,
    },
    /// A clerk closed a retail month. The section keys it gives and the
    /// handovers it makes due are in the same commit.
    MonthClosed {
        /// The month; it names the payer.
        month: Personal<Box<crate::retail::Closed>>,
        /// Section keys given for the first time (`SectionKeyed`).
        sections: Personal<Vec<crate::retail::SectionKey>>,
        /// The handovers now due (`HandoverDue`): a holder first where one is, then the month.
        due: Vec<crate::handover::Due>,
    },
    /// A reviewed credit on one handed-over line, after an approved withdrawal.
    WithdrawalCredited {
        /// The credit.
        credit: Personal<Box<crate::retail::Credit>>,
        /// Its handover.
        due: crate::handover::Due,
    },
    /// A reviewed credit on one handed-over line.
    LineCredited {
        /// The credit.
        credit: Personal<Box<crate::retail::Credit>>,
        /// Its handover.
        due: crate::handover::Due,
    },
    /// The account system answered a handover, or it was answered without
    /// sending. A superseded holder makes the next one due in the same commit.
    HandoverAnswered {
        /// The answer.
        answer: crate::handover::Answered,
        /// The holder due in place of a superseded one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<crate::handover::Due>,
    },
    /// A clerk sent a refused handover again; the commit's actor is the clerk.
    HandoverResent {
        /// Which handover.
        reference: String,
    },
    /// The payer changed in the account system's portal how bills reach them.
    DeliveryChanged(crate::handover::feed::DeliveryChange),
    /// A payment outcome settled, or took back, part of a handed-over line.
    PaymentReported(crate::handover::feed::Payment),
    /// A feed entry that was not taken, by name.
    FeedIgnored(crate::handover::feed::Ignored),
    /// The feed was read up to here.
    FeedRead {
        /// The cursor of the next read.
        after: String,
    },
    /// A rated record arrived from `csmsd`, owed by `partner` for `period`.
    Received {
        /// The record: the invoice line is built from this value. Its
        /// authorization reference is with the driver.
        cdr: Box<emob_cdr::Cdr>,
        /// Whose charge it was, for the voucher's retention.
        driver: Personal<Driver>,
        /// Who pays it: the issuer of the contract it was charged under.
        partner: emob_core::PartyId,
        /// The closing it belongs to, `<CC*PID>/<YYYY-MM>`.
        period: String,
        /// A partner CPO's record, as `roamd` handed it over.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        roamed: Option<crate::Roamed>,
        /// What the driver is paid, for energy fed back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feed_back: Option<emob_cdr::FeedBackCredit>,
    },
}

/// What a received record says of its driver: all of it leaves the books when
/// the record's retention ends, and the record stays.
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Driver {
    /// Authorization binding supplied only to the private billing receiver.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retail: Option<crate::retail::Binding>,
    /// The record's own reference to the card or agreement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reference: Option<String>,
    /// The driver's receipt link, which the invoice line carries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    receipt: Option<String>,
    /// A partner's signed values that verified, for the driver's history: they
    /// carry the card's identification.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    signed_values: Vec<crate::SignedValue>,
}

impl Kinded for Event {
    fn kind(&self) -> &'static str {
        match self {
            Self::MonthClosed { .. } => "month_closed",
            Self::LineCredited { .. } => "line_credited",
            Self::WithdrawalCredited { .. } => "withdrawal_credited",
            Self::HandoverAnswered { .. } => "handover_answered",
            Self::HandoverResent { .. } => "handover_resent",
            Self::DeliveryChanged(_) => "delivery_changed",
            Self::PaymentReported(_) => "payment_reported",
            Self::FeedIgnored(_) => "feed_ignored",
            Self::FeedRead { .. } => "feed_read",
            Self::Issued { .. } => "issued",
            Self::Cancelled(_) => "cancelled",
            Self::CancellationProposed { .. } => "cancellation_proposed",
            Self::AgentRefused { .. } => "agent_refused",
            Self::ProposalDismissed { .. } => "proposal_dismissed",
            Self::Submitted { .. } => "submitted",
            Self::Announced { .. } => "announced",
            Self::Booked { .. } => "booked",
            Self::Received { .. } => "received",
        }
    }
}

/// What went wrong that was not about a document.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum BooksError {
    /// The same CDR key arrived with other commercial or measured facts.
    #[error("conflicting delivery for a retained record")]
    ConflictingDelivery,
    /// The closing itself was refused. Boxed, because it is much larger than
    /// the other variants.
    #[error(transparent)]
    Closing(Box<ClosingError>),

    /// The journal could not take the record.
    #[error("the journal refused the record for {number}: {source}")]
    Journal {
        /// Which document the service had just decided on.
        number: String,
        /// Why.
        source: JournalError,
    },

    /// The service has stopped, because its state is ahead of its journal. A
    /// retry does not help: a restart rebuilds the state from the journal.
    #[error(
        "billd has halted: {why} — the service decided something its journal could not record, \
         so it holds state no replay can reproduce. Restarting rebuilds from the journal, which \
         is the only state this platform can account for"
    )]
    Halted {
        /// What the journal said when it refused.
        why: String,
    },
}

impl From<ClosingError> for BooksError {
    fn from(source: ClosingError) -> Self {
        Self::Closing(Box::new(source))
    }
}

/// [`Billd`], folded from a journal and extended by appending to it.
///
/// Every method that writes a fact takes `by` first: only the caller knows
/// whether a month was closed by the calendar or by a person.
pub struct Books<J: Journal> {
    folded: Folded<Billd, Event, J>,
    halted: Option<String>,
    subscribers: Vec<String>,
    collecting: Option<Collecting>,
}

/// The partners whose invoices the account system collects.
#[derive(Clone)]
pub struct Collecting {
    /// Each partner's account and contract there.
    pub accounts: BTreeMap<emob_core::PartyId, emob_service::estate::PartnerAccount>,
    /// Whether an invoice is due there when it is issued; otherwise when its
    /// recipient has accepted it.
    pub at_issue: bool,
    /// When a handover becomes due.
    pub clock: emob_service::Clock,
}

impl<J: Journal> core::fmt::Debug for Books<J> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Books")
            .field("documents", &self.folded.state().documents().count())
            .field("halted", &self.halted)
            .finish_non_exhaustive()
    }
}

impl<J: Journal> Books<J> {
    /// Rebuild the service from its journal.
    ///
    /// The chart of accounts is configuration and not a fact: a changed chart
    /// applies to later postings, and each posting made keeps its account.
    ///
    /// # Errors
    ///
    /// [`JournalError::Broken`] when the journal does not chain, and
    /// [`JournalError::Encoding`] when it holds a fact this build cannot read.
    pub fn open(
        ledger: &str,
        zone: emob_core::TimeZone,
        numbering: Numbering,
        chart: ChartOfAccounts,
        journal: J,
    ) -> Result<Self, JournalError> {
        let empty = Billd::new(ledger, zone, numbering).posting_to(chart);
        Ok(Self {
            folded: Folded::open(empty, journal, Billd::apply)?,
            halted: None,
            subscribers: Vec::new(),
            collecting: None,
        })
    }

    /// The folded service, for every question that does not change it.
    #[must_use]
    pub const fn state(&self) -> &Billd {
        self.folded.state()
    }

    /// Erase what names a person and passed its retention on `today`; how many
    /// entries.
    ///
    /// # Errors
    ///
    /// Whatever the journal could not do.
    pub fn sweep(&self, today: time::Date) -> Result<usize, JournalError> {
        self.journal().sweep(today, &Actor::Timer)
    }

    /// The journal under it.
    #[must_use]
    pub const fn journal(&self) -> &J {
        self.folded.journal()
    }

    /// Whether the service has stopped deciding.
    #[must_use]
    pub fn is_halted(&self) -> bool {
        self.halted.is_some()
    }

    fn guard(&self) -> Result<(), BooksError> {
        match &self.halted {
            None => Ok(()),
            Some(why) => Err(BooksError::Halted { why: why.clone() }),
        }
    }

    /// Record a fact as `by`'s, and halt the service if the journal refuses it.
    fn commit(&mut self, by: &Actor, event: &Event, number: &str) -> Result<(), BooksError> {
        match self.folded.note(by, event) {
            Ok(_) => Ok(()),
            Err(source) => {
                self.halted = Some(source.to_string());
                Err(BooksError::Journal {
                    number: number.to_owned(),
                    source,
                })
            }
        }
    }

    /// Issue the invoice that closes a period, and record it.
    ///
    /// # Errors
    ///
    /// [`BooksError::Closing`] for a period already closed, and
    /// [`BooksError::Journal`] where the decision could not be recorded, after
    /// which the service is halted.
    pub fn issue(
        &mut self,
        by: &Actor,
        period: &str,
        issued_on: time::Date,
        invoice: impl FnOnce(String) -> Result<Invoice, emob_billing::BillingError>,
    ) -> Result<String, BooksError> {
        let core = emob_billing::Specification::Core;
        self.issue_as(by, period, issued_on, core, Vec::new(), invoice)
    }

    /// [`Self::issue`], in a stated EN 16931 specification, billing `records`.
    fn issue_as(
        &mut self,
        by: &Actor,
        period: &str,
        issued_on: time::Date,
        specification: emob_billing::Specification,
        records: Vec<String>,
        invoice: impl FnOnce(String) -> Result<Invoice, emob_billing::BillingError>,
    ) -> Result<String, BooksError> {
        self.guard()?;
        let state = self.folded.state_mut();
        let issued = state.issue_as(period, issued_on, specification, records.clone(), invoice)?;
        let delivery_syntax = issued.delivery_syntax;
        let number = issued.invoice.number.clone();
        let invoice = Box::new(issued.invoice.clone());
        state.owe(&number, &self.subscribers);
        let due = self
            .state()
            .issued(&number)
            .filter(|_| self.collects_at_issue())
            .and_then(|document| self.receivable(document));
        if let Some(due) = &due {
            self.folded.state_mut().retail.due(due.clone());
        }
        let event = Event::Issued {
            period: period.to_owned(),
            number: number.clone(),
            invoice,
            records,
            specification,
            delivery_syntax,
            owed_to: self.subscribers.clone(),
            due,
        };
        self.commit(by, &event, &number)?;
        Ok(number)
    }

    /// Owe every document issued from now on to these subscribers as well.
    #[must_use]
    pub fn delivering_to(mut self, subscribers: Vec<String>, syntax: emob_billing::Syntax) -> Self {
        self.folded.state_mut().delivery_syntax = syntax;
        self.subscribers = subscribers;
        self
    }

    /// Hand every invoice of these partners to the account system.
    #[must_use]
    pub fn collected_by(mut self, collecting: Option<Collecting>) -> Self {
        self.collecting = collecting;
        self
    }

    pub(crate) fn subscribers(&self) -> &[String] {
        &self.subscribers
    }

    pub(crate) fn collects_at_issue(&self) -> bool {
        self.collecting.as_ref().is_some_and(|c| c.at_issue)
    }

    /// The handover of a document to the account system: nothing where the
    /// partner has no account there, nothing is owed, or, for a cancellation,
    /// the original did not go there.
    pub(crate) fn receivable(&self, document: &Issued) -> Option<crate::handover::Due> {
        let collecting = self.collecting.as_ref()?;
        let invoice = &document.invoice;
        if invoice.payable_total().is_zero() {
            return None;
        }
        let (account, contract) = if let Some(cancels) = &invoice.cancels {
            let original = self
                .state()
                .retail
                .handovers
                .get(&crate::handover::invoice_reference(&cancels.number))
                .filter(|h| h.state != crate::handover::State::Superseded)?;
            let contract = original.due.receivable.as_ref()?.contract.clone();
            (original.due.account.clone(), contract)
        } else {
            let (partner, _) = document.closes()?;
            let at = collecting.accounts.get(&partner)?;
            (at.account.clone(), at.contract.clone())
        };
        let file = crate::invoice_page::file(document, document.delivery_syntax).ok()?;
        Some(crate::handover::Due::receivable(
            invoice,
            account,
            contract,
            &file,
            (collecting.clock)(),
        ))
    }

    /// Where a document stands with the account system; nothing without one.
    pub(crate) fn collection(&self, document: &Issued) -> Option<crate::cancel::http::Collection> {
        use crate::cancel::http::Collection;
        let collecting = self.collecting.as_ref()?;
        let reference = crate::handover::invoice_reference(&document.invoice.number);
        if let Some(handover) = self.state().retail.handovers.get(&reference) {
            return Some(Collection {
                state: handover.state.as_str(),
                reason: handover.reason.clone(),
            });
        }
        let without_account = document
            .closes()
            .is_some_and(|(partner, _)| !collecting.accounts.contains_key(&partner));
        Some(Collection {
            state: if without_account {
                "no_account"
            } else {
                "not_due"
            },
            reason: None,
        })
    }

    /// The handover of `number`, taken back, where the account system refused it.
    pub(crate) fn refused_handover(&self, number: &str) -> Option<crate::handover::Answered> {
        let handover = self
            .state()
            .retail
            .handovers
            .get(&crate::handover::invoice_reference(number))
            .filter(|h| h.state == crate::handover::State::Refused)?;
        Some(crate::handover::Answered {
            reference: handover.due.reference.clone(),
            state: crate::handover::State::Superseded,
            status: handover.status,
            reason: handover.reason.clone(),
            usage: None,
            at: (self.collecting.as_ref()?.clock)(),
        })
    }

    /// Record a subscriber's answer to a document's event.
    ///
    /// # Errors
    ///
    /// [`BooksError::Journal`] where the fact could not be recorded.
    pub fn announced(
        &mut self,
        by: &Actor,
        number: &str,
        to: &str,
        refused: Option<String>,
    ) -> Result<(), BooksError> {
        self.guard()?;
        self.folded.state_mut().answer(number, to, refused.clone());
        self.commit(
            by,
            &Event::Announced {
                number: number.to_owned(),
                to: to.to_owned(),
                refused,
            },
            number,
        )
    }

    /// Record that the recipient's platform took a document.
    ///
    /// # Errors
    ///
    /// [`BooksError::Closing`] for a number never issued.
    pub fn accepted(
        &mut self,
        by: &Actor,
        number: &str,
        at: time::Date,
        reference: Option<String>,
    ) -> Result<(), BooksError> {
        self.guard()?;
        self.folded
            .state_mut()
            .accepted(number, at, reference.clone())?;
        let due = self
            .state()
            .issued(number)
            .filter(|_| !self.collects_at_issue())
            .and_then(|document| self.receivable(document));
        if let Some(due) = &due {
            self.folded.state_mut().retail.due(due.clone());
        }
        self.commit(
            by,
            &Event::Submitted {
                number: number.to_owned(),
                submission: Submission::Accepted { at, reference },
                due,
            },
            number,
        )
    }

    /// Record that the recipient's platform refused one.
    ///
    /// # Errors
    ///
    /// [`BooksError::Closing`] for a number never issued or already booked.
    pub fn rejected(
        &mut self,
        by: &Actor,
        number: &str,
        at: time::Date,
        reason: impl Into<String>,
    ) -> Result<(), BooksError> {
        self.guard()?;
        let reason = reason.into();
        self.folded
            .state_mut()
            .rejected(number, at, reason.clone())?;
        self.commit(
            by,
            &Event::Submitted {
                number: number.to_owned(),
                submission: Submission::Rejected { at, reason },
                due: None,
            },
            number,
        )
    }

    /// Post an accepted document into the books.
    ///
    /// # Errors
    ///
    /// [`BooksError::Closing`] for every reason [`Billd::book`] gives, and
    /// [`BooksError::Journal`] where the fact could not be recorded.
    pub fn book(&mut self, by: &Actor, number: &str) -> Result<Recorded, BooksError> {
        self.guard()?;
        let recorded = self.folded.state_mut().book(number)?;
        self.commit(
            by,
            &Event::Booked {
                number: number.to_owned(),
            },
            number,
        )?;
        Ok(recorded)
    }

    /// Post every document its recipient took that is in no account yet: a
    /// process killed between the two facts leaves one. A cancellation of an
    /// invoice that was never posted reverses nothing. Returns how many.
    ///
    /// # Errors
    ///
    /// As [`Self::book`], for the first one that could not be posted.
    pub fn book_accepted(&mut self, by: &Actor) -> Result<usize, BooksError> {
        let left: Vec<String> = self
            .state()
            .documents()
            .filter(|d| d.submission.is_accepted() && !d.booked)
            .filter(|d| self.state().reverses_something(&d.invoice))
            .map(|d| d.invoice.number.clone())
            .collect();
        for number in &left {
            self.book(by, number)?;
        }
        Ok(left.len())
    }
}

impl<J: Journal> Books<J> {
    /// Take a record `csmsd` delivered, once.
    ///
    /// Returns `false` for a record already held: the delivery id is the
    /// record's key, so a retry is answered as a duplicate.
    ///
    /// # Errors
    ///
    /// [`BooksError::Journal`] where the receipt could not be recorded, after
    /// which the service is halted.
    pub fn receive(
        &mut self,
        by: &Actor,
        cdr: emob_cdr::Cdr,
        partner: emob_core::PartyId,
        receipt: Option<String>,
    ) -> Result<bool, BooksError> {
        self.receive_bound(by, cdr, partner, receipt, None, None)
    }

    pub(crate) fn receive_bound(
        &mut self,
        by: &Actor,
        cdr: emob_cdr::Cdr,
        partner: emob_core::PartyId,
        receipt: Option<String>,
        retail: Option<crate::retail::Binding>,
        feed_back: Option<emob_cdr::FeedBackCredit>,
    ) -> Result<bool, BooksError> {
        let driver = Driver {
            retail,
            receipt,
            ..Driver::default()
        };
        self.receive_record(by, cdr, partner, driver, (None, feed_back))
    }

    /// Take a partner CPO's record of this provider's driver's charge, as
    /// `roamd` handed it over: once, like a `csmsd` record.
    ///
    /// # Errors
    ///
    /// As [`Self::receive`], and [`BooksError::ConflictingDelivery`] for
    /// another record under a key already held.
    pub fn receive_roamed(
        &mut self,
        by: &Actor,
        cdr: emob_cdr::Cdr,
        partner: emob_core::PartyId,
        retail: crate::retail::Binding,
        roamed: crate::Roamed,
        signed_values: Vec<crate::SignedValue>,
    ) -> Result<bool, BooksError> {
        let driver = Driver {
            retail: Some(retail),
            signed_values,
            ..Driver::default()
        };
        self.receive_record(by, cdr, partner, driver, (Some(roamed), None))
    }

    fn receive_record(
        &mut self,
        by: &Actor,
        mut cdr: emob_cdr::Cdr,
        partner: emob_core::PartyId,
        mut driver: Driver,
        (roamed, feed_back): (Option<crate::Roamed>, Option<emob_cdr::FeedBackCredit>),
    ) -> Result<bool, BooksError> {
        self.guard()?;
        let key = cdr.key.to_string();
        if let Some(prior) = self.state().received.get(&key) {
            if prior.cdr != cdr
                || prior.partner != partner
                || prior.retail != driver.retail
                || prior.roamed != roamed
                || prior.feed_back != feed_back
            {
                return Err(BooksError::ConflictingDelivery);
            }
            return Ok(false);
        }
        let period = crate::period_of(&partner, cdr.ended_at, self.state().zone());
        let subject = driver
            .retail
            .as_ref()
            .map_or(&key, |binding| &binding.emaid)
            .clone();
        driver.reference = cdr.authorization_reference.take();
        let event = Event::Received {
            driver: Personal::new(subject, driver),
            cdr: Box::new(cdr),
            partner,
            period,
            roamed,
            feed_back,
        };
        self.commit(by, &event, &key)?;
        self.folded.state_mut().apply(event);
        Ok(true)
    }

    /// Record a fact and fold it.
    pub(crate) fn record(&mut self, by: &Actor, event: Event, key: &str) -> Result<(), BooksError> {
        self.guard()?;
        self.commit(by, &event, key)?;
        self.folded.state_mut().apply(event);
        Ok(())
    }

    /// Close a retail month: the month, its new section keys and the
    /// handovers it makes due, in one commit.
    pub(crate) fn close_month(
        &mut self,
        by: &Actor,
        month: crate::retail::Closed,
        sections: Vec<crate::retail::SectionKey>,
        due: Vec<crate::handover::Due>,
    ) -> Result<(), BooksError> {
        let account = month.account().to_owned();
        let key = emob_billing::handover::reference(&account, month.period(), month.revision);
        // Both name the payer: kept for the voucher's retention, then erased.
        let event = Event::MonthClosed {
            month: Personal::new(account.clone(), Box::new(month)),
            sections: Personal::new(account, sections),
            due,
        };
        self.record(by, event, &key)
    }

    pub(crate) fn credit(
        &mut self,
        actor: &Actor,
        credit: crate::retail::Credit,
        due: crate::handover::Due,
    ) -> Result<(), BooksError> {
        let key = due.reference.clone();
        let withdrawal = credit.is_withdrawal();
        let credit = Personal::new(credit.account().to_owned(), Box::new(credit));
        let event = if withdrawal {
            Event::WithdrawalCredited { credit, due }
        } else {
            Event::LineCredited { credit, due }
        };
        self.record(actor, event, &key)
    }

    /// Bill the records of one partner's month that no document bills yet.
    ///
    /// The first call closes the month. What arrives later goes on a
    /// supplement, a further invoice for that month, because an invoice states
    /// when its supply was made `[UStG §14(4) Nr. 6]`. A month gets at most one
    /// supplement per calendar month.
    ///
    /// `None` when there is nothing to bill: no record left, only free ones, or
    /// a supplement that waits for the next month.
    ///
    /// # Errors
    ///
    /// [`BooksError::Closing`] for a document `emob-billing` refuses,
    /// [`BooksError::Journal`] otherwise.
    pub fn close(
        &mut self,
        by: &Actor,
        closing: &crate::Closing,
    ) -> Result<Option<String>, BooksError> {
        let state = self.state();
        let period = crate::period_key(&closing.partner, closing.year, closing.month);
        let (key, before) = state.next_closing(&period);
        // The invoices that closed the month; one issued in place of a
        // cancelled one is not a supplement.
        let month = |on: time::Date| (on.year(), u8::from(on.month()));
        if before
            .iter()
            .filter(|d| d.invoice.replaces.is_none())
            .any(|d| month(d.invoice.issued_on) >= month(closing.issued_on))
        {
            return Ok(None);
        }
        let supplements = before.iter().rfind(|d| d.cancelled_by.is_none()).map(|d| {
            format!(
                "Nachberechnung zu Rechnung {}: danach eingegangene Ladevorgänge",
                d.invoice.number
            )
        });
        let records: Vec<String> = state
            .unbilled(&period)
            .map(|received| received.cdr.key.to_string())
            .collect();
        if records.is_empty() {
            return Ok(None);
        }
        let issued_on = closing.issued_on;
        let number = state.numbering.upcoming(issued_on.year(), 0);
        let invoice = match state.document(&number, closing, &records, None, supplements) {
            Ok(invoice) => invoice,
            // Only free sessions so far: they stay open and are billed with the
            // next.
            Err(emob_billing::BillingError::NoLines) => return Ok(None),
            Err(error) => return Err(ClosingError::from(error).into()),
        };
        self.issue_as(by, &key, issued_on, closing.specification, records, |_| {
            Ok(invoice)
        })
        .map(Some)
    }
}

impl Billd {
    /// Whether a document can go to the operator system: a cancellation only
    /// once the invoice it names was answered for.
    pub(crate) fn may_be_sent(&self, document: &Issued) -> bool {
        self.original(document)
            .is_none_or(|d| d.submission != Submission::Issued)
    }

    /// Whether a document's event can go to a subscriber: a cancellation only
    /// once the subscriber answered for the invoice it names.
    pub(crate) fn may_be_told(&self, document: &Issued, to: &str) -> bool {
        self.original(document)
            .is_none_or(|d| d.unannounced().all(|name| name != to))
    }

    fn original(&self, document: &Issued) -> Option<&Issued> {
        self.issued(&document.invoice.cancels.as_ref()?.number)
    }

    /// Whether a document's booking has something to stand on: always for an
    /// invoice, for a cancellation once its original is in the books.
    pub(crate) fn reverses_something(&self, invoice: &Invoice) -> bool {
        invoice
            .cancels
            .as_ref()
            .is_none_or(|c| self.issued(&c.number).is_some_and(|d| d.booked))
    }

    /// The invoice `closing` makes of `records`, in its partner's
    /// specification. One its recipient would refuse is refused here, before
    /// anybody holds it.
    pub(crate) fn document(
        &self,
        number: &str,
        closing: &crate::Closing,
        records: &[String],
        replaces: Option<Cancelled>,
        note: Option<String>,
    ) -> Result<Invoice, emob_billing::BillingError> {
        let mut ledger = emob_cdr::CdrLedger::new();
        let mut receipts = BTreeMap::new();
        for received in records.iter().filter_map(|key| self.received.get(key)) {
            let cdr = &received.cdr;
            let _ = ledger.accept(cdr.clone());
            if let Some(receipt) = &received.receipt {
                receipts.insert(cdr.key.clone(), receipt.clone());
            }
        }
        let first = time::Date::from_calendar_date(closing.year, closing.month, 1)
            .unwrap_or(closing.issued_on);
        let last = first
            .replace_day(closing.month.length(closing.year))
            .unwrap_or(first);
        let mut builder = emob_billing::InvoiceBuilder::new(
            number,
            closing.issued_on,
            (first, last),
            self.zone().clone(),
            closing.seller.clone(),
            closing.buyer.clone(),
        )
        .supplied_from(closing.seller.country.clone(), closing.vat_rate)
        .ledger(&ledger)
        .receipts(receipts)
        .due_on(closing.issued_on + time::Duration::days(14));
        if let Some(payment) = &closing.payment {
            builder = builder.paid_by(payment.clone());
        }
        if let Some(reference) = &closing.buyer_reference {
            builder = builder.buyer_reference(reference.clone());
        }
        if let Some(original) = replaces {
            builder = builder.replacing(original);
        }
        let mut invoice = builder.build()?.value;
        if let Some(note) = note {
            invoice.notes.insert(0, DocumentNote::on_the_document(note));
        }
        emob_billing::en16931::write(&invoice, closing.specification, self.delivery_syntax)?;
        Ok(invoice)
    }

    /// Handovers that need a person: refused ones, and those open since before `since`.
    #[must_use]
    pub fn handovers_needing(
        &self,
        since: time::OffsetDateTime,
    ) -> impl DoubleEndedIterator<Item = (u64, crate::handover::Item)> + '_ {
        use crate::handover::State;
        let queue = &self.retail.handovers;
        queue
            .all()
            .filter(move |(_, h)| match h.state {
                State::Refused => true,
                State::Due | State::Waiting => h.due.at < since,
                State::Accepted | State::Superseded => false,
            })
            .map(|(at, h)| (at, crate::handover::Item::of(h, queue)))
    }

    /// Fold one recorded fact back in. It cannot fail: what goes through a
    /// deciding method again is decided the same way, given the state the
    /// earlier facts rebuilt.
    pub(crate) fn apply(&mut self, event: Event) {
        match event {
            // Past its retention a month is erased, and folds to nothing; the
            // handovers it made due name nobody and stay.
            Event::MonthClosed {
                month,
                sections,
                due,
            } => {
                self.retail.apply(
                    month.into_value().map(|month| *month),
                    sections.into_value().unwrap_or_default(),
                );
                for due in due {
                    self.retail.due(due);
                }
            }
            Event::LineCredited { credit, due } | Event::WithdrawalCredited { credit, due } => {
                if let Some(credit) = credit.into_value() {
                    self.retail.apply_credit(*credit, &due.reference);
                }
                self.retail.due(due);
            }
            Event::HandoverAnswered { answer, next } => {
                let superseded = answer.reference.clone();
                self.retail.handovers.answered(answer);
                if let Some(next) = next {
                    self.retail.handovers.due_instead(&superseded, next);
                }
            }
            Event::HandoverResent { reference } => self.retail.handovers.resent(&reference),
            Event::DeliveryChanged(change) => self.retail.handovers.delivery_changed(change),
            Event::PaymentReported(payment) => self.retail.handovers.paid(&payment),
            Event::FeedIgnored(ignored) => self.retail.handovers.ignored(&ignored),
            Event::FeedRead { after } => self.retail.handovers.read_to(after),
            Event::Cancelled(cancellation) => self.cancelled(*cancellation),
            Event::CancellationProposed {
                number, prepared, ..
            } => self.proposed(number, prepared),
            Event::AgentRefused { .. } => {}
            Event::ProposalDismissed { number, proposal } => self.dismissed(number, proposal),
            Event::Issued {
                period,
                number,
                invoice,
                records,
                specification,
                delivery_syntax,
                owed_to,
                due,
            } => {
                let mut document =
                    Issued::new(*invoice, specification, delivery_syntax, period, records);
                document.owed_to = owed_to;
                self.enter(&number, document);
                if let Some(due) = due {
                    self.retail.due(due);
                }
            }
            Event::Announced {
                number,
                to,
                refused,
            } => self.answer(&number, &to, refused),
            Event::Submitted {
                number,
                submission,
                due,
            } => {
                if let Some(document) = self.issued.get_mut(&number) {
                    document.submission = submission;
                }
                if let Some(due) = due {
                    self.retail.due(due);
                }
            }
            // The postings follow from the document and the chart, and
            // `doubleentry` keys the entry on the invoice number, so a replay
            // records it once.
            Event::Booked { number } => {
                let _ = self.book(&number);
            }
            event @ Event::Received { .. } => self.fold_received(event),
        }
    }

    /// Folds a received record, indexing it for the history that may show it.
    fn fold_received(&mut self, event: Event) {
        let Event::Received {
            mut cdr,
            driver,
            partner,
            period,
            roamed,
            feed_back,
        } = event
        else {
            return;
        };
        let Driver {
            retail,
            reference,
            receipt,
            signed_values,
        } = driver.into_value().unwrap_or_default();
        cdr.authorization_reference = reference;
        let key = cdr.key.to_string();
        let billable = cdr
            .evidence
            .as_ref()
            .is_some_and(|e| e.energy_billable && !e.payload_digests.is_empty())
            && emob_cdr::validate(&cdr).is_settleable();
        // A partner's record names the agreement by the reference emob gave the
        // partner.
        if roamed.is_some()
            && billable
            && let Some(reference) = cdr.authorization_reference.as_deref()
        {
            self.retail
                .index_roamed(reference, cdr.ended_at, key.clone());
        }
        if let Some(binding) = retail.as_ref().filter(|b| !b.agreement.is_empty())
            && (receipt.is_some() || feed_back.is_some())
            && billable
        {
            self.retail
                .index_receipt(binding, cdr.ended_at, key.clone());
        }
        let corrects = cdr.supersedes.as_ref().map(ToString::to_string);
        let fed_back = feed_back.is_some();
        self.received.insert(
            key.clone(),
            crate::Received {
                cdr: *cdr,
                retail,
                roamed,
                feed_back,
                partner,
                period,
                receipt,
                signed_values,
            },
        );
        // Fed-back energy is a credit of the retail month and never open for a
        // partner's invoice.
        if !fed_back {
            self.placed(&key, corrects.as_deref());
        }
    }
}
