//! The station end of the gate: the guard on `csmsd`'s own state, the fact
//! that a command is about to leave, the command in the station's OCPP
//! version, and what came of it.
//!
//! | The station | Outcome | Holds |
//! |---|---|---|
//! | no answer, or the connection drops after the frame left | `unknown` | yes |
//! | CALLERROR `NotImplemented` or `NotSupported` | `not_supported` | no |
//! | any other CALLERROR | `rejected` | no |
//! | not sent | `refused`, `offline` | no |
//!
//! The intent is recorded when a frame is about to be handed over and not
//! before; an intent that cannot be recorded sends nothing.

use emob_core::PartyId;
use emob_ocpp::command::{self, Answer, Trigger};
use emob_ocpp::fault::Remedy;
use emob_service::Actor;
use emob_service::estate::Ocpp;
use emob_service::journal::Journal;
use ocpp_kit::engine::CallFailure;
use ocpp_kit::rpc::ErrorCode;
use ocpp_kit::transport::CsmsHandle;
use ocpp_kit::types::Identity;

use super::Gate;
use super::guard::{self, Evidence, UNKNOWN};
use crate::display::{TIMEOUT, wire};
use crate::journal::Event;

/// What the station end made of a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Not sent, and why.
    Refused(&'static str),
    /// Not sent: the intent could not be recorded.
    Unrecorded,
    /// Sent: `accepted`, `rejected`, `scheduled`, `not_supported` or `unknown`.
    Outcome(&'static str),
}

/// A call the manifest grants.
pub(super) struct Command<'a> {
    pub(super) agent: &'a str,
    pub(super) actor: &'a Actor,
    pub(super) party: &'a PartyId,
    pub(super) call: &'a str,
    pub(super) case: String,
    pub(super) tool: String,
    pub(super) station: String,
    /// The report a trigger asks for.
    pub(super) message: Option<&'a str>,
    /// The key the agent asked under.
    pub(super) once: &'a str,
}

/// What a command handed to the kit came to.
enum Sent {
    Answered(Answer),
    CallError(Answer),
    Unknown,
    /// The kit kept it: it never left.
    Kept,
}

fn sent(answer: Result<Result<String, CallFailure>, tokio::time::error::Elapsed>) -> Sent {
    match answer {
        Ok(Ok(status)) => Sent::Answered(Answer::of(&status)),
        Ok(Err(CallFailure::Rejected(error))) => Sent::CallError(
            if matches!(
                error.code,
                ErrorCode::NotImplemented | ErrorCode::NotSupported
            ) {
                Answer::NotSupported
            } else {
                Answer::Rejected
            },
        ),
        // The frame may have reached the station: nobody knows what it did.
        Ok(Err(CallFailure::Timeout | CallFailure::Disconnected)) | Err(_) => Sent::Unknown,
        Ok(Err(_)) => Sent::Kept,
    }
}

macro_rules! ask {
    ($handle:expr, $target:expr, $request:expr) => {
        sent(
            tokio::time::timeout(TIMEOUT, $handle.call($target, $request))
                .await
                .map(|answer| answer.map(|answer| wire(&answer.status))),
        )
    };
}

async fn send(
    handle: &CsmsHandle,
    target: &Identity,
    ocpp: Ocpp,
    tool: &str,
    trigger: Option<Trigger>,
) -> Sent {
    match (tool, ocpp, trigger) {
        ("reset", Ocpp::V1_6, _) => ask!(handle, target, command::reset_v1_6()),
        ("reset", Ocpp::V2_0_1, _) => ask!(handle, target, command::reset_v2_0_1()),
        ("reset", Ocpp::V2_1, _) => ask!(handle, target, command::reset_v2_1()),
        ("unlock_connector", Ocpp::V1_6, _) => {
            ask!(
                handle,
                target,
                command::unlock_connector_v1_6(command::CONNECTOR)
            )
        }
        ("unlock_connector", Ocpp::V2_0_1, _) => {
            ask!(
                handle,
                target,
                command::unlock_connector_v2_0_1(command::CONNECTOR)
            )
        }
        ("unlock_connector", Ocpp::V2_1, _) => {
            ask!(
                handle,
                target,
                command::unlock_connector_v2_1(command::CONNECTOR)
            )
        }
        ("trigger_message", Ocpp::V1_6, Some(trigger)) => {
            ask!(handle, target, command::trigger_message_v1_6(trigger))
        }
        ("trigger_message", Ocpp::V2_0_1, Some(trigger)) => {
            ask!(handle, target, command::trigger_message_v2_0_1(trigger))
        }
        ("trigger_message", Ocpp::V2_1, Some(trigger)) => {
            ask!(handle, target, command::trigger_message_v2_1(trigger))
        }
        _ => Sent::Kept,
    }
}

impl<J: Journal + Send + Sync + 'static> Gate<J> {
    /// Judge `command` on `csmsd`'s own state and send it. The caller holds the
    /// gate, so what is judged here is still so when the frame leaves.
    pub(super) async fn command(&self, command: Command<'_>) -> Verdict {
        let csms = &self.csms;
        let (identity, name) = (command.station.as_str(), command.tool.as_str());
        let now = csms.now();
        let registered = csms.registered(identity).is_some();
        let evidence = csms.with_state(|state| Evidence {
            own_party: *command.party == csms.party,
            registered,
            online: state.stations.get(identity).is_some_and(|known| {
                matches!(known.presence, Some(crate::journal::Presence::Online(_)))
            }),
            held: state.agents.holds.contains_key(identity),
            charging: state.charging(identity),
            sent_in_the_hour: state.agents.sent_in_the_hour(identity, now),
            limit: self.limits.station,
            fault_for_a_person: state
                .stations
                .get(identity)
                .and_then(|known| known.fault_named.as_deref())
                .is_some_and(|code| Remedy::of(code) == Remedy::Person),
            interventions_in_the_hour: state.agents.interventions_in_the_hour(now),
            interventions: self.limits.interventions,
        });
        // Everything that keeps a frame from leaving is known before the
        // intent is recorded: the hour counts commands handed over.
        let trigger = command.message.and_then(Trigger::parse);
        if name == "trigger_message" && trigger.is_none() {
            return Verdict::Refused("message_not_allowed");
        }
        if let Some(reason) = guard::refusal(name, evidence) {
            return Verdict::Refused(reason);
        }
        let Ok((station, target, handle)) = csms.connected(identity) else {
            return Verdict::Refused("offline");
        };
        let fact = |event| csms.record(command.actor, event);
        // The intent first: a command nothing recorded is not sent.
        if fact(Event::AgentSent {
            agent: command.agent.to_owned(),
            call: command.call.to_owned(),
            case: command.case.clone(),
            station: identity.to_owned(),
            tool: name.to_owned(),
            once: command.once.to_owned(),
            at: now,
        })
        .is_err()
        {
            return Verdict::Unrecorded;
        }
        let (verdict, outcome) = match send(handle, &target, station.ocpp, name, trigger).await {
            Sent::Answered(answer) | Sent::CallError(answer) => {
                (Verdict::Outcome(answer.as_str()), answer.as_str())
            }
            Sent::Unknown => (Verdict::Outcome(UNKNOWN), UNKNOWN),
            Sent::Kept => (Verdict::Refused("offline"), "refused"),
        };
        // An answer that cannot be recorded leaves the hold in place.
        if fact(Event::AgentAnswered {
            agent: command.agent.to_owned(),
            call: command.call.to_owned(),
            station: identity.to_owned(),
            tool: name.to_owned(),
            outcome: outcome.to_owned(),
            at: csms.now(),
        })
        .is_err()
        {
            tracing::error!(station = %identity, agent = %command.agent, "an agent's answer could not be recorded; the station stays held");
        }
        verdict
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocpp_kit::rpc::CallError;

    /// The outcome and whether it holds the station; `None` when nothing left.
    fn word(sent: &Sent) -> Option<(&'static str, bool)> {
        match sent {
            Sent::Answered(answer) | Sent::CallError(answer) => Some((answer.as_str(), false)),
            Sent::Unknown => Some((UNKNOWN, true)),
            Sent::Kept => None,
        }
    }

    // 064-the-estate-among-others/SR-458
    #[tokio::test]
    async fn sr_458_only_a_command_that_may_have_arrived_is_unknown() {
        let failed = |failure| word(&sent(Ok(Err(failure))));
        assert_eq!(failed(CallFailure::Timeout), Some((UNKNOWN, true)));
        // The connection dropped after the frame was handed over.
        assert_eq!(failed(CallFailure::Disconnected), Some((UNKNOWN, true)));
        let elapsed = tokio::time::timeout(std::time::Duration::ZERO, std::future::pending::<()>())
            .await
            .unwrap_err();
        assert_eq!(word(&sent(Err(elapsed))), Some((UNKNOWN, true)));
        for unable in [
            CallError::not_implemented("Reset"),
            CallError::not_supported("Reset"),
        ] {
            assert_eq!(
                failed(CallFailure::Rejected(unable)),
                Some(("not_supported", false))
            );
        }
        assert_eq!(
            failed(CallFailure::Rejected(CallError::internal("no"))),
            Some(("rejected", false))
        );
        for kept in [
            CallFailure::QueueFull,
            CallFailure::Cancelled,
            CallFailure::ShuttingDown,
        ] {
            assert_eq!(failed(kept), None);
        }
        assert_eq!(
            word(&sent(Ok(Ok("Scheduled".to_owned())))),
            Some(("scheduled", false))
        );
    }
}
