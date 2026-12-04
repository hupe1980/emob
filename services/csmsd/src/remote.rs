//! A charge started, stopped or held from a roaming partner's app (spec 051):
//! `roamd` asks with the estate's service token, naming the partner, and this
//! module asks the station in its own OCPP version.
//!
//! | | 1.6 | 2.0.1 and 2.1 |
//! |---|---|---|
//! | start | `RemoteStartTransaction` | `RequestStartTransaction` |
//! | stop | `RemoteStopTransaction` | `RequestStopTransaction` |
//!
//! The station still authorises the card it is asked to start for, through
//! the usual order (`empd`, then `roamd`), and `roamd` admits it because the
//! partner's command pre-authorised it. One station is one EVSE with one
//! connector, so a start names connector 1 (1.6) or EVSE 1 (2.x).

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use emob_service::Actor;
use emob_service::estate::Ocpp;
use emob_service::journal::Journal;
use ocpp_kit::transport::CsmsHandle;
use ocpp_kit::types::Identity;
use ocpp_kit::{v1_6, v2_0_1, v2_1};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Csmsd;
use crate::display::{TIMEOUT, failure_name, wire};
use crate::registry::Refusal;

fn typed<T: serde::de::DeserializeOwned>(value: serde_json::Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| error.to_string())
}

fn outcome(
    answer: Result<Result<String, ocpp_kit::engine::CallFailure>, tokio::time::error::Elapsed>,
) -> Result<String, String> {
    match answer {
        Ok(Ok(status)) => Ok(status),
        Ok(Err(failure)) => Err(failure_name(&failure).to_owned()),
        Err(_) => Err("no answer".to_owned()),
    }
}

/// Ask the station to start for `uid`; its word (`Accepted`, `Rejected`), or
/// why nothing was answered.
///
/// # Errors
///
/// No answer, a `CALLERROR`, or a request the kit would not build.
pub async fn start(
    handle: &CsmsHandle,
    target: &Identity,
    ocpp: Ocpp,
    id: i32,
    uid: &str,
) -> Result<String, String> {
    let token = json!({ "idToken": uid, "type": "ISO14443" });
    let answer = match ocpp {
        Ocpp::V1_6 => {
            let request: v1_6::RemoteStartTransactionRequest =
                typed(json!({ "connectorId": 1, "idTag": uid }))?;
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| wire(&answer.status)))
        }
        Ocpp::V2_0_1 => {
            let request: v2_0_1::RequestStartTransactionRequest =
                typed(json!({ "idToken": token, "remoteStartId": id, "evseId": 1 }))?;
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| wire(&answer.status)))
        }
        Ocpp::V2_1 => {
            let request: v2_1::RequestStartTransactionRequest =
                typed(json!({ "idToken": token, "remoteStartId": id, "evseId": 1 }))?;
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| wire(&answer.status)))
        }
    };
    outcome(answer)
}

/// Ask the station to stop `transaction`; its word, or why nothing was
/// answered.
///
/// # Errors
///
/// No answer, a `CALLERROR`, a 1.6 transaction id that is not a number, or a
/// request the kit would not build.
pub async fn stop(
    handle: &CsmsHandle,
    target: &Identity,
    ocpp: Ocpp,
    transaction: &str,
) -> Result<String, String> {
    let answer = match ocpp {
        Ocpp::V1_6 => {
            let id: i32 = transaction
                .parse()
                .map_err(|_| "a 1.6 transaction id is a number".to_owned())?;
            let request: v1_6::RemoteStopTransactionRequest =
                typed(json!({ "transactionId": id }))?;
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| wire(&answer.status)))
        }
        Ocpp::V2_0_1 => {
            let request: v2_0_1::RequestStopTransactionRequest =
                typed(json!({ "transactionId": transaction }))?;
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| wire(&answer.status)))
        }
        Ocpp::V2_1 => {
            let request: v2_1::RequestStopTransactionRequest =
                typed(json!({ "transactionId": transaction }))?;
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| wire(&answer.status)))
        }
    };
    outcome(answer)
}

impl<J: Journal> Csmsd<J> {
    fn connected(
        &self,
        identity: &str,
    ) -> Result<(emob_service::estate::Station, Identity, &CsmsHandle), Refusal> {
        let refuse = |field: &str, reason: String| Refusal {
            field: field.to_owned(),
            reason,
        };
        let station = self
            .registered(identity)
            .ok_or_else(|| refuse("identity", format!("{identity} is not registered")))?;
        let Some((_, handle)) = self.display.get() else {
            return Err(refuse(
                "station",
                "this CSMS is not listening for stations".to_owned(),
            ));
        };
        let online = self.with_state(|state| {
            state.stations.get(identity).is_some_and(|known| {
                matches!(known.presence, Some(crate::journal::Presence::Online(_)))
            })
        });
        if !online {
            return Err(refuse("station", format!("{identity} is offline")));
        }
        let target =
            Identity::new(identity).map_err(|error| refuse("identity", error.to_string()))?;
        Ok((station, target, handle))
    }

    /// Ask `identity` to start a charge for `uid` on a partner's behalf; the
    /// station's word.
    ///
    /// # Errors
    ///
    /// An unknown, offline or unconnected station, one already charging, or
    /// one that does not answer.
    pub async fn remote_start(
        &self,
        by: &Actor,
        identity: &str,
        uid: &str,
    ) -> Result<String, Refusal> {
        let (station, target, handle) = self.connected(identity)?;
        let busy = self.with_state(|state| state.inflight.keys().any(|(at, _)| at == identity));
        if busy {
            return Err(Refusal {
                field: "station".to_owned(),
                reason: format!("{identity} is charging"),
            });
        }
        let id =
            i32::try_from(self.now().unix_timestamp().rem_euclid(i64::from(i32::MAX))).unwrap_or(1);
        let word = start(handle, &target, station.ocpp, id, uid.trim())
            .await
            .map_err(|why| Refusal {
                field: "station".to_owned(),
                reason: format!("{identity}: {why}"),
            })?;
        tracing::info!(station = %identity, %by, answered = %word, "remote start");
        Ok(word)
    }

    /// Ask `identity` to stop `transaction`; the station's word.
    ///
    /// # Errors
    ///
    /// An unknown, offline or unconnected station, a transaction not running
    /// there, or a station that does not answer.
    pub async fn remote_stop(
        &self,
        by: &Actor,
        identity: &str,
        transaction: &str,
    ) -> Result<String, Refusal> {
        let (station, target, handle) = self.connected(identity)?;
        let running = self.with_state(|state| {
            state
                .inflight
                .contains_key(&(identity.to_owned(), transaction.to_owned()))
        });
        if !running {
            return Err(Refusal {
                field: "transaction".to_owned(),
                reason: format!("{transaction} is not running at {identity}"),
            });
        }
        let word = stop(handle, &target, station.ocpp, transaction)
            .await
            .map_err(|why| Refusal {
                field: "station".to_owned(),
                reason: format!("{identity}: {why}"),
            })?;
        tracing::info!(station = %identity, %by, answered = %word, "remote stop");
        Ok(word)
    }
}

/// Who `roamd` acts for.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    uid: String,
    partner: emob_core::PartyId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Stop {
    transaction: String,
    partner: emob_core::PartyId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hold {
    uid: String,
    minutes: u32,
    partner: emob_core::PartyId,
}

#[derive(Serialize)]
struct Said {
    status: String,
}

#[derive(Serialize)]
struct Held {
    number: u64,
    #[serde(with = "time::serde::rfc3339")]
    until: time::OffsetDateTime,
}

fn refused(refusal: &Refusal) -> Response {
    let status = if refusal.field == "identity" {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::CONFLICT
    };
    (
        status,
        Json(json!({ "field": refusal.field, "reason": refusal.reason })),
    )
        .into_response()
}

type Shared<J> = Arc<Csmsd<J>>;

async fn start_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path(identity): Path<String>,
    Json(body): Json<Start>,
) -> Response {
    let by = Actor::partner(&body.partner);
    match csmsd.remote_start(&by, &identity, &body.uid).await {
        Ok(status) => Json(Said { status }).into_response(),
        Err(refusal) => refused(&refusal),
    }
}

async fn stop_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path(identity): Path<String>,
    Json(body): Json<Stop>,
) -> Response {
    let by = Actor::partner(&body.partner);
    match csmsd.remote_stop(&by, &identity, &body.transaction).await {
        Ok(status) => Json(Said { status }).into_response(),
        Err(refusal) => refused(&refusal),
    }
}

async fn hold_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path(identity): Path<String>,
    Json(body): Json<Hold>,
) -> Response {
    let by = Actor::partner(&body.partner);
    let reason = format!("roaming partner {}", body.partner);
    match csmsd
        .reserve(&by, &identity, &body.uid, body.minutes, &reason)
        .await
    {
        Ok((number, until)) => (StatusCode::CREATED, Json(Held { number, until })).into_response(),
        Err(refusal) => refused(&refusal),
    }
}

async fn release_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path((identity, number)): Path<(String, u64)>,
) -> Response {
    match csmsd
        .cancel_reservation(&Actor::Timer, &identity, number)
        .await
    {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn points_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    axum::extract::Query(query): axum::extract::Query<crate::read::RegistryQuery>,
) -> Response {
    crate::read::public_page(&csmsd, &query)
}

/// What `roamd` may ask on a partner's behalf, behind the estate's service
/// token only (SR-397): the public points it publishes as Locations, and
/// start, stop, hold and release.
pub fn router<J: Journal>(csmsd: Shared<J>, service: emob_service::Token) -> axum::Router {
    let routes = axum::Router::new()
        .route("/v1/csmsd/points", axum::routing::get(points_route::<J>))
        .route(
            "/v1/csmsd/stations/{identity}/start",
            axum::routing::post(start_route::<J>),
        )
        .route(
            "/v1/csmsd/stations/{identity}/stop",
            axum::routing::post(stop_route::<J>),
        )
        .route(
            "/v1/csmsd/stations/{identity}/holds",
            axum::routing::post(hold_route::<J>),
        )
        .route(
            "/v1/csmsd/stations/{identity}/holds/{number}/release",
            axum::routing::post(release_route::<J>),
        )
        .with_state(csmsd);
    emob_service::serve::service_only(routes, service)
}
