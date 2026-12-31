//! Agreement-scoped evidence and the separately reviewed credit of a
//! handed-over line after an approved withdrawal.
use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
};
use emob_billing::handover;
use emob_core::{Currency, PartyId};
use emob_service::{Actor, Operators, authority::OperatorAccess, journal::Journal};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::adjustment::{Choice, Decision, Withdrawal, decide};
use super::{Ledger, http::Shared, money};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    agreement: String,
    account: String,
    period: String,
    #[serde(default)]
    page: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    agreement: String,
    #[serde(flatten)]
    choice: Choice,
    review: Option<String>,
}

fn handle(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Serialize)]
struct Row {
    line: String,
    source: String,
    kind: String,
    gross: String,
    left: String,
    /// The withdrawal's credit on this line, once confirmed.
    credit: Option<String>,
}

#[derive(Serialize)]
struct Evidence {
    account: String,
    period: String,
    revision: u32,
    agreement: String,
    currency: Currency,
    lines: Vec<Row>,
    next_page: Option<u32>,
}

type Result<T> = std::result::Result<T, StatusCode>;

impl Selection {
    fn evidence(&self, ledger: &Ledger, issuer: &PartyId) -> Result<Evidence> {
        if !handle(&self.agreement) || !emob_service::estate::valid_account_id(&self.account) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let month = ledger
            .month(issuer, &self.account, &self.period, None)
            .ok_or(StatusCode::NOT_FOUND)?;
        let contract = handover::contract(&self.agreement);
        let mut selected = month
            .summary
            .lines
            .iter()
            .zip(ledger.standing(month))
            // Energy fed back is a credit already.
            .filter(|(_, (line, _))| line.contract == contract && line.gross >= Decimal::ZERO)
            .peekable();
        if selected.peek().is_none() {
            return Err(StatusCode::NOT_FOUND);
        }
        let mut selected = selected.skip((self.page as usize).saturating_mul(50));
        let lines = selected
            .by_ref()
            .take(50)
            .map(|(shown, (line, left))| Row {
                credit: ledger
                    .credits
                    .of_withdrawal(&line.reference, &self.agreement)
                    .map(|credit| credit.reference.clone()),
                line: line.reference,
                source: shown.source.clone(),
                kind: shown.kind.clone(),
                gross: money(line.gross),
                left: money(left),
            })
            .collect();
        let next_page = selected.next().and_then(|_| self.page.checked_add(1));
        Ok(Evidence {
            account: self.account.clone(),
            period: self.period.clone(),
            revision: month.revision,
            agreement: self.agreement.clone(),
            currency: Currency::EUR,
            lines,
            next_page,
        })
    }
}

#[derive(Deserialize)]
struct Case {
    agreement: String,
    account: String,
    stage: String,
    decision: Option<Approved>,
}

#[derive(Deserialize)]
struct Approved {
    billing: String,
    operation: String,
}

impl<J: Journal> Shared<J> {
    /// The approved withdrawal of `agreement` on `account`, from its owner.
    async fn approval(
        &self,
        agreement: &str,
        account: &str,
        headers: &HeaderMap,
    ) -> Result<Withdrawal> {
        let case: Case = self
            .provider_json(
                &self.case_url,
                headers,
                &serde_json::json!({"agreement":agreement}),
            )
            .await?;
        let decision = case
            .decision
            .filter(|d| {
                case.stage == "approved"
                    && case.agreement == agreement
                    && case.account == account
                    && d.billing == "review_required"
                    && handle(&d.operation)
            })
            .ok_or(StatusCode::CONFLICT)?;
        Ok(Withdrawal {
            agreement: agreement.to_owned(),
            operation: decision.operation,
        })
    }
}

async fn evidence<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Json(req): Json<Selection>,
) -> Result<Json<Evidence>> {
    let books = owner.books();
    if books.is_halted() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    req.evidence(&books.state().retail, &owner.provider)
        .map(Json)
}

async fn evaluate<J: Journal>(
    owner: &Shared<J>,
    req: Command,
    headers: HeaderMap,
    actor: Actor,
    access: OperatorAccess,
    confirm: bool,
) -> Result<Json<Decision>> {
    if !access.can_finance() {
        return Err(StatusCode::FORBIDDEN);
    }
    if !handle(&req.agreement) || confirm != req.review.as_deref().is_some_and(handle) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let approval = owner
        .approval(&req.agreement, &req.choice.account, &headers)
        .await?;
    decide(
        owner,
        &actor,
        req.choice,
        req.review.as_deref(),
        "billd/withdrawal-credit/v2",
        None,
        Some(approval),
    )
    .map(Json)
}

async fn review<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Extension(access): Extension<OperatorAccess>,
    headers: HeaderMap,
    Json(req): Json<Command>,
) -> Result<Json<Decision>> {
    evaluate(&owner, req, headers, actor, access, false).await
}
async fn confirm<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Extension(access): Extension<OperatorAccess>,
    headers: HeaderMap,
    Json(req): Json<Command>,
) -> Result<Json<Decision>> {
    evaluate(&owner, req, headers, actor, access, true).await
}

pub(super) fn routes<J: Journal>(owner: Arc<Shared<J>>, operators: Operators) -> Router {
    let routes = Router::new()
        .route("/v1/billd/withdrawal/evidence", post(evidence::<J>))
        .route("/v1/billd/withdrawal/review", post(review::<J>))
        .route("/v1/billd/withdrawal/confirm", post(confirm::<J>))
        .with_state(owner);
    emob_service::serve::operator_write(routes, operators)
}
