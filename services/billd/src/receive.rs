//! `POST /v1/deliveries` — a `de.emob.cdr.issued` `CloudEvent` from `csmsd`,
//! or a `de.emob.cdr.received` one from `roamd` for a partner's record.
//!
//! The order is the point: the body is capped before it is read (SR-038), the
//! signature and its freshness are checked before the body is parsed (SR-029,
//! SR-030), the record is journalled, and only then is the sender answered —
//! so a `200` is a promise the journal keeps, and the sender records the
//! delivery as made only after it.
//!
//! A refusal before the journal is counted and never journalled: a forger
//! must not be able to grow the books.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::rejection::QueryRejection;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json};
use emob_core::PartyId;
use emob_service::authority::OperatorAccess;
use emob_service::head::Latest;
use emob_service::journal::Journal;
use emob_service::page::{self, Page, Refused};
use emob_service::webhook;
use emob_service::{Actor, Operators};
use serde::{Deserialize, Serialize};

use crate::Books;

/// The largest delivery a receiver reads.
pub const BODY_LIMIT: usize = 1024 * 1024;

/// How far a delivery's signature may be from this clock.
pub const TOLERANCE: time::Duration = time::Duration::minutes(5);

/// What the delivery says about who pays.
#[derive(Debug, Deserialize)]
pub struct Token {
    /// The provider that issued the token.
    pub issuer: PartyId,
    /// Native contract under which a bound CDR was authorized.
    #[serde(default)]
    pub contract_id: Option<String>,
}

/// The parts of a `de.emob.cdr.issued` event's data `billd` reads.
#[derive(Debug, Deserialize)]
pub struct Body {
    /// The record.
    pub cdr: emob_cdr::Cdr,
    /// Native agreement evidence supplied on the private delivery.
    #[serde(default)]
    pub retail: Option<emob_events::cdr::RetailAuthorization>,
    /// Who pays.
    pub token: Token,
    /// The driver's receipt link, added by `csmsd` at dispatch (spec 003);
    /// it goes onto the invoice line.
    #[serde(default)]
    pub receipt: Option<String>,
}

/// The parts of a `de.emob.cdr.received` event's data `billd` reads.
#[derive(Debug, Deserialize)]
struct Roamed {
    cdr: emob_cdr::Cdr,
    token: Token,
    partner: PartyId,
    #[serde(with = "rust_decimal::serde::str")]
    stated_net: rust_decimal::Decimal,
    #[serde(default, with = "rust_decimal::serde::str_option")]
    stated_gross: Option<rust_decimal::Decimal>,
    currency: emob_core::Currency,
    #[serde(default)]
    signed_values: Vec<crate::SignedValue>,
}

/// A partner CPO's record of this provider's driver's charge, from `roamd`
/// (spec 043): booked once, matched to the agreement at review by the card's
/// contract.
fn roamed<J: Journal>(shared: &Shared<J>, body: &[u8], id: &str) -> Response {
    let event = match emob_events::envelope::open_as::<Roamed>(body, &emob_events::cdr::RECEIVED) {
        Ok(event) if event.source == shared.roamd && event.id == id => event,
        Ok(_) => {
            return refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "unexpected source or event id",
            );
        }
        Err(refusal) => return refuse(StatusCode::UNPROCESSABLE_ENTITY, refusal.to_string()),
    };
    let data = event.data;
    if data.cdr.key.to_string() != id {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the delivery id is not the record's key",
        );
    }
    let Some(emaid) = data
        .token
        .contract_id
        .filter(|_| shared.partners.contains(&data.token.issuer))
    else {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            "a partner record reaches billing only for this provider's own contract",
        );
    };
    let binding = crate::retail::Binding {
        agreement: String::new(),
        reference: String::new(),
        emaid,
    };
    let roamed = crate::Roamed {
        cpo: data.partner,
        stated_net: data.stated_net,
        stated_gross: data.stated_gross,
        currency: data.currency,
    };
    match lock(&shared.books).receive_roamed(
        &Actor::service("roamd"),
        data.cdr,
        data.token.issuer,
        binding,
        roamed,
        data.signed_values,
    ) {
        Ok(fresh) => Json(Receipt { duplicate: !fresh }).into_response(),
        Err(crate::BooksError::ConflictingDelivery) => {
            refuse(StatusCode::CONFLICT, "conflicting delivery")
        }
        Err(error) => refuse(StatusCode::SERVICE_UNAVAILABLE, error.to_string()),
    }
}

/// What the routes share.
pub struct Shared<J: Journal> {
    /// The books.
    pub books: Arc<Mutex<Books<J>>>,
    /// The secret deliveries are signed with.
    pub secret: webhook::Secret,
    /// The accepted issuers, including the standalone retail provider.
    pub partners: Vec<PartyId>,
    /// The `source` of this deployment's `csmsd`, the only issuer of CDRs.
    pub csmsd: String,
    /// The `source` of this deployment's `roamd`, which hands over partner
    /// CPOs' records of this provider's drivers (spec 043).
    pub roamd: String,
    /// Deliveries refused before the journal.
    pub refused: Arc<AtomicU64>,
}

impl<J: Journal> Clone for Shared<J> {
    fn clone(&self) -> Self {
        Self {
            books: Arc::clone(&self.books),
            secret: self.secret.clone(),
            partners: self.partners.clone(),
            csmsd: self.csmsd.clone(),
            roamd: self.roamd.clone(),
            refused: Arc::clone(&self.refused),
        }
    }
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The answer to a delivery.
#[derive(Debug, Serialize)]
pub struct Receipt {
    /// Whether this id had been taken before.
    pub duplicate: bool,
}

fn refuse(status: StatusCode, reason: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "reason": reason.into() }))).into_response()
}

async fn deliveries<J: Journal>(
    State(shared): State<Shared<J>>,
    request: axum::extract::Request,
) -> Response {
    // Capped before it is read (SR-038).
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
    let schema = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()
        .and_then(|event| event["dataschema"].as_str().map(str::to_owned));
    if schema.as_deref() == Some(emob_events::cdr::RECEIVED.dataschema) {
        return roamed(&shared, &body, &id);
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
                "the delivery id {id} is not the record's key {}: the id is the idempotency key, \
                 and one that differs would let a second copy in",
                body.cdr.key
            ),
        );
    }
    if !shared.partners.contains(&body.token.issuer) {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "{} is not a partner in the estate, so there is nobody to invoice this record to",
                body.token.issuer
            ),
        );
    }
    // The signature above is `csmsd`'s, so the receipt is `csmsd`'s fact —
    // never whoever the body says it is about.
    let retail = if let Some(binding) = body.retail {
        let Some(emaid) = body.token.contract_id.filter(|_| binding.is_well_formed()) else {
            return refuse(
                StatusCode::UNPROCESSABLE_ENTITY,
                "invalid native authorization",
            );
        };
        Some(crate::retail::Binding {
            agreement: binding.agreement,
            reference: binding.reference,
            emaid,
        })
    } else {
        body.token.contract_id.map(|emaid| crate::retail::Binding {
            agreement: String::new(),
            reference: String::new(),
            emaid,
        })
    };
    match lock(&shared.books).receive_bound(
        &Actor::service("csmsd"),
        body.cdr,
        body.token.issuer,
        body.receipt,
        retail,
    ) {
        Ok(fresh) => Json(Receipt { duplicate: !fresh }).into_response(),
        Err(crate::BooksError::ConflictingDelivery) => {
            refuse(StatusCode::CONFLICT, "conflicting delivery")
        }
        Err(error) => refuse(StatusCode::SERVICE_UNAVAILABLE, error.to_string()),
    }
}

/// What a caller may ask of the view: nothing else is accepted (SR-089).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
    /// Rows, `1..=200`, default 50.
    pub limit: Option<usize>,
    /// Documents strictly older than this position.
    pub invoices: Option<u64>,
    /// Handovers strictly older than this position.
    pub handovers: Option<u64>,
}

/// The bounded read model (spec 007): counts, and the newest documents still
/// waiting on their recipient.
#[derive(Debug, Serialize)]
pub struct Today {
    /// The rows this answer was cut at.
    pub limit: usize,
    /// Records delivered.
    pub received: u64,
    /// Deliveries refused before the journal since this process started.
    pub refused_deliveries: u64,
    /// Documents their recipient has not accepted, newest first.
    pub invoices: Page<DocumentView>,
    /// Handovers the account system refused, and those waiting for over a
    /// day: for finance; anybody else the total alone.
    pub handovers: Page<crate::handover::Item>,
}

/// One document waiting on its recipient.
#[derive(Debug, Serialize)]
pub struct DocumentView {
    /// Its number.
    pub number: String,
    /// What it totals, gross.
    pub total: String,
    /// Where it has got to with its recipient.
    pub submission: crate::Submission,
}

impl Today {
    /// The bounded view of one set of books.
    ///
    /// Documents grow with closings — partners times months — not with
    /// charges, so the waiting ones are found by walking the documents.
    ///
    /// # Errors
    ///
    /// [`Refused`] for a `limit` outside `1..=200` (SR-088).
    pub fn of<J: Journal>(
        books: &Books<J>,
        refused: u64,
        params: &Params,
    ) -> Result<Self, Refused> {
        let limit = page::limit(params.limit)?;
        let state = books.state();
        let waiting = |document: &&crate::Issued| !document.submission.is_accepted();
        let total = state.documents().filter(waiting).count() as u64;
        let before = params.invoices.unwrap_or(u64::MAX);
        let invoices = Page::newest(
            state
                .documents()
                .enumerate()
                .map(|(position, document)| (position as u64, document))
                .filter(|(position, document)| *position < before && waiting(document))
                .map(|(position, document)| {
                    (
                        position,
                        DocumentView {
                            number: document.invoice.number.clone(),
                            total: document.invoice.payable_total().to_string(),
                            submission: document.submission.clone(),
                        },
                    )
                }),
            total,
            limit,
        );
        let yesterday = time::OffsetDateTime::now_utc() - time::Duration::days(1);
        let older = params.handovers.unwrap_or(u64::MAX);
        let handovers = Page::newest(
            state
                .handovers_needing(yesterday)
                .filter(|(at, _)| *at < older),
            state.handovers_needing(yesterday).count() as u64,
            limit,
        );
        Ok(Self {
            limit,
            received: state.received_count() as u64,
            refused_deliveries: refused,
            invoices,
            handovers,
        })
    }
}

async fn today<J: Journal>(
    State(shared): State<Shared<J>>,
    Extension(access): Extension<OperatorAccess>,
    params: Result<Query<Params>, QueryRejection>,
) -> Response {
    let params = match params {
        Ok(Query(params)) => params,
        Err(rejection) => return Refused::from(rejection).into_response(),
    };
    match Today::of(
        &lock(&shared.books),
        shared.refused.load(Ordering::Relaxed),
        &params,
    ) {
        Ok(mut view) => {
            // Which account, why and what was paid is finance's (SR-431):
            // anybody else reads how many there are.
            if !access.can_finance() {
                view.handovers.items.clear();
                view.handovers.older = None;
            }
            Json(view).into_response()
        }
        Err(refused) => refused.into_response(),
    }
}

/// The receiver, open to signed deliveries, and the view and the signed
/// journal head, behind the operators (SR-103).
pub fn router<J: Journal>(shared: Shared<J>, head: Latest, operators: Operators) -> axum::Router {
    let view = axum::Router::new()
        .route("/v1/billd/today", get(today::<J>))
        .with_state(shared.clone())
        .merge(emob_service::head::router("billd", head));
    delivery_router(shared).merge(emob_service::serve::operator_only(view, operators))
}

/// The signed delivery endpoint alone, also exercised in process during recovery.
pub fn delivery_router<J: Journal>(shared: Shared<J>) -> axum::Router {
    axum::Router::new()
        .route(
            "/v1/deliveries",
            post(deliveries::<J>).layer(DefaultBodyLimit::disable()),
        )
        .with_state(shared)
}
