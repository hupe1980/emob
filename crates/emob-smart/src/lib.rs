//! `[EnWG §14a]`: which charge points a grid operator may switch down, the minimum power
//! their operator is owed, and an allocation that never exceeds the setpoint.
//!
//! # Which points
//!
//! `[BK6-22-300 Ziff. 2.4.1]` names the *steuerbare Verbrauchseinrichtungen*. The first
//! condition excludes public charging:
//!
//! > ein Ladepunkt für Elektromobile, **der kein öffentlich zugänglicher
//! > Ladepunkt im Sinne des § 2 Nr. 5 der Ladesäulenverordnung (LSV) ist**
//!
//! A depot, a workplace car park or a fleet yard can be inside. [`SteuVe::of`] derives
//! the answer from the charge point's profile.
//!
//! # What the operator is owed
//!
//! `[BK6-22-300 Ziff. 4.5]` guarantees a minimum draw: 4.2 kW per directly controlled
//! device, or `4.2 kW + (n − 1) × GZF × 4.2 kW` for the `n` devices on an
//! energy-management system. [`minimum_for`] computes it, and [`allocate`] holds a site
//! at it when a setpoint is lower.
//!
//! # Five states
//!
//! The setpoint arrives over EEBUS *Limitation of Power Consumption*, and `[LPC §2.3.2]`
//! defines five states; [`GridLimit`] has all of them. Three allow full power for
//! different reasons: the grid operator allows it, it has been silent for hours
//! `[LPC-922]`, or no control box was commissioned. Silence always puts a note on the
//! allocation. In the failsafe, after a restart or 120 seconds after the last heartbeat,
//! the site is limited to its Failsafe Consumption Active Power Limit `[LPC-901/1]`,
//! `[LPC-912]`.
//!
//! # The limit cannot be passed
//!
//! The grid operator's reduction takes precedence over *"marktliche Laststeuerung"*
//! `[BK6-22-300 Ziff. 4.6]`. [`Allocation`] has no constructor and no public fields, only
//! [`allocate`] returns one, and a market plan is a [`Demand`] going in.
//!
//! ```
//! use emob_smart::{Control, Demand, GridLimit, Site, SteuVe, allocate};
//! use emob_core::station::{Accessibility, ChargePointProfile};
//! use rust_decimal::Decimal;
//! use time::macros::{date, datetime};
//!
//! # fn depot(id: &str) -> ChargePointProfile {
//! #     let mut point = ChargePointProfile::bare(id.parse().unwrap(), date!(2026 - 01 - 01));
//! #     point.accessibility = Accessibility::Private;
//! #     point.grid.capacity_kw = Decimal::from(11);
//! #     point
//! # }
//! // Two 11 kW boxes in a yard, on one energy-management system.
//! let devices: Vec<SteuVe> = ["DE*ABC*E00001", "DE*ABC*E00002"]
//!     .iter()
//!     .map(|id| {
//!         SteuVe::of(&depot(id), Control::Ems)
//!             .expect("a private 11 kW point in low voltage is a SteuVe")
//!     })
//!     .collect();
//! let site = Site { connection_kw: Decimal::from(22), devices: devices.clone() };
//!
//! // 4.2 + (2 − 1) × 0.8 × 4.2
//! assert_eq!(site.minimum().kw, Decimal::try_from(7.56)?);
//!
//! // The market wants both boxes flat out; the grid operator has said 8 kW.
//! let plan: Vec<Demand> = devices
//!     .iter()
//!     .map(|device| Demand { evse_id: device.evse_id().clone(), wanted_kw: Decimal::from(11) })
//!     .collect();
//! let allocation = allocate(
//!     &site,
//!     &plan,
//!     &GridLimit::curtailed(Decimal::from(8), datetime!(2026-06-01 18:00 +2)),
//! );
//!
//! assert_eq!(allocation.total_kw(), Decimal::from(8));
//! assert!(allocation.within_ceiling());
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Limits
//!
//! - No wire and no timers: `sited` receives the setpoint and sends the charging
//!   profiles. This crate reads no clock and opens nothing.
//! - Charge points only. `[BK6-22-300 Ziff. 2.4.1]` also names heat pumps, space cooling
//!   and storage; a site with a heat pump over 11 kW on the same energy-management system
//!   is owed more than [`minimum_for`] returns.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic, clippy::nursery)]

pub mod feeder;
pub mod site;
pub mod steuve;

pub use feeder::{Admission, Feeder, FeederError};
pub use site::{
    Allocation, Curtailment, Demand, Failsafe, GridLimit, Site, SmartNote, allocate,
    allocate_around, is_one_ems_group,
};
pub use steuve::{
    Control, Minimum, MinimumRule, SteuVe, THRESHOLD_KW, minimum_for, simultaneity_factor,
};

// Defined in `emob-core`, beside the profile the obligation calendar judges, so a duty
// and a load manager agree on whether `[EnWG §14a]` binds a point.
pub use emob_core::station::{GridConnection, GridLevel, NotSteuVe};
