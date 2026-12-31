//! `agentd` beside a real `csmsd` and a station of `ocpp-kit`'s test kit: a
//! fault is told, the agent acts through the gate, and `csmsd`'s journal says
//! what came of it.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentd::finding::{Kind, Outcome};
use agentd::ledger::State;
use agentd::skills::station::Pace;
use agentd::worker::Rhythm;
use emob_service::estate::{self, Env};
use emob_service::head::SigningKey;
use emob_service::journal::Journal as _;
use emob_service::webhook::{self, Delivery, Secret};
use emob_service::{Identity, Shutdown, idp};
use ocpp_kit::Version;
use ocpp_kit::testkit::MockStation;
use serde_json::{Value, json};

const WEBHOOK: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";

static EXAMPLE: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    idp::shared().in_estate(include_str!("../../../deploy/estate.example.toml"))
});

fn env() -> Env {
    static KEYS: std::sync::LazyLock<[String; 2]> =
        std::sync::LazyLock::new(|| [SigningKey::generate(), SigningKey::generate()]);
    Arc::new(|name| {
        Some(match name {
            "EMOB_WEBHOOK_SECRET" => WEBHOOK.to_owned(),
            "EMOB_SERVICE_TOKEN" => "service-token".to_owned(),
            "SITED_BETRIEBSHOF_TOKEN" => "site-token".to_owned(),
            "CSMSD_DATA_KEY" => "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=".to_owned(),
            "CSMSD_SIGNING_KEY" => KEYS[0].clone(),
            "AGENTD_SIGNING_KEY" => KEYS[1].clone(),
            "STATION_RECOVERY_SIGNING_KEY" => idp::agent_seed(RECOVERY).to_owned(),
            "INVOICE_CORRECTION_SIGNING_KEY" => idp::agent_seed("invoice_correction").to_owned(),
            name if name.ends_with("_CLIENT_SECRET") => idp::shared().client_secret().to_owned(),
            _ => return None,
        })
    })
}

/// Seconds where a deployment has minutes.
const HURRY: Rhythm = Rhythm {
    review: Duration::from_secs(2),
    tick: Duration::from_millis(100),
    lease: Duration::from_secs(2),
    pace: Pace {
        report: Duration::from_secs(1),
        look: Duration::from_secs(1),
        looks: 4,
        backoff: Duration::from_secs(1),
        attempts: 2,
        quiet: Duration::from_hours(1),
    },
};

fn free() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// A provider that takes every card.
async fn provider() -> SocketAddr {
    let answer = json!({
        "status": "Accepted", "reason": "in force",
        "token": {
            "issuer": "DE*MSP", "uid": "04A2B3C4D5E6F7", "token_type": "Rfid",
            "contract_id": "DE-MSP-C00000001-W"
        },
        "reference": "a".repeat(64),
    });
    let routes = axum::Router::new().fallback(move || {
        let answer = axum::Json(answer.clone());
        async move { answer }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    at
}

struct Plant {
    dir: tempfile::TempDir,
    text: String,
    csmsd: csmsd::daemon::Running,
    http: SocketAddr,
    agentd: Option<agentd::daemon::Running>,
}

impl Plant {
    /// The example estate on free ports, changed by `edit`.
    async fn start(edit: impl FnOnce(String) -> String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (http, shell, empd) = (free(), free(), provider().await);
        let text = edit(
            EXAMPLE
                .replace("security_profile = 2", "security_profile = 1")
                .replace(r#"tls_cert = "../target/dev-tls/server.pem""#, "")
                .replace(r#"tls_key = "../target/dev-tls/server.key""#, "")
                .replace(r#"client_ca = "../target/dev-tls/ca.pem""#, "")
                .replace("http://127.0.0.1:9580", &format!("http://{http}"))
                .replace("http://127.0.0.1:9001", &format!("http://{shell}"))
                .replace("http://127.0.0.1:9585", &format!("http://{empd}"))
                .replace("retry_secs = 5", "retry_secs = 1"),
        );
        let csmsd = csmsd::daemon::run(csmsd::daemon::Options {
            ocpp: "127.0.0.1:0".parse().unwrap(),
            http: shell,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: dir.path().join("csmsd"),
            estate: estate::from_str(&text).unwrap(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("csmsd", "test"),
            clock: emob_service::system_clock(),
        })
        .await
        .expect("csmsd starts");
        let mut plant = Self {
            dir,
            text,
            csmsd,
            http,
            agentd: None,
        };
        plant.wake().await;
        plant
    }

    /// Start `agentd` over what the one before it left.
    async fn wake(&mut self) {
        let agentd = agentd::daemon::run(agentd::daemon::Options {
            http: self.http,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: self.journal(),
            estate: estate::from_str(&self.text).unwrap(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("agentd", "test"),
            clock: emob_service::system_clock(),
            rhythm: Some(HURRY),
        })
        .await
        .expect("agentd starts");
        self.agentd = Some(agentd);
    }

    fn journal(&self) -> PathBuf {
        self.dir.path().join("agentd")
    }

    fn state<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        self.agentd.as_ref().unwrap().agentd.with_state(read)
    }

    /// Wait until `seen` says something about the agents' state.
    async fn until<T>(&self, what: &str, seen: impl Fn(&State) -> Option<T>) -> T {
        for _ in 0..900 {
            if let Some(found) = self.state(&seen) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let state = self.state(|state| format!("{:?} {:?}", state.done, state.last));
        panic!("not within 90 s: {what}: {state}");
    }

    /// The commands `csmsd` journalled as sent: tool and station.
    fn sent(&self) -> Vec<String> {
        self.csmsd.csmsd.with_journal(|journal| {
            journal
                .records()
                .unwrap()
                .into_iter()
                .filter(|record| record.kind == "agent_sent")
                .map(|record| {
                    let body: Value = serde_json::from_str(&record.body).unwrap();
                    body["tool"].as_str().unwrap().to_owned()
                })
                .collect()
        })
    }

    fn resets(&self) -> usize {
        self.sent().iter().filter(|tool| *tool == "reset").count()
    }

    async fn ask(&self, token: &str, method: reqwest::Method, path: &str) -> (u16, Value) {
        let answer = reqwest::Client::new()
            .request(method, format!("http://{}{path}", self.http))
            .bearer_auth(token)
            .send()
            .await
            .unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    /// Deliver `event` as `csmsd` does, signed with `secret` at `at`.
    async fn deliver(&self, event: &Value, secret: &str, at: time::OffsetDateTime) -> u16 {
        let body = event.to_string();
        let id = event["id"].as_str().unwrap();
        let secret = Secret::standard(secret).unwrap();
        let signature = webhook::sign(&Delivery::new(id, at, body.as_bytes()), &secret).unwrap();
        reqwest::Client::new()
            .post(format!("http://{}/webhook", self.http))
            .header(webhook::ID_HEADER, id)
            .header(webhook::TIMESTAMP_HEADER, at.unix_timestamp())
            .header(webhook::SIGNATURE_HEADER, signature)
            .body(body)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

/// An OCPP 1.6 station that takes every command and does what `reset` says.
struct Point {
    station: MockStation,
    /// Resets it got.
    resets: Arc<Mutex<usize>>,
    /// How often it was asked for its status.
    asked: Arc<Mutex<usize>>,
}

impl Point {
    async fn connect(plant: &Plant, slow: &Arc<AtomicBool>) -> Self {
        let (resets, asked) = (
            Arc::<Mutex<usize>>::default(),
            Arc::<Mutex<usize>>::default(),
        );
        let (seen, slow) = (Arc::clone(&resets), Arc::clone(slow));
        let questions = Arc::clone(&asked);
        let station = MockStation::builder("CP-1")
            .versions([Version::V1_6])
            .answer(move |_, request| {
                if request.action == "TriggerMessage" {
                    *questions.lock().unwrap() += 1;
                }
                if request.action == "Reset" {
                    *seen.lock().unwrap() += 1;
                    if slow.load(Ordering::SeqCst) {
                        tokio::task::block_in_place(|| {
                            std::thread::sleep(Duration::from_secs(3));
                        });
                    }
                }
                let answer = json!({ "status": "Accepted" }).to_string();
                Ok(ocpp_kit::RawValue::from_string(answer).unwrap())
            })
            .connect(&format!("ws://{}/ocpp", plant.csmsd.ocpp))
            .expect("a station");
        station.boot(Version::V1_6).await.expect("a boot answer");
        Self {
            station,
            resets,
            asked,
        }
    }

    async fn call(&self, action: &str, payload: Value) -> Value {
        let payload = ocpp_kit::RawValue::from_string(payload.to_string()).unwrap();
        let options = ocpp_kit::engine::CallOptions::default();
        let handle = self.station.handle();
        let answer = handle.call_raw(action, payload, options).await;
        let answer = answer.expect("csmsd answers").into_payload().unwrap();
        serde_json::from_str(answer.get()).unwrap()
    }

    async fn says(&self, status: &str, error: &str) {
        let at = time::OffsetDateTime::now_utc();
        let at = at.format(&time::format_description::well_known::Rfc3339);
        let report = json!({
            "connectorId": 1, "status": status, "errorCode": error, "timestamp": at.unwrap(),
        });
        self.call("StatusNotification", report).await;
    }

    fn resets(&self) -> usize {
        *self.resets.lock().unwrap()
    }

    /// Wait for the `n`th reset.
    async fn reset(&self, n: usize) {
        for _ in 0..800 {
            if self.resets() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("reset {n} never came");
    }
}

fn quick() -> Arc<AtomicBool> {
    Arc::default()
}

const RECOVERY: &str = "station_recovery";

fn ended(state: &State) -> Option<(Outcome, usize)> {
    let done = state.done.iter().rev().find(|d| d.agent == RECOVERY)?;
    Some((done.outcome, done.steps.len()))
}

// 071-agents-do-the-work/SR-493, SR-502
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_502_a_told_fault_is_reset_and_recovered_is_what_csmsd_sees() {
    let plant = Plant::start(|text| text).await;
    let point = Point::connect(&plant, &quick()).await;
    point.says("Available", "NoError").await;
    point.says("Faulted", "InternalError").await;
    point.reset(1).await;
    // An accepted reset is no recovery: the work is open until the point is well.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(plant.state(ended), None);
    point.says("Available", "NoError").await;
    let (outcome, steps) = plant.until("a recovery", ended).await;
    assert_eq!((outcome, steps), (Outcome::Recovered, 2));
    assert_eq!(plant.sent(), ["trigger_message", "reset"]);
    assert_eq!(plant.state(|state| faults(state).count()), 0);
    // The same fault again within the hour is a person's.
    point.says("Faulted", "InternalError").await;
    let finding = plant
        .until("a finding", |state| faults(state).next().cloned())
        .await;
    assert_eq!(finding.finding.subject, "CP-1");
    assert!(finding.finding.headline.en.contains("fails again"));
    assert_eq!(plant.resets(), 1);
    // The desk reads all of it.
    let staff = idp::bearer("leser", &["read"]);
    let (status, today) = plant
        .ask(staff, reqwest::Method::GET, "/v1/agentd/today")
        .await;
    assert_eq!(status, 200);
    // The costly one first, the question to the operator last.
    assert_eq!(today["findings"][0]["subject"], "CP-1", "{today}");
    assert_eq!(today["agents"].as_array().unwrap().len(), 5);
    let recovered = |done: &Value| done["outcome"] == "recovered";
    assert!(today["done"].as_array().unwrap().iter().any(recovered));
    assert_eq!(
        plant
            .ask("nobody", reqwest::Method::GET, "/v1/agentd/today")
            .await
            .0,
        401
    );
}

// 071-agents-do-the-work/SR-501
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_501_a_fault_that_stays_is_one_entry_with_what_was_tried_until_it_is_gone() {
    let plant = Plant::start(|text| text).await;
    let point = Point::connect(&plant, &quick()).await;
    point.says("Faulted", "ReaderFailure").await;
    let finding = plant
        .until("a finding", |state| faults(state).next().cloned())
        .await;
    let tried: Vec<_> = finding
        .finding
        .tried
        .iter()
        .map(|s| s.tool.as_str())
        .collect();
    assert_eq!(tried, ["trigger_message", "reset", "reset"], "{finding:?}");
    assert_eq!(finding.finding.kind, Kind::Station);
    assert_eq!(finding.finding.fault.as_deref(), Some("ReaderFailure"));
    // Told again, by the station and by every review: one entry, no reset more.
    point.says("Faulted", "ReaderFailure").await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(plant.state(|state| faults(state).count()), 1);
    assert_eq!(point.resets(), 2);
    point.says("Available", "NoError").await;
    plant
        .until("no finding", |state| {
            (faults(state).count() == 0).then_some(())
        })
        .await;
}

// 071-agents-do-the-work/SR-497
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_497_a_ground_fault_is_a_persons_at_once_and_nothing_is_sent() {
    let plant = Plant::start(|text| text).await;
    let point = Point::connect(&plant, &quick()).await;
    point.says("Faulted", "GroundFailure").await;
    let finding = plant
        .until("a finding", |state| state.findings().next().cloned())
        .await;
    assert!(finding.finding.tried.is_empty());
    assert!(plant.sent().is_empty(), "{:?}", plant.sent());
}

/// What the agents found at the stations, without the reviews' findings.
fn faults(state: &State) -> impl Iterator<Item = &agentd::ledger::Standing> {
    state
        .findings()
        .filter(|standing| standing.finding.kind == Kind::Station)
}

// 071-agents-do-the-work/SR-502
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_502_a_station_somebody_charges_at_is_left_alone_until_the_session_ends() {
    let plant = Plant::start(|text| text).await;
    let point = Point::connect(&plant, &quick()).await;
    let started = point
        .call(
            "StartTransaction",
            json!({
                "connectorId": 1, "idTag": "04A2B3C4D5E6F7", "meterStart": 0,
                "timestamp": "2026-09-01T08:00:00Z",
            }),
        )
        .await;
    assert_eq!(started["idTagInfo"]["status"], "Accepted", "{started}");
    let transaction = started["transactionId"].clone();
    point.says("Faulted", "InternalError").await;
    // Longer than a review: neither the event nor a review touches it.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(point.resets(), 0);
    assert!(plant.sent().iter().all(|tool| tool != "reset"));
    point
        .call(
            "StopTransaction",
            json!({
                "transactionId": transaction, "meterStop": 0,
                "timestamp": "2026-09-01T08:10:00Z",
            }),
        )
        .await;
    // No event says so: the next review finds it.
    point.reset(1).await;
}

// 071-agents-do-the-work/SR-494, SR-495
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_494_a_crash_between_a_reset_and_its_answer_sends_no_second_one() {
    let mut plant = Plant::start(|text| text).await;
    let slow = Arc::new(AtomicBool::new(true));
    let point = Point::connect(&plant, &slow).await;
    point.says("Faulted", "InternalError").await;
    point.reset(1).await;
    // The frame is at the station and the answer is not: agentd dies here.
    plant.agentd.take().unwrap().kill().await;
    slow.store(false, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(3)).await;
    plant.wake().await;
    let busy = plant.state(|state| state.busy(RECOVERY, "CP-1"));
    assert!(busy, "the work goes on");
    // The run resumes and asks for the same command under the same key, while
    // the station has come back.
    tokio::time::sleep(Duration::from_secs(1)).await;
    point.says("Available", "NoError").await;
    let (outcome, _) = plant.until("an end", ended).await;
    assert_eq!(outcome, Outcome::Recovered);
    assert_eq!(point.resets(), 1, "one reset reached the station");
    assert_eq!(plant.resets(), 1);
}

// 071-agents-do-the-work/SR-498
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_498_a_paused_agent_opens_nothing_and_a_review_catches_up_when_it_goes_on() {
    let mut plant = Plant::start(|text| text).await;
    let point = Point::connect(&plant, &quick()).await;
    let (reader, writer) = (
        idp::bearer("leser", &["read"]),
        idp::bearer("leitstelle", &["read", "write"]),
    );
    // csmsd decides it, and agentd asks there.
    let at = format!("http://{}/v1/csmsd/agents/{RECOVERY}", plant.csmsd.http);
    let switch = async |token: &str, to: &str| {
        let request = reqwest::Client::new().post(format!("{at}/{to}"));
        let answer = request.bearer_auth(token).send().await.unwrap();
        answer.status().as_u16()
    };
    for (token, status) in [
        (reader, 403),
        (idp::agent_bearer(RECOVERY), 401),
        (writer, 204),
    ] {
        assert_eq!(switch(token, "pause").await, status);
    }
    point.says("Faulted", "InternalError").await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let idle = |plant: &Plant| plant.state(|state| !state.busy(RECOVERY, "CP-1"));
    assert!(idle(&plant));
    // Paused, or nobody can say: a restarted agentd begins nothing either way.
    let text = plant.text.clone();
    let shell = format!("http://{}", plant.csmsd.http);
    for csmsd in ["http://127.0.0.1:1", &shell] {
        plant.agentd.take().unwrap().kill().await;
        plant.text = text.replace(&shell, csmsd);
        plant.wake().await;
        let now = time::OffsetDateTime::now_utc();
        let event = faulted(&plant, &format!("told-{csmsd}"));
        assert_eq!(plant.deliver(&event, WEBHOOK, now).await, 202);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(idle(&plant), "{csmsd}");
        let trouble = plant.agentd.as_ref().unwrap().agentd.trouble(RECOVERY);
        assert_eq!(trouble.is_some(), csmsd != shell, "{trouble:?}");
    }
    assert_eq!(point.resets(), 0);
    assert_eq!(switch(writer, "resume").await, 204);
    point.reset(1).await;
}

// 071-agents-do-the-work/SR-502
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_502_a_station_that_dates_nothing_is_recovered_too() {
    let plant = Plant::start(|text| text).await;
    let point = Point::connect(&plant, &quick()).await;
    let undated = async |status: &str, error: &str| {
        let report = json!({ "connectorId": 1, "status": status, "errorCode": error });
        point.call("StatusNotification", report).await;
    };
    // It answers each question for its status, as a real one does.
    undated("Faulted", "InternalError").await;
    let mut answered = 0;
    for _ in 0..900 {
        if point.resets() > 0 {
            break;
        }
        let asked = *point.asked.lock().unwrap();
        if asked > answered {
            answered = asked;
            undated("Faulted", "InternalError").await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    point.reset(1).await;
    undated("Available", "NoError").await;
    let recovered = |state: &State| {
        let mut done = state.done.iter();
        done.find(|done| done.outcome == Outcome::Recovered)
            .map(|_| ())
    };
    plant.until("a recovery", recovered).await;
}

fn faulted(plant: &Plant, id: &str) -> Value {
    let estate: agentd::estate::Estate = estate::from_str(&plant.text).unwrap();
    let emitter = emob_service::cloudevent::Emitter::new(&estate.deployment, "csmsd");
    let at = time::OffsetDateTime::now_utc();
    let event = emitter
        .event(
            id.to_owned(),
            &emob_events::point::CHANGED,
            "CP-1".to_owned(),
            &emob_events::envelope::Cause::by(&emob_service::Actor::Timer),
            at,
            emob_events::point::Changed {
                station: "CP-1".into(),
                evse: "DE*ABC*E00001".parse().unwrap(),
                status: "faulted".into(),
                fault: Some("InternalError".into()),
                at,
            },
        )
        .unwrap();
    serde_json::to_value(event).unwrap()
}

// 071-agents-do-the-work/SR-493
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_493_only_csmsds_signed_event_opens_a_work_and_one_twice_opens_one() {
    let mut plant = Plant::start(|text| text).await;
    let now = time::OffsetDateTime::now_utc();
    let event = faulted(&plant, "told-once");
    let other = "whsec_c3Vic2NyaWJlci1rZXktZm9yLXRoZS10ZXN0";
    assert_eq!(plant.deliver(&event, other, now).await, 401);
    let old = now - time::Duration::hours(1);
    assert_eq!(plant.deliver(&event, WEBHOOK, old).await, 401);
    let mut foreign = event.clone();
    foreign["source"] = "https://elsewhere.example/tenants/x/emob/csmsd".into();
    assert_eq!(plant.deliver(&foreign, WEBHOOK, now).await, 422);
    assert!(plant.state(|state| !state.knows("station_recovery:told-once")));
    assert_eq!(plant.deliver(&event, WEBHOOK, now).await, 202);
    // CP-1 is not connected: the agent looks, and has nothing to do.
    plant
        .until("an end", |state| {
            (!state.busy(RECOVERY, "CP-1")).then_some(())
        })
        .await;
    assert!(plant.state(|state| state.knows("station_recovery:told-once")));
    let opened = |plant: &Plant| {
        let agentd = &plant.agentd.as_ref().unwrap().agentd;
        let records = agentd.with_journal(|journal| journal.records().unwrap());
        records.iter().filter(|r| r.kind == "opened").count()
    };
    let before = opened(&plant);
    assert_eq!(plant.deliver(&event, WEBHOOK, now).await, 202);
    plant.agentd.take().unwrap().kill().await;
    plant.wake().await;
    assert_eq!(
        plant.deliver(&event, WEBHOOK, now).await,
        202,
        "known after a restart"
    );
    assert_eq!(opened(&plant), before);
    // An event no agent takes is taken and counted.
    let mut invoice = event;
    invoice["type"] = emob_events::invoice::ISSUED.kind.into();
    invoice["dataschema"] = emob_events::invoice::ISSUED.dataschema.into();
    invoice["dataclassification"] = "confidential".into();
    assert_eq!(plant.deliver(&invoice, WEBHOOK, now).await, 202);
    assert_eq!(plant.agentd.as_ref().unwrap().agentd.ignored(), 1);
}

// 071-agents-do-the-work/SR-499, SR-500
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_499_agentd_has_no_route_for_what_no_manifest_grants_and_csmsd_refuses_the_rest() {
    use agentplane::tools::{ToolError, ToolId};
    let plant = Plant::start(|text| text).await;
    let point = Point::connect(&plant, &quick()).await;
    point.says("Available", "NoError").await;
    let services = format!("http://{}", plant.csmsd.http);
    let sign_in = estate::from_str::<agentd::estate::Estate>(&plant.text)
        .unwrap()
        .staff
        .unwrap()
        .sign_in;
    let login = |agent: &str| {
        let provider = emob_service::oidc::Provider::new(&estate::SignIn {
            client_id: agent.to_owned(),
            audience: idp::AGENT_AUDIENCE.to_owned(),
            ..sign_in.clone()
        });
        let secret = emob_service::config::Secret::new(idp::shared().client_secret());
        agentd::gate::Credentials {
            agent: agent.to_owned(),
            provider,
            secret,
            key: Some(idp::agent_key(agent)),
        }
    };
    let gate = agentd::gate::Gate::new(
        &services,
        &services,
        ["tariff_review", "invoice_correction"].map(login),
    )
    .unwrap();
    let ask = async |agent: &str, server: &str, tool: &str| {
        let arguments = json!({ "station": "CP-1", "invoice": "R-1" });
        gate.request(
            agent,
            &ToolId::new(server, tool),
            &arguments,
            Some("run"),
            Some("key"),
        )
        .await
    };
    // No route: not a person's confirmation, not a limit, not a price.
    for (server, tool) in [
        ("billd", "confirm_cancellation"),
        ("csmsd", "set_tariff"),
        ("csmsd", "remote_start"),
        ("sited", "limit"),
    ] {
        let refused = ask("invoice_correction", server, tool).await.unwrap_err();
        assert!(matches!(refused, ToolError::Refused { .. }), "{refused}");
    }
    // A route, asked by an agent whose manifest does not grant it.
    let refused = ask("tariff_review", "csmsd", "stations").await.unwrap_err();
    assert!(matches!(refused, ToolError::Refused { .. }), "{refused}");
    // The estate names no key for an agent that only reads.
    let answered = ask("tariff_review", "csmsd", "reset").await.unwrap();
    assert_eq!(answered["reason"], "signature_invalid");
    assert!(ask("tariff_review", "csmsd", "offers").await.is_ok());
    assert_eq!(point.resets(), 0);
}

// 071-agents-do-the-work/SR-501
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sr_501_the_reviews_read_csmsd_and_run_again_only_when_something_changed() {
    let plant =
        Plant::start(|text| text.replacen("iec62196_t2_combo", "iec62196_t1_combo", 1)).await;
    let duty = plant
        .until("a duty", |state| {
            state
                .findings()
                .find(|s| s.finding.kind == Kind::Duty)
                .cloned()
        })
        .await;
    assert_eq!(duty.agent, "compliance_sweep");
    assert_eq!(duty.finding.evidence, ["DE*ABC*E00001"], "{duty:?}");
    assert!(duty.finding.cite.is_some() && duty.finding.next.is_some());
    let first = plant
        .until("three reviews", |state| {
            (state.last.len() == 3).then(|| state.last.clone())
        })
        .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let later = plant.state(|state| state.last.clone());
    assert_eq!(first, later, "two reviews on, nothing was run again");
}
