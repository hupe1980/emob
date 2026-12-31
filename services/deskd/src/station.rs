//! One station as the platform knows it.
//!
//! What the estate says it is, what the station said at its last boot, what its meter signs
//! about itself, every firmware change (the intervention record the operator must keep
//! `[MessEG §31(2) Nr. 4]`), how it is doing and what it did. What the station supplied is
//! text.

use core::fmt::Write as _;

use axum::Json;
use axum::extract::Path;
use emob_service::ui::Lang;
use emob_session::success::Rate;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::api::{Answer, Problem, Text, receipt_url};
use crate::heute::RateView;
use crate::map::{Lies, Map, hundredths, lies, locator};
use crate::signin::Desk;

/// The tools an agent has at the gate; nothing else is a path.
pub const TOOLS: [&str; 3] = ["reset", "unlock_connector", "trigger_message"];

/// A point's entry in the Bundesnetzagentur's register.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Register {
    /// The id the register gave it.
    pub id: String,
    /// The day its commissioning was notified.
    pub notified: String,
    /// Published there, or consented to.
    pub published: bool,
}

/// `csmsd`'s station view, as this page reads it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct StationPage {
    /// The registration's version, sent back as `If-Match` by a change.
    pub version: String,
    /// The OCPP identity.
    pub identity: String,
    /// The point.
    pub evse: String,
    /// `1.6`, `2.0.1`, `2.1`.
    pub ocpp: String,
    /// Security profile.
    pub security_profile: u8,
    /// Rated power, kW.
    pub rated_power_kw: String,
    /// In service since.
    pub commissioned: Option<String>,
    /// Its entry in the Bundesnetzagentur's register.
    #[serde(default)]
    pub register: Option<Register>,
    /// The registry makes the point publicly accessible.
    #[serde(default)]
    pub publicly_accessible: bool,
    /// The operator's declaration about 100% renewable electricity.
    pub fully_renewable: Option<bool>,
    /// The operator has enabled station price delivery.
    #[serde(default)]
    pub show_price: bool,
    /// Current registration and boot's most recent tariff installation attempt.
    pub station_tariff: Option<StationTariff>,
    /// Its tariff.
    #[serde(default)]
    pub tariff: String,
    /// Its connector.
    #[serde(default)]
    pub connector: String,
    /// Minutes its display shows a receipt's code.
    #[serde(default)]
    pub receipt_display_minutes: Option<u8>,
    /// Operators' notes, newest first.
    #[serde(default)]
    pub notes: Vec<Note>,
    /// Agents' commands it has not answered.
    #[serde(default)]
    pub agent_holds: Vec<crate::model::AgentHold>,
    /// The reservation holding it.
    #[serde(default)]
    pub reservation: Option<Held>,
    /// The price in force.
    #[serde(default)]
    pub price: Option<Price>,
    /// Where it stands.
    pub location: Option<Place>,
    /// Online or offline.
    pub presence: Option<Presence>,
    /// Its certificate, for a station that proves itself with one.
    #[serde(default)]
    pub certificate: Option<Certificate>,
    /// What it said at boot.
    pub reported_identity: Option<Reported>,
    /// Firmware changes, newest first.
    #[serde(default)]
    pub firmware_history: Vec<Change>,
    /// Meters, as their records name them.
    #[serde(default)]
    pub meters: Vec<Meter>,
    /// Reports, newest first.
    #[serde(default)]
    pub reports: Vec<Report>,
    /// Boots in seven days.
    #[serde(default)]
    pub boots_7d: usize,
    /// Success today and over seven days; the desk is sent [`StationView::today`].
    #[serde(skip_serializing)]
    #[schemars(skip)]
    pub success: Success,
    /// Last sessions, newest first.
    #[serde(default)]
    pub recent: Vec<Recent>,
    /// What it has shown of the 2027 duties.
    #[serde(default)]
    pub afir: Afir,
}

/// A station's certificate.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Certificate {
    /// The key's curve.
    pub key: String,
    /// When it expires.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires: time::OffsetDateTime,
    /// When a newer one was signed that the station does not use yet.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub signed_unused: Option<time::OffsetDateTime>,
    /// Whether csmsd can sign a new one.
    pub renewable: bool,
}

/// What a point has shown in operation of the duties binding from
/// 1 January 2027.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Afir {
    /// Settled card payments `[AFIR Art. 5(1)]`.
    #[serde(default)]
    pub card: Shown,
    /// Plug & Charge under ISO 15118-2.
    #[serde(default)]
    pub iso15118_2: Shown,
    /// Plug & Charge under ISO 15118-20 `[DA-656 Anh. 2.1.2]`.
    #[serde(default)]
    pub iso15118_20: Shown,
}

/// How often, first and last.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Shown {
    /// How many times.
    #[serde(default)]
    pub count: u64,
    /// The first time.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub first: Option<time::OffsetDateTime>,
    /// The last time.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub last: Option<time::OffsetDateTime>,
}

/// Where a station stands, as the registry holds it.
#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema)]
pub struct Place {
    /// The location's id.
    #[serde(default)]
    pub id: String,
    /// The site's name.
    pub name: String,
    /// Street.
    pub street: String,
    /// Number.
    pub house_number: String,
    /// Postal code.
    pub postal_code: String,
    /// City.
    pub city: String,
    /// ISO 3166-1 alpha-2.
    pub country: String,
    /// Degrees north, as decimal text.
    pub latitude: String,
    /// Degrees east, as decimal text.
    pub longitude: String,
    /// IANA zone.
    pub time_zone: String,
}

/// The price in force, as the price page shows it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Price {
    /// `0,49 € pro kWh`.
    pub line: Text,
    /// The Preisstand.
    pub preisstand: String,
    /// `/p/{evse}` on the public shell; the desk is sent [`StationView::price_page`].
    #[serde(skip_serializing)]
    pub path: String,
}

/// The result of trying to install the OCPP 2.1 default tariff.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct StationTariff {
    /// Full tariff fingerprint attempted.
    pub version: String,
    /// The station registration version attempted.
    pub facility_version: u32,
    /// Boot of the station session this result belongs to.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub boot: time::OffsetDateTime,
    /// When the request ended.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
    /// Protocol response, transport or tariff conversion error.
    pub outcome: String,
    /// The CSMS may retry a transport failure.
    pub retry: bool,
}

/// A reservation holding the point.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Held {
    /// Its number on the station.
    pub number: u64,
    /// The card's tail, `…F6` — never its UID.
    pub card: String,
    /// Until.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub until: time::OffsetDateTime,
    /// Who asked, as an actor.
    pub by: String,
}

/// An operator's note.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Note {
    /// Its number on the station.
    pub number: u64,
    /// Who wrote it, as an actor: `operator:<name>`.
    pub by: String,
    /// What it says.
    pub text: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
}

/// Presence.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Presence {
    /// `online` or `offline`.
    pub state: String,
    /// Since when.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub since: time::OffsetDateTime,
    /// Last heard, when offline.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub last_heard: Option<time::OffsetDateTime>,
}

/// The station's word at boot.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Reported {
    /// Manufacturer.
    pub vendor: String,
    /// Model.
    pub model: String,
    /// Serial.
    pub serial: Option<String>,
    /// Firmware.
    pub firmware: Option<String>,
    /// Its mobile network, MCC-MNC.
    #[serde(default)]
    pub network: Option<String>,
    /// Who runs it.
    #[serde(default)]
    pub carrier: Option<String>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
}

/// A firmware change.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Change {
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
    /// `station` or a point.
    pub component: String,
    /// Before.
    pub from: Option<String>,
    /// After.
    pub to: String,
}

/// A meter, as it signs.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Meter {
    /// The point.
    pub evse: String,
    /// `MV`.
    pub vendor: Option<String>,
    /// `MM`.
    pub model: Option<String>,
    /// `MS`.
    pub serial: Option<String>,
    /// `MF`.
    pub firmware: Option<String>,
    /// `GV`.
    pub gateway_version: Option<String>,
    /// Since.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub since: time::OffsetDateTime,
    /// Whether the registry holds its key.
    pub key_registered: bool,
    /// The complete registry value in the encoding used for verification.
    pub registered_key: Option<RegisteredKey>,
}

/// A registered meter key as received from its owner.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct RegisteredKey {
    /// The named curve.
    pub curve: String,
    /// Unmodified SEC1 point, as hex.
    pub sec1: String,
}

/// A report.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Report {
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
    /// `firmware` or `security`.
    pub kind: String,
    /// A firmware status.
    pub status: Option<String>,
    /// A security event.
    pub event: Option<String>,
    /// Its detail.
    pub detail: Option<String>,
}

/// Success.
#[derive(Debug, Clone, Deserialize)]
pub struct Success {
    /// Today.
    pub today: Option<Rate>,
    /// Seven days.
    pub week: Option<Rate>,
}

/// A session.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Recent {
    /// Stable outcome position for the investigation.
    pub position: u64,
    /// The transaction.
    pub transaction: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
    /// Billed or not.
    pub billed: bool,
    /// The receipt: a path from `csmsd`, an address for the desk.
    pub receipt: Option<String>,
    /// What the car fed back, in kWh.
    pub fed_back_kwh: Option<String>,
}

/// `GET /api/stations/{identity}`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct StationView {
    /// The station.
    pub station: StationPage,
    /// Its success today.
    pub today: Option<RateView>,
    /// And over seven days.
    pub week: Option<RateView>,
    /// Where it is.
    pub map: Option<Map>,
    /// Its coordinates do not lie in its country.
    pub misplaced: Option<Misplaced>,
    /// Its public price page, when the point is public.
    pub price_page: Option<String>,
}

/// Coordinates outside the station's country: a warning and never a
/// refusal, because the outline is simplified.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Misplaced {
    /// Latitude and longitude, exchanged, lie in the country.
    pub swapped: bool,
}

fn view(mut station: StationPage, public: &str) -> StationView {
    let at = station.location.as_ref().and_then(|place| {
        Some((
            &place.country,
            hundredths(&place.longitude)?,
            hundredths(&place.latitude)?,
        ))
    });
    let presence = station
        .presence
        .as_ref()
        .map_or("unknown", |presence| &presence.state);
    let map = at.and_then(|(_, lon, lat)| locator(&station.identity, presence, lon, lat));
    let misplaced = at.and_then(|(country, lon, lat)| match lies(country, lon, lat) {
        Lies::Outside { swapped } => Some(Misplaced { swapped }),
        Lies::Inside | Lies::Unknown => None,
    });
    let price_page = station
        .price
        .as_ref()
        .filter(|_| station.publicly_accessible && !public.is_empty())
        .map(|price| format!("{}{}", public.trim_end_matches('/'), price.path));
    for session in &mut station.recent {
        session.receipt = session
            .receipt
            .take()
            .and_then(|path| receipt_url(public, &path));
    }
    StationView {
        today: station.success.today.as_ref().map(RateView::from),
        week: station.success.week.as_ref().map(RateView::from),
        map,
        misplaced,
        price_page,
        station,
    }
}

/// An identity the estate does not list is not found, and nothing the browser
/// sent is echoed.
pub(crate) async fn show(desk: Desk, Path(identity): Path<String>) -> Answer<StationView> {
    desk.reader
        .station(&desk.csmsd, &identity)
        .await
        .map_err(|why| Problem::asked("csmsd", why))?
        .map(|station| Json(view(station, &desk.receipts)))
        .ok_or(Problem::not_found())
}

/// A refusal of a reservation in the operator's words: the station's own
/// answer, the provider's, or the rule — whatever `csmsd` said.
#[must_use]
pub fn refusal_text(reason: &str, lang: Lang) -> String {
    let station = [
        (
            "answered Occupied",
            "Die Station ist gerade belegt.",
            "The station is in use right now.",
        ),
        (
            "answered Faulted",
            "Die Station meldet eine Störung.",
            "The station reports a fault.",
        ),
        (
            "answered Unavailable",
            "Die Station ist außer Betrieb.",
            "The station is out of service.",
        ),
        (
            "answered Rejected",
            "Die Station nimmt keine Reservierungen an.",
            "The station does not take reservations.",
        ),
        (
            "requests no certificate",
            "Die Station kann kein neues Zertifikat anfordern.",
            "The station cannot request a new certificate.",
        ),
        (
            "not connected",
            "Die Station ist gerade nicht verbunden.",
            "The station is not connected right now.",
        ),
        (
            "no answer",
            "Die Station hat nicht geantwortet.",
            "The station did not answer.",
        ),
        (
            "CALLERROR",
            "Die Station kennt keine Reservierungen.",
            "The station does not support reservations.",
        ),
        (
            "answers Blocked",
            "Die Karte ist gesperrt.",
            "The card is blocked.",
        ),
        (
            "answers Expired",
            "Der Vertrag der Karte ist abgelaufen.",
            "The card's contract has ended.",
        ),
        (
            "answers Invalid",
            "Der Anbieter kennt die Karte nicht.",
            "The provider does not know the card.",
        ),
        (
            "5 to 1440 minutes",
            "Eine Reservierung dauert 5 Minuten bis einen Tag.",
            "A reservation lasts 5 minutes to a day.",
        ),
    ];
    if let Some((_, de, en)) = station.iter().find(|(said, _, _)| reason.contains(said)) {
        return lang.pick(de, en).to_owned();
    }
    if let Some(at) = reason.find("is held until ") {
        let until = reason[at + 14..].split(';').next().unwrap_or_default();
        return match lang {
            Lang::De => format!("Sie ist schon bis {until} reserviert — erst diese aufheben."),
            Lang::En => format!("It is already held until {until} — cancel that first."),
        };
    }
    reason.to_owned()
}

/// An identity as one segment of a path: every byte outside `[A-Za-z0-9._~-]` is
/// percent-encoded, so it cannot change the path. `.` and `..` are encoded twice, because a URL
/// takes them as steps even when encoded, and are then found nowhere.
#[must_use]
pub fn segment(identity: &str) -> String {
    if matches!(identity, "." | "..") {
        return identity.replace('.', "%252E");
    }
    let mut out = String::with_capacity(identity.len());
    for byte in identity.bytes() {
        if byte.is_ascii_alphanumeric() || b"._~-".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page() -> StationPage {
        serde_json::from_value(serde_json::json!({
            "version": "0123456789abcdef0123456789abcdef", "identity": "CP-1", "evse": "DE*ABC*E00001", "ocpp": "2.1", "security_profile": 2,
            "rated_power_kw": "150", "commissioned": "2024-05-02",
            "location": {"id": "L", "name": "Markt", "street": "Ring", "house_number": "7",
                "postal_code": "52062", "city": "Aachen", "country": "DE",
                "latitude": "50.775346", "longitude": "6.083887", "time_zone": "Europe/Berlin"},
            "presence": {"state": "online", "since": "2026-11-20T07:00:00Z"},
            "reported_identity": {"vendor": "<script>alert(1)</script>", "model": "M", "at": "2026-11-20T07:00:00Z"},
            "firmware_history": [{"at": "2026-11-20T07:00:00Z", "component": "station", "from": "1.2", "to": "1.3"}],
            "meters": [], "boots_7d": 1,
            "reports": [{"at": "2026-11-20T08:00:00Z", "kind": "security", "event": "TamperDetectionActivated", "detail": "lid"}],
            "success": {"today": null, "week": null}, "recent": [],
            "notes": [{"number": 2, "by": "operator:anna", "text": "Tor 3\n<i>Schlüssel</i> beim Pförtner", "at": "2026-11-20T09:00:00Z"}]
        }))
        .unwrap()
    }

    #[test]
    fn meter_keys_reach_the_desk_as_the_complete_sec1_point() {
        let sec1 = format!("03{}ff", "00".repeat(31));
        let mut station = page();
        station.meters.push(
            serde_json::from_value(serde_json::json!({
                "evse":"DE*ABC*E00001","since":"2026-11-20T07:00:00Z","key_registered":true,
                "registered_key":{"curve":"secp256r1","sec1":sec1}
            }))
            .unwrap(),
        );
        let sent = serde_json::to_value(view(station, "")).unwrap();
        assert_eq!(sent["station"]["meters"][0]["registered_key"]["sec1"], sec1);
    }

    #[test]
    fn only_a_public_station_has_a_price_page_and_only_a_receipt_token_a_link() {
        let mut station = page();
        station.price = Some(Price {
            line: Text {
                de: "0,49 € pro kWh".into(),
                en: "€0.49 per kWh".into(),
            },
            preisstand: "2026-11-01".into(),
            path: "/p/DE*ABC*E00001".into(),
        });
        station.recent = serde_json::from_value(serde_json::json!([
            {"position": 1, "transaction": "a", "at": "2026-11-20T07:00:00Z", "billed": true,
             "receipt": "/r/0123456789abcdefghij-_"},
            {"position": 2, "transaction": "b", "at": "2026-11-20T07:00:00Z", "billed": true,
             "receipt": "//elsewhere.example/r/x"}
        ]))
        .unwrap();
        let public = "https://estate.example/";
        assert_eq!(view(station.clone(), public).price_page, None);
        station.publicly_accessible = true;
        let view = view(station, public);
        assert_eq!(
            view.price_page.as_deref(),
            Some("https://estate.example/p/DE*ABC*E00001")
        );
        assert!(
            view.station.recent[0].receipt.is_some() && view.station.recent[1].receipt.is_none()
        );
    }

    #[test]
    fn a_refused_reservation_says_why_in_the_operators_words() {
        assert_eq!(
            refusal_text("CP-1 answered Occupied", Lang::De),
            "Die Station ist gerade belegt."
        );
        assert_eq!(
            refusal_text(
                "the provider answers Blocked: the token is blocked",
                Lang::En
            ),
            "The card is blocked."
        );
        assert!(
            refusal_text("CP-1 is held until 14:30; cancel that first", Lang::De)
                .contains("bis 14:30")
        );
    }

    #[test]
    fn swapped_coordinates_are_named() {
        let mut swapped = page();
        if let Some(place) = &mut swapped.location {
            core::mem::swap(&mut place.latitude, &mut place.longitude);
        }
        assert!(view(swapped, "").misplaced.unwrap().swapped);
        let well = view(page(), "");
        assert!(well.misplaced.is_none() && well.map.is_some());
    }

    #[test]
    fn the_form_of_a_station_keeps_its_publication_and_display_choices() {
        use crate::stations::Form;
        let mut station = page();
        for (public, renewable, display) in [
            (true, None, true),
            (true, Some(false), false),
            (false, Some(true), true),
        ] {
            station.publicly_accessible = public;
            station.fully_renewable = renewable;
            station.show_price = display;
            let body = Form::of(&station).to_json();
            assert_eq!(body["publicly_accessible"], public);
            assert_eq!(body["fully_renewable"], serde_json::json!(renewable));
            assert_eq!(body["show_price"], display);
        }
    }

    #[test]
    fn an_identity_cannot_leave_its_segment() {
        assert_eq!(segment("CP-1"), "CP-1");
        assert_eq!(segment("../a b"), "..%2Fa%20b");
        assert_eq!(segment("DE*X"), "DE%2AX");
    }
}
