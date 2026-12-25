//! A privacy operator reviews the erasure of one person's portal access and
//! reopens the provider's durable receipt.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Page;
use crate::api::{Answer, Body, Operator, Privacy, Problem, at, valid_reference};
use crate::fetch::Why;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/customer-erasure", get(requests))
        .route("/customer-erasure/status", post(status))
        .route("/customer-erasure/review", post(review))
        .route("/customer-erasure/confirm", post(confirm))
}

async fn ask<T: serde::de::DeserializeOwned>(
    desk: &Page,
    operator: &Operator,
    action: &str,
    input: &Value,
) -> Result<T, Why> {
    let url = at(&desk.empd, &format!("/v1/empd/customer/erasure/{action}"));
    desk.reader
        .operator_action(&url, &operator.token, input)
        .await
}

/// `GET /api/customer-erasure`: what other platforms asked for, due first.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ErasureRequests {
    /// The requests.
    pub items: Vec<ErasureRequest>,
}

/// An erasure another platform asked for, as `empd` lists it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ErasureRequest {
    /// Who asked.
    pub sender: String,
    /// The request's id.
    pub erasure: String,
    /// The reference its sender gave it.
    pub client_reference: Option<String>,
    /// Whom it is about.
    pub reference: Option<ErasureReference>,
    /// `YYYY-MM-DD`: when the answer is due (GDPR Art. 12(3)).
    pub expected_by: String,
    /// Days left; less than zero is overdue.
    pub days_left: i64,
    /// The portal identities it touches.
    pub subjects: Vec<String>,
}

/// Whom an erasure is about, in the sender's words.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ErasureReference {
    /// What kind of record.
    pub kind: String,
    /// Its id.
    pub id: String,
    /// In whose numbering.
    pub scheme: Option<String>,
}

async fn requests(
    State(desk): State<Arc<Page>>,
    Privacy(operator): Privacy,
) -> Answer<ErasureRequests> {
    ask(&desk, &operator, "requests", &json!({}))
        .await
        .map(|items| Json(ErasureRequests { items }))
        .map_err(|why| Problem::asked("empd", why))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    subject: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    subject: String,
    operation: String,
}

/// Each version names the exact data classes the review and the receipt show;
/// another policy is no answer.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema)]
enum Policy {
    #[serde(rename = "portal_access_v1")]
    PortalAccess,
}

/// `POST /api/customer-erasure/{status,review,confirm}`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Erasure {
    policy: Policy,
    /// The person, as the identity provider names them.
    pub subject: String,
    /// Grants on billing accounts.
    pub accounts: u64,
    /// Grants on agreements.
    pub agreements: u64,
    /// Where it stands.
    pub state: ErasureState,
    /// The reference to confirm with, or of the receipt.
    #[serde(default)]
    pub operation: Option<String>,
    /// Who erased.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub actor: Option<emob_service::Actor>,
    /// When.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub erased_at: Option<time::OffsetDateTime>,
}

/// Where an erasure stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ErasureState {
    /// The person has access.
    Active,
    /// Reviewed.
    Ready,
    /// Erased.
    Erased,
}

#[derive(Clone, Copy)]
enum Action<'a> {
    Status,
    Review,
    Confirm(&'a str),
}

impl Action<'_> {
    const fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Review => "review",
            Self::Confirm(_) => "confirm",
        }
    }

    fn accepts(self, answer: &Erasure) -> bool {
        let operation = answer.operation.as_deref();
        match (self, answer.state) {
            (Self::Status, ErasureState::Active) => operation.is_none(),
            (Self::Review, ErasureState::Ready) => operation.is_some_and(valid_reference),
            (action, ErasureState::Erased) => {
                operation.is_some_and(valid_reference)
                    && answer.erased_at.is_some()
                    && matches!(&answer.actor, Some(emob_service::Actor::Operator(name)) if !name.is_empty())
                    && !matches!(action, Self::Confirm(expected) if Some(expected) != operation)
            }
            _ => false,
        }
    }
}

async fn run(
    desk: &Page,
    operator: &Operator,
    action: Action<'_>,
    subject: &str,
    input: &Value,
) -> Result<Json<Erasure>, Why> {
    let answer: Erasure = ask(desk, operator, action.name(), input).await?;
    if answer.subject == subject && action.accepts(&answer) {
        Ok(Json(answer))
    } else {
        Err(Why::Unreadable)
    }
}

async fn status(
    State(desk): State<Arc<Page>>,
    Privacy(operator): Privacy,
    Body(asked): Body<Subject>,
) -> Answer<Erasure> {
    run(
        &desk,
        &operator,
        Action::Status,
        &asked.subject,
        &json!(asked),
    )
    .await
    .map_err(|why| Problem::asked("empd", why))
}

async fn review(
    State(desk): State<Arc<Page>>,
    Privacy(operator): Privacy,
    Body(asked): Body<Subject>,
) -> Answer<Erasure> {
    run(
        &desk,
        &operator,
        Action::Review,
        &asked.subject,
        &json!(asked),
    )
    .await
    .map_err(|why| Problem::asked("empd", why))
}

async fn confirm(
    State(desk): State<Arc<Page>>,
    Privacy(operator): Privacy,
    Body(asked): Body<Confirm>,
) -> Answer<Erasure> {
    if !valid_reference(&asked.operation) {
        return Err(Problem::invalid());
    }
    let action = Action::Confirm(&asked.operation);
    run(&desk, &operator, action, &asked.subject, &json!(asked))
        .await
        .map_err(|why| Problem::confirmed("empd", why))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 045-classified-events-erasure/SR-112
    #[test]
    fn sr_112_a_requested_erasure_is_text_and_names_its_due_date() {
        let hostile = "<script>alert(1)</script>";
        let request: ErasureRequest = serde_json::from_value(json!({
            "sender": hostile, "erasure": "e-1", "client_reference": hostile,
            "reference": {"kind": "account", "id": hostile, "scheme": "konto"},
            "received_at": "2026-10-01T08:00:00Z", "expected_by": "2026-11-01",
            "days_left": -3, "remaining": 1, "subjects": [hostile]
        }))
        .unwrap();
        let sent = json!(request);
        assert_eq!(sent["sender"], hostile, "sent as it is, shown as text");
        assert_eq!(sent["expected_by"], "2026-11-01");
        assert!(sent.get("remaining").is_none());
    }

    #[test]
    fn a_changed_policy_or_somebody_elses_receipt_is_no_answer() {
        let operation = "e".repeat(64);
        let mut receipt = json!({
            "policy": "portal_access_v1", "subject": "test-subject", "state": "erased",
            "agreements": 1, "accounts": 1, "erased_at": "2026-11-27T08:00:00Z",
            "actor": "operator:Privacy", "operation": operation
        });
        let read = |receipt: &Value| serde_json::from_value::<Erasure>(receipt.clone());
        let erased = read(&receipt).unwrap();
        assert!(Action::Confirm(&operation).accepts(&erased));
        assert!(!Action::Confirm(&"a".repeat(64)).accepts(&erased));
        receipt["actor"] = json!("service:billd");
        assert!(!Action::Status.accepts(&read(&receipt).unwrap()));
        receipt["policy"] = json!("different_scope");
        assert!(read(&receipt).is_err());
    }
}
