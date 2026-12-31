//! `POST /v1/deliveries`: the `CloudEvents` `csmsd` emits, routed by `dataschema`. A
//! `de.emob.cdr.issued` is consigned to the partner whose card it was charged with; a
//! `de.emob.session.changed` goes to the card's issuer as an OCPI Session, and a
//! `de.emob.point.changed` to every partner as an EVSE status.
//!
//! A delivery is capped before it is read, checked for signature and freshness before it
//! is parsed, and journalled before it is answered. A record this node already consigned
//! is a duplicate and changes nothing.
//!
//! The document is built here, from the estate's own station location and the signed
//! records as the station sent them.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use emob_core::{ContractId, PartyId};
use emob_roam::ocpi::cdr::Context;
use emob_roam::{RoamingToken, SignedPayload, TokenType};
use emob_service::journal::Journal;
use emob_service::page::{self, Page, Refused};
use emob_service::webhook;
use emob_service::{Actor, Operators};
use serde::{Deserialize, Serialize};

use crate::cpo::SessionError;
use crate::{Delivery, Node};

/// The largest delivery a receiver reads.
pub const BODY_LIMIT: usize = 1024 * 1024;

/// How far a delivery's signature may be from this clock.
pub const TOLERANCE: time::Duration = time::Duration::minutes(5);

/// The token, as `empd` presented it.
#[derive(Debug, Deserialize)]
pub struct Token {
    /// The issuer.
    pub issuer: PartyId,
    /// The uid.
    pub uid: String,
    /// What was presented.
    pub token_type: TokenType,
    /// The contract.
    pub contract_id: ContractId,
}

/// The parts of a `de.emob.cdr.issued` event's data `roamd` reads.
#[derive(Debug, Deserialize)]
pub struct Body {
    /// The record.
    pub cdr: emob_cdr::Cdr,
    /// Who pays.
    pub token: Token,
    /// The signed OCMF records, verbatim.
    pub signed: Vec<String>,
    /// The station that ran it.
    pub station: String,
    /// The point and its place, so a station registered after this daemon started still
    /// has a location.
    #[serde(default)]
    pub point: Option<crate::daemon::Point>,
}

/// What the routes share.
pub struct Shared<J: Journal> {
    /// The node.
    pub node: Arc<Mutex<Node<J>>>,
    /// The secret deliveries are signed with.
    pub secret: webhook::Secret,
    /// Each estate station's OCPI location, by identity.
    pub locations: Arc<BTreeMap<String, ocpi_kit::v2_3_0::cdrs::CdrLocation>>,
    /// The `source` of this deployment's `csmsd`, the only issuer of CDRs.
    pub csmsd: String,
    /// Deliveries refused before the journal.
    pub refused: Arc<AtomicU64>,
    /// The CPO side, which takes sessions and point changes.
    pub cpo: crate::cpo::Cpo<J>,
}

impl<J: Journal> Clone for Shared<J> {
    fn clone(&self) -> Self {
        Self {
            node: Arc::clone(&self.node),
            secret: self.secret.clone(),
            locations: Arc::clone(&self.locations),
            csmsd: self.csmsd.clone(),
            refused: Arc::clone(&self.refused),
            cpo: self.cpo.clone(),
        }
    }
}

/// A live update from `csmsd`: a partner's session, or a point's status.
fn live_update<J: Journal>(
    shared: &Shared<J>,
    body: &[u8],
    id: &str,
    dataschema: &str,
) -> Option<Response> {
    use emob_events::envelope::open_as;
    use emob_events::{point, session};
    let from_csmsd = |source: &str, event_id: &str| source == shared.csmsd && event_id == id;
    if dataschema == session::CHANGED.dataschema {
        let event = match open_as::<session::Changed>(body, &session::CHANGED) {
            Ok(event) if from_csmsd(&event.source, &event.id) => event,
            Ok(_) => {
                return Some(refuse(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "unexpected source or event id",
                ));
            }
            Err(refusal) => {
                return Some(refuse(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    refusal.to_string(),
                ));
            }
        };
        return Some(match shared.cpo.session_changed(&event.data) {
            Ok(()) => Json(serde_json::json!({ "sent": true })).into_response(),
            // `csmsd` keeps what is answered 503 and sends it again.
            Err(SessionError::Node(error)) => {
                refuse(StatusCode::SERVICE_UNAVAILABLE, error.to_string())
            }
            Err(error @ SessionError::Unwritable(_)) => {
                refuse(StatusCode::UNPROCESSABLE_ENTITY, error.to_string())
            }
            Err(error @ (SessionError::NoIssuer(_) | SessionError::Older)) => {
                // Taken and dropped: no retry would change it.
                tracing::info!(%error, "a session was not sent to a partner");
                Json(serde_json::json!({ "sent": false, "reason": error.to_string() }))
                    .into_response()
            }
        });
    }
    if dataschema == point::CHANGED.dataschema {
        let event = match open_as::<point::Changed>(body, &point::CHANGED) {
            Ok(event) if from_csmsd(&event.source, &event.id) => event,
            Ok(_) => {
                return Some(refuse(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "unexpected source or event id",
                ));
            }
            Err(refusal) => {
                return Some(refuse(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    refusal.to_string(),
                ));
            }
        };
        shared.cpo.point_changed(&event.data);
        return Some(Json(serde_json::json!({ "sent": true })).into_response());
    }
    None
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn refuse(status: StatusCode, reason: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "reason": reason.into() }))).into_response()
}

/// The signed records as OCPI carries them: what each is, and the bytes.
#[must_use]
pub fn payloads(signed: &[String]) -> Vec<SignedPayload> {
    let last = signed.len().saturating_sub(1);
    signed
        .iter()
        .enumerate()
        .map(|(index, record)| SignedPayload {
            nature: match index {
                0 => "Start",
                i if i == last => "End",
                _ => "Intermediate",
            }
            .to_owned(),
            plain_data: record.clone(),
            signed_data: record.clone(),
        })
        .collect()
}

async fn deliveries<J: Journal>(
    State(shared): State<Shared<J>>,
    request: axum::extract::Request,
) -> Response {
    // Capped before it is read.
    let (headers, body) = match emob_service::serve::read_bounded(request, BODY_LIMIT).await {
        Ok(read) => read,
        Err(status) => {
            shared.refused.fetch_add(1, Ordering::Relaxed);
            return refuse(status, format!("a delivery is at most {BODY_LIMIT} bytes"));
        }
    };
    let now = time::OffsetDateTime::now_utc();
    let id = match webhook::receive(
        &headers,
        &body,
        std::slice::from_ref(&shared.secret),
        now,
        TOLERANCE,
    ) {
        Ok(id) => id,
        Err(refusal) => {
            shared.refused.fetch_add(1, Ordering::Relaxed);
            tracing::warn!(%refusal, "a delivery was refused before it was read");
            return refuse(StatusCode::UNAUTHORIZED, refusal.to_string());
        }
    };
    let dataschema = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|event| event["dataschema"].as_str().map(str::to_owned))
        .unwrap_or_default();
    if let Some(answered) = live_update(&shared, &body, &id, &dataschema) {
        return answered;
    }
    let body: Body = match emob_service::cloudevent::open_cdr(&body, &id, &shared.csmsd) {
        Ok(Some(data)) => data,
        Ok(None) => {
            tracing::info!(%id, "a test delivery was taken and not booked");
            return (
                StatusCode::ACCEPTED,
                Json(serde_json::json!({ "test": true })),
            )
                .into_response();
        }
        Err(refusal) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, refusal.to_string()),
    };
    if body.cdr.key.to_string() != id {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "the delivery id {id} is not the record's key {}",
                body.cdr.key
            ),
        );
    }
    let held = lock(&shared.node)
        .state()
        .consignment(&body.cdr.key)
        .map(|consignment| consignment.ended_at);
    if let Some(ended_at) = held {
        // A retry is answered as a duplicate; another record under the same key is a
        // conflict, never a silent success.
        if ended_at != body.cdr.ended_at {
            return refuse(StatusCode::CONFLICT, "conflicting delivery");
        }
        return Json(serde_json::json!({ "duplicate": true })).into_response();
    }
    let carried = body
        .point
        .as_ref()
        .and_then(|point| crate::daemon::point_location("point", point).ok());
    let Some(location) = carried.or_else(|| shared.locations.get(&body.station).cloned()) else {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{} is not a station in the estate", body.station),
        );
    };
    // Through the validating constructor: the contract's check digit is
    // verified here because here is where it routes money.
    let token = match RoamingToken::new(
        body.token.issuer,
        body.token.uid,
        body.token.token_type,
        body.token.contract_id,
    ) {
        Ok(token) => token,
        Err(error) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, error.to_string()),
    };
    let context = Context {
        token: &token,
        location,
        signed: payloads(&body.signed),
        public_key: None,
        last_updated: now,
    };
    match lock(&shared.node).consign(&Actor::service("csmsd"), &body.cdr, &token, Some(&context)) {
        Ok(_) => Json(serde_json::json!({ "duplicate": false })).into_response(),
        Err(error @ crate::NodeError::Dispatch(_)) => {
            refuse(StatusCode::UNPROCESSABLE_ENTITY, error.to_string())
        }
        // The node could not take it, which says nothing about the record.
        Err(error) => refuse(StatusCode::SERVICE_UNAVAILABLE, error.to_string()),
    }
}

/// What a caller may ask of the view: nothing else is accepted.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
    /// Rows, `1..=200`, default 50.
    pub limit: Option<usize>,
    /// Consignments strictly older than this position.
    pub consignments: Option<u64>,
    /// Shared uids raised strictly before this position.
    pub collisions: Option<u64>,
}

/// The bounded read model: the partners, and the newest consignments a partner has not
/// accepted.
#[derive(Debug, Serialize)]
pub struct Today {
    /// The rows this answer was cut at.
    pub limit: usize,
    /// The partners and whether each has registered — the estate's list.
    pub partners: Vec<PartnerView>,
    /// Deliveries refused before the journal since this process started.
    pub refused_deliveries: u64,
    /// Consignments no partner has accepted, newest first.
    pub consignments: Page<ConsignmentView>,
    /// Uids two partners hold, newest first.
    pub collisions: Page<CollisionView>,
}

/// One uid two partners hold. The uid itself stays in the journal.
#[derive(Debug, Serialize)]
pub struct CollisionView {
    /// The keyed digest of the uid.
    pub card: String,
    /// The uid's last four characters.
    pub last4: String,
    /// Every partner that holds it.
    pub holders: Vec<String>,
    /// When the second holder appeared.
    #[serde(with = "time::serde::rfc3339")]
    pub since: time::OffsetDateTime,
    /// The last tap, when there was one.
    pub last: Option<crate::cpo::Tap>,
}

/// One partner.
#[derive(Debug, Serialize)]
pub struct PartnerView {
    /// The party.
    pub party: String,
    /// Whether its platform has registered.
    pub registered: bool,
}

/// One consignment nobody has accepted.
#[derive(Debug, Serialize)]
pub struct ConsignmentView {
    /// The record.
    pub key: String,
    /// To whom.
    pub recipient: String,
    /// `pending` or `refused`.
    pub delivery: &'static str,
    /// The refusal's reason, when refused.
    pub reason: Option<String>,
}

impl Today {
    /// The bounded view of one node: a range of the unaccepted index, never a walk over
    /// every record sent.
    ///
    /// # Errors
    ///
    /// [`Refused`] for a `limit` outside `1..=200`.
    pub fn of<J: Journal>(node: &Node<J>, refused: u64, params: &Params) -> Result<Self, Refused> {
        let limit = page::limit(params.limit)?;
        let state = node.state();
        let consignments = Page::newest(
            state
                .unaccepted_before(params.consignments.unwrap_or(u64::MAX))
                .map(|(position, consignment)| {
                    let (delivery, reason) = match &consignment.delivery {
                        Delivery::Refused { reason, .. } => ("refused", Some(reason.clone())),
                        Delivery::Pending | Delivery::Accepted { .. } => ("pending", None),
                    };
                    (
                        position,
                        ConsignmentView {
                            key: consignment.key.to_string(),
                            recipient: consignment.recipient().to_string(),
                            delivery,
                            reason,
                        },
                    )
                }),
            state.unaccepted_count() as u64,
            limit,
        );
        let collisions = Page::newest(
            state
                .cpo()
                .collisions_before(params.collisions.unwrap_or(u64::MAX))
                .map(|(position, collision)| {
                    // Four characters, and never more than half of a short uid.
                    let length = collision.uid.chars().count();
                    let shown = length.saturating_sub(4).max(length.div_ceil(2));
                    (
                        position,
                        CollisionView {
                            card: collision.card.clone(),
                            last4: collision.uid.chars().skip(shown).collect(),
                            holders: collision.holders.iter().map(ToString::to_string).collect(),
                            since: collision.since,
                            last: collision.last.clone(),
                        },
                    )
                }),
            state.cpo().collision_count() as u64,
            limit,
        );
        Ok(Self {
            limit,
            partners: state
                .registry()
                .partners()
                .iter()
                .map(|partner| PartnerView {
                    party: partner.party.to_string(),
                    registered: state.peers().for_party(&partner.party).is_some(),
                })
                .collect(),
            refused_deliveries: refused,
            consignments,
            collisions,
        })
    }
}

async fn today<J: Journal>(
    State(shared): State<Shared<J>>,
    params: Result<Query<Params>, QueryRejection>,
) -> Response {
    let params = match params {
        Ok(Query(params)) => params,
        Err(rejection) => return Refused::from(rejection).into_response(),
    };
    match Today::of(
        &lock(&shared.node),
        shared.refused.load(Ordering::Relaxed),
        &params,
    ) {
        Ok(view) => Json(view).into_response(),
        Err(refused) => refused.into_response(),
    }
}

/// The receiver and the view.
pub fn router<J: Journal>(shared: Shared<J>, operators: Operators) -> axum::Router {
    let view = axum::Router::new()
        .route("/v1/roamd/today", get(today::<J>))
        .with_state(shared.clone());
    axum::Router::new()
        .route(
            "/v1/deliveries",
            post(deliveries::<J>).layer(DefaultBodyLimit::disable()),
        )
        .with_state(shared)
        .merge(emob_service::serve::operator_only(view, operators))
}
