//! Roaming partners, both ways (spec 050, spec 051): each estate partner's
//! registration and roles, the cards of an eMSP partner that charge at emob's
//! stations, the last push to it, what partners read of emob's stations and
//! prices, and the sessions partner CPOs report. No token is ever on this
//! page (SR-151), a card shows only its last four characters (SR-155), and a
//! partner's cards only as a count (SR-396).
//!
//! The one action, **Re-open registration**, hands a partner that left its
//! Token A again; it goes through [`crate::writer`]: a writing operator, from
//! this page only (SR-398).

use core::fmt::Write as _;
use std::collections::BTreeMap;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use axum::routing::{get, post};
use emob_core::TimeZone;
use emob_service::authority::OperatorAccess;
use emob_service::ui::{self, Lang, Status, escape};
use serde::Deserialize;
use time::OffsetDateTime;

use crate::investigation::{Params, moment, shell};
use crate::{Page, language};

pub(super) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/roaming", get(index))
        .route("/roaming/reopen", post(reopen))
}

/// The last attempt to register with a partner from emob's side.
#[derive(Deserialize)]
struct Attempt {
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
    failed: Option<String>,
}

/// The last push to a partner.
#[derive(Deserialize, Default)]
struct Pushed {
    #[serde(default, with = "time::serde::rfc3339::option")]
    ok_at: Option<OffsetDateTime>,
    failed: Option<String>,
    #[serde(default)]
    waiting: usize,
}

/// One estate partner, as `roamd` reports it.
#[derive(Deserialize)]
struct Partner {
    registered: bool,
    #[serde(default)]
    roles: Vec<String>,
    #[serde(default)]
    open: bool,
    attempt: Option<Attempt>,
    #[serde(default)]
    cards: usize,
    #[serde(default, with = "time::serde::rfc3339::option")]
    cards_read_at: Option<OffsetDateTime>,
    pushed: Option<Pushed>,
}

#[derive(Deserialize)]
struct Excluded {
    what: String,
    reason: String,
}

/// What partners read of emob.
#[derive(Deserialize)]
struct Published {
    #[serde(default)]
    locations: usize,
    #[serde(default)]
    evses: usize,
    #[serde(default)]
    tariffs: usize,
    #[serde(default)]
    excluded: Vec<Excluded>,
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
    kwh: serde_json::Value,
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

/// Whether a partner is registered, as a status, and why not.
fn registration(partner: &Partner, lang: Lang) -> String {
    if partner.registered {
        format!(
            "{}<br><small>{}</small>",
            ui::status(Status::Done, lang.pick("registriert", "registered")),
            escape(&partner.roles.join(" · "))
        )
    } else {
        let why = partner
            .attempt
            .as_ref()
            .and_then(|a| a.failed.as_deref())
            .map(|why| format!("<br><small>{}</small>", escape(why)))
            .unwrap_or_default();
        let waiting = if partner.open {
            lang.pick(
                "Token A wartet auf den Partner",
                "Token A waits for the partner",
            )
        } else {
            lang.pick("Token A verbraucht", "Token A spent")
        };
        format!(
            "{} · {waiting}{why}",
            ui::status(
                if partner.open {
                    Status::Info
                } else {
                    Status::Critical
                },
                lang.pick("nicht registriert", "not registered")
            )
        )
    }
}

fn partners(rows: &BTreeMap<String, Partner>, zone: &TimeZone, lang: Lang) -> String {
    if rows.is_empty() {
        return format!(
            "<p>{}</p>",
            lang.pick(
                "Die Estate nennt keinen Roaming-Partner.",
                "The estate names no roaming partner."
            )
        );
    }
    let mut body = String::new();
    for (party, partner) in rows {
        let state = registration(partner, lang);
        let tried = partner
            .attempt
            .as_ref()
            .map(|a| {
                format!(
                    "<br><small>{} {}</small>",
                    lang.pick("Versuch", "attempt"),
                    moment(a.at, zone, lang)
                )
            })
            .unwrap_or_default();
        let cards = match partner.cards_read_at {
            Some(at) => format!(
                "{}<br><small>{}</small>",
                partner.cards,
                moment(at, zone, lang)
            ),
            None if partner.cards > 0 => partner.cards.to_string(),
            None => "–".to_owned(),
        };
        let pushed = partner.pushed.as_ref().map_or_else(
            || "–".to_owned(),
            |pushed| {
                let mut cell = pushed
                    .ok_at
                    .map_or_else(|| "–".to_owned(), |at| moment(at, zone, lang));
                if pushed.waiting > 0 {
                    let _ = write!(
                        cell,
                        "<br><small>{} {}</small>",
                        pushed.waiting,
                        lang.pick("warten", "waiting")
                    );
                }
                if let Some(why) = &pushed.failed {
                    let _ = write!(cell, "<br>{}", ui::status(Status::Critical, why));
                }
                cell
            },
        );
        let action = if partner.registered || partner.open {
            String::new()
        } else {
            format!(
                "<form method=\"post\" class=\"noprint\" action=\"/roaming/reopen?lang={}\"><input type=\"hidden\" name=\"party\" value=\"{}\"><button type=\"submit\" class=\"btn ghost\">{}</button></form>",
                lang.tag(),
                escape(party),
                lang.pick("Registrierung wieder öffnen", "Re-open registration"),
            )
        };
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{state}{tried}</td><td>{cards}</td><td>{pushed}</td><td>{action}</td></tr>",
            escape(party),
        );
    }
    format!(
        "<table><thead><tr><th>{}</th><th>{}</th><th>{}</th><th>{}</th><th></th></tr></thead><tbody>{body}</tbody></table>",
        lang.pick("Partner", "Partner"),
        lang.pick("Stand", "State"),
        lang.pick("Karten des Partners", "Partner cards"),
        lang.pick("Letzte Übertragung", "Last push"),
    )
}

fn published(view: &Published, lang: Lang) -> String {
    let mut body = format!(
        "<p>{} {} · {} {} · {} {}</p>",
        view.locations,
        lang.pick("Standorte", "locations"),
        view.evses,
        lang.pick("Ladepunkte", "charging points"),
        view.tariffs,
        lang.pick("Tarife", "tariffs"),
    );
    if !view.excluded.is_empty() {
        let mut rows = String::new();
        for excluded in &view.excluded {
            let _ = write!(
                rows,
                "<li><strong>{}</strong>: {}</li>",
                escape(&excluded.what),
                escape(&excluded.reason)
            );
        }
        let _ = write!(
            body,
            "<p class=\"callout\" data-status=\"critical\">{}{}</p><ul>{rows}</ul>",
            ui::icon(Status::Critical.icon()),
            lang.pick(
                "Nicht veröffentlicht, weil es nicht ohne Kürzung übertragbar ist:",
                "Not published, because it cannot cross without being cut:"
            )
        );
    }
    body
}

fn sessions(reported: &[Reported], lang: Lang) -> String {
    if reported.is_empty() {
        return format!(
            "<p>{}</p>",
            lang.pick(
                "Kein Partner hat eine Sitzung gemeldet.",
                "No partner has reported a session."
            )
        );
    }
    let mut rows = String::new();
    for row in reported.iter().take(200) {
        let s = &row.session;
        let kwh = match &s.kwh {
            serde_json::Value::Number(n) => n.to_string(),
            serde_json::Value::String(text) => text.clone(),
            _ => "–".to_owned(),
        };
        let _ = write!(
            rows,
            "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(&row.owner),
            escape(&s.id),
            escape(&s.status),
            escape(&kwh),
            escape(&s.cdr_token.uid),
            escape(&s.evse_uid),
        );
    }
    format!(
        "<table><thead><tr><th>CPO</th><th>{}</th><th>{}</th><th>kWh</th><th>{}</th><th>EVSE</th></tr></thead><tbody>{rows}</tbody></table>",
        lang.pick("Sitzung", "Session"),
        lang.pick("Status", "Status"),
        lang.pick("Karte", "Card"),
    )
}

async fn index(
    State(desk): State<Arc<Page>>,
    Query(params): Query<Params>,
    headers: HeaderMap,
) -> Response {
    let lang = language(params.lang.as_deref(), &headers);
    let base = desk.roamd.trim_end_matches('/');
    let (registered, reporting, publishing) = (
        format!("{base}/v1/roamd/registrations"),
        format!("{base}/v1/roamd/sessions"),
        format!("{base}/v1/roamd/published"),
    );
    let (rows, reported, view) = tokio::join!(
        desk.reader.fetch::<BTreeMap<String, Partner>>(&registered),
        desk.reader.fetch::<Vec<Reported>>(&reporting),
        desk.reader.fetch::<Published>(&publishing),
    );
    let unavailable = format!(
        "<p role=\"alert\">{}</p>",
        lang.pick(
            "roamd ist derzeit nicht erreichbar.",
            "roamd is currently unreachable."
        )
    );
    let body = format!(
        "<section class=\"card\"><h2>{}</h2>{}</section><section class=\"card\"><h2>{}</h2>{}</section><section class=\"card\"><h2>{}</h2>{}</section>",
        lang.pick("Partner", "Partners"),
        rows.map_or_else(|_| unavailable.clone(), |r| partners(&r, &desk.zone, lang)),
        lang.pick("Was Partner von emob lesen", "What partners read of emob"),
        view.map_or_else(|_| unavailable.clone(), |v| published(&v, lang)),
        lang.pick(
            "Sitzungen an Partnerstationen",
            "Sessions at partner stations"
        ),
        reported.map_or(unavailable, |r| sessions(&r, lang)),
    );
    shell(
        lang,
        lang.pick("Roaming-Partner", "Roaming partners"),
        &body,
    )
}

#[derive(Deserialize)]
struct Reopen {
    party: String,
}

/// `POST /roaming/reopen` — forwarded with the operator's own token from this
/// page only (SR-398), then back to the page.
async fn reopen(
    axum::Extension(access): axum::Extension<OperatorAccess>,
    State(desk): State<Arc<Page>>,
    Query(params): Query<Params>,
    headers: HeaderMap,
    axum::Form(form): axum::Form<Reopen>,
) -> Response {
    let lang = language(params.lang.as_deref(), &headers);
    let token = match crate::writer(&headers, access) {
        Ok(token) => token,
        Err(refusal) => return refusal.into_response(),
    };
    let url = format!(
        "{}/v1/roamd/partners/{}/reopen",
        desk.roamd.trim_end_matches('/'),
        form.party.replace('*', "%2A")
    );
    match desk
        .reader
        .write(
            reqwest::Method::POST,
            &url,
            &token,
            &serde_json::Value::Null,
        )
        .await
    {
        Ok((200, _)) => (
            StatusCode::SEE_OTHER,
            [(
                axum::http::header::LOCATION,
                format!("/roaming?lang={}", lang.tag()),
            )],
        )
            .into_response(),
        Ok((_, body)) => shell(
            lang,
            lang.pick("Registrierung nicht geöffnet", "Registration not re-opened"),
            &format!(
                "<p role=\"alert\">{}</p><p><a class=\"btn ghost\" href=\"/roaming?lang={}\">{}</a></p>",
                escape(body["reason"].as_str().unwrap_or("refused")),
                lang.tag(),
                lang.pick("Zurück", "Back"),
            ),
        ),
        Err(_) => shell(
            lang,
            lang.pick("roamd nicht erreichbar", "roamd unreachable"),
            &format!(
                "<p><a class=\"btn ghost\" href=\"/roaming?lang={}\">{}</a></p>",
                lang.tag(),
                lang.pick("Zurück", "Back")
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_151_sr_155_the_page_shows_no_token_and_a_masked_card_as_text() {
        let reported: Vec<Reported> = serde_json::from_value(serde_json::json!([{
            "owner": "NL*TNM",
            "session": {
                "id": "<b>S1</b>",
                "status": "ACTIVE",
                "kwh": 12.5,
                "evse_uid": "EVSE-1",
                "cdr_token": { "uid": "…E5F6" }
            }
        }]))
        .unwrap();
        for lang in [Lang::De, Lang::En] {
            let page = sessions(&reported, lang);
            assert!(page.contains("…E5F6") && page.contains("12.5"));
            assert!(!page.contains("<b>S1</b>"), "a partner's text is escaped");
        }
        let rows: BTreeMap<String, Partner> = serde_json::from_value(serde_json::json!({
            "NL*TNM": { "registered": false, "open": false, "cards": 0,
                        "attempt": { "at": "2026-12-03T10:00:00Z", "registered": false,
                                     "failed": "§ credentials: <script>" } },
            "DE*EMT": { "registered": true, "roles": ["EMSP DE*EMT"], "open": false,
                        "cards": 3, "cards_read_at": "2026-12-04T09:00:00Z",
                        "pushed": { "ok_at": "2026-12-04T09:01:00Z", "waiting": 2 } }
        }))
        .unwrap();
        let zone = TimeZone::new("Europe/Berlin").unwrap();
        let page = partners(&rows, &zone, Lang::En);
        assert!(page.contains("not registered") && !page.contains("<script>"));
        assert!(
            page.contains("Re-open registration"),
            "a spent Token A can be re-opened"
        );
        assert_eq!(
            page.matches("Re-open registration").count(),
            1,
            "not for a registered partner"
        );
        assert!(
            page.contains("EMSP DE*EMT") && page.contains(">3<"),
            "cards only as a count"
        );
        assert!(page.contains("2 waiting"));
        assert!(sessions(&[], Lang::En).contains("No partner"));
    }
}
