//! Turning `ocpp-kit`'s version-neutral view into this crate's vocabulary.
//!
//! [`ocpp_kit::csms::events`] reduces OCPP 1.6, 2.0.1 and 2.1 to one [`DomainEvent`] with the
//! signed meter values, the reading context, the charging state and the EVSE. `ocpp-kit` also
//! unwraps the values:
//!
//! | Fact | Where |
//! |---|---|
//! | OCPP 1.6's `SignedMeterValueType` serialised into a `SampledValue.value` string `[OCA SMV §3.2.1]` | `v1_6::SampledValue::signed_meter_value` |
//! | `signedMeterData` as Base64 or plain | `metering::SignedMeterValue::decoded_str` |
//! | The `publicKey` envelope, in both shapes the field is sent in `[OCA SMV §3.2.2]` | `metering::decode_public_key` |
//! | The signed values themselves | `DomainEvent`'s own `signed` field |
//!
//! Two mappings are decided here. An unknown reading context becomes `Sample.Periodic`, so it
//! never counts as a clock-aligned measurement. An unknown stop reason becomes
//! [`EndReason::Other`], because it never changes the arithmetic.

use emob_core::{Activity, Energy};
use emob_session::{EndReason, ReadingContext};
use ocpp_kit::csms::events::{ChargingState, DomainEvent};
use ocpp_kit::csms::ledger::EventKind;
use ocpp_kit::csms::telemetry::{Measurements, Unit};
use ocpp_kit::types::DateTime;

use crate::transaction::{SignedReading, TransactionEvent};

/// An OCPP timestamp as an instant, to the nanosecond and in UTC: a station's local offset is
/// not on the wire.
#[must_use]
pub fn instant(at: DateTime) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp_nanos(at.as_unix_nanos())
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

/// A `ReadingContext` from its wire spelling, which is the same in OCPP 1.6, 2.0.1 and 2.1.
///
/// An unknown context becomes `Sample.Periodic`, the schema's own default. Only `Sample.Clock`
/// makes a settlement slot measured rather than interpolated.
#[must_use]
pub fn reading_context(wire: Option<&str>) -> ReadingContext {
    match wire.unwrap_or("Sample.Periodic") {
        "Transaction.Begin" => ReadingContext::TransactionBegin,
        "Transaction.End" => ReadingContext::TransactionEnd,
        "Sample.Clock" => ReadingContext::SampleClock,
        "Interruption.Begin" => ReadingContext::InterruptionBegin,
        "Interruption.End" => ReadingContext::InterruptionEnd,
        "Trigger" => ReadingContext::Trigger,
        "Other" => ReadingContext::Other,
        _ => ReadingContext::SamplePeriodic,
    }
}

/// Why a transaction stopped, from its wire spelling. An unknown reason becomes
/// [`EndReason::Other`]: it is recorded and never blocks a CDR.
#[must_use]
pub fn end_reason(wire: Option<&str>) -> EndReason {
    match wire.unwrap_or("Other") {
        "Local" | "StoppedByEV" => EndReason::Local,
        "Remote" => EndReason::Remote,
        "EVDisconnected" | "EVDisconnect" => EndReason::EvDisconnected,
        "DeAuthorized" => EndReason::DeAuthorized,
        "PowerLoss" => EndReason::PowerLoss,
        "EmergencyStop" | "HardReset" | "SoftReset" | "Reboot" => EndReason::Fault,
        _ => EndReason::Other,
    }
}

/// What a `chargingState` says the session was doing `[OCPP 2.1 ChargingStateEnumType]`.
///
/// | `chargingState` | Meaning | Activity |
/// |---|---|---|
/// | `Charging` | energy is flowing | [`Activity::Charging`] |
/// | `SuspendedEV` | the vehicle is not asking | [`Activity::Parked`] |
/// | `SuspendedEVSE` | the point is not offering | [`Activity::Withheld`] |
/// | `EVConnected`, `Idle` | plugged in, nothing yet | [`Activity::Parked`] |
///
/// `SuspendedEVSE` is kept apart because no occupancy fee is due while the operator holds the
/// power back, for example under `[EnWG §14a]` `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`.
///
/// `None` for a state this build does not know: the session goes on doing what it did. OCPP 1.6
/// says it through `StatusNotification`, and [`DomainEvent::charging_state`] reads both.
#[must_use]
pub fn activity_from(state: &ChargingState) -> Option<Activity> {
    match state {
        ChargingState::Charging => Some(Activity::Charging),
        ChargingState::SuspendedEVSE => Some(Activity::Withheld),
        ChargingState::EVConnected | ChargingState::SuspendedEV | ChargingState::Idle => {
            Some(Activity::Parked)
        }
        _ => None,
    }
}

/// The transaction event a [`DomainEvent`] describes, if it describes one. `None` for boot,
/// heartbeat, status and authorization requests.
///
/// The protocol's own numeric register, [`TransactionReport::energy`], is not read: in the
/// OCA's example `meterStop` is the meter's lifetime register `[OCA SMV §5.2]`.
///
/// [`TransactionReport::energy`]: ocpp_kit::csms::events::TransactionReport::energy
#[must_use]
pub fn event_from(event: &DomainEvent) -> Option<TransactionEvent> {
    match event {
        DomainEvent::Transaction(report) => {
            let at = instant(report.timestamp);
            let signed = readings(&report.signed);
            let said = match report.kind {
                EventKind::Started => TransactionEvent::started(at, signed),
                EventKind::Updated => TransactionEvent::updated(at, signed),
                EventKind::Ended => TransactionEvent::ended(
                    at,
                    signed,
                    end_reason(report.stopped_reason.as_deref()),
                ),
            };
            let activity = report.charging_state.as_ref().and_then(activity_from);
            Some(TransactionEvent {
                activity: activity.or(said.activity),
                unsigned_export: exported(&report.measurements),
                ..said
            })
        }
        // `MeterValues` outside a transaction event is 1.6's mid-session
        // reporting. It belongs to a transaction when it names one, and the
        // caller routes it by that id.
        DomainEvent::MeterValues {
            signed,
            timestamp,
            measurements,
            transaction_id: Some(_),
            ..
        } => timestamp.map(|at| TransactionEvent {
            unsigned_export: exported(measurements),
            ..TransactionEvent::updated(instant(at), readings(signed))
        }),
        _ => None,
    }
}

/// The export register a message reported, in the protocol's own unsigned words
/// `[OCPP 2.1 MeasurandEnumType]`.
fn exported(measurements: &Measurements) -> Option<Energy> {
    let reported = measurements.latest("Energy.Active.Export.Register", None)?;
    if reported.unit != Unit::Wh {
        return None;
    }
    let wh = rust_decimal::Decimal::try_from_i128_with_scale(
        i128::from(reported.value.mantissa()),
        u32::from(reported.value.scale()),
    )
    .ok()?;
    Energy::from_wh(wh).ok()
}

/// The funnel's readings, in this crate's spelling.
fn readings(signed: &[ocpp_kit::csms::events::SignedReading]) -> Vec<SignedReading> {
    signed.iter().cloned().map(Into::into).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::OCA_1_6_SAMPLED_VALUE;
    use ocpp_kit::csms::events::observe_v16;
    use ocpp_kit::v1_6;

    /// The OCA's own `StopTransaction.req`, through the funnel.
    fn oca_stop() -> v1_6::CsRequest {
        v1_6::CsRequest::StopTransaction(
            v1_6::StopTransactionRequest::new(
                108_814,
                DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
                96,
            )
            .with_reason(v1_6::Reason::Local)
            .with_transaction_data(vec![v1_6::MeterValue::new(
                DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
                vec![
                    v1_6::SampledValue::new(OCA_1_6_SAMPLED_VALUE.to_owned())
                        .with_format(v1_6::ValueFormat::SignedData)
                        .with_context(v1_6::ReadingContext::TransactionEnd),
                ],
            )]),
        )
    }

    #[test]
    fn the_signed_value_reaches_this_crate_through_the_funnel() {
        // One path for all three generations: `DomainEvent` carries the
        // signed values, so lifting one out is a `match`.
        let observed = observe_v16(&oca_stop());
        let event = event_from(&observed.event).expect("a transaction event");

        assert_eq!(event.kind, crate::EventKind::Ended);
        assert_eq!(event.stopped_because, Some(EndReason::Local));
        assert_eq!(event.signed.len(), 1);
        assert_eq!(
            event.signed[0].context.as_deref(),
            Some("Transaction.End"),
            "the protocol is the only thing that knows why a reading was taken"
        );

        // The record inside is the session's, not the protocol's register.
        let record = crate::record_of(&event.signed[0].value).unwrap();
        assert_eq!(
            record.record().unwrap().payload().readings()[1]
                .value()
                .unwrap()
                .as_str()
                .to_owned(),
            "0.636"
        );
    }

    #[test]
    fn messages_that_are_not_about_a_transaction_yield_nothing() {
        let heartbeat = v1_6::CsRequest::Heartbeat(v1_6::HeartbeatRequest::new());
        assert!(event_from(&observe_v16(&heartbeat).event).is_none());
    }

    #[test]
    fn an_unknown_reading_context_never_promotes_an_assumption() {
        // Only `Sample.Clock` makes a settlement slot measured, so an unknown context must not
        // become it.
        assert_eq!(
            reading_context(Some("Sample.Clock")),
            ReadingContext::SampleClock
        );
        assert_eq!(
            reading_context(Some("Something.New")),
            ReadingContext::SamplePeriodic
        );
        assert_eq!(reading_context(None), ReadingContext::SamplePeriodic);
    }

    #[test]
    fn every_reading_context_survives_the_round_trip() {
        // `ReadingContext::as_str` writes the wire spelling and this reads it. They are in
        // different crates, so only this test keeps them each other's inverse.
        for context in [
            ReadingContext::TransactionBegin,
            ReadingContext::TransactionEnd,
            ReadingContext::SampleClock,
            ReadingContext::SamplePeriodic,
            ReadingContext::InterruptionBegin,
            ReadingContext::InterruptionEnd,
            ReadingContext::Trigger,
            ReadingContext::Other,
        ] {
            assert_eq!(reading_context(Some(context.as_str())), context);
        }
    }

    #[test]
    fn an_unknown_stop_reason_is_recorded_rather_than_refused() {
        assert_eq!(end_reason(Some("Local")), EndReason::Local);
        assert_eq!(
            end_reason(Some("EVDisconnected")),
            EndReason::EvDisconnected
        );
        assert_eq!(end_reason(Some("SomethingNew")), EndReason::Other);
        assert_eq!(end_reason(None), EndReason::Other);
    }

    #[test]
    fn a_charging_state_says_what_a_meter_cannot() {
        assert_eq!(
            activity_from(&ChargingState::Charging),
            Some(Activity::Charging)
        );
        assert_eq!(activity_from(&ChargingState::from_wire("Dreaming")), None);
        for parked in [
            ChargingState::EVConnected,
            ChargingState::SuspendedEV,
            ChargingState::Idle,
        ] {
            assert_eq!(activity_from(&parked), Some(Activity::Parked), "{parked:?}");
        }
        // The distinction [OCPI 2.3.0 §mod_cdrs_chargingperiod_class] corrected
        // its own definition of PARKING_TIME to make: a charging profile
        // holding the point at zero is not a driver leaving a full car on it.
        assert_eq!(
            activity_from(&ChargingState::SuspendedEVSE),
            Some(Activity::Withheld)
        );
    }

    #[test]
    fn a_start_with_the_car_only_plugged_in_is_not_a_charge() {
        let at = DateTime::parse("2023-05-19T13:55:48Z").unwrap();
        let mut report = ocpp_kit::csms::events::TransactionReport::new(EventKind::Started, at);
        report.charging_state = Some(ChargingState::EVConnected);
        let event = event_from(&DomainEvent::Transaction(report)).unwrap();
        assert_eq!(event.kind, crate::EventKind::Started);
        assert_eq!(event.activity, Some(Activity::Parked));
    }

    #[test]
    fn an_ocpp_timestamp_becomes_the_same_instant() {
        let at = DateTime::parse("2023-05-19T13:55:48Z").unwrap();
        assert_eq!(
            instant(at),
            time::macros::datetime!(2023-05-19 13:55:48 UTC)
        );
    }
}
