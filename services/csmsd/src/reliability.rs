//! The month report and its publication (spec 018).
//!
//! # For staff
//!
//! `GET /v1/csmsd/reliability/{month}` answers the month's
//! [`Report`] folded to the journal's
//! current head, the public projection a publication would show, and the
//! digest of that projection. Behind the operators.
//!
//! # Published once
//!
//! `POST /v1/csmsd/reliability/{month}/publish` takes the digest the operator
//! reviewed. It publishes only a closed month with a figure, and only when the
//! projection is still the one reviewed: a late refusal makes the review stale
//! and the answer says so. The JSON and both HTML pages are built then and
//! journalled with the operator's name. A repeat, or a second operator a moment
//! later, gets the recorded publication: one month has one public snapshot,
//! whatever is folded afterwards.
//!
//! # For everyone
//!
//! `GET /reliability` lists the published months; `/reliability/{month}` and
//! `/reliability/{month}.json` serve the recorded bytes. The page carries its
//! own stylesheet and no script, so it opens offline.

use std::fmt::Write as _;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State as Extract};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use emob_service::Actor;
use emob_service::journal::Journal;
use emob_service::ui::{self, Lang, escape};
use emob_session::reliability::{Cut, Month, Public, Report, Unavailable, Withheld};
use emob_session::success::Cause;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::Csmsd;
use crate::journal::Event;

/// A month as it was published: who, when, from which cut, and the bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publication {
    /// The operator who confirmed it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// The journal prefix it was folded from.
    pub cut: Cut,
    /// The digest the operator reviewed.
    pub review: String,
    /// The public JSON.
    pub json: String,
    /// The German page.
    pub html_de: String,
    /// The English page.
    pub html_en: String,
}

/// What the staff read answers.
#[derive(Debug, Serialize)]
pub struct Review {
    /// The month, for staff.
    pub report: Report,
    /// What a publication would show.
    pub public: Public,
    /// The digest a confirmation names.
    pub review: String,
    /// When it was published, if it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published: Option<Published>,
}

/// A publication, as staff see it.
#[derive(Debug, Serialize)]
pub struct Published {
    /// Who confirmed it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// The digest that was published; differs from [`Review::review`] when
    /// the month was revised afterwards.
    pub review: String,
}

/// Why a month was not published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
    /// `open`, `unavailable` or `stale`.
    pub refused: &'static str,
    /// The sentence beside it.
    pub reason: String,
    /// The digest to review now, when stale.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
}

/// The digest of a projection: what the operator saw is what is published.
fn digest(json: &str) -> String {
    hex::encode(Sha256::digest(json.as_bytes()))
}

fn json_of(public: &Public) -> String {
    serde_json::to_string_pretty(public).unwrap_or_default()
}

impl<J: Journal> Csmsd<J> {
    /// The month's report, folded to the journal's head, with its projection.
    #[must_use]
    pub fn review(&self, month: Month) -> Review {
        let now = self.now();
        let guard = crate::lock(&self.folded);
        let report = report_of(guard.state(), guard.journal(), month, now);
        let public = report.public();
        let published = guard.state().published.get(&month).map(|p| Published {
            by: p.by.clone(),
            at: p.at,
            review: p.review.clone(),
        });
        Review {
            review: digest(&json_of(&public)),
            report,
            public,
            published,
        }
    }

    /// Publish `month`, as `by`, if its projection is still `reviewed`.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] for an open month, one without a figure, or a stale
    /// review; `Err(None)` when the journal refused the fact.
    pub fn publish(
        &self,
        by: &Actor,
        month: Month,
        reviewed: &str,
    ) -> Result<Publication, Option<Refusal>> {
        let now = self.now();
        let mut guard = crate::lock(&self.folded);
        if let Some(done) = guard.state().published.get(&month) {
            return Ok(done.clone());
        }
        let report = report_of(guard.state(), guard.journal(), month, now);
        if !report.coverage.closed {
            return Err(Some(Refusal {
                refused: "open",
                reason: format!("{month} has not ended in {}", report.zone),
                review: None,
            }));
        }
        if let Some(why) = report.unavailable {
            return Err(Some(Refusal {
                refused: "unavailable",
                reason: format!(
                    "{month} has no figure to publish: {}",
                    unavailable(Lang::En, why)
                ),
                review: None,
            }));
        }
        let public = report.public();
        let json = json_of(&public);
        let review = digest(&json);
        if review != reviewed {
            return Err(Some(Refusal {
                refused: "stale",
                reason: format!("{month} changed since it was reviewed; review it again"),
                review: Some(review),
            }));
        }
        let publication = Publication {
            by: by.to_string(),
            at: now,
            cut: report.cut,
            review,
            html_de: page(&public, Lang::De),
            html_en: page(&public, Lang::En),
            json,
        };
        guard
            .record(
                by,
                Event::ReliabilityPublished {
                    month,
                    publication: publication.clone(),
                },
            )
            .map_err(|error| {
                tracing::error!(%error, "the journal refused a publication");
                None
            })?;
        tracing::info!(%month, by = %by, "reliability month published");
        Ok(publication)
    }
}

fn report_of<J: Journal>(
    state: &crate::journal::State,
    journal: &J,
    month: Month,
    now: time::OffsetDateTime,
) -> Report {
    let head = journal
        .head()
        .unwrap_or_else(|_| emob_service::journal::Head::genesis());
    let cut = Cut {
        position: head.position,
        hash: head.hash,
    };
    Report::of(&state.success, month, &state.zone, cut, now)
}

// ---------------------------------------------------------------- the page

const fn unavailable(lang: Lang, why: Unavailable) -> &'static str {
    match why {
        Unavailable::NoOutcome => lang.pick("kein Ladevorgang erfasst", "no session recorded"),
        Unavailable::BeforeRetention => lang.pick(
            "älter als die aufbewahrten Tageswerte",
            "older than the retained daily counts",
        ),
        Unavailable::NotBegun => lang.pick("noch nicht begonnen", "not begun"),
    }
}

/// A failure cause as the page names it.
#[must_use]
pub const fn cause_name(lang: Lang, cause: Cause) -> &'static str {
    match cause {
        Cause::Authorisation => lang.pick("Autorisierung", "Authorisation"),
        Cause::Evidence => lang.pick("Messnachweis", "Metering evidence"),
        Cause::StationFault => lang.pick("Stationsfehler", "Station fault"),
        Cause::Cancelled => lang.pick("Abgebrochen", "Cancelled"),
    }
}

fn month_name(lang: Lang, month: Month) -> String {
    const DE: [&str; 12] = [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ];
    const EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let index = usize::from(u8::from(month.first().month())) - 1;
    let name = match lang {
        Lang::De => DE[index],
        Lang::En => EN[index],
    };
    format!("{name} {}", month.first().year())
}

fn percent(lang: Lang, text: &str) -> String {
    match lang {
        Lang::De => format!("{} %", text.replace('.', ",")),
        Lang::En => format!("{text}%"),
    }
}

/// The public page of one month: self-contained, no script.
#[must_use]
pub fn page(public: &Public, lang: Lang) -> String {
    let month = public.month;
    let name = month_name(lang, month);
    let title = format!(
        "{} · {}",
        lang.pick("Ladeerfolg", "Charging success"),
        escape(&name)
    );
    let mut body = String::new();
    let _ = write!(
        body,
        "<header class=\"bar\"><span class=\"brand\">emob</span><span class=\"where\">{}</span></header>\
         <main class=\"reading\"><h1>{title}</h1>\
         <section class=\"card\" aria-labelledby=\"figure-h\"><h2 id=\"figure-h\" class=\"eyebrow\">{}</h2>",
        lang.pick("Monatsbericht", "Monthly report"),
        lang.pick("Abgerechnete Ladevorgänge", "Sessions that settled"),
    );
    match (&public.percent, public.billed, public.attempted) {
        (Some(figure), Some(billed), Some(attempted)) => {
            let _ = write!(
                body,
                "<p class=\"figure\">{}</p><p>{}</p>",
                percent(lang, figure),
                match lang {
                    Lang::De => format!(
                        "{billed} von {attempted} erfassten Ladevorgängen wurden abgerechnet."
                    ),
                    Lang::En => format!("{billed} of {attempted} recorded sessions settled."),
                }
            );
        }
        _ => {
            let why = match (public.unavailable, public.withheld) {
                (Some(why), _) => unavailable(lang, why).to_owned(),
                (_, Some(Withheld::FewAttempts)) => lang
                    .pick(
                        "Weniger als fünf Ladevorgänge erfasst.",
                        "Fewer than five sessions recorded.",
                    )
                    .to_owned(),
                (_, _) => match (lang, public.attempted) {
                    (Lang::De, Some(n)) => format!(
                        "{n} Ladevorgänge erfasst. Die Quote wird nicht gezeigt, weil sie eine Gruppe unter fünf Ladevorgängen offenlegen würde."
                    ),
                    (Lang::En, Some(n)) => format!(
                        "{n} sessions recorded. The share is not shown because it would reveal a group of fewer than five sessions."
                    ),
                    _ => String::new(),
                },
            };
            let _ = write!(
                body,
                "<p class=\"figure\" aria-hidden=\"true\">–</p><p>{}</p>",
                escape(&why)
            );
        }
    }
    body.push_str("</section>");

    let _ = write!(
        body,
        "<section class=\"card\" aria-labelledby=\"causes-h\"><h2 id=\"causes-h\">{}</h2>",
        lang.pick(
            "Warum Ladevorgänge nicht abgerechnet wurden",
            "Why sessions did not settle"
        )
    );
    if let Some(causes) = &public.causes {
        let _ = write!(
            body,
            "<table class=\"totals\"><thead><tr><th scope=\"col\">{}</th><th scope=\"col\" class=\"num\">{}</th></tr></thead><tbody>",
            lang.pick("Ursache", "Cause"),
            lang.pick("Anzahl", "Count")
        );
        for (cause, count) in causes {
            let _ = write!(
                body,
                "<tr><th scope=\"row\">{}</th><td class=\"num\">{count}</td></tr>",
                cause_name(lang, *cause)
            );
        }
        body.push_str("</tbody></table>");
    } else {
        let _ = write!(
            body,
            "<p>{}</p>",
            lang.pick(
                "Nicht gezeigt: eine Ursache beträfe weniger als fünf Ladevorgänge.",
                "Not shown: a cause would cover fewer than five sessions."
            )
        );
    }
    body.push_str("</section>");

    let (from, to) = (rfc3339(public.from), rfc3339(public.to));
    let (first, last) = (lang.date(month.first()), lang.date(month.last()));
    let _ = write!(
        body,
        "<section class=\"card\" aria-labelledby=\"method-h\"><h2 id=\"method-h\">{}</h2><dl class=\"kv\">\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd><time datetime=\"{from}\">{first}</time> – <time datetime=\"{to}\">{last}</time> ({} {}, {})</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd><code>{}</code>, <code>{}</code></dd></dl>\
         <p><a href=\"{month}.json\">{}</a></p></section></main>",
        lang.pick("So wird gezählt", "How it is counted"),
        lang.pick("Gezählt", "Counted"),
        lang.pick(
            "Jeder erfasste Ladevorgang, der abgerechnet oder endgültig abgelehnt wurde. Abgerechnet ist, wessen Datensatz die Eichrechtsprüfung bestand.",
            "Every recorded session that settled or was finally refused. A session settled when its record passed the metering-law check."
        ),
        lang.pick("Zeitraum", "Period"),
        public.hours,
        lang.pick("Stunden", "hours"),
        escape(&public.zone),
        lang.pick("Nicht gezählt", "Not counted"),
        lang.pick(
            "Versuche, die das Backend nie erreichten. Diese Zahl ist keine Verfügbarkeit und keine Erfolgsquote aus Fahrersicht.",
            "Attempts that never reached the backend. This is not uptime and not a driver success rate."
        ),
        lang.pick("Gerundet", "Rounded"),
        lang.pick("auf eine Nachkommastelle, kaufmännisch zur geraden Ziffer", "to one decimal, half to even"),
        lang.pick("Methode und Offenlegung", "Method and disclosure"),
        escape(public.method),
        escape(public.policy),
        lang.pick("Die Zahlen als JSON", "The figures as JSON"),
    );

    format!(
        "<!doctype html><html lang=\"{tag}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <title>{title}</title><meta name=\"description\" content=\"{description}\">\
         <style>{css}</style></head><body>{body}</body></html>",
        tag = lang.tag(),
        description = escape(&match lang {
            Lang::De => format!("Anteil der abgerechneten Ladevorgänge im {name}, mit Zählweise."),
            Lang::En => format!(
                "Share of charging sessions that settled in {name}, with the counting method."
            ),
        }),
        css = ui::STYLESHEET,
    )
}

fn rfc3339(at: time::OffsetDateTime) -> String {
    at.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

// ---------------------------------------------------------------- routes

fn bad_month(error: &emob_session::reliability::BadMonth) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(crate::registry::Refusal {
            field: "month".to_owned(),
            reason: error.to_string(),
        }),
    )
        .into_response()
}

/// `GET /v1/csmsd/reliability/{month}`.
pub(crate) async fn staff<J: Journal>(
    Extract((csmsd, _)): Extract<crate::read::Shared<J>>,
    Path(month): Path<String>,
) -> Response {
    match month.parse() {
        Ok(month) => Json(csmsd.review(month)).into_response(),
        Err(error) => bad_month(&error),
    }
}

/// What a confirmation names.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Confirm {
    review: String,
}

/// `POST /v1/csmsd/reliability/{month}/publish`.
pub(crate) async fn publish<J: Journal>(
    Extract((csmsd, _)): Extract<crate::read::Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path(month): Path<String>,
    body: Result<Json<Confirm>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let month: Month = match month.parse() {
        Ok(month) => month,
        Err(error) => return bad_month(&error),
    };
    let Ok(Json(confirm)) = body else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    match csmsd.publish(&by, month, &confirm.review) {
        Ok(publication) => Json(Published {
            by: publication.by,
            at: publication.at,
            review: publication.review,
        })
        .into_response(),
        Err(Some(refusal)) => (StatusCode::CONFLICT, Json(refusal)).into_response(),
        Err(None) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
    }
}

#[derive(Deserialize)]
struct LangQuery {
    lang: Option<String>,
}

/// The policy a public page is served under: its own stylesheet, nothing else.
const PUBLIC_CSP: &str = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

fn public_response(body: String, kind: &'static str) -> Response {
    let mut response = ui::hardened(
        (
            [(header::CONTENT_TYPE, HeaderValue::from_static(kind))],
            body,
        )
            .into_response(),
        PUBLIC_CSP,
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    response
}

/// `GET /reliability/{month}` and `/reliability/{month}.json`.
async fn public_month<J: Journal>(
    Extract(csmsd): Extract<Arc<Csmsd<J>>>,
    Path(file): Path<String>,
    Query(query): Query<LangQuery>,
    headers: axum::http::HeaderMap,
) -> Response {
    let (name, json) = file
        .strip_suffix(".json")
        .map_or((file.as_str(), false), |name| (name, true));
    let Ok(month) = name.parse::<Month>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(publication) = csmsd.with_state(|state| state.published.get(&month).cloned()) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if json {
        return public_response(publication.json, "application/json");
    }
    let lang = Lang::negotiate(
        query.lang.as_deref(),
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
    );
    let html = match lang {
        Lang::De => publication.html_de,
        Lang::En => publication.html_en,
    };
    public_response(html, "text/html; charset=utf-8")
}

/// `GET /reliability`: the published months, newest first.
async fn public_index<J: Journal>(
    Extract(csmsd): Extract<Arc<Csmsd<J>>>,
    Query(query): Query<LangQuery>,
    headers: axum::http::HeaderMap,
) -> Response {
    let lang = Lang::negotiate(
        query.lang.as_deref(),
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|v| v.to_str().ok()),
    );
    let months: Vec<Month> =
        csmsd.with_state(|state| state.published.keys().rev().copied().collect());
    let title = lang.pick("Ladeerfolg je Monat", "Charging success by month");
    let mut list = String::new();
    for month in &months {
        let _ = write!(
            list,
            "<li><a href=\"/reliability/{month}?lang={}\">{}</a> · <a href=\"/reliability/{month}.json\">JSON</a></li>",
            lang.tag(),
            escape(&month_name(lang, *month))
        );
    }
    if months.is_empty() {
        let _ = write!(
            list,
            "<li>{}</li>",
            lang.pick("Noch kein Monat veröffentlicht.", "No month published yet.")
        );
    }
    public_response(
        format!(
            "<!doctype html><html lang=\"{}\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{title}</title>\
             <style>{}</style></head><body><header class=\"bar\"><span class=\"brand\">emob</span></header><main class=\"reading\"><h1>{title}</h1><ul>{list}</ul></main></body></html>",
            lang.tag(),
            ui::STYLESHEET
        ),
        "text/html; charset=utf-8",
    )
}

/// The public routes: anyone may read what was published.
pub fn router<J: Journal>(csmsd: Arc<Csmsd<J>>) -> axum::Router {
    axum::Router::new()
        .route("/reliability", axum::routing::get(public_index::<J>))
        .route("/reliability/{file}", axum::routing::get(public_month::<J>))
        .with_state(csmsd)
}

#[cfg(test)]
mod tests {
    use emob_service::journal::Memory;
    use time::macros::datetime;

    use super::*;
    use crate::Outcome;
    use crate::authorize::{Answer, Authorize};

    struct Nobody;

    impl Authorize for Nobody {
        fn ask<'a>(
            &'a self,
            _: &'a str,
            _: Option<&'a emob_core::EvseId>,
        ) -> std::pin::Pin<Box<dyn Future<Output = Answer> + Send + 'a>> {
            Box::pin(async { Answer::invalid("nobody") })
        }
    }

    fn csmsd() -> Csmsd<Memory> {
        Csmsd::open(
            emob_core::PartyId::new("DE", "ABC").unwrap(),
            emob_eichrecht::KeyRegistry::new(),
            Arc::new(Nobody),
            Memory::new(),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("http://localhost", "test").unwrap(),
                "csmsd",
            ),
        )
        .unwrap()
        .with_clock(Arc::new(|| datetime!(2026-11-02 09:00 UTC)))
    }

    fn refuse(csmsd: &Csmsd<Memory>, transaction: u32, at: time::OffsetDateTime) {
        csmsd
            .record(
                &Actor::Station("CP-1".into()),
                Event::Noted {
                    closes: Some(("CP-1".into(), transaction.to_string())),
                    outcome: Outcome::Refused {
                        identity: "CP-1".into(),
                        transaction: transaction.to_string(),
                        reasons: vec!["record 2: the signature does not verify".into()],
                        findings: Vec::new(),
                    },
                    at,
                },
            )
            .unwrap();
    }

    const OCTOBER: &str = "2026-10";

    // 018-a-reliability-report/SR-030
    // 018-a-reliability-report/SR-032
    #[test]
    fn a_month_is_published_once_from_the_projection_the_operator_reviewed() {
        let csmsd = csmsd();
        // 22:30 UTC on 30 September is already October in Berlin.
        refuse(&csmsd, 1, datetime!(2026-09-30 22:30 UTC));
        for n in 2..=6 {
            refuse(&csmsd, n, datetime!(2026-10-25 01:30 UTC));
        }
        let october: Month = OCTOBER.parse().unwrap();
        let anna = Actor::Operator("anna".into());
        let review = csmsd.review(october);
        assert_eq!(review.report.estate.attempted, 6);
        assert_eq!(review.report.hours, 745);
        assert_eq!(review.public.percent.as_deref(), Some("0.0"));
        assert!(review.published.is_none());

        let stale = csmsd
            .publish(&anna, october, "not-what-was-shown")
            .unwrap_err()
            .unwrap();
        assert_eq!(stale.refused, "stale");
        assert_eq!(stale.review.as_deref(), Some(review.review.as_str()));
        let open = csmsd
            .publish(&anna, october.next(), &review.review)
            .unwrap_err()
            .unwrap();
        assert_eq!(open.refused, "open");
        let empty = csmsd
            .publish(&anna, october.previous(), &review.review)
            .unwrap_err()
            .unwrap();
        assert_eq!(empty.refused, "unavailable");

        let first = csmsd.publish(&anna, october, &review.review).unwrap();
        assert_eq!(first.by, "operator:anna");
        // A late refusal revises the staff report, never the published month.
        refuse(&csmsd, 7, datetime!(2026-10-31 12:00 UTC));
        let revised = csmsd.review(october);
        assert_eq!(revised.report.estate.attempted, 7);
        assert_ne!(revised.review, first.review);
        assert_eq!(revised.published.as_ref().unwrap().review, first.review);
        let again = csmsd
            .publish(&Actor::Operator("ben".into()), october, &revised.review)
            .unwrap();
        assert_eq!(again, first, "the first publication stands");
    }

    // 018-a-reliability-report/SR-031
    #[test]
    fn the_public_bytes_name_no_point_no_cut_and_run_no_script() {
        let csmsd = csmsd();
        for n in 1..=6 {
            refuse(&csmsd, n, datetime!(2026-10-10 10:00 UTC));
        }
        let october: Month = OCTOBER.parse().unwrap();
        let review = csmsd.review(october);
        let published = csmsd
            .publish(&Actor::Operator("anna".into()), october, &review.review)
            .unwrap();
        for bytes in [&published.json, &published.html_de, &published.html_en] {
            assert!(!bytes.contains("CP-1"), "no point");
            assert!(!bytes.contains(&published.cut.hash), "no cut");
            assert!(!bytes.contains("anna"), "no operator");
            assert!(!bytes.contains("<script"), "no script");
            assert!(!bytes.contains("<link"), "no external stylesheet");
        }
        assert!(published.html_de.contains("Oktober 2026"));
        assert!(published.html_de.contains("0,0 %"));
        assert!(
            published
                .html_en
                .contains("0 of 6 recorded sessions settled")
        );
        let json: serde_json::Value = serde_json::from_str(&published.json).unwrap();
        assert_eq!(json["percent"], "0.0");
        assert_eq!(json["policy"], emob_session::reliability::POLICY);
    }

    // 018-a-reliability-report/SR-031
    #[tokio::test]
    async fn anyone_reads_the_recorded_bytes_and_nothing_unpublished() {
        use tower_service::Service as _;

        let csmsd = Arc::new(csmsd());
        for n in 1..=6 {
            refuse(&csmsd, n, datetime!(2026-10-10 10:00 UTC));
        }
        let october: Month = OCTOBER.parse().unwrap();
        let review = csmsd.review(october);
        let published = csmsd
            .publish(&Actor::Operator("anna".into()), october, &review.review)
            .unwrap();
        let mut app = router(Arc::clone(&csmsd));
        let mut get = async |uri: &str| {
            let response = app
                .call(
                    axum::http::Request::get(uri)
                        .body(axum::body::Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let csp = response
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .map(|v| v.to_str().unwrap().to_owned());
            let body = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, csp, String::from_utf8(body.to_vec()).unwrap())
        };
        let (status, csp, json) = get("/reliability/2026-10.json").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(json, published.json);
        assert!(csp.unwrap().contains("default-src 'none'"));
        let (_, _, html) = get("/reliability/2026-10?lang=en").await;
        assert_eq!(html, published.html_en);
        let (_, _, index) = get("/reliability?lang=en").await;
        assert!(index.contains("href=\"/reliability/2026-10?lang=en\""));
        for missing in [
            "/reliability/2026-09",
            "/reliability/2026-11.json",
            "/reliability/x.json",
        ] {
            assert_eq!(get(missing).await.0, StatusCode::NOT_FOUND, "{missing}");
        }
    }
}
