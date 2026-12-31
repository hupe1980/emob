//! Cars that feed energy back, for staff: the sites and their plan,
//! what was fed back, and the months `[MiSpeL]` nets.
//!
//! `csmsd` steers the cars and computes the months; the desk shows both,
//! forwards a plan of an operator who may write, and the grid operator's values
//! and the settlement of a finance user or a writer, each with their own token.

use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Path};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::Page;
use crate::api::{Answer, Body, FinanceOrWriter, Params, Problem, Text, Writer, at};
use crate::fetch::Why;
use crate::signin::Desk;
use crate::station::segment;

/// The most a month of quarter hours may weigh, on its way in or out.
const FILE_CAP: usize = 1024 * 1024;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/feed-back", get(show))
        .route("/feed-back/{site}/plan", put(plan))
        .route("/feed-back/{site}/months/{month}", get(month))
        .route(
            "/feed-back/{site}/months/{month}/grid",
            put(grid).layer(DefaultBodyLimit::max(FILE_CAP)),
        )
        .route("/feed-back/{site}/months/{month}/settle", post(settle))
        .route("/feed-back/{site}/months/{month}/file", get(file))
}

/// The declared metering concept of a site.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct MeteringConcept {
    /// The grid operator's reference.
    pub reference: String,
    /// The day it approved it.
    pub approved_on: String,
    /// `A2` or `A11` of `[MiSpeL Anlage 1]`.
    pub formelsatz: String,
    /// From when the installation is assigned.
    pub assigned_from: String,
}

/// One window of a plan.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanWindow {
    /// From when.
    pub from: String,
    /// Until when.
    pub until: String,
    /// The power each car feeds back, in kW.
    pub kw: String,
    /// One station; every one of the site without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station: Option<String>,
}

/// When a site's cars feed back.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Plan {
    /// Its windows, in order.
    pub windows: Vec<PlanWindow>,
    /// No car is taken below this state of charge, in percent.
    pub min_soc: u8,
    /// Who set it.
    pub by: String,
    /// When.
    pub at: String,
}

/// A plan as the desk's form sends it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanForm {
    /// Its windows; none ends feeding back.
    pub windows: Vec<PlanWindow>,
    /// No car is taken below this state of charge, in percent.
    pub min_soc: u8,
}

/// What a car says of itself.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Car {
    /// It can feed back.
    pub bidirectional: bool,
    /// When its driver leaves.
    pub departure: Option<String>,
    /// What it still wants before then, in kWh.
    pub wants_kwh: Option<String>,
}

/// Why a car is not feeding back now.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct NotNow {
    /// `no_window`, `car_unknown`, `charges_only`, `soc_unknown`,
    /// `soc_reached`, `departure`, `station`.
    pub why: String,
}

/// One point of a site now.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct FeedBackPoint {
    /// The station.
    pub station: String,
    /// The point.
    pub evse: String,
    /// A session is open there.
    pub charging: bool,
    /// What its car says of itself.
    pub car: Option<Car>,
    /// The car's state of charge, in percent.
    pub soc: Option<u8>,
    /// What it is asked to feed back, in kW.
    pub feeding_back_kw: Option<String>,
    /// Why it is not.
    pub held: Option<NotNow>,
}

/// Where a closed month stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MonthStanding {
    /// The grid operator's values are missing.
    GridMissing,
    /// It can be settled.
    Ready,
    /// It is settled.
    Settled,
}

/// A closed month in a list.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct FeedBackMonthLine {
    /// `2026-11`.
    pub month: String,
    /// Where it stands.
    pub standing: MonthStanding,
}

/// One site whose cars may feed back.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct FeedBackSite {
    /// Its id.
    pub id: String,
    /// What people call it.
    pub name: String,
    /// The approved metering concept; nobody is paid without one.
    pub metering_concept: Option<MeteringConcept>,
    /// The plan.
    pub plan: Option<Plan>,
    /// A system of the site's own may set the plan as well.
    pub own_system: bool,
    /// Its points.
    pub points: Vec<FeedBackPoint>,
    /// Its closed months, the newest first.
    pub months: Vec<FeedBackMonthLine>,
}

/// An amount owed to a driver.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Owed {
    /// How much.
    pub amount: String,
    /// In which currency.
    pub currency: String,
}

/// What became of the money.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Paid {
    /// Owed to the driver.
    pub credit: Option<Owed>,
    /// `not_declared`, `no_metering_concept`, `no_price`, `no_agreement`.
    pub unpaid: Option<String>,
}

/// What a car fed back, or was seen to.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FedBack {
    /// The station.
    pub station: String,
    /// The transaction.
    pub transaction: String,
    /// When the session ended.
    pub at: String,
    /// The energy in kWh, when it is known.
    pub kwh: Option<String>,
    /// What became of the money; none where no signed value supports it.
    pub payment: Option<Paid>,
    /// What is wrong with the signed values, in `csmsd`'s words.
    pub reasons: Vec<String>,
}

/// A discharge as `csmsd` tells it.
#[derive(Debug, Clone, Deserialize)]
pub(crate) struct Discharge {
    station: String,
    transaction: String,
    at: String,
    energy: Option<String>,
    payment: Option<Payment>,
    reasons: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Payment {
    Credited { credit: Credit },
    Unpaid { why: String },
}

#[derive(Debug, Clone, Deserialize)]
struct Credit {
    amount: Owed,
}

impl From<Discharge> for FedBack {
    fn from(of: Discharge) -> Self {
        Self {
            station: of.station,
            transaction: of.transaction,
            at: of.at,
            kwh: of.energy,
            payment: of.payment.map(|payment| match payment {
                Payment::Credited { credit } => Paid {
                    credit: Some(credit.amount),
                    unpaid: None,
                },
                Payment::Unpaid { why } => Paid {
                    credit: None,
                    unpaid: Some(why),
                },
            }),
            reasons: of.reasons,
        }
    }
}

#[derive(Deserialize)]
struct Overview {
    sites: Vec<FeedBackSite>,
    discharges: crate::model::Page<Discharge>,
}

/// `GET /api/feed-back?discharges=`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct FeedBackView {
    /// The sites.
    pub sites: Vec<FeedBackSite>,
    /// What was fed back anywhere, the newest first.
    pub discharges: crate::model::Page<FedBack>,
}

/// One numbered figure of `[MiSpeL Anlage 1]`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Figure {
    /// Its number there.
    pub number: String,
    /// In kWh; (14) is a factor.
    pub value: String,
}

/// A settled month.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct SettledMonth {
    /// Which settlement of this month.
    pub revision: usize,
    /// Who.
    pub by: String,
    /// When.
    pub at: String,
    /// Its figures.
    pub figures: Vec<Figure>,
    /// It would come out differently now.
    pub outdated: bool,
}

/// A month of a site.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "FeedBackMonthOf{R}")]
pub struct FeedBackMonth<R> {
    /// The site.
    pub site: String,
    /// What people call it.
    pub name: String,
    /// `2026-11`.
    pub month: String,
    /// The metering concept it is settled under.
    pub metering_concept: Option<MeteringConcept>,
    /// The sessions behind the figures.
    pub records: usize,
    /// When the grid operator's values were taken in.
    pub grid_at: Option<String>,
    /// The last settlement.
    pub settled: Option<SettledMonth>,
    /// What settling it now would give.
    pub figures: Option<Vec<Figure>>,
    /// Why it cannot be settled now, and what to do.
    pub refused: Option<R>,
}

/// A closed month that waits for somebody.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct FeedBackReminder {
    /// The site.
    pub site: String,
    /// What people call it.
    pub name: String,
    /// The oldest month that waits.
    pub month: String,
    /// What it waits for.
    pub standing: MonthStanding,
    /// How many months wait there.
    pub waiting: usize,
}

/// The grid operator's quarter hours of a month.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GridValues {
    /// The file: `quarter_hour;draw_kwh;feed_in_kwh`.
    pub csv: String,
}

#[derive(Deserialize)]
struct Asked {
    #[serde(default)]
    discharges: u64,
}

async fn show(desk: Desk, Params(asked): Params<Asked>) -> Answer<FeedBackView> {
    let path = format!("/v1/csmsd/feed-back?discharges={}", asked.discharges);
    let held = desk
        .reader
        .fetch::<Overview>(&at(&desk.csmsd, &path))
        .await
        .map_err(|why| Problem::asked("csmsd", why))?;
    let crate::model::Page {
        total,
        items,
        older,
    } = held.discharges;
    Ok(Json(FeedBackView {
        sites: held.sites,
        discharges: crate::model::Page {
            total,
            items: items.into_iter().map(FedBack::from).collect(),
            older,
        },
    }))
}

fn month_at(site: &str, month: &str) -> String {
    format!(
        "/v1/csmsd/feed-back/{}/months/{}",
        segment(site),
        segment(month)
    )
}

async fn month(
    desk: Desk,
    Path((site, month)): Path<(String, String)>,
) -> Answer<FeedBackMonth<Text>> {
    let held = desk
        .reader
        .fetch::<FeedBackMonth<Value>>(&at(&desk.csmsd, &month_at(&site, &month)))
        .await
        .map_err(|why| match why {
            Why::Status(404) => Problem::not_found(),
            other => Problem::asked("csmsd", other),
        })?;
    Ok(Json(FeedBackMonth {
        refused: held.refused.as_ref().map(words),
        site: held.site,
        name: held.name,
        month: held.month,
        metering_concept: held.metering_concept,
        records: held.records,
        grid_at: held.grid_at,
        settled: held.settled,
        figures: held.figures,
    }))
}

/// What a write came to: `csmsd` took it, or refused it with its reason.
fn done(answer: Result<(u16, Value), Why>) -> Result<StatusCode, Problem> {
    let (status, body) = answer.map_err(|why| Problem::confirmed("csmsd", why))?;
    match status {
        200..=204 => Ok(StatusCode::NO_CONTENT),
        401 | 403 => Err(Problem::asked("csmsd", Why::Refused)),
        404 => Err(Problem::not_found()),
        409 | 422 if body["why"].is_string() => Err(Problem::refused(
            "csmsd",
            body["field"].as_str(),
            words(&body),
        )),
        other => Err(Problem::confirmed("csmsd", Why::Status(other))),
    }
}

async fn plan(
    desk: Desk,
    _: Writer,
    Path(site): Path<String>,
    Body(form): Body<PlanForm>,
) -> Result<StatusCode, Problem> {
    let path = format!("/v1/csmsd/feed-back/{}/plan", segment(&site));
    let url = at(&desk.csmsd, &path);
    done(desk.reader.write(Method::PUT, &url, &json!(form)).await)
}

async fn grid(
    desk: Desk,
    _: FinanceOrWriter,
    Path((site, month)): Path<(String, String)>,
    Body(values): Body<GridValues>,
) -> Result<StatusCode, Problem> {
    let url = at(&desk.csmsd, &format!("{}/grid", month_at(&site, &month)));
    done(desk.reader.put_text(&url, values.csv).await).map_err(|problem| problem.at("csv"))
}

async fn settle(
    desk: Desk,
    _: FinanceOrWriter,
    Path((site, month)): Path<(String, String)>,
) -> Result<StatusCode, Problem> {
    let url = at(&desk.csmsd, &format!("{}/settle", month_at(&site, &month)));
    done(desk.reader.write(Method::POST, &url, &Value::Null).await)
}

/// The file for the grid operator, as `csmsd` made it.
async fn file(
    desk: Desk,
    Path((site, month)): Path<(String, String)>,
) -> Result<Response, Problem> {
    let url = at(&desk.csmsd, &format!("{}/file", month_at(&site, &month)));
    let body = desk
        .reader
        .file(&url, FILE_CAP)
        .await
        .map_err(|why| match why {
            Why::Status(404) => Problem::not_found(),
            other => Problem::asked("csmsd", other),
        })?;
    let disposition = format!("attachment; filename=\"mispel-{site}-{month}.csv\"");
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

/// A day as people of each language write it.
fn day(value: &Value) -> Text {
    let text = value.as_str().unwrap_or_default();
    let format = time::macros::format_description!("[year]-[month]-[day]");
    match time::Date::parse(text, format) {
        Ok(day) => Text {
            de: format!(
                "{:02}.{:02}.{}",
                day.day(),
                u8::from(day.month()),
                day.year()
            ),
            en: format!("{} {} {}", day.day(), day.month(), day.year()),
        },
        Err(_) => Text {
            de: text.to_owned(),
            en: text.to_owned(),
        },
    }
}

/// `csmsd`'s refusal of a plan, a file or a month, with what to do about it.
#[allow(clippy::too_many_lines)]
fn words(refused: &Value) -> Text {
    let said = |name: &str| refused[name].as_str().unwrap_or("?").to_owned();
    let number = |name: &str| refused[name].as_u64().unwrap_or_default();
    let of = |de: &str, en: &str| Text {
        de: de.to_owned(),
        en: en.to_owned(),
    };
    match refused["why"].as_str().unwrap_or_default() {
        // The plan.
        "too_many" => of("Höchstens 48 Fenster.", "At most 48 windows."),
        "period" => of(
            "Das Ende liegt nach dem Beginn und nicht in der Vergangenheit.",
            "The end is after the start and not in the past.",
        ),
        "power" => of(
            "Die Leistung ist größer als null und höchstens die der Station.",
            "The power is above zero and at most the station's.",
        ),
        "overlap" => of(
            "Dieses Fenster überschneidet sich mit einem anderen für dieselbe Station.",
            "This window overlaps another one for the same station.",
        ),
        "station" => of(
            "Diese Station gehört nicht zum Standort.",
            "This station is not at the site.",
        ),
        "min_soc" => of(
            "Der Mindestladestand liegt zwischen 10 und 100 %.",
            "The lowest state of charge is between 10 and 100%.",
        ),
        // The month.
        "month_running" => of(
            "Der Monat läuft noch. Er wird abgerechnet, wenn er vorbei ist.",
            "The month is still running. It is settled once it is over.",
        ),
        "no_metering_concept" => of(
            "Für diesen Standort ist kein genehmigtes Messkonzept eingetragen. Trage es unter [[feed_back]] in der Anlagendatei ein, sobald der Netzbetreiber es genehmigt hat.",
            "No approved metering concept is stated for this site. State it under [[feed_back]] in the estate file once the grid operator has approved it.",
        ),
        "before_the_rules" => of(
            "Die Regeln zur Netzentgelt- und Umlagesaldierung (MiSpeL) gelten erst ab dem 21. Oktober 2026.",
            "The rules on netting (MiSpeL) apply from 21 October 2026.",
        ),
        "before_the_assignment" => {
            let from = day(&refused["assigned_from"]);
            Text {
                de: format!(
                    "Die Anlage ist der Saldierung erst ab {} zugeordnet.",
                    from.de
                ),
                en: format!("The installation is assigned to netting from {}.", from.en),
            }
        }
        "mid_month_switch" => {
            let from = day(&refused["assigned_from"]);
            Text {
                de: format!(
                    "Ein Wechsel gilt nur zum Monatsersten, die Zuordnung beginnt aber am {}. Kläre das Datum mit dem Netzbetreiber.",
                    from.de
                ),
                en: format!(
                    "A switch takes effect on the first of a month only, but the assignment starts on {}. Settle the date with the grid operator.",
                    from.en
                ),
            }
        }
        "no_consent" => of(
            "Bis zum 30. September 2027 müssen Netz- und Messstellenbetreiber der Saldierung zustimmen. Hole die Zustimmung ein und trage operator_consent = true ein.",
            "Until 30 September 2027 the grid and metering operators must consent to netting. Obtain the consent and state operator_consent = true.",
        ),
        "grid_missing" => of(
            "Die Viertelstundenwerte des Netzbetreibers fehlen. Lade seine Datei hoch.",
            "The grid operator's quarter-hour values are missing. Upload its file.",
        ),
        "grid_line" => {
            let line = number("line");
            let (de, en) = match refused["wrong"].as_str().unwrap_or_default() {
                "header" => (
                    "Erwartet wird quarter_hour;draw_kwh;feed_in_kwh.",
                    "quarter_hour;draw_kwh;feed_in_kwh is expected.",
                ),
                "fields" => ("Erwartet werden drei Felder.", "Three fields are expected."),
                "quarter_hour" => (
                    "Erwartet wird der Beginn einer Viertelstunde mit Zeitversatz, zum Beispiel 2026-11-01T00:15:00+01:00.",
                    "The start of a quarter hour with its offset is expected, for example 2026-11-01T00:15:00+01:00.",
                ),
                "order" => (
                    "Hier fehlt eine Viertelstunde, oder sie steht doppelt da.",
                    "A quarter hour is missing here, or stands there twice.",
                ),
                "outside_month" => (
                    "Diese Viertelstunde liegt nicht im Monat.",
                    "This quarter hour is not in the month.",
                ),
                _ => (
                    "Erwartet wird eine Menge in kWh, nicht negativ.",
                    "A quantity in kWh is expected, not negative.",
                ),
            };
            Text {
                de: format!("Zeile {line}: {de}"),
                en: format!("Line {line}: {en}"),
            }
        }
        "grid_incomplete" => {
            let (expected, received) = (number("expected"), number("received"));
            Text {
                de: format!(
                    "Die Datei hat {received} von {expected} Viertelstunden. Fordere den ganzen Monat an."
                ),
                en: format!(
                    "The file holds {received} of {expected} quarter hours. Ask for the whole month."
                ),
            }
        }
        "uncovered_discharge" => {
            let point = said("point");
            Text {
                de: format!(
                    "An {point} wurde zurückgespeist, aber das Messkonzept umfasst diesen Ladepunkt nicht. So lässt sich der Monat nicht saldieren. Lass den Ladepunkt in das Messkonzept aufnehmen."
                ),
                en: format!(
                    "Energy was fed back at {point}, which the metering concept does not cover. The month cannot be netted like that. Have the point added to the concept."
                ),
            }
        }
        "not_measured" => {
            let point = said("point");
            let quarter = OffsetDateTime::parse(
                &said("quarter"),
                &time::format_description::well_known::Rfc3339,
            )
            .map(|quarter| {
                format!(
                    "{:02}.{:02}. {:02}:{:02} UTC",
                    quarter.day(),
                    u8::from(quarter.month()),
                    quarter.hour(),
                    quarter.minute()
                )
            })
            .unwrap_or_default();
            Text {
                de: format!(
                    "Für {point} fehlt der signierte Wert zur Viertelstunde {quarter}. Stelle an der Station signierte Werte zu jeder Viertelstunde ein. Dieser Monat bleibt ohne Saldierung."
                ),
                en: format!(
                    "{point} has no signed value at the quarter hour {quarter}. Set the station to send signed values on every quarter hour. This month stays without netting."
                ),
            }
        }
        "session_without_record" => {
            let (station, transaction) = (said("station"), said("transaction"));
            Text {
                de: format!(
                    "Der Vorgang {transaction} an {station} hat keinen gültigen signierten Datensatz, seine Energie ist deshalb unbekannt. Dieser Monat bleibt ohne Saldierung."
                ),
                en: format!(
                    "Session {transaction} at {station} has no valid signed record, so its energy is unknown. This month stays without netting."
                ),
            }
        }
        "session_running" => {
            let station = said("station");
            Text {
                de: format!(
                    "An {station} läuft noch ein Vorgang, der in diesem Monat begann. Warte, bis er endet."
                ),
                en: format!(
                    "A session that began in this month is still running at {station}. Wait until it ends."
                ),
            }
        }
        "unchanged" => of(
            "Seit der letzten Abrechnung hat sich nichts geändert.",
            "Nothing has changed since the last settlement.",
        ),
        _ => of(
            "csmsd hat das nicht angenommen.",
            "csmsd did not take this.",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_the_thing_and_the_remedy() {
        let of = |refused: Value| words(&refused);
        let line = of(json!({"why": "grid_line", "line": 7, "wrong": "order"}));
        assert_eq!(
            line.en,
            "Line 7: A quarter hour is missing here, or stands there twice."
        );
        let from = of(json!({"why": "before_the_assignment", "assigned_from": "2026-12-01"}));
        assert!(from.de.contains("01.12.2026"), "{}", from.de);
        assert!(from.en.contains("1 December 2026"), "{}", from.en);
        let short = of(json!({"why": "grid_incomplete", "expected": 2880, "received": 96}));
        assert!(short.en.contains("96 of 2880"), "{}", short.en);
        let gap = of(json!({
            "why": "not_measured", "point": "DE*MUS*E1", "quarter": "2026-11-03T17:15:00Z",
        }));
        assert!(gap.en.contains("DE*MUS*E1"), "{}", gap.en);
        assert!(gap.de.contains("03.11. 17:15 UTC"), "{}", gap.de);
    }
}
