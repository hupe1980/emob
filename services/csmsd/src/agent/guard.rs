//! What the gate checks on `csmsd`'s own state before a command leaves
//!: evidence the caller did not write.

use std::collections::{BTreeMap, VecDeque};

use time::OffsetDateTime;

/// The outcome of a command nobody answered. It holds the station.
pub const UNKNOWN: &str = "unknown";

/// An agent's command the station has not answered: no agent is sent to that
/// station until it boots, reports, or the desk decides.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Hold {
    /// Who asked.
    pub agent: String,
    /// The call.
    pub call: String,
    /// When it was sent.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// How many of the agents' commands the desk is shown.
pub const RECENT: usize = 50;

/// How long the answer to a command is kept under the key it was asked with.
pub const REMEMBERED: time::Duration = time::Duration::hours(24);

/// The commands that change what a station does; a trigger only asks.
#[must_use]
pub fn intervenes(tool: &str) -> bool {
    tool != "trigger_message"
}

/// One command an agent sent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Act {
    /// The agent.
    pub agent: String,
    /// The call.
    pub call: String,
    /// The station.
    pub station: String,
    /// The tool.
    pub tool: String,
    /// The key it was asked under.
    #[serde(skip)]
    pub once: String,
    /// The station's word; none while it has not answered.
    pub outcome: Option<String>,
    /// When it was sent.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// An agent the desk paused.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Pause {
    /// Who paused it.
    pub by: String,
    /// Since when.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// What the journal says about the agents: folded, never configured.
#[derive(Debug, Clone, Default)]
pub struct Agents {
    /// When agents' commands were sent, by station: the hourly limit counts these.
    pub sends: BTreeMap<String, Vec<OffsetDateTime>>,
    /// When agents reset or unlocked any station in the last hour.
    interventions: VecDeque<OffsetDateTime>,
    /// Commands sent and not yet answered, by station and tool.
    pub holds: BTreeMap<String, BTreeMap<String, Hold>>,
    /// The agents the desk paused.
    pub paused: BTreeMap<String, Pause>,
    /// The commands sent, oldest first: the last [`REMEMBERED`] of them, and
    /// never fewer than [`RECENT`].
    pub acts: VecDeque<Act>,
}

impl Agents {
    /// A command was handed to a station: counted, and held until answered.
    pub(crate) fn sent(&mut self, act: Act) {
        let at = act.at;
        let sends = self.sends.entry(act.station.clone()).or_default();
        sends.retain(|earlier| at - *earlier < time::Duration::HOUR);
        sends.push(at);
        if intervenes(&act.tool) {
            self.interventions
                .retain(|earlier| at - *earlier < time::Duration::HOUR);
            self.interventions.push_back(at);
        }
        self.holds.entry(act.station.clone()).or_default().insert(
            act.tool.clone(),
            Hold {
                agent: act.agent.clone(),
                call: act.call.clone(),
                at,
            },
        );
        while self.acts.len() >= RECENT
            && self
                .acts
                .front()
                .is_some_and(|first| at - first.at >= REMEMBERED)
        {
            self.acts.pop_front();
        }
        self.acts.push_back(act);
    }

    /// The station answered `call`, or did not in time.
    pub(crate) fn answered(&mut self, call: &str, outcome: &str) {
        if let Some(act) = self.acts.iter_mut().rev().find(|act| act.call == call) {
            act.outcome = Some(outcome.to_owned());
        }
    }

    /// The command `agent` already sent under the key `once`.
    #[must_use]
    pub fn under(&self, agent: &str, once: &str) -> Option<&Act> {
        self.acts
            .iter()
            .rev()
            .find(|act| act.agent == agent && act.once == once)
    }

    /// End the hold on `station` for `tool`, or every hold there.
    pub(crate) fn settle(&mut self, station: &str, tool: Option<&str>) {
        if let Some(holds) = self.holds.get_mut(station) {
            match tool {
                Some(tool) => {
                    holds.remove(tool);
                }
                None => holds.clear(),
            }
            if holds.is_empty() {
                self.holds.remove(station);
            }
        }
    }

    /// Commands agents sent `station` in the hour before `now`.
    #[must_use]
    pub fn sent_in_the_hour(&self, station: &str, now: OffsetDateTime) -> usize {
        self.sends.get(station).map_or(0, |sends| {
            sends
                .iter()
                .filter(|at| now - **at < time::Duration::HOUR)
                .count()
        })
    }

    /// Resets and unlocks agents sent any station in the hour before `now`.
    #[must_use]
    pub fn interventions_in_the_hour(&self, now: OffsetDateTime) -> usize {
        self.interventions
            .iter()
            .filter(|at| now - **at < time::Duration::HOUR)
            .count()
    }
}

/// What the guard reads about one station.
#[derive(Debug, Clone, Copy)]
pub struct Evidence {
    /// The agent's party is the one whose stations these are.
    pub own_party: bool,
    /// The station is registered.
    pub registered: bool,
    /// It is connected.
    pub online: bool,
    /// An agent's command there is unanswered.
    pub held: bool,
    /// A transaction is running there.
    pub charging: bool,
    /// Commands agents sent it in the last hour.
    pub sent_in_the_hour: usize,
    /// The most they may.
    pub limit: u32,
    /// The station names a fault no reset may clear.
    pub fault_for_a_person: bool,
    /// Resets and unlocks agents sent all stations in the last hour.
    pub interventions_in_the_hour: usize,
    /// The most they may.
    pub interventions: u32,
}

/// Why `tool` is not sent, as the answer's `reason` says it; `None` sends it.
///
/// A running transaction refuses a reset and an unlock `[OCPP 2.0.1 B11, F05]`;
/// a trigger only asks for a report and is sent beside one.
#[must_use]
pub fn refusal(tool: &str, evidence: Evidence) -> Option<&'static str> {
    if !evidence.own_party {
        Some("other_party")
    } else if !evidence.registered {
        Some("unknown_station")
    } else if !evidence.online {
        Some("offline")
    } else if evidence.held {
        Some("unsettled")
    } else if evidence.charging && intervenes(tool) {
        Some("transaction_running")
    } else if evidence.fault_for_a_person && intervenes(tool) {
        Some("fault_for_a_person")
    } else if evidence.sent_in_the_hour >= evidence.limit as usize {
        Some("limit")
    } else if intervenes(tool)
        && evidence.interventions_in_the_hour >= evidence.interventions as usize
    {
        Some("estate_limit")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLEAR: Evidence = Evidence {
        own_party: true,
        registered: true,
        online: true,
        held: false,
        charging: false,
        sent_in_the_hour: 0,
        limit: 4,
        fault_for_a_person: false,
        interventions_in_the_hour: 0,
        interventions: 20,
    };

    fn act(tool: &str, once: &str, at: OffsetDateTime) -> Act {
        Act {
            agent: "support".into(),
            call: format!("{tool}-{at}"),
            station: "CP-1".into(),
            tool: tool.into(),
            once: once.into(),
            outcome: None,
            at,
        }
    }

    // 071-agents-do-the-work/SR-497
    #[test]
    fn sr_497_the_estate_limit_and_a_named_hardware_fault_refuse_a_reset_and_not_a_question() {
        let outage = Evidence {
            interventions_in_the_hour: 20,
            ..CLEAR
        };
        let hot = Evidence {
            fault_for_a_person: true,
            ..CLEAR
        };
        for (evidence, why) in [(outage, "estate_limit"), (hot, "fault_for_a_person")] {
            assert_eq!(refusal("reset", evidence), Some(why));
            assert_eq!(refusal("unlock_connector", evidence), Some(why));
            assert_eq!(refusal("trigger_message", evidence), None);
        }
        let at = time::macros::datetime!(2026-11-03 10:00 UTC);
        let mut agents = Agents::default();
        agents.sent(act("reset", "k", at));
        agents.sent(act("trigger_message", "k", at));
        assert_eq!(agents.interventions_in_the_hour(at), 1);
        assert_eq!(
            agents.interventions_in_the_hour(at + time::Duration::HOUR),
            0
        );
    }

    // 071-agents-do-the-work/SR-495
    #[test]
    fn sr_495_a_command_is_found_under_its_key_and_by_its_own_agent_alone() {
        let at = time::macros::datetime!(2026-11-03 10:00 UTC);
        let mut agents = Agents::default();
        agents.sent(act("reset", "run-1/2", at));
        assert_eq!(agents.under("support", "run-1/2").unwrap().outcome, None);
        agents.answered(&act("reset", "k", at).call, "accepted");
        let found = agents.under("support", "run-1/2").unwrap();
        assert_eq!(found.outcome.as_deref(), Some("accepted"));
        assert!(agents.under("field", "run-1/2").is_none());
        assert!(agents.under("support", "run-1/3").is_none());
        for minute in 0..200 {
            let later = at + time::Duration::minutes(minute);
            agents.sent(act("trigger_message", "k", later));
        }
        assert!(agents.under("support", "run-1/2").is_some(), "kept a day");
    }

    // 064-the-estate-among-others/SR-456
    #[test]
    fn sr_456_a_command_is_refused_on_what_csmsd_knows() {
        assert_eq!(refusal("reset", CLEAR), None);
        for (evidence, why) in [
            (
                Evidence {
                    own_party: false,
                    ..CLEAR
                },
                "other_party",
            ),
            (
                Evidence {
                    registered: false,
                    ..CLEAR
                },
                "unknown_station",
            ),
            (
                Evidence {
                    online: false,
                    ..CLEAR
                },
                "offline",
            ),
            (
                Evidence {
                    held: true,
                    ..CLEAR
                },
                "unsettled",
            ),
            (
                Evidence {
                    charging: true,
                    ..CLEAR
                },
                "transaction_running",
            ),
            (
                Evidence {
                    sent_in_the_hour: 4,
                    ..CLEAR
                },
                "limit",
            ),
        ] {
            assert_eq!(refusal("reset", evidence), Some(why));
            assert_eq!(refusal("unlock_connector", evidence), Some(why));
        }
        let charging = Evidence {
            charging: true,
            ..CLEAR
        };
        assert_eq!(refusal("trigger_message", charging), None);
    }

    // 064-the-estate-among-others/SR-458
    #[test]
    fn sr_458_a_sent_command_holds_until_it_is_settled() {
        let at = time::macros::datetime!(2026-11-03 10:00 UTC);
        let mut agents = Agents::default();
        let send = |agents: &mut Agents, tool: &str, at| agents.sent(act(tool, "k", at));
        send(&mut agents, "reset", at);
        send(&mut agents, "unlock_connector", at);
        assert_eq!(agents.holds["CP-1"].len(), 2);
        agents.settle("CP-1", Some("unlock_connector"));
        assert!(agents.holds["CP-1"].contains_key("reset"));
        agents.settle("CP-1", None);
        assert!(agents.holds.is_empty());
        assert_eq!(
            agents.sent_in_the_hour("CP-1", at + time::Duration::minutes(59)),
            2
        );
        assert_eq!(
            agents.sent_in_the_hour("CP-1", at + time::Duration::HOUR),
            0
        );
    }
}
