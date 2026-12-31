//! An estate's year, from signed charges to the authority's rows.
//!
//! A station charges over a real socket with a simulated meter that signs,
//! and staff read, make and file through the routes `deskd` calls.

mod support;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use csmsd::{Answer, Authorize, Csmsd, Presented, Status};
use emob_core::{Energy, PartyId};
use emob_eichrecht::registry::KeyRegistry;
use emob_service::journal::{Journal, Memory, Store};
use emob_sim::{Rng, SessionPlan, VirtualStation};
use ocpp_kit::transport::Handle;
use ocpp_kit::types::DateTime;
use ocpp_kit::v1_6;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use support::{boot, connect, serve, station, tariff};
use time::OffsetDateTime;
use time::macros::datetime;
use tower_service::Service as _;

const HOLDER: &str = "Erika Mustermann";
const VIN: &str = "WVWZZZE1ZMP012345";

struct Provider;

impl Authorize for Provider {
    fn ask<'a>(
        &'a self,
        uid: &'a str,
        _evse: Option<&'a emob_core::EvseId>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Answer> + Send + 'a>> {
        Box::pin(async move {
            Answer {
                status: Status::Accepted,
                reason: "a contract in force".to_owned(),
                token: Some(Presented {
                    issuer: PartyId::new("DE", "MSP").unwrap(),
                    uid: uid.to_owned(),
                    token_type: emob_roam::TokenType::Rfid,
                    contract_id: "DE-MSP-C00000001-W".parse().unwrap(),
                }),
                retail: None,
                reference: None,
                authorization_reference: None,
                contract: None,
                paid_at_station: false,
                unanswered: false,
            }
        })
    }
}

/// The estate, its clock and its meter.
struct Depot<J: Journal> {
    csmsd: Arc<Csmsd<J>>,
    now: Arc<Mutex<OffsetDateTime>>,
    meter: VirtualStation,
    api: axum::Router,
    transactions: i32,
}

impl Depot<Memory> {
    fn new(points: &[Value]) -> Self {
        Self::on(Memory::new(), points)
    }
}

impl<J: Journal> Depot<J> {
    fn on(journal: J, points: &[Value]) -> Self {
        let meter = VirtualStation::new(1, &mut Rng::stream(2026, "quota"));
        let mut registry = KeyRegistry::new();
        registry
            .insert(meter.component(), meter.registered_key())
            .unwrap();
        let now = Arc::new(Mutex::new(datetime!(2025-12-01 08:00 UTC)));
        let clock = Arc::clone(&now);
        let csmsd = Csmsd::open(
            PartyId::new("DE", "ABC").unwrap(),
            registry,
            Arc::new(Provider),
            journal,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("http://localhost", "test").unwrap(),
                "csmsd",
            ),
        )
        .expect("the journal folds")
        .with_clock(Arc::new(move || *clock.lock().unwrap()))
        .pricing(std::collections::BTreeMap::from([(
            "ad-hoc".to_owned(),
            emob_tariff::TariffHistory::single(tariff()).unwrap(),
        )]));
        let points: Vec<_> = points
            .iter()
            .map(|point| serde_json::from_value(point.clone()).unwrap())
            .collect();
        csmsd.seed(&points).expect("the stations register");
        let csmsd = Arc::new(csmsd);
        let staff = emob_service::idp::shared().staff();
        let operators =
            emob_service::Operators::of(Some(&staff), emob_service::system_clock()).unwrap();
        Self {
            api: csmsd::read::router(Arc::clone(&csmsd), operators, false),
            csmsd,
            now,
            meter,
            transactions: 0,
        }
    }

    fn at(&self, now: OffsetDateTime) {
        *self.now.lock().unwrap() = now;
    }

    /// Half an hour of charging from `start`, every reading signed.
    async fn charge(&mut self, station: &Handle, start: OffsetDateTime, kwh: &str) {
        let plan = SessionPlan {
            started_at: start,
            ended_at: start + time::Duration::minutes(30),
            energy: Energy::from_kwh(Decimal::from_str_exact(kwh).unwrap()).unwrap(),
            clock_aligned: true,
            connected_before_charging: time::Duration::ZERO,
        };
        let session = self.meter.charge(&plan, &[]);
        self.at(start);
        let started = station
            .call(v1_6::StartTransactionRequest::new(
                1,
                "CARD-1".to_owned(),
                0,
                wire(start),
            ))
            .await
            .expect("a start is answered");
        assert_eq!(
            started.id_tag_info.status,
            v1_6::AuthorizationStatus::Accepted
        );
        let (last, before) = session.records.split_last().expect("signed readings");
        let values = before.iter().enumerate().map(|(index, record)| {
            let context = if index == 0 {
                v1_6::ReadingContext::TransactionBegin
            } else {
                v1_6::ReadingContext::SamplePeriodic
            };
            v1_6::MeterValue::new(wire(start), vec![sampled(record, context)])
        });
        station
            .call(
                v1_6::MeterValuesRequest::new(1, values.collect())
                    .with_transaction_id(started.transaction_id),
            )
            .await
            .expect("readings are answered");
        self.at(plan.ended_at);
        station
            .call(
                v1_6::StopTransactionRequest::new(0, wire(plan.ended_at), started.transaction_id)
                    .with_reason(v1_6::Reason::Local)
                    .with_transaction_data(vec![v1_6::MeterValue::new(
                        wire(plan.ended_at),
                        vec![sampled(last, v1_6::ReadingContext::TransactionEnd)],
                    )]),
            )
            .await
            .expect("a stop is answered");
        self.transactions += 1;
        assert_eq!(
            self.csmsd.settled(),
            usize::try_from(self.transactions).unwrap()
        );
    }

    /// Ask as somebody with `roles`: the status and the body.
    async fn ask(
        &mut self,
        roles: &[&str],
        method: &str,
        path: &str,
        body: &Value,
    ) -> (StatusCode, String) {
        let who = format!("quota-{}", roles.join("-"));
        let request = Request::builder()
            .method(method)
            .uri(format!("/v1/csmsd/{path}"))
            .header(
                "authorization",
                format!("Bearer {}", emob_service::idp::bearer(&who, roles)),
            )
            .header("content-type", "application/json")
            .header("if-match", "*")
            .body(if method == "GET" {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        let answer = self.api.call(request).await.unwrap();
        let status = answer.status();
        let body = axum::body::to_bytes(answer.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn read(&mut self, path: &str) -> Value {
        let (status, body) = self.ask(&["read"], "GET", path, &Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        serde_json::from_str(&body).unwrap()
    }

    /// A write by a finance user that is expected to be taken.
    async fn write(&mut self, method: &str, path: &str, body: Value) -> Value {
        let (status, answer) = self.ask(&["read", "finance"], method, path, &body).await;
        assert!(status.is_success(), "{path}: {status} {answer}");
        serde_json::from_str(&answer).unwrap_or(Value::Null)
    }

    /// A write that is refused, and why.
    async fn refused(&mut self, method: &str, path: &str, body: Value) -> String {
        let (status, answer) = self.ask(&["read", "write"], method, path, &body).await;
        assert!(status.is_client_error(), "{path}: {status} {answer}");
        let answer: Value = serde_json::from_str(&answer).unwrap();
        answer["why"].as_str().unwrap().to_owned()
    }

    async fn declare(&mut self) {
        self.write("PUT", "quota/2026/declaration", declaration())
            .await;
    }
}

fn wire(at: OffsetDateTime) -> DateTime {
    DateTime::parse(
        &at.format(&time::format_description::well_known::Rfc3339)
            .unwrap(),
    )
    .unwrap()
}

fn sampled(record: &str, context: v1_6::ReadingContext) -> v1_6::SampledValue {
    let document = json!({
        "signedMeterData": record, "signingMethod": "", "encodingMethod": "OCMF",
    });
    v1_6::SampledValue::new(document.to_string())
        .with_format(v1_6::ValueFormat::SignedData)
        .with_context(context)
        .with_measurand(v1_6::Measurand::EnergyActiveImportRegister)
}

fn declaration() -> Value {
    json!({
        "operator_name": "Stadtwerke Musterstadt GmbH",
        "conformity_signed_on": "2025-11-20",
        "operator_code": true,
        "third_party": null,
    })
}

/// `CP-1`, public and in the register.
fn public() -> Value {
    let mut point = serde_json::to_value(station()).unwrap();
    point["publicly_accessible"] = true.into();
    point["register"] = json!({"id": "1234567", "notified": "2025-03-10", "published": true});
    point
}

/// Another public point beside it, without a register entry.
fn unregistered() -> Value {
    let mut point = public();
    point["identity"] = "CP-2".into();
    point["evse"] = "DE*ABC*E00002".into();
    point.as_object_mut().unwrap().remove("register");
    point
}

fn vehicle() -> Value {
    json!({
        "class": "m1", "registered_on": "2026-05-04", "copy_on": "2027-01-10",
        "designated_on": "2027-01-10", "battery_electric": true,
        "certificate": {"holder": HOLDER, "vin": VIN, "check_digit": "7"},
    })
}

/// The whole year: two turns of the year, a summer's day, the row, the filing.
#[tokio::test(flavor = "multi_thread")]
async fn sr_513_an_estate_year_becomes_the_exact_rows_of_signed_german_time_energy() {
    let mut depot = Depot::new(&[public(), unregistered()]);
    let (addr, server) = serve(Arc::clone(&depot.csmsd)).await;
    let point = connect(&addr, "CP-1");
    point.call(boot()).await.expect("a boot is answered");

    // The last half hour of 2025 in Germany, the first of 2026, one in summer,
    // one across midnight into 2027, and one after it.
    for (start, kwh) in [
        (datetime!(2025-12-31 22:30 UTC), "1.000"),
        (datetime!(2025-12-31 23:00 UTC), "2.500"),
        (datetime!(2026-07-01 10:00 UTC), "20.250"),
        (datetime!(2026-12-31 22:45 UTC), "8.000"),
        (datetime!(2027-01-01 09:00 UTC), "16.000"),
    ] {
        depot.charge(&point, start, kwh).await;
    }
    drop(point);
    server.abort();
    depot.at(datetime!(2027-01-15 09:00 UTC));

    // Before anything is declared the point forgoes its energy, with the fix.
    let year = depot.read("quota/2026").await;
    assert_eq!(year["forgone"], json!({"points": 1, "mwh": "0.02875"}));
    assert_eq!(
        year["points"]["lines"]["items"][0]["gaps"],
        json!(["no_conformity_declaration", "no_operator_code"])
    );
    assert_eq!(year["points"]["closed"], "nothing");
    let today = depot.read("today").await;
    assert_eq!(today["quota"]["deadline"], "2027-02-28");
    assert_eq!(today["quota"]["days_left"], 45);
    assert_eq!(today["quota"]["examples"][0][0], "DE*ABC*E00001");

    depot.declare().await;
    let year = depot.read("quota/2026").await;
    // 2.5 + 20.25 + the 6 kWh of 8 the meter had signed at German midnight.
    assert_eq!(year["points"]["ready"]["mwh"], "0.02875");
    assert_eq!(year["points"]["ready"]["counted_mwh"], "0.08625");
    // 0.08625 MWh × 3.6 × 119 × 0.4
    assert_eq!(year["points"]["ready"]["kg_co2e"], "14.7798");
    assert_eq!(year["points"]["notices"], json!(["BAnz AT 05.11.2025 B7"]));
    let lines = &year["points"]["lines"]["items"];
    assert_eq!(lines[0]["standing"], "refused");
    assert_eq!(lines[0]["station"], "CP-2");
    assert_eq!(lines[1]["standing"], "counted");

    // The other 2 kWh and the 16 of the morning are the next year's.
    let next = depot.read("quota/2027").await;
    assert_eq!(next["points"]["lines"]["items"][0]["mwh"], "0.018");

    let made = depot
        .write("POST", "quota/2026/points/make", Value::Null)
        .await;
    let digest = made["digest"].as_str().unwrap().to_owned();
    let (status, csv) = depot
        .ask(
            &["read"],
            "GET",
            &format!("quota/2026/points/{digest}/file"),
            &Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let rows: Vec<&str> = csv.trim_start_matches('\u{feff}').split("\r\n").collect();
    assert_eq!(
        rows[1..],
        [
            "1;Stadtwerke Musterstadt GmbH;1234567;DE*ABC*E00001;Ja;150;Invalidenstrasse;1;;\
             10115;Berlin;01.01.2026;31.12.2026;0,02875;;;;;",
            "",
        ]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sr_514_a_point_is_notified_once_a_year_with_the_file_that_was_made() {
    let dir = scratch("filed");
    let points = [public(), unregistered()];
    let mut depot = Depot::on(spooled(&dir), &points);
    let (addr, server) = serve(Arc::clone(&depot.csmsd)).await;
    let point = connect(&addr, "CP-1");
    point.call(boot()).await.unwrap();
    depot
        .charge(&point, datetime!(2026-07-01 10:00 UTC), "10.000")
        .await;
    depot.declare().await;

    // Not while the year runs: a point has one notification.
    assert_eq!(
        depot
            .refused("POST", "quota/2026/points/make", Value::Null)
            .await,
        "year_running"
    );
    depot.at(datetime!(2027-01-15 09:00 UTC));
    let first = depot
        .write("POST", "quota/2026/points/make", Value::Null)
        .await["digest"]
        .clone();

    // A station that was offline hands in a charge of 2026 afterwards: the file
    // stays what it was, and the page says that the figures moved on.
    depot
        .charge(&point, datetime!(2026-08-01 10:00 UTC), "5.000")
        .await;
    drop(point);
    server.abort();
    depot.at(datetime!(2027-01-20 09:00 UTC));
    let year = depot.read("quota/2026").await;
    assert_eq!(year["points"]["made"]["changed"], true);
    assert_eq!(year["points"]["made"]["totals"]["mwh"], "0.01");
    let second = depot
        .write("POST", "quota/2026/points/make", Value::Null)
        .await["digest"]
        .clone();
    assert_ne!(first, second);

    let filed = "quota/2026/points/filed";
    let on = |digest: &Value, day: &str| json!({"digest": digest, "on": day, "reference": "V-7"});
    for (body, why) in [
        (on(&first, "2027-01-20"), "stale"),
        (on(&second, "2027-01-21"), "in_future"),
        (on(&second, "2027-01-19"), "before_made"),
    ] {
        assert_eq!(depot.refused("POST", filed, body).await, why);
    }
    depot.write("POST", filed, on(&second, "2027-01-20")).await;

    // Final, also for a csmsd that starts again: no second file for the point,
    // and nothing about it moves.
    let copy = scratch("again");
    copied(&dir, &copy);
    drop(depot);
    let mut depot = Depot::on(spooled(&copy), &points);
    depot.at(datetime!(2027-01-20 10:00 UTC));
    assert_eq!(
        depot
            .refused("POST", filed, on(&second, "2027-01-20"))
            .await,
        "stale"
    );
    assert_eq!(
        depot
            .refused("POST", "quota/2026/points/make", Value::Null)
            .await,
        "nothing"
    );
    let supply = json!({"supply": {
        "source": "photovoltaics", "kwh": "1", "proof": "N-1",
        "evidence": {"same_connection_point": true, "quarter_hourly": true, "duty_of_care": true},
    }});
    assert_eq!(
        depot
            .refused("PUT", "quota/2026/supplies/DE*ABC*E00001", supply)
            .await,
        "already_filed"
    );
    let mut other = declaration();
    other["third_party"] = json!({"name": "Quote GmbH", "agreed_on": "2026-01-01"});
    assert_eq!(
        depot.refused("PUT", "quota/2026/declaration", other).await,
        "third_party_fixed"
    );
    let year = depot.read("quota/2026").await;
    assert_eq!(year["points"]["filed"][0]["filed_on"], "2027-01-20");
    assert_eq!(year["points"]["filed"][0]["reference"], "V-7");
    assert_eq!(year["points"]["filed"][0]["totals"]["mwh"], "0.015");
    let lines = year["points"]["lines"]["items"].as_array().unwrap();
    assert!(lines.iter().any(|line| line["standing"] == "filed"));

    depot.at(datetime!(2027-03-01 09:00 UTC));
    assert_eq!(
        depot
            .refused("POST", "quota/2026/points/make", Value::Null)
            .await,
        "deadline_passed"
    );
    assert_eq!(depot.read("today").await["quota"], Value::Null);
    drop(depot);
    for used in [dir, copy] {
        let _ = std::fs::remove_dir_all(used);
    }
}

fn scratch(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "emob-quota-{name}-{}-{}",
        std::process::id(),
        OffsetDateTime::now_utc().unix_timestamp_nanos()
    ))
}

/// Bodies in clear, personal values apart: what is not marked personal shows.
fn spooled(dir: &Path) -> Store {
    Store::options()
        .spooled(Arc::new(emob_service::vault::DataKey::from_bytes(&[7; 32])))
        .file(dir)
        .unwrap()
}

/// The journal as another start finds it: the first keeps its lock for as long
/// as a station's connection lives.
fn copied(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let path = entry.unwrap().path();
        let into = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copied(&path, &into);
        } else {
            std::fs::copy(&path, into).unwrap();
        }
    }
}

fn bytes_under(dir: &Path) -> Vec<u8> {
    std::fs::read_dir(dir)
        .unwrap()
        .flat_map(|entry| {
            let path = entry.unwrap().path();
            if path.is_dir() {
                bytes_under(&path)
            } else {
                std::fs::read(&path).unwrap()
            }
        })
        .collect()
}

/// Holder and number: never in clear on disk, on no page, in one file, gone after
/// three years.
#[tokio::test]
async fn sr_515_a_vehicles_holder_and_number_stay_out_of_the_journal_and_the_views() {
    let dir = scratch("sealed");
    let mut depot = Depot::on(spooled(&dir), &[public()]);
    depot.at(datetime!(2027-02-01 09:00 UTC));
    depot
        .write("PUT", "quota-vehicles/Fahrer%207", vehicle())
        .await;
    let digest = depot
        .write("POST", "quota/2027/vehicles/make", Value::Null)
        .await["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    depot
        .write(
            "POST",
            "quota/2027/vehicles/filed",
            json!({"digest": digest, "on": "2027-02-01"}),
        )
        .await;

    let page = depot.read("quota/2027").await.to_string();
    let today = depot.read("today").await.to_string();
    for shown in [&page, &today] {
        assert!(!shown.contains(HOLDER) && !shown.contains(VIN));
    }
    let disk = String::from_utf8_lossy(&bytes_under(&dir)).into_owned();
    assert!(disk.contains("vehicle_kept"));
    assert!(!disk.contains(HOLDER) && !disk.contains(VIN));

    let file = format!("quota/2027/vehicles/{digest}/file");
    let (_, csv) = depot
        .ask(&["read", "finance"], "GET", &file, &Value::Null)
        .await;
    assert!(csv.ends_with(&format!(
        "1;{HOLDER};04.05.2026;{VIN};7;ja;PKW (M1);10.01.2027;\r\n"
    )));
    // Three years after the deadline of 15 November 2027 the row is gone.
    depot.at(datetime!(2030-11-16 09:00 UTC));
    let (_, csv) = depot
        .ask(&["read", "finance"], "GET", &file, &Value::Null)
        .await;
    assert!(!csv.contains(VIN));
    drop(depot);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sr_516_staff_look_and_only_finance_or_a_writer_files() {
    let mut depot = Depot::new(&[public()]);
    depot.at(datetime!(2027-02-01 09:00 UTC));
    let writes = [
        ("PUT", "quota/2026/declaration", declaration()),
        ("PUT", "quota-vehicles/Bus%2012", vehicle()),
        ("POST", "quota/2027/vehicles/make", Value::Null),
    ];
    for (method, path, body) in &writes {
        let (status, _) = depot.ask(&["read"], method, path, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let mut digest = String::new();
    for roles in [&["read", "finance"], &["read", "write"]] {
        for (method, path, body) in &writes {
            let (status, answer) = depot.ask(roles, method, path, body).await;
            assert!(status.is_success(), "{path}: {status} {answer}");
            digest = answer;
        }
    }
    let digest: Value = serde_json::from_str(&digest).unwrap();
    let file = format!(
        "quota/2027/vehicles/{}/file",
        digest["digest"].as_str().unwrap()
    );
    let (status, _) = depot.ask(&["read"], "GET", &file, &Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "the file names people");
    let (status, _) = depot
        .ask(&["read"], "GET", "quota/2027", &Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK);
    let anonymous = Request::builder()
        .uri("/v1/csmsd/quota/2027")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        depot.api.call(anonymous).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

/// What somebody typed reaches a spreadsheet as text, in its own cell.
#[tokio::test]
async fn sr_517_no_cell_of_a_file_is_a_formula_or_a_second_cell() {
    let mut depot = Depot::new(&[public()]);
    depot.at(datetime!(2027-02-01 09:00 UTC));
    let mut hostile = vehicle();
    hostile["certificate"]["holder"] = "=HYPERLINK(\"http://x\";\"y\")".into();
    depot.write("PUT", "quota-vehicles/Bus%2012", hostile).await;
    let digest = depot
        .write("POST", "quota/2027/vehicles/make", Value::Null)
        .await["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, csv) = depot
        .ask(
            &["read", "write"],
            "GET",
            &format!("quota/2027/vehicles/{digest}/file"),
            &Value::Null,
        )
        .await;
    assert!(
        csv.contains("1;\"'=HYPERLINK(\"\"http://x\"\";\"\"y\"\")\";04.05.2026;"),
        "{csv}"
    );
    let mut lines = vehicle();
    lines["certificate"]["holder"] = "Erika\r\n2;Eve".into();
    lines["certificate"]["vin"] = "WVWZZZE1ZMP012346".into();
    depot.write("PUT", "quota-vehicles/Bus%2013", lines).await;
    let digest = depot
        .write("POST", "quota/2027/vehicles/make", Value::Null)
        .await["digest"]
        .as_str()
        .unwrap()
        .to_owned();
    let (_, csv) = depot
        .ask(
            &["read", "write"],
            "GET",
            &format!("quota/2027/vehicles/{digest}/file"),
            &Value::Null,
        )
        .await;
    assert_eq!(csv.lines().count(), 3, "{csv}");
}

#[tokio::test]
async fn a_vehicle_is_recorded_once_by_its_own_reference_and_renewed_yearly() {
    let mut depot = Depot::new(&[public()]);
    depot.at(datetime!(2027-02-01 09:00 UTC));
    let with = |change: fn(&mut Value)| {
        let mut form = vehicle();
        change(&mut form);
        form
    };
    for (reference, form, why) in [
        ("AC-EM%20123E", vehicle(), "plate"),
        (
            "Bus%2012",
            with(|f| f["battery_electric"] = false.into()),
            "not_electric",
        ),
        (
            "Bus%2012",
            with(|f| f["certificate"]["vin"] = "SHORT".into()),
            "vin",
        ),
        (
            "Bus%2012",
            with(|f| f["certificate"]["check_digit"] = "77".into()),
            "check_digit",
        ),
        (
            "Bus%2012",
            with(|f| f["certificate"] = Value::Null),
            "certificate_missing",
        ),
        (
            "Bus%2012",
            with(|f| f["copy_on"] = "2027-02-02".into()),
            "in_future",
        ),
        (
            "Bus%2012",
            with(|f| f["copy_on"] = "2026-05-03".into()),
            "copy_before_registration",
        ),
    ] {
        let path = format!("quota-vehicles/{reference}");
        assert_eq!(depot.refused("PUT", &path, form).await, why);
    }
    depot
        .write("PUT", "quota-vehicles/Bus%2012", vehicle())
        .await;
    assert_eq!(
        depot
            .refused("PUT", "quota-vehicles/Bus%2013", vehicle())
            .await,
        "vin_taken"
    );

    // In October a year-old copy stops counting, and the page says so.
    depot.at(datetime!(2028-01-11 09:00 UTC));
    let year = depot.read("quota/2028").await;
    assert_eq!(
        year["vehicles"]["lines"]["items"][0]["gaps"],
        json!(["copy_outdated"])
    );
    depot.at(datetime!(2028-10-02 09:00 UTC));
    assert_eq!(depot.read("today").await["quota"]["unfiled"], 1);
    // A renewed copy keeps the certificate on file.
    let renewed = with(|f| {
        f["copy_on"] = "2028-10-01".into();
        f["certificate"] = Value::Null;
    });
    depot.write("PUT", "quota-vehicles/Bus%2012", renewed).await;
    let year = depot.read("quota/2028").await;
    assert_eq!(year["vehicles"]["lines"]["items"][0]["standing"], "counted");
    // No emissions value is known for 2028: refused by name, not guessed.
    assert_eq!(year["vehicles"]["closed"], "not_announced");
    depot
        .ask(
            &["read", "write"],
            "DELETE",
            "quota-vehicles/Bus%2012",
            &Value::Null,
        )
        .await;
    let year = depot.read("quota/2028").await;
    assert_eq!(year["vehicles"]["lines"]["total"], 0);
}

/// `[38k §8(1) S. 5]`: a second notification for others needs 500 MWh before.
#[tokio::test]
async fn a_second_notification_for_others_needs_a_large_first_one() {
    let mut depot = Depot::new(&[public()]);
    depot.at(datetime!(2027-02-01 09:00 UTC));
    let file = |digest: &Value| json!({"digest": digest["digest"], "on": "2027-02-01"});
    depot
        .write("PUT", "quota-vehicles/Fahrer%207", vehicle())
        .await;
    let make = "quota/2027/vehicles/make";
    let first = depot.write("POST", make, Value::Null).await;
    depot
        .write("POST", "quota/2027/vehicles/filed", file(&first))
        .await;

    // The filed vehicle under another name is still the filed vehicle.
    depot
        .write("DELETE", "quota-vehicles/Fahrer%207", Value::Null)
        .await;
    depot
        .write("PUT", "quota-vehicles/Fahrer%207a", vehicle())
        .await;
    assert_eq!(depot.refused("POST", make, Value::Null).await, "nothing");

    let mut other = vehicle();
    other["certificate"]["vin"] = "WVWZZZE1ZMP012346".into();
    depot
        .write("PUT", "quota-vehicles/Fahrer%208", other.clone())
        .await;
    assert_eq!(
        depot.refused("POST", make, Value::Null).await,
        "previous_too_small"
    );
    // Its own vehicle the operator may notify any time.
    other["designated_on"] = Value::Null;
    depot.write("PUT", "quota-vehicles/Fahrer%208", other).await;
    depot.write("POST", make, Value::Null).await;
}

/// A retired point still files the year it charged in, and a point that was
/// private for part of the year says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_retired_point_files_its_year() {
    let mut depot = Depot::new(&[public()]);
    let (addr, server) = serve(Arc::clone(&depot.csmsd)).await;
    let point = connect(&addr, "CP-1");
    point.call(boot()).await.unwrap();
    depot
        .charge(&point, datetime!(2026-07-01 10:00 UTC), "10.000")
        .await;
    drop(point);
    server.abort();
    depot.declare().await;
    // Private for a while, and public again.
    depot.at(datetime!(2026-08-03 09:00 UTC));
    for open in [false, true] {
        let mut station = public();
        station["publicly_accessible"] = open.into();
        let change = json!({"station": station, "reason": "the car park was closed"});
        let (status, body) = depot
            .ask(&["read", "write"], "PUT", "stations/CP-1", &change)
            .await;
        assert!(status.is_success(), "{status} {body}");
    }
    let (status, body) = depot
        .ask(
            &["read", "write"],
            "POST",
            "stations/CP-1/retire",
            &json!({"reason": "taken down for good"}),
        )
        .await;
    assert!(status.is_success(), "{status} {body}");
    depot.at(datetime!(2027-01-15 09:00 UTC));
    let year = depot.read("quota/2026").await;
    let line = &year["points"]["lines"]["items"][0];
    assert_eq!(line["station"], Value::Null);
    assert_eq!(line["access_changed"], "2026-08-03");
    assert_eq!(year["points"]["ready"]["lines"], 1);
}
