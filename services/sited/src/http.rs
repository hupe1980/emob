//! What `sited` answers: the site now, and its evidence for a period.
//!
//! | Route | Answers |
//! |---|---|
//! | `GET /v1/sited` | the state, the limit, each point and the latest history |
//! | `GET /v1/sited/evidence?from=…&to=…` | every record of the period as CSV |
//!
//! Both behind the site's own token, which the desk presents. Staff sign in at
//! the desk: a sign-in is not sent to a box on a site, and `sited` needs no
//! identity provider to be reachable from there.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::control::Controller;
use crate::journal::{Event, LpcState};

/// The longest period one export covers.
const LONGEST: time::Duration = time::Duration::days(366);

/// Whether the other side is there, and since when.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Contact {
    /// Whether it is.
    pub connected: bool,
    /// Since when; `None` before the first contact.
    #[serde(with = "time::serde::rfc3339::option")]
    pub since: Option<OffsetDateTime>,
}

impl Contact {
    pub(crate) fn of(contact: Option<(bool, OffsetDateTime)>) -> Self {
        Self {
            connected: contact.is_some_and(|(connected, _)| connected),
            since: contact.map(|(_, at)| at),
        }
    }
}

/// One point of the site.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PointView {
    /// The station's OCPP identity.
    pub identity: String,
    /// The point it is.
    pub evse: String,
    /// Whether the CSMS reaches it.
    pub connected: bool,
    /// Whether a car is charging there.
    pub charging: bool,
    /// Whether it takes this site's limits. `false` is a point somebody has to
    /// look at when it lasts.
    pub controlled: bool,
    /// The most it may be drawing, in kW: what it confirmed, or what it can
    /// draw while it confirms nothing.
    pub allowed_kw: Decimal,
    /// What it falls to when nobody steers it, in kW.
    pub standing_kw: Decimal,
    /// What the station said last.
    pub said: Option<String>,
    /// When it said something else for the last time.
    #[serde(with = "time::serde::rfc3339::option")]
    pub said_at: Option<OffsetDateTime>,
}

/// The site now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SiteView {
    /// Its short name.
    pub site: String,
    /// What people call it.
    pub name: String,
    /// When this was said.
    #[serde(with = "time::serde::rfc3339")]
    pub now: OffsetDateTime,
    /// Its connection, in kW.
    pub connection_kw: Decimal,
    /// Its Mindestleistung `[BK6-22-300 Ziff. 4.5]`, in kW.
    pub minimum_kw: Decimal,
    /// What the site keeps to while the control box is silent, in kW: the
    /// failsafe power, or the Mindestleistung where that is more.
    pub failsafe_kw: Decimal,
    /// How long it is held, in seconds.
    pub failsafe_seconds: u64,
    /// The LPC state.
    pub state: LpcState,
    /// Since when.
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
    /// When the limit ends by itself.
    #[serde(with = "time::serde::rfc3339::option")]
    pub until: Option<OffsetDateTime>,
    /// Whether the limit is one from before a restart.
    pub held: bool,
    /// The limit in force, in kW.
    pub limit_kw: Option<Decimal>,
    /// What the site keeps to, in kW.
    pub ceiling_kw: Decimal,
    /// The control box.
    pub control_box: Contact,
    /// The CSMS, which reaches the stations.
    pub csms: Contact,
    /// The points, in serving order.
    pub points: Vec<PointView>,
    /// The latest records, newest first.
    pub history: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Period {
    #[serde(with = "time::serde::rfc3339")]
    from: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    to: OffsetDateTime,
}

async fn view(State(controller): State<Arc<Controller>>) -> Response {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(controller.view()),
    )
        .into_response()
}

async fn evidence(
    State(controller): State<Arc<Controller>>,
    Query(period): Query<Period>,
) -> Response {
    if period.to <= period.from || period.to - period.from > LONGEST {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            "a period ends after it begins and is at most a year",
        )
            .into_response();
    }
    // The whole journal is read and verified: off the runtime's threads.
    let read = tokio::task::spawn_blocking(move || {
        let records = controller.records()?;
        let mut events = Vec::with_capacity(records.len());
        for record in records {
            let event: Event = serde_json::from_str(&record.body)?;
            events.push((record.seq, event));
        }
        anyhow::Ok(csv(&events, period.from, period.to))
    })
    .await;
    match read {
        Ok(Ok(text)) => (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"steuerung-14a.csv\"",
                ),
                (header::CACHE_CONTROL, "no-store"),
            ],
            text,
        )
            .into_response(),
        Ok(Err(error)) => {
            tracing::error!(
                error = format!("{error:#}"),
                "the evidence could not be read"
            );
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// The routes; the caller puts the site's token in front.
pub fn router(controller: Arc<Controller>) -> axum::Router {
    axum::Router::new()
        .route("/v1/sited", axum::routing::get(view))
        .route("/v1/sited/evidence", axum::routing::get(evidence))
        .with_state(controller)
}

/// The evidence as a table: `;` between cells and `,` in numbers, as a German
/// spreadsheet reads it. It begins with the state the period began in.
///
/// `Nr.` is the record's place in the signed journal, so a line can be held
/// against it `[BK6-22-300 Anlage 1 Ziff. 7.2]`.
#[must_use]
pub fn csv(events: &[(u64, Event)], from: OffsetDateTime, to: OffsetDateTime) -> String {
    let mut text = String::from(
        "\u{feff}Nr.;Zeitpunkt (UTC);Vorgang;Station;Ladepunkt;Sollwert kW;Zulässig kW;Dauer s;Antwort;Angabe\r\n",
    );
    let before = events
        .iter()
        .rfind(|(_, event)| event.at() < from && matches!(event, Event::Entered { .. }));
    let within = events
        .iter()
        .filter(|(_, event)| (from..to).contains(&event.at()));
    for (number, event) in before.into_iter().chain(within) {
        line(&mut text, *number, event);
    }
    text
}

fn line(text: &mut String, number: u64, event: &Event) {
    let at = event
        .at()
        .to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_default();
    let row = row(event);
    let cells = [
        number.to_string(),
        at,
        row.what.to_owned(),
        row.station,
        row.evse,
        row.set,
        row.allowed,
        row.seconds,
        row.answer.to_owned(),
        row.note,
    ];
    let cells: Vec<String> = cells.iter().map(|value| cell(value)).collect();
    text.push_str(&cells.join(";"));
    text.push_str("\r\n");
}

fn kw(kw: Option<Decimal>) -> String {
    kw.map_or_else(String::new, |kw| {
        kw.normalize().to_string().replace('.', ",")
    })
}

const fn answered(accepted: bool) -> &'static str {
    if accepted { "angenommen" } else { "abgelehnt" }
}

fn row(event: &Event) -> Row {
    let mut row = Row::default();
    match event {
        Event::Started { held, .. } => {
            row.what = "Steuerung gestartet";
            row.set = kw(held.map(|held| held.kw));
            if held.is_some() {
                "Vorgabe gilt nach dem Neustart weiter".clone_into(&mut row.note);
            }
        }
        Event::Instructed {
            kw: asked,
            active,
            seconds,
            accepted,
            reason,
            ..
        } => {
            row.what = if *active {
                "Vorgabe der Steuerbox"
            } else {
                "Freigabe der Steuerbox"
            };
            row.set = kw(asked.filter(|_| *active));
            row.seconds = seconds.map_or_else(String::new, |s| s.to_string());
            row.answer = answered(*accepted);
            row.note = reason.clone().unwrap_or_default();
        }
        Event::FailsafeWritten {
            failsafe,
            accepted,
            reason,
            ..
        } => {
            row.what = "Rückfallwert der Steuerbox";
            row.set = kw(Some(failsafe.kw));
            row.seconds = failsafe.seconds.to_string();
            row.answer = answered(*accepted);
            row.note = reason.clone().unwrap_or_default();
        }
        Event::Entered {
            state,
            limit_kw,
            ceiling_kw,
            ..
        } => {
            row.what = match state {
                LpcState::Init => "Zustand: Start",
                LpcState::Limited => "Zustand: begrenzt",
                LpcState::Released => "Zustand: frei",
                LpcState::Failsafe => "Zustand: Rückfall, Steuerbox stumm",
                LpcState::Autonomous => "Zustand: eigenständig, Steuerbox stumm",
            };
            row.set = kw(*limit_kw);
            row.allowed = kw(Some(*ceiling_kw));
        }
        Event::ControlBox { connected, .. } => {
            row.what = if *connected {
                "Steuerbox verbunden"
            } else {
                "Steuerbox getrennt"
            };
        }
        Event::Csms { reachable, .. } => {
            row.what = if *reachable {
                "Ladestationen erreichbar"
            } else {
                "Ladestationen nicht erreichbar"
            };
        }
        Event::Told { told, .. } => {
            row.what = "Leistung an Ladepunkt";
            row.station.clone_from(&told.station);
            row.evse = told.evse.to_string();
            row.allowed = kw(Some(told.now_kw.unwrap_or(told.standing_kw)));
            row.answer = if told.confirmed {
                "bestätigt"
            } else {
                "nicht bestätigt"
            };
            row.note.clone_from(&told.said);
        }
    }
    row
}

#[derive(Default)]
struct Row {
    what: &'static str,
    station: String,
    evse: String,
    set: String,
    allowed: String,
    seconds: String,
    answer: &'static str,
    note: String,
}

/// One cell. A station chooses its own words, so text a spreadsheet would run
/// as a formula is made text.
fn cell(value: &str) -> String {
    let mut value: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    if value.starts_with(['=', '+', '-', '@']) {
        value.insert(0, '\'');
    }
    if value.contains([';', '"']) {
        value = format!("\"{}\"", value.replace('"', "\"\""));
    }
    value
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;
    use crate::journal::Told;

    #[test]
    fn sr_511_the_export_holds_its_period_and_no_formula() {
        let entered = |state, kw: i64, at| Event::Entered {
            state,
            limit_kw: Some(Decimal::from(kw)),
            ceiling_kw: Decimal::from(kw),
            held: None,
            at,
        };
        let told = |said: &str, at| Event::Told {
            told: Told {
                station: "CP-1".to_owned(),
                evse: "DE*ABC*E00001".parse().expect("an EVSE id"),
                standing_kw: Decimal::from(4),
                now_kw: Some(Decimal::new(42, 1)),
                confirmed: false,
                said: said.to_owned(),
            },
            at,
        };
        let events = vec![
            (
                1,
                entered(LpcState::Init, 9, datetime!(2026-05-01 0:00 UTC)),
            ),
            (
                2,
                entered(LpcState::Limited, 5, datetime!(2026-05-02 0:00 UTC)),
            ),
            (
                3,
                told("=cmd|' /C calc'!A0;\"x\"", datetime!(2026-06-01 12:00 +2)),
            ),
            (4, told("late", datetime!(2026-07-01 0:00 UTC))),
        ];
        let text = csv(
            &events,
            datetime!(2026-06-01 0:00 UTC),
            datetime!(2026-07-01 0:00 UTC),
        );
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines.len(),
            3,
            "heading, the state before, one record: {text}"
        );
        assert!(lines[1].starts_with("2;2026-05-02T00:00:00Z;Zustand: begrenzt;;;5;5;"));
        assert_eq!(
            lines[2],
            "3;2026-06-01T10:00:00Z;Leistung an Ladepunkt;CP-1;DE*ABC*E00001;;4,2;;nicht bestätigt;\"'=cmd|' /C calc'!A0;\"\"x\"\"\""
        );
    }
}
