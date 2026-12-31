//! The THG-Quote: one obligation year, for staff.
//!
//! `csmsd` decides what counts and makes the file; the desk shows the year,
//! forwards what a finance user or a writer states with their own token, and
//! hands the file through. A file that names people goes to the same two.

use std::sync::Arc;

use axum::extract::Path;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Page;
use crate::api::{Answer, Body, FinanceOrWriter, Params, Problem, Text, at, valid_reference};
use crate::fetch::Why;
use crate::signin::Desk;
use crate::station::segment;

/// The most a file may weigh: a row is under 400 bytes.
const FILE_CAP: usize = 32 * 1024 * 1024;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/quota", get(show))
        .route("/quota/{year}/declaration", put(declare))
        .route("/quota/{year}/supplies/{evse}", put(supply))
        .route("/quota/{year}/{route}/make", post(make))
        .route("/quota/{year}/{route}/filed", post(filed))
        .route("/quota/{year}/{route}/{digest}/file", get(file))
        .route("/quota-vehicles/{reference}", put(keep_vehicle))
        .route("/quota-vehicles/{reference}/remove", post(remove_vehicle))
}

/// What the operator states for one year.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Declaration {
    /// Its name as notified to the Bundesnetzagentur.
    pub operator_name: String,
    /// The day it signed the declaration on calibrated metering.
    pub conformity_signed_on: Option<String>,
    /// Its operator id was issued.
    pub operator_code: bool,
    /// The one person it designated to notify for it.
    pub third_party: Option<ThirdParty>,
}

/// A designated third party.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct ThirdParty {
    /// Its name.
    pub name: String,
    /// The date of the agreement.
    pub agreed_on: String,
}

/// What is held of electricity from a plant `[38k §5(5)]`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Evidence {
    /// The plant is behind the same grid connection point.
    pub same_connection_point: bool,
    /// Quarter-hourly values show simultaneous use.
    pub quarter_hourly: bool,
    /// The declaration on the duty of care is signed.
    pub duty_of_care: bool,
}

/// Electricity a point took directly from a plant.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Direct {
    /// `photovoltaics`, `wind_onshore`, `wind_offshore`.
    pub source: String,
    /// In kWh.
    #[serde(alias = "energy")]
    pub kwh: String,
    /// The number on the file of evidence.
    pub proof: String,
    /// What is held.
    pub evidence: Evidence,
}

/// The change to a point's direct supply; none takes it back.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Supply {
    /// What came from where.
    pub supply: Option<Direct>,
}

/// A point's year.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct QuotaPoint {
    /// The point.
    pub evse: String,
    /// Its station, unless it was retired.
    pub station: Option<String>,
    /// Where it stands.
    pub place: String,
    /// `refused`, `counted`, `filed`, `idle`, `outside`.
    pub standing: String,
    /// Every condition it misses.
    pub gaps: Vec<String>,
    /// Signed energy, in `MWh`.
    pub mwh: String,
    /// The sessions it came from.
    pub sessions: u32,
    /// Energy without a verified signature, in kWh.
    pub unsigned_kwh: String,
    /// Energy fed back, in kWh.
    pub fed_back_kwh: String,
    /// The day it changed between public and private.
    pub access_changed: Option<String>,
    /// What came directly from a plant.
    pub direct: Option<Direct>,
    /// Whether that counts at the plant's own value.
    pub direct_proved: bool,
}

/// A vehicle's year: no holder and no number.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct QuotaVehicle {
    /// The operator's reference.
    pub reference: String,
    /// `m1` to `n3`, or `other`.
    pub class: String,
    /// The date of this registration.
    pub registered_on: String,
    /// When the copy was filed.
    pub copy_on: String,
    /// When its holder designated the operator.
    pub designated_on: Option<String>,
    /// `refused`, `counted`, `filed`.
    pub standing: String,
    /// Every condition it misses.
    pub gaps: Vec<String>,
}

/// What a notification adds up to.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Totals {
    /// Points or vehicles.
    pub lines: u64,
    /// The energy the form states.
    pub mwh: String,
    /// The energy as it counts.
    pub counted_mwh: String,
    /// The emissions the certificate will state.
    pub kg_co2e: String,
}

/// One line of the form's cover sheet.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct CoverLine {
    /// The form's word for it.
    pub what: String,
    /// Points or vehicles.
    pub count: u64,
    /// Their energy.
    pub mwh: String,
}

/// A file made for the authority.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct QuotaFile {
    /// Its digest.
    pub digest: String,
    /// Who made it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
    /// Its sums.
    pub totals: Totals,
    /// The cover sheet's lines.
    pub cover: Vec<CoverLine>,
    /// The announcements behind it.
    pub notices: Vec<String>,
    /// The form for more than 5,000 lines is due.
    pub large_form: bool,
    /// The figures changed after it was made.
    pub changed: bool,
    /// The day it was sent.
    pub filed_on: Option<String>,
    /// The authority's reference.
    pub reference: Option<String>,
}

/// One route's year.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[schemars(rename = "QuotaRouteOf{L}")]
pub struct QuotaRoute<L> {
    /// The last day to file.
    pub deadline: String,
    /// Why no file can be made now.
    pub closed: Option<String>,
    /// What a file made now would add up to.
    pub ready: Option<Totals>,
    /// The announcements behind that.
    pub notices: Vec<String>,
    /// The file made and not filed.
    pub made: Option<QuotaFile>,
    /// The files sent.
    pub filed: Vec<QuotaFile>,
    /// The lines.
    pub lines: crate::model::Page<L>,
}

/// Energy that is signed and does not count.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Forgone {
    /// Points.
    pub points: u64,
    /// Their energy.
    pub mwh: String,
}

/// `GET /api/quota?year=`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct QuotaYear {
    /// The obligation year.
    pub year: i32,
    /// What the operator declared.
    pub declaration: Option<Declaration>,
    /// Its name, before it declared one.
    pub operator_name: String,
    /// The last day the declaration must be kept.
    pub declaration_until: String,
    /// The points.
    pub points: QuotaRoute<QuotaPoint>,
    /// What they forgo.
    pub forgone: Forgone,
    /// The vehicles.
    pub vehicles: QuotaRoute<QuotaVehicle>,
}

/// What needs somebody before the next deadline.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct QuotaReminder {
    /// `points` or `vehicles`.
    pub route: String,
    /// The obligation year.
    pub year: i32,
    /// The last day to file.
    pub deadline: String,
    /// Days left, the deadline's own included.
    pub days_left: i64,
    /// Lines that are not filed.
    pub unfiled: u64,
    /// A file was made and not marked as filed.
    pub made: bool,
    /// What points forgo.
    pub forgone: Forgone,
    /// The points that forgo the most: the EVSE-ID and what it misses.
    pub examples: Vec<(String, Vec<String>)>,
}

/// A vehicle, as the desk's form sends it.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct VehicleForm {
    /// `m1` to `n3`, or `other`.
    pub class: String,
    /// Field I.
    pub registered_on: String,
    /// When the copy was filed.
    pub copy_on: String,
    /// When its holder designated the operator.
    pub designated_on: Option<String>,
    /// Field 10 says 0004.
    pub battery_electric: bool,
    /// Holder and number; without it the ones on file stay.
    pub certificate: Option<Certificate>,
}

/// The fields of a registration certificate that name a person.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Certificate {
    /// Field C.1.1.
    pub holder: String,
    /// Field E.
    pub vin: String,
    /// Field 3.
    pub check_digit: String,
}

/// The file that was sent, and when.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Sent {
    /// Its digest.
    pub digest: String,
    /// The day.
    pub on: String,
    /// The authority's reference.
    pub reference: Option<String>,
}

#[derive(Deserialize)]
struct Asked {
    year: Option<i32>,
    #[serde(default)]
    points: u64,
    #[serde(default)]
    vehicles: u64,
}

/// The year asked for, else the one whose points are due next: until
/// 28 February that is the year before.
async fn show(desk: Desk, Params(asked): Params<Asked>) -> Answer<QuotaYear> {
    let today = desk.zone.local((desk.clock)()).date;
    let year = asked.year.unwrap_or_else(|| {
        let past =
            u8::from(today.month()) <= 2 && (u8::from(today.month()), today.day()) != (2, 29);
        today.year() - i32::from(past)
    });
    let path = format!(
        "/v1/csmsd/quota/{year}?points={}&vehicles={}",
        asked.points, asked.vehicles
    );
    desk.reader
        .fetch::<QuotaYear>(&at(&desk.csmsd, &path))
        .await
        .map(Json)
        .map_err(|why| Problem::asked("csmsd", why))
}

/// `points` or `vehicles`; nothing else is a path.
fn route(name: &str) -> Result<&str, Problem> {
    matches!(name, "points" | "vehicles")
        .then_some(name)
        .ok_or(Problem::not_found())
}

/// Forward a write and return its answer, or `csmsd`'s refusal in words.
async fn forward(desk: &Desk, method: Method, path: &str, body: &Value) -> Result<Value, Problem> {
    let (status, answer) = desk
        .reader
        .write(method, &at(&desk.csmsd, path), body)
        .await
        .map_err(|why| Problem::confirmed("csmsd", why))?;
    match (status, answer["why"].as_str()) {
        (200..=204, _) => Ok(answer),
        (401 | 403, _) => Err(Problem::asked("csmsd", Why::Refused)),
        (409, _) => Err(Problem::changed("csmsd")),
        (404, _) => Err(Problem::not_found()),
        (422, Some(why)) => {
            let field = answer["field"].as_str();
            Err(Problem::refused("csmsd", field, words(why)))
        }
        (other, _) => Err(Problem::confirmed("csmsd", Why::Status(other))),
    }
}

/// `csmsd`'s refusal, in both languages.
fn words(why: &str) -> Text {
    let (de, en) = match why {
        "year_running" => (
            "Das Jahr läuft noch. Ein Ladepunkt kann nur einmal im Jahr mitgeteilt werden, deshalb gibt es die Datei erst nach dem 31. Dezember.",
            "The year is still running. A charge point can be notified once a year, so the file comes after 31 December.",
        ),
        "year_ahead" => (
            "Das Jahr hat noch nicht begonnen.",
            "The year has not begun.",
        ),
        "deadline_passed" => (
            "Die Frist ist vorbei. Eine Mitteilung danach wird abgelehnt.",
            "The deadline has passed. A later notification is refused.",
        ),
        "not_announced" => (
            "Für dieses Jahr ist kein Wert aus dem Bundesanzeiger bekannt. Trage ihn unter [quota] in der Anlagendatei ein.",
            "No value from the Bundesanzeiger is known for this year. State it under [quota] in the estate file.",
        ),
        "nothing" => (
            "Es ist nichts übrig, das zählt und noch nicht mitgeteilt ist.",
            "Nothing is left that counts and was not notified.",
        ),
        "previous_too_small" => (
            "Für andere darfst du im selben Jahr nur dann noch einmal mitteilen, wenn die vorige Mitteilung mindestens 500 MWh umfasst hat.",
            "For others you may notify again in the same year only if the previous notification held at least 500 MWh.",
        ),
        "in_future" => (
            "Das Datum liegt in der Zukunft.",
            "The date is in the future.",
        ),
        "before_made" => (
            "Die Datei wurde erst danach erstellt.",
            "The file was made after that day.",
        ),
        "third_party_fixed" => (
            "Nach der Mitteilung kann die bestimmte Person für dieses Jahr nicht mehr wechseln.",
            "After the notification the designated person cannot change for this year.",
        ),
        "already_filed" => (
            "Schon mitgeteilt. Daran ändert sich nichts mehr.",
            "Already notified. Nothing about it changes any more.",
        ),
        "text" => ("Trage 1 bis 80 Zeichen ein.", "Enter 1 to 80 characters."),
        "energy" => (
            "Trage die Energie in kWh ein, größer als null.",
            "Enter the energy in kWh, above zero.",
        ),
        "plate" => (
            "Das sieht nach einem Kennzeichen aus. Verwende eine eigene Nummer.",
            "This looks like a number plate. Use a number of your own.",
        ),
        "not_electric" => (
            "Nur reine Batterieelektrofahrzeuge zählen (Feld 10: 0004).",
            "Only battery-electric vehicles count (field 10: 0004).",
        ),
        "vin" => (
            "Die Fahrzeug-Identifizierungsnummer hat 17 Zeichen, ohne I, O und Q.",
            "The vehicle identification number has 17 characters, without I, O and Q.",
        ),
        "check_digit" => (
            "Die Prüfziffer ist ein Zeichen: eine Ziffer, X oder -.",
            "The check digit is one character: a digit, X or -.",
        ),
        "vin_taken" => (
            "Ein anderes Fahrzeug der Liste hat diese Nummer.",
            "Another vehicle on the list has this number.",
        ),
        "copy_before_registration" => (
            "Die Kopie ist älter als die Zulassung. Trage das Datum der aktuellen Kopie ein.",
            "The copy is older than the registration. Enter the date of the current copy.",
        ),
        "certificate_missing" => (
            "Trage Inhaber, Nummer und Prüfziffer ein.",
            "Enter holder, number and check digit.",
        ),
        _ => (
            "csmsd hat das nicht angenommen.",
            "csmsd did not take this.",
        ),
    };
    Text {
        de: de.to_owned(),
        en: en.to_owned(),
    }
}

async fn declare(
    desk: Desk,
    _: FinanceOrWriter,
    Path(year): Path<i32>,
    Body(declaration): Body<Declaration>,
) -> Result<StatusCode, Problem> {
    let path = format!("/v1/csmsd/quota/{year}/declaration");
    forward(&desk, Method::PUT, &path, &json!(declaration)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn supply(
    desk: Desk,
    _: FinanceOrWriter,
    Path((year, evse)): Path<(i32, String)>,
    Body(change): Body<Supply>,
) -> Result<StatusCode, Problem> {
    let path = format!("/v1/csmsd/quota/{year}/supplies/{}", segment(&evse));
    forward(&desk, Method::PUT, &path, &json!(change)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn keep_vehicle(
    desk: Desk,
    _: FinanceOrWriter,
    Path(reference): Path<String>,
    Body(form): Body<VehicleForm>,
) -> Result<StatusCode, Problem> {
    let path = format!("/v1/csmsd/quota-vehicles/{}", segment(&reference));
    forward(&desk, Method::PUT, &path, &json!(form)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_vehicle(
    desk: Desk,
    _: FinanceOrWriter,
    Path(reference): Path<String>,
) -> Result<StatusCode, Problem> {
    let path = format!("/v1/csmsd/quota-vehicles/{}", segment(&reference));
    forward(&desk, Method::DELETE, &path, &Value::Null).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn make(
    desk: Desk,
    _: FinanceOrWriter,
    Path((year, name)): Path<(i32, String)>,
) -> Result<StatusCode, Problem> {
    let path = format!("/v1/csmsd/quota/{year}/{}/make", route(&name)?);
    forward(&desk, Method::POST, &path, &Value::Null).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn filed(
    desk: Desk,
    _: FinanceOrWriter,
    Path((year, name)): Path<(i32, String)>,
    Body(sent): Body<Sent>,
) -> Result<StatusCode, Problem> {
    let path = format!("/v1/csmsd/quota/{year}/{}/filed", route(&name)?);
    forward(&desk, Method::POST, &path, &json!(sent)).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The file, as `csmsd` made it. `csmsd` refuses the one that names people to a
/// reader.
async fn file(
    desk: Desk,
    Path((year, name, digest)): Path<(i32, String, String)>,
) -> Result<Response, Problem> {
    let name = route(&name)?;
    if !valid_reference(&digest) {
        return Err(Problem::not_found());
    }
    let url = at(
        &desk.csmsd,
        &format!("/v1/csmsd/quota/{year}/{name}/{digest}/file"),
    );
    let body = desk
        .reader
        .file(&url, FILE_CAP)
        .await
        .map_err(|why| Problem::asked("csmsd", why))?;
    let what = if name == "points" {
        "ladepunkte"
    } else {
        "fahrzeuge"
    };
    let disposition = format!("attachment; filename=\"thg-{year}-{what}.csv\"");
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
