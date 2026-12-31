//! The § 14a allocation, carried to the stations that have to obey it.
//!
//! `emob_smart::allocate` decides what each point of a site may draw. This is the crossing onto
//! OCPP, in each version a station speaks.
//!
//! # `ChargingStationMaxProfile`
//!
//! The grid operator's reduction ranks above *marktliche Laststeuerung*
//! `[BK6-22-300 Ziff. 4.6]`. A station takes the lowest limit of the purposes in force
//! `[OCPP 2.1 Part 2 §K, 3.4]`, so the setpoint is the station's maximum
//! (`ChargePointMaxProfile` in 1.6) on EVSE or connector 0, which no transaction profile can
//! raise. A CSMS may not send `ChargingStationExternalConstraints`
//! `[OCPP 2.1 Part 2 K01.FR.22]`.
//!
//! # Two profiles
//!
//! | Profile | Stack level | Ends |
//! |---|---|---|
//! | [`StationLimit::standing`] | 0 | never: what the station may draw when nobody steers it |
//! | [`StationLimit::leased`] | 1 | after its lease, unless renewed: what it may draw now |
//!
//! The higher level leads while it is valid. When a controller, a CSMS or a link fails, the
//! lease runs out and the standing profile applies.
//!
//! # Watts, rounded down
//!
//! A limit crosses in whole watts, rounded down, so it is never above what was allowed. A
//! station that takes no watts is asked in amperes ([`StationLimit::in_amps`]), rounded down to
//! the tenth OCPP 1.6 allows.

use ocpp_kit::{v1_6, v2_0_1, v2_1};
use rust_decimal::{Decimal, RoundingStrategy};
use time::{Duration, OffsetDateTime};

/// Watts in a kilowatt.
const W_PER_KW: Decimal = Decimal::from_parts(1000, 0, 0, false, 0);

/// The nominal phase voltage `[BK6-22-300]` reckons with (4.14 kW = 3 × 230 V × 6 A).
const PHASE_VOLTS: u32 = 230;

/// The id of the standing profile on its station. Fixed, so a new one replaces
/// the last. A feeder's start profile is numbered by the time and is never this
/// small.
pub const STANDING_ID: i32 = 14_000;
/// The id of the leased profile on its station.
pub const LEASED_ID: i32 = 14_001;

/// How far before "now" a schedule starts, so that a station whose clock runs
/// a little behind applies it at once.
const CLOCK_SLACK: Duration = Duration::seconds(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Lease {
    seconds: i32,
    ends: ocpp_kit::types::DateTime,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unit {
    Watts,
    Amps,
}

/// What one station may draw, ready for each OCPP version.
///
/// ```
/// use emob_ocpp::StationLimit;
/// use rust_decimal::Decimal;
/// use time::macros::datetime;
///
/// let now = datetime!(2026-06-01 18:00 +2);
/// let limit = StationLimit::leased(Decimal::from_str_exact("4.2")?, now, 300).expect("in range");
/// let profile = serde_json::to_value(limit.v2_0_1())?;
/// assert_eq!(profile["chargingProfilePurpose"], "ChargingStationMaxProfile");
/// assert_eq!(profile["stackLevel"], 1);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StationLimit {
    limit: Decimal,
    wire: ocpp_kit::types::Decimal,
    unit: Unit,
    phases: u8,
    from: ocpp_kit::types::DateTime,
    lease: Option<Lease>,
}

impl StationLimit {
    /// What the station may draw whenever no lease applies. [`None`] for a
    /// negative power or one OCPP cannot carry.
    #[must_use]
    pub fn standing(kw: Decimal, now: OffsetDateTime) -> Option<Self> {
        Self::of(kw, now, None)
    }

    /// What the station may draw until `seconds` from `now`.
    #[must_use]
    pub fn leased(kw: Decimal, now: OffsetDateTime, seconds: u32) -> Option<Self> {
        let ends = now.checked_add(Duration::seconds(i64::from(seconds)))?;
        let slack = i32::try_from(CLOCK_SLACK.whole_seconds()).ok()?;
        let lease = Lease {
            seconds: i32::try_from(seconds).ok()?.checked_add(slack)?,
            ends: crate::tariff::instant(ends).ok()?,
        };
        Self::of(kw, now, Some(lease))
    }

    fn of(kw: Decimal, now: OffsetDateTime, lease: Option<Lease>) -> Option<Self> {
        if kw.is_sign_negative() && !kw.is_zero() {
            return None;
        }
        let watts = kw.checked_mul(W_PER_KW)?.trunc();
        Some(Self {
            limit: watts,
            wire: crate::tariff::to_wire(watts)
                .filter(|(_, carried)| *carried == watts)?
                .0,
            unit: Unit::Watts,
            phases: 3,
            from: crate::tariff::instant(now.checked_sub(CLOCK_SLACK)?).ok()?,
            lease,
        })
    }

    /// The phases the station may use for it; three unless told otherwise, as
    /// OCPP has it for a limit that names none. One phase is how a limit below
    /// three times 6 A is charged at. [`None`] outside one to three.
    #[must_use]
    pub fn on_phases(self, phases: u8) -> Option<Self> {
        ((1..=3).contains(&phases) && self.unit == Unit::Watts).then_some(Self { phases, ..self })
    }

    /// The same limit in amperes per phase, for a station that answered
    /// `Rejected` to watts.
    #[must_use]
    pub fn in_amps(self) -> Option<Self> {
        if self.unit != Unit::Watts {
            return None;
        }
        let amps = (self.limit / Decimal::from(PHASE_VOLTS * u32::from(self.phases)))
            .round_dp_with_strategy(1, RoundingStrategy::ToZero);
        Some(Self {
            limit: amps,
            wire: crate::tariff::to_wire(amps)?.0,
            unit: Unit::Amps,
            ..self
        })
    }

    /// The number the station is sent, in watts, or in amperes per phase after
    /// [`Self::in_amps`].
    #[must_use]
    pub const fn sent(&self) -> Decimal {
        self.limit
    }

    const fn id(&self) -> i32 {
        if self.lease.is_some() {
            LEASED_ID
        } else {
            STANDING_ID
        }
    }

    const fn stack_level(&self) -> i32 {
        if self.lease.is_some() { 1 } else { 0 }
    }

    /// The 1.6 profile, for connector 0.
    #[must_use]
    pub fn v1_6(&self) -> v1_6::ChargingProfile {
        let period = v1_6::ChargingSchedulePeriod::new(0, self.wire)
            .with_number_phases(i32::from(self.phases));
        let unit = match self.unit {
            Unit::Watts => v1_6::ChargingRateUnit::W,
            Unit::Amps => v1_6::ChargingRateUnit::A,
        };
        let mut schedule =
            v1_6::ChargingSchedule::new(unit, vec![period]).with_start_schedule(self.from);
        if let Some(lease) = self.lease {
            schedule = schedule.with_duration(lease.seconds);
        }
        let profile = v1_6::ChargingProfile::new(
            self.id(),
            self.stack_level(),
            v1_6::ChargingProfilePurpose::ChargePointMaxProfile,
            v1_6::ChargingProfileKind::Absolute,
            schedule,
        );
        match self.lease {
            Some(lease) => profile.with_valid_to(lease.ends),
            None => profile,
        }
    }

    /// The 2.0.1 profile, for EVSE 0.
    #[must_use]
    pub fn v2_0_1(&self) -> v2_0_1::ChargingProfile {
        let period = v2_0_1::ChargingSchedulePeriod::new(0, self.wire)
            .with_number_phases(i32::from(self.phases));
        let unit = match self.unit {
            Unit::Watts => v2_0_1::ChargingRateUnit::W,
            Unit::Amps => v2_0_1::ChargingRateUnit::A,
        };
        let mut schedule = v2_0_1::ChargingSchedule::new(self.id(), unit, vec![period])
            .with_start_schedule(self.from);
        if let Some(lease) = self.lease {
            schedule = schedule.with_duration(lease.seconds);
        }
        let profile = v2_0_1::ChargingProfile::new(
            self.id(),
            self.stack_level(),
            v2_0_1::ChargingProfilePurpose::ChargingStationMaxProfile,
            v2_0_1::ChargingProfileKind::Absolute,
            vec![schedule],
        );
        match self.lease {
            Some(lease) => profile.with_valid_to(lease.ends),
            None => profile,
        }
    }

    /// The 2.1 profile, for EVSE 0.
    #[must_use]
    pub fn v2_1(&self) -> v2_1::ChargingProfile {
        let period = v2_1::ChargingSchedulePeriod::new(0)
            .with_limit(self.wire)
            .with_number_phases(i32::from(self.phases));
        let unit = match self.unit {
            Unit::Watts => v2_1::ChargingRateUnit::W,
            Unit::Amps => v2_1::ChargingRateUnit::A,
        };
        let mut schedule = v2_1::ChargingSchedule::new(self.id(), unit, vec![period])
            .with_start_schedule(self.from);
        if let Some(lease) = self.lease {
            schedule = schedule.with_duration(lease.seconds);
        }
        let profile = v2_1::ChargingProfile::new(
            self.id(),
            self.stack_level(),
            v2_1::ChargingProfilePurpose::ChargingStationMaxProfile,
            v2_1::ChargingProfileKind::Absolute,
            vec![schedule],
        );
        match self.lease {
            Some(lease) => profile.with_valid_to(lease.ends),
            None => profile,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-06-01 18:00 UTC);

    fn kw(value: &str) -> Decimal {
        Decimal::from_str_exact(value).expect("a decimal")
    }

    fn every(limit: &StationLimit) -> [serde_json::Value; 3] {
        let mut v16 = serde_json::to_value(limit.v1_6()).expect("json");
        v16["chargingSchedule"] = serde_json::json!([v16["chargingSchedule"]]);
        [
            v16,
            serde_json::to_value(limit.v2_0_1()).expect("json"),
            serde_json::to_value(limit.v2_1()).expect("json"),
        ]
    }

    #[test]
    fn a_limit_is_the_stations_maximum_in_every_version() {
        let limit = StationLimit::standing(kw("4.2"), NOW).expect("in range");
        let purposes = [
            "ChargePointMaxProfile",
            "ChargingStationMaxProfile",
            "ChargingStationMaxProfile",
        ];
        for (wire, purpose) in every(&limit).into_iter().zip(purposes) {
            assert_eq!(wire["chargingProfilePurpose"], purpose);
            assert_eq!(wire["chargingProfileKind"], "Absolute");
            let schedule = &wire["chargingSchedule"][0];
            assert_eq!(schedule["chargingRateUnit"], "W");
            assert_eq!(
                schedule["chargingSchedulePeriod"][0]["limit"].to_string(),
                "4200"
            );
            assert!(schedule["startSchedule"].is_string(), "[K01.FR.40]");
        }
    }

    #[test]
    fn a_standing_limit_never_ends_and_a_lease_does_above_it() {
        for wire in every(&StationLimit::standing(kw("4.2"), NOW).expect("in range")) {
            assert_eq!(wire["stackLevel"], 0);
            assert!(wire.get("validTo").is_none(), "{wire}");
            assert!(wire["chargingSchedule"][0].get("duration").is_none());
        }
        for wire in every(&StationLimit::leased(kw("11"), NOW, 300).expect("in range")) {
            assert_eq!(wire["stackLevel"], 1);
            assert!(
                wire["validTo"]
                    .as_str()
                    .is_some_and(|to| to.starts_with("2026-06-01T18:05:00")),
                "{wire}"
            );
            // It starts a minute early for a slow clock, and ends with the lease.
            assert_eq!(wire["chargingSchedule"][0]["duration"], 360);
        }
    }

    #[test]
    fn a_limit_is_only_ever_rounded_down() {
        let third = StationLimit::standing(kw("3.6666"), NOW).expect("in range");
        assert_eq!(third.sent(), Decimal::from(3666));
        // 4200 / 690 = 6.087 A: 6.0 A, not 6.1.
        let amps = StationLimit::standing(kw("4.2"), NOW)
            .and_then(StationLimit::in_amps)
            .expect("three phases");
        assert_eq!(amps.sent(), Decimal::from(6));
        for wire in every(&amps) {
            let schedule = &wire["chargingSchedule"][0];
            assert_eq!(schedule["chargingRateUnit"], "A");
            assert_eq!(schedule["chargingSchedulePeriod"][0]["numberPhases"], 3);
        }
    }

    #[test]
    fn a_limit_nobody_can_draw_is_no_limit() {
        assert_eq!(StationLimit::standing(kw("-1"), NOW), None);
        assert_eq!(StationLimit::standing(Decimal::MAX, NOW), None);
        let watts = StationLimit::standing(kw("4.2"), NOW).expect("in range");
        assert_eq!(watts.on_phases(0), None);
        assert_eq!(watts.on_phases(4), None);
        // 2.4 kW is under three times 6 A: one phase carries it at 10.4 A.
        let single = StationLimit::standing(kw("2.4"), NOW)
            .and_then(|limit| limit.on_phases(1))
            .expect("one phase");
        assert_eq!(single.in_amps().expect("amperes").sent(), kw("10.4"));
        for wire in every(&single) {
            let period = &wire["chargingSchedule"][0]["chargingSchedulePeriod"][0];
            assert_eq!(period["numberPhases"], 1);
        }
        assert!(StationLimit::leased(Decimal::ZERO, NOW, 300).is_some());
    }
}
