//! The charge point register, and the national access point feed it generates.
//!
//! An operator has to publish its points, their availability and the ad-hoc price, free
//! of charge, through the national access point `[AFIR Art. 20(2)(f)]`: in Germany the
//! Mobilithek, in the DATEX II Recharging profile, from 14 April 2026
//! `[DATEX-II-Profil]`.
//!
//! - **The price** is the [`emob_tariff::Tariff`] that [`emob_tariff::rate`] charges
//!   with, so the feed and the bill show the same number `[AFIR Art. 5(4)]`. [`rate`]
//!   lists what the profile cannot say about it.
//! - **The status** is checked against the register: a decommissioned point cannot be
//!   published as `available`, because [`status::Report`] cannot be built for it
//!   `[LSV26 §4(1)]`, `[DATEX-II-Profil Tab. B.45]`.
//! - **The references** of a status message are checked against the published table; a
//!   consumer would silently drop one that does not resolve. See [`feed`].
//!
//! Callers supply the publication time, so a replay produces the same bytes. The `poid`
//! service schedules and delivers the publications.
//!
//! # An example
//!
//! ```
//! use emob_poi::datex::{InformationStatus, Publisher};
//! use emob_poi::feed::Feed;
//! use emob_poi::rate;
//! use emob_poi::site::*;
//! use emob_core::{EvseId, PartyId, TimeZone};
//! use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
//! use rust_decimal::Decimal;
//!
//! let tariff = Tariff::simple(
//!     "ad-hoc".parse()?,
//!     emob_core::Currency::EUR,
//!     TariffKind::AdHoc,
//!     emob_core::TimeZone::new("Europe/Berlin")?,
//!     vec![PriceComponent::new(Dimension::Energy, Decimal::from_str_exact("0.49")?)],
//! );
//! let (published_rate, notes) = rate::publish(&tariff, "rate-1");
//! assert!(notes.is_empty());
//!
//! let point = ChargingPoint::new(
//!     Facility::new("point-1"),
//!     EvseId::parse("DE*ABC*E00001")?,
//!     Connector::new(ConnectorType::Iec62196T2Combo, Decimal::from(150)),
//! );
//! let site = Site::new(
//!     Facility::new("site-1"),
//!     "Musterstadt Nord",
//!     Coordinates {
//!         latitude: Decimal::from_str_exact("50.779599")?,
//!         longitude: Decimal::from_str_exact("6.104507")?,
//!     },
//!     Address::default(),
//!     TimeZone::new("Europe/Berlin")?,
//!     vec![Station::new(
//!         Facility::new("station-1"),
//!         PartyId::new("DE", "ABC")?,
//!         vec![point],
//!     )],
//! );
//!
//! let feed = Feed {
//!     publisher: Publisher {
//!         country: "DE".to_owned(),
//!         national_identifier: "DE-NAP-Example".to_owned(),
//!         language: "de".to_owned(),
//!     },
//!     information_status: InformationStatus::Test,
//!     table: Facility::new("table-1"),
//!     table_name: Some("Region Nord".to_owned()),
//!     sites: vec![site],
//!     rate_for: &|_| Some(published_rate.clone()),
//! };
//!
//! let json = feed
//!     .table(time::macros::datetime!(2026-04-14 00:00 UTC))?
//!     .to_json()?;
//!
//! // The price in the national access point feed is the tariff's own decimal.
//! assert!(json.contains(r#""value":0.49"#));
//! // …and 150 kW is published as the watts the profile asks for.
//! assert!(json.contains(r#""maxPowerAtSocket":150000"#));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic, clippy::doc_markdown)]

pub mod datex;
pub mod error;
pub mod feed;
pub mod rate;
pub mod site;
pub mod status;

// `emob-core`'s vocabulary: the compliance profile `[AFIR Anh. II 1.1]` judges and the
// feed read the same connectors.
pub use emob_core::ConnectorType;
pub use error::{PoiError, Result};
pub use feed::Feed;
pub use rate::{Rate, RateNote};
pub use site::{ChargingPoint, Connector, Facility, Site, Station};
pub use status::{Lifecycle, PointStatus, Report};
