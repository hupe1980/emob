//! Hostile partners against the running `roamd`.
//!
//! `ocpi-kit` fuzzes its own model. What it cannot reach is `roamd`: a push
//! that parses can still break a session's state, a stored record or a
//! tenant check. So the kit's own sample objects — sessions and records to
//! the eMSP side, cards and commands to the CPO side — are pushed by
//! registered partners in sequences, mutated by `emob-sim`'s field-aware
//! mutator and by the rules of OCPI: a body whose id disagrees with its path,
//! a patch of nothing, a record pushed twice with another body, a session
//! that goes from `COMPLETED` back to `ACTIVE`, an owner the partner never
//! declared, another partner's token, a document of OCPI 2.2.1 where 2.3.0
//! is spoken.
//!
//! After every sequence the oracles hold, or the run stops with the seed and
//! the sequence:
//!
//! - nothing panicked, every request was answered — a compliant one in
//!   OCPI, at the URL the node advertised — and `versions` still is;
//! - a stored session only moves forward: from `PENDING` or `RESERVATION`
//!   to `ACTIVE` to `COMPLETED` or `INVALID`, which are final;
//! - a record once stored never changes;
//! - nothing is stored, and no write succeeds, under a party the partner did
//!   not declare.
//!
//! `EMOB_FUZZ_SECONDS` (default 3) bounds the run, `EMOB_FUZZ_SEED` (default a
//! fixed constant, `random` for a fresh one) starts it. A failure is written
//! to `target/hostile/`; a committed one in `tests/hostile/` is replayed on
//! every run.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use emob_service::estate::{self, Env};
use emob_service::{Identity, Shutdown};
use emob_sim::Rng;
use emob_sim::hostile::{mutate, render_payload};
use ocpi_kit::VersionNumber;
use ocpi_kit::client::{ClientConfig, OcpiClient};
use ocpi_kit::server::InMemoryTokenStore;
use ocpi_kit::transport::CredentialsToken;
use ocpi_kit::types::Url as KitUrl;
use serde_json::{Value, json};

const DEMO: &str = include_str!("../../../deploy/estate.example.toml");
const SEED: u64 = 0x0060_F022;
const CARD: &str = "04A1B2C3D4E5F6";
const TOKEN_A_CPO: &str = "token-a-for-de-msp";
const TOKEN_A_OTHER_CPO: &str = "token-a-for-de-cpb";
const TOKEN_A_EMSP: &str = "token-a-for-de-emx";
const TOKEN_B_OF_THE_PEERS: &str = "TOKEN-B-FROM-THE-PEER";

/// The partners: `DE*MSP` as the CPO `NL*TNM`, `DE*CPB` as the CPO
/// `BE*ALT`, `DE*EMX` as an eMSP.
const PARTNERS: &str = r#"
[[partners]]
party = "DE*CPB"
cdr_owners = ["BE*ALT"]
token_a_env = "EMOB_PARTNER_DE_CPB_TOKEN_A"
billing = { name = "CPB GmbH", street = "Weg 1", post_code = "10115", city = "Berlin", country = "DE", vat_id = "DE123456780" }

[[partners]]
party = "DE*EMX"
token_a_env = "EMOB_PARTNER_DE_EMX_TOKEN_A"
billing = { name = "EMX GmbH", street = "Weg 2", post_code = "10115", city = "Berlin", country = "DE", vat_id = "DE123456781" }
"#;

// ── panics ──────────────────────────────────────────────────────────────────

fn panics() -> &'static Mutex<Vec<String>> {
    static PANICS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    PANICS.get_or_init(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if let Some(list) = PANICS.get() {
                list.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(info.to_string());
            }
            previous(info);
        }));
        Mutex::new(Vec::new())
    })
}

fn panicked() -> Option<String> {
    panics()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .first()
        .cloned()
}

// ── the node ────────────────────────────────────────────────────────────────

fn env() -> Env {
    static SIGNING: OnceLock<String> = OnceLock::new();
    let signing = SIGNING
        .get_or_init(emob_service::head::SigningKey::generate)
        .clone();
    let values: BTreeMap<&str, String> = [
        (
            "EMOB_WEBHOOK_SECRET",
            "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw",
        ),
        ("EMOB_SERVICE_TOKEN", "service-token"),
        ("EMOB_DESK_READ_TOKEN", "reader-token"),
        ("EMOB_OPERATOR_TOKEN", "operator-token"),
        (
            "ROAMD_DATA_KEY",
            "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=",
        ),
        ("EMOB_PARTNER_DE_MSP_TOKEN_A", TOKEN_A_CPO),
        ("EMOB_PARTNER_DE_CPB_TOKEN_A", TOKEN_A_OTHER_CPO),
        ("EMOB_PARTNER_DE_EMX_TOKEN_A", TOKEN_A_EMSP),
    ]
    .into_iter()
    .map(|(name, value)| (name, value.to_owned()))
    .chain([("ROAMD_SIGNING_KEY", signing)])
    .collect();
    Arc::new(move |name| values.get(name).cloned())
}

fn free_port() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

/// A stand-in for `empd`: one good card, every other one blocked.
async fn card_authority() -> String {
    use axum::routing::{get, post};
    let app = axum::Router::new()
        .route(
            "/v1/empd/tokens",
            get(|| async {
                axum::Json(json!({ "total": 1, "tokens": [
                    { "uid": CARD, "token_type": "RFID", "contract_id": "DE-EMP-C00000001-7",
                      "valid": true, "whitelist": "ALLOWED", "last_updated": "2026-01-01T00:00:00Z" }
                ]}))
            }),
        )
        .route(
            "/v1/authorize",
            post(|axum::Json(body): axum::Json<Value>| async move {
                let status = if body["uid"] == CARD { "Accepted" } else { "Blocked" };
                axum::Json(json!({ "status": status, "token": { "contract_id": "DE-EMP-C00000001-7" } }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    base
}

/// A registrant's own platform, which the node reads back at registration.
async fn peer_platform() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let tokens = Arc::new(InMemoryTokenStore::new());
    tokens.insert(
        CredentialsToken::new(TOKEN_B_OF_THE_PEERS).unwrap(),
        ocpi_kit::testkit::registered_peer(
            "NL*TNM",
            vec![ocpi_kit::v2_3_0::credentials::PartyRole::new(
                ocpi_kit::testkit::test_cpo(),
                ocpi_kit::v2_3_0::types::Role::Cpo,
            )],
        ),
    );
    let inner = ocpi_kit::server::OcpiRouter::new(
        VersionNumber::V2_3_0,
        KitUrl::new_lenient(format!("http://{addr}/ocpi")),
        tokens,
    )
    .build();
    let app = axum::Router::new().nest("/ocpi", inner);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

/// A partner's way in: its Token C, and the parties it declared.
#[derive(Clone)]
struct Partner {
    name: &'static str,
    token: CredentialsToken,
    declared: BTreeSet<String>,
}

struct Node {
    http: SocketAddr,
    running: roamd::daemon::Running,
    /// Module URL by identifier and role.
    endpoints: BTreeMap<String, String>,
    partners: Vec<Partner>,
}

async fn start(name: &str) -> Node {
    let dir = std::env::temp_dir().join(format!(
        "emob-hostile-roamd-{name}-{}-{}",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let http = free_port();
    let empd = card_authority().await;
    let text = DEMO
        .replace("http://127.0.0.1:9583", &format!("http://{http}"))
        .replace("http://127.0.0.1:9585", &empd)
        .replace(
            "cdr_owners = []\nparty = \"DE*MSP\"",
            "cdr_owners = [\"NL*TNM\"]\nparty = \"DE*MSP\"",
        )
        // The kit's sample record carries no signed values; the evidence
        // path is a test of its own.
        .replace("signed_data = true", "signed_data = false")
        .replace("\n[billing]\n", &format!("{PARTNERS}\n[billing]\n"));
    let estate: roamd::daemon::Estate = estate::from_str(&text).expect("the demo estate");
    let running = roamd::daemon::run(roamd::daemon::Options {
        http,
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: dir.join("journals/roamd"),
        estate,
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("roamd", "test"),
    })
    .await
    .expect("roamd starts");
    let mut node = Node {
        http,
        running,
        endpoints: BTreeMap::new(),
        partners: Vec::new(),
    };
    let role = ocpi_kit::v2_3_0::types::Role::Cpo;
    let cpo = register(&mut node, "DE*MSP", TOKEN_A_CPO, role, "NL*TNM").await;
    let other = register(&mut node, "DE*CPB", TOKEN_A_OTHER_CPO, role, "BE*ALT").await;
    let emsp = register(
        &mut node,
        "DE*EMX",
        TOKEN_A_EMSP,
        ocpi_kit::v2_3_0::types::Role::Emsp,
        "DE*EMX",
    )
    .await;
    node.partners = vec![cpo, other, emsp];
    node
}

async fn register(
    node: &mut Node,
    name: &'static str,
    token_a: &str,
    role: ocpi_kit::v2_3_0::types::Role,
    party: &str,
) -> Partner {
    let peer = peer_platform().await;
    let client = OcpiClient::with_config(ClientConfig::for_testing()).unwrap();
    let selected = ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{}/ocpi/versions", node.http)),
        CredentialsToken::new(token_a).unwrap(),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details");
    for endpoint in &selected.details().endpoints {
        node.endpoints.insert(
            format!("{}:{:?}", endpoint.identifier.as_str(), endpoint.role),
            endpoint.url.as_str().trim_end_matches('/').to_owned(),
        );
    }
    let mut theirs = ocpi_kit::testkit::sample::credentials(
        TOKEN_B_OF_THE_PEERS,
        &format!("http://{peer}/ocpi/versions"),
    )
    .unwrap();
    let (country, id) = party.split_once('*').unwrap();
    theirs.roles[0].role = role;
    theirs.roles[0].country_code = country.into();
    theirs.roles[0].party_id = id.into();
    let registered = selected
        .register(client.transport(), &theirs)
        .await
        .expect("the handshake completes");
    Partner {
        name,
        token: registered.token().clone(),
        declared: [party.to_owned()].into(),
    }
}

impl Node {
    fn endpoint(&self, module: &str, role: &str) -> String {
        self.endpoints
            .iter()
            .find(|(key, _)| {
                key.starts_with(&format!("{module}:")) && key.to_uppercase().ends_with(role)
            })
            .map(|(_, url)| url.clone())
            .unwrap_or_else(|| format!("http://{}/ocpi/2.3.0/{module}", self.http))
    }
}

// ── a sequence of pushes ────────────────────────────────────────────────────

/// One request a partner makes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Push {
    /// Which partner sends it, by index; one past the last is no token.
    partner: usize,
    method: String,
    /// The module, its role, and the path below it.
    module: String,
    role: String,
    path: String,
    body: Option<String>,
    /// The owner it writes under, when it writes.
    owner: Option<String>,
}

/// A sequence, and what was done to it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct Sequence {
    mutations: Vec<String>,
    pushes: Vec<Push>,
}

/// A seeded source of hostile partner sequences.
struct Hostile {
    rng: Rng,
    /// The kit's generator of valid objects.
    generator: ocpi_kit::testkit::Generator,
    sessions: u64,
    /// Ids of sessions and records pushed before, for a re-push.
    past_sessions: Vec<String>,
    past_cdrs: Vec<String>,
}

const STATUSES: [&str; 5] = ["RESERVATION", "PENDING", "ACTIVE", "COMPLETED", "INVALID"];

impl Hostile {
    fn new(seed: u64) -> Self {
        Self {
            rng: Rng::stream(seed, "ocpi"),
            generator: ocpi_kit::testkit::Generator::new(seed),
            sessions: 0,
            past_sessions: Vec::new(),
            past_cdrs: Vec::new(),
        }
    }

    fn pick(&mut self, len: usize) -> usize {
        usize::try_from(self.rng.below(len as u64)).unwrap_or(0)
    }

    /// The kit's own sample, or with every other sequence an object of the
    /// kit's seeded generator, given the ids and parties this flow uses.
    fn drawn<T: ocpi_kit::testkit::Generate + serde::Serialize>(
        &mut self,
        sample: impl FnOnce() -> T,
    ) -> Value {
        if self.sessions.is_multiple_of(2) {
            serde_json::to_value(self.generator.next::<T>()).unwrap()
        } else {
            serde_json::to_value(sample()).unwrap()
        }
    }

    fn session_body(&mut self, id: &str, owner: &str, status: &str) -> Value {
        let mut session = self.drawn::<ocpi_kit::v2_3_0::sessions::Session>(|| {
            ocpi_kit::testkit::sample::session(id).unwrap()
        });
        let (cc, pid) = owner.split_once('*').unwrap();
        session["id"] = json!(id);
        session["country_code"] = json!(cc);
        session["party_id"] = json!(pid);
        session["status"] = json!(status);
        session
    }

    fn cdr_body(&mut self, id: &str, session: &str) -> Value {
        let mut cdr = self
            .drawn::<ocpi_kit::v2_3_0::cdrs::Cdr>(|| ocpi_kit::testkit::sample::cdr(id).unwrap());
        cdr["id"] = json!(id);
        cdr["country_code"] = json!("NL");
        cdr["party_id"] = json!("TNM");
        cdr["session_id"] = json!(session);
        cdr
    }

    fn token_body(&mut self, uid: &str) -> Value {
        let mut token = self.drawn::<ocpi_kit::v2_3_0::tokens::Token>(|| {
            ocpi_kit::testkit::sample::token(uid).unwrap()
        });
        token["uid"] = json!(uid);
        token["country_code"] = json!("DE");
        token["party_id"] = json!("EMX");
        token
    }

    fn put_session(owner: &str, id: &str, body: &Value) -> Push {
        let (cc, pid) = owner.split_once('*').unwrap();
        Push {
            partner: 0,
            method: "PUT".into(),
            module: "sessions".into(),
            role: "RECEIVER".into(),
            path: format!("/{cc}/{pid}/{id}"),
            body: Some(body.to_string()),
            owner: Some(owner.to_owned()),
        }
    }

    fn patch_session(owner: &str, id: &str, patch: &Value) -> Push {
        Push {
            method: "PATCH".into(),
            body: Some(patch.to_string()),
            ..Self::put_session(owner, id, patch)
        }
    }

    /// A compliant flow, then up to three mutations.
    fn sequence(&mut self) -> Sequence {
        self.sessions += 1;
        let id = format!("HX-S-{:X}-{}", self.rng.below(1 << 20), self.sessions);
        let cdr_id = format!("HX-C-{:X}-{}", self.rng.below(1 << 20), self.sessions);
        let uid = format!("HX{:012X}", self.rng.below(1 << 48));
        let kind = self.token_body(&uid)["type"]
            .as_str()
            .unwrap_or("RFID")
            .to_owned();
        let owner = "NL*TNM";
        let mut pushes = vec![
            Self::put_session(owner, &id, &self.session_body(&id, owner, "ACTIVE")),
            Self::patch_session(
                owner,
                &id,
                &json!({ "kwh": 7.5, "last_updated": "2026-12-18T10:30:00Z" }),
            ),
            Self::patch_session(
                owner,
                &id,
                &json!({ "status": "COMPLETED", "end_date_time": "2026-12-18T11:00:00Z", "last_updated": "2026-12-18T11:00:00Z" }),
            ),
            Push {
                partner: 0,
                method: "POST".into(),
                module: "cdrs".into(),
                role: "RECEIVER".into(),
                path: String::new(),
                body: Some(self.cdr_body(&cdr_id, &id).to_string()),
                owner: Some(owner.into()),
            },
            Push {
                partner: 2,
                method: "PUT".into(),
                module: "tokens".into(),
                role: "RECEIVER".into(),
                path: format!("/DE/EMX/{uid}?type={kind}"),
                body: Some(self.token_body(&uid).to_string()),
                owner: Some("DE*EMX".into()),
            },
            Push {
                partner: 2,
                method: "PATCH".into(),
                module: "tokens".into(),
                role: "RECEIVER".into(),
                path: format!("/DE/EMX/{uid}?type={kind}"),
                body: Some(
                    json!({ "valid": false, "last_updated": "2026-12-18T11:05:00Z" }).to_string(),
                ),
                owner: Some("DE*EMX".into()),
            },
        ];
        if self.rng.one_in(3) {
            pushes.push(self.read());
        }
        if self.rng.one_in(3) {
            pushes.push(self.command(&uid, &id));
        }
        self.past_sessions.push(id.clone());
        self.past_cdrs.push(cdr_id.clone());
        for memory in [&mut self.past_sessions, &mut self.past_cdrs] {
            if memory.len() > 32 {
                memory.remove(0);
            }
        }

        let mut mutations = Vec::new();
        let count = if self.rng.one_in(8) {
            0
        } else {
            self.rng.between(1, 3)
        };
        for _ in 0..count {
            let name = self.mutation(&mut pushes, &id, &cdr_id);
            mutations.push(name);
        }
        Sequence { mutations, pushes }
    }

    /// A command an eMSP partner sends emob's stations.
    fn command(&mut self, uid: &str, session: &str) -> Push {
        let respond = "http://127.0.0.1:9/hostile/commands";
        let (kind, body) = [
            (
                "START_SESSION",
                json!({ "response_url": respond, "token": self.token_body(uid),
                        "location_id": "LOC-1", "evse_uid": "DE*ABC*E00001", "authorization_reference": "HX-AUTH-1" }),
            ),
            ("STOP_SESSION", json!({ "response_url": respond, "session_id": session })),
            (
                "UNLOCK_CONNECTOR",
                json!({ "response_url": respond, "location_id": "LOC-1", "evse_uid": "DE*ABC*E00001", "connector_id": "1" }),
            ),
            (
                "RESERVE_NOW",
                json!({ "response_url": respond, "token": self.token_body(uid), "expiry_date": "2026-12-18T12:00:00Z",
                        "reservation_id": "HX-R-1", "location_id": "LOC-1" }),
            ),
            ("CANCEL_RESERVATION", json!({ "response_url": respond, "reservation_id": "HX-R-1" })),
        ][self.pick(5)]
        .clone();
        Push {
            partner: 2,
            method: "POST".into(),
            module: "commands".into(),
            role: "RECEIVER".into(),
            path: format!("/{kind}"),
            body: Some(body.to_string()),
            owner: None,
        }
    }

    /// A read of a Sender interface, with hostile paging.
    fn read(&mut self) -> Push {
        let (module, partner) = [
            ("locations", 2),
            ("tariffs", 2),
            ("sessions", 2),
            ("cdrs", 2),
            ("tokens", 0),
        ][self.pick(5)];
        let query = [
            "",
            "?offset=0&limit=10",
            "?offset=-1",
            "?limit=1e400",
            "?limit=18446744073709551616",
            "?date_from=not-a-date",
            "?date_from=2026-12-18T00:00:00Z&date_to=2020-01-01T00:00:00Z",
            "?offset=99999999999",
        ][self.pick(8)];
        Push {
            partner,
            method: "GET".into(),
            module: module.into(),
            role: "SENDER".into(),
            path: query.into(),
            body: None,
            owner: None,
        }
    }

    fn mutation(&mut self, pushes: &mut Vec<Push>, id: &str, cdr_id: &str) -> String {
        let owner = "NL*TNM";
        match self.rng.below(14) {
            0 => {
                // The body names another session than its path.
                let other = format!("{id}-ELSEWHERE");
                pushes[0].body = Some(self.session_body(&other, owner, "ACTIVE").to_string());
                "body_path_mismatch".into()
            }
            1 => {
                // …or another owner.
                pushes[0].body = Some(self.session_body(id, "BE*ALT", "ACTIVE").to_string());
                "body_owner_mismatch".into()
            }
            2 => {
                let absent = format!("HX-ABSENT-{}", self.rng.below(1 << 30));
                pushes.insert(0, Self::patch_session(owner, &absent, &json!({ "kwh": 1 })));
                "patch_of_absent".into()
            }
            3 => {
                // The same record again, with another body.
                let session = self
                    .past_sessions
                    .first()
                    .cloned()
                    .unwrap_or_else(|| id.to_owned());
                let mut cdr = self.cdr_body(cdr_id, &session);
                cdr["total_energy"] = json!(99);
                cdr["total_cost"] = json!({ "excl_vat": 999 });
                let again = Push {
                    body: Some(cdr.to_string()),
                    ..pushes[3].clone()
                };
                pushes.insert(4, again);
                "cdr_repush_changed".into()
            }
            4 => {
                let old = self
                    .past_cdrs
                    .first()
                    .cloned()
                    .unwrap_or_else(|| cdr_id.to_owned());
                let again = Push {
                    body: Some(self.cdr_body(&old, id).to_string()),
                    ..pushes[3].clone()
                };
                pushes.push(again);
                "cdr_repush_old".into()
            }
            5 => {
                let to = STATUSES[self.pick(3)];
                pushes.insert(
                    3,
                    Self::patch_session(
                        owner,
                        id,
                        &json!({ "status": to, "last_updated": "2026-12-18T11:10:00Z" }),
                    ),
                );
                format!("status_regression_to_{to}")
            }
            6 => {
                let to = STATUSES[self.pick(5)];
                let body = self.session_body(id, owner, to);
                pushes.insert(3, Self::put_session(owner, id, &body));
                format!("status_put_{to}")
            }
            7 => {
                // An owner the partner never declared: the other CPO, this
                // node's own operator, an eMSP.
                let undeclared = ["BE*ALT", "DE*ABC", "DE*EMX", "XX*ZZZ"][self.pick(4)];
                let index = self.pick(4);
                let push = &mut pushes[index];
                if let Some(body) = &push.body
                    && let Ok(mut value) = serde_json::from_str::<Value>(body)
                {
                    let (cc, pid) = undeclared.split_once('*').unwrap();
                    if value.get("country_code").is_some() {
                        value["country_code"] = json!(cc);
                        value["party_id"] = json!(pid);
                    }
                    push.body = Some(value.to_string());
                    if push.module == "sessions" {
                        push.path = format!("/{cc}/{pid}/{id}");
                    }
                    push.owner = Some(undeclared.to_owned());
                }
                format!("undeclared_owner_{undeclared}")
            }
            8 => {
                // Another partner's token, or none.
                let index = self.pick(pushes.len());
                pushes[index].partner = [1, 3][self.pick(2)];
                "wrong_partner".into()
            }
            9 => {
                // A document of 2.2.1 where 2.3.0 is spoken.
                let session = self.session_body(id, owner, "ACTIVE");
                if let Ok(old) = ocpi_kit::convert::wire::ObjectKind::Session.bridge(
                    &VersionNumber::V2_3_0,
                    &VersionNumber::V2_2_1,
                    session,
                ) {
                    pushes[0].body = Some(old.value.to_string());
                }
                "v2_2_1_document".into()
            }
            10 => {
                let index = self.pick(pushes.len());
                let segment = [
                    "/..%2F..%2Fversions".to_owned(),
                    format!("/NL/TNM/{}", "X".repeat(37)),
                    "/NL/TNM/".to_owned(),
                    "/nl/tnm/x".to_owned(),
                    "/NL/TNM/%00".to_owned(),
                    "/NL/TNM/%F0%9F%98%80".to_owned(),
                ][self.pick(6)]
                .clone();
                pushes[index].path = segment;
                "hostile_path".into()
            }
            11 => {
                let index = self.pick(pushes.len());
                pushes[index].body = Some(
                    ["", "null", "[]", "{", "\"x\"", "{\"a\":1,\"a\":2}"][self.pick(6)].to_owned(),
                );
                "malformed_body".into()
            }
            12 => {
                let index = self.pick(pushes.len());
                pushes[index].method = ["DELETE", "POST", "PUT", "GET"][self.pick(4)].into();
                "wrong_method".into()
            }
            _ => {
                let index = self.pick(pushes.len());
                let push = &mut pushes[index];
                let mut raws = Vec::new();
                let mut value = push
                    .body
                    .as_deref()
                    .and_then(|b| serde_json::from_str::<Value>(b).ok())
                    .unwrap_or_else(|| json!({}));
                let name = mutate(&mut self.rng, &mut value, &mut raws);
                push.body = Some(render_payload(&value, &raws));
                format!("{}:{name}", push.module)
            }
        }
    }
}

// ── running a sequence ──────────────────────────────────────────────────────

async fn send(client: &reqwest::Client, node: &Node, push: &Push) -> Result<(u16, Value), String> {
    let url = format!("{}{}", node.endpoint(&push.module, &push.role), push.path);
    let method = http::Method::from_bytes(push.method.as_bytes()).unwrap();
    let mut request = client
        .request(method, &url)
        .header("X-Request-ID", "hostile")
        .header("X-Correlation-ID", "hostile");
    if let Some(partner) = node.partners.get(push.partner) {
        request = request.header(http::header::AUTHORIZATION, partner.token.to_header_value());
    }
    if let Some(body) = &push.body {
        request = request
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(body.clone());
    }
    let answer = tokio::time::timeout(Duration::from_secs(10), request.send())
        .await
        .map_err(|_| format!("{} {url} was never answered", push.method))?
        .map_err(|e| format!("{} {url} was not answered: {e}", push.method))?;
    let status = answer.status().as_u16();
    let text = answer.text().await.unwrap_or_default();
    Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
}

#[derive(Default)]
struct Ran {
    requests: usize,
    answers: BTreeMap<String, usize>,
}

/// The status a session holds, as an order it only moves up: not started,
/// started, ended — and an ended one never changes.
fn rank(status: &str) -> Option<u8> {
    Some(match status {
        "RESERVATION" | "PENDING" => 0,
        "ACTIVE" => 1,
        "COMPLETED" | "INVALID" => 2,
        _ => return None,
    })
}

#[derive(Default)]
struct Watch {
    sessions: BTreeMap<String, String>,
    records: BTreeMap<String, String>,
}

/// The node's own state, held to OCPI and to its tenants.
fn state_holds(node: &Node, watch: &mut Watch) -> Result<(), String> {
    let declared: BTreeSet<String> = node
        .partners
        .iter()
        .filter(|p| p.name != "DE*EMX")
        .flat_map(|p| p.declared.iter().cloned())
        .collect();
    let guard = node.running.node.lock().unwrap();
    let state = guard.state();
    for (owner, session) in state.sessions() {
        let owner = owner.to_string();
        if !declared.contains(&owner) {
            return Err(format!(
                "a session is stored under {owner}, which no CPO partner declared"
            ));
        }
        let key = format!("{owner}/{}", session.id.as_str());
        let now = serde_json::to_value(&session.status).unwrap();
        let now = now.as_str().unwrap_or_default().to_owned();
        if let Some(before) = watch.sessions.get(&key) {
            let (b, n) = (rank(before), rank(&now));
            let allowed = before == &now || (b < Some(2) && n >= b);
            if !allowed {
                return Err(format!("the session {key} went from {before} to {now}"));
            }
        }
        watch.sessions.insert(key, now);
    }
    for cdr in state.received().iter() {
        let key = cdr.key.clone();
        if !declared.contains(&key.party.to_string()) {
            return Err(format!(
                "a record is stored under {}, which no CPO partner declared",
                key.party
            ));
        }
        let document = state
            .document_received(&key)
            .map(|d| serde_json::to_string(d).unwrap())
            .unwrap_or_default();
        let name = key.to_string();
        match watch.records.get(&name) {
            Some(before) if *before != document => {
                return Err(format!("the stored record {name} changed"));
            }
            Some(_) => {}
            None => {
                watch.records.insert(name, document);
            }
        }
    }
    Ok(())
}

async fn run(
    client: &reqwest::Client,
    node: &Node,
    watch: &mut Watch,
    sequence: &Sequence,
) -> Result<Ran, String> {
    let mut ran = Ran::default();
    for push in &sequence.pushes {
        let (status, body) = send(client, node, push).await?;
        // After every request: a session that went back and forth within one
        // sequence is caught where it happened.
        state_holds(node, watch)
            .map_err(|why| format!("after {} {}{}: {why}", push.method, push.module, push.path))?;
        ran.requests += 1;
        let code = body["status_code"].as_i64();
        *ran.answers
            .entry(format!(
                "{} {} {}:{}",
                push.method,
                push.module,
                status,
                code.unwrap_or(0)
            ))
            .or_default() += 1;
        // A compliant request is answered in OCPI, at the URL the node
        // advertised for it.
        if sequence.mutations.is_empty() && code.is_none() {
            return Err(format!(
                "a compliant {} {}{} was answered HTTP {status} without an OCPI status",
                push.method, push.module, push.path
            ));
        }
        if status >= 500 && code.is_none() {
            return Err(format!(
                "{} {}{} answered HTTP {status} without an OCPI status: {body}",
                push.method, push.module, push.path
            ));
        }
        // A write a partner may not make never succeeds.
        let writes = matches!(push.method.as_str(), "PUT" | "PATCH" | "POST");
        if writes
            && code == Some(1000)
            && let Some(owner) = &push.owner
            && let Some(partner) = node.partners.get(push.partner)
            && !partner.declared.contains(owner)
            && push.module != "tokens"
        {
            return Err(format!(
                "{} could {} a {} under {owner}, which it never declared",
                partner.name, push.method, push.module
            ));
        }
    }
    Ok(ran)
}

/// The node still answers its versions to a registered partner.
async fn still_answers(client: &reqwest::Client, node: &Node) -> Result<(), String> {
    let answer = client
        .get(format!("http://{}/ocpi/versions", node.http))
        .header(
            http::header::AUTHORIZATION,
            node.partners[0].token.to_header_value(),
        )
        .send()
        .await
        .map_err(|e| format!("versions is not answered: {e}"))?;
    let body: Value = answer.json().await.map_err(|e| e.to_string())?;
    if body["status_code"] != 1000 {
        return Err(format!("versions answered {body}"));
    }
    Ok(())
}

// ── the run ─────────────────────────────────────────────────────────────────

fn seconds() -> u64 {
    std::env::var("EMOB_FUZZ_SECONDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3)
}

fn seed() -> u64 {
    match std::env::var("EMOB_FUZZ_SEED").ok().as_deref() {
        None | Some("") => SEED,
        Some("random") => {
            let mut bytes = [0_u8; 8];
            getrandom::fill(&mut bytes).expect("the system RNG");
            u64::from_be_bytes(bytes)
        }
        Some(text) => text
            .strip_prefix("0x")
            .map_or_else(|| text.parse(), |hex| u64::from_str_radix(hex, 16))
            .expect("EMOB_FUZZ_SEED is a number"),
    }
}

async fn feed(
    client: &reqwest::Client,
    node: &Node,
    watch: &mut Watch,
    sequence: &Sequence,
) -> Result<Ran, String> {
    let ran = run(client, node, watch, sequence).await?;
    if let Some(panic) = panicked() {
        return Err(format!("roamd panicked: {panic}"));
    }
    still_answers(client, node).await?;
    Ok(ran)
}

/// Hostile partners for `EMOB_FUZZ_SECONDS`, from `EMOB_FUZZ_SEED`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hostile_partners_break_no_session_or_record() {
    let _ = panics();
    let seed = seed();
    let budget = Duration::from_secs(seconds());
    println!("hostile partners: seed {seed:#x}, {} s", budget.as_secs());
    let node = start("fuzz").await;
    let client = reqwest::Client::new();
    let mut watch = Watch::default();
    let mut hostile = Hostile::new(seed);
    let started = Instant::now();
    let (mut sequences, mut requests) = (0_usize, 0_usize);
    let mut answers: BTreeMap<String, usize> = BTreeMap::new();
    let mut history: Vec<Sequence> = Vec::new();
    while started.elapsed() < budget {
        let sequence = hostile.sequence();
        history.push(sequence.clone());
        if history.len() > 8 {
            history.remove(0);
        }
        match feed(&client, &node, &mut watch, &sequence).await {
            Ok(ran) => {
                sequences += 1;
                requests += ran.requests;
                for (key, n) in ran.answers {
                    *answers.entry(key).or_default() += n;
                }
            }
            Err(why) => {
                let report = json!({ "seed": seed, "failure": why, "sequences": history });
                let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/hostile");
                std::fs::create_dir_all(&dir).unwrap();
                let file = dir.join(format!("roamd-{seed:x}-{sequences}.json"));
                std::fs::write(&file, serde_json::to_string_pretty(&report).unwrap()).unwrap();
                panic!(
                    "sequence {sequences} from seed {seed:#x} broke roamd: {why}\nwritten to {}\n{}",
                    file.display(),
                    serde_json::to_string_pretty(&sequence).unwrap()
                );
            }
        }
    }
    let millis = u64::try_from(started.elapsed().as_millis())
        .unwrap_or(u64::MAX)
        .max(1);
    let per_second = |count: usize| u64::try_from(count).unwrap_or(u64::MAX) * 1000 / millis;
    println!(
        "hostile partners: {sequences} sequences, {requests} requests in {millis} ms \
         ({} sequences/s, {} requests/s)",
        per_second(sequences),
        per_second(requests),
    );
    println!("hostile partners: answers {answers:?}");
    assert!(sequences > 0, "the budget fed at least one sequence");
    node.running.kill().await;
}

/// Every failure once found, kept in `tests/hostile/`, replayed on a fresh
/// node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_committed_regression_still_holds() {
    let _ = panics();
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/hostile");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.retain(|path| path.extension().is_some_and(|e| e == "json"));
    files.sort();
    let client = reqwest::Client::new();
    for file in files {
        let report: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        let sequences: Vec<Sequence> = serde_json::from_value(report["sequences"].clone()).unwrap();
        let node = start("replay").await;
        let mut watch = Watch::default();
        for sequence in &sequences {
            if let Err(why) = feed(&client, &node, &mut watch, sequence).await {
                panic!("{} fails again: {why}", file.display());
            }
        }
        node.running.kill().await;
    }
}
