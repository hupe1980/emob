//! Zuverlässigkeit: one month's charging success rate, for staff, and its
//! publication (spec 018).
//!
//! `csmsd` computes and publishes; this page shows and asks. It shows the
//! figure beside its fraction, the causes, every point, what the counts do
//! and do not speak for, and the exact public projection a publication would
//! show. The publish form carries the digest of that projection, so what the
//! operator saw is what is published, or `csmsd` answers that the month
//! changed. Nothing here needs a script.

use std::fmt::Write as _;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Router};
use emob_service::authority::OperatorAccess;
use emob_service::ui::{self, Lang, Status, escape};
use emob_session::reliability::{Month, Public, Unavailable, Withheld};
use emob_session::success::{Cause, Rate};
use serde::Deserialize;

use crate::Page;

pub(super) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/reliability", get(index))
        .route("/reliability/{month}/publish", post(publish))
}

/// `csmsd`'s answer for one month.
#[derive(Debug, Deserialize)]
struct Review {
    report: Report,
    public: Public,
    #[serde(rename = "review")]
    digest: String,
    #[serde(default)]
    published: Option<Published>,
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

#[derive(Debug, Deserialize)]
struct External {
    method: String,
    missing: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct Published {
    by: String,
    #[serde(with = "time::serde::rfc3339")]
    at: time::OffsetDateTime,
    review: String,
}

#[derive(Deserialize)]
struct Params {
    month: Option<String>,
    lang: Option<String>,
    refused: Option<String>,
}

/// The month to show: the one asked for, else the last closed month.
fn month_asked(asked: Option<&str>, today: time::Date) -> Result<Month, String> {
    match asked.filter(|m| !m.is_empty()) {
        Some(text) => text
            .parse()
            .map_err(|error: emob_session::reliability::BadMonth| error.to_string()),
        None => Ok(Month::of(today).previous()),
    }
}

/// `GET /reliability?month=YYYY-MM`.
async fn index(
    Extension(access): Extension<OperatorAccess>,
    State(desk): State<Arc<Page>>,
    Query(params): Query<Params>,
    headers: HeaderMap,
) -> Response {
    let lang = crate::language(params.lang.as_deref(), &headers);
    let today = desk.zone.local((desk.clock)()).date;
    let month = match month_asked(params.month.as_deref(), today) {
        Ok(month) => month,
        Err(reason) => {
            return crate::investigation::with_status(
                crate::investigation::shell(
                    lang,
                    title(lang),
                    &format!("<p role=\"alert\">{}</p>", escape(&reason)),
                ),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
    };
    let url = format!(
        "{}/v1/csmsd/reliability/{month}",
        desk.csmsd.trim_end_matches('/')
    );
    match desk.reader.fetch::<Review>(&url).await {
        Ok(review) => crate::investigation::shell(
            lang,
            title(lang),
            &render(
                &review,
                month,
                &View {
                    lang,
                    zone: &desk.zone,
                    can_publish: access.can_write(),
                    public_base: &desk.receipts,
                    refused: params.refused.as_deref(),
                },
            ),
        ),
        Err(why) => {
            tracing::warn!(why = ?why, "csmsd did not answer for a reliability month");
            crate::investigation::with_status(
                crate::investigation::shell(
                    lang,
                    title(lang),
                    &format!(
                        "<p role=\"alert\">{}</p>",
                        lang.pick(
                            "csmsd antwortet gerade nicht — der Monat lässt sich nicht berechnen.",
                            "csmsd is not answering — the month cannot be computed."
                        )
                    ),
                ),
                StatusCode::BAD_GATEWAY,
            )
        }
    }
}

#[derive(Deserialize)]
struct PublishForm {
    review: String,
}

/// `POST /reliability/{month}/publish`, with the operator's own token.
async fn publish(
    Extension(access): Extension<OperatorAccess>,
    State(desk): State<Arc<Page>>,
    Path(month): Path<String>,
    Query(params): Query<Params>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<PublishForm>,
) -> Response {
    let lang = crate::language(params.lang.as_deref(), &headers);
    let Ok(month) = month.parse::<Month>() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = match crate::writer(&headers, access) {
        Ok(token) => token,
        Err(refusal) => return refusal.into_response(),
    };
    let url = format!(
        "{}/v1/csmsd/reliability/{month}/publish",
        desk.csmsd.trim_end_matches('/')
    );
    let back = |refused: Option<&str>| {
        let mut to = format!("/reliability?month={month}&lang={}", lang.tag());
        if let Some(why) = refused {
            let _ = write!(to, "&refused={why}");
        }
        to.push_str("#publish");
        axum::response::Redirect::to(&to).into_response()
    };
    let body = serde_json::json!({ "review": form.review });
    match desk
        .reader
        .write(reqwest::Method::POST, &url, &token, &body)
        .await
    {
        Ok((200, _)) => back(None),
        // Only the fixed words csmsd uses reach the URL.
        Ok((_, answer)) => back(Some(match answer["refused"].as_str() {
            Some("stale") => "stale",
            Some("open") => "open",
            _ => "unavailable",
        })),
        Err(_) => back(Some("down")),
    }
}

fn title(lang: Lang) -> &'static str {
    lang.pick("Ladeerfolg im Monat", "Monthly charging success")
}

struct View<'a> {
    lang: Lang,
    zone: &'a emob_core::TimeZone,
    can_publish: bool,
    public_base: &'a str,
    refused: Option<&'a str>,
}

fn percent(lang: Lang, text: &str) -> String {
    match lang {
        Lang::De => format!("{} %", text.replace('.', ",")),
        Lang::En => format!("{text}%"),
    }
}

const fn unavailable(lang: Lang, why: Unavailable) -> &'static str {
    match why {
        Unavailable::NoOutcome => lang.pick(
            "Kein Ladevorgang erfasst — keine Quote.",
            "No session recorded — no figure.",
        ),
        Unavailable::BeforeRetention => lang.pick(
            "Älter als die 400 aufbewahrten Tage — nicht mehr berechenbar.",
            "Older than the 400 retained days — no longer computable.",
        ),
        Unavailable::NotBegun => lang.pick(
            "Der Monat hat noch nicht begonnen.",
            "The month has not begun.",
        ),
    }
}

/// The page body for one month.
fn render(review: &Review, month: Month, view: &View<'_>) -> String {
    let mut out = String::new();
    out.push_str(&nav(month, view));
    out.push_str(&figure(review, month, view));
    out.push_str(&causes(review, view));
    out.push_str(&points(review, view));
    out.push_str(&scope(review, view));
    out.push_str(&publication(review, month, view));
    out
}

/// Month navigation: two links and a picker, no script.
fn nav(month: Month, view: &View<'_>) -> String {
    let lang = view.lang;
    let tag = lang.tag();
    let mut out = String::new();
    let _ = write!(
        out,
        "<nav class=\"card-controls\" aria-label=\"{}\">\
         <a href=\"/reliability?month={prev}&amp;lang={tag}\" rel=\"prev\">← {prev}</a>\
         <form method=\"get\" action=\"/reliability\"><input type=\"hidden\" name=\"lang\" value=\"{tag}\">\
         <label>{} <input type=\"month\" name=\"month\" value=\"{month}\" required></label> <button type=\"submit\" class=\"btn ghost\">{}</button></form>\
         <a href=\"/reliability?month={next}&amp;lang={tag}\" rel=\"next\">{next} →</a></nav>",
        lang.pick("Monat wählen", "Choose a month"),
        lang.pick("Monat", "Month"),
        lang.pick("Anzeigen", "Show"),
        prev = month.previous(),
        next = month.next(),
    );
    out
}

/// The figure, or why there is none.
fn figure(review: &Review, month: Month, view: &View<'_>) -> String {
    let lang = view.lang;
    let report = &review.report;
    let mut out = String::new();
    let _ = write!(
        out,
        "<section class=\"card\" aria-labelledby=\"figure-h\"><h2 id=\"figure-h\" class=\"eyebrow\">{month} · {}</h2>",
        lang.pick(
            "Abgerechnet von allen erfassten Ladevorgängen",
            "Settled of all recorded sessions"
        )
    );
    match (&report.percent, report.unavailable) {
        (Some(figure), _) => {
            let _ = write!(
                out,
                "<p class=\"figure\">{}</p><p>{}</p>",
                percent(lang, figure),
                match lang {
                    Lang::De => format!(
                        "{} von {} · halbe Werte zur geraden Ziffer gerundet",
                        report.estate.billed, report.estate.attempted
                    ),
                    Lang::En => format!(
                        "{} of {} · rounded half to even",
                        report.estate.billed, report.estate.attempted
                    ),
                }
            );
        }
        (None, Some(why)) => {
            let _ = write!(
                out,
                "<p class=\"figure\" aria-hidden=\"true\">–</p><p>{}</p>",
                unavailable(lang, why)
            );
        }
        (None, None) => {}
    }
    if !report.coverage.closed && report.unavailable != Some(Unavailable::NotBegun) {
        let _ = write!(
            out,
            "<p class=\"callout\" data-status=\"info\">{}{}</p>",
            ui::icon(Status::Info.icon()),
            lang.pick(
                "Der Monat läuft noch: die Zahlen ändern sich bis zu seinem Ende.",
                "The month is still running: the figures change until it ends."
            )
        );
    }
    out.push_str("</section>");
    out
}

/// Why sessions did not settle.
fn causes(review: &Review, view: &View<'_>) -> String {
    let lang = view.lang;
    let report = &review.report;
    let tag = lang.tag();
    let mut out = String::new();
    if report.estate.attempted > report.estate.billed {
        let _ = write!(
            out,
            "<section class=\"card\" aria-labelledby=\"causes-h\"><h2 id=\"causes-h\">{}</h2><table class=\"totals\"><thead><tr><th scope=\"col\">{}</th><th scope=\"col\" class=\"num\">{}</th></tr></thead><tbody>",
            lang.pick("Warum nicht abgerechnet", "Why not settled"),
            lang.pick("Ursache", "Cause"),
            lang.pick("Anzahl", "Count")
        );
        for cause in Cause::ALL {
            let count = report.estate.failed_by(cause);
            if count > 0 {
                let _ = write!(
                    out,
                    "<tr><th scope=\"row\">{}</th><td class=\"num\">{count}</td></tr>",
                    crate::heute::cause_name(lang, cause)
                );
            }
        }
        let _ = write!(
            out,
            "</tbody></table><p class=\"more\"><a href=\"/?lang={tag}#refused\">{}</a></p></section>",
            lang.pick(
                "Abgelehnte Ladevorgänge untersuchen",
                "Investigate refused sessions"
            )
        );
    }
    out
}

/// Every point, weakest first.
fn points(review: &Review, view: &View<'_>) -> String {
    let lang = view.lang;
    let report = &review.report;
    let tag = lang.tag();
    let mut out = String::new();
    if !report.points.is_empty() {
        let mut points: Vec<&Point> = report.points.iter().collect();
        points.sort_by(|a, b| {
            (u128::from(a.rate.billed) * u128::from(b.rate.attempted))
                .cmp(&(u128::from(b.rate.billed) * u128::from(a.rate.attempted)))
                .then(b.rate.attempted.cmp(&a.rate.attempted))
                .then(a.identity.cmp(&b.identity))
        });
        let _ = write!(
            out,
            "<section class=\"card\" aria-labelledby=\"points-h\"><h2 id=\"points-h\">{}</h2><table class=\"totals\"><thead><tr>\
             <th scope=\"col\">{}</th><th scope=\"col\" class=\"num\">{}</th><th scope=\"col\" class=\"num\">{}</th></tr></thead><tbody>",
            lang.pick("Ladepunkte, schwächste zuerst", "Points, weakest first"),
            lang.pick("Ladepunkt", "Point"),
            lang.pick("Abgerechnet / erfasst", "Settled / recorded"),
            lang.pick("Quote", "Share"),
        );
        for point in points {
            let _ = write!(
                out,
                "<tr><th scope=\"row\"><a href=\"{}?lang={tag}\">{}</a></th><td class=\"num\">{} / {}</td><td class=\"num\">{}</td></tr>",
                escape(&crate::station::href(&point.identity)),
                escape(&point.identity),
                point.rate.billed,
                point.rate.attempted,
                point
                    .percent
                    .as_deref()
                    .map(|p| percent(lang, p))
                    .unwrap_or_default()
            );
        }
        out.push_str("</tbody></table></section>");
    }
    out
}

/// What the counts speak for.
fn scope(review: &Review, view: &View<'_>) -> String {
    let lang = view.lang;
    let report = &review.report;
    let mut out = String::new();
    let moment = |at| crate::investigation::moment(at, view.zone, lang);
    let _ = write!(
        out,
        "<section class=\"card\" aria-labelledby=\"scope-h\"><h2 id=\"scope-h\">{}</h2><dl class=\"kv\">\
         <dt>{}</dt><dd>{} – {} ({} {}, {})</dd>\
         <dt>{}</dt><dd>{} / {}</dd>\
         <dt>{}</dt><dd>{}</dd>\
         <dt>{}</dt><dd><code>{}</code> · {} {}</dd>\
         <dt>{}</dt><dd>{}</dd></dl></section>",
        lang.pick("Was die Zahl aussagt", "What the figure speaks for"),
        lang.pick("Zeitraum", "Period"),
        moment(report.from),
        moment(report.to),
        report.hours,
        lang.pick("Stunden", "hours"),
        escape(&report.zone),
        lang.pick("Tage mit Ladevorgängen", "Days with sessions"),
        report.coverage.days_with_outcomes,
        report.coverage.days,
        lang.pick("Nicht erfasst", "Not recorded"),
        lang.pick(
            "Versuche, die das Backend nie erreichten. Ob jede Station erreichbar war, weiß das Journal nicht.",
            "Attempts that never reached the backend. The journal cannot tell whether every station was reachable."
        ),
        lang.pick("Methode", "Method"),
        escape(&report.method),
        lang.pick("Journalstand", "journal position"),
        report.cut.position,
        lang.pick("Nicht berechnet", "Not computed"),
        report
            .external
            .iter()
            .map(|e| format!(
                "<code>{}</code> — {} {}",
                escape(&e.method),
                lang.pick("fehlt:", "missing:"),
                escape(&e.missing.join(", "))
            ))
            .collect::<Vec<_>>()
            .join("<br>"),
    );
    out
}

/// Why the last confirmation was not published, from the fixed word.
fn refusal(lang: Lang, refused: &str) -> &'static str {
    match refused {
        "stale" => lang.pick(
            "Der Monat hat sich seit der Ansicht geändert. Prüfen Sie die neuen Zahlen und veröffentlichen Sie erneut.",
            "The month changed since you looked at it. Check the new figures and publish again.",
        ),
        "open" => lang.pick(
            "Ein laufender Monat wird nicht veröffentlicht.",
            "A running month is not published.",
        ),
        "down" => lang.pick("csmsd antwortet nicht.", "csmsd is not answering."),
        _ => lang.pick("Für diesen Monat gibt es keine Quote.", "This month has no figure."),
    }
}

/// Why the public preview shows less.
const fn withheld_note(lang: Lang, withheld: Withheld) -> &'static str {
    match withheld {
        Withheld::FewAttempts => lang.pick(
            "Weniger als fünf Ladevorgänge: nur der Monat erscheint.",
            "Fewer than five sessions: only the month appears.",
        ),
        Withheld::SmallOutcome => lang.pick(
            "Abgerechnet oder nicht abgerechnet betrifft weniger als fünf: nur die Zahl der Ladevorgänge erscheint.",
            "Settled or not settled covers fewer than five: only the session count appears.",
        ),
        Withheld::SmallCause => lang.pick(
            "Eine Ursache betrifft weniger als fünf: keine Ursache erscheint.",
            "A cause covers fewer than five: no cause appears.",
        ),
    }
}

/// Who published the month, when, and where it is read.
fn published_note(review: &Review, published: &Published, month: Month, view: &View<'_>) -> String {
    let lang = view.lang;
    let tag = lang.tag();
    let mut out = String::new();
    let link = if view.public_base.is_empty() {
        String::new()
    } else {
        let base = escape(view.public_base.trim_end_matches('/'));
        format!(
            " <a href=\"{base}/reliability/{month}?lang={tag}\">{}</a> · <a href=\"{base}/reliability/{month}.json\">JSON</a>",
            lang.pick("Öffentliche Seite", "Public page")
        )
    };
    let _ = write!(
        out,
        "<p class=\"callout\" data-status=\"done\">{}{} {} · {}.{link}</p>",
        ui::icon(Status::Done.icon()),
        lang.pick("Veröffentlicht von", "Published by"),
        escape(&published.by),
        crate::investigation::moment(published.at, view.zone, lang)
    );
    if published.review != review.digest {
        let _ = write!(
            out,
            "<p>{}</p>",
            lang.pick(
                "Seitdem kamen Ladevorgänge hinzu. Die veröffentlichte Fassung bleibt, wie sie war; die Zahlen oben sind die aktuellen.",
                "Sessions arrived since. The published version stays as it was; the figures above are current."
            )
        );
    }
    out
}

/// What a publication shows, and the form or the record of it.
fn publication(review: &Review, month: Month, view: &View<'_>) -> String {
    let lang = view.lang;
    let tag = lang.tag();
    let public = &review.public;
    let mut out = format!(
        "<section class=\"card\" id=\"publish\" aria-labelledby=\"publish-h\"><h2 id=\"publish-h\">{}</h2>",
        lang.pick("Veröffentlichen", "Publish")
    );
    if let Some(refused) = view.refused {
        let _ = write!(
            out,
            "<p role=\"alert\" class=\"callout\" data-status=\"critical\">{}{}</p>",
            ui::icon(Status::Critical.icon()),
            refusal(lang, refused)
        );
    }
    if let Some(published) = &review.published {
        out.push_str(&published_note(review, published, month, view));
        out.push_str("</section>");
        return out;
    }
    let _ = write!(
        out,
        "<p>{}</p><dl class=\"kv\"><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd><dt>{}</dt><dd>{}</dd></dl>",
        lang.pick(
            "Öffentlich erscheint nur der Gesamtwert des Monats: keine Ladepunkte, keine Uhrzeiten, kein Journalstand. Gruppen unter fünf Ladevorgängen und was sie verraten würde, bleiben verborgen.",
            "Only the month's estate total is public: no points, no times, no journal position. Groups of fewer than five sessions, and whatever would reveal them, stay hidden."
        ),
        lang.pick("Erfasst", "Recorded"),
        cell(lang, public.attempted),
        lang.pick("Quote", "Share"),
        public.percent.as_deref().map_or_else(|| lang.pick("verborgen", "withheld").to_owned(), |p| percent(lang, p)),
        lang.pick("Ursachen", "Causes"),
        public.causes.as_ref().map_or_else(
            || lang.pick("verborgen", "withheld").to_owned(),
            |causes| causes
                .iter()
                .map(|(c, n)| format!("{} {n}", crate::heute::cause_name(lang, *c)))
                .collect::<Vec<_>>()
                .join(" · ")
        ),
    );
    if let Some(withheld) = public.withheld {
        let _ = write!(out, "<p>{}</p>", withheld_note(lang, withheld));
    }
    let publishable = review.report.coverage.closed && review.report.unavailable.is_none();
    if !publishable {
        let _ = write!(
            out,
            "<p>{}</p>",
            lang.pick(
                "Veröffentlicht wird ein abgeschlossener Monat mit Quote.",
                "A closed month with a figure can be published."
            )
        );
    } else if view.can_publish {
        let _ = write!(
            out,
            "<form method=\"post\" action=\"/reliability/{month}/publish?lang={tag}\">\
             <input type=\"hidden\" name=\"review\" value=\"{}\">\
             <button type=\"submit\" class=\"btn\">{}</button> <small>{}</small></form>",
            escape(&review.digest),
            lang.pick("Diese Fassung veröffentlichen", "Publish this version"),
            lang.pick(
                "Einmalig: spätere Ladevorgänge ändern sie nicht.",
                "Once: later sessions do not change it."
            ),
        );
    } else {
        let _ = write!(
            out,
            "<p>{}</p>",
            lang.pick(
                "Veröffentlichen darf, wer Schreibrechte hat.",
                "Publishing needs write access."
            )
        );
    }
    out.push_str("</section>");
    out
}

fn cell(lang: Lang, value: Option<u64>) -> String {
    value.map_or_else(
        || lang.pick("verborgen", "withheld").to_owned(),
        |n| n.to_string(),
    )
}

#[cfg(test)]
mod tests {
    use emob_session::reliability::{Cut, Report};
    use emob_session::success::{Daily, Ending};
    use time::macros::{date, datetime};

    use super::*;

    /// What `csmsd` answers, built from the same types it serialises.
    fn review(entries: &[(&str, u64, Ending)], published: bool) -> Review {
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

    fn page(review: &Review, can_publish: bool, lang: Lang) -> String {
        let zone = emob_core::TimeZone::new("Europe/Berlin").unwrap();
        render(
            review,
            "2026-10".parse().unwrap(),
            &View {
                lang,
                zone: &zone,
                can_publish,
                public_base: "https://charge.example",
                refused: None,
            },
        )
    }

    // 018-a-reliability-report/SR-032
    #[test]
    fn a_writer_can_publish_the_version_shown_and_a_reader_cannot() {
        let month = review(
            &[
                ("CP-<b>1", 90, Ending::Billed),
                ("CP-2", 10, Ending::Failed(Cause::Evidence)),
            ],
            false,
        );
        let writer = page(&month, true, Lang::De);
        assert!(writer.contains("90,0 %"));
        assert!(writer.contains("action=\"/reliability/2026-10/publish?lang=de\""));
        assert!(writer.contains("name=\"review\" value=\"d1gest\""));
        assert!(writer.contains("CP-&lt;b&gt;1"), "point names are escaped");
        assert!(!writer.contains("CP-<b>1"));
        assert!(writer.contains("745 Stunden"));
        assert!(
            writer.contains("type=\"month\""),
            "the picker needs no script"
        );
        assert!(
            writer.find("CP-2") < writer.find("CP-&lt;b&gt;1"),
            "weakest first"
        );
        let reader = page(&month, false, Lang::En);
        assert!(!reader.contains("<form method=\"post\""));
        assert!(reader.contains("Publishing needs write access."));
    }

    // 018-a-reliability-report/SR-031
    #[test]
    fn the_preview_shows_what_is_withheld_and_a_published_month_links_its_bytes() {
        let sparse = review(
            &[
                ("CP-1", 19, Ending::Billed),
                ("CP-1", 1, Ending::Failed(Cause::Evidence)),
            ],
            false,
        );
        let html = page(&sparse, true, Lang::En);
        assert!(html.contains("only the session count appears"), "{html}");
        assert!(html.contains("95.0%"), "staff still see the full figure");

        let done = review(&[("CP-1", 10, Ending::Billed)], true);
        let html = page(&done, true, Lang::En);
        assert!(html.contains("Published by operator:anna"));
        assert!(html.contains("href=\"https://charge.example/reliability/2026-10.json\""));
        assert!(html.contains("The published version stays as it was"));
        assert!(!html.contains("<form method=\"post\""));
    }
}
