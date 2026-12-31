//! What the agents read here, and what the desk sees and decides about them.
//!
//! An agent reads what its manifest grants, of its own party's stations, and nothing that names
//! a person: a refused session is its position, its meter and its energy.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use emob_core::{ConnectorType, Energy, EvseId};
use emob_ocpp::fault::Remedy;
use emob_poi::status::PointStatus;
use emob_service::journal::Journal;
use emob_service::{Actor, Operators};
use emob_tariff::Tariff;
use serde::{Deserialize, Serialize};

use super::Gate;
use super::guard::{Act, Pause, RECENT};
use crate::Outcome;
use crate::journal::{Event, Presence};

/// The days of refused sessions an agent reads.
pub const REFUSAL_DAYS: i64 = 7;

/// The most refused sessions one answer holds, the newest first.
pub const REFUSALS: usize = 500;

/// One station as an agent acts on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Station {
    /// Its OCPP identity.
    pub station: String,
    /// The point it serves.
    pub evse: EvseId,
    /// Whether it is connected.
    pub online: bool,
    /// What the point is doing, in the words of `de.emob.point.changed`.
    pub status: String,
    /// The error code of its fault, when it names one.
    pub fault: Option<String>,
    /// What a named fault calls for: `reset`, `unlock` or `person`.
    pub remedy: Option<String>,
    /// Whether a transaction runs there.
    pub charging: bool,
    /// Whether an agent's command there is unanswered.
    pub held: bool,
    /// When it last booted.
    #[serde(with = "time::serde::rfc3339::option")]
    pub booted_at: Option<time::OffsetDateTime>,
}

/// One refused session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    /// Its position, under which the desk shows it.
    pub position: u64,
    /// The station.
    pub station: String,
    /// The meter its records name, when they do.
    pub meter: Option<String>,
    /// What the readings say was drawn, when they add up.
    pub energy: Option<Energy>,
    /// The kind of the finding that decided; none when no evidence did.
    pub kind: Option<emob_eichrecht::FindingKind>,
    /// Why, the deciding reason first.
    pub reasons: Vec<String>,
    /// When it was decided.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
}

/// One point, and every price it offers now or will.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Offer {
    /// The station.
    pub station: String,
    /// The point.
    pub evse: EvseId,
    /// Whether the public may use it.
    pub publicly_accessible: bool,
    /// Its connector.
    pub connector: ConnectorType,
    /// Its rated power.
    pub rated_power_kw: rust_decimal::Decimal,
    /// When it was put into service, when the estate says so.
    pub commissioned: Option<String>,
    /// The version of its tariff in force, and each later one.
    pub tariffs: Vec<Tariff>,
}

type Shared<J> = Option<Arc<Gate<J>>>;

/// `GET /v1/csmsd/agent/{stations,refusals,offers}`.
pub(super) fn routes<J: Journal + Send + Sync + 'static>(gate: Shared<J>) -> Router {
    Router::new()
        .route("/v1/csmsd/agent/stations", get(stations::<J>))
        .route("/v1/csmsd/agent/refusals", get(refusals::<J>))
        .route("/v1/csmsd/agent/offers", get(offers::<J>))
        .with_state(gate)
}

/// The gate, when `actor` is one of its agents, its manifest grants `read` and
/// the stations are its party's.
fn granted<J: Journal + Send + Sync + 'static>(
    gate: Shared<J>,
    actor: &Actor,
    read: &str,
) -> Result<Arc<Gate<J>>, StatusCode> {
    let (Some(gate), Actor::Agent(agent)) = (gate, actor) else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let may = gate.agents.get(agent).is_some_and(|runner| {
        runner.manifest.grants(&format!("{}/{read}", super::SERVER))
            && runner.party == gate.csms.party
    });
    if may {
        Ok(gate)
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct One {
    station: Option<String>,
}

async fn stations<J: Journal + Send + Sync + 'static>(
    State(gate): State<Shared<J>>,
    Extension(actor): Extension<Actor>,
    Query(one): Query<One>,
) -> Response {
    let gate = match granted(gate, &actor, "stations") {
        Ok(gate) => gate,
        Err(refused) => return refused.into_response(),
    };
    let now = gate.csms.now();
    let stations: Vec<Station> = gate.csms.with_state(|state| {
        state
            .registry
            .values()
            .filter(|listed| one.station.as_ref().is_none_or(|id| *id == listed.identity))
            .map(|listed| {
                let known = state.stations.get(&listed.identity);
                let online =
                    known.is_some_and(|known| matches!(known.presence, Some(Presence::Online(_))));
                let status = known
                    .filter(|_| online)
                    .and_then(|known| known.public_status(now).0)
                    .and_then(|seen| PointStatus::from_ocpp(&seen.status))
                    .unwrap_or(PointStatus::Unknown);
                let fault = known
                    .and_then(|known| known.fault())
                    .filter(|_| status == PointStatus::Faulted);
                Station {
                    station: listed.identity.clone(),
                    evse: listed.evse.clone(),
                    online,
                    status: status.as_profile_str().to_owned(),
                    fault: fault.map(str::to_owned),
                    remedy: fault.map(|code| Remedy::of(code).as_str().to_owned()),
                    charging: state.charging(&listed.identity),
                    held: state.agents.holds.contains_key(&listed.identity),
                    booted_at: known.and_then(|known| known.boots.last().copied()),
                }
            })
            .collect()
    });
    Json(serde_json::json!({ "stations": stations })).into_response()
}

async fn refusals<J: Journal + Send + Sync + 'static>(
    State(gate): State<Shared<J>>,
    Extension(actor): Extension<Actor>,
) -> Response {
    let gate = match granted(gate, &actor, "refusals") {
        Ok(gate) => gate,
        Err(refused) => return refused.into_response(),
    };
    let since = gate.csms.now() - time::Duration::days(REFUSAL_DAYS);
    let refusals: Vec<Refusal> = gate.csms.with_state(|state| {
        state
            .refusals
            .iter()
            .rev()
            .filter_map(|&position| {
                let (at, energy) = state.investigations.decided(position)?;
                Some((position, at, energy))
            })
            .take_while(|(_, at, _)| *at >= since)
            .take(REFUSALS)
            .filter_map(|(position, at, energy)| {
                let outcome = state.outcomes.get(usize::try_from(position).ok()?)?;
                let Outcome::Refused {
                    identity,
                    reasons,
                    findings,
                    ..
                } = outcome
                else {
                    return None;
                };
                let meter = state
                    .stations
                    .get(identity)
                    .and_then(|known| known.meters.values().max_by_key(|(_, since)| *since))
                    .and_then(|(meter, _)| meter.serial.clone());
                Some(Refusal {
                    position,
                    station: identity.clone(),
                    meter,
                    energy,
                    kind: findings.first().map(|finding| finding.kind),
                    reasons: crate::investigation::Explanation::of(reasons, &[]).reasons,
                    at,
                })
            })
            .collect()
    });
    Json(serde_json::json!({ "refusals": refusals })).into_response()
}

async fn offers<J: Journal + Send + Sync + 'static>(
    State(gate): State<Shared<J>>,
    Extension(actor): Extension<Actor>,
) -> Response {
    let gate = match granted(gate, &actor, "offers") {
        Ok(gate) => gate,
        Err(refused) => return refused.into_response(),
    };
    let csms = &gate.csms;
    let now = csms.now();
    let offers: Vec<Offer> = csms.with_state(|state| {
        state
            .registry
            .values()
            .map(|listed| Offer {
                station: listed.identity.clone(),
                evse: listed.evse.clone(),
                publicly_accessible: listed.publicly_accessible,
                connector: listed.connector,
                rated_power_kw: listed.rated_power_kw,
                commissioned: listed.commissioned.clone(),
                tariffs: csms
                    .tariffs
                    .get(&listed.tariff)
                    .map(|history| {
                        let in_force = history.in_force_at(now);
                        history
                            .versions()
                            .iter()
                            .filter(|version| {
                                in_force == Some(*version)
                                    || version.valid_from.is_some_and(|from| from > now)
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect()
    });
    Json(serde_json::json!({ "offers": offers })).into_response()
}

/// One agent, as the desk shows it.
#[derive(Debug, Serialize)]
struct Listed {
    name: String,
    /// The tools its manifest grants, every gate's.
    tools: Vec<String>,
    paused: Option<Pause>,
}

/// `GET /v1/csmsd/agents` for staff, and `POST …/agents/{agent}/pause` and
/// `/resume` for those who may write.
pub fn desk<J: Journal + Send + Sync + 'static>(gate: Shared<J>, operators: Operators) -> Router {
    let reads = Router::new()
        .route("/v1/csmsd/agents", get(listed::<J>))
        .with_state(gate.clone());
    let writes = Router::new()
        .route("/v1/csmsd/agents/{agent}/pause", post(pause::<J>))
        .route("/v1/csmsd/agents/{agent}/resume", post(resume::<J>))
        .with_state(gate);
    emob_service::serve::operator_only(reads, operators.clone())
        .merge(emob_service::serve::operator_write(writes, operators))
}

/// `GET /v1/csmsd/agents/{agent}/standing`, for the services of this estate:
/// whether an agent is paused. A pause is decided here and nowhere else.
pub fn standing<J: Journal + Send + Sync + 'static>(
    gate: Shared<J>,
    service: emob_service::Token,
) -> Router {
    let routes = Router::new()
        .route("/v1/csmsd/agents/{agent}/standing", get(stands::<J>))
        .with_state(gate);
    emob_service::serve::service_only(routes, service)
}

async fn stands<J: Journal + Send + Sync + 'static>(
    State(gate): State<Shared<J>>,
    Path(agent): Path<String>,
) -> Response {
    let Some(gate) = gate.filter(|gate| gate.agents.contains_key(&agent)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let paused = gate
        .csms
        .with_state(|state| state.agents.paused.contains_key(&agent));
    Json(emob_service::agent::Standing { agent, paused }).into_response()
}

async fn listed<J: Journal + Send + Sync + 'static>(State(gate): State<Shared<J>>) -> Response {
    let Some(gate) = gate else {
        return Json(serde_json::json!({ "agents": [], "acts": [] })).into_response();
    };
    gate.csms.with_state(|state| {
        let agents: Vec<Listed> = gate
            .agents
            .iter()
            .map(|(name, runner)| Listed {
                name: name.clone(),
                tools: runner
                    .manifest
                    .manifest
                    .spec
                    .tools
                    .iter()
                    .map(|grant| grant.reference.clone())
                    .collect(),
                paused: state.agents.paused.get(name).cloned(),
            })
            .collect();
        let acts: Vec<&Act> = state.agents.acts.iter().rev().take(RECENT).collect();
        Json(serde_json::json!({ "agents": agents, "acts": acts })).into_response()
    })
}

async fn pause<J: Journal + Send + Sync + 'static>(
    State(gate): State<Shared<J>>,
    Extension(by): Extension<Actor>,
    Path(agent): Path<String>,
) -> Response {
    switch(gate, &by, agent, true).await
}

async fn resume<J: Journal + Send + Sync + 'static>(
    State(gate): State<Shared<J>>,
    Extension(by): Extension<Actor>,
    Path(agent): Path<String>,
) -> Response {
    switch(gate, &by, agent, false).await
}

/// Record the switch once no command is on its way: a pause that was answered
/// is followed by no command of that agent.
async fn switch<J: Journal + Send + Sync + 'static>(
    gate: Shared<J>,
    by: &Actor,
    agent: String,
    pause: bool,
) -> Response {
    let Some(gate) = gate.filter(|gate| gate.agents.contains_key(&agent)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let _one = gate.serial.lock().await;
    let paused = gate
        .csms
        .with_state(|state| state.agents.paused.contains_key(&agent));
    if paused == pause {
        return StatusCode::NO_CONTENT.into_response();
    }
    let at = gate.csms.now();
    let event = if pause {
        Event::AgentPaused {
            agent,
            by: by.to_string(),
            at,
        }
    } else {
        Event::AgentResumed { agent, at }
    };
    match gate.csms.record(by, event) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}
