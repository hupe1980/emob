//! A finance writer credits one handed-over line. The credit is a negative
//! line that names its original; nothing handed over is ever edited.
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{Extension, Json, Router, extract::State, http::StatusCode, routing::post};
use emob_billing::handover::{self, HandoverError};
use emob_core::Currency;
use emob_service::{Actor, Operators, journal::Journal};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::{Ledger, http::Shared, money};

type Result<T> = std::result::Result<T, StatusCode>;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    BillingError,
    ServiceDispute,
    Goodwill,
}

/// The approved withdrawal a credit follows.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Withdrawal {
    pub agreement: String,
    pub operation: String,
}

/// Which line, and how much of it: the same for every credit.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Choice {
    pub account: String,
    pub period: String,
    /// The handed-over line's reference.
    pub line: String,
    /// Gross, to the cent.
    pub amount: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    #[serde(flatten)]
    choice: Choice,
    reason: Reason,
    review: Option<String>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Stage {
    Ready,
    Credited,
}

/// What a review or a confirmation answers.
#[derive(Clone, Debug, Serialize)]
pub(super) struct Decision {
    #[serde(flatten)]
    choice: Choice,
    currency: Currency,
    /// What stands on the line after this credit.
    left: String,
    pub(super) state: Stage,
    pub(super) review: String,
    /// The credit line's reference, once confirmed.
    credit: Option<String>,
}

/// A confirmed credit: a negative line on one handed-over line.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Credit {
    actor: Actor,
    #[serde(flatten)]
    choice: Choice,
    pub(crate) revision: u32,
    /// The credit line's own reference.
    pub(crate) reference: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    withdrawal: Option<Withdrawal>,
    review: String,
    /// The `time` of the event handed over for it.
    #[serde(with = "time::serde::rfc3339")]
    pub(crate) at: time::OffsetDateTime,
}

impl Credit {
    /// The account whose line it credits.
    pub(crate) fn account(&self) -> &str {
        &self.choice.account
    }

    pub(crate) fn period(&self) -> &str {
        &self.choice.period
    }

    /// The handed-over line it takes from.
    pub(crate) fn line(&self) -> &str {
        &self.choice.line
    }

    /// The token it was confirmed under: the credit line's key.
    pub(crate) fn review(&self) -> &str {
        &self.review
    }

    pub(crate) const fn is_withdrawal(&self) -> bool {
        self.withdrawal.is_some()
    }

    pub(crate) fn amount(&self) -> Decimal {
        self.choice.amount.parse().unwrap_or_default()
    }

    fn decision(&self, left: Decimal) -> Decision {
        Decision {
            choice: self.choice.clone(),
            currency: Currency::EUR,
            left: money(left),
            state: Stage::Credited,
            review: self.review.clone(),
            credit: Some(self.reference.clone()),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Credits {
    /// What was credited on each handed-over line.
    lines: BTreeMap<String, Decimal>,
    /// A re-closed month's line, and the one whose credits it carries.
    carried: BTreeMap<String, String>,
    reviews: BTreeMap<String, Credit>,
    /// By the handover that sends it.
    handovers: BTreeMap<String, String>,
}

impl Credits {
    pub(super) fn credited(&self, line: &str) -> Decimal {
        self.lines.get(line).copied().unwrap_or_default()
    }

    pub(super) fn carry(&mut self, line: &str, from: &super::Carried) {
        let amount: Decimal = from.amount.parse().unwrap_or_default();
        *self.lines.entry(line.to_owned()).or_default() += amount;
        self.carried.insert(line.to_owned(), from.line.clone());
    }

    /// What the credit line `reference` takes back, if it is one.
    pub(super) fn amount(&self, reference: &str) -> Option<Decimal> {
        self.reviews
            .values()
            .find(|c| c.reference == reference)
            .map(Credit::amount)
    }

    /// The approved withdrawal's credit on `line`, or on the line of an
    /// earlier close whose credits it carries.
    pub(super) fn of_withdrawal(&self, line: &str, agreement: &str) -> Option<&Credit> {
        let earlier: Vec<&str> = std::iter::successors(Some(line), |line| {
            self.carried.get(*line).map(String::as_str)
        })
        .collect();
        self.reviews.values().find(|credit| {
            earlier.contains(&credit.line())
                && credit
                    .withdrawal
                    .as_ref()
                    .is_some_and(|w| w.agreement == agreement)
        })
    }
}

impl Ledger {
    pub(crate) fn apply_credit(&mut self, credit: Credit, handover: &str) {
        *self
            .credits
            .lines
            .entry(credit.line().to_owned())
            .or_default() += credit.amount();
        self.credits
            .handovers
            .insert(handover.to_owned(), credit.review.clone());
        self.credits.reviews.insert(credit.review.clone(), credit);
    }

    /// The credit a handover sends; nothing once it was erased.
    pub(crate) fn credit(&self, handover: &str) -> Option<&Credit> {
        self.credits
            .reviews
            .get(self.credits.handovers.get(handover)?)
    }
}

/// The handover reference of a credit line: `credit/<account>/<period>/<16 hex>`.
fn handover_reference(line: &handover::Line) -> String {
    let tag = line.reference.rsplit('/').next().unwrap_or_default();
    format!("credit/{}/{}/{tag}", line.account, line.period)
}

/// The handover a credit makes due.
fn handover_of(
    line: &handover::Line,
    revision: u32,
    at: time::OffsetDateTime,
) -> crate::handover::Due {
    crate::handover::Due {
        reference: handover_reference(line),
        account: line.account.clone(),
        kind: crate::handover::Kind::Credit,
        period: Some(line.period.clone()),
        revision: Some(revision),
        valid_from: None,
        holder_digest: None,
        receivable: None,
        at,
    }
}

/// Review or confirm one credit. `purpose` separates the tokens of a finance
/// credit from those of a withdrawal.
pub(super) fn decide<J: Journal>(
    owner: &Shared<J>,
    actor: &Actor,
    choice: Choice,
    review: Option<&str>,
    purpose: &'static str,
    reason: Option<Reason>,
    withdrawal: Option<Withdrawal>,
) -> Result<Decision> {
    if !emob_service::estate::valid_account_id(&choice.account)
        || choice.line.is_empty()
        || choice.line.len() > 128
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let amount: Decimal = choice.amount.parse().map_err(|_| StatusCode::BAD_REQUEST)?;
    let mut books = owner.books();
    if books.is_halted() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let ledger = &books.state().retail;
    if let Some(credit) = review.and_then(|r| ledger.credits.reviews.get(r)) {
        // A lost answer is asked for again, by the same person for the same credit.
        if &credit.actor != actor || credit.choice != choice {
            return Err(StatusCode::CONFLICT);
        }
        let left = ledger
            .line(
                &owner.provider,
                &choice.account,
                &choice.period,
                &choice.line,
            )
            .map_or(Decimal::ZERO, |(_, line)| {
                line.gross - ledger.credits.credited(&line.reference)
            });
        return Ok(credit.decision(left));
    }
    let (month, line) = ledger
        .line(
            &owner.provider,
            &choice.account,
            &choice.period,
            &choice.line,
        )
        .ok_or(StatusCode::NOT_FOUND)?;
    if withdrawal
        .as_ref()
        .is_some_and(|w| line.contract != handover::contract(&w.agreement))
    {
        return Err(StatusCode::NOT_FOUND);
    }
    let credited = ledger.credits.credited(&line.reference);
    let left = line.gross - credited;
    let snapshot = serde_json::to_vec(&(
        actor,
        &month.provider,
        &month.content,
        &choice,
        credited,
        &reason,
        &withdrawal,
    ))
    .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let token = owner.key.digest(purpose, &snapshot).hex().to_owned();
    // A credit past what is left never reaches the account system.
    let negative = handover::credit(&line, amount, left, &token).map_err(|error| match error {
        HandoverError::NotAnAmount { .. } => StatusCode::BAD_REQUEST,
        _ => StatusCode::CONFLICT,
    })?;
    let mut decision = Decision {
        choice: choice.clone(),
        currency: Currency::EUR,
        left: money(left - amount),
        state: Stage::Ready,
        review: token.clone(),
        credit: None,
    };
    let Some(offered) = review else {
        return Ok(decision);
    };
    if offered != token {
        return Err(StatusCode::CONFLICT);
    }
    let at = (owner.clock)();
    let due = handover_of(&negative, month.revision, at);
    let credit = Credit {
        actor: actor.clone(),
        choice,
        revision: month.revision,
        reference: negative.reference.clone(),
        reason,
        withdrawal,
        review: token,
        at,
    };
    books
        .credit(actor, credit, due)
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    decision.state = Stage::Credited;
    decision.credit = Some(negative.reference);
    Ok(decision)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    account: String,
    period: String,
    #[serde(default)]
    page: u32,
}

#[derive(Serialize)]
struct Selectable {
    line: String,
    agreement: String,
    source: String,
    kind: String,
    description: String,
    gross: String,
    left: String,
}

#[derive(Serialize)]
struct Scope {
    account: String,
    period: String,
    revision: u32,
    currency: Currency,
    lines: Vec<Selectable>,
    next_page: Option<u32>,
}

async fn lookup<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Json(req): Json<Lookup>,
) -> Result<Json<Scope>> {
    if !emob_service::estate::valid_account_id(&req.account) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let books = owner.books();
    if books.is_halted() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let ledger = &books.state().retail;
    let month = ledger
        .month(&owner.provider, &req.account, &req.period, None)
        .ok_or(StatusCode::NOT_FOUND)?;
    let mut rows = month
        .summary
        .lines
        .iter()
        .zip(ledger.standing(month))
        // Energy fed back is a credit already: there is nothing to take off it.
        .filter(|(_, (line, _))| line.gross >= Decimal::ZERO)
        .skip((req.page as usize).saturating_mul(50));
    let lines = rows
        .by_ref()
        .take(50)
        .map(|(shown, (line, left))| Selectable {
            line: line.reference,
            agreement: shown.agreement.clone(),
            source: shown.source.clone(),
            kind: shown.kind.clone(),
            description: shown.description.clone(),
            gross: money(line.gross),
            left: money(left),
        })
        .collect();
    let next_page = rows.next().and_then(|_| req.page.checked_add(1));
    Ok(Json(Scope {
        account: req.account,
        period: req.period,
        revision: month.revision,
        currency: Currency::EUR,
        lines,
        next_page,
    }))
}

async fn review<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<Command>,
) -> Result<Json<Decision>> {
    if req.review.is_some() {
        return Err(StatusCode::BAD_REQUEST);
    }
    decide(
        &owner,
        &actor,
        req.choice,
        None,
        PURPOSE,
        Some(req.reason),
        None,
    )
    .map(Json)
}

async fn confirm<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<Command>,
) -> Result<Json<Decision>> {
    let review = req.review.as_deref().ok_or(StatusCode::BAD_REQUEST)?;
    decide(
        &owner,
        &actor,
        req.choice,
        Some(review),
        PURPOSE,
        Some(req.reason),
        None,
    )
    .map(Json)
}

const PURPOSE: &str = "billd/line-credit/v2";

pub(super) fn routes<J: Journal>(owner: Arc<Shared<J>>, operators: Operators) -> Router {
    let routes = Router::new()
        .route("/v1/billd/adjustment/lookup", post(lookup::<J>))
        .route("/v1/billd/adjustment/review", post(review::<J>))
        .route("/v1/billd/adjustment/confirm", post(confirm::<J>))
        .with_state(owner);
    emob_service::serve::operator_write(
        emob_service::serve::finance_only(routes, operators.clone()),
        operators,
    )
}
