//! Stations: find one among ten thousand, and onboard a new one (spec 021).
//!
//! The search is `csmsd`'s registry — identity, EVSE, vendor, model, serial,
//! firmware — in pages, with the map of the same search. A new station is
//! answered with an **installer sheet**: where it connects, as whom, and its
//! password, shown this once. Every write is forwarded with the operator's own
//! token, so `csmsd` journals the operator (SR-147).

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use reqwest::Method;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Page;
use crate::api::{Answer, Body, Params, Problem, Text, Writer};
use crate::station::{self, segment};

/// One row of `csmsd`'s search.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Row {
    /// The identity.
    pub identity: String,
    /// The point.
    pub evse: String,
    /// The OCPP version.
    pub ocpp: String,
    /// `online`, `offline`, `unknown`.
    pub presence: String,
    /// What it said at boot.
    pub vendor: Option<String>,
    /// Its model.
    pub model: Option<String>,
    /// Its firmware.
    pub firmware: Option<String>,
    /// Its mobile network, MCC-MNC.
    #[serde(default)]
    pub network: Option<String>,
    /// Who runs it.
    #[serde(default)]
    pub carrier: Option<String>,
    /// `14:30` while it is held for a driver.
    #[serde(default)]
    pub reserved_until: Option<String>,
}

/// `csmsd`'s map of a search (spec 022): dots, or a grid.
#[derive(Debug, Clone, Deserialize)]
pub struct Drawn {
    /// The stations, when few enough to draw one by one.
    #[serde(default)]
    pub points: Vec<DrawnPoint>,
    /// Otherwise the occupied cells.
    #[serde(default)]
    pub cells: Vec<DrawnCell>,
}

/// One station on the map.
#[derive(Debug, Clone, Deserialize)]
pub struct DrawnPoint {
    /// Its identity.
    pub identity: String,
    /// Degrees north.
    pub latitude: String,
    /// Degrees east.
    pub longitude: String,
    /// `online`, `offline`, `unknown`.
    pub presence: String,
}

/// One cell.
#[derive(Debug, Clone, Deserialize)]
pub struct DrawnCell {
    /// Edges, degrees.
    pub west: String,
    /// Edges, degrees.
    pub south: String,
    /// Edges, degrees.
    pub east: String,
    /// Edges, degrees.
    pub north: String,
    /// Stations inside.
    pub stations: u64,
    /// Of them, silent.
    pub silent: u64,
}

/// A page of rows.
#[derive(Debug, Clone, Deserialize)]
pub struct Found {
    /// All matches.
    pub total: u64,
    /// This page.
    pub items: Vec<Row>,
}

/// `GET /api/stations`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StationList {
    /// All matches.
    pub total: u64,
    /// This page.
    pub items: Vec<Row>,
    /// Rows per page.
    pub limit: usize,
    /// The same search on a map. A map that did not come is a page without
    /// one, not an error.
    pub map: Option<crate::map::Map>,
}

/// Where in the registry the desk is.
#[derive(Debug, Default, Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
    area: Option<String>,
    #[serde(default)]
    offset: u64,
}

/// The onboarding form, as the desk sends it.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Form {
    /// The version of the station the change was made on (a change only).
    #[serde(default)]
    pub version: String,
    /// OCPP identity.
    #[serde(default)]
    pub identity: String,
    /// `1.6`, `2.0.1`, `2.1`.
    #[serde(default)]
    pub ocpp: String,
    /// `1`, `2`, `3`.
    #[serde(default)]
    pub security_profile: String,
    /// EVSE id.
    #[serde(default)]
    pub evse: String,
    /// kW.
    #[serde(default)]
    pub rated_power_kw: String,
    /// Connector.
    #[serde(default)]
    pub connector: String,
    /// Explicit publication scope, as selected on the form.
    pub publicly_accessible: bool,
    /// Undeclared, 100% renewable, or explicitly not 100% renewable.
    pub fully_renewable: Option<bool>,
    /// Opt in to station price delivery.
    pub show_price: bool,
    /// Tariff id.
    #[serde(default)]
    pub tariff: String,
    /// Location id.
    #[serde(default)]
    pub location_id: String,
    /// Location name.
    #[serde(default)]
    pub location_name: String,
    /// Street.
    #[serde(default)]
    pub street: String,
    /// House number.
    #[serde(default)]
    pub house_number: String,
    /// Postal code.
    #[serde(default)]
    pub postal_code: String,
    /// City.
    #[serde(default)]
    pub city: String,
    /// ISO 3166-1 alpha-2.
    #[serde(default)]
    pub country: String,
    /// Latitude.
    #[serde(default)]
    pub latitude: String,
    /// Longitude.
    #[serde(default)]
    pub longitude: String,
    /// IANA zone.
    #[serde(default)]
    pub time_zone: String,
    /// In service since.
    #[serde(default)]
    pub commissioned: String,
    /// How long the display shows a receipt's code, in minutes.
    #[serde(default)]
    pub receipt_display_minutes: String,
    /// Why, for a change.
    #[serde(default)]
    pub reason: String,
}

impl Form {
    /// The station `csmsd` registers.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut station = json!({
            "identity": self.identity.trim(),
            "security_profile": self.security_profile.trim().parse::<u8>().unwrap_or(0),
            "ocpp": self.ocpp.trim(),
            "publicly_accessible": self.publicly_accessible,
            "fully_renewable": self.fully_renewable,
            "show_price": self.show_price,
            "evse": self.evse.trim(),
            "rated_power_kw": self.rated_power_kw.trim().replace(',', "."),
            "tariff": self.tariff.trim(),
            "connector": self.connector.trim(),
            "location": {
                "id": if self.location_id.trim().is_empty() { self.identity.trim() } else { self.location_id.trim() },
                "name": self.location_name.trim(),
                "street": self.street.trim(),
                "house_number": self.house_number.trim(),
                "postal_code": self.postal_code.trim(),
                "city": self.city.trim(),
                "country": self.country.trim(),
                "latitude": self.latitude.trim().replace(',', "."),
                "longitude": self.longitude.trim().replace(',', "."),
                "time_zone": self.time_zone.trim(),
            }
        });
        if !self.commissioned.trim().is_empty() {
            station["commissioned"] = self.commissioned.trim().into();
        }
        let minutes = self.receipt_display_minutes.trim();
        if !minutes.is_empty() {
            // What is no number goes as it is, for `csmsd` to refuse.
            station["receipt_display_minutes"] = minutes
                .parse::<u8>()
                .map_or_else(|_| minutes.into(), Value::from);
        }
        station
    }

    /// The form for changing a station, filled with what it is now.
    #[must_use]
    pub fn of(page: &crate::station::StationPage) -> Self {
        let place = page.location.clone().unwrap_or_default();
        Self {
            version: page.version.clone(),
            identity: page.identity.clone(),
            ocpp: page.ocpp.clone(),
            security_profile: page.security_profile.to_string(),
            evse: page.evse.clone(),
            rated_power_kw: page.rated_power_kw.clone(),
            connector: page.connector.clone(),
            tariff: page.tariff.clone(),
            publicly_accessible: page.publicly_accessible,
            fully_renewable: page.fully_renewable,
            show_price: page.show_price,
            location_id: place.id,
            location_name: place.name,
            street: place.street,
            house_number: place.house_number,
            postal_code: place.postal_code,
            city: place.city,
            country: place.country,
            latitude: place.latitude,
            longitude: place.longitude,
            time_zone: place.time_zone,
            commissioned: page.commissioned.clone().unwrap_or_default(),
            receipt_display_minutes: page
                .receipt_display_minutes
                .map(|m| m.to_string())
                .unwrap_or_default(),
            reason: String::new(),
        }
    }
}

/// The operator's own token: the password of the Basic credentials the
/// browser sent, which `ui::operator_page` has already admitted.
#[must_use]
pub fn operator_token(headers: &HeaderMap) -> Option<String> {
    use base64::Engine as _;
    let value = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?;
    let encoded = value.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    text.split_once(':')
        .map(|(_, password)| password.to_owned())
}

/// A call that changes something must originate on this desk. Fetch Metadata binds
/// the public scheme, host and port even behind TLS termination. A proxy must
/// preserve Host, Origin and Sec-Fetch-Site as sent by the browser.
#[must_use]
pub fn same_origin(headers: &HeaderMap) -> bool {
    let mut sites = headers.get_all("sec-fetch-site").iter();
    if sites.next().is_none_or(|site| site != "same-origin") || sites.next().is_some() {
        return false;
    }
    let mut origins = headers.get_all("origin").iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    let Ok(origin) = origin.to_str() else {
        return false;
    };
    if origins.next().is_some() {
        return false;
    }
    // The desk sends Referrer-Policy: no-referrer. A browser can therefore
    // serialize the Origin of a genuine local call as "null". Fetch Metadata
    // still identifies the initiating origin.
    if origin == "null" {
        return true;
    }
    let authority = origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"));
    let mut hosts = headers.get_all("host").iter();
    authority
        .zip(hosts.next().and_then(|h| h.to_str().ok()))
        .is_some_and(|(origin, host)| !host.is_empty() && origin.eq_ignore_ascii_case(host))
        && hosts.next().is_none()
}

/// The inputs a refusal can be shown at, by the name `csmsd` refuses under.
const INPUTS: &[&str] = &[
    "identity",
    "evse",
    "rated_power_kw",
    "tariff",
    "commissioned",
    "receipt_display_minutes",
    "location_id",
    "location_name",
    "street",
    "house_number",
    "postal_code",
    "city",
    "country",
    "latitude",
    "longitude",
    "time_zone",
    "reason",
];

/// The input a refused field is shown at — `location.country` at `country`,
/// `location.id` at `location_id` — or `None` when the form has no such input
/// and the refusal is shown above it.
fn input_of(field: &str) -> Option<&'static str> {
    let name = match field.strip_prefix("location.") {
        Some("id") => "location_id",
        Some("name") => "location_name",
        Some(rest) => rest,
        None if field == "location" => "latitude",
        None => field,
    };
    INPUTS.iter().copied().find(|input| *input == name)
}

/// The installer sheet: everything a technician types into the station, the
/// password this once.
#[derive(Clone, Serialize, JsonSchema)]
pub struct Sheet {
    /// As whom it connects.
    pub identity: String,
    /// Where, when the estate says.
    pub url: Option<String>,
    /// The OCPP version.
    pub ocpp: String,
    /// The security profile.
    pub security_profile: String,
    /// Its password, stored nowhere.
    pub password: Option<String>,
}

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/stations", get(list).post(create))
        .route("/stations/{identity}", get(station::show).put(change))
        .route("/stations/{identity}/form", get(form))
        .route("/stations/{identity}/retire", post(retire))
        .route("/stations/{identity}/password", post(password))
        .route("/stations/{identity}/reservations", post(reserve))
        .route(
            "/stations/{identity}/reservations/{number}/cancel",
            post(cancel),
        )
        .route("/stations/{identity}/notes", post(write_note))
        .route(
            "/stations/{identity}/notes/{number}/remove",
            post(remove_note),
        )
        .route(
            "/stations/{identity}/agent-holds/{tool}/settle",
            post(settle),
        )
}

async fn list(State(desk): State<Arc<Page>>, Params(at): Params<Search>) -> Answer<StationList> {
    if at.area.as_deref().is_some_and(|area| {
        area.split(',').count() != 4
            || area
                .split(',')
                .any(|edge| crate::map::hundredths(edge).is_none())
    }) {
        return Err(Problem::invalid());
    }
    let area = at.area.as_deref();
    let limit = crate::heute::ROWS;
    let (found, drawn) = tokio::join!(
        desk.reader
            .stations::<Found>(&desk.csmsd, &at.q, area, at.offset, limit),
        desk.reader.map::<Drawn>(&desk.csmsd, &at.q, area),
    );
    let found = found.map_err(|why| Problem::read("csmsd", why))?;
    Ok(Json(StationList {
        total: found.total,
        items: found.items,
        limit,
        map: drawn.ok().and_then(|drawn| crate::map::fleet(&drawn)),
    }))
}

/// Forward a write to `csmsd` under `/v1/csmsd/stations` and return its answer,
/// or its refusal at the input it is about.
async fn forward(
    desk: &Page,
    Writer(operator): &Writer,
    method: Method,
    path: &str,
    body: &Value,
    version: Option<&str>,
) -> Result<Value, Problem> {
    let url = format!(
        "{}/v1/csmsd/stations{path}",
        desk.csmsd.trim_end_matches('/')
    );
    let (status, answer) = desk
        .reader
        .write_if(method, &url, &operator.token, body, version)
        .await
        .map_err(|why| Problem::asked("csmsd", why))?;
    match status {
        200..=204 => Ok(answer),
        401 | 403 => Err(Problem::asked("csmsd", crate::fetch::Why::Refused)),
        412 | 428 => Err(Problem::changed("csmsd")),
        400 | 409 | 422 if answer["reason"].is_string() => {
            let reason = answer["reason"].as_str().unwrap_or_default();
            Err(Problem::refused(
                "csmsd",
                answer["field"].as_str().and_then(input_of),
                Text::of(|lang| station::refusal_text(reason, lang)),
            ))
        }
        other => Err(Problem::asked("csmsd", crate::fetch::Why::Status(other))),
    }
}

/// Something that is gone already is gone, which is what was asked.
fn gone(answer: Result<Value, Problem>) -> Result<StatusCode, Problem> {
    match answer {
        Err(problem) if problem.status() != StatusCode::NOT_FOUND => Err(problem),
        _ => Ok(StatusCode::NO_CONTENT),
    }
}

async fn create(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Body(form): Body<Form>,
) -> Answer<Sheet> {
    let answer = forward(&desk, &writer, Method::POST, "", &form.to_json(), None).await?;
    Ok(Json(Sheet {
        identity: form.identity.trim().to_owned(),
        url: desk.ocpp_url.clone(),
        ocpp: form.ocpp,
        security_profile: form.security_profile,
        password: answer["password"].as_str().map(str::to_owned),
    }))
}

async fn read(desk: &Page, identity: &str) -> Result<station::StationPage, Problem> {
    desk.reader
        .station(&desk.csmsd, identity)
        .await
        .map_err(|why| Problem::read("csmsd", why))?
        .ok_or(Problem::not_found())
}

async fn form(
    State(desk): State<Arc<Page>>,
    _: Writer,
    Path(identity): Path<String>,
) -> Answer<Form> {
    read(&desk, &identity)
        .await
        .map(|page| Json(Form::of(&page)))
}

/// Forwarded as `PUT` with the operator's token and reason (spec 021, US3).
/// Somebody else's save in between is refused, not overwritten.
async fn change(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path(identity): Path<String>,
    Body(mut form): Body<Form>,
) -> Result<StatusCode, Problem> {
    // The path names the station; a form cannot rename it.
    form.identity.clone_from(&identity);
    let body = json!({ "station": form.to_json(), "reason": form.reason.trim() });
    let version = Some(form.version.as_str()).filter(|version| !version.is_empty());
    let path = format!("/{}", segment(&identity));
    forward(&desk, &writer, Method::PUT, &path, &body, version).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Why, for the operator's record.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reason {
    reason: String,
}

async fn retire(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path(identity): Path<String>,
    Body(why): Body<Reason>,
) -> Result<StatusCode, Problem> {
    let path = format!("/{}/retire", segment(&identity));
    let body = json!({ "reason": why.reason });
    forward(&desk, &writer, Method::POST, &path, &body, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn password(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path(identity): Path<String>,
    Body(why): Body<Reason>,
) -> Answer<Sheet> {
    let page = read(&desk, &identity).await?;
    let path = format!("/{}/password", segment(&identity));
    let body = json!({ "reason": why.reason });
    let answer = forward(&desk, &writer, Method::POST, &path, &body, None).await?;
    Ok(Json(Sheet {
        identity,
        url: desk.ocpp_url.clone(),
        ocpp: page.ocpp,
        security_profile: page.security_profile.to_string(),
        password: answer["password"].as_str().map(str::to_owned),
    }))
}

/// Hold a point for a card (spec 025).
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Reserve {
    uid: String,
    minutes: u32,
    reason: String,
}

async fn reserve(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path(identity): Path<String>,
    Body(hold): Body<Reserve>,
) -> Result<StatusCode, Problem> {
    let path = format!("/{}/reservations", segment(&identity));
    forward(&desk, &writer, Method::POST, &path, &json!(hold), None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn cancel(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path((identity, number)): Path<(String, u64)>,
) -> Result<StatusCode, Problem> {
    let path = format!("/{}/reservations/{number}/cancel", segment(&identity));
    gone(forward(&desk, &writer, Method::POST, &path, &Value::Null, None).await)
}

/// A station note (spec 023).
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NewNote {
    text: String,
}

async fn write_note(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path(identity): Path<String>,
    Body(note): Body<NewNote>,
) -> Result<StatusCode, Problem> {
    let path = format!("/{}/notes", segment(&identity));
    forward(&desk, &writer, Method::POST, &path, &json!(note), None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_note(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path((identity, number)): Path<(String, u64)>,
) -> Result<StatusCode, Problem> {
    let path = format!("/{}/notes/{number}/remove", segment(&identity));
    gone(forward(&desk, &writer, Method::POST, &path, &Value::Null, None).await)
}

/// The desk's decision on an agent's unanswered command (spec 064).
async fn settle(
    State(desk): State<Arc<Page>>,
    writer: Writer,
    Path((identity, tool)): Path<(String, String)>,
) -> Result<StatusCode, Problem> {
    if !station::TOOLS.contains(&tool.as_str()) {
        return Err(Problem::not_found());
    }
    let path = format!("/{}/agent-holds/{tool}/settle", segment(&identity));
    gone(forward(&desk, &writer, Method::POST, &path, &Value::Null, None).await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_148_a_write_from_another_origin_is_not_same_origin() {
        let mut headers = HeaderMap::new();
        headers.insert("sec-fetch-site", "cross-site".parse().unwrap());
        assert!(!same_origin(&headers));
        headers.insert("sec-fetch-site", "same-origin".parse().unwrap());
        assert!(same_origin(&headers));
        let mut old = HeaderMap::new();
        old.insert("host", "desk.example".parse().unwrap());
        old.insert("origin", "https://evil.example".parse().unwrap());
        assert!(!same_origin(&old));
        old.insert("origin", "https://desk.example".parse().unwrap());
        assert!(
            !same_origin(&old),
            "Host alone cannot verify the public scheme"
        );
        old.insert("origin", "http://desk.example".parse().unwrap());
        assert!(!same_origin(&old));
        old.insert("sec-fetch-site", "same-origin".parse().unwrap());
        assert!(same_origin(&old));
        old.insert("origin", "https://other.example".parse().unwrap());
        assert!(!same_origin(&old), "both pieces of evidence must agree");
        old.insert("origin", "https://desk.example:444".parse().unwrap());
        assert!(!same_origin(&old));
        old.insert("origin", "null".parse().unwrap());
        assert!(
            same_origin(&old),
            "a private same-origin form can send an opaque Origin"
        );
        old.remove("sec-fetch-site");
        assert!(!same_origin(&old));
        assert!(!same_origin(&HeaderMap::new()), "no evidence is no write");
    }

    #[test]
    fn a_refused_location_field_is_marked_at_its_own_input() {
        assert_eq!(input_of("location.country"), Some("country"));
        assert_eq!(input_of("location.id"), Some("location_id"));
        assert_eq!(input_of("location.time_zone"), Some("time_zone"));
        assert_eq!(input_of("ocpp"), None, "shown above the form");
    }

    #[test]
    fn what_is_no_number_of_minutes_goes_to_csmsd_to_be_refused() {
        let minutes = |text: &str| {
            let form = Form {
                receipt_display_minutes: text.to_owned(),
                ..Form::default()
            };
            form.to_json()["receipt_display_minutes"].clone()
        };
        assert_eq!(minutes(" "), Value::Null);
        assert_eq!(minutes("5"), 5);
        assert_eq!(minutes("soon"), "soon");
    }

    #[test]
    fn what_is_gone_already_is_done_and_another_refusal_is_not() {
        assert_eq!(gone(Err(Problem::not_found())), Ok(StatusCode::NO_CONTENT));
        assert!(gone(Err(Problem::changed("csmsd"))).is_err());
    }
}
