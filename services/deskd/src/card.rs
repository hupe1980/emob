//! Named operator decisions on a card. The provider owns both the review and
//! the change; the desk checks that each answer is the one it asked for.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::Page;
use crate::api::{Answer, Body, Problem, Writer, valid_reference};
use crate::fetch::Why;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/cards/preview", post(preview))
        .route("/cards/confirm", post(confirm))
}

#[derive(Deserialize)]
pub(crate) struct Cards {
    pub items: Vec<Card>,
    pub next: Option<String>,
}

/// One card, as its provider knows it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Card {
    /// The provider's reference.
    pub reference: String,
    /// The number an operator may see.
    pub visual: String,
    /// It is refused at the next online authorization.
    pub blocked: bool,
    /// Replaced, or its agreement ended: it stays blocked.
    #[serde(default)]
    pub retired: bool,
    /// The newest decisions on it.
    pub history: Vec<CardChange>,
}

/// A decision that took effect.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct CardChange {
    /// Its reference.
    pub operation: String,
    /// The card.
    pub reference: String,
    /// Its number.
    pub visual: String,
    /// Blocked or unblocked.
    pub blocked: bool,
    /// Why, as a code.
    pub reason: String,
    /// Who.
    pub actor: String,
    /// When it was reviewed.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub reviewed_at: OffsetDateTime,
    /// When it took effect.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
}

/// What a decision would do.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct CardReview {
    /// The reference to confirm with.
    pub operation: String,
    /// The card.
    pub reference: String,
    /// Its number.
    pub visual: String,
    /// Block or unblock.
    pub blocked: bool,
    /// Why, as a code.
    pub reason: String,
    /// Until when it can be confirmed.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires_at: OffsetDateTime,
    effect: Effect,
    offline_cache: Cache,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Effect {
    RefuseOnline,
    EvaluateContract,
}

/// A station without a connection keeps what it has: a decision never says
/// otherwise.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Cache {
    Unchanged,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Proposal {
    reference: String,
    blocked: bool,
    reason: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    operation: String,
    reference: String,
}

const fn reasons(block: bool) -> &'static [&'static str] {
    if block {
        &["lost", "stolen", "suspected_misuse", "correction"]
    } else {
        &["recovered", "cleared", "correction"]
    }
}

impl CardReview {
    fn answers(&self, asked: &Proposal) -> bool {
        self.reference == asked.reference
            && self.reason == asked.reason
            && self.blocked == asked.blocked
            && valid_reference(&self.operation)
            && matches!(
                (self.effect, self.blocked),
                (Effect::RefuseOnline, true) | (Effect::EvaluateContract, false)
            )
    }
}

fn endpoint(desk: &Page, action: &str) -> String {
    format!("{}/v1/empd/cards/{action}", desk.empd.trim_end_matches('/'))
}

/// Ask the provider for cards with the desk's read credential.
pub(crate) async fn ask(desk: &Page, query: &Value) -> Result<Cards, Why> {
    let mut found: Cards = desk.reader.lookup(&endpoint(desk, "lookup"), query).await?;
    for card in &mut found.items {
        let reference = card.reference.clone();
        card.history.retain(|change| change.reference == reference);
        card.history.truncate(10);
    }
    Ok(found)
}

/// The one card a reference names.
pub(crate) async fn one(desk: &Page, reference: &str) -> Result<Card, Problem> {
    if !valid_reference(reference) {
        return Err(Problem::invalid());
    }
    let mut found = ask(desk, &json!({ "kind": "reference", "value": reference }))
        .await
        .map_err(|why| Problem::read("empd", why))?
        .items;
    match (found.pop(), found.is_empty()) {
        (None, _) => Err(Problem::not_found()),
        (Some(card), true) if card.reference == reference => Ok(card),
        _ => Err(Problem::unavailable("empd")),
    }
}

async fn preview(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Proposal>,
) -> Answer<CardReview> {
    if !valid_reference(&asked.reference)
        || !reasons(asked.blocked).contains(&asked.reason.as_str())
    {
        return Err(Problem::invalid());
    }
    let review = desk
        .reader
        .operator_action::<CardReview>(&endpoint(&desk, "preview"), &operator.token, &json!(asked))
        .await
        .map_err(|why| Problem::asked("empd", why))?;
    if !review.answers(&asked) {
        return Err(Problem::unavailable("empd"));
    }
    Ok(Json(review))
}

/// The change that took effect. The desk reads the card again on its own: a
/// failed read after it must not look like a failed change.
async fn confirm(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Confirm>,
) -> Answer<CardChange> {
    if !(valid_reference(&asked.operation) && valid_reference(&asked.reference)) {
        return Err(Problem::invalid());
    }
    let change = desk
        .reader
        .operator_action::<CardChange>(&endpoint(&desk, "confirm"), &operator.token, &json!(asked))
        .await
        .and_then(|change| {
            let answers =
                change.operation == asked.operation && change.reference == asked.reference;
            if answers {
                Ok(change)
            } else {
                Err(Why::Unreadable)
            }
        })
        .map_err(|why| Problem::confirmed("empd", why))?;
    Ok(Json(change))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_review_that_answers_something_else_is_none() {
        let asked = Proposal {
            reference: "d".repeat(64),
            blocked: true,
            reason: "lost".into(),
        };
        let mut review: CardReview = serde_json::from_value(json!({
            "reference": asked.reference, "operation": "a".repeat(64), "visual": "EM-0123456789AB",
            "blocked": true, "reason": "lost", "expires_at": "2026-11-25T08:05:00Z",
            "effect": "refuse_online", "offline_cache": "unchanged"
        }))
        .unwrap();
        assert!(review.answers(&asked));
        review.effect = Effect::EvaluateContract;
        assert!(!review.answers(&asked), "a block that blocks nothing");
        review.effect = Effect::RefuseOnline;
        review.reason = "stolen".into();
        assert!(!review.answers(&asked));
        assert!(!reasons(false).contains(&"lost"));
    }
}
