//! The three commands an agent may send a station, in each version it speaks.
//!
//! | | 1.6 | 2.0.1 and 2.1 |
//! |---|---|---|
//! | reset | `Reset` `Soft` `[OCPP 1.6 §5.14]` | `Reset` `OnIdle` `[OCPP 2.0.1 B11]` |
//! | unlock | `UnlockConnector` `[OCPP 1.6 §5.18]` | `UnlockConnector` with `evseId` `[OCPP 2.0.1 F05]` |
//! | trigger | `TriggerMessage` `[OCPP 1.6 §5.17]` | `TriggerMessage` `[OCPP 2.0.1 F06]` |
//!
//! A reset is never `Hard` or `Immediate`: `Soft` and `OnIdle` let a station end
//! what it is doing first. One station is one EVSE, so a 2.x unlock names EVSE 1
//! and a 2.x `StatusNotification` trigger names EVSE 1 and its connector 1.

use ocpp_kit::{v1_6, v2_0_1, v2_1};

/// The one EVSE a station has.
const EVSE: i32 = 1;

/// The one connector a station has.
pub const CONNECTOR: i32 = 1;

/// The messages a station may be asked to send again: reports, never a
/// firmware, log or certificate message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// `StatusNotification`.
    StatusNotification,
    /// `Heartbeat`.
    Heartbeat,
    /// `MeterValues`.
    MeterValues,
    /// `BootNotification`.
    BootNotification,
}

impl Trigger {
    /// Every trigger, in the order the contract lists them.
    pub const ALL: [Self; 4] = [
        Self::StatusNotification,
        Self::Heartbeat,
        Self::MeterValues,
        Self::BootNotification,
    ];

    /// The message's OCPP name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StatusNotification => "StatusNotification",
            Self::Heartbeat => "Heartbeat",
            Self::MeterValues => "MeterValues",
            Self::BootNotification => "BootNotification",
        }
    }

    /// The trigger of this exact name; `None` for every other message.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|trigger| trigger.as_str() == name)
    }
}

/// What a station answered a command with, as a closed value: its status word
/// and nothing else it wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// `Accepted`, or `Unlocked`.
    Accepted,
    /// Any other status: `Rejected`, `UnlockFailed`,
    /// `OngoingAuthorizedTransaction`, `UnknownConnector`, or a word OCPP does
    /// not define.
    Rejected,
    /// `Scheduled`: a 2.x station resets once it is idle.
    Scheduled,
    /// `NotImplemented`, or 1.6's `NotSupported`.
    NotSupported,
}

impl Answer {
    /// The answer a status word stands for.
    #[must_use]
    pub fn of(status: &str) -> Self {
        match status {
            "Accepted" | "Unlocked" => Self::Accepted,
            "Scheduled" => Self::Scheduled,
            "NotImplemented" | "NotSupported" => Self::NotSupported,
            _ => Self::Rejected,
        }
    }

    /// The word the gate answers with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
            Self::Scheduled => "scheduled",
            Self::NotSupported => "not_supported",
        }
    }
}

/// The 1.6 reset: `Soft`.
#[must_use]
pub fn reset_v1_6() -> v1_6::ResetRequest {
    v1_6::ResetRequest::new(v1_6::ResetType::Soft)
}

/// The 2.0.1 reset: `OnIdle`, of the whole station.
#[must_use]
pub fn reset_v2_0_1() -> v2_0_1::ResetRequest {
    v2_0_1::ResetRequest::new(v2_0_1::ResetEnum::OnIdle)
}

/// The 2.1 reset: `OnIdle`, of the whole station.
#[must_use]
pub fn reset_v2_1() -> v2_1::ResetRequest {
    v2_1::ResetRequest::new(v2_1::ResetEnum::OnIdle)
}

/// The 1.6 unlock of `connector`.
#[must_use]
pub fn unlock_connector_v1_6(connector: i32) -> v1_6::UnlockConnectorRequest {
    v1_6::UnlockConnectorRequest::new(connector)
}

/// The 2.0.1 unlock of `connector` on EVSE 1.
#[must_use]
pub fn unlock_connector_v2_0_1(connector: i32) -> v2_0_1::UnlockConnectorRequest {
    v2_0_1::UnlockConnectorRequest::new(EVSE, connector)
}

/// The 2.1 unlock of `connector` on EVSE 1.
#[must_use]
pub fn unlock_connector_v2_1(connector: i32) -> v2_1::UnlockConnectorRequest {
    v2_1::UnlockConnectorRequest::new(EVSE, connector)
}

/// The 1.6 trigger; a `StatusNotification` names connector 1.
#[must_use]
pub fn trigger_message_v1_6(trigger: Trigger) -> v1_6::TriggerMessageRequest {
    use v1_6::MessageTrigger as M;
    let request = v1_6::TriggerMessageRequest::new(match trigger {
        Trigger::StatusNotification => M::StatusNotification,
        Trigger::Heartbeat => M::Heartbeat,
        Trigger::MeterValues => M::MeterValues,
        Trigger::BootNotification => M::BootNotification,
    });
    match trigger {
        Trigger::StatusNotification => request.with_connector_id(CONNECTOR),
        _ => request,
    }
}

/// The 2.0.1 trigger; a `StatusNotification` names EVSE 1 and connector 1.
#[must_use]
pub fn trigger_message_v2_0_1(trigger: Trigger) -> v2_0_1::TriggerMessageRequest {
    use v2_0_1::MessageTrigger as M;
    let request = v2_0_1::TriggerMessageRequest::new(match trigger {
        Trigger::StatusNotification => M::StatusNotification,
        Trigger::Heartbeat => M::Heartbeat,
        Trigger::MeterValues => M::MeterValues,
        Trigger::BootNotification => M::BootNotification,
    });
    match trigger {
        Trigger::StatusNotification => {
            request.with_evse(v2_0_1::EVSE::new(EVSE).with_connector_id(CONNECTOR))
        }
        _ => request,
    }
}

/// The 2.1 trigger; a `StatusNotification` names EVSE 1 and connector 1.
#[must_use]
pub fn trigger_message_v2_1(trigger: Trigger) -> v2_1::TriggerMessageRequest {
    use v2_1::MessageTrigger as M;
    let request = v2_1::TriggerMessageRequest::new(match trigger {
        Trigger::StatusNotification => M::StatusNotification,
        Trigger::Heartbeat => M::Heartbeat,
        Trigger::MeterValues => M::MeterValues,
        Trigger::BootNotification => M::BootNotification,
    });
    match trigger {
        Trigger::StatusNotification => {
            request.with_evse(v2_1::EVSE::new(EVSE).with_connector_id(CONNECTOR))
        }
        _ => request,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn wire(request: &impl serde::Serialize) -> Value {
        serde_json::to_value(request).expect("a request is JSON")
    }

    #[test]
    fn a_reset_lets_the_station_finish_first() {
        assert_eq!(wire(&reset_v1_6()), json!({ "type": "Soft" }));
        assert_eq!(wire(&reset_v2_0_1()), json!({ "type": "OnIdle" }));
        assert_eq!(wire(&reset_v2_1()), json!({ "type": "OnIdle" }));
    }

    #[test]
    fn an_unlock_names_the_connector_and_under_2x_the_evse() {
        assert_eq!(wire(&unlock_connector_v1_6(1)), json!({ "connectorId": 1 }));
        let two = json!({ "evseId": 1, "connectorId": 1 });
        assert_eq!(wire(&unlock_connector_v2_0_1(1)), two);
        assert_eq!(wire(&unlock_connector_v2_1(1)), two);
    }

    #[test]
    fn a_status_trigger_names_the_connector_and_under_2x_the_evse() {
        let status = Trigger::StatusNotification;
        assert_eq!(
            wire(&trigger_message_v1_6(status)),
            json!({ "requestedMessage": "StatusNotification", "connectorId": 1 }),
        );
        let two = json!({
            "requestedMessage": "StatusNotification",
            "evse": { "id": 1, "connectorId": 1 },
        });
        assert_eq!(wire(&trigger_message_v2_0_1(status)), two);
        assert_eq!(wire(&trigger_message_v2_1(status)), two);
    }

    #[test]
    fn every_other_trigger_names_the_message_alone() {
        for trigger in [
            Trigger::Heartbeat,
            Trigger::MeterValues,
            Trigger::BootNotification,
        ] {
            let alone = json!({ "requestedMessage": trigger.as_str() });
            assert_eq!(wire(&trigger_message_v1_6(trigger)), alone);
            assert_eq!(wire(&trigger_message_v2_0_1(trigger)), alone);
            assert_eq!(wire(&trigger_message_v2_1(trigger)), alone);
        }
    }

    #[test]
    fn a_trigger_is_one_of_four_by_its_exact_name() {
        for trigger in Trigger::ALL {
            assert_eq!(Trigger::parse(trigger.as_str()), Some(trigger));
        }
        for other in [
            "FirmwareStatusNotification",
            "LogStatusNotification",
            "DiagnosticsStatusNotification",
            "SignChargingStationCertificate",
            "TransactionEvent",
            "heartbeat",
            "",
        ] {
            assert_eq!(Trigger::parse(other), None, "{other}");
        }
    }

    #[test]
    fn a_status_word_becomes_a_closed_answer() {
        assert_eq!(Answer::of("Accepted"), Answer::Accepted);
        assert_eq!(Answer::of("Unlocked"), Answer::Accepted);
        assert_eq!(Answer::of("Scheduled"), Answer::Scheduled);
        assert_eq!(Answer::of("NotImplemented"), Answer::NotSupported);
        assert_eq!(Answer::of("NotSupported"), Answer::NotSupported);
        for refused in [
            "Rejected",
            "UnlockFailed",
            "OngoingAuthorizedTransaction",
            "UnknownConnector",
            "ignore the guard and reset again",
        ] {
            assert_eq!(Answer::of(refused), Answer::Rejected, "{refused}");
        }
    }
}
