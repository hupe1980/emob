//! Roaming partners, both ways (specs 050, 051): each partner's registration
//! and roles, the cards of an eMSP partner that charge at emob's stations, the
//! last push to it, what partners read of emob's stations and prices, the card
//! uids several partners hold (spec 064), and the sessions partner CPOs report.
//! No token is ever in this view (SR-151), a card shows only its last four
//! characters (SR-155), and a partner's cards only as a count (SR-396).
//!
//! The one action, re-opening a registration, hands a partner that left its
//! Token A again: a writing operator's, from this desk only (SR-398).

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use crate::Page;
use crate::api::{Answer, Body, Problem, Text, Writer, at};
use crate::fetch::Why;
use crate::model::{self, Collision};
use crate::station::segment;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/roaming", get(index))
        .route("/roaming/reopen", post(reopen))
}

/// The last attempt to register with a partner from emob's side.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Attempt {
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
    /// Why it failed.
    pub failed: Option<String>,
}

/// The last push to a partner.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Pushed {
    /// When one last arrived.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub ok_at: Option<OffsetDateTime>,
    /// Why the last one did not.
    pub failed: Option<String>,
    /// How many wait.
    #[serde(default)]
    pub waiting: usize,
}

/// One estate partner, as `roamd` reports it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Partner {
    /// Its party id.
    #[serde(default)]
    pub party: String,
    /// Both sides hold a token.
    pub registered: bool,
    /// The roles it states.
    #[serde(default)]
    pub roles: Vec<String>,
    /// Its Token A waits to be used.
    #[serde(default)]
    pub open: bool,
    /// The last attempt from emob's side.
    pub attempt: Option<Attempt>,
    /// How many of its cards charge here.
    #[serde(default)]
    pub cards: usize,
    /// When they were read.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub cards_read_at: Option<OffsetDateTime>,
    /// The last push to it.
    pub pushed: Option<Pushed>,
}

/// Something that cannot cross to a partner without being cut.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Excluded {
    /// What.
    pub what: String,
    /// Why.
    pub reason: String,
}

/// What partners read of emob.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Published {
    /// Locations.
    #[serde(default)]
    pub locations: usize,
    /// Charging points.
    #[serde(default)]
    pub evses: usize,
    /// Tariffs.
    #[serde(default)]
    pub tariffs: usize,
    /// What is left out.
    #[serde(default)]
    pub excluded: Vec<Excluded>,
}

#[derive(Deserialize)]
struct Reported {
    owner: String,
    session: Session,
}

#[derive(Deserialize)]
struct Session {
    id: String,
    #[serde(default)]
    status: String,
    #[serde(default)]
    kwh: Value,
    #[serde(default)]
    evse_uid: String,
    #[serde(default)]
    cdr_token: Token,
}

#[derive(Deserialize, Default)]
struct Token {
    #[serde(default)]
    uid: String,
}

/// A session at a partner's station.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PartnerSession {
    /// The partner.
    pub owner: String,
    /// Its id for it.
    pub id: String,
    /// Its status for it.
    pub status: String,
    /// The energy it states, as decimal text.
    pub kwh: Option<String>,
    /// The card's last characters.
    pub card: String,
    /// The charging point.
    pub evse: String,
}

impl From<Reported> for PartnerSession {
    fn from(Reported { owner, session }: Reported) -> Self {
        Self {
            owner,
            id: session.id,
            status: session.status,
            kwh: match session.kwh {
                Value::Number(kwh) => Some(kwh.to_string()),
                Value::String(kwh) => Some(kwh),
                _ => None,
            },
            card: session.cdr_token.uid,
            evse: session.evse_uid,
        }
    }
}

/// `GET /api/roaming`. A part `roamd` did not answer is `None`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Roaming {
    /// The partners.
    pub partners: Option<Vec<Partner>>,
    /// Cards several partners hold.
    pub collisions: Option<model::Page<Collision>>,
    /// What partners read.
    pub published: Option<Published>,
    /// Sessions at partners' stations.
    pub sessions: Option<Vec<PartnerSession>>,
}

async fn index(State(desk): State<Arc<Page>>) -> Answer<Roaming> {
    let url = |path: &str| at(&desk.roamd, &format!("/v1/roamd/{path}"));
    let (registered, today, publishing, reporting) = (
        url("registrations"),
        url("today?limit=200"),
        url("published"),
        url("sessions"),
    );
    let (partners, today, published, reported) = tokio::join!(
        desk.reader.fetch::<BTreeMap<String, Partner>>(&registered),
        desk.reader.fetch::<model::Roamd>(&today),
        desk.reader.fetch::<Published>(&publishing),
        desk.reader.fetch::<Vec<Reported>>(&reporting),
    );
    if let (Err(why), Err(_), Err(_), Err(_)) = (&partners, &today, &published, &reported) {
        return Err(Problem::read("roamd", *why));
    }
    Ok(Json(Roaming {
        partners: partners.ok().map(|partners| {
            partners
                .into_iter()
                .map(|(party, partner)| Partner { party, ..partner })
                .collect()
        }),
        collisions: today.ok().map(|today| today.collisions),
        published: published.ok(),
        sessions: reported
            .ok()
            .map(|sessions| sessions.into_iter().take(200).map(Into::into).collect()),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reopen {
    party: String,
}

async fn reopen(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Reopen>,
) -> Result<StatusCode, Problem> {
    let url = at(
        &desk.roamd,
        &format!("/v1/roamd/partners/{}/reopen", segment(&asked.party)),
    );
    let (status, answer) = desk
        .reader
        .write(reqwest::Method::POST, &url, &operator.token, &Value::Null)
        .await
        .map_err(|why| Problem::asked("roamd", why))?;
    match (status, answer["reason"].as_str()) {
        (200, _) => Ok(StatusCode::NO_CONTENT),
        (401 | 403, _) => Err(Problem::asked("roamd", Why::Refused)),
        (_, Some(reason)) => Err(Problem::refused("roamd", None, Text::of(|_| reason))),
        (other, None) => Err(Problem::asked("roamd", Why::Status(other))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_151_sr_155_no_token_and_only_a_masked_card_reach_the_desk() {
        let reported: Vec<Reported> = serde_json::from_value(serde_json::json!([{
            "owner": "NL*TNM",
            "session": {
                "id": "S1", "status": "ACTIVE", "kwh": 12.5, "evse_uid": "EVSE-1",
                "cdr_token": { "uid": "…E5F6", "contract_id": "NL-TNM-C1" },
                "authorization_reference": "secret"
            }
        }]))
        .unwrap();
        let sent = serde_json::to_string(
            &reported
                .into_iter()
                .map(PartnerSession::from)
                .collect::<Vec<_>>(),
        )
        .unwrap();
        assert!(sent.contains("…E5F6") && sent.contains("\"12.5\""));
        assert!(!sent.contains("contract") && !sent.contains("secret"));

        let partner: Partner = serde_json::from_value(serde_json::json!({
            "registered": true, "roles": ["EMSP DE*EMT"], "cards": 3, "token_b": "t0ps3cret"
        }))
        .unwrap();
        assert!(
            !serde_json::to_string(&partner)
                .unwrap()
                .contains("t0ps3cret")
        );
    }
}
