//! Asking a car to feed energy back, and reading what it allows.
//!
//! `[OCPP 2.1 Part 2 §Q]` only: OCPP 1.6 and 2.0.1 have no operation mode.
//!
//! The order is a `TxProfile`, which cannot raise the station's own maximum, the § 14a limit
//! ([`crate::StationLimit`]). It covers a few minutes and is renewed while it is meant, so the
//! car stops feeding back when the CSMS or the link fails.

use core::time::Duration as Span;

use ocpp_kit::smart_charging::v2x::{Operation, OperationModes, Setpoint, V2xPlan, V2xStation};
use ocpp_kit::smart_charging::{EvNeeds, RateUnit, RateUnits, StationLimits, Target};
use ocpp_kit::v2_1;
use rust_decimal::Decimal;
use time::OffsetDateTime;

/// The id of the discharge profile on its station. Fixed, so a renewal replaces
/// the last one; beside [`crate::setpoint::STANDING_ID`] and `LEASED_ID`.
pub const DISCHARGE_ID: i32 = 14_100;

/// Above the profile a feeder gives a start, below nothing else emob sends.
const STACK_LEVEL: i32 = 1;

/// Watts in a kilowatt.
const W_PER_KW: Decimal = Decimal::from_parts(1000, 0, 0, false, 0);

/// What the car said about itself and its driver `[OCPP 2.1 NotifyEVChargingNeeds]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Car {
    /// Whether it can feed back at all.
    pub bidirectional: bool,
    /// When its driver leaves.
    #[cfg_attr(
        feature = "serde",
        serde(with = "time::serde::rfc3339::option", default)
    )]
    pub departure: Option<OffsetDateTime>,
    /// What it still wants before then, in kWh.
    pub wants_kwh: Option<Decimal>,
    /// The most it draws, in kW.
    pub draws_kw: Option<Decimal>,
    /// The most it feeds back, in kW.
    pub feeds_kw: Option<Decimal>,
    /// Its state of charge, in percent, when it says.
    pub soc: Option<u8>,
}

fn decimal(value: ocpp_kit::types::Decimal) -> Option<Decimal> {
    Decimal::try_from_i128_with_scale(i128::from(value.mantissa()), u32::from(value.scale())).ok()
}

/// What a 2.1 station reports about the car it holds.
#[must_use]
pub fn car(needs: &v2_1::ChargingNeeds) -> Car {
    let needs = EvNeeds::from_v2_1(needs);
    let kilo = |value: Option<_>| Some(decimal(value?)? / W_PER_KW);
    Car {
        bidirectional: needs.bidirectional,
        departure: needs.departure.map(crate::kit::instant),
        wants_kwh: kilo(needs.energy),
        draws_kw: kilo(needs.max_charge),
        feeds_kw: kilo(needs.max_discharge),
        soc: needs.soc.and_then(|soc| u8::try_from(soc).ok()),
    }
}

/// Ask the car of `transaction` to feed back `kw` for `seconds` from `from`.
///
/// Whole watts, rounded down. `None` for a power that is not positive or that
/// OCPP cannot carry.
#[must_use]
pub fn discharge_request(
    evse: u32,
    transaction: &str,
    kw: Decimal,
    from: OffsetDateTime,
    seconds: u32,
) -> Option<v2_1::SetChargingProfileRequest> {
    let watts = kw.checked_mul(W_PER_KW)?.trunc();
    if watts <= Decimal::ZERO {
        return None;
    }
    let (wire, carried) = crate::tariff::to_wire(watts)?;
    if carried != watts {
        return None;
    }
    // One level and one period: the least any station with block Q takes.
    let station = V2xStation::new(
        StationLimits::new(1, STACK_LEVEL, RateUnits::BOTH),
        OperationModes::parse("ChargingOnly,CentralSetpoint"),
    );
    V2xPlan::new(
        crate::tariff::instant(from).ok()?,
        Span::from_secs(u64::from(seconds)),
        [Operation::central_setpoint(Setpoint::discharge(wire).ok()?)],
    )
    .ok()?
    .to_request(
        DISCHARGE_ID,
        STACK_LEVEL,
        Target::transaction(evse, transaction),
        RateUnit::W,
        &station,
    )
    .ok()
}

/// Take the order back before it ends.
#[must_use]
pub fn release_request() -> v2_1::ClearChargingProfileRequest {
    v2_1::ClearChargingProfileRequest::new().with_charging_profile_id(DISCHARGE_ID)
}

/// Every way the car may exchange energy at a bidirectional point
/// `[OCPP 2.1 AuthorizeResponse.allowedEnergyTransfer]`. Left out, OCPP reads
/// "charging only".
#[must_use]
pub fn allowed_transfer() -> Vec<v2_1::EnergyTransferMode> {
    [
        "AC_single_phase",
        "AC_two_phase",
        "AC_three_phase",
        "DC",
        "AC_BPT",
        "DC_BPT",
    ]
    .map(v2_1::EnergyTransferMode::from_wire)
    .into()
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-11-20 17:00 UTC);

    // 074-feed-back-charging/FR-008
    #[test]
    fn an_order_is_a_transaction_profile_with_a_negative_setpoint_and_an_end() {
        let order = discharge_request(1, "tx-1", "5.0009".parse().unwrap(), NOW, 600).unwrap();
        let sent = serde_json::to_value(&order).unwrap();
        let profile = &sent["chargingProfile"];
        assert_eq!(profile["chargingProfilePurpose"], "TxProfile");
        assert_eq!(profile["transactionId"], "tx-1");
        let schedule = &profile["chargingSchedule"][0];
        assert_eq!(schedule["duration"], 600);
        let period = &schedule["chargingSchedulePeriod"][0];
        assert_eq!(period["operationMode"], "CentralSetpoint");
        assert_eq!(period["setpoint"].to_string(), "-5000");
        for refused in ["0", "-1", "0.0001"] {
            assert_eq!(
                discharge_request(1, "tx-1", refused.parse().unwrap(), NOW, 600),
                None,
                "{refused}"
            );
        }
    }
}
