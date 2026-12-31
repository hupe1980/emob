//! A charge started, stopped or held from a roaming partner's app:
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

/// What a station answered a start with: its word, and the reason code a 2.x
/// station may give beside a `Rejected` (`InvalidProfile`, `InvalidSchedule`
/// `[OCPP 2.0.1 F01.FR.26]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Answered {
    /// `Accepted` or `Rejected`.
    pub status: String,
    /// The station's `statusInfo.reasonCode`, when it gave one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason_code: Option<String>,
}

/// Ask the station to start for `uid`, with `profile` when the station is on a
/// feeder; its word, or why nothing was answered.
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
    profile: Option<&emob_ocpp::StartProfile>,
) -> Result<Answered, String> {
    let token = json!({ "idToken": uid, "type": "ISO14443" });
    let said = |status: String, info: Option<String>| Answered {
        status,
        reason_code: info,
    };
    let answer = match ocpp {
        Ocpp::V1_6 => {
            let mut request: v1_6::RemoteStartTransactionRequest =
                typed(json!({ "connectorId": 1, "idTag": uid }))?;
            if let Some(profile) = profile {
                request = request.with_charging_profile(profile.v1_6());
            }
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| said(wire(&answer.status), None)))
        }
        Ocpp::V2_0_1 => {
            let mut request: v2_0_1::RequestStartTransactionRequest =
                typed(json!({ "idToken": token, "remoteStartId": id, "evseId": 1 }))?;
            if let Some(profile) = profile {
                request = request.with_charging_profile(profile.v2_0_1());
            }
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| {
                    answer.map(|answer| {
                        said(
                            wire(&answer.status),
                            answer.status_info.map(|info| info.reason_code),
                        )
                    })
                })
        }
        Ocpp::V2_1 => {
            let mut request: v2_1::RequestStartTransactionRequest =
                typed(json!({ "idToken": token, "remoteStartId": id, "evseId": 1 }))?;
            if let Some(profile) = profile {
                request = request.with_charging_profile(profile.v2_1());
            }
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| {
                    answer.map(|answer| {
                        said(
                            wire(&answer.status),
                            answer.status_info.map(|info| info.reason_code),
                        )
                    })
                })
        }
    };
    match answer {
        Ok(Ok(answered)) => Ok(answered),
        Ok(Err(failure)) => Err(failure_name(&failure).to_owned()),
        Err(_) => Err("no answer".to_owned()),
    }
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
    pub(crate) fn connected(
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
        let Some(handle) = self.handle.get() else {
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
    /// A station on a feeder is admitted first: the start carries a
    /// `TxProfile` with the power the feeder has free and a randomised delay, and
    /// the admission is a fact, so a restarted CSMS holds the same feeder. A full
    /// feeder refuses the start with the free power named; a station that refuses
    /// the profile answers `Rejected` `[OCPP 2.0.1 F01.FR.26]` and the admission
    /// is released.
    ///
    /// # Errors
    ///
    /// An unknown, offline or unconnected station, one already charging, a full
    /// feeder, or one that does not answer.
    pub async fn remote_start(
        &self,
        by: &Actor,
        identity: &str,
        uid: &str,
    ) -> Result<Answered, Refusal> {
        let (station, target, handle) = self.connected(identity)?;
        let busy = self.with_state(|state| state.charging(identity));
        if busy {
            return Err(Refusal {
                field: "station".to_owned(),
                reason: format!("{identity} is charging"),
            });
        }
        let id =
            i32::try_from(self.now().unix_timestamp().rem_euclid(i64::from(i32::MAX))).unwrap_or(1);
        let profile = self.admit(by, identity, id)?;
        let answered = start(
            handle,
            &target,
            station.ocpp,
            id,
            uid.trim(),
            profile.as_ref(),
        )
        .await;
        let release = |why: String| {
            if profile.is_some() {
                let now = self.now();
                if let Err(error) = self.record(
                    by,
                    crate::journal::Event::Released {
                        station: identity.to_owned(),
                        why,
                        at: now,
                    },
                ) {
                    tracing::error!(station = %identity, ?error, "a feeder admission could not be released");
                }
            }
        };
        let answered = match answered {
            Ok(answered) => answered,
            Err(why) => {
                release(why.clone());
                return Err(Refusal {
                    field: "station".to_owned(),
                    reason: format!("{identity}: {why}"),
                });
            }
        };
        if answered.status != "Accepted" {
            release(answered.reason_code.clone().map_or_else(
                || format!("the station answered {}", answered.status),
                |code| format!("the station answered {} ({code})", answered.status),
            ));
        }
        tracing::info!(
            station = %identity,
            %by,
            answered = %answered.status,
            reason = ?answered.reason_code,
            profiled = profile.is_some(),
            "remote start"
        );
        Ok(answered)
    }

    /// Admit a start at `identity` on its feeder, if it is on one: the profile it
    /// carries, recorded as `Admitted` under the same lock that read what the
    /// feeder holds, so two starts cannot both take the same free power.
    fn admit(
        &self,
        by: &Actor,
        identity: &str,
        id: i32,
    ) -> Result<Option<emob_ocpp::StartProfile>, Refusal> {
        let Some((feeder, stations)) = self
            .feeders
            .iter()
            .find(|(_, stations)| stations.contains(identity))
        else {
            return Ok(None);
        };
        let refuse = |reason: String| Refusal {
            field: "feeder".to_owned(),
            reason,
        };
        let now = self.now();
        let mut folded = crate::lock(&self.folded);
        let state = folded.state();
        let charging = |station: &str| state.charging(station);
        let holding: rust_decimal::Decimal = stations
            .iter()
            .filter(|station| station.as_str() != identity)
            .map(|station| {
                match state.admitted.get(station) {
                    Some(held) if charging(station) || now < held.lapses => held.limit_kw,
                    // A session emob did not admit draws what its EVSE can.
                    _ if charging(station) => state
                        .registry
                        .get(station)
                        .map_or(rust_decimal::Decimal::ZERO, |s| s.rated_power_kw),
                    _ => rust_decimal::Decimal::ZERO,
                }
            })
            .sum();
        let rated = state
            .registry
            .get(identity)
            .map_or(rust_decimal::Decimal::ZERO, |s| s.rated_power_kw);
        let admission = feeder.admit(
            holding,
            rated,
            3,
            emob_smart::feeder::draw(&[feeder.id(), &id.to_string()]),
        );
        let emob_smart::Admission::Start {
            limit_kw,
            delay_seconds,
        } = admission
        else {
            let emob_smart::Admission::Full { free_kw, needed_kw } = admission else {
                unreachable!("an admission starts or is full")
            };
            return Err(refuse(format!(
                "feeder {} is full: {free_kw} kW free, {needed_kw} kW needed",
                feeder.id()
            )));
        };
        let profile = emob_ocpp::StartProfile::of(&admission, id, feeder.delay_seconds())
            .ok_or_else(|| {
                refuse(format!(
                    "{limit_kw} kW is not a limit OCPP can carry exactly"
                ))
            })?;
        folded
            .record(
                by,
                crate::journal::Event::Admitted {
                    station: identity.to_owned(),
                    feeder: feeder.id().to_owned(),
                    limit_kw,
                    delay_seconds,
                    at: now,
                },
            )
            .map_err(|error| refuse(format!("the admission could not be recorded: {error}")))?;
        Ok(Some(profile))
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
        partner: Option<&emob_core::PartyId>,
    ) -> Result<String, Refusal> {
        let (station, target, handle) = self.connected(identity)?;
        let key = (identity.to_owned(), transaction.to_owned());
        // A partner stops its own drivers' sessions; another's is not running
        // as far as it can tell.
        let running = self.with_state(|state| {
            state.inflight.contains_key(&key)
                && partner.is_none_or(|partner| {
                    state
                        .authorized
                        .get(&key)
                        .and_then(|answer| answer.token.as_ref())
                        .is_some_and(|token| &token.issuer == partner)
                })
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

/// Run a station command to its end, whatever becomes of the caller: a request
/// dropped after the station answered would leave its answer unrecorded.
pub(crate) async fn commanded<T: Send + 'static>(
    command: impl Future<Output = Result<T, Refusal>> + Send + 'static,
) -> Result<T, Refusal> {
    tokio::spawn(command).await.unwrap_or_else(|error| {
        Err(Refusal {
            field: "station".to_owned(),
            reason: format!("the command stopped: {error}"),
        })
    })
}

async fn start_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path(identity): Path<String>,
    Json(body): Json<Start>,
) -> Response {
    let by = Actor::partner(&body.partner);
    match commanded(async move { csmsd.remote_start(&by, &identity, &body.uid).await }).await {
        Ok(answered) => Json(answered).into_response(),
        Err(refusal) => refused(&refusal),
    }
}

async fn stop_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path(identity): Path<String>,
    Json(body): Json<Stop>,
) -> Response {
    let by = Actor::partner(&body.partner);
    let stop = async move {
        csmsd
            .remote_stop(&by, &identity, &body.transaction, Some(&body.partner))
            .await
    };
    match commanded(stop).await {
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
    let hold = async move {
        csmsd
            .reserve(&by, &identity, &body.uid, body.minutes, &reason)
            .await
    };
    match commanded(hold).await {
        Ok((number, until)) => (StatusCode::CREATED, Json(Held { number, until })).into_response(),
        Err(refusal) => refused(&refusal),
    }
}

async fn release_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path((identity, number)): Path<(String, u64)>,
) -> Response {
    let release = async move {
        csmsd
            .cancel_reservation(&Actor::Timer, &identity, number)
            .await
    };
    match commanded(release).await {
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
/// token only: the public points it publishes as Locations, and
/// start, stop, hold and release.
pub fn router<J: Journal>(csmsd: Shared<J>, service: emob_service::Token) -> axum::Router {
    let routes = axum::Router::new()
        .route("/v1/csmsd/points", axum::routing::get(points_route::<J>))
        .route(
            "/v1/csmsd/public-points",
            axum::routing::get(crate::read::public_points::<J>),
        )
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
