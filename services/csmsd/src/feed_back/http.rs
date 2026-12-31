//! The routes of feeding back.
//!
//! | Route | Who | What |
//! |---|---|---|
//! | `GET /v1/csmsd/feed-back` | staff | the sites, their cars now, what was fed back |
//! | `PUT /v1/csmsd/feed-back/{site}/plan` | staff who may write | the plan |
//! | `GET /v1/csmsd/feed-back/{site}/months/{month}` | staff | a month: figures, or why not |
//! | `PUT …/months/{month}/grid` | finance or writers | the grid operator's values, CSV |
//! | `POST …/months/{month}/settle` | finance or writers | settle it |
//! | `GET …/months/{month}/file` | staff | the file for the grid operator |
//! | `GET`, `PUT /v1/csmsd/feed-back-plans/{site}` | the site's own system | its cars, its plan |

use std::sync::Arc;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{DefaultBodyLimit, Path, Query, State as Extract};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use emob_ocpp::feed_back::Car;
use emob_service::estate::{FeedBackSite, MeteringConcept};
use emob_service::journal::Journal;
use emob_service::page::Page;
use emob_service::{Actor, Operators};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::month::{self, Figure, Standing, Ym};
use super::{FeedBack, Lost, Payment, Recorded, plan};
use crate::journal::{Key, State};
use crate::{Csmsd, lock};

/// Discharges on one page.
const ROWS: usize = 50;

type Shared<J> = Arc<Csmsd<J>>;

// ---------------------------------------------------------------- the views

/// One point of a site now.
#[derive(Debug, Clone, Serialize)]
pub struct PointView {
    /// The station.
    pub station: String,
    /// The point.
    pub evse: String,
    /// Whether a transaction is open there.
    pub charging: bool,
    /// What its car says about itself.
    pub car: Option<Car>,
    /// The car's state of charge, in percent.
    pub soc: Option<u8>,
    /// What it is asked to feed back now, in kW.
    pub feeding_back_kw: Option<Decimal>,
    /// Why it is not.
    pub held: Option<plan::Held>,
}

/// A closed month in a list.
#[derive(Debug, Clone, Serialize)]
pub struct MonthLine {
    /// Which.
    pub month: Ym,
    /// Where it stands.
    pub standing: Standing,
}

/// One site.
#[derive(Debug, Clone, Serialize)]
pub struct SiteView {
    /// Its id.
    pub id: String,
    /// What people call it.
    pub name: String,
    /// The declared metering concept.
    pub metering_concept: Option<MeteringConcept>,
    /// The plan.
    pub plan: Option<plan::Plan>,
    /// Whether a system of its own may set the plan as well.
    pub own_system: bool,
    /// Its points.
    pub points: Vec<PointView>,
    /// Its closed months, the newest first.
    pub months: Vec<MonthLine>,
}

/// What a car fed back, or was seen to.
#[derive(Debug, Clone, Serialize)]
pub struct Discharge {
    /// The station.
    pub station: String,
    /// The transaction.
    pub transaction: String,
    /// The point.
    pub evse: String,
    /// When the session ended.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The energy, when it is known.
    pub energy: Option<emob_core::Energy>,
    /// What became of the money; `None` where no signed value supports it.
    pub payment: Option<Payment>,
    /// What is wrong with the signed values.
    pub reasons: Vec<String>,
}

impl From<&Recorded> for Discharge {
    fn from(record: &Recorded) -> Self {
        Self {
            station: record.station.clone(),
            transaction: record.transaction.clone(),
            evse: record.cdr.evse_id.to_string(),
            at: record.cdr.ended_at,
            energy: Some(record.cdr.total_energy),
            payment: Some(record.payment.clone()),
            reasons: Vec::new(),
        }
    }
}

impl From<&Lost> for Discharge {
    fn from(lost: &Lost) -> Self {
        Self {
            station: lost.station.clone(),
            transaction: lost.transaction.clone(),
            evse: lost.evse.to_string(),
            at: lost.until,
            energy: lost.reported,
            payment: None,
            reasons: lost.reasons.clone(),
        }
    }
}

impl FeedBack {
    /// What the car of this transaction fed back, or was seen to.
    pub(crate) fn discharge(&self, key: &Key) -> Option<Discharge> {
        let signed = self.records.get(key).map(Discharge::from);
        signed.or_else(|| self.lost.get(key).map(Discharge::from))
    }
}

/// `GET /v1/csmsd/feed-back`.
#[derive(Debug, Serialize)]
pub struct Overview {
    /// The sites.
    pub sites: Vec<SiteView>,
    /// What was fed back, the newest first.
    pub discharges: Page<Discharge>,
}

/// A settled month.
#[derive(Debug, Clone, Serialize)]
pub struct SettledView {
    /// Which settlement of this month.
    pub revision: usize,
    /// Who.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// Its figures.
    pub figures: Vec<Figure>,
    /// Whether it would come out differently now.
    pub outdated: bool,
}

/// `GET /v1/csmsd/feed-back/{site}/months/{month}`.
#[derive(Debug, Serialize)]
pub struct MonthView {
    /// The site.
    pub site: String,
    /// What people call it.
    pub name: String,
    /// The month.
    pub month: Ym,
    /// The metering concept it is settled under.
    pub metering_concept: Option<MeteringConcept>,
    /// The sessions behind it.
    pub records: usize,
    /// When the grid operator's values were taken in.
    #[serde(with = "time::serde::rfc3339::option")]
    pub grid_at: Option<OffsetDateTime>,
    /// The last settlement.
    pub settled: Option<SettledView>,
    /// What settling it now would give.
    pub figures: Option<Vec<Figure>>,
    /// Why it cannot be settled now.
    pub refused: Option<month::Why>,
}

fn months_of(state: &State, site: &FeedBackSite, now: OffsetDateTime) -> Vec<MonthLine> {
    month::closed(state, site, emob_thg::german_day(now))
        .into_iter()
        .map(|(month, standing)| MonthLine { month, standing })
        .collect()
}

impl<J: Journal> Csmsd<J> {
    fn site_now(&self, state: &State, site: &FeedBackSite, now: OffsetDateTime) -> SiteView {
        let points = site
            .points
            .iter()
            .map(|(station, evse)| {
                let key = state
                    .open_at(station)
                    .find(|(_, open)| open.superseded.is_none())
                    .map(|(key, _)| key);
                let order = key.and_then(|key| lock(&self.feed_back.orders).get(key).copied());
                PointView {
                    station: station.clone(),
                    evse: evse.to_string(),
                    charging: key.is_some(),
                    car: key.and_then(|key| state.feed_back.cars.get(key).cloned()),
                    soc: key
                        .and_then(|key| lock(&self.feed_back.soc).get(key).map(|(soc, _)| *soc)),
                    feeding_back_kw: order.filter(|out| out.until > now).map(|out| out.kw),
                    held: key.and_then(|key| lock(&self.feed_back.held).get(key).copied()),
                }
            })
            .collect();
        SiteView {
            id: site.spec.id.clone(),
            name: site.spec.name.clone(),
            metering_concept: site.spec.metering_concept.clone(),
            plan: state.feed_back.plans.get(&site.spec.id).cloned(),
            own_system: site.spec.plan_token_env.is_some(),
            points,
            months: months_of(state, site, now),
        }
    }

    /// The sites and what was fed back.
    #[must_use]
    pub fn feed_back_overview(&self, offset: u64) -> Overview {
        let now = self.now();
        self.with_state(|state| {
            let held = &state.feed_back;
            let mut discharges: Vec<Discharge> = held
                .records
                .values()
                .map(Discharge::from)
                .chain(held.lost.values().map(Discharge::from))
                .collect();
            discharges.sort_by_key(|discharge| std::cmp::Reverse(discharge.at));
            let total = discharges.len() as u64;
            Overview {
                sites: self
                    .feed_back
                    .all()
                    .map(|site| self.site_now(state, site, now))
                    .collect(),
                discharges: Page::from_offset(discharges.into_iter(), total, offset, ROWS),
            }
        })
    }

    /// One month of a site.
    #[must_use]
    pub fn feed_back_month(&self, id: &str, month: Ym) -> Option<MonthView> {
        let site = self.feed_back.get(id)?;
        let today = emob_thg::german_day(self.now());
        Some(self.with_state(|state| {
            let key = (id.to_owned(), month);
            let last = state
                .feed_back
                .months
                .get(&key)
                .and_then(|settled| settled.last());
            let now = month::settle(state, site, month, today);
            let settled = last.map(|last| SettledView {
                revision: last.revision,
                by: last.by.clone(),
                at: last.at,
                figures: last.figures(),
                outdated: now
                    .as_ref()
                    .map_or(true, |(concept, result, grid, records)| {
                        *concept != last.concept
                            || *result != last.result
                            || *grid != last.grid
                            || *records != last.records
                    }),
            });
            let (figures, records, refused) = match now {
                Ok((_, result, _, records)) => (Some(month::figures(&result)), records.len(), None),
                Err(why) => (None, 0, Some(why)),
            };
            MonthView {
                site: id.to_owned(),
                name: site.spec.name.clone(),
                month,
                metering_concept: site.spec.metering_concept.clone(),
                records,
                grid_at: state.feed_back.grids.get(&key).map(|grid| grid.at),
                settled,
                figures,
                refused,
            }
        }))
    }
}

// --------------------------------------------------------------- the routes

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    #[serde(default)]
    discharges: u64,
}

async fn overview<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    Query(at): Query<Cursor>,
) -> Response {
    Json(csmsd.feed_back_overview(at.discharges)).into_response()
}

impl IntoResponse for plan::Refused {
    fn into_response(self) -> Response {
        let status = match self.why {
            plan::Why::Unknown => StatusCode::NOT_FOUND,
            plan::Why::Journal => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        };
        (status, Json(self)).into_response()
    }
}

impl IntoResponse for month::Why {
    fn into_response(self) -> Response {
        let status = match self {
            Self::Unknown => StatusCode::NOT_FOUND,
            Self::Unchanged | Self::MonthRunning => StatusCode::CONFLICT,
            Self::Journal => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        };
        (status, Json(self)).into_response()
    }
}

fn done<E: IntoResponse>(outcome: Result<(), E>) -> Response {
    match outcome {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(refused) => refused.into_response(),
    }
}

async fn set_plan<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path(id): Path<String>,
    order: Result<Json<plan::Order>, JsonRejection>,
) -> Response {
    match order {
        Ok(Json(order)) => done(csmsd.plan_feed_back(&by, &id, order)),
        Err(rejection) => rejection.into_response(),
    }
}

async fn show_month<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    Path((id, month)): Path<(String, Ym)>,
) -> Response {
    match csmsd.feed_back_month(&id, month) {
        Some(view) => Json(view).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn take_grid<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path((id, month)): Path<(String, Ym)>,
    text: String,
) -> Response {
    done(csmsd.grid_values(&by, &id, month, &text))
}

async fn settle<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path((id, month)): Path<(String, Ym)>,
) -> Response {
    done(csmsd.settle_month(&by, &id, month))
}

async fn file<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    Path((id, month)): Path<(String, Ym)>,
) -> Response {
    let Some(site) = csmsd.feed_back.get(&id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let text = csmsd.with_state(|state| {
        Some(
            state
                .feed_back
                .months
                .get(&(id.clone(), month))?
                .last()?
                .file(&site.spec.name),
        )
    });
    match text {
        Some(text) => {
            let kind = HeaderValue::from_static("text/csv; charset=utf-8");
            ([(header::CONTENT_TYPE, kind)], text).into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

/// The desk's routes.
pub(crate) fn router<J: Journal>(csmsd: Shared<J>, operators: Operators) -> axum::Router {
    let reads = axum::Router::new()
        .route("/v1/csmsd/feed-back", get(overview::<J>))
        .route(
            "/v1/csmsd/feed-back/{site}/months/{month}",
            get(show_month::<J>),
        )
        .route(
            "/v1/csmsd/feed-back/{site}/months/{month}/file",
            get(file::<J>),
        )
        .with_state(Arc::clone(&csmsd));
    let steers = axum::Router::new()
        .route("/v1/csmsd/feed-back/{site}/plan", put(set_plan::<J>))
        .with_state(Arc::clone(&csmsd));
    let settles = axum::Router::new()
        .route(
            "/v1/csmsd/feed-back/{site}/months/{month}/grid",
            put(take_grid::<J>).layer(DefaultBodyLimit::max(month::LARGEST)),
        )
        .route(
            "/v1/csmsd/feed-back/{site}/months/{month}/settle",
            post(settle::<J>),
        )
        .with_state(csmsd);
    emob_service::serve::operator_only(reads, operators.clone())
        .merge(emob_service::serve::operator_write(
            steers,
            operators.clone(),
        ))
        .merge(emob_service::serve::finance_or_write(settles, operators))
}

async fn own_view<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let Some(site) = emob_service::serve::bearer(&headers)
        .and_then(|token| csmsd.feed_back.admitted(&id, token))
    else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let now = csmsd.now();
    Json(csmsd.with_state(|state| csmsd.site_now(state, site, now))).into_response()
}

async fn own_plan<J: Journal>(
    Extract(csmsd): Extract<Shared<J>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    order: Result<Json<plan::Order>, JsonRejection>,
) -> Response {
    // Before the body is looked at: a stranger learns nothing about the format.
    let admitted = emob_service::serve::bearer(&headers)
        .is_some_and(|token| csmsd.feed_back.admitted(&id, token).is_some());
    if !admitted {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let by = Actor::Service(format!("feed-back:{id}"));
    match order {
        Ok(Json(order)) => done(csmsd.plan_feed_back(&by, &id, order)),
        Err(rejection) => rejection.into_response(),
    }
}

/// What a site's own energy management system may do, behind the site's token.
pub fn own_router<J: Journal>(csmsd: Shared<J>) -> axum::Router {
    axum::Router::new()
        .route(
            "/v1/csmsd/feed-back-plans/{site}",
            get(own_view::<J>).put(own_plan::<J>),
        )
        .with_state(csmsd)
}
