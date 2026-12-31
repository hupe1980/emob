//! A site for a test: `sited` and `csmsd` through their own `daemon::run`, two
//! stations on real sockets, a provider that takes every card, and a control
//! box. Every clock is tokio's, so a test can let two hours pass.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emob_service::estate::{self, Env};
use emob_service::{Clock, Identity, Shutdown};
use ocpp_kit::engine::{Answer, CallOptions};
use ocpp_kit::testkit::{Ev, Outgoing, Wallbox};
use ocpp_kit::transport::{BasicAuthPassword, BoxFuture, Ctx, Handle, SecurityProfile, Station};
use ocpp_kit::types::DateTime;
use ocpp_kit::{RawValue, Version, v1_6, v2_0_1};
use rust_decimal::Decimal;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::{mpsc, watch};

use crate::guard::{ControlBox, Grid};

pub const TOKEN: &str = "the-token-of-the-betriebshof";

pub fn kw(value: &str) -> Decimal {
    Decimal::from_str_exact(value).expect("a decimal")
}

/// Now, and tokio's time from here on.
pub fn clock() -> Clock {
    let (wall, start) = (OffsetDateTime::now_utc(), tokio::time::Instant::now());
    Arc::new(move || wall + (tokio::time::Instant::now() - start))
}

/// Let `seconds` pass, in steps short enough for every timer to be served.
pub async fn pass(seconds: u64) {
    for _ in 0..seconds.div_ceil(5) {
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(5)).await;
        tokio::time::resume();
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

/// Wait in real time until `true`.
pub async fn until(what: &str, mut check: impl FnMut() -> bool) {
    for _ in 0..1_000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("it never came to: {what}");
}

fn free_port() -> SocketAddr {
    use std::sync::atomic::AtomicU16;
    static TAKEN: AtomicU16 = AtomicU16::new(0);
    let first = u16::try_from(std::process::id() % 100 * 100).unwrap();
    loop {
        let port = 20_000 + (first + TAKEN.fetch_add(1, Ordering::Relaxed)) % 12_000;
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            return listener.local_addr().unwrap();
        }
    }
}

fn env() -> Env {
    static SIGNING: std::sync::OnceLock<[String; 2]> = std::sync::OnceLock::new();
    let signing =
        SIGNING.get_or_init(|| std::array::from_fn(|_| emob_service::head::SigningKey::generate()));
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
        ("CSMSD_SIGNING_KEY", &signing[0]),
        ("SITED_SIGNING_KEY", &signing[1]),
        ("SITED_BETRIEBSHOF_TOKEN", TOKEN),
    ]
    .map(|(name, value)| (name, value.to_owned()))
    .into();
    Arc::new(move |name| values.get(name).cloned())
}

/// A provider that takes every card.
async fn provider(addr: SocketAddr) {
    let app = axum::Router::new().route(
        "/v1/authorize",
        axum::routing::post(
            |axum::Json(ask): axum::Json<serde_json::Value>| async move {
                axum::Json(serde_json::json!({
                    "status": "Accepted", "reason": "a contract in force",
                    "token": { "issuer": "DE*MSP", "uid": ask["uid"], "token_type": "Rfid",
                               "contract_id": "DE-MSP-C00000001-W" },
                    "reference": "a".repeat(64),
                }))
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
}

pub struct Site {
    dir: tempfile::TempDir,
    text: String,
    csmsd: SocketAddr,
    pub clock: Clock,
    csmsd_stops: Mutex<Shutdown>,
    box_identity: Mutex<Option<eebus::cert::Identity>>,
}

impl Site {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let (csmsd, empd) = (free_port(), free_port());
        let control_box =
            eebus::cert::self_signed(eebus::cert::CertParams::new(crate::guard::SHIP_ID)).unwrap();
        let text = emob_service::idp::shared()
            .in_estate(include_str!("../../../../deploy/estate.example.toml"))
            .replace("security_profile = 2", "security_profile = 1")
            .replace(r#"tls_cert = "../target/dev-tls/server.pem""#, "")
            .replace(r#"tls_key = "../target/dev-tls/server.key""#, "")
            .replace(r#"client_ca = "../target/dev-tls/ca.pem""#, "")
            .replace("messages_per_minute = 120", "messages_per_minute = 6000")
            .replace("http://127.0.0.1:9001", &format!("http://{csmsd}"))
            .replace("http://127.0.0.1:9585", &format!("http://{empd}"))
            .replace("../target/dev-tls/sited", "sited")
            .replace("127.0.0.1:4712", "127.0.0.1:0")
            .replace(
                "0000 0000 0000 0000 0000 0000 0000 0000 0000 0000",
                &control_box.ski.to_display_string(),
            );
        provider(empd).await;
        Self {
            dir,
            text,
            csmsd,
            clock: clock(),
            csmsd_stops: Mutex::default(),
            box_identity: Mutex::new(Some(control_box)),
        }
    }

    pub fn estate<T: serde::de::DeserializeOwned>(&self) -> T {
        estate::from_str(&self.text).expect("the example estate")
    }

    pub fn dir(&self) -> PathBuf {
        self.dir.path().to_owned()
    }

    pub async fn csmsd(&self) -> csmsd::daemon::Running {
        let shutdown = Shutdown::new();
        *self.csmsd_stops.lock().unwrap() = shutdown.clone();
        csmsd::daemon::run(csmsd::daemon::Options {
            ocpp: "127.0.0.1:0".parse().unwrap(),
            http: self.csmsd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: self.dir().join("journals/csmsd"),
            estate: self.estate(),
            env: env(),
            shutdown,
            identity: Identity::new("csmsd", "test"),
            clock: Arc::clone(&self.clock),
        })
        .await
        .expect("csmsd starts")
    }

    /// Take the CSMS away: no connection to it is left.
    pub async fn stop_csmsd(&self, csmsd: csmsd::daemon::Running, stations: &[&Charger]) {
        self.csmsd_stops.lock().unwrap().stop();
        for station in stations {
            station.handle.shutdown(Duration::from_secs(1)).await;
        }
        tokio::join!(csmsd.wait(), pass(60));
    }

    pub async fn sited(&self) -> sited::daemon::Running {
        let estate: sited::daemon::Estate = self.estate();
        let site = estate.site(None).expect("one site");
        sited::identity::create(&site, &self.dir()).expect("an identity");
        sited::daemon::run(sited::daemon::Options {
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: self.dir().join("journals/sited"),
            dir: self.dir(),
            site,
            estate,
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("sited", "test"),
            clock: Arc::clone(&self.clock),
        })
        .await
        .expect("sited starts")
    }

    /// The control box, dialling `sited`.
    pub fn control_box(&self, sited: &sited::daemon::Running, grid: Grid) -> GridOperator {
        let identity = {
            let mut held = self.box_identity.lock().unwrap();
            let identity = held.take().expect("one control box at a time");
            *held = Some(
                eebus::cert::Identity::from_pem(&identity.certificate_pem(), &identity.key_pem())
                    .unwrap(),
            );
            identity
        };
        GridOperator::dial(identity, self, sited, grid)
    }

    pub fn ski(&self) -> eebus::ship::Ski {
        let estate: sited::daemon::Estate = self.estate();
        sited::identity::read(&estate.site(None).unwrap(), &self.dir())
            .unwrap()
            .ski
    }
}

/// A control box that runs.
pub struct GridOperator {
    grid: watch::Sender<Grid>,
    pub told: mpsc::UnboundedReceiver<String>,
    task: tokio::task::JoinHandle<()>,
}

impl GridOperator {
    pub fn dial(
        identity: eebus::cert::Identity,
        site: &Site,
        sited: &sited::daemon::Running,
        grid: Grid,
    ) -> Self {
        let control_box =
            ControlBox::new(identity, site.ski(), sited.eebus, 4_200).expect("a control box");
        let (grid, limits) = watch::channel(grid);
        let (tell, told) = mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            if let Err(error) = control_box.run(limits, tell).await {
                panic!("the control box stopped: {error:#}");
            }
        });
        Self { grid, told, task }
    }

    pub fn says(&self, grid: Grid) {
        self.grid.send_replace(grid);
    }

    /// Wait for the box to say something that begins with `what`.
    pub async fn hears(&mut self, what: &str) {
        let heard = async {
            while let Some(said) = self.told.recv().await {
                if said.starts_with(what) {
                    return;
                }
            }
            panic!("the control box ended");
        };
        tokio::time::timeout(Duration::from_secs(30), heard)
            .await
            .unwrap_or_else(|_| panic!("the control box never said {what:?}"));
    }

    /// Fall silent.
    pub async fn silent(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

/// How a station takes a request.
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Manners {
    Obeys = 0,
    Refuses = 1,
    Silent = 2,
}

struct Shared {
    /// And how far it was brought.
    wallbox: Mutex<(Wallbox, OffsetDateTime)>,
    clock: Clock,
    manners: AtomicU8,
}

impl Shared {
    /// Bring the wallbox to now.
    fn now<T>(&self, then: impl FnOnce(&mut Wallbox) -> T) -> T {
        let now = (self.clock)();
        let mut held = self.wallbox.lock().unwrap();
        let (wallbox, then_at) = &mut *held;
        wallbox.advance((now - *then_at).unsigned_abs());
        *then_at = now;
        then(wallbox)
    }
}

struct Point(Arc<Shared>);

impl ocpp_kit::transport::Handler for Point {
    fn on_request(
        &self,
        _ctx: Ctx,
        request: ocpp_kit::engine::IncomingRequest,
    ) -> BoxFuture<'_, Result<Box<RawValue>, ocpp_kit::rpc::CallError>> {
        Box::pin(async move {
            match self.0.manners.load(Ordering::SeqCst) {
                1 => Ok(RawValue::from_string(r#"{"status":"Rejected"}"#.to_owned()).unwrap()),
                2 => std::future::pending().await,
                _ => self
                    .0
                    .now(|wallbox| wallbox.answer(&request))
                    .unwrap_or_else(|| {
                        Err(ocpp_kit::rpc::CallError::not_supported(&request.action))
                    }),
            }
        })
    }
}

fn at(instant: OffsetDateTime) -> DateTime {
    DateTime::parse(&instant.format(&Rfc3339).unwrap()).unwrap()
}

/// A station of the site, on the other end of a real socket.
pub struct Charger {
    shared: Arc<Shared>,
    pub handle: Handle,
    identity: String,
    version: Version,
}

impl Charger {
    pub async fn connect(
        site: &Site,
        csmsd: &csmsd::daemon::Running,
        identity: &str,
        version: Version,
    ) -> Self {
        let now = (site.clock)();
        let shared = Arc::new(Shared {
            wallbox: Mutex::new((
                Wallbox::new(version, at(now))
                    .max_current(16)
                    .sample_every(None),
                now,
            )),
            clock: Arc::clone(&site.clock),
            manners: AtomicU8::new(0),
        });
        let handle = Self::dial(&shared, csmsd, identity, version).await;
        Self {
            shared,
            handle,
            identity: identity.to_owned(),
            version,
        }
    }

    async fn dial(
        shared: &Arc<Shared>,
        csmsd: &csmsd::daemon::Running,
        identity: &str,
        version: Version,
    ) -> Handle {
        let handle = Station::builder()
            .identity(identity)
            .unwrap()
            .url(format!("ws://{}/ocpp", csmsd.ocpp))
            .versions([version])
            .security_profile(SecurityProfile::BasicAuth)
            .password(BasicAuthPassword::utf8("mock-station-secret").unwrap())
            .reconnect(false)
            .handler(Point(Arc::clone(shared)))
            .build()
            .unwrap()
            .spawn()
            .expect("the station connects");
        if version == Version::V1_6 {
            let boot = v1_6::BootNotificationRequest::new("Wallbox".to_owned(), "DZG".to_owned());
            handle.call(boot).await.map(|_| ()).expect("a boot");
        } else {
            let boot = v2_0_1::BootNotificationRequest::new(
                v2_0_1::ChargingStation::new("Wallbox".to_owned(), "DZG".to_owned()),
                v2_0_1::BootReason::PowerUp,
            );
            handle.call(boot).await.map(|_| ()).expect("a boot");
        }
        handle
    }

    /// Lose the link and come back, profiles kept, as a station does.
    pub async fn reconnect(&mut self, csmsd: &csmsd::daemon::Running) {
        self.handle.shutdown(Duration::from_secs(1)).await;
        self.handle = Self::dial(&self.shared, csmsd, &self.identity, self.version).await;
    }

    pub fn behaves(&self, manners: Manners) {
        self.shared.manners.store(manners as u8, Ordering::SeqCst);
    }

    async fn send(&self, sent: Vec<Outgoing>) {
        // The CSMS takes no charging needs [ISO 15118]: no car here has any.
        for message in sent
            .into_iter()
            .filter(|message| message.action != "NotifyEVChargingNeeds")
        {
            let payload = RawValue::from_string(message.payload).unwrap();
            let answer = self
                .handle
                .call_raw(message.action, payload, CallOptions::default())
                .await
                .unwrap_or_else(|error| panic!("{}: {error}", message.action));
            if let Answer::Result(answer) = answer {
                self.shared
                    .now(|wallbox| wallbox.answered(message.action, answer.get()));
            }
        }
    }

    /// A car that takes 11 kW on three phases.
    pub async fn plug_in(&self) {
        let ev = Ev::builder()
            .soc(10)
            .battery_wh(500_000)
            .phases(3)
            .current(6, 16)
            .reaction(Duration::from_secs(1))
            .build();
        let sent = self.shared.now(|wallbox| wallbox.plug_in(ev)).unwrap();
        self.send(sent).await;
    }

    pub async fn unplug(&self) {
        let (sent, _) = self.shared.now(Wallbox::unplug).unwrap();
        self.send(sent).await;
    }

    /// What the car draws now, in kW.
    pub fn draws(&self) -> Decimal {
        self.shared.now(|wallbox| {
            wallbox.ev().map_or(Decimal::ZERO, |ev| {
                kw(&ev.reading().power.to_string()) / Decimal::from(1_000)
            })
        })
    }
}

/// Ask `csmsd` over HTTP: the status and what it said.
pub async fn ask(
    running: &csmsd::daemon::Running,
    method: &str,
    path: &str,
    bearer: &str,
    body: &'static str,
) -> (u16, String) {
    let answer = reqwest::Client::new()
        .request(
            method.parse().unwrap(),
            format!("http://{}{path}", running.http),
        )
        .bearer_auth(bearer)
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    (answer.status().as_u16(), answer.text().await.unwrap())
}

/// Ask `sited` over HTTP.
pub async fn get(running: &sited::daemon::Running, path: &str, bearer: &str) -> (u16, String) {
    let answer = reqwest::Client::new()
        .get(format!("http://{}{path}", running.http))
        .bearer_auth(bearer)
        .send()
        .await
        .unwrap();
    (answer.status().as_u16(), answer.text().await.unwrap())
}
