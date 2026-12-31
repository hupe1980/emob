//! emob's agents on Heute: what they did, what they could not do and
//! leave to a person, and the switch that pauses one.
//!
//! `csmsd` holds the gate, so it lists every agent and enforces a pause;
//! `agentd` runs the agents emob brings, and says what they found. An agent that
//! runs elsewhere is known by the commands `csmsd` sent for it.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::extract::Path;
use axum::http::StatusCode;
use axum::routing::post;
use emob_eichrecht::FindingKind;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::api::{self, Problem, Text, Writer};
use crate::fetch::Source;
use crate::heute::Reading;
use crate::signin::Desk;
use crate::{Page, why};

/// The most ended works and commands shown.
const SHOWN: usize = 20;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/agents/{agent}/pause", post(pause))
        .route("/agents/{agent}/resume", post(resume))
}

/// `GET /v1/csmsd/agents`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Gate {
    /// Every agent of the estate.
    pub agents: Vec<Admitted>,
    /// The newest commands sent for one.
    pub acts: Vec<Act>,
}

/// One agent the gate admits.
#[derive(Debug, Clone, Deserialize)]
pub struct Admitted {
    /// Its name.
    pub name: String,
    /// What its manifest grants.
    pub tools: Vec<String>,
    /// Who paused it.
    pub paused: Option<Pause>,
}

/// One command `csmsd` sent for an agent.
#[derive(Debug, Clone, Deserialize)]
pub struct Act {
    /// The agent.
    pub agent: String,
    /// The station.
    pub station: String,
    /// The command.
    pub tool: String,
    /// The station's word; none while it has not answered.
    pub outcome: Option<String>,
    /// When it was sent.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// `GET /v1/agentd/today`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Agentd {
    agents: Vec<Run>,
    findings: Vec<Finding>,
    findings_total: usize,
    done: Vec<Work>,
    waiting: usize,
}

#[derive(Debug, Clone, Deserialize)]
struct Run {
    name: String,
    title: Text,
    purpose: Text,
    tools: Vec<String>,
    working: usize,
    trouble: Option<String>,
}

/// Who paused an agent, and since when.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Pause {
    /// The operator.
    pub by: String,
    /// Since when.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
}

/// One agent.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Agent {
    /// Its name.
    pub name: String,
    /// What it is called; none for one that runs elsewhere.
    pub title: Option<Text>,
    /// What it is for.
    pub purpose: Option<Text>,
    /// What its manifest grants.
    pub tools: Vec<String>,
    /// Paused, and by whom.
    pub paused: Option<Pause>,
    /// How many pieces of work it is at.
    pub working: usize,
    /// Why it cannot do its work now.
    pub trouble: Option<String>,
}

/// One thing an agent found and a person has to settle.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "AgentFinding")]
pub struct Finding {
    /// Stable for the same finding.
    pub key: String,
    /// The agent.
    pub agent: String,
    /// When it was first found.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub since: OffsetDateTime,
    /// `station`, `evidence`, `tariff`, `duty`, `unstated` or `invoice`.
    pub kind: String,
    /// The station, meter, tariff, duty or invoice.
    pub subject: String,
    /// What was found.
    pub headline: Text,
    /// What fixes it.
    pub next: Option<Text>,
    /// The rule it rests on.
    pub cite: Option<String>,
    /// The cause of refused sessions; the desk words it as `cause`.
    #[serde(skip_serializing)]
    #[schemars(skip)]
    why: Option<FindingKind>,
    /// Why the sessions are not billed.
    #[serde(default)]
    pub cause: Option<Text>,
    /// The points, or the positions of the refused sessions; the first few.
    pub evidence: Vec<String>,
    /// How many there are.
    pub covers: usize,
    /// The kWh that cannot be billed.
    pub energy: Option<String>,
    /// What the agent tried first.
    pub tried: Vec<Step>,
}

/// One command and its answer.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Step {
    /// The command.
    pub tool: String,
    /// What was answered; none while nothing was.
    pub answer: Option<String>,
    /// Why it was refused.
    pub reason: Option<String>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
}

/// One piece of work that ended.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Work {
    /// The agent.
    pub agent: String,
    /// The station or invoice.
    pub subject: String,
    /// How it ended, as `agentd` names it; none for one command of an agent
    /// that runs elsewhere.
    pub outcome: Option<String>,
    /// The commands it sent.
    pub steps: Vec<Step>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
}

/// The agents, as Heute shows them.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Agents {
    /// Every agent of the estate.
    pub agents: Vec<Agent>,
    /// What a person has to settle, the costliest first.
    pub findings: Vec<Finding>,
    /// How many there are.
    pub findings_total: usize,
    /// What the agents did, the newest first.
    pub done: Vec<Work>,
    /// Stations that wait because the estate's hourly limit is reached.
    pub waiting: usize,
}

/// The view, from the gate's list and what `agentd` says; `None` where the
/// estate has no agent. Without `agentd` the list says nothing of their work,
/// so its failure is the reading's.
pub(crate) fn view(gate: &Source<Gate>, agentd: Option<Source<Agentd>>) -> Option<Reading<Agents>> {
    let gate = gate.up().cloned().unwrap_or_default();
    match agentd {
        None if gate.agents.is_empty() => None,
        None => Some(Reading::Up {
            view: merged(gate, Agentd::default()),
        }),
        Some(source) => Some(Reading::of(source, |agentd| merged(gate, agentd))),
    }
}

fn merged(gate: Gate, runs: Agentd) -> Agents {
    let ours: BTreeSet<String> = runs.agents.iter().map(|run| run.name.clone()).collect();
    let mut agents: Vec<Agent> = runs
        .agents
        .into_iter()
        .map(|run| {
            let held = gate.agents.iter().find(|held| held.name == run.name);
            Agent {
                title: Some(run.title),
                purpose: Some(run.purpose),
                tools: run.tools,
                paused: held.and_then(|held| held.paused.clone()),
                working: run.working,
                trouble: run.trouble,
                name: run.name,
            }
        })
        .collect();
    let elsewhere = |name: &String| !ours.contains(name);
    agents.extend(
        gate.agents
            .into_iter()
            .filter(|held| elsewhere(&held.name))
            .map(|held| Agent {
                name: held.name,
                title: None,
                purpose: None,
                tools: held.tools,
                paused: held.paused,
                working: 0,
                trouble: None,
            }),
    );
    let mut done = runs.done;
    done.extend(
        gate.acts
            .into_iter()
            .filter(|act| elsewhere(&act.agent))
            .map(|act| Work {
                agent: act.agent,
                subject: act.station,
                outcome: None,
                steps: vec![Step {
                    tool: act.tool,
                    answer: act.outcome,
                    reason: None,
                    at: act.at,
                }],
                at: act.at,
            }),
    );
    done.sort_by_key(|work| core::cmp::Reverse(work.at));
    done.truncate(SHOWN);
    let mut findings = runs.findings;
    for finding in &mut findings {
        finding.cause = finding.why.map(why::cause);
    }
    Agents {
        agents,
        findings,
        findings_total: runs.findings_total,
        done,
        waiting: runs.waiting,
    }
}

async fn pause(desk: Desk, _: Writer, Path(agent): Path<String>) -> Result<StatusCode, Problem> {
    switch(&desk, &agent, "pause").await
}

async fn resume(desk: Desk, _: Writer, Path(agent): Path<String>) -> Result<StatusCode, Problem> {
    switch(&desk, &agent, "resume").await
}

/// `csmsd` alone decides a pause; `billd` and `agentd` ask it.
async fn switch(desk: &Desk, agent: &str, to: &str) -> Result<StatusCode, Problem> {
    if agent.is_empty()
        || !agent
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
    {
        return Err(Problem::not_found());
    }
    let address = api::at(&desk.csmsd, &format!("/v1/csmsd/agents/{agent}/{to}"));
    desk.reader
        .command(&address)
        .await
        .map_err(|why| Problem::asked("csmsd", why))?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::Why;
    use serde_json::json;

    fn gate() -> Source<Gate> {
        let pause = json!({ "by": "operator:x", "at": "2026-11-03T10:00:00Z" });
        let gate = json!({
            "agents": [
                { "name": "station_recovery", "tools": ["csmsd/reset"], "paused": pause },
                { "name": "support", "tools": ["csmsd/reset"], "paused": null },
            ],
            "acts": [
                { "agent": "support", "call": "1", "station": "CP-2", "tool": "reset", "outcome": "accepted", "at": "2026-11-03T10:00:00Z" },
                { "agent": "station_recovery", "call": "2", "station": "CP-1", "tool": "reset", "outcome": null, "at": "2026-11-03T10:00:00Z" },
            ],
        });
        Source::Up(serde_json::from_value(gate).unwrap())
    }

    fn agentd() -> Source<Agentd> {
        let words = json!({ "de": "a", "en": "b" });
        let agentd = json!({
            "agents": [{
                "name": "station_recovery", "title": words, "purpose": words, "events": [],
                "tools": ["csmsd/reset"], "working": 1, "trouble": null
            }],
            "findings": [{
                "agent": "evidence_triage", "since": "2026-11-03T10:00:00Z", "key": "M1|Signature",
                "kind": "evidence", "subject": "M1", "headline": words, "next": null,
                "cite": "[MessEG §33]", "why": "signature", "fault": null, "evidence": ["7"],
                "covers": 1, "energy": "12.5", "tried": []
            }],
            "findings_total": 1,
            "done": [{
                "agent": "station_recovery", "subject": "CP-1", "outcome": "recovered", "reason": null,
                "steps": [{ "tool": "reset", "answer": "accepted", "reason": null, "at": "2026-11-03T10:01:00Z" }],
                "at": "2026-11-03T10:02:00Z"
            }],
            "waiting": 0, "ignored": 0
        });
        Source::Up(serde_json::from_value(agentd).unwrap())
    }

    // 071-agents-do-the-work/SR-498, SR-501
    #[test]
    fn sr_501_the_desk_words_the_cause_and_lists_an_agent_that_runs_elsewhere() {
        let Some(Reading::Up { view }) = view(&gate(), Some(agentd())) else {
            panic!("a view");
        };
        let names: Vec<_> = view.agents.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["station_recovery", "support"]);
        assert!(view.agents[0].paused.is_some(), "the gate's pause counts");
        assert!(view.agents[1].title.is_none());
        let done: Vec<_> = view.done.iter().map(|w| w.agent.as_str()).collect();
        assert_eq!(done, ["station_recovery", "support"], "each act once");
        let cause = view.findings[0].cause.as_ref().unwrap();
        assert!(cause.de.contains("Signatur"));
        let sent = serde_json::to_value(&view).unwrap();
        assert!(sent["findings"][0].get("why").is_none());
    }

    #[test]
    fn an_estate_without_agents_shows_none_and_a_silent_agentd_is_named() {
        let none = Source::Up(Gate::default());
        assert!(view(&none, None).is_none());
        assert!(matches!(view(&gate(), None), Some(Reading::Up { .. })));
        let down = Source::Down {
            since: OffsetDateTime::UNIX_EPOCH,
            why: Why::NoAnswer,
        };
        assert!(matches!(
            view(&gate(), Some(down)),
            Some(Reading::Down { .. })
        ));
    }
}
