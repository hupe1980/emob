//! The domain model every other `emob` crate is written against: identifiers, quantities,
//! the facts about a charge point, and the regulatory calendar those facts are judged
//! against.
//!
//! - [`ids`] — [`EvseId`], [`Emaid`] and others: canonical equality, and a `Display` that
//!   returns the text that arrived.
//! - [`quantity`] — [`Energy`], [`Money`], [`Currency`], [`Direction`]: exact decimals,
//!   direction as a field, rounding to the currency's minor unit.
//! - [`identification`] — [`IdentificationStrength`]: how strongly a session is tied to a
//!   person.
//! - [`period`] — [`QuarterHour`], the settlement grid, and [`ClockResolution`], the
//!   shortest span an invoice may bill.
//! - [`station`] — [`ChargePointProfile`] and [`ProviderProfile`]: the facts about a
//!   charge point and a provider that regulation asks about.
//! - [`zone`] — [`TimeZone`]: the IANA zone a tariff's wall clock is read in.
//! - [`crossing`] — [`Crossing`] and [`Note`]: a value carried onto a wire, and what it
//!   lost.
//! - [`obligation`] — the obligation calendar: AFIR, DA-656, LSV 2026, MessEG/PTB-A,
//!   NIS2, CRA and the THG preconditions as dated, cited rules, with
//!   [`assess`](obligation::assess()) and
//!   [`assess_provider`](obligation::assess_provider()).
//!
//! # No I/O, no clock
//!
//! Nothing here reads a clock, a socket or a file; every function that needs an instant
//! takes it as an argument. `just purity` checks it.
//!
//! # Example
//!
//! ```
//! use emob_core::obligation::{assess, Verdict};
//! use emob_core::station::{AdHocPayment, ChargePointProfile, V2gCommunication};
//! use time::macros::date;
//!
//! let mut point = ChargePointProfile::bare("DE*AB7*E840*6487".parse()?, date!(2026-06-01));
//! point.ad_hoc_payment = AdHocPayment::CardReader;
//! point.v2g = V2gCommunication::both_generations();
//!
//! let report = assess(&point, date!(2027-01-01));
//! for finding in report.failing() {
//!     println!("{} — {}", finding.obligation.citation, finding.obligation.remedy);
//! }
//! assert_eq!(report.verdict(), Verdict::Failing); // the data and register duties are still open
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]

pub mod activity;
mod check_digit;
pub mod crossing;
pub mod error;
pub mod identification;
pub mod ids;
pub mod obligation;
pub mod period;
pub mod quantity;
pub mod station;
pub mod wire;
pub mod zone;

pub use activity::Activity;
pub use crossing::{Crossing, Note};
pub use error::{CoreError, IdError, QuantityError, Result};
pub use identification::IdentificationStrength;
pub use ids::{
    CdrId, ContractId, Emaid, EvcoId, EvseId, LocationId, PartyId, Role, SessionId, StationId,
    TariffId,
};
pub use period::{ClockResolution, ClockResolutionError, QuarterHour};
pub use quantity::{APPORTIONED_SCALE, Currency, Direction, Energy, Money, apportion};
pub use station::{
    Accessibility, AdHocPayment, AdditionalPrices, ArbeitspreisIndication, ChargePointProfile,
    ChargingMode, ConnectorType, CurrentType, DataPublication, EichfristRefusal,
    EnergyMeasurementPoint, Formelsatz, FurtherIdentifiers, MeteringPosture, MispelPosture,
    Nis2Class, Notice, OperatorChange, Ownership, PriceConduct, PriceTransparency, ProviderProfile,
    QuotaPosture, RegisterPublication, Registration, Reverification, RiskManagement,
    UndertakingProfile, V2gCommunication, V2gProtocol, VerificationApplication,
};
pub use zone::{Local, TimeZone, ZoneError};
