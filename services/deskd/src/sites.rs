//! The sites a grid operator may limit under § 14a.
//!
//! Each site's `sited` decides and keeps the evidence; the desk shows what it
//! says and hands the evidence through as a file. It reads with the site's own
//! token: a person's sign-in and the estate's service token are not sent to a
//! box on a site, so the desk checks the sign-in alone.

use std::sync::Arc;

use axum::extract::Path;
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use axum::{Json, Router};
use emob_service::estate::{Env, SiteSpec};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::format_description::well_known::Rfc3339;

use crate::Page;
use crate::api::{Answer, Params, Problem, at};
use crate::fetch::{Reader, Source};
use crate::heute::Reading;
use crate::signin::Desk;

/// The most a year of evidence may weigh.
const FILE_CAP: usize = 32 * 1024 * 1024;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/sites", get(list))
        .route("/sites/{site}", get(show))
        .route("/sites/{site}/evidence", get(evidence))
}

/// Where a site's `sited` is, and the reader with its token.
#[derive(Clone)]
pub(crate) struct At {
    pub(crate) id: String,
    name: String,
    pub(crate) base: String,
    pub(crate) reader: Reader,
}

/// Every site of the estate.
pub(crate) fn reached(sites: &[SiteSpec], env: &Env) -> anyhow::Result<Vec<At>> {
    sites
        .iter()
        .enumerate()
        .map(|(index, site)| {
            let token = site
                .token_env
                .resolve_in(&format!("sites[{index}].token_env"), env)?;
            Ok(At {
                id: site.id.clone(),
                name: site.name.clone(),
                base: site.url.clone(),
                reader: Reader::new(token)?,
            })
        })
        .collect()
}

/// `sited`'s state, as LPC has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SiteState {
    /// Started; the control box has not spoken yet.
    Init,
    /// A limit is in force.
    Limited,
    /// The control box is there and allows full power.
    Released,
    /// The control box is silent: the failsafe power is held.
    Failsafe,
    /// Silent for so long that the site runs on its own.
    Autonomous,
}

/// Whether the other side is there, and since when.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Contact {
    /// Whether it is.
    pub connected: bool,
    /// Since when; none before the first contact.
    pub since: Option<String>,
}

/// One point of a site.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SitePoint {
    /// The station.
    pub identity: String,
    /// The point.
    pub evse: String,
    /// Whether `csmsd` reaches it.
    pub connected: bool,
    /// Whether a car is charging.
    pub charging: bool,
    /// Whether it takes the site's limits.
    pub controlled: bool,
    /// The most it may be drawing, in kW.
    pub allowed_kw: String,
    /// What it falls to when nobody steers it, in kW.
    pub standing_kw: String,
    /// Its own word on the last limit.
    pub said: Option<String>,
    /// Since when it says so.
    pub said_at: Option<String>,
}

/// What happened at a site.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum SiteEvent {
    /// `sited` started.
    Started {
        /// When.
        at: String,
        /// The limit that went on.
        held: Option<HeldLimit>,
    },
    /// The control box wrote a limit or a release.
    Instructed {
        /// When.
        at: String,
        /// The limit, in kW.
        kw: Option<String>,
        /// `false` for a release.
        active: bool,
        /// How long it is valid.
        seconds: Option<u64>,
        /// Whether it was acknowledged.
        accepted: bool,
        /// Why not.
        reason: Option<String>,
    },
    /// The control box wrote the failsafe values.
    FailsafeWritten {
        /// When.
        at: String,
        /// The values in force.
        failsafe: FailsafeValues,
        /// Whether it was acknowledged.
        accepted: bool,
    },
    /// Another state, or another limit in the same one.
    Entered {
        /// When.
        at: String,
        /// Which.
        state: SiteState,
        /// The limit it states, in kW.
        limit_kw: Option<String>,
        /// What the site keeps to, in kW.
        ceiling_kw: String,
    },
    /// The control box came or went.
    ControlBox {
        /// When.
        at: String,
        /// Whether it is there.
        connected: bool,
    },
    /// `csmsd` came or went.
    Csms {
        /// When.
        at: String,
        /// Whether it answers.
        reachable: bool,
    },
    /// A station was told what it may draw.
    Told {
        /// When.
        at: String,
        /// The station.
        station: String,
        /// What it falls to, in kW.
        standing_kw: String,
        /// What it may draw now, in kW.
        now_kw: Option<String>,
        /// Whether it confirmed.
        confirmed: bool,
        /// Its own word.
        said: String,
    },
}

/// A limit a restart did not lift.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct HeldLimit {
    /// In kW.
    pub kw: String,
}

/// The failsafe values.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct FailsafeValues {
    /// The power, in kW.
    pub kw: String,
    /// How long it is held.
    pub seconds: u64,
}

/// What `sited` says about its site.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SiteNow {
    /// The site, as `sited` was started for it.
    pub site: String,
    /// The connection, in kW.
    pub connection_kw: String,
    /// The Mindestleistung, in kW.
    pub minimum_kw: String,
    /// The failsafe power, in kW.
    pub failsafe_kw: String,
    /// How long it is held.
    pub failsafe_seconds: u64,
    /// The state.
    pub state: SiteState,
    /// Since when.
    pub since: String,
    /// When the limit ends by itself.
    pub until: Option<String>,
    /// The limit is one from before a restart.
    pub held: bool,
    /// The limit, in kW.
    pub limit_kw: Option<String>,
    /// What the site keeps to, in kW.
    pub ceiling_kw: String,
    /// The control box.
    pub control_box: Contact,
    /// `csmsd`, as `sited` reaches it.
    pub csms: Contact,
    /// The points, in serving order.
    pub points: Vec<SitePoint>,
    /// The latest events, newest first.
    pub history: Vec<SiteEvent>,
}

/// One site.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct ControlledSite {
    /// Its short name.
    pub id: String,
    /// What people call it.
    pub name: String,
    /// What its `sited` says.
    pub sited: Reading<SiteNow>,
}

/// `GET /api/sites`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Sites {
    /// Every site of the estate.
    pub sites: Vec<ControlledSite>,
}

/// A site on Heute.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SiteToday {
    /// Its short name.
    pub id: String,
    /// What people call it.
    pub name: String,
    /// Its state, or since when its `sited` has not answered.
    pub sited: Reading<SiteBrief>,
}

/// What Heute says about a site.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct SiteBrief {
    /// The state.
    pub state: SiteState,
    /// Since when.
    pub since: String,
    /// What the site keeps to, in kW.
    pub ceiling_kw: String,
    /// The control box.
    pub control_box: Contact,
    /// The stations that are connected and do not take the limit.
    pub disobeying: Vec<String>,
}

async fn one(site: &At, now: time::OffsetDateTime) -> ControlledSite {
    let source: Source<SiteNow> = site
        .reader
        .view("sited", &site.base, "/v1/sited", now)
        .await;
    // Another site's controller under this address is not this site's answer.
    let source = match source {
        Source::Up(view) if view.site != site.id => Source::Down {
            since: now,
            why: crate::fetch::Why::Unreadable,
        },
        source => source,
    };
    ControlledSite {
        id: site.id.clone(),
        name: site.name.clone(),
        sited: Reading::of(source, |view| view),
    }
}

/// Every site, asked at once.
pub(crate) async fn read(sites: &[At], now: time::OffsetDateTime) -> Vec<ControlledSite> {
    let asked: Vec<_> = sites
        .iter()
        .cloned()
        .map(|site| tokio::spawn(async move { one(&site, now).await }))
        .collect();
    let mut read = Vec::with_capacity(asked.len());
    for answer in asked {
        read.extend(answer.await);
    }
    read
}

/// The site on Heute, unless it runs at full power with its control box there
/// and every connected station obeying.
pub(crate) fn today(site: ControlledSite) -> Option<SiteToday> {
    let sited = match site.sited {
        Reading::Down { since, why } => Reading::Down { since, why },
        Reading::Up { view } => {
            let disobeying: Vec<String> = view
                .points
                .iter()
                .filter(|point| point.connected && !point.controlled && point.said.is_some())
                .map(|point| point.identity.clone())
                .collect();
            if view.state == SiteState::Released
                && !view.held
                && view.control_box.connected
                && disobeying.is_empty()
            {
                return None;
            }
            Reading::Up {
                view: SiteBrief {
                    state: view.state,
                    since: view.since,
                    ceiling_kw: view.ceiling_kw,
                    control_box: view.control_box,
                    disobeying,
                },
            }
        }
    };
    Some(SiteToday {
        id: site.id,
        name: site.name,
        sited,
    })
}

async fn list(desk: Desk) -> Json<Sites> {
    let now = (desk.clock)();
    Json(Sites {
        sites: read(&desk.sites, now).await,
    })
}

fn named<'a>(desk: &'a Desk, id: &str) -> Result<&'a At, Problem> {
    desk.sites
        .iter()
        .find(|site| site.id == id)
        .ok_or(Problem::not_found())
}

async fn show(desk: Desk, Path(id): Path<String>) -> Answer<ControlledSite> {
    let now = (desk.clock)();
    Ok(Json(one(named(&desk, &id)?, now).await))
}

time::serde::format_description!(day, Date, "[year]-[month]-[day]");

/// The days a file covers, both included.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Days {
    #[serde(with = "day")]
    from: time::Date,
    #[serde(with = "day")]
    to: time::Date,
}

/// The evidence of a period, as `sited` wrote it `[BK6-22-300 Anlage 1 Ziff. 7.4]`.
async fn evidence(
    desk: Desk,
    Path(id): Path<String>,
    Params(days): Params<Days>,
) -> Result<Response, Problem> {
    let site = named(&desk, &id)?;
    let start = |day: time::Date| {
        desk.zone
            .instant_at(day, time::Time::MIDNIGHT)
            .and_then(|at| at.to_offset(time::UtcOffset::UTC).format(&Rfc3339).ok())
            .ok_or(Problem::invalid())
    };
    let (from, to) = (
        start(days.from)?,
        start(days.to.next_day().ok_or(Problem::invalid())?)?,
    );
    let url = at(
        &site.base,
        &format!("/v1/sited/evidence?from={from}&to={to}"),
    );
    let body = site
        .reader
        .file(&url, FILE_CAP)
        .await
        .map_err(|why| Problem::asked("sited", why))?;
    let disposition = format!(
        "attachment; filename=\"steuerung-{}-{}-bis-{}.csv\"",
        site.id, days.from, days.to
    );
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/csv; charset=utf-8"),
            ),
            (
                header::CONTENT_DISPOSITION,
                HeaderValue::from_str(&disposition).map_err(|_| Problem::invalid())?,
            ),
        ],
        body,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(change: impl FnOnce(&mut serde_json::Value)) -> ControlledSite {
        let mut view = serde_json::json!({
            "site": "hof", "name": "Hof", "now": "2026-06-01T18:00:00Z",
            "connection_kw": "22", "minimum_kw": "7.56", "failsafe_kw": "7.56",
            "failsafe_seconds": 7200, "state": "released", "since": "2026-06-01T17:00:00Z",
            "until": null, "held": false, "limit_kw": null, "ceiling_kw": "22",
            "control_box": { "connected": true, "since": "2026-06-01T17:00:00Z" },
            "csms": { "connected": true, "since": "2026-06-01T17:00:00Z" },
            "points": [{ "identity": "CP-1", "evse": "DE*ABC*E1", "connected": true,
                "charging": true, "controlled": true, "allowed_kw": "11", "standing_kw": "5",
                "said": "Accepted", "said_at": "2026-06-01T17:00:00Z" }],
            "history": [
                { "event": "told", "station": "CP-1", "evse": "DE*ABC*E1", "standing_kw": "5",
                  "now_kw": null, "confirmed": true, "said": "Accepted", "at": "2026-06-01T17:00:00Z" },
                { "event": "started", "held": { "kw": "4.2", "until": null }, "at": "2026-06-01T17:00:00Z" }
            ]
        });
        change(&mut view);
        ControlledSite {
            id: "hof".to_owned(),
            name: "Hof".to_owned(),
            sited: Reading::Up {
                view: serde_json::from_value(view).expect("sited's answer"),
            },
        }
    }

    #[test]
    fn heute_shows_a_site_under_a_limit_or_in_trouble_and_no_other() {
        assert!(today(site(|_| {})).is_none());
        for state in ["limited", "failsafe", "autonomous", "init"] {
            assert!(today(site(|view| view["state"] = state.into())).is_some());
        }
        assert!(today(site(|view| view["held"] = true.into())).is_some());
        assert!(today(site(|view| view["control_box"]["connected"] = false.into())).is_some());
        let disobeying = today(site(|view| view["points"][0]["controlled"] = false.into()))
            .expect("a station that does not obey");
        assert_eq!(disobeying.sited.up().unwrap().disobeying, ["CP-1"]);
    }
}
