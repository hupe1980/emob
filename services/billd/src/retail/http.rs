//! Read the private provider's agreement snapshot before taking the books lock.
use std::sync::{Arc, Mutex};

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use axum::{Extension, Json, Router, routing::post};
use emob_core::PartyId;
use emob_service::estate::Billing;
use emob_service::journal::Journal;
use emob_service::{Actor, Clock, Operators};
use serde::Deserialize;

use super::calculation::prepare;
use super::{Closed, Period, Profile, Summary};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    pub account: String,
    pub period: String,
    review: Option<String>,
    revision: Option<u32>,
}

pub(super) struct Shared<J: Journal> {
    books: Arc<Mutex<crate::Books<J>>>,
    pub(super) clock: Clock,
    pub(super) key: Arc<emob_service::vault::DataKey>,
    pub(super) case_url: reqwest::Url,
    client: reqwest::Client,
    url: reqwest::Url,
    pub(super) customer_url: reqwest::Url,
    pub(super) receipt_prefix: Option<String>,
    pub(super) provider: PartyId,
    seller: Option<Billing>,
    /// How energy drivers feed back is taxed; not stated without such a price.
    feed_back_vat: Option<emob_service::estate::FeedBackVat>,
    /// Composes holders; absent without `[account_system]`.
    holders: Option<crate::handover::holder::Holders>,
}

impl<J: Journal> Shared<J> {
    pub(super) fn books(&self) -> std::sync::MutexGuard<'_, crate::Books<J>> {
        self.books
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    async fn profile(&self, account: &str, headers: &HeaderMap) -> Result<Profile, StatusCode> {
        self.provider_json(&self.url, headers, &serde_json::json!({"account":account}))
            .await
    }

    pub(super) async fn provider_json<T: serde::de::DeserializeOwned>(
        &self,
        url: &reqwest::Url,
        headers: &HeaderMap,
        body: &serde_json::Value,
    ) -> Result<T, StatusCode> {
        let bearer = headers
            .get(header::AUTHORIZATION)
            .filter(|v| v.to_str().is_ok_and(|v| v.starts_with("Bearer ")))
            .ok_or(StatusCode::UNAUTHORIZED)?;
        let mut response = self
            .client
            .post(url.clone())
            .header(header::AUTHORIZATION, bearer)
            .json(body)
            .send()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        match response.status() {
            StatusCode::OK => {}
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                return Err(StatusCode::UNAUTHORIZED);
            }
            StatusCode::NOT_FOUND => return Err(StatusCode::NOT_FOUND),
            _ => return Err(StatusCode::SERVICE_UNAVAILABLE),
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
        {
            if bytes.len().saturating_add(chunk.len()) > 4 * 1024 * 1024 {
                return Err(StatusCode::SERVICE_UNAVAILABLE);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }
    fn validate(req: &Request) -> Result<Period, StatusCode> {
        if !emob_service::estate::valid_account_id(&req.account) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Period::parse(&req.period).ok_or(StatusCode::BAD_REQUEST)
    }
}

fn confirmed_close<J: Journal>(
    owner: &Shared<J>,
    actor: &Actor,
    input: &Request,
) -> Result<Option<Summary>, StatusCode> {
    let token = input
        .review
        .as_ref()
        .filter(|t| t.len() == 64)
        .ok_or(StatusCode::BAD_REQUEST)?;
    // Lost replies remain recoverable while the provider is unavailable.
    Ok(owner
        .books()
        .state()
        .retail
        .month(&owner.provider, &input.account, &input.period, None)
        .filter(|month| &month.confirmed_by == actor && month.confirmation == *token)
        .map(|month| month.summary.clone()))
}

/// What a close makes due: the holder first, where the one that stands is no
/// longer who the holder is, then the month. The account system bills nobody
/// it does not know.
fn due(
    holders: &crate::handover::holder::Holders,
    ledger: &super::Ledger,
    input: &Request,
    new: &[super::SectionKey],
    revision: u32,
    (at, today): (time::OffsetDateTime, time::Date),
) -> Vec<crate::handover::Due> {
    let contracts: Vec<String> = ledger
        .sections(&input.account)
        .iter()
        .map(|(agreement, _)| agreement.clone())
        .chain(new.iter().map(|section| section.agreement.clone()))
        .collect();
    let mut due: Vec<_> = holders
        .due(&ledger.handovers, &input.account, &contracts, today, at)
        .into_iter()
        .collect();
    due.push(crate::handover::Due {
        reference: emob_billing::handover::reference(&input.account, &input.period, revision),
        account: input.account.clone(),
        kind: crate::handover::Kind::Month,
        period: Some(input.period.clone()),
        revision: Some(revision),
        valid_from: None,
        holder_digest: None,
        receivable: None,
        at,
    });
    due
}

async fn evaluate<J: Journal>(
    owner: &Shared<J>,
    actor: &Actor,
    headers: &HeaderMap,
    input: &Request,
    close: bool,
) -> Result<Json<Summary>, StatusCode> {
    let period = Shared::<J>::validate(input)?;
    if input.revision.is_some() || (!close && input.review.is_some()) {
        return Err(StatusCode::BAD_REQUEST);
    }
    if close && let Some(closed) = confirmed_close(owner, actor, input)? {
        return Ok(Json(closed));
    }
    let ends = period.bounds(owner.books().state().zone()).1;
    if ends > (owner.clock)() {
        return Err(StatusCode::CONFLICT);
    }
    // A month is closed for the account system to bill: without one, nothing closes.
    let (Some(seller), Some(holders)) = (owner.seller.as_ref(), owner.holders.as_ref()) else {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    };
    let profile = owner.profile(&input.account, headers).await?;
    if profile.account.id != input.account {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let mut books = owner.books();
    if books.is_halted() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let ledger = &books.state().retail;
    let previous = ledger.month(&owner.provider, &input.account, &input.period, None);
    let mut candidate = prepare(
        books.state(),
        &owner.provider,
        seller,
        input,
        period,
        &profile,
        owner.feed_back_vat,
    );
    // Two confirmations of one close: the second is answered with the first.
    if let Some(prior) = previous
        && close
        && &prior.confirmed_by == actor
        && input.review.as_ref() == Some(&prior.confirmation)
    {
        return Ok(Json(prior.summary.clone()));
    }
    if let Some(prior) = previous
        && candidate.content == prior.content
    {
        return if close {
            Err(StatusCode::CONFLICT)
        } else {
            Ok(Json(prior.summary.clone()))
        };
    }
    let revision = ledger.revision(&input.account, &input.period) + 1;
    candidate.stamp(revision);
    if let Some(prior) = previous {
        ledger.carry(prior, &mut candidate.summary);
    }
    let ready = candidate.summary.state == "ready";
    let confirmation = candidate.confirmation(actor, revision);
    if !close {
        if ready {
            candidate.summary.review = Some(confirmation);
        }
        return Ok(Json(candidate.summary));
    }
    if !ready || input.review.as_ref() != Some(&confirmation) {
        return Err(StatusCode::CONFLICT);
    }
    let at = (owner.clock)();
    let today = books.state().zone().local(at).date;
    let due = due(
        holders,
        ledger,
        input,
        &candidate.sections,
        revision,
        (at, today),
    );
    "closed".clone_into(&mut candidate.summary.state);
    let summary = candidate.summary.clone();
    let month = Closed {
        provider: owner.provider.clone(),
        revision,
        summary: candidate.summary,
        content: candidate.content,
        confirmation,
        confirmed_by: actor.clone(),
        at,
    };
    books
        .close_month(actor, month, candidate.sections, due)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    Ok(Json(summary))
}

async fn review<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Result<Json<Summary>, StatusCode> {
    evaluate(&owner, &actor, &headers, &req, false).await
}
async fn close<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Json(req): Json<Request>,
) -> Result<Json<Summary>, StatusCode> {
    evaluate(&owner, &actor, &headers, &req, true).await
}

/// A closed month by account, period and revision; the close that stands without one.
async fn lookup<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Json(input): Json<Request>,
) -> Result<Json<Summary>, StatusCode> {
    Shared::<J>::validate(&input)?;
    if input.review.is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let books = owner.books();
    books
        .state()
        .retail
        .month(
            &owner.provider,
            &input.account,
            &input.period,
            input.revision,
        )
        .map(|month| Json(month.summary.clone()))
        .ok_or(StatusCode::NOT_FOUND)
}

async fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        "private, no-store".parse().expect("static header"),
    );
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        "no-referrer".parse().expect("static header"),
    );
    response
}

pub(crate) fn router<J: Journal>(
    books: Arc<Mutex<crate::Books<J>>>,
    estate: &crate::daemon::Estate,
    clock: Clock,
    operators: Operators,
    key: Arc<emob_service::vault::DataKey>,
) -> anyhow::Result<Router> {
    let mut url = reqwest::Url::parse(&estate.services.empd)?;
    anyhow::ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none()
            && url.query().is_none(),
        "invalid provider service URL"
    );
    let mut case_url = url.clone();
    case_url
        .path_segments_mut()
        .map_err(|()| anyhow::anyhow!("invalid provider service URL"))?
        .pop_if_empty()
        .extend(["v1", "empd", "contracts", "withdrawal", "lookup"]);
    let mut customer_url = url.clone();
    customer_url
        .path_segments_mut()
        .map_err(|()| anyhow::anyhow!("invalid provider service URL"))?
        .pop_if_empty()
        .extend(["v1", "empd", "customer", "me"]);
    let receipt_prefix = estate
        .receipts
        .as_ref()
        .map(|r| {
            emob_service::estate::validate_public_origin(&r.public_url)?;
            Ok::<_, anyhow::Error>(format!("{}/r/", r.public_url.trim_end_matches('/')))
        })
        .transpose()?;
    url.path_segments_mut()
        .map_err(|()| anyhow::anyhow!("invalid provider service URL"))?
        .pop_if_empty()
        .extend(["v1", "empd", "contracts", "billing-agreements"]);
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    let shared = Arc::new(Shared {
        books,
        clock,
        client,
        url,
        customer_url,
        case_url,
        receipt_prefix,
        provider: estate.parties.provider.clone(),
        seller: estate.billing.retail_seller.clone(),
        feed_back_vat: estate.billing.feed_back_vat,
        holders: estate.account_system.as_ref().map(|_| {
            crate::handover::holder::Holders::new(estate.retail_accounts.clone(), Arc::clone(&key))
        }),
        key,
    });
    let adjustments = super::adjustment::routes(Arc::clone(&shared), operators.clone());
    let withdrawals = super::withdrawal::routes(Arc::clone(&shared), operators.clone());
    let customers = super::customer::routes(Arc::clone(&shared));
    let reads = Router::new()
        .route("/v1/billd/retail/review", post(review::<J>))
        .route("/v1/billd/retail/lookup", post(lookup::<J>))
        .with_state(Arc::clone(&shared));
    let writes = Router::new()
        .route("/v1/billd/retail/close", post(close::<J>))
        .with_state(shared);
    Ok(emob_service::serve::operator_only(reads, operators.clone())
        .merge(emob_service::serve::operator_write(writes, operators))
        .merge(adjustments)
        .merge(customers)
        .merge(withdrawals)
        .layer(DefaultBodyLimit::max(2048))
        .layer(axum::middleware::map_response(private)))
}
