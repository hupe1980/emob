//! One month's charging success rate, for staff, and its publication (spec 018).
//!
//! `csmsd` computes and publishes; the desk shows and asks. It shows the figure
//! beside its fraction, the causes, every point, what the counts do and do not
//! speak for, and the exact public projection a publication would show. A
//! publication carries the digest of that projection, so what the operator saw
//! is what is published, or `csmsd` answers that the month changed.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use emob_session::reliability::{Month, Public, Unavailable, Withheld};
use emob_session::success::{Cause, Rate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::Page;
use crate::api::{Answer, Body, Params, Problem, Text, Writer, at};
use crate::fetch::Why;
use crate::heute::{Failed, RateView, cause_name};

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/reliability", get(index))
        .route("/reliability/{month}/publish", post(publish))
}

/// `csmsd`'s answer for one month.
#[derive(Debug, Deserialize)]
struct Computed {
    report: Report,
    public: Public,
    #[serde(rename = "review")]
    digest: String,
    #[serde(default)]
    published: Option<Record>,
}

#[derive(Debug, Deserialize)]
struct Report {
    zone: String,
    method: String,
    #[serde(with = "time::serde::rfc3339")]
    from: time::OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    to: time::OffsetDateTime,
    hours: i64,
    cut: Cut,
    estate: Rate,
    percent: Option<String>,
    unavailable: Option<Unavailable>,
    points: Vec<Point>,
    coverage: Coverage,
    external: Vec<External>,
}

#[derive(Debug, Deserialize)]
struct Cut {
    position: u64,
}

#[derive(Debug, Deserialize)]
struct Point {
    #[serde(rename = "point")]
    identity: String,
    rate: Rate,
    percent: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Coverage {
    days_with_outcomes: u32,
    days: u32,
    closed: bool,
}

/// A figure another method would give, and what it would need.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct External {
    /// The method.
    pub method: String,
    /// What is missing.
    pub missing: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Record {
    by: String,
    #[serde(with = "time::serde::rfc3339")]
    at: time::OffsetDateTime,
    review: String,
}

/// `GET /api/reliability?month=YYYY-MM`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Reliability {
    /// The month shown.
    pub month: String,
    /// The one before it.
    pub previous: String,
    /// The one after it.
    pub next: String,
    /// Its first instant.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub from: time::OffsetDateTime,
    /// The first instant after it.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub to: time::OffsetDateTime,
    /// Its length: a month with a clock change is not a multiple of 24.
    pub hours: i64,
    /// In which zone.
    pub zone: String,
    /// How it was computed.
    pub method: String,
    /// The journal position it was computed at.
    pub position: u64,
    /// The figure, or none.
    pub percent: Option<String>,
    /// What it is made of.
    pub estate: RateView,
    /// Why there is no figure.
    #[schemars(with = "Option<String>")]
    pub unavailable: Option<Unavailable>,
    /// Every point, weakest first.
    pub points: Vec<PointShare>,
    /// Days with a session.
    pub days_with_outcomes: u32,
    /// Days in the month.
    pub days: u32,
    /// The month is over.
    pub closed: bool,
    /// Figures of other methods that are not computed, and what they miss.
    pub external: Vec<External>,
    /// What a publication would show.
    pub public: PublicShare,
    /// The reference to publish with.
    pub review: String,
    /// The publication.
    pub published: Option<Publication>,
}

/// One point's month.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PointShare {
    /// The station.
    pub identity: String,
    /// Sessions attempted.
    pub attempted: u64,
    /// Sessions billed.
    pub billed: u64,
    /// The figure.
    pub percent: Option<String>,
}

/// The public projection. `None` is withheld.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PublicShare {
    /// Sessions attempted.
    pub attempted: Option<u64>,
    /// The figure.
    pub percent: Option<String>,
    /// Why the others failed.
    pub causes: Option<Vec<Failed>>,
    /// Why something is withheld.
    #[schemars(with = "Option<String>")]
    pub withheld: Option<Withheld>,
}

/// The publication of a month.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Publication {
    /// Who published it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
    /// It shows what the figures above say; sessions may have arrived since.
    pub current: bool,
    /// Where it is read.
    pub page: Option<String>,
}

fn view(computed: Computed, month: Month, public_url: &str) -> Reliability {
    let Computed {
        mut report,
        public,
        digest,
        published,
    } = computed;
    report.points.sort_by(|a, b| {
        (u128::from(a.rate.billed) * u128::from(b.rate.attempted))
            .cmp(&(u128::from(b.rate.billed) * u128::from(a.rate.attempted)))
            .then(b.rate.attempted.cmp(&a.rate.attempted))
            .then(a.identity.cmp(&b.identity))
    });
    Reliability {
        month: month.to_string(),
        previous: month.previous().to_string(),
        next: month.next().to_string(),
        from: report.from,
        to: report.to,
        hours: report.hours,
        zone: report.zone,
        method: report.method,
        position: report.cut.position,
        percent: report.percent,
        estate: RateView::from(&report.estate),
        unavailable: report.unavailable,
        points: report
            .points
            .into_iter()
            .map(|point| PointShare {
                identity: point.identity,
                attempted: point.rate.attempted,
                billed: point.rate.billed,
                percent: point.percent,
            })
            .collect(),
        days_with_outcomes: report.coverage.days_with_outcomes,
        days: report.coverage.days,
        closed: report.coverage.closed,
        external: report.external,
        public: PublicShare {
            attempted: public.attempted,
            percent: public.percent,
            causes: public.causes.map(|causes| {
                causes
                    .into_iter()
                    .map(|(cause, count)| Failed {
                        cause: cause_name(cause),
                        by_driver: matches!(cause, Cause::Cancelled),
                        count,
                    })
                    .collect()
            }),
            withheld: public.withheld,
        },
        published: published.map(|record| Publication {
            current: record.review == digest,
            by: record.by,
            at: record.at,
            page: (!public_url.is_empty())
                .then(|| at(public_url, &format!("/reliability/{month}"))),
        }),
        review: digest,
    }
}

#[derive(Deserialize)]
struct Asked {
    month: Option<String>,
}

/// The month asked for, else the last closed one.
async fn index(State(desk): State<Arc<Page>>, Params(asked): Params<Asked>) -> Answer<Reliability> {
    let month = match asked.month {
        Some(month) => month.parse::<Month>().map_err(|_| Problem::invalid())?,
        None => Month::of(desk.zone.local((desk.clock)()).date).previous(),
    };
    let url = at(&desk.csmsd, &format!("/v1/csmsd/reliability/{month}"));
    let computed = desk
        .reader
        .fetch::<Computed>(&url)
        .await
        .map_err(|why| Problem::read("csmsd", why))?;
    Ok(Json(view(computed, month, &desk.receipts)))
}

/// The digest of what was seen.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Seen {
    review: String,
}

async fn publish(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Path(month): Path<String>,
    Body(seen): Body<Seen>,
) -> Result<StatusCode, Problem> {
    let month = month.parse::<Month>().map_err(|_| Problem::not_found())?;
    let url = at(
        &desk.csmsd,
        &format!("/v1/csmsd/reliability/{month}/publish"),
    );
    let (status, answer) = desk
        .reader
        .write(
            reqwest::Method::POST,
            &url,
            &operator.token,
            &serde_json::json!(seen),
        )
        .await
        .map_err(|why| Problem::confirmed("csmsd", why))?;
    match (status, answer["refused"].as_str()) {
        (200, _) => Ok(StatusCode::NO_CONTENT),
        (401 | 403, _) => Err(Problem::asked("csmsd", Why::Refused)),
        (_, Some("stale")) => Err(Problem::changed("csmsd")),
        (_, Some("open")) => Err(Problem::refused(
            "csmsd",
            None,
            Text::of(|lang| {
                lang.pick(
                    "Ein laufender Monat wird nicht veröffentlicht.",
                    "A running month is not published.",
                )
            }),
        )),
        (_, Some(_)) => Err(Problem::refused(
            "csmsd",
            None,
            Text::of(|lang| {
                lang.pick(
                    "Für diesen Monat gibt es keine Quote.",
                    "This month has no figure.",
                )
            }),
        )),
        (other, None) => Err(Problem::confirmed("csmsd", Why::Status(other))),
    }
}

#[cfg(test)]
mod tests {
    use emob_session::reliability::{Cut, Report};
    use emob_session::success::{Daily, Ending};
    use time::macros::{date, datetime};

    use super::*;

    /// What `csmsd` answers, built from the same types it serialises.
    fn review(entries: &[(&str, u64, Ending)], published: bool) -> Computed {
        let mut daily = Daily::default();
        for (point, n, ending) in entries {
            for _ in 0..*n {
                daily.record(date!(2026 - 10 - 12), point, *ending);
            }
        }
        let zone = emob_core::TimeZone::new("Europe/Berlin").unwrap();
        let month = "2026-10".parse().unwrap();
        let cut = Cut {
            position: 42,
            hash: "h".into(),
        };
        let report = Report::of(&daily, month, &zone, cut, datetime!(2026-11-02 09:00 UTC));
        let mut json = serde_json::json!({
            "report": report, "public": report.public(), "review": "d1gest",
        });
        if published {
            json["published"] = serde_json::json!({
                "by": "operator:anna", "at": "2026-11-01T08:00:00Z", "review": "older",
            });
        }
        serde_json::from_value(json).unwrap()
    }

    // 018-a-reliability-report/SR-032
    #[test]
    fn staff_see_the_whole_month_weakest_point_first() {
        let month = view(
            review(
                &[
                    ("CP-1", 90, Ending::Billed),
                    ("CP-2", 10, Ending::Failed(Cause::Evidence)),
                ],
                false,
            ),
            "2026-10".parse().unwrap(),
            "https://charge.example",
        );
        assert_eq!(month.percent.as_deref(), Some("90.0"));
        assert_eq!((month.estate.billed, month.estate.attempted), (90, 100));
        assert_eq!(month.hours, 745, "October has 25 hours on one day");
        assert_eq!(month.points[0].identity, "CP-2");
        assert_eq!(
            (month.previous.as_str(), month.next.as_str()),
            ("2026-09", "2026-11")
        );
        assert_eq!(month.review, "d1gest");
        assert!(month.closed && month.published.is_none());
    }

    // 018-a-reliability-report/SR-031
    #[test]
    fn the_preview_withholds_what_is_small_and_a_published_month_links_its_page() {
        let october = "2026-10".parse().unwrap();
        let sparse = view(
            review(
                &[
                    ("CP-1", 19, Ending::Billed),
                    ("CP-1", 1, Ending::Failed(Cause::Evidence)),
                ],
                false,
            ),
            october,
            "",
        );
        assert_eq!(sparse.percent.as_deref(), Some("95.0"), "staff see it");
        assert_eq!(sparse.public.percent, None);
        assert_eq!(sparse.public.withheld, Some(Withheld::SmallOutcome));

        let done = view(
            review(&[("CP-1", 10, Ending::Billed)], true),
            october,
            "https://charge.example/",
        );
        let published = done.published.unwrap();
        assert!(!published.current, "sessions arrived since");
        assert_eq!(
            published.page.as_deref(),
            Some("https://charge.example/reliability/2026-10")
        );
    }
}
