//! What `billd` handed to the account system and how each handover stands
//! (SR-428). A refused one is sent again from here, by a finance writer.

use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::Page;
use crate::api::{Answer, Body, Finance, FinanceWriter, Params, Problem, at};
use crate::station::segment;

const STATES: [&str; 5] = ["refused", "waiting", "due", "accepted", "superseded"];

pub(super) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/handovers", get(list))
        .route("/handovers/resend", post(resend))
}

#[derive(Deserialize)]
struct Filter {
    state: Option<String>,
    after: Option<u64>,
}

/// One handover.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct HandoverRow {
    /// Its reference at the account system.
    pub reference: String,
    /// The contract account.
    pub account: String,
    /// `holder`, `month` or `credit`.
    pub kind: String,
    /// `YYYY-MM`, for a month and a credit.
    pub period: Option<String>,
    /// `refused`, `waiting`, `due`, `accepted` or `superseded`.
    pub state: String,
    /// The HTTP status of the last answer.
    pub status: Option<u16>,
    /// What the account system said.
    pub reason: Option<String>,
    /// When it last changed.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
    /// What was paid of it, in euro.
    pub settled: Option<String>,
}

/// `GET /api/handovers`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct HandoverList {
    /// The newest first.
    pub items: Vec<HandoverRow>,
    /// The cursor for older ones.
    pub next: Option<u64>,
}

async fn list(
    State(desk): State<Arc<Page>>,
    Finance(operator): Finance,
    Params(filter): Params<Filter>,
) -> Answer<HandoverList> {
    let mut query = Vec::new();
    if let Some(state) = &filter.state {
        if !STATES.contains(&state.as_str()) {
            return Err(Problem::invalid());
        }
        query.push(format!("state={state}"));
    }
    if let Some(after) = filter.after {
        query.push(format!("after={after}"));
    }
    let url = at(
        &desk.billd,
        &format!("/v1/billd/handovers?{}", query.join("&")),
    );
    match desk
        .reader
        .operator_read::<HandoverList>(&url, &operator.token)
        .await
    {
        Ok(list) if list.items.len() <= 50 => Ok(Json(list)),
        Ok(_) => Err(Problem::unavailable("billd")),
        Err(why) => Err(Problem::asked("billd", why)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Resend {
    reference: String,
}

/// A reference holds slashes, and `billd` reads it as one path segment.
fn valid(reference: &str) -> bool {
    !reference.is_empty()
        && reference.len() <= 200
        && reference.bytes().all(|byte| byte.is_ascii_graphic())
}

async fn resend(
    State(desk): State<Arc<Page>>,
    FinanceWriter(operator): FinanceWriter,
    Body(asked): Body<Resend>,
) -> Result<StatusCode, Problem> {
    if !valid(&asked.reference) {
        return Err(Problem::invalid());
    }
    let url = at(
        &desk.billd,
        &format!("/v1/billd/handovers/{}/resend", segment(&asked.reference)),
    );
    desk.reader
        .operator_command(&url, &operator.token)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(|why| Problem::asked("billd", why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reference_is_one_path_segment() {
        assert_eq!(
            segment("month/PAYER-1/2026-11/1"),
            "month%2FPAYER-1%2F2026-11%2F1"
        );
        assert!(valid("month/PAYER-1/2026-11/1"));
        for refused in ["", "a b", "a\n", "ä", &"a".repeat(201)] {
            assert!(!valid(refused), "{refused:?}");
        }
    }
}
