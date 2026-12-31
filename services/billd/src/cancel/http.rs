//! The routes of partner invoices: what finance reads, the preview and the
//! confirmation of a cancellation, and what an agent may prepare.

use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json, Router, routing::get, routing::post};
use emob_service::agent::Call;
use emob_service::journal::Journal;
use emob_service::page::{self, Page};
use emob_service::{Actor, Agents, Clock, Operators};
use serde::{Deserialize, Serialize};

use super::{Correction, Prepared, Preview, Proposal, Refusal, Request, money};
use crate::daemon::Estate;
use crate::invoice_page::Invoices;
use crate::{Books, Issued, Submission};

/// The largest body read: a reason of 500 characters, whatever its bytes.
const BODY_LIMIT: usize = 4 * 1024;

/// The most proposals an agent's list names.
const PROPOSALS: usize = 50;

pub(crate) struct Shared<J: Journal> {
    pub books: Arc<Mutex<Books<J>>>,
    pub invoices: Arc<Invoices>,
    pub estate: Estate,
    pub clock: Clock,
    pub gate: super::agent::Gate,
}

impl<J: Journal> Shared<J> {
    fn books(&self) -> std::sync::MutexGuard<'_, Books<J>> {
        self.books
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn today(&self, books: &Books<J>) -> time::Date {
        books.state().zone().local((self.clock)()).date
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Invalid(_) => StatusCode::BAD_REQUEST,
            Self::Agent(_) => StatusCode::FORBIDDEN,
            Self::Busy => StatusCode::TOO_MANY_REQUESTS,
            Self::NotFound => StatusCode::NOT_FOUND,
            Self::NotBillable(_) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::CONFLICT,
        };
        let body = Json(serde_json::json!({ "code": self.code(), "reason": self.to_string() }));
        (status, body).into_response()
    }
}

fn read<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Refusal> {
    body.map(|Json(body)| body)
        .map_err(|_| Refusal::Invalid("the request is not the JSON this route reads"))
}

/// One document in the list.
#[derive(Debug, Serialize)]
struct Row {
    number: String,
    /// `invoice` or `cancellation`.
    kind: &'static str,
    /// The invoice's partner; on a cancellation its original's.
    partner: String,
    /// `YYYY-MM`.
    period: String,
    issued_on: String,
    due_on: Option<String>,
    /// Signed as money the partner owes.
    total: String,
    currency: String,
    submission: Submission,
    /// The invoice this document cancels.
    cancels: Option<String>,
    /// The cancelled invoice this one stands in place of.
    replaces: Option<String>,
    cancelled_by: Option<String>,
    replaced_by: Option<String>,
    /// Whether a cancellation of it is proposed.
    proposed: bool,
}

impl Row {
    fn of(state: &crate::Billd, document: &Issued) -> Self {
        let invoice = &document.invoice;
        let original = invoice
            .cancels
            .as_ref()
            .and_then(|c| state.issued(&c.number))
            .unwrap_or(document);
        let (partner, period) = original
            .closes()
            .map(|(partner, month)| (partner.to_string(), month.to_owned()))
            .unwrap_or_default();
        let total = invoice.payable_total().amount();
        Self {
            number: invoice.number.clone(),
            kind: if invoice.cancels.is_some() {
                "cancellation"
            } else {
                "invoice"
            },
            partner,
            period,
            issued_on: invoice.issued_on.to_string(),
            due_on: invoice.due_on.map(|day| day.to_string()),
            total: money(
                if invoice.cancels.is_some() {
                    -total
                } else {
                    total
                },
                invoice.currency.minor_unit_digits(),
            ),
            currency: invoice.currency.as_str().to_owned(),
            submission: document.submission.clone(),
            cancels: invoice.cancels.as_ref().map(|c| c.number.clone()),
            replaces: invoice.replaces.as_ref().map(|c| c.number.clone()),
            cancelled_by: document.cancelled_by.clone(),
            replaced_by: document.replaced_by.clone(),
            proposed: state.proposal(&invoice.number).is_some(),
        }
    }
}

/// Where a document stands with the account system that collects it.
#[derive(Debug, Serialize)]
pub(crate) struct Collection {
    /// `due`, `waiting`, `accepted`, `refused` or `superseded`; `no_account`
    /// where the estate names none for the partner; `not_due` where it does not
    /// go there, or not yet.
    pub state: &'static str,
    /// Why it waits or was refused.
    pub reason: Option<String>,
}

/// One document.
#[derive(Debug, Serialize)]
struct View {
    #[serde(flatten)]
    row: Row,
    net: String,
    tax: String,
    sessions: usize,
    /// What the document says beside its lines.
    notes: Vec<String>,
    /// Its page, where the estate states an origin.
    page: Option<String>,
    /// Nothing without an account system.
    collection: Option<Collection>,
    /// Whether it can still be cancelled.
    cancellable: bool,
    proposal: Option<Standing>,
}

/// A standing proposal, without its preview.
#[derive(Debug, Serialize)]
struct Standing {
    proposal: String,
    corrections: Vec<Correction>,
    prepared: Option<Prepared>,
}

impl From<Proposal> for Standing {
    fn from(proposal: Proposal) -> Self {
        Self {
            proposal: proposal.id,
            corrections: proposal.corrections,
            prepared: proposal.prepared,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Params {
    limit: Option<usize>,
    /// Documents older than this position.
    after: Option<u64>,
}

async fn list<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    params: Result<Query<Params>, QueryRejection>,
) -> Response {
    let read = || {
        let Query(params) = params.map_err(page::Refused::from)?;
        Ok::<_, page::Refused>((page::limit(params.limit)?, params.after))
    };
    let (limit, after) = match read() {
        Ok(read) => read,
        Err(refused) => return refused.into_response(),
    };
    let books = shared.books();
    let state = books.state();
    let before = after.unwrap_or(u64::MAX);
    let rows = state
        .documents()
        .enumerate()
        .map(|(position, document)| (position as u64, document))
        .filter(|(position, _)| *position < before)
        .map(|(position, document)| (position, Row::of(state, document)));
    Json(Page::newest(rows, state.documents().len() as u64, limit)).into_response()
}

async fn one<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Path(number): Path<String>,
) -> Result<Json<View>, Refusal> {
    let books = shared.books();
    let state = books.state();
    let document = state.issued(&number).ok_or(Refusal::NotFound)?;
    let invoice = &document.invoice;
    let digits = invoice.currency.minor_unit_digits();
    let signed = |amount: emob_core::Money| {
        let amount = amount.amount();
        let owed = if invoice.cancels.is_some() {
            -amount
        } else {
            amount
        };
        money(owed, digits)
    };
    Ok(Json(View {
        row: Row::of(state, document),
        net: signed(invoice.taxable_total()),
        tax: signed(invoice.tax_total()),
        sessions: invoice.records().len(),
        notes: invoice
            .notes
            .iter()
            .filter(|note| note.cdr.is_none())
            .map(|note| note.text.clone())
            .collect(),
        page: shared.invoices.url(&number),
        collection: books.collection(document),
        cancellable: state.cancellable(&number).is_ok(),
        proposal: state.proposal(&number).map(Standing::from),
    }))
}

/// A preview, and what its confirmation has to carry.
#[derive(Debug, Serialize)]
struct Previewed {
    review: String,
    #[serde(flatten)]
    preview: Preview,
}

async fn preview<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Path(number): Path<String>,
    body: Result<Json<Request>, JsonRejection>,
) -> Result<Json<Previewed>, Refusal> {
    let request = read(body)?.checked()?;
    let books = shared.books();
    let (preview, review) = books.state().preview(
        &shared.estate,
        &actor,
        &number,
        &request,
        shared.today(&books),
    )?;
    Ok(Json(Previewed { review, preview }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    reason: String,
    reissue: bool,
    /// The `review` of the preview.
    review: String,
}

async fn confirm<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Path(number): Path<String>,
    body: Result<Json<Confirm>, JsonRejection>,
) -> Result<Json<super::Done>, Refusal> {
    let Confirm {
        reason,
        reissue,
        review,
    } = read(body)?;
    let request = Request { reason, reissue }.checked()?;
    let mut books = shared.books();
    let today = shared.today(&books);
    let done = books.cancel(&actor, &shared.estate, &number, &request, &review, today)?;
    tracing::info!(
        %number,
        cancellation = %done.cancellation,
        invoice = done.invoice,
        "an invoice was cancelled"
    );
    Ok(Json(done))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Dismiss {
    /// The proposal's id.
    proposal: String,
}

async fn dismiss<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Path(number): Path<String>,
    body: Result<Json<Dismiss>, JsonRejection>,
) -> Result<StatusCode, Refusal> {
    let Dismiss { proposal } = read(body)?;
    shared.books().dismiss(&actor, &number, &proposal)?;
    Ok(StatusCode::NO_CONTENT)
}

/// What an agent prepares.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Propose {
    case: String,
    reason: String,
    reissue: bool,
}

/// A standing proposal with what confirming it would issue.
#[derive(Debug, Serialize)]
struct Proposed {
    number: String,
    state: &'static str,
    #[serde(flatten)]
    standing: Standing,
    preview: Preview,
}

fn proposed<J: Journal>(
    shared: &Shared<J>,
    books: &Books<J>,
    actor: &Actor,
    number: String,
) -> Result<Proposed, Refusal> {
    let state = books.state();
    let proposal = state.proposal(&number).ok_or(Refusal::NotFound)?;
    let request = proposal.prepared.as_ref().map_or_else(
        || Request {
            reason: "berichtigte Ladevorgänge".to_owned(),
            reissue: true,
        },
        |prepared| Request {
            reason: prepared.reason.clone(),
            reissue: prepared.reissue,
        },
    );
    let (preview, _) = state.preview(
        &shared.estate,
        actor,
        &number,
        &request,
        shared.today(books),
    )?;
    Ok(Proposed {
        number,
        state: "open",
        standing: proposal.into(),
        preview,
    })
}

async fn propose<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Path(number): Path<String>,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Result<(StatusCode, Json<Proposed>), Refusal> {
    let once = emob_service::agent::once(&headers).ok_or(Refusal::Invalid(
        "an Idempotency-Key has 1 to 64 printable ASCII characters without spaces",
    ))?;
    let call = Call {
        path: uri.path(),
        once,
        body: &body,
    };
    let at = (shared.clock)();
    let proof = match shared.gate.admit(&actor, &headers, &call, at).await {
        Ok(proof) => proof,
        Err(refused) => {
            if let Refusal::Agent(reason) = refused {
                shared
                    .books()
                    .agent_refused(&actor, &number, reason, &body, at)?;
            }
            return Err(refused);
        }
    };
    let Propose {
        case,
        reason,
        reissue,
    } = read(Json::from_bytes(&body))?;
    if case.is_empty() || case.len() > 128 || !case.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Refusal::Invalid(
            "a case has 1 to 128 printable ASCII characters without spaces",
        ));
    }
    let request = Request { reason, reissue }.checked()?;
    let mut books = shared.books();
    let today = shared.today(&books);
    let prepared = Prepared {
        by: actor.clone(),
        case,
        reason: request.reason,
        reissue: request.reissue,
        at,
    };
    let signed = super::agent::Signed::of(proof, &body);
    let fresh = books.propose(&shared.estate, &number, prepared, signed, today)?;
    let status = if fresh {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    proposed(&shared, &books, &actor, number).map(|body| (status, Json(body)))
}

async fn standing<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Path(number): Path<String>,
) -> Result<Json<Proposed>, Refusal> {
    shared.gate.may_read(&actor)?;
    let books = shared.books();
    proposed(&shared, &books, &actor, number).map(Json)
}

/// One standing proposal, as a list names it.
#[derive(Debug, Serialize)]
pub struct Item {
    /// Its id.
    pub proposal: String,
    /// The invoice.
    pub number: String,
    /// Whose it is.
    pub partner: String,
    /// How many records on it were corrected.
    pub corrections: usize,
    /// The agent that prepared it.
    pub prepared_by: Option<String>,
}

impl Item {
    pub(crate) fn of(document: &Issued, proposal: &Proposal) -> Self {
        Self {
            proposal: proposal.id.clone(),
            number: document.invoice.number.clone(),
            partner: document
                .closes()
                .map(|(partner, _)| partner.to_string())
                .unwrap_or_default(),
            corrections: proposal.corrections.len(),
            prepared_by: proposal.prepared.as_ref().map(|p| p.by.to_string()),
        }
    }
}

#[derive(Serialize)]
struct Items {
    items: Vec<Item>,
}

async fn cancellations<J: Journal>(
    State(shared): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
) -> Result<Json<Items>, Refusal> {
    shared.gate.may_read(&actor)?;
    Ok(Json(Items {
        items: shared
            .books()
            .state()
            .proposals()
            .take(PROPOSALS)
            .map(|(document, proposal)| Item::of(document, &proposal))
            .collect(),
    }))
}

/// Nothing here is kept by a cache: it names partners and money.
async fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

/// Finance reads and previews, a finance writer confirms and dismisses, and a
/// listed agent prepares.
pub(crate) fn router<J: Journal>(
    shared: Shared<J>,
    operators: Operators,
    agents: Agents,
) -> Router {
    let shared = Arc::new(shared);
    let reads = Router::new()
        .route("/v1/billd/invoices", get(list::<J>))
        .route("/v1/billd/invoices/{number}", get(one::<J>))
        .route(
            "/v1/billd/invoices/{number}/cancellation/preview",
            post(preview::<J>),
        )
        .with_state(Arc::clone(&shared));
    let writes = Router::new()
        .route(
            "/v1/billd/invoices/{number}/cancellation/confirm",
            post(confirm::<J>),
        )
        .route(
            "/v1/billd/invoices/{number}/cancellation/dismiss",
            post(dismiss::<J>),
        )
        .with_state(Arc::clone(&shared));
    let agent = Router::new()
        .route(
            "/v1/billd/invoices/{number}/cancellation/proposals",
            get(standing::<J>).post(propose::<J>),
        )
        .route("/v1/billd/cancellations", get(cancellations::<J>))
        .with_state(shared);
    emob_service::serve::finance_only(reads, operators.clone())
        .merge(emob_service::serve::finance_write(writes, operators))
        .merge(emob_service::serve::agent_only(agent, agents))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(axum::middleware::map_response(private))
}
