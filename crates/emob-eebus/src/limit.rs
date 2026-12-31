//! Reading power and state off the kit, without going through a float.

use eebus::model::ScaledNumber;
use eebus::usecases::limitation::{ControllableSystem, HEARTBEAT_TIMEOUT, LimitationState};
use emob_smart::GridLimit;
use rust_decimal::Decimal;
use time::OffsetDateTime;

/// The value of a `ScaledNumber`, exactly: `number × 10^scale`. An absent `scale` is
/// zero, as the Resource Specification says.
///
/// [`None`] where there is no `number`, or where a `Decimal` cannot hold the value; no
/// limit may be applied that the peer did not send.
///
/// ```
/// # use emob_eebus::watts_of;
/// # use eebus::model::ScaledNumber;
/// # use rust_decimal::Decimal;
/// assert_eq!(watts_of(&ScaledNumber::new(42, 2)), Some(Decimal::from(4200)));
/// assert_eq!(watts_of(&ScaledNumber::new(414, 1)), Some(Decimal::from(4_140)));
/// ```
#[must_use]
pub fn watts_of(value: &ScaledNumber) -> Option<Decimal> {
    let canonical = value.canonical();
    let mantissa = i128::from(canonical.number?.get());
    let scale = i32::from(canonical.scale.map_or(0, eebus::model::Scale::get));
    if scale <= 0 {
        return Decimal::try_from_i128_with_scale(mantissa, scale.unsigned_abs()).ok();
    }
    let factor = 10_i128.checked_pow(scale.unsigned_abs())?;
    Decimal::try_from_i128_with_scale(mantissa.checked_mul(factor)?, 0).ok()
}

/// The same value in kilowatts, exactly, or [`None`] where three more decimal
/// places do not fit.
#[must_use]
pub fn kilowatts_of(value: &ScaledNumber) -> Option<Decimal> {
    let watts = watts_of(value)?;
    let mut kw = watts;
    kw.set_scale(watts.scale().checked_add(3)?).ok()?;
    Some(kw.normalize())
}

/// The state of the kit's machine as the ceiling a site is held to.
///
/// `since` is when the machine entered its state. The failsafe is entered
/// [`HEARTBEAT_TIMEOUT`] after the last heartbeat `[LPC-912]`, so subtracting it gives
/// when the control box was last heard.
///
/// [`None`] when the machine holds a value no `Decimal` does; `sited` refuses such a
/// write before it reaches the machine.
#[must_use]
pub fn limit_of(system: &ControllableSystem, since: OffsetDateTime) -> Option<GridLimit> {
    let held = |value: Option<ScaledNumber>| value.as_ref().and_then(kilowatts_of);
    Some(match system.state() {
        LimitationState::Init => GridLimit::Initializing {
            limit_kw: held(system.effective_limit().scaled())?,
        },
        LimitationState::Limited => {
            GridLimit::curtailed(held(system.effective_limit().scaled())?, since)
        }
        LimitationState::UnlimitedControlled => GridLimit::InContact { heard_at: since },
        LimitationState::FailsafeState => GridLimit::failsafe(
            held(system.effective_limit().scaled())?,
            since - HEARTBEAT_TIMEOUT,
        ),
        LimitationState::UnlimitedAutonomous => GridLimit::Autonomous {
            silent_since: since,
        },
    })
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use eebus::usecases::limitation::{
        CsConfig, LimitWrite, LocalDecision, NackReason, WriteOutcome,
    };
    use time::macros::datetime;

    use super::*;

    const SINCE: OffsetDateTime = datetime!(2026-06-01 18:00 +2);

    const fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn kw(value: &str) -> Decimal {
        Decimal::from_str_exact(value).expect("a decimal")
    }

    fn system(hours: u64) -> ControllableSystem {
        ControllableSystem::new(
            CsConfig::new(7_560, at(hours * 3_600)).on_cem(),
            Duration::ZERO,
        )
        .expect("a lawful configuration")
    }

    fn limited(watts: i64) -> ControllableSystem {
        let mut system = system(2);
        system.on_heartbeat(at(1));
        let outcome =
            system.on_limit_write(&LimitWrite::active(watts), LocalDecision::Apply, at(2));
        assert!(outcome.is_accepted(), "{outcome:?}");
        system
    }

    #[test]
    fn a_scaled_number_is_read_without_a_float() {
        for (number, scale, watts) in [
            (42, 2, "4200"),
            (4_140, 0, "4140"),
            (41_405, -1, "4140.5"),
            (0, 0, "0"),
            (-42, 2, "-4200"),
        ] {
            assert_eq!(watts_of(&ScaledNumber::new(number, scale)), Some(kw(watts)));
        }
        assert_eq!(kilowatts_of(&ScaledNumber::new(414, 1)), Some(kw("4.14")));
        assert_eq!(watts_of(&ScaledNumber::new(i64::MAX, 300)), None);
        assert_eq!(watts_of(&ScaledNumber::new(1, -300)), None);
        assert_eq!(watts_of(&ScaledNumber::default()), None);
    }

    #[test]
    fn a_controller_starts_at_the_failsafe_and_heartbeats_alone_change_nothing() {
        let mut system = system(2);
        for second in 1..=30 {
            system.on_heartbeat(at(second));
        }
        assert_eq!(
            limit_of(&system, SINCE),
            Some(GridLimit::Initializing {
                limit_kw: kw("7.56")
            })
        );
    }

    #[test]
    fn a_limit_needs_a_heartbeat_first_and_is_then_exact() {
        let mut system = system(2);
        let write = LimitWrite::active(4_140);
        assert_eq!(
            system.on_limit_write(&write, LocalDecision::Apply, at(1)),
            WriteOutcome::Rejected(NackReason::NoRecentHeartbeat)
        );
        system.on_heartbeat(at(2));
        system.on_limit_write(&write, LocalDecision::Apply, at(3));
        assert_eq!(
            limit_of(&system, SINCE),
            Some(GridLimit::curtailed(kw("4.14"), SINCE))
        );
    }

    #[test]
    fn a_hundred_and_twenty_silent_seconds_are_the_failsafe_and_not_one_less() {
        let mut system = limited(4_200);
        system.handle_timeout(at(120));
        assert_eq!(system.state(), LimitationState::Limited);
        system.handle_timeout(at(121));
        assert_eq!(
            limit_of(&system, SINCE),
            Some(GridLimit::failsafe(
                kw("7.56"),
                SINCE - time::Duration::seconds(120)
            ))
        );
    }

    #[test]
    fn the_failsafe_is_held_for_the_configured_hours_and_then_released() {
        let mut system = limited(4_200);
        system.handle_timeout(at(121));
        system.handle_timeout(at(121 + 7_199));
        assert_eq!(system.state(), LimitationState::FailsafeState);
        system.handle_timeout(at(121 + 7_200));
        assert_eq!(
            limit_of(&system, SINCE),
            Some(GridLimit::Autonomous {
                silent_since: SINCE
            })
        );
    }

    #[test]
    fn a_residence_outside_two_to_twenty_four_hours_is_refused() {
        for hours in [1, 25] {
            assert!(
                ControllableSystem::new(CsConfig::new(7_560, at(hours * 3_600)), Duration::ZERO)
                    .is_err(),
                "{hours} h"
            );
        }
        let mut system = limited(4_200);
        for (hours, accepted) in [(1, false), (3, true), (25, false)] {
            assert_eq!(
                system
                    .on_failsafe_duration_write(at(hours * 3_600), at(3))
                    .is_accepted(),
                accepted,
                "{hours} h"
            );
        }
    }

    #[test]
    fn an_expired_or_released_limit_is_contact_without_a_ceiling() {
        let mut expired = system(2);
        expired.on_heartbeat(at(1));
        expired.on_limit_write(
            &LimitWrite::active_for(4_200, at(60)),
            LocalDecision::Apply,
            at(2),
        );
        expired.handle_timeout(at(62));

        let mut released = limited(4_200);
        released.on_limit_write(&LimitWrite::deactivated(), LocalDecision::Apply, at(3));

        for system in [expired, released] {
            assert_eq!(
                limit_of(&system, SINCE),
                Some(GridLimit::InContact { heard_at: SINCE })
            );
        }
    }

    #[test]
    fn a_refused_write_leaves_the_limit_in_force() {
        let mut system = limited(4_200);
        let refused = system.on_limit_write(&LimitWrite::active(-1), LocalDecision::Apply, at(3));
        assert_eq!(refused, WriteOutcome::Rejected(NackReason::NegativeValue));
        assert_eq!(
            limit_of(&system, SINCE),
            Some(GridLimit::curtailed(kw("4.2"), SINCE))
        );
    }
}
