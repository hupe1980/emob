//! `POST /webhook`: the events that wake the agents, signed as Standard Webhooks.
//!
//! An event is checked, recorded where it opens a piece of work, and answered;
//! the work happens after. One that comes twice opens nothing twice, and one no
//! agent subscribes to is taken and counted.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use emob_events::{envelope, point, session};
use emob_service::webhook::{self, Secret};

use crate::worker::Agentd;

/// The largest event read.
const BODY_LIMIT: usize = 64 * 1024;

/// How far a sender's clock may be from this one.
const TOLERANCE: time::Duration = time::Duration::minutes(5);

struct Door {
    agentd: Arc<Agentd>,
    secret: Secret,
    /// The one sender: `csmsd` of this deployment.
    csmsd: String,
}

/// The route, for events `csmsd` signs with `secret` and sends as `csmsd`.
pub fn router(agentd: Arc<Agentd>, secret: Secret, csmsd: String) -> axum::Router {
    axum::Router::new()
        .route("/webhook", post(take))
        .with_state(Arc::new(Door {
            agentd,
            secret,
            csmsd,
        }))
}

fn refuse(status: StatusCode, reason: impl Into<String>) -> Response {
    let reason: String = reason.into();
    tracing::warn!(%status, %reason, "an event was refused");
    (status, Json(serde_json::json!({ "reason": reason }))).into_response()
}

async fn take(State(door): State<Arc<Door>>, request: axum::extract::Request) -> Response {
    #[derive(serde::Deserialize)]
    struct Typed {
        #[serde(rename = "type")]
        kind: String,
    }
    let (headers, body) = match emob_service::serve::read_bounded(request, BODY_LIMIT).await {
        Ok(read) => read,
        Err(status) => return refuse(status, format!("an event is at most {BODY_LIMIT} bytes")),
    };
    let id = match webhook::receive(
        &headers,
        &body,
        std::slice::from_ref(&door.secret),
        // The system clock: a signature's age is not a demo's to judge.
        emob_service::system_clock()(),
        TOLERANCE,
    ) {
        Ok(id) => id,
        Err(refusal) => return refuse(StatusCode::UNAUTHORIZED, refusal.to_string()),
    };
    let Ok(Typed { kind }) = serde_json::from_slice(&body) else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "the body is no event");
    };
    // Read as what it says it is, whether or not an agent takes it.
    let read = if kind == point::CHANGED.kind {
        envelope::open_as::<point::Changed>(&body, &point::CHANGED)
            .map(|event| (event.id, event.source, Some(event.data)))
    } else if kind == session::REFUSED.kind {
        envelope::open_as::<session::Refused>(&body, &session::REFUSED)
            .map(|event| (event.id, event.source, None))
    } else {
        envelope::open::<serde_json::Value>(
            &body,
            emob_events::find(&kind).map_or("", |entry| entry.dataschema),
        )
        .map(|event| (event.id, event.source, None))
    };
    let (event, source, point) = match read {
        Ok(read) => read,
        Err(refusal) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, refusal.to_string()),
    };
    if event != id {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the delivery's id is not the event's",
        );
    }
    if source != door.csmsd {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("{source} is not this estate's csmsd"),
        );
    }
    match door.agentd.told(&id, &kind, point.as_ref()).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(error) => {
            tracing::error!(%error, "an event could not be recorded");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}
