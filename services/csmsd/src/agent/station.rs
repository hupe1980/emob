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

use std::sync::{Arc, Mutex};

use agentplane::prelude::async_trait;
use agentplane::tools::{Destination, ToolClient, ToolError, ToolId};
use emob_core::PartyId;
use emob_ocpp::command::{self, Answer, Trigger};
use emob_service::Actor;
use emob_service::estate::Ocpp;
use emob_service::journal::Journal;
use ocpp_kit::engine::CallFailure;
use ocpp_kit::rpc::ErrorCode;
use ocpp_kit::transport::CsmsHandle;
use ocpp_kit::types::Identity;
use serde_json::{Value, json};

use super::guard::{self, Evidence, UNKNOWN};
use crate::Csmsd;
use crate::display::{TIMEOUT, wire};
use crate::journal::Event;

/// What the station end made of the call in hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    /// Not sent, and why.
    Refused(&'static str),
    /// Not sent: the intent could not be recorded.
    Unrecorded,
    /// Sent: `accepted`, `rejected`, `scheduled`, `not_supported` or `unknown`.
    Outcome(&'static str),
}

/// The call in hand. The gate takes one call at a time, so one slot is enough.
#[derive(Debug, Default)]
pub(super) struct Slot {
    pub(super) call: String,
    /// The case the call names, and the key its agent signs with.
    pub(super) case: String,
    pub(super) key: String,
    pub(super) verdict: Option<Verdict>,
}

/// One agent's reach into the stations.
pub(super) struct Station<J: Journal> {
    pub(super) csms: Arc<Csmsd<J>>,
    pub(super) agent: String,
    pub(super) actor: Actor,
    pub(super) party: PartyId,
    pub(super) limit: u32,
    pub(super) slot: Arc<Mutex<Slot>>,
}

impl<J: Journal> core::fmt::Debug for Station<J> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Station")
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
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

impl<J: Journal> Station<J> {
    fn refuse(&self, tool: &ToolId, reason: &'static str) -> ToolError {
        crate::lock(&self.slot).verdict = Some(Verdict::Refused(reason));
        ToolError::Refused {
            tool: tool.clone(),
            detail: reason.to_owned(),
        }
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
}

#[async_trait]
impl<J: Journal + Send + Sync + 'static> ToolClient for Station<J> {
    async fn call(
        &self,
        tool: &ToolId,
        arguments: &Value,
        _provenance: Option<&agentplane::core::Provenance>,
    ) -> Result<Value, ToolError> {
        let csms = &self.csms;
        let identity = arguments
            .get("station")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let name = tool.tool.as_str();
        let now = csms.now();
        let registered = csms.registered(identity).is_some();
        let evidence = csms.with_state(|state| Evidence {
            own_party: self.party == csms.party,
            registered,
            online: state.stations.get(identity).is_some_and(|known| {
                matches!(known.presence, Some(crate::journal::Presence::Online(_)))
            }),
            held: state.agents.holds.contains_key(identity),
            charging: state.inflight.keys().any(|(at, _)| at == identity),
            sent_in_the_hour: state.agents.sent_in_the_hour(identity, now),
            limit: self.limit,
        });
        if let Some(reason) = guard::refusal(name, evidence) {
            return Err(self.refuse(tool, reason));
        }
        // Everything that keeps a frame from leaving is known before the
        // intent is recorded: the hour counts commands handed over.
        let trigger = arguments
            .get("message")
            .and_then(Value::as_str)
            .and_then(Trigger::parse);
        if name == "trigger_message" && trigger.is_none() {
            return Err(self.refuse(tool, "message_not_allowed"));
        }
        let Ok((station, target, handle)) = csms.connected(identity) else {
            return Err(self.refuse(tool, "offline"));
        };
        let (call, case, key) = {
            let slot = crate::lock(&self.slot);
            (slot.call.clone(), slot.case.clone(), slot.key.clone())
        };
        let fact = |event| csms.record(&self.actor, event);
        // The intent first: a command nothing recorded is not sent.
        if fact(Event::AgentSent {
            agent: self.agent.clone(),
            call: call.clone(),
            case,
            key,
            station: identity.to_owned(),
            tool: name.to_owned(),
            at: now,
        })
        .is_err()
        {
            crate::lock(&self.slot).verdict = Some(Verdict::Unrecorded);
            return Err(ToolError::Refused {
                tool: tool.clone(),
                detail: "unrecorded".to_owned(),
            });
        }
        let sent = Self::send(handle, &target, station.ocpp, name, trigger).await;
        let (verdict, outcome) = match sent {
            Sent::Answered(answer) | Sent::CallError(answer) => {
                (Verdict::Outcome(answer.as_str()), answer.as_str())
            }
            Sent::Unknown => (Verdict::Outcome(UNKNOWN), UNKNOWN),
            Sent::Kept => (Verdict::Refused("offline"), "refused"),
        };
        crate::lock(&self.slot).verdict = Some(verdict);
        // An answer that cannot be recorded leaves the hold in place.
        if fact(Event::AgentAnswered {
            agent: self.agent.clone(),
            call,
            station: identity.to_owned(),
            tool: name.to_owned(),
            outcome: outcome.to_owned(),
            at: csms.now(),
        })
        .is_err()
        {
            tracing::error!(station = %identity, agent = %self.agent, "an agent's answer could not be recorded; the station stays held");
        }
        let detail = || outcome.to_owned();
        match sent {
            // Only the closed word: nothing the station wrote goes back.
            Sent::Answered(_) | Sent::CallError(_) => Ok(json!({ "outcome": outcome })),
            Sent::Unknown => Err(ToolError::TimedOut {
                tool: tool.clone(),
                detail: detail(),
            }),
            Sent::Kept => Err(ToolError::Unreachable {
                tool: tool.clone(),
                detail: "offline".to_owned(),
            }),
        }
    }

    /// In-process: the command leaves on the station's own OCPP socket.
    fn destination(&self, _tool: &ToolId) -> Destination {
        Destination::Local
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
