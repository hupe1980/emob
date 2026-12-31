//! The roaming edge: one canonical record on every wire, with a note on everything a wire
//! cannot carry.
//!
//! # What is here
//!
//! - [`partner`]: the partners of this node, and which of them receives a record.
//! - [`token`]: the token OCPI requires on every CDR and a canonical session does not hold,
//!   with its check digit verified.
//! - [`crossing`]: the account of a crossing. Every rounded quantity and every fact the wire
//!   has no field for, by JSON Pointer into the partner's document.
//! - [`ocpi`]: CDRs, tariffs and locations on OCPI 2.3.0, and CDRs back. Run
//!   [`ocpi::preflight`] on a partner's document before [`ocpi::inbound`] converts it.
//! - [`oicp`]: CDRs and pricing products on OICP 2.3, for Hubject.
//!
//! # What OCPI cannot say
//!
//! - A duration in hours often has no exact decimal: twenty minutes are a third of an hour.
//!   [`ocpi::cdr::to_ocpi`] rounds and notes the difference.
//! - A charging period has a start and no end. Time the record did not measure is noted.
//! - `AUTH_REQUEST` covers both Plug & Charge, a verified certificate, and `AutoCharge`, a MAC
//!   address that is easy to forge. The note points to the identification strength in the
//!   signed meter record.
//! - Energy has no direction: `ENERGY_EXPORT` is *Session Only*
//!   `[OCPI 2.3.0 §mod_cdrs_cdrdimensiontype_enum]`. Energy the car fed back would settle as a
//!   draw, so it is refused with [`RoamError::ExportNotExpressible`].
//!
//! # Self-roaming
//!
//! A session between an operator's own EMP and its own CPO takes the same path as a partner's.
//!
//! # No I/O, no clock
//!
//! Every instant is an argument, `last_updated` too, so a repeated export gives the same bytes.
//!
//! # An example
//!
//! ```no_run
//! use emob_roam::{Partner, PartnerRegistry, Reach, RoamingToken, TokenType};
//! # let cdr: emob_cdr::Cdr = unimplemented!();
//! # let context: emob_roam::ocpi::cdr::Context<'_> = unimplemented!();
//!
//! let registry = PartnerRegistry::new("DE*CPO".parse()?)
//!     .with(Partner::emsp("NL*TNM".parse()?).on_signed_data());
//!
//! // Routed to the party whose card it was.
//! let Some(Reach::Direct(party)) = registry.reach(&"NL*TNM".parse()?) else {
//!     unreachable!()
//! };
//! let partner = registry.get(&party).unwrap();
//!
//! let crossing = emob_roam::ocpi::cdr::to_ocpi(&cdr, partner, &context)?;
//! for reason in crossing.reasons() {
//!     eprintln!("the crossing cost: {reason}");
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]

pub mod collision;
pub mod crossing;
pub mod error;
pub mod ocpi;
pub mod oicp;
pub mod partner;
pub mod signed;
pub mod token;

pub use crossing::{Crossing, Note};
pub use error::RoamError;
pub use ocpi::inbound::{Inbound, from_ocpi};
pub use ocpi::preflight::{Finding, Report, Severity, SignedDataPolicy, preflight};
// `Role` is `emob-core`'s: two crates state rules about what a party does on an
// OCPI wire, and two enums for one concept is a conversion table between two
// vocabularies that agree.
pub use emob_core::Role;
pub use partner::{DEFAULT_SETTLEMENT_WINDOW, Partner, PartnerRegistry, Reach, Wire};
pub use signed::SignedPayload;
pub use token::{RoamingToken, TokenType};
