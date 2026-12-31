//! Charging sessions: how they were authorised, what the meter said, and how
//! the energy divides across the quarter hours the market settles in.
//!
//! - [`auth`]: the paths a session can be authorised by.
//! - [`meter`]: cumulative register readings and why each was taken.
//! - [`session`]: the session as a state machine that keeps when each state was
//!   entered.
//! - [`split`]: the quarter-hour split, with the provenance of every slot.
//! - [`mispel`]: a bidirectional site's month under the Bundesnetzagentur's
//!   `MiSpeL` Festlegung.
//! - [`success`] and [`reliability`]: the charging success rate per day, and
//!   the month report.
//!
//! [`split::into_quarter_hours`] computes the cumulative value at each boundary
//! once and takes differences, so the slots add up to the total exactly:
//!
//! ```
//! use emob_session::{MeterReading, MeterSeries, ReadingContext, split};
//! use emob_core::{Direction, Energy};
//! use rust_decimal::Decimal;
//! use std::str::FromStr;
//! use time::macros::datetime;
//!
//! # let kwh = |s: &str| Energy::from_kwh(Decimal::from_str(s).unwrap()).unwrap();
//! // 10:01 to 10:22 — the boundary at 10:15 falls two thirds of the way through,
//! // and 7 kWh times two thirds does not terminate.
//! let series = MeterSeries::new(Direction::Import, vec![
//!     MeterReading::new(datetime!(2026-01-02 10:01 +1), kwh("0"), Direction::Import, ReadingContext::TransactionBegin),
//!     MeterReading::new(datetime!(2026-01-02 10:22 +1), kwh("7"), Direction::Import, ReadingContext::TransactionEnd),
//! ])?;
//!
//! let split = split::into_quarter_hours(&series)?;
//! assert!(split.conserves());   // exactly 7 kWh, across two slots
//! assert!(!split.fully_measured());  // …and it says it had to interpolate
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Nothing here reads a clock, a socket or a file; every instant is an
//! argument.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]
#![allow(clippy::module_name_repetitions)]

pub mod auth;
pub mod meter;
pub mod mispel;
pub mod reliability;
pub mod session;
pub mod split;
pub mod success;

pub use auth::{AuthError, AuthPath, Authorization, Subject, TokenRef};
pub use meter::{MeterError, MeterReading, MeterSeries, ReadingContext};
pub use session::{EndReason, Session, SessionError, SessionState, StateChange};
pub use split::{Idle, Provenance, SessionSplit, Slot, SplitError};
// Re-exported because every consumer of a `Slot` needs it.
pub use emob_core::QuarterHour;
