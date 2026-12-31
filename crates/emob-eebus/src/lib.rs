//! The § 14a wire: a grid operator's setpoint read off a SPINE datagram as an exact
//! decimal, and the LPC state of a site as the ceiling an allocation is held to.
//!
//! `eebus` implements *Limitation of Power Consumption*. Its
//! [`ControllableSystem`](eebus::usecases::limitation::ControllableSystem) is the state
//! machine: heartbeat, failsafe, opening sequence and refusals. This crate connects it to
//! `emob-smart`:
//!
//! 1. [`watts_of`] and [`kilowatts_of`] read a `ScaledNumber`, a mantissa and a power of
//!    ten, without rounding.
//! 2. [`limit_of`] turns the machine's state into the [`emob_smart::GridLimit`] that
//!    `emob_smart::allocate` takes.
//!
//! # No I/O, no clock
//!
//! Every instant is an argument; the sockets, the TLS and the mDNS are in `sited`.
//! `eebus` is used without its `runtime` feature, so there is no tokio here.
//!
//! ```
//! use core::time::Duration;
//! use eebus::model::ScaledNumber;
//! use eebus::usecases::limitation::{ControllableSystem, CsConfig, LimitWrite, LocalDecision};
//! use emob_eebus::{limit_of, watts_of};
//! use rust_decimal::Decimal;
//! use time::macros::datetime;
//!
//! // 42 × 10² watts, off the wire, exactly.
//! assert_eq!(watts_of(&ScaledNumber::new(42, 2)), Some(Decimal::from(4200)));
//!
//! // The kit's machine decides; a heartbeat, then a limit.
//! let config = CsConfig::new(7_560, Duration::from_secs(7_200)).on_cem();
//! let mut system = ControllableSystem::new(config, Duration::ZERO)?;
//! system.on_heartbeat(Duration::from_secs(1));
//! let write = LimitWrite::active(4_200);
//! system.on_limit_write(&write, LocalDecision::Apply, Duration::from_secs(2));
//!
//! let limit = limit_of(&system, datetime!(2026-06-01 18:00 +2)).expect("4200 W is a decimal");
//! assert_eq!(limit.lpc_state(), Some("limited"));
//! assert_eq!(limit.stated_kw(), Some(Decimal::from_str_exact("4.2")?));
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic, clippy::nursery)]

mod limit;

pub use limit::{kilowatts_of, limit_of, watts_of};
