//! The OCPP seam: from a charging station's transaction events to a session this workspace
//! bills.
//!
//! # Only signed values are billed
//!
//! OCPP carries two kinds of meter value. The numeric ones (`meterStart`, `meterStop`,
//! `SampledValue.value`) are telemetry. A `SignedMeterValueType` carries an OCMF data set, and
//! only that becomes a billed kilowatt-hour.
//!
//! [`TransactionEvent`] therefore has no numeric field for billing: it carries signed values,
//! instants and the charging state. In the OCA's own example `meterStop` is `108814`, the
//! meter's lifetime register in watt-hours, while the signed difference is `0.636 kWh`
//! `[OCA SMV §5.2]`.
//!
//! # Prices go the other way
//!
//! OCPP 2.1's *Tariff and Cost* block installs a structured tariff on an EVSE, and the station
//! shows its description to the driver before the session `[AFIR Art. 5(4)]`. [`tariff`]
//! carries an [`emob_tariff::Tariff`] onto that object, so the price on the screen is the one
//! that rates the CDR.
//!
//! # What it does not do
//!
//! - It does not speak OCPP: `ocpp-kit` does the framing, the transports and the security
//!   profiles, and delivers the version-neutral [`DomainEvent`] that [`kit`] reads.
//! - It does not verify. [`Transaction::assemble`] gets the bytes out of the transport;
//!   [`emob_eichrecht::Evidence::assemble`] checks them against a registry, never against the
//!   key the station sent.
//!
//! [`DomainEvent`]: ocpp_kit::csms::events::DomainEvent
//!
//! `emob-core`, `emob-session`, `emob-eichrecht`, `emob-tariff` and `emob-cdr` do not depend on
//! `ocpp-kit`: this crate is the only one with both vocabularies.
//!
//! # A whole transaction
//!
//! ```
//! use emob_ocpp::{SignedMeterValue, SignedReading, Transaction, TransactionEvent};
//! use emob_session::{Authorization, EndReason};
//! use emob_core::Direction;
//! # let raw_ocmf = emob_ocpp::fixtures::OCA_OCMF;
//! # let started = time::macros::datetime!(2023-05-19 15:52:39 +2);
//! # let ended = time::macros::datetime!(2023-05-19 15:53:58 +2);
//!
//! let transaction = Transaction::new(
//!     "t-96".parse()?,
//!     "DE*SIM*E00001".parse()?,
//!     Authorization::ad_hoc(),
//! )
//! .with(TransactionEvent::started(started, vec![]))
//! .with(TransactionEvent::ended(
//!     ended,
//!     vec![SignedReading::new(
//!         SignedMeterValue::new(raw_ocmf),
//!         Some("Transaction.End".to_owned()),
//!     )],
//!     EndReason::Local,
//! ));
//!
//! let assembled = transaction.assemble(Direction::Import)?;
//! assert_eq!(
//!     assembled.session.total(Direction::Import).unwrap().to_string(),
//!     "0.636 kWh",
//! );
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic, clippy::doc_markdown)]

pub mod command;
pub mod error;
pub mod fault;
pub mod feed_back;
pub mod fixtures;
pub mod kit;
pub mod setpoint;
pub mod start;
pub mod tariff;
pub mod transaction;

pub use error::SeamError;
pub use setpoint::StationLimit;
pub use start::StartProfile;
pub use tariff::{cost_updated, to_ocpp};
pub use transaction::{
    Assembled, Discharge, EventKind, SignedReading, Transaction, TransactionEvent, record_of,
};

/// The signed meter value, as `ocpp-kit` delivers it, unwrapped from Base64 or plain text and
/// from the `publicKey` envelope.
pub use ocpp_kit::metering::SignedMeterValue;
