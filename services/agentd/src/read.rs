//! What the desk reads.

use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use axum::{Json, Router};
use emob_service::Operators;
use serde::Serialize;

use crate::finding::{Outcome, Words};
use crate::ledger::{Done, Standing};
use crate::worker::{Agentd, STATION};

/// The most findings and ended works one answer holds.
const SHOWN: usize = 50;

/// One agent.
#[derive(Debug, Serialize)]
struct Listed {
    name: String,
    title: Words,
    purpose: Words,
    events: Vec<String>,
    tools: Vec<String>,
    /// How many pieces of work it is at.
    working: usize,
    /// Why it cannot do its work, when it cannot.
    trouble: Option<String>,
}

/// `GET /v1/agentd/today`.
#[derive(Debug, Serialize)]
struct Today {
    agents: Vec<Listed>,
    /// What a person has to do, the costliest first.
    findings: Vec<Standing>,
    findings_total: usize,
    /// What the agents did, the newest first.
    done: Vec<Done>,
    /// Stations that wait because the estate's hourly limit is reached.
    waiting: usize,
    /// Events no agent subscribes to, since the start.
    ignored: u64,
}

/// The view for staff.
pub fn router(agentd: Arc<Agentd>, operators: Operators) -> Router {
    let reads = Router::new()
        .route("/v1/agentd/today", get(today))
        .with_state(agentd);
    emob_service::serve::operator_only(reads, operators)
}

async fn today(State(agentd): State<Arc<Agentd>>) -> Response {
    let now = agentd.now();
    let today = agentd.with_state(|state| {
        let mut findings: Vec<Standing> = state.findings().cloned().collect();
        findings.sort_by(|a, b| {
            crate::finding::costliest(&a.finding, &b.finding).then(a.since.cmp(&b.since))
        });
        let findings_total = findings.len();
        findings.truncate(SHOWN);
        let failed = |agent: &str| {
            state
                .last
                .iter()
                .filter(|((by, _), last)| by == agent && last.outcome == Outcome::Failed)
                .find_map(|(_, last)| last.reason.clone())
        };
        Today {
            agents: agentd
                .agents()
                .values()
                .map(|loaded| Listed {
                    name: loaded.name.clone(),
                    title: loaded.title.clone(),
                    purpose: loaded.purpose.clone(),
                    events: loaded.events.clone(),
                    tools: loaded.tools.clone(),
                    working: state
                        .open
                        .values()
                        .filter(|work| work.agent == loaded.name)
                        .count(),
                    trouble: agentd
                        .trouble(&loaded.name)
                        .or_else(|| failed(&loaded.name)),
                })
                .collect(),
            findings,
            findings_total,
            done: state.done.iter().rev().take(SHOWN).cloned().collect(),
            waiting: state
                .last
                .iter()
                .filter(|((agent, _), last)| {
                    agent == STATION
                        && last.reason.as_deref() == Some("estate_limit")
                        && now - last.at < time::Duration::HOUR
                })
                .count(),
            ignored: agentd.ignored(),
        }
    });
    Json(today).into_response()
}
