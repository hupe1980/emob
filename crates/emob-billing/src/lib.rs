//! Rated charging records, turned into an invoice and its postings.
//!
//! | Module | What it does |
//! |---|---|
//! | [`invoice`] | assembles a month of records into one document, rounds once at the line and states the difference |
//! | [`tax`] | decides who owes the VAT and in which country. For a roaming settlement that is not the country the charge point stands in `[UStG §3g]` |
//! | [`en16931`] | writes the e-invoice, after validating it against its profile |
//! | [`postings`] | the balanced bookkeeping entry, by role |
//! | [`handover`] | a closed retail month as the lines an account system bills |
//!
//! # What this crate does not do
//!
//! - **Price.** `emob-tariff` rates a session and `emob-cdr` carries the result.
//! - **Read a clock or pick a time zone.** The issue date, the due date and the
//!   operator's billing zone are arguments, so a replayed run produces the same bytes.
//! - **Collect.** An invoice names the mandate or the account it is paid by; drawing the
//!   money, returned debits and reminders are the account system's.
//! - **Name accounts.** [`postings`] addresses movements by [`postings::Role`]; a service
//!   maps them onto its own chart.
//!
//! # A month, end to end
//!
//! ```no_run
//! use emob_billing::{Counterparty, InvoiceBuilder, TaxStatus, en16931, postings};
//! use rust_decimal::Decimal;
//! use std::str::FromStr;
//! use time::macros::date;
//! # let ledger: emob_cdr::CdrLedger = unimplemented!();
//!
//! let cpo = Counterparty::new(
//!     "Stadtwerke Musterstadt GmbH",
//!     "Musterstadt",
//!     TaxStatus::business("DE", "DE123456789"),
//! );
//! // An e-mobility provider in France buys sessions to sell on, so the place of
//! // supply moves with it and the tax is the recipient's [UStG §3g].
//! let emsp = Counterparty::new(
//!     "Mobilité SAS",
//!     "Lyon",
//!     TaxStatus::reseller("FR", "FR12345678901"),
//! );
//!
//! let crossing = InvoiceBuilder::new(
//!         "R-2026-0007",
//!         date!(2026 - 07 - 01),
//!         (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
//!         emob_core::TimeZone::new("Europe/Berlin")?,
//!         cpo,
//!         emsp,
//!     )
//!     .supplied_from("DE", Decimal::from_str("19")?)
//!     // `live`, not `iter`: a correction is a new record, and summing both
//!     // bills the session twice.
//!     .ledger(&ledger)
//!     .due_on(date!(2026 - 07 - 15))
//!     .build()?;
//!
//! let invoice = crossing.value;
//! assert!(invoice.reconciles());
//!
//! // The document, and the verdict on it before anything is sent.
//! let crossed = en16931::to_en16931(&invoice, en16931::Specification::Core)?;
//! assert!(crossed.value.is_valid(), "{:?}", crossed.value.reasons().collect::<Vec<_>>());
//!
//! // …and the books, balanced before a single account is named.
//! assert!(postings::postings_for(&invoice).balances());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic, clippy::nursery)]
#![allow(
    clippy::module_name_repetitions,
    reason = "`InvoiceBuilder` in `invoice` is the name the type has everywhere else"
)]

pub mod en16931;
pub mod error;
pub mod handover;
pub mod invoice;
pub mod payment;
pub mod postings;
pub mod tax;

pub use en16931::{Specification, Syntax};
pub use error::BillingError;
pub use invoice::{
    Cancelled, Contact, Counterparty, DocumentAdjustment, DocumentAdjustmentKind, DocumentKind,
    Invoice, InvoiceBuilder, InvoiceLine, PaymentDetails, Subscription, TaxSubtotal, unit_code,
};
pub use postings::{Posting, Postings, Role, Side};
pub use tax::{TaxStatus, TaxTreatment, VatCategory, VatRates};
