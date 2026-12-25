//! What finance reads of the handovers, and the one thing a clerk does to
//! one: send a refused handover again.

use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json, Router, routing::get, routing::post};
use emob_service::journal::Journal;
use emob_service::{Actor, Operators};
use serde::{Deserialize, Serialize};

use super::{Handover, Kind, State as Stage, System, lock};
use crate::{Books, Event};

const PAGE: usize = 50;

struct Shared<J: Journal> {
    books: Arc<Mutex<Books<J>>>,
    system: Arc<System>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    state: Option<Stage>,
    /// Handovers older than this position.
    after: Option<u64>,
}

/// One handover, as finance reads it. It names no person.
#[derive(Debug, Serialize)]
pub struct Item {
    /// Its identity at the account system.
    pub reference: String,
    /// The contract account.
    pub account: String,
    /// `holder`, `month` or `credit`.
    pub kind: Kind,
    /// `YYYY-MM`, for a month and a credit.
    pub period: Option<String>,
    /// Where it stands.
    pub state: Stage,
    /// The last HTTP status.
    pub status: Option<u16>,
    /// Why it waits or was refused.
    pub reason: Option<String>,
    /// When it last changed.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// On a month: what the payment outcomes say was paid for its lines.
    pub settled: Option<String>,
}

impl Item {
    pub(crate) fn of(handover: &Handover, queue: &super::Queue) -> Self {
        let due = &handover.due;
        Self {
            reference: due.reference.clone(),
            account: due.account.clone(),
            kind: due.kind,
            period: due.period.clone(),
            state: handover.state,
            status: handover.status,
            reason: handover.reason.clone(),
            at: handover.at,
            settled: due
                .period
                .as_ref()
                .filter(|_| due.kind == Kind::Month)
                .map(|period| format!("{:.2}", queue.settled(&due.account, period))),
        }
    }
}

#[derive(Serialize)]
struct List {
    items: Vec<Item>,
    /// The `after` of the next, older page.
    next: Option<u64>,
}

async fn list<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Query(params): Query<Params>,
) -> Json<List> {
    let books = lock(&shared.books);
    let queue = &books.state().retail.handovers;
    let before = params.after.unwrap_or(u64::MAX);
    let mut rows = queue
        .all()
        .rev()
        .filter(|(at, h)| *at < before && params.state.is_none_or(|state| h.state == state));
    let page: Vec<_> = rows.by_ref().take(PAGE).collect();
    let next = rows.next().and(page.last().map(|(at, _)| *at));
    Json(List {
        items: page.iter().map(|(_, h)| Item::of(h, queue)).collect(),
        next,
    })
}

async fn resend<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Path(reference): Path<String>,
) -> StatusCode {
    let mut books = lock(&shared.books);
    if books.is_halted() {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    let state = books.state();
    let Some(handover) = state.retail.handovers.get(&reference) else {
        return StatusCode::NOT_FOUND;
    };
    if handover.state != Stage::Refused {
        return StatusCode::CONFLICT;
    }
    // What can no longer be composed is not sent again: an erased payer stays erased.
    if !shared.system.sendable(state, handover) {
        return StatusCode::UNPROCESSABLE_ENTITY;
    }
    match books.retail(
        &actor,
        Event::HandoverResent {
            reference: reference.clone(),
        },
        &reference,
    ) {
        Ok(()) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

/// `GET /v1/billd/handovers` for finance, `POST …/{reference}/resend` for a finance writer.
pub(crate) fn router<J: Journal>(
    books: &Arc<Mutex<Books<J>>>,
    system: Option<&Arc<System>>,
    operators: Operators,
) -> Router {
    let Some(system) = system else {
        return Router::new();
    };
    let shared = Arc::new(Shared {
        books: Arc::clone(books),
        system: Arc::clone(system),
    });
    let reads = Router::new()
        .route("/v1/billd/handovers", get(list::<J>))
        .with_state(Arc::clone(&shared));
    // A reference holds slashes: a caller encodes them.
    let writes = Router::new()
        .route("/v1/billd/handovers/{reference}/resend", post(resend::<J>))
        .with_state(shared);
    emob_service::serve::finance_only(reads, operators.clone())
        .merge(emob_service::serve::finance_write(writes, operators))
}
