//! The charging profile a remote start on a feeder carries.
//!
//! `emob_smart::Feeder::admit` decides what a start may draw and how long it waits. This is
//! the crossing onto OCPP, in each version a station speaks:
//!
//! - **Purpose `TxProfile`, no transaction id.** The CSMS may put a profile in the start
//!   request; its purpose is `TxProfile` and its `transactionId` is not set
//!   `[OCPP 2.0.1 F01.FR.08]` `[OCPP 2.0.1 F01.FR.09]` `[OCPP 2.0.1 F01.FR.11]`. 1.6's
//!   `RemoteStartTransaction` carries the same `TxProfile`.
//! - **`Relative`**: the schedule runs from the start of the transaction, whenever the
//!   driver plugs in.
//! - **The delay.** OCPP 2.1 has `randomizedDelay`, which delays every period but the first
//!   by a random time up to it; a delayed *start* is therefore a first period at zero
//!   `[OCPP 2.1 K01.FR.96]`, and the station draws. 1.6 and 2.0.1 have no such field, so the
//!   delay emob drew is the length of the first period at zero.
//!
//! A station that cannot accept the profile answers `Rejected` `[OCPP 2.0.1 F01.FR.26]`, and
//! the start is refused; a station without smart charging ignores it and answers `Accepted`
//! `[OCPP 2.0.1 F01.FR.12]`, which is why a feeder lists only stations declared smart.

use emob_smart::Admission;
use ocpp_kit::{v1_6, v2_0_1, v2_1};
use rust_decimal::Decimal;

/// Watts in a kilowatt.
const W_PER_KW: Decimal = Decimal::from_parts(1000, 0, 0, false, 0);

/// A `TxProfile` stacked at level zero: nothing else emob sends competes with it.
const STACK_LEVEL: i32 = 0;

/// The profile an admitted start carries, ready for each version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartProfile {
    id: i32,
    limit: ocpp_kit::types::Decimal,
    limit_w: Decimal,
    delay_seconds: u32,
    window_seconds: u32,
}

impl StartProfile {
    /// The profile for an admission, under the station's profile id `id`, with the feeder's
    /// delay window. `None` for a full feeder, and for a limit OCPP's decimal cannot carry
    /// exactly: a limit rounded on the way out is one nobody set.
    #[must_use]
    pub fn of(admission: &Admission, id: i32, window_seconds: u32) -> Option<Self> {
        let Admission::Start {
            limit_kw,
            delay_seconds,
        } = *admission
        else {
            return None;
        };
        let limit_w = limit_kw * W_PER_KW;
        let (limit, carried) = crate::tariff::to_wire(limit_w)?;
        (carried == limit_w).then_some(Self {
            id,
            limit,
            limit_w,
            delay_seconds,
            window_seconds,
        })
    }

    /// The limit, in watts.
    #[must_use]
    pub const fn limit_w(&self) -> Decimal {
        self.limit_w
    }

    /// The delay emob drew, in seconds (the station draws its own under 2.1).
    #[must_use]
    pub const fn delay_seconds(&self) -> u32 {
        self.delay_seconds
    }

    fn delay(&self) -> i32 {
        i32::try_from(self.delay_seconds).unwrap_or(i32::MAX)
    }

    /// The 1.6 profile, for `RemoteStartTransaction.chargingProfile`.
    #[must_use]
    pub fn v1_6(&self) -> v1_6::ChargingProfile {
        let periods = if self.delay_seconds == 0 {
            vec![v1_6::ChargingSchedulePeriod::new(0, self.limit)]
        } else {
            vec![
                v1_6::ChargingSchedulePeriod::new(0, ocpp_kit::types::Decimal::ZERO),
                v1_6::ChargingSchedulePeriod::new(self.delay(), self.limit),
            ]
        };
        v1_6::ChargingProfile::new(
            self.id,
            STACK_LEVEL,
            v1_6::ChargingProfilePurpose::TxProfile,
            v1_6::ChargingProfileKind::Relative,
            v1_6::ChargingSchedule::new(v1_6::ChargingRateUnit::W, periods),
        )
    }

    /// The 2.0.1 profile, for `RequestStartTransaction.chargingProfile`.
    #[must_use]
    pub fn v2_0_1(&self) -> v2_0_1::ChargingProfile {
        let periods = if self.delay_seconds == 0 {
            vec![v2_0_1::ChargingSchedulePeriod::new(0, self.limit)]
        } else {
            vec![
                v2_0_1::ChargingSchedulePeriod::new(0, ocpp_kit::types::Decimal::ZERO),
                v2_0_1::ChargingSchedulePeriod::new(self.delay(), self.limit),
            ]
        };
        v2_0_1::ChargingProfile::new(
            self.id,
            STACK_LEVEL,
            v2_0_1::ChargingProfilePurpose::TxProfile,
            v2_0_1::ChargingProfileKind::Relative,
            vec![v2_0_1::ChargingSchedule::new(
                self.id,
                v2_0_1::ChargingRateUnit::W,
                periods,
            )],
        )
    }

    /// The 2.1 profile: the station draws the delay up to the feeder's window.
    #[must_use]
    pub fn v2_1(&self) -> v2_1::ChargingProfile {
        let mut schedule = if self.window_seconds == 0 {
            v2_1::ChargingSchedule::new(
                self.id,
                v2_1::ChargingRateUnit::W,
                vec![v2_1::ChargingSchedulePeriod::new(0).with_limit(self.limit)],
            )
        } else {
            v2_1::ChargingSchedule::new(
                self.id,
                v2_1::ChargingRateUnit::W,
                vec![
                    v2_1::ChargingSchedulePeriod::new(0).with_limit(ocpp_kit::types::Decimal::ZERO),
                    v2_1::ChargingSchedulePeriod::new(1).with_limit(self.limit),
                ],
            )
        };
        if self.window_seconds > 0 {
            schedule = schedule
                .with_randomized_delay(i32::try_from(self.window_seconds).unwrap_or(i32::MAX));
        }
        v2_1::ChargingProfile::new(
            self.id,
            STACK_LEVEL,
            v2_1::ChargingProfilePurpose::TxProfile,
            v2_1::ChargingProfileKind::Relative,
            vec![schedule],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admitted(limit_kw: i64, delay_seconds: u32) -> Admission {
        Admission::Start {
            limit_kw: Decimal::from(limit_kw),
            delay_seconds,
        }
    }

    fn json<T: serde::Serialize>(value: &T) -> serde_json::Value {
        serde_json::to_value(value).expect("a profile serializes")
    }

    #[test]
    fn a_full_feeder_sends_no_profile() {
        let full = Admission::Full {
            free_kw: Decimal::ONE,
            needed_kw: Decimal::new(414, 2),
        };
        assert_eq!(StartProfile::of(&full, 1, 600), None);
    }

    #[test]
    fn every_version_carries_a_tx_profile_without_a_transaction_id() {
        let profile = StartProfile::of(&admitted(11, 90), 7, 600).expect("admitted");
        assert_eq!(profile.limit_w(), Decimal::from(11_000));
        for wire in [
            json(&profile.v1_6()),
            json(&profile.v2_0_1()),
            json(&profile.v2_1()),
        ] {
            assert_eq!(wire["chargingProfilePurpose"], "TxProfile", "{wire}");
            assert_eq!(wire["chargingProfileKind"], "Relative", "{wire}");
            assert!(wire.get("transactionId").is_none(), "{wire}");
        }
    }

    #[test]
    fn one_six_and_two_zero_one_wait_the_drawn_delay_at_zero() {
        let profile = StartProfile::of(&admitted(11, 90), 7, 600).expect("admitted");
        let v16 = json(&profile.v1_6());
        let periods = &v16["chargingSchedule"]["chargingSchedulePeriod"];
        assert_eq!(periods[0]["startPeriod"], 0);
        assert_eq!(periods[0]["limit"].to_string(), "0");
        assert_eq!(periods[1]["startPeriod"], 90);
        assert_eq!(periods[1]["limit"].to_string(), "11000");
        let v201 = json(&profile.v2_0_1());
        assert_eq!(
            v201["chargingSchedule"][0]["chargingSchedulePeriod"][1]["startPeriod"],
            90
        );
        // No delay drawn: one period from the start.
        let now = StartProfile::of(&admitted(11, 0), 7, 600).expect("admitted");
        assert_eq!(
            json(&now.v1_6())["chargingSchedule"]["chargingSchedulePeriod"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn two_one_lets_the_station_draw_within_the_window() {
        let profile = StartProfile::of(&admitted(11, 90), 7, 600).expect("admitted");
        let v21 = json(&profile.v2_1());
        let schedule = &v21["chargingSchedule"][0];
        assert_eq!(schedule["randomizedDelay"], 600);
        // The first period is never delayed, so the start is a period at zero.
        assert_eq!(
            schedule["chargingSchedulePeriod"][0]["limit"].to_string(),
            "0"
        );
        assert_eq!(schedule["chargingSchedulePeriod"][1]["startPeriod"], 1);
        let no_window = StartProfile::of(&admitted(11, 0), 7, 0).expect("admitted");
        assert!(
            json(&no_window.v2_1())["chargingSchedule"][0]
                .get("randomizedDelay")
                .is_none()
        );
    }
}
