//! An operator follows one immutable outcome of `csmsd`, or asks the owner of a
//! session or a card for an exact match. What is searched for travels in the
//! body and never in an address.

use std::sync::Arc;

use axum::extract::Path;
use axum::routing::{get, post};
use axum::{Json, Router};
use emob_eichrecht::Finding;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use crate::Page;
use crate::api::{Answer, Body, Problem, receipt_url, valid_reference};
use crate::card::{Card, Cards};
use crate::fetch::Why;
use crate::model;
use crate::signin::Desk;
use crate::why::{self, Explanation};

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/sessions/{position}", get(session))
        .route("/lookup", post(lookup))
}

#[derive(Deserialize)]
struct Evidence {
    position: u64,
    identity: String,
    transaction: String,
    station_registered: bool,
    billed: bool,
    reasons: Vec<String>,
    #[serde(default)]
    omitted_findings: usize,
    #[serde(default)]
    omitted_reasons: usize,
    findings: Vec<Finding>,
    #[serde(with = "time::serde::rfc3339::option")]
    started_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    ended_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    decided_at: OffsetDateTime,
    observed_frames: usize,
    missing_frames: usize,
    card_reference: Option<String>,
    receipt: Option<String>,
    drawn_kwh: Option<String>,
    fed_back: Option<crate::feed_back::Discharge>,
}

/// `GET /api/sessions/{position}`: one outcome and what it stands on.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SessionView {
    /// Its position in `csmsd`'s journal.
    pub position: u64,
    /// The station.
    pub identity: String,
    /// The registry still holds that station.
    pub station_registered: bool,
    /// The transaction.
    pub transaction: String,
    /// Billed or not.
    pub billed: bool,
    /// Why not.
    pub why: Option<Explanation>,
    /// By the station's clock.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub started_at: Option<OffsetDateTime>,
    /// By the station's clock.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub ended_at: Option<OffsetDateTime>,
    /// By `csmsd`'s.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub decided_at: OffsetDateTime,
    /// Frames observed.
    pub observed_frames: usize,
    /// Frames known to be missing.
    pub missing_frames: usize,
    /// A start, an end and every frame between them were observed.
    pub complete: bool,
    /// The card, to look up at its provider.
    pub card_reference: Option<String>,
    /// The receipt's address.
    pub receipt: Option<String>,
    /// What the station's readings say was drawn, in kWh.
    pub drawn_kwh: Option<String>,
    /// What the car fed back.
    pub fed_back: Option<crate::feed_back::FedBack>,
}

fn view(facts: Evidence, receipts: &str) -> SessionView {
    SessionView {
        why: (!facts.billed).then(|| {
            why::explain(
                &facts.findings,
                &facts.reasons,
                facts.omitted_findings,
                facts.omitted_reasons,
            )
        }),
        complete: facts.started_at.is_some()
            && facts.ended_at.is_some()
            && facts.observed_frames > 0
            && facts.missing_frames == 0,
        card_reference: facts.card_reference.filter(|card| valid_reference(card)),
        receipt: facts.receipt.and_then(|path| receipt_url(receipts, &path)),
        position: facts.position,
        identity: facts.identity,
        station_registered: facts.station_registered,
        transaction: facts.transaction,
        billed: facts.billed,
        started_at: facts.started_at,
        ended_at: facts.ended_at,
        decided_at: facts.decided_at,
        drawn_kwh: facts.drawn_kwh,
        fed_back: facts.fed_back.map(crate::feed_back::FedBack::from),
        observed_frames: facts.observed_frames,
        missing_frames: facts.missing_frames,
    }
}

async fn session(desk: Desk, Path(position): Path<u64>) -> Answer<SessionView> {
    let url = format!(
        "{}/v1/csmsd/sessions/{position}",
        desk.csmsd.trim_end_matches('/')
    );
    match desk.reader.fetch::<Evidence>(&url).await {
        Ok(facts) if facts.position == position => Ok(Json(view(facts, &desk.receipts))),
        Ok(_) => Err(Problem::unavailable("csmsd")),
        Err(why) => Err(Problem::asked("csmsd", why)),
    }
}

/// What an operator knows of a session or a card.
#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Known {
    /// The transaction as the station numbers it.
    Transaction,
    /// The number printed on the card, or emob's own.
    Visual,
    /// The contract id.
    Emaid,
    /// The provider's reference.
    Reference,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    kind: Known,
    value: String,
    cursor: Option<String>,
}

/// One session that matches.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SessionMatch {
    /// Its position.
    pub position: u64,
    /// The station.
    pub identity: String,
    /// The transaction.
    pub transaction: String,
    /// When it was decided.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub decided_at: OffsetDateTime,
}

/// `POST /api/lookup`.
#[derive(Serialize, JsonSchema)]
#[serde(tag = "found", rename_all = "snake_case")]
pub enum Matches {
    /// Sessions.
    Sessions {
        /// The newest first.
        items: Vec<SessionMatch>,
        /// The cursor for more.
        next: Option<String>,
    },
    /// Cards.
    Cards {
        /// The cards.
        items: Vec<Card>,
        /// The cursor for more.
        next: Option<String>,
    },
    /// The one card a reference names.
    Card {
        /// The card.
        card: Card,
    },
}

async fn lookup(desk: Desk, Body(asked): Body<Lookup>) -> Answer<Matches> {
    let value = asked.value.trim();
    if value.is_empty() || value.len() > 256 || value.chars().any(char::is_control) {
        return Err(Problem::invalid());
    }
    let cursor = asked.cursor.as_deref();
    let matches = match asked.kind {
        Known::Transaction => sessions(&desk, value, cursor).await?,
        Known::Reference => Matches::Card {
            card: crate::card::one(&desk, value).await?,
        },
        kind => cards(&desk, kind, value, cursor).await?,
    };
    Ok(Json(matches))
}

async fn sessions(desk: &Desk, value: &str, cursor: Option<&str>) -> Result<Matches, Problem> {
    let before = cursor
        .map(str::parse::<u64>)
        .transpose()
        .map_err(|_| Problem::invalid())?;
    let url = format!(
        "{}/v1/csmsd/sessions/search",
        desk.csmsd.trim_end_matches('/')
    );
    let body = json!({ "transaction": value, "before": before, "limit": 20 });
    let found: model::Page<SessionMatch> = desk
        .reader
        .lookup(&url, &body)
        .await
        .map_err(|why| Problem::asked("csmsd", why))?;
    Ok(Matches::Sessions {
        items: found.items,
        next: found.older.map(|position| position.to_string()),
    })
}

async fn cards(
    desk: &Desk,
    kind: Known,
    value: &str,
    cursor: Option<&str>,
) -> Result<Matches, Problem> {
    if cursor.is_some_and(|cursor| !valid_reference(cursor)) {
        return Err(Problem::invalid());
    }
    let found = crate::card::ask(
        desk,
        &json!({ "kind": kind, "value": value, "after": cursor }),
    )
    .await
    .map_err(|why: Why| Problem::asked("empd", why))?;
    let Cards { items, next } = found;
    Ok(Matches::Cards { items, next })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retired_station_and_missing_frames_stay_visible_and_a_strange_link_does_not() {
        let mut facts = json!({
            "position": 4, "identity": "CP-old", "transaction": "op-2",
            "station_registered": false, "billed": false, "reasons": ["No record"],
            "findings": [], "started_at": null, "ended_at": null,
            "decided_at": "2026-11-25T08:00:00Z", "observed_frames": 0, "missing_frames": 2,
            "receipt": "//example.test/r/x", "card_reference": "04A1B2"
        });
        let read = |facts: &serde_json::Value| {
            view(
                serde_json::from_value(facts.clone()).unwrap(),
                "https://receipts.example",
            )
        };
        let gap = read(&facts);
        assert!(!gap.station_registered && !gap.complete && gap.why.is_some());
        assert!(gap.receipt.is_none() && gap.card_reference.is_none());

        facts["started_at"] = json!("2026-11-25T07:00:00Z");
        facts["ended_at"] = json!("2026-11-25T07:50:00Z");
        facts["observed_frames"] = json!(9);
        facts["missing_frames"] = json!(0);
        facts["billed"] = json!(true);
        facts["receipt"] = json!("/r/0123456789abcdefghij-_");
        let whole = read(&facts);
        assert!(whole.complete && whole.why.is_none() && whole.receipt.is_some());
    }
}
