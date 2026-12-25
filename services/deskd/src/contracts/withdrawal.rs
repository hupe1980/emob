//! Staff handle a received withdrawal against the original agreement.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::{Lookup, endpoint};
use crate::Page;
use crate::api::{Answer, Body, Operator, Problem, Writer, valid_reference};
use crate::fetch::Why;
use crate::retail::valid_account;

pub(super) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/contracts/withdrawal/lookup", post(lookup))
        .route("/contracts/withdrawal/intake", post(intake))
        .route("/contracts/withdrawal/review", post(review))
        .route("/contracts/withdrawal/confirm", post(confirm))
}

async fn provider<T: DeserializeOwned>(
    desk: &Page,
    operator: &Operator,
    action: &str,
    input: &Value,
) -> Result<T, Why> {
    let url = endpoint(desk, &format!("withdrawal/{action}"));
    desk.reader
        .operator_action(&url, &operator.token, input)
        .await
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Intake {
    agreement: String,
    request_ref: String,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    channel: Channel,
}

/// How a declaration arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// By email.
    Email,
    /// By letter.
    Letter,
    /// On the telephone.
    Phone,
    /// In person.
    InPerson,
    /// Some other way.
    Other,
}

/// What staff decide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// Evidence is missing.
    Hold,
    /// The withdrawal stands.
    Approve,
    /// It does not.
    Decline,
}

/// Whether somebody has to look at what was billed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// No.
    Unaffected,
    /// Yes.
    ReviewRequired,
}

/// Where a case stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Stage {
    /// Recorded.
    Received,
    /// Waiting for evidence.
    Held,
    /// Approved.
    Approved,
    /// Declined.
    Declined,
}

/// One withdrawal.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct WithdrawalCase {
    /// The agreement.
    pub agreement: String,
    /// Who pays.
    pub account: String,
    /// The terms it was accepted under.
    pub offer_reference: String,
    /// When the agreement was accepted.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub accepted_at: OffsetDateTime,
    /// The declaration's reference.
    pub request_ref: String,
    /// When it arrived.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub received_at: OffsetDateTime,
    /// How.
    pub channel: Channel,
    /// Who recorded it.
    pub recorded_by: String,
    /// Where it stands.
    pub stage: Stage,
    /// The last decision.
    pub decision: Option<WithdrawalDecision>,
}

/// A decision that took effect.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct WithdrawalDecision {
    /// The agreement.
    pub agreement: String,
    /// What was decided.
    pub outcome: Outcome,
    /// On which evidence.
    pub evidence_ref: String,
    /// Whether billing has to be looked at.
    pub billing: Billing,
    /// Who.
    pub actor: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
    /// Its reference.
    pub operation: String,
}

/// What a decision would do.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct WithdrawalReview {
    /// The reference to confirm with.
    pub operation: String,
    /// The agreement.
    pub agreement: String,
    /// What would be decided.
    pub outcome: Outcome,
    /// On which evidence.
    pub evidence_ref: String,
    /// Whether billing has to be looked at.
    pub billing: Billing,
    /// The next online authorization would be refused.
    pub blocks_online: bool,
    /// Until when it can be confirmed.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires_at: OffsetDateTime,
}

/// `POST /api/contracts/withdrawal/lookup`: the agreement's case, or none yet.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct WithdrawalFile {
    /// The agreement, which exists.
    pub agreement: String,
    /// Its withdrawal.
    pub case: Option<WithdrawalCase>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    agreement: String,
    outcome: Outcome,
    evidence_ref: String,
    billing: Billing,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    agreement: String,
    operation: String,
}

/// A reference to a message or a case file.
fn dossier(value: &str) -> bool {
    value.len() <= 96
        && value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._/:-".contains(&c))
}

impl WithdrawalCase {
    fn valid(&self, agreement: &str) -> bool {
        self.agreement == agreement
            && valid_reference(&self.offer_reference)
            && valid_account(&self.account)
            && dossier(&self.request_ref)
            && match (&self.decision, self.stage) {
                (None, Stage::Received) => true,
                (Some(d), stage) => {
                    d.agreement == agreement
                        && dossier(&d.evidence_ref)
                        && valid_reference(&d.operation)
                        && matches!(
                            (d.outcome, stage),
                            (Outcome::Hold, Stage::Held)
                                | (Outcome::Approve, Stage::Approved)
                                | (Outcome::Decline, Stage::Declined)
                        )
                }
                _ => false,
            }
    }
}

#[derive(Deserialize)]
struct AgreementId {
    agreement: String,
}

async fn lookup(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Lookup>,
) -> Answer<WithdrawalFile> {
    if !valid_reference(&asked.agreement) {
        return Err(Problem::invalid());
    }
    let input = json!(asked);
    let case = match provider::<WithdrawalCase>(&desk, &operator, "lookup", &input).await {
        Ok(case) if case.valid(&asked.agreement) => Some(case),
        // No case yet: one can be recorded when the agreement itself exists.
        Err(Why::Status(404)) => {
            let id = desk
                .reader
                .operator_action::<AgreementId>(&endpoint(&desk, "lookup"), &operator.token, &input)
                .await
                .map_err(|why| Problem::asked("empd", why))?;
            if id.agreement != asked.agreement {
                return Err(Problem::unavailable("empd"));
            }
            None
        }
        Ok(_) => return Err(Problem::unavailable("empd")),
        Err(why) => return Err(Problem::asked("empd", why)),
    };
    Ok(Json(WithdrawalFile {
        agreement: asked.agreement,
        case,
    }))
}

async fn intake(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Intake>,
) -> Answer<WithdrawalCase> {
    if !valid_reference(&asked.agreement) {
        return Err(Problem::invalid());
    }
    if !dossier(&asked.request_ref) {
        return Err(Problem::invalid().at("request_ref"));
    }
    match provider::<WithdrawalCase>(&desk, &operator, "intake", &json!(asked)).await {
        Ok(case)
            if case.valid(&asked.agreement)
                && case.request_ref == asked.request_ref
                && case.channel == asked.channel
                && case.received_at == asked.received_at =>
        {
            Ok(Json(case))
        }
        Ok(_) => Err(Problem::confirmed("empd", Why::Unreadable)),
        Err(why) => Err(Problem::confirmed("empd", why)),
    }
}

async fn review(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Proposal>,
) -> Answer<WithdrawalReview> {
    if !valid_reference(&asked.agreement) {
        return Err(Problem::invalid());
    }
    if !dossier(&asked.evidence_ref) {
        return Err(Problem::invalid().at("evidence_ref"));
    }
    let review = provider::<WithdrawalReview>(&desk, &operator, "review", &json!(asked))
        .await
        .map_err(|why| Problem::asked("empd", why))?;
    let answers = review.agreement == asked.agreement
        && review.outcome == asked.outcome
        && review.billing == asked.billing
        && review.evidence_ref == asked.evidence_ref
        && valid_reference(&review.operation)
        && review.blocks_online == (asked.outcome == Outcome::Approve);
    if !answers {
        return Err(Problem::unavailable("empd"));
    }
    Ok(Json(review))
}

async fn confirm(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Confirm>,
) -> Answer<WithdrawalCase> {
    if !valid_reference(&asked.agreement) || !valid_reference(&asked.operation) {
        return Err(Problem::invalid());
    }
    match provider::<WithdrawalCase>(&desk, &operator, "confirm", &json!(asked)).await {
        Ok(case)
            if case.valid(&asked.agreement)
                && case
                    .decision
                    .as_ref()
                    .is_some_and(|d| d.operation == asked.operation) =>
        {
            Ok(Json(case))
        }
        Ok(_) => Err(Problem::confirmed("empd", Why::Unreadable)),
        Err(why) => Err(Problem::confirmed("empd", why)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_of_receipt_has_an_offset_or_is_refused() {
        let intake = |at: &str| {
            serde_json::from_value::<Intake>(json!({"agreement": "a", "request_ref": "MAIL-42",
                "received_at": at, "channel": "email"}))
            .map(|intake| intake.received_at)
            .ok()
        };
        assert_eq!(
            intake("2026-10-25T01:30:00Z").unwrap(),
            intake("2026-10-25T02:30:00+01:00").unwrap()
        );
        for no in ["2026-10-25T01:30", "2026-02-31T12:00:00Z", "tomorrow"] {
            assert!(intake(no).is_none(), "{no}");
        }
    }

    #[test]
    fn a_case_whose_decision_says_something_else_than_its_stage_is_none() {
        let agreement = "a".repeat(64);
        let mut case: WithdrawalCase = serde_json::from_value(json!({
            "agreement": agreement, "account": "PAYER-1", "offer_reference": "b".repeat(64),
            "accepted_at": "2026-10-01T08:00:00Z", "request_ref": "MAIL-42",
            "received_at": "2026-10-05T08:00:00Z", "channel": "email",
            "recorded_by": "operator:anna", "stage": "approved",
            "decision": {"agreement": agreement, "outcome": "approve", "evidence_ref": "FILE-1",
                "billing": "unaffected", "actor": "operator:anna",
                "at": "2026-10-06T08:00:00Z", "operation": "c".repeat(64)}
        }))
        .unwrap();
        assert!(case.valid(&agreement));
        case.stage = Stage::Declined;
        assert!(!case.valid(&agreement));
        case.stage = Stage::Received;
        assert!(!case.valid(&agreement));
    }
}
