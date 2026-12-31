//! The German greenhouse-gas quota (*THG-Quote*) for charging: the yearly notification
//! that lets a charge point operator sell the emissions its kilowatt-hours save to a fuel
//! supplier `[38k §5]`.
//!
//! - [`ClaimBuilder`] for metered energy at public points `[38k §6]`,
//! - [`VehicleClaimBuilder`] for a published estimate per vehicle `[38k §7]`,
//! - [`form`] for the rows of the authority's own spreadsheets.
//!
//! # What is refused
//!
//! A point that misses a condition of `[38k §6(3)]` is refused with every [`PointGap`] at
//! once, each with what to do. Energy that no meter signed, or whose signature did not
//! verify, never counts; nor does energy a vehicle fed back.
//!
//! # Announced values are data
//!
//! The emissions of a kilowatt-hour and the estimate per vehicle are announced in the
//! Bundesanzeiger. [`EmissionValues`] and [`Estimates`] ship the known ones with their
//! notice, take a newer one from the caller, and refuse a year without one.
//!
//! # Limits
//!
//! It computes the energy and the kg `CO₂e` the authority certifies `[38k §8(2)]`, not a
//! price: that depends on the fuel supplier's whole balance. It reads no clock; every
//! date is an argument.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

pub mod announced;
pub mod claim;
pub mod error;
pub mod factors;
pub mod form;
pub mod vehicles;
pub mod withdrawn;
pub mod year;

pub use announced::{EmissionValues, Estimates, RenewableSource};
pub use claim::{
    Address, Claim, ClaimBuilder, DirectEvidence, DirectSupply, Operator, Point, PointRecord, Route,
};
pub use error::{PointGap, ThgError, VehicleGap};
pub use factors::{FIRST_COUNTED_YEAR, VehicleClass, counting_factor};
pub use vehicles::{Certificate, FURTHER_FILING_MWH, Vehicle, VehicleClaim, VehicleClaimBuilder};
pub use withdrawn::{Withdrawals, Withdrawn};
pub use year::german_day;
