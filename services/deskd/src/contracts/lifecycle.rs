//! One change to an existing agreement: its card replaced, or its end.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use super::{endpoint, masked, valid_stock};
use crate::Page;
use crate::api::{Answer, Body, Problem, Writer, valid_reference};
use crate::fetch::Why;
use crate::retail::valid_account;

/// What is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ChangeKind {
    /// Another card, the same agreement.
    Replace,
    /// The agreement ends.
    End,
}

/// A change that took effect.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct AgreementChange {
    /// Its reference.
    pub operation: String,
    /// The agreement.
    pub agreement: String,
    /// What changed.
    pub action: ChangeKind,
    /// Who pays.
    pub account: String,
    /// The card that was retired.
    pub previous_card: String,
    /// The card that replaces it.
    pub current_card: Option<String>,
    /// Who.
    pub actor: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
}

impl AgreementChange {
    pub(super) fn matches(&self, agreement: &str) -> bool {
        self.agreement == agreement
            && valid_reference(&self.operation)
            && valid_account(&self.account)
            && masked(&self.previous_card)
            && match self.action {
                ChangeKind::Replace => self.current_card.as_deref().is_some_and(masked),
                ChangeKind::End => self.current_card.is_none(),
            }
    }
}

/// What a change would do.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ChangeReview {
    /// The agreement.
    pub agreement: String,
    /// What would change.
    pub action: ChangeKind,
    /// The reference to confirm with.
    pub operation: String,
    /// Who pays.
    pub account: String,
    /// The card in force.
    pub current_card: String,
    /// The card that would replace it.
    pub replacement_card: Option<String>,
    /// Until when it can be confirmed.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires_at: OffsetDateTime,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    agreement: String,
    action: ChangeKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stock: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Confirm {
    agreement: String,
    operation: String,
}

pub(super) async fn preview(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Request>,
) -> Answer<ChangeReview> {
    if !valid_reference(&asked.agreement)
        || match asked.action {
            ChangeKind::Replace => !asked.stock.as_deref().is_some_and(valid_stock),
            ChangeKind::End => asked.stock.is_some(),
        }
    {
        return Err(Problem::invalid());
    }
    let review = desk
        .reader
        .operator_action::<ChangeReview>(
            &endpoint(&desk, "change/preview"),
            &operator.token,
            &json!(asked),
        )
        .await
        .map_err(|why| Problem::asked("empd", why))?;
    let answers = review.agreement == asked.agreement
        && review.action == asked.action
        && valid_reference(&review.operation)
        && masked(&review.current_card)
        && valid_account(&review.account)
        && match review.action {
            ChangeKind::Replace => review.replacement_card.as_deref().is_some_and(masked),
            ChangeKind::End => review.replacement_card.is_none(),
        };
    if !answers {
        return Err(Problem::unavailable("empd"));
    }
    Ok(Json(review))
}

pub(super) async fn confirm(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Confirm>,
) -> Answer<AgreementChange> {
    if !valid_reference(&asked.agreement) || !valid_reference(&asked.operation) {
        return Err(Problem::invalid());
    }
    desk.reader
        .operator_action::<AgreementChange>(
            &endpoint(&desk, "change/confirm"),
            &operator.token,
            &json!(asked),
        )
        .await
        .and_then(|change| {
            if change.matches(&asked.agreement) && change.operation == asked.operation {
                Ok(change)
            } else {
                Err(Why::Unreadable)
            }
        })
        .map(Json)
        .map_err(|why| Problem::confirmed("empd", why))
}
