//! A car that draws, feeds back on a plan and draws again: from
//! `emob-sim`'s two-way station on a real socket to the records, the credit and
//! the month under `[MiSpeL]`. `csmsd` runs by its own `daemon::run`; its clock
//! is the station's.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use csmsd::feed_back::{Payment, Unpaid};
use emob_core::{Direction, Energy};
use emob_service::estate::Env;
use emob_service::{Clock, Identity, Shutdown};
use emob_sim::{Rng, TwoWay};
use ocpp_kit::engine::{Answer, CallOptions};
use ocpp_kit::testkit::{Ev, Outgoing};
use ocpp_kit::transport::{BasicAuthPassword, BoxFuture, Ctx, Handle, SecurityProfile, Station};
use ocpp_kit::types::DateTime;
use ocpp_kit::{RawValue, Version, v2_1};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::datetime;

const CARD: &str = "04A1B2C3D4E5F6";
const PLAN_TOKEN: &str = "the-token-of-the-ems";
const LIMIT_TOKEN: &str = "the-token-of-sited";
const START: OffsetDateTime = datetime!(2026-11-10 15:00 UTC);

fn dec(text: &str) -> Decimal {
    text.parse().unwrap()
}

fn staff() -> &'static str {
    emob_service::idp::bearer("leitstelle", &["read", "write"])
}

fn reader() -> &'static str {
    emob_service::idp::bearer("leser", &["read"])
}

/// How the estate differs from the one that pays.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Declared {
    Everything,
    /// The site, and no approved metering concept.
    NoConcept,
    /// The station, and no site.
    NoSite,
    /// Everything, at a private point the grid operator may limit
    /// `[BK6-22-300 Ziff. 2.4.1]`.
    Private,
}

fn estate(declared: Declared, point: &TwoWay, services: &Services) -> String {
    let key = &point.meter.registered_key().key;
    let mut text = emob_service::idp::shared()
        .in_estate(include_str!("../../../deploy/estate.example.toml"))
        .replace("security_profile = 2", "security_profile = 1")
        .replace(r#"tls_cert = "../target/dev-tls/server.pem""#, "")
        .replace(r#"tls_key = "../target/dev-tls/server.key""#, "")
        .replace(r#"client_ca = "../target/dev-tls/ca.pem""#, "")
        .replace("messages_per_minute = 120", "messages_per_minute = 60000")
        .replace("retry_secs = 5", "retry_secs = 1")
        .replace("http://127.0.0.1:9585", &services.url)
        .replace("http://127.0.0.1:9584", &services.url)
        .replace("http://127.0.0.1:9583", &services.url)
        .replace(
            r#"points = ["DE*ABC*E00001"]"#,
            r#"points = ["DE*ABC*E00001", "DE*ABC*E00301"]"#,
        )
        .replace(
            "\n[billing]\n",
            "\n[billing]\nfeed_back_vat = \"not_subject\"\n",
        );
    if declared == Declared::Private {
        text = text.replace(r#", "DE*ABC*E00301"]"#, "]").replace(
            "stations = [\n  { identity = \"DEPOT-1\" }",
            "stations = [\n  { identity = \"V2G-1\" },\n  { identity = \"DEPOT-1\" }",
        );
    }
    text.push_str(&format!(
        r#"
[[stations]]
publicly_accessible = {}
commissioned = "2026-01-10"
identity = "V2G-1"
ocpp = "2.1"
security_profile = 1
password_hash = "$argon2id$v=19$m=19456,t=2,p=1$q1iothavEHNDTeGVTzaU5A$FPoYufVFH6pj8V/ENPoPB3jm497gMXbSv9Y82oKyfYA"
evse = "DE*ABC*E00301"
rated_power_kw = "11"
tariff = "both-ways"
connector = "iec62196_t2"
location = {{ id = "LOC-3", name = "Betriebshof", street = "Ring", house_number = "9", postal_code = "10115", city = "Berlin", country = "DE", latitude = "52.531800", longitude = "13.384900", time_zone = "Europe/Berlin" }}

[[tariffs]]
id = "both-ways"
currency = "EUR"
time_zone = "Europe/Berlin"
energy = "0.49"
vat = "19"
feed_back = "0.30"

[[meter_keys]]
meter = "{}"
curve = "secp256r1"
key = "{}"
provenance = "the test's meter"
"#,
        declared != Declared::Private,
        point.meter.meter_serial,
        hex::encode(key.sec1_bytes()),
    ));
    if declared != Declared::NoSite {
        text.push_str(
            r#"
[[feed_back]]
id = "hof"
name = "Betriebshof"
stations = ["V2G-1"]
plan_token_env = "EMS_HOF_TOKEN"
"#,
        );
    }
    if matches!(declared, Declared::Everything | Declared::Private) {
        text.push_str(
            r#"metering_concept = { reference = "NB-2026-0815", approved_on = "2026-10-20", formelsatz = "A2", assigned_from = "2026-11-01", first_assignment = true, operator_consent = true }
"#,
        );
    }
    text
}

fn env() -> Env {
    static SIGNING: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let signing = SIGNING.get_or_init(emob_service::head::SigningKey::generate);
    let values: BTreeMap<&str, String> = [
        (
            "EMOB_WEBHOOK_SECRET",
            "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        ),
        ("EMOB_SERVICE_TOKEN", "service-token"),
        (
            "EMOB_KONTO_SIGNING_SECRET",
            "whsec_a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ==",
        ),
        ("EMOB_KONTO_PRODUCER_TOKEN", "konto-producer-token-0001"),
        ("EMOB_PARTNER_DE_MSP_TOKEN_A", "token-a-for-de-msp"),
        (
            "CSMSD_DATA_KEY",
            "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=",
        ),
        ("CSMSD_SIGNING_KEY", signing),
        ("SITED_BETRIEBSHOF_TOKEN", LIMIT_TOKEN),
        ("EMS_HOF_TOKEN", PLAN_TOKEN),
    ]
    .map(|(name, value)| (name, value.to_owned()))
    .into();
    Arc::new(move |name| values.get(name).cloned())
}

/// The other daemons: a provider that takes every card, for the agreement
/// `scope` names, and a receiver that keeps what it is sent.
#[derive(Clone, Default)]
struct Services {
    url: String,
    /// `retail` of the provider's answer; `null` for a card without agreement.
    scope: Arc<Mutex<Value>>,
    sent: Arc<Mutex<Vec<Value>>>,
}

impl Services {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let services = Self {
            url: format!("http://{}", listener.local_addr().unwrap()),
            ..Self::default()
        };
        let (scope, sent) = (Arc::clone(&services.scope), Arc::clone(&services.sent));
        let app = axum::Router::new()
            .route(
                "/v1/authorize",
                axum::routing::post(move |axum::Json(ask): axum::Json<Value>| async move {
                    let mut answer = json!({
                        "status": "Accepted", "reason": "a contract in force",
                        "token": { "issuer": "DE*MSP", "uid": ask["uid"], "token_type": "Rfid",
                                   "contract_id": "DE-MSP-C00000001-W" },
                        "reference": "a".repeat(64),
                    });
                    let scope = scope.lock().unwrap().clone();
                    if !scope.is_null() {
                        answer["retail"] = scope;
                    }
                    axum::Json(answer)
                }),
            )
            .fallback(axum::routing::any(
                move |uri: axum::http::Uri, body: axum::body::Bytes| async move {
                    if let Ok(body) = serde_json::from_slice::<Value>(&body) {
                        sent.lock()
                            .unwrap()
                            .push(json!({ "path": uri.path(), "body": body }));
                    }
                    axum::Json(json!({ "duplicate": false }))
                },
            ));
        tokio::spawn(async move { axum::serve(listener, app).await });
        services
    }

    /// What `billd` was sent under `key`.
    async fn delivered(&self, key: &str) -> Value {
        for _ in 0..400 {
            let found = self
                .sent
                .lock()
                .unwrap()
                .iter()
                .find(|sent| sent["body"]["id"] == key && sent["path"] == "/v1/deliveries")
                .cloned();
            if let Some(found) = found {
                return found["body"]["data"].clone();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!(
            "{key} was never delivered: {:#?}",
            self.sent.lock().unwrap()
        );
    }
}

struct Point(Arc<Mutex<TwoWay>>);

impl ocpp_kit::transport::Handler for Point {
    fn on_request(
        &self,
        _ctx: Ctx,
        request: ocpp_kit::engine::IncomingRequest,
    ) -> BoxFuture<'_, Result<Box<RawValue>, ocpp_kit::rpc::CallError>> {
        Box::pin(async move {
            let answer = self
                .0
                .lock()
                .unwrap()
                .answer(&request.action, request.payload.get());
            match answer {
                Some(Ok(text)) => Ok(RawValue::from_string(text).unwrap()),
                Some(Err(error)) => Err(error),
                None => Err(ocpp_kit::rpc::CallError::not_supported(&request.action)),
            }
        })
    }
}

/// The CSMS, the station at it, and the time of both.
struct Yard {
    dir: tempfile::TempDir,
    text: String,
    now: Arc<Mutex<OffsetDateTime>>,
    http: SocketAddr,
    csmsd: csmsd::daemon::Running,
    point: Arc<Mutex<TwoWay>>,
    handle: Handle,
}

async fn run(
    text: &str,
    dir: &std::path::Path,
    now: &Arc<Mutex<OffsetDateTime>>,
) -> csmsd::daemon::Running {
    let clock: Clock = {
        let now = Arc::clone(now);
        Arc::new(move || *now.lock().unwrap())
    };
    let options = || csmsd::daemon::Options {
        ocpp: "127.0.0.1:0".parse().unwrap(),
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: dir.join("journals/csmsd"),
        estate: emob_service::estate::from_str(text).expect("the test's estate"),
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("csmsd", "test"),
        clock: Arc::clone(&clock),
    };
    // After a restart the previous instance's last connections hold the
    // journal for a moment.
    for _ in 0..200 {
        match csmsd::daemon::run(options()).await {
            Ok(running) => return running,
            Err(error) if format!("{error:#}").contains("held by another writer") => {
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(error) => panic!("csmsd starts: {error:#}"),
        }
    }
    panic!("the previous instance never released the journal")
}

impl Yard {
    async fn new(declared: Declared, services: &Services) -> Self {
        let point = TwoWay::new(41, &mut Rng::stream(2026, "feed-back"), START);
        let text = estate(declared, &point, services);
        let dir = tempfile::tempdir().unwrap();
        let now = Arc::new(Mutex::new(START));
        let csmsd = run(&text, dir.path(), &now).await;
        let point = Arc::new(Mutex::new(point));
        let handle = Station::builder()
            .identity("V2G-1")
            .unwrap()
            .url(format!("ws://{}/ocpp", csmsd.ocpp))
            .versions([Version::V2_1])
            .security_profile(SecurityProfile::BasicAuth)
            .password(BasicAuthPassword::utf8("mock-station-secret").unwrap())
            .reconnect(false)
            .handler(Point(Arc::clone(&point)))
            .build()
            .unwrap()
            .spawn()
            .expect("the station connects");
        handle
            .call(v2_1::BootNotificationRequest::new(
                v2_1::ChargingStation::new("Wallbox".to_owned(), "DZG".to_owned()),
                v2_1::BootReason::PowerUp,
            ))
            .await
            .expect("a boot");
        Self {
            http: csmsd.http,
            dir,
            text,
            now,
            csmsd,
            point,
            handle,
        }
    }

    async fn ask(&self, method: &str, path: &str, bearer: &str, body: String) -> (u16, String) {
        let answer = reqwest::Client::new()
            .request(
                method.parse().unwrap(),
                format!("http://{}{path}", self.http),
            )
            .bearer_auth(bearer)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .unwrap();
        (answer.status().as_u16(), answer.text().await.unwrap())
    }

    /// The agreement of the driver's card: the offer as the provider sells it.
    async fn agreement(&self) -> Value {
        let page = self
            .ask(
                "GET",
                "/p/DE*ABC*E00301/providers/DE*MSP/standard",
                "",
                String::new(),
            )
            .await;
        assert_eq!(page.0, 200, "{}", page.1);
        assert!(page.1.contains("Rückspeisung") || page.1.contains("Feeding back"));
        let reference = page.1.split("/p/offers/").nth(1).unwrap()[..64].to_owned();
        json!({
            "point": "DE*ABC*E00301", "provider": "DE*MSP", "plan": "standard",
            "agreement": "b".repeat(64), "reference": reference,
        })
    }

    async fn send(&self, sent: Vec<Outgoing>) {
        for message in sent {
            let payload = RawValue::from_string(message.payload.clone()).unwrap();
            let answer = self
                .handle
                .call_raw(message.action, payload, CallOptions::default())
                .await
                .unwrap_or_else(|error| panic!("{}: {error}", message.action));
            assert!(
                matches!(answer, Answer::Result(_)),
                "{}: {answer:?}",
                message.payload
            );
        }
    }

    async fn plug_in(&self) {
        let leaves = (START + time::Duration::hours(15))
            .format(&Rfc3339)
            .unwrap();
        let car = Ev::builder()
            .soc(60)
            .target_soc(80)
            .battery_wh(60_000)
            .phases(3)
            .current(6, 16)
            .reaction(Duration::from_secs(1))
            .bidirectional(10_000)
            .departure(DateTime::parse(&leaves).unwrap())
            .build();
        let sent = self.point.lock().unwrap().plug_in(car, CARD).unwrap();
        self.send(sent).await;
    }

    /// Let `minutes` pass at the station and at the CSMS alike.
    async fn pass(&self, minutes: u32) {
        for _ in 0..minutes {
            let (sent, now) = {
                let mut point = self.point.lock().unwrap();
                (point.advance(Duration::from_secs(60)), point.now())
            };
            *self.now.lock().unwrap() = now;
            self.send(sent).await;
            self.csmsd.csmsd.steer_once().await;
        }
    }

    async fn unplug(&self) {
        let (sent, _) = self.point.lock().unwrap().unplug().unwrap();
        self.send(sent).await;
    }

    /// What flows now, in W; negative while the car feeds back.
    fn power(&self) -> Decimal {
        let point = self.point.lock().unwrap();
        point
            .car()
            .map_or(Decimal::ZERO, |car| dec(&car.reading().power.to_string()))
    }

    /// The draw and the record of what was fed back.
    fn records(&self) -> (emob_cdr::Cdr, csmsd::feed_back::Recorded) {
        self.csmsd.csmsd.with_state(|state| {
            let draws: Vec<_> = state.cdrs.live().cloned().collect();
            let back: Vec<_> = state.feed_back.records.values().cloned().collect();
            assert_eq!((draws.len(), back.len()), (1, 1));
            (draws[0].clone(), back[0].clone())
        })
    }

    /// Plan an hour of feeding back from 16:00 UTC, as the site's own system.
    async fn plan(&self) {
        let order = json!({
            "windows": [{ "from": "2026-11-10T16:00:00Z", "until": "2026-11-10T17:00:00Z", "kw": "10" }],
            "min_soc": 30,
        });
        let (status, said) = self
            .ask(
                "PUT",
                "/v1/csmsd/feed-back-plans/hof",
                PLAN_TOKEN,
                order.to_string(),
            )
            .await;
        assert_eq!(status, 204, "{said}");
    }

    /// Draw for an hour, feed back for an hour, draw again until 18:07 UTC.
    async fn both_ways(&self) {
        self.plug_in().await;
        self.pass(60).await;
        assert!(self.power() > Decimal::ZERO, "nobody asked yet");
        self.pass(30).await;
        assert_eq!(self.power(), dec("-10000"), "as planned");
        self.pass(40).await;
        assert!(self.power() > Decimal::ZERO, "the window is over");
        self.pass(57).await;
        self.unplug().await;
    }
}

/// The grid operator's file for November 2026: what the point drew and fed
/// back, beside a building that takes 0.5 kWh in every quarter hour.
fn grid(draw: &emob_cdr::Cdr, back: &emob_cdr::Cdr) -> Vec<String> {
    let mut lines = vec!["quarter_hour;draw_kwh;feed_in_kwh".to_owned()];
    let energy = |cdr: &emob_cdr::Cdr, start: OffsetDateTime| -> Decimal {
        cdr.periods
            .iter()
            .filter(|period| period.quarter_hour.start() == start)
            .map(|period| period.energy.kwh())
            .sum()
    };
    let first = datetime!(2026-11-01 00:00 +1);
    for index in 0..30 * 96 {
        let start = first + time::Duration::minutes(15 * index);
        let net = dec("0.5") + energy(draw, start) - energy(back, start);
        lines.push(format!(
            "{};{};{}",
            start.format(&Rfc3339).unwrap(),
            net.max(Decimal::ZERO),
            (-net).max(Decimal::ZERO)
        ));
    }
    lines
}

// 074-feed-back-charging/SR-518, SR-520, SR-524, FR-001, FR-004, FR-008, FR-011
#[tokio::test(flavor = "multi_thread")]
async fn a_car_draws_feeds_back_on_a_plan_and_draws_again() {
    let services = Services::start().await;
    let yard = Yard::new(Declared::Everything, &services).await;
    let agreement = yard.agreement().await;
    *services.scope.lock().unwrap() = agreement;
    yard.plan().await;
    yard.both_ways().await;

    // Two records over the same signed values, neither netted.
    let (draw, back) = yard.records();
    assert_eq!(draw.direction, Direction::Import);
    assert_eq!(back.cdr.direction, Direction::Export);
    assert!(back.cdr.cost.is_none());
    let fed = back.cdr.total_energy.kwh();
    assert!(
        fed > dec("9.5") && fed <= dec("10.1"),
        "{fed} kWh in an hour"
    );
    assert!(draw.total_energy.kwh() > dec("15"), "{}", draw.total_energy);
    assert_eq!(
        draw.evidence.as_ref().unwrap().payload_digests,
        back.cdr.evidence.as_ref().unwrap().payload_digests
    );
    let Payment::Credited { credit } = &back.payment else {
        panic!("paid: {:?}", back.payment);
    };
    assert_eq!(credit.amount.amount(), (fed * dec("0.30")).round_dp(2));

    // The draw is billed as ever; the credit goes to billd alone.
    let charge = services.delivered(&draw.key.to_string()).await;
    assert!(charge.get("feed_back").is_none() && charge["cdr"]["cost"].is_object());
    let credited = services.delivered(&back.cdr.key.to_string()).await;
    assert_eq!(
        credited["feed_back"]["amount"],
        serde_json::to_value(credit.amount).unwrap()
    );
    assert_eq!(credited["cdr"]["direction"], "export");
    let invalid = emob_service::dataschema::validator(emob_events::cdr::ISSUED.dataschema)
        .iter_errors(&credited)
        .next()
        .map(|error| error.to_string());
    assert_eq!(invalid, None);
    let elsewhere = services
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|sent| sent["path"] != "/v1/deliveries")
        .any(|sent| sent.to_string().contains(&back.cdr.key.id.to_string()));
    assert!(!elsewhere, "no other daemon hears of it");

    // The driver's receipt says both.
    let path = yard
        .csmsd
        .csmsd
        .receipt_path(&("V2G-1".to_owned(), back.transaction.clone()))
        .expect("a receipt");
    let page = yard
        .ask("GET", &format!("{path}?lang=de"), "", String::new())
        .await
        .1;
    assert!(page.contains("Zurückgespeist") && page.contains("Vergütung"));

    // The month: nothing before the grid operator's values are whole.
    *yard.now.lock().unwrap() = datetime!(2026-12-02 08:00 UTC);
    let month = "/v1/csmsd/feed-back/hof/months/2026-11";
    let look = async || -> Value {
        serde_json::from_str(&yard.ask("GET", month, reader(), String::new()).await.1).unwrap()
    };
    assert_eq!(look().await["refused"]["why"], "grid_missing");
    let lines = grid(&draw, &back.cdr);
    let settle = format!("{month}/settle");
    let short = lines[..lines.len() - 1].join("\n");
    let (status, said) = yard
        .ask("PUT", &format!("{month}/grid"), staff(), short)
        .await;
    assert_eq!(status, 422, "{said}");
    assert!(said.contains("grid_incomplete"), "{said}");
    assert_eq!(
        yard.ask("POST", &settle, staff(), String::new()).await.0,
        422
    );
    let whole = lines.join("\n");
    assert_eq!(
        yard.ask("PUT", &format!("{month}/grid"), reader(), whole.clone())
            .await
            .0,
        403
    );
    let (status, said) = yard
        .ask("PUT", &format!("{month}/grid"), staff(), whole)
        .await;
    assert_eq!(status, 204, "{said}");
    let (status, said) = yard.ask("POST", &settle, staff(), String::new()).await;
    assert_eq!(status, 204, "{said}");
    let settled = look().await;
    let figure = |number: &str| {
        let figures = settled["settled"]["figures"].as_array().unwrap();
        let found = figures.iter().find(|f| f["number"] == number).unwrap();
        dec(found["value"].as_str().unwrap())
    };
    assert_eq!(figure("5"), draw.total_energy.kwh());
    assert_eq!(figure("6"), fed);
    assert!(figure("4") > Decimal::ZERO, "some of it reached the grid");
    let file = yard
        .ask("GET", &format!("{month}/file"), reader(), String::new())
        .await
        .1;
    assert!(
        file.contains("NB-2026-0815") && file.contains("(6);"),
        "{file}"
    );
    assert_eq!(
        yard.ask("POST", &settle, staff(), String::new()).await.0,
        409
    );

    // Everything is in the journal.
    let Yard {
        dir,
        text,
        now,
        csmsd,
        handle,
        ..
    } = yard;
    handle.shutdown(Duration::from_secs(1)).await;
    csmsd.kill().await;
    let again = run(&text, dir.path(), &now).await;
    let view = again
        .csmsd
        .feed_back_month("hof", "2026-11".parse().unwrap())
        .unwrap();
    assert!(!view.settled.expect("settled once").outdated);
}

// 074-feed-back-charging/SR-519, FR-003
#[tokio::test(flavor = "multi_thread")]
async fn sr_519_without_a_concept_or_an_agreement_it_is_recorded_and_not_paid() {
    let services = Services::start().await;
    let yard = Yard::new(Declared::NoConcept, &services).await;
    *services.scope.lock().unwrap() = yard.agreement().await;
    yard.plan().await;
    yard.both_ways().await;
    let (draw, back) = yard.records();
    let why = |back: &csmsd::feed_back::Recorded| match back.payment {
        Payment::Unpaid { why } => why,
        Payment::Credited { .. } => panic!("paid"),
    };
    assert_eq!(why(&back), Unpaid::NoMeteringConcept);
    assert!(back.cdr.total_energy > Energy::ZERO);
    services.delivered(&draw.key.to_string()).await;
    let told = serde_json::to_string(&*services.sent.lock().unwrap()).unwrap();
    assert!(
        !told.contains("V2G-1-SIM-1-V2G"),
        "nothing to pay is nothing to send"
    );

    let services = Services::start().await;
    let yard = Yard::new(Declared::Everything, &services).await;
    yard.plan().await;
    yard.both_ways().await;
    assert_eq!(why(&yard.records().1), Unpaid::NoAgreement);
}

// 074-feed-back-charging/FR-003, FR-007
#[tokio::test(flavor = "multi_thread")]
async fn a_station_nobody_declared_is_never_asked_and_its_discharge_is_a_finding() {
    let services = Services::start().await;
    let yard = Yard::new(Declared::NoSite, &services).await;
    yard.plug_in().await;
    yard.pass(20).await;
    // Somebody at the station itself makes the car feed back.
    let request =
        emob_ocpp::feed_back::discharge_request(1, "SIM-1", dec("5"), START, 7_200).unwrap();
    let text = serde_json::to_string(&request).unwrap();
    let taken = yard
        .point
        .lock()
        .unwrap()
        .answer("SetChargingProfile", &text);
    assert!(taken.unwrap().unwrap().contains("Accepted"));
    yard.pass(20).await;
    yard.unplug().await;
    let (_, back) = yard.records();
    assert_eq!(
        serde_json::to_value(&back.payment).unwrap(),
        json!({ "state": "unpaid", "why": "not_declared" })
    );
    let today = yard
        .ask("GET", "/v1/csmsd/feed-back", reader(), String::new())
        .await
        .1;
    assert!(today.contains("not_declared"), "{today}");
}

// 074-feed-back-charging/SR-521
#[tokio::test(flavor = "multi_thread")]
async fn sr_521_only_the_sites_token_and_staff_who_may_write_set_a_plan() {
    let services = Services::start().await;
    let yard = Yard::new(Declared::Everything, &services).await;
    let order = json!({
        "windows": [{ "from": "2026-11-10T16:00:00Z", "until": "2026-11-10T17:00:00Z", "kw": "10" }],
        "min_soc": 30,
    })
    .to_string();
    let own = "/v1/csmsd/feed-back-plans/hof";
    let desk = "/v1/csmsd/feed-back/hof/plan";
    for (path, bearer, status) in [
        (own, "", 401),
        (own, "service-token", 401),
        (own, LIMIT_TOKEN, 401),
        (own, staff(), 401),
        ("/v1/csmsd/feed-back-plans/other", PLAN_TOKEN, 401),
        (desk, PLAN_TOKEN, 401),
        (desk, reader(), 403),
    ] {
        assert_eq!(
            yard.ask("PUT", path, bearer, order.clone()).await.0,
            status,
            "{path} with {bearer:.12}"
        );
    }
    let planned = |yard: &Yard| {
        let overview = yard.csmsd.csmsd.feed_back_overview(0);
        overview.sites[0].plan.clone()
    };
    assert_eq!(planned(&yard), None);
    assert_eq!(yard.ask("PUT", own, PLAN_TOKEN, order.clone()).await.0, 204);
    assert_eq!(planned(&yard).unwrap().by, "service:feed-back:hof");
    assert_eq!(yard.ask("PUT", desk, staff(), order).await.0, 204);
    // The site's token opens its plan and nothing else.
    for path in [
        "/v1/csmsd/feed-back",
        "/v1/csmsd/today",
        "/v1/csmsd/sites/betriebshof",
    ] {
        let status = yard.ask("GET", path, PLAN_TOKEN, String::new()).await.0;
        assert_eq!(status, 401, "{path}");
    }
}

// 074-feed-back-charging/SR-522
#[tokio::test(flavor = "multi_thread")]
async fn sr_522_a_limit_of_the_grid_operator_stands_over_an_order() {
    let services = Services::start().await;
    let yard = Yard::new(Declared::Private, &services).await;
    let limit = json!({ "standing_kw": "4.2", "lease_seconds": 600 }).to_string();
    let (status, said) = yard
        .ask(
            "PUT",
            "/v1/csmsd/sites/betriebshof/stations/V2G-1/limit",
            LIMIT_TOKEN,
            limit,
        )
        .await;
    assert_eq!(status, 200, "{said}");
    assert!(said.contains("\"confirmed\":true"), "{said}");
    yard.plan().await;
    yard.plug_in().await;
    let most = dec("4200");
    for _ in 0..13 {
        yard.pass(15).await;
        assert!(yard.power() <= most, "{} W", yard.power());
        if *yard.now.lock().unwrap() == datetime!(2026-11-10 16:30 UTC) {
            assert!(yard.power() < Decimal::ZERO, "feeding back is no draw");
        }
    }
    assert!(
        yard.power() > Decimal::ZERO,
        "it draws again, under the limit"
    );
}

// 074-feed-back-charging/SR-524
#[tokio::test(flavor = "multi_thread")]
async fn sr_524_a_month_with_a_discharge_nobody_signed_is_not_settled() {
    let services = Services::start().await;
    let yard = Yard::new(Declared::Everything, &services).await;
    yard.plan().await;
    yard.plug_in().await;
    yard.pass(90).await;
    // The meter stops signing: only the protocol says what was fed back.
    let (sent, _) = yard.point.lock().unwrap().unplug().unwrap();
    let broken = sent
        .into_iter()
        .map(|mut message| {
            message.payload = message
                .payload
                .replace("\"SD\\\":\\\"30", "\"SD\\\":\\\"31");
            message
        })
        .collect();
    yard.send(broken).await;
    let lost = yard
        .csmsd
        .csmsd
        .with_state(|state| state.feed_back.lost.len());
    assert_eq!(lost, 1, "seen, and worth nothing");
    *yard.now.lock().unwrap() = datetime!(2026-12-02 08:00 UTC);
    let whole = {
        let mut lines = vec!["quarter_hour;draw_kwh;feed_in_kwh".to_owned()];
        let first = datetime!(2026-11-01 00:00 +1);
        lines.extend((0..30 * 96).map(|index| {
            let start = first + time::Duration::minutes(15 * index);
            format!("{};0,5;0", start.format(&Rfc3339).unwrap())
        }));
        lines.join("\n")
    };
    let month = "/v1/csmsd/feed-back/hof/months/2026-11";
    assert_eq!(
        yard.ask("PUT", &format!("{month}/grid"), staff(), whole)
            .await
            .0,
        204
    );
    let (status, said) = yard
        .ask("POST", &format!("{month}/settle"), staff(), String::new())
        .await;
    assert_eq!(status, 422);
    assert!(said.contains("session_without_record"), "{said}");
}
