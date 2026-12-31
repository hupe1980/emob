//! Tariffs: what a session costs, what the driver is shown, and whether the tariff is lawful.
//!
//! [`rate`] prices a finished session, [`describe`] shows the price before it starts
//! `[AFIR Art. 5(4)]`. Both read the same [`PriceComponent`] values of the same [`Tariff`], so
//! the driver is charged the price that was shown.
//!
//! ```
//! use emob_tariff::{Chargeable, Dimension, PriceComponent, Tariff, TariffKind, describe, rate};
//! use emob_core::{Currency, Energy, TimeZone};
//! # use rust_decimal::Decimal;
//! # use std::str::FromStr;
//! # use time::macros::datetime;
//! # let dec = |s: &str| Decimal::from_str(s).unwrap();
//! # let at = datetime!(2026-01-02 10:00 +1);
//! let tariff = Tariff::simple(
//!     "ad-hoc".parse()?,
//!     Currency::EUR,
//!     TariffKind::AdHoc,
//!     TimeZone::new("Europe/Berlin")?,
//!     vec![
//!         PriceComponent::new(Dimension::Flat, dec("0.50")),
//!         PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
//!     ],
//! );
//!
//! // What the driver sees — per kWh first, whatever order it was written in.
//! assert_eq!(describe(&tariff, at).one_line(), "0.49 EUR / kWh · 0.50 EUR / session");
//!
//! // What the driver pays, from the same numbers.
//! let session = Chargeable::energy_only(
//!     Energy::from_kwh(dec("29.500"))?,
//!     at,
//!     at + time::Duration::minutes(30),
//! )?;
//! let rated = rate(&tariff, &session);
//! assert_eq!(rated.gross().to_string(), "14.96 EUR");   // 29.500 × 0.49 + 0.50
//! assert_eq!(rated.tax().to_string(), "2.31 EUR");      // 19 % of the electricity
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Display order
//!
//! Below 50 kW `[AFIR Art. 5(4)]` prescribes the order: price per kWh, per minute, per session,
//! then anything else. [`Dimension`] is declared in that order and derives [`Ord`].
//!
//! # Lawful tariffs
//!
//! At 50 kW and above the ad-hoc price "shall be based on the price per kWh", with an optional
//! occupancy fee per minute. [`check_afir`] tells whether a tariff satisfies that at a given
//! power.
//!
//! # Periods and tiers
//!
//! [`rate`] walks the session's periods in order and carries the energy and time so far, so
//! "the first 10 kWh at 0.39, the rest at 0.59" prices thirty kWh as ten and twenty. The
//! quarter-hour slots of `emob-session` fit as periods.
//!
//! # Lines, adjustments and tax
//!
//! [`rate`] returns one [`Line`] per distinct price and at most one [`Adjustment`], the minimum
//! or maximum. Rounding up to a block size adds a [`RatingNote`]. [`Rated::tax_summary`]
//! returns one [`TaxLine`] per VAT rate, as EN 16931 and `[UStG §14]` require.
//!
//! # No I/O, no clock
//!
//! Every instant is an argument, so a display can also answer "what will this cost at 22:00".

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]

pub mod conformance;
pub mod display;
pub mod rating;
pub mod tariff;
pub mod version;

pub use conformance::{Conformance, Objection, check_afir, check_at, check_pangv};
pub use display::{
    Bound, DisplayLine, NoGesamtpreis, PriceDescription, Tier, describe, describe_gross,
    price_per_minute, worked_total,
};
pub use rating::{
    Adjustment, AdjustmentKind, AdjustmentPart, Chargeable, ChargeableError, Line, Period, Rated,
    RatingNote, Reservation, ReservationOutcome, SessionState, TaxLine, element_matches,
    matching_component, rate, rate_reservation,
};
pub use tariff::{
    Dimension, PriceComponent, PriceLimit, ReservationRestriction, Restrictions, Tariff,
    TariffElement, TariffKind, TaxIncluded, VatBasis,
};
pub use version::{TariffFingerprint, TariffHistory, TariffHistoryError};

pub mod retail;
