//! What the gate checks on `csmsd`'s own state before a command leaves
//! (spec 064, D15): evidence the caller did not write.

use std::collections::BTreeMap;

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

/// What the journal says about the agents: folded, never configured.
#[derive(Debug, Clone, Default)]
pub struct Agents {
    /// The key id each (agent, case) first reached a station under.
    pub cases: BTreeMap<(String, String), String>,
    /// When agents' commands were sent, by station: the hourly limit counts these.
    pub sends: BTreeMap<String, Vec<OffsetDateTime>>,
    /// Commands sent and not yet answered, by station and tool.
    pub holds: BTreeMap<String, BTreeMap<String, Hold>>,
}

impl Agents {
    /// A command was handed to `station`: counted, and held until answered.
    pub(crate) fn sent(
        &mut self,
        station: String,
        tool: String,
        agent: String,
        call: String,
        at: OffsetDateTime,
    ) {
        let sends = self.sends.entry(station.clone()).or_default();
        sends.retain(|earlier| at - *earlier < time::Duration::HOUR);
        sends.push(at);
        self.holds
            .entry(station)
            .or_default()
            .insert(tool, Hold { agent, call, at });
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
    } else if evidence.charging && tool != "trigger_message" {
        Some("transaction_running")
    } else if evidence.sent_in_the_hour >= evidence.limit as usize {
        Some("limit")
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
    };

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
        let send = |agents: &mut Agents, tool: &str, at| {
            agents.sent("CP-1".into(), tool.into(), "support".into(), "c".into(), at);
        };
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
