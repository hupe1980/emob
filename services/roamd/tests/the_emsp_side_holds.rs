//! The eMSP side of a partner flow, from the outside: the running `roamd`, its sealed
//! journal on disk, its read models and its logs, as a partner, an operator or a log
//! reader sees them.
//!
//! `roamd` is started by its own `daemon::run` over the demo estate, pointed at a
//! stand-in `empd` that counts what it is asked; the partners are `ocpi-kit` clients over
//! loopback.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use emob_service::estate::{self, Env};
use emob_service::{Identity, Shutdown};
use ocpi_kit::ModuleId;
use ocpi_kit::client::{ClientConfig, OcpiClient, OcpiRequest};
use ocpi_kit::server::InMemoryTokenStore;
use ocpi_kit::transport::{CredentialsToken, OcpiError};
use ocpi_kit::types::Url as KitUrl;
use serde_json::{Value, json};

static DEMO: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    emob_service::idp::shared().in_estate(include_str!("../../../deploy/estate.example.toml"))
});
fn operator() -> &'static str {
    emob_service::idp::bearer("leitstelle", &["read", "write"])
}
const CARD: &str = "04A1B2C3D4E5F6";
/// Token A of each partner that registers with emob, handed over out of band.
const TOKEN_A_CPO: &str = "token-a-for-de-msp";
const TOKEN_A_OTHER_CPO: &str = "token-a-for-de-cpb";
const TOKEN_A_EMSP: &str = "token-a-for-de-emx";
/// The Token A a partner emob registers with handed over.
const TOKEN_A_FROM_THE_PARTNER: &str = "token-a-from-the-registering-partner";
/// The token the peers' platforms accept when this node reads them back.
const TOKEN_B_OF_THE_PEERS: &str = "TOKEN-B-FROM-THE-PEER";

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
        (
            "ROAMD_DATA_KEY",
            "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=",
        ),
        ("EMOB_PARTNER_DE_MSP_TOKEN_A", TOKEN_A_CPO),
        ("EMOB_PARTNER_DE_CPB_TOKEN_A", TOKEN_A_OTHER_CPO),
        ("EMOB_PARTNER_DE_EMX_TOKEN_A", TOKEN_A_EMSP),
        ("EMOB_PARTNER_DE_REG_TOKEN_A", "token-a-for-de-reg"),
        ("EMOB_PARTNER_DE_REG_REGISTER", TOKEN_A_FROM_THE_PARTNER),
    ]
    .into_iter()
    .map(|(name, value)| (name, value.to_owned()))
    .chain([("ROAMD_SIGNING_KEY", signing)])
    .collect();
    Arc::new(move |name| values.get(name).cloned())
}

/// A port for a daemon to bind: below the range the system hands out itself, so
/// no other listener or connection is given it before the daemon has it.
fn free_port() -> SocketAddr {
    use std::sync::atomic::{AtomicU16, Ordering};
    static TAKEN: AtomicU16 = AtomicU16::new(0);
    // Each test process starts a hundred ports from the next.
    let first = u16::try_from(std::process::id() % 100 * 100).unwrap();
    loop {
        let port = 20_000 + (first + TAKEN.fetch_add(1, Ordering::Relaxed)) % 12_000;
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            return listener.local_addr().unwrap();
        }
    }
}

/// Everything `roamd` writes, as one string of bytes per file.
fn files_under(dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).unwrap()));
            }
        }
    }
    found
}

fn contains(haystack: &[u8], needle: &str) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle.as_bytes())
}

// ── what the logs say ───────────────────────────────────────────────────────

/// Every line any test in this binary logged, from the first call on.
fn logs() -> String {
    static BUFFER: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    let buffer = BUFFER.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writing = Arc::clone(&buffer);
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_ansi(false)
            .with_writer(move || Captured(Arc::clone(&writing)))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("the only subscriber");
        buffer
    });
    String::from_utf8_lossy(&buffer.lock().unwrap()).into_owned()
}

struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// ── the stand-ins ───────────────────────────────────────────────────────────

/// A stand-in for `empd`: one good card, one blocked, and a count of every
/// real-time authorisation it was asked to evaluate.
async fn card_authority() -> (String, Arc<AtomicUsize>) {
    use axum::routing::{get, post};
    let evaluated = Arc::new(AtomicUsize::new(0));
    let counting = Arc::clone(&evaluated);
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
            post(move |axum::Json(body): axum::Json<Value>| {
                let counting = Arc::clone(&counting);
                async move {
                    counting.fetch_add(1, Ordering::SeqCst);
                    let status = if body["uid"] == CARD {
                        "Accepted"
                    } else {
                        "Blocked"
                    };
                    axum::Json(json!({
                        "status": status,
                        "token": { "contract_id": "DE-EMP-C00000001-7" }
                    }))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (base, evaluated)
}

/// A registrant's own platform: the versions this node reads back with the
/// token the registrant hands over.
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

/// What a partner that refuses emob's registration was sent: the
/// `Authorization` header (Token A) and the credentials' token (Token B).
#[derive(Default, Clone)]
struct Sent {
    authorization: Arc<Mutex<Option<String>>>,
    token_b: Arc<Mutex<Option<String>>>,
}

/// A partner emob registers with that publishes its versions and details and
/// then refuses the credentials `POST` with an HTTP 400 whose body repeats
/// both tokens back — which a careless platform does.
async fn refusing_partner(sent: Sent) -> String {
    use axum::routing::{get, post};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/ocpi", listener.local_addr().unwrap());
    let versions = json!({
        "status_code": 1000, "timestamp": "2026-12-04T10:00:00Z",
        "data": [{ "version": "2.3.0", "url": format!("{base}/2.3.0") }]
    });
    let details = json!({
        "status_code": 1000, "timestamp": "2026-12-04T10:00:00Z",
        "data": { "version": "2.3.0", "endpoints": [
            { "identifier": "credentials", "role": "RECEIVER", "url": format!("{base}/2.3.0/credentials") }
        ]}
    });
    let app = axum::Router::new()
        .route(
            "/ocpi/versions",
            get(move || async move { axum::Json(versions) }),
        )
        .route(
            "/ocpi/2.3.0",
            get(move || async move { axum::Json(details) }),
        )
        .route(
            "/ocpi/2.3.0/credentials",
            post(move |headers: http::HeaderMap, body: String| {
                let sent = sent.clone();
                async move {
                    let authorization = headers
                        .get(http::header::AUTHORIZATION)
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or_default()
                        .to_owned();
                    let token_b = serde_json::from_str::<Value>(&body).unwrap()["token"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned();
                    *sent.authorization.lock().unwrap() = Some(authorization.clone());
                    *sent.token_b.lock().unwrap() = Some(token_b.clone());
                    (
                        http::StatusCode::BAD_REQUEST,
                        format!("refused {token_b} presented with {authorization}"),
                    )
                }
            }),
        );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("{base}/versions")
}

// ── the node ────────────────────────────────────────────────────────────────

/// Three partners register with emob: `DE*MSP` and `DE*CPB` as CPOs of
/// `NL*TNM` and `BE*ALT`, `DE*EMX` as an eMSP only.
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

struct Node {
    dir: PathBuf,
    http: SocketAddr,
    running: roamd::daemon::Running,
    evaluated: Arc<AtomicUsize>,
}

/// `roamd` over the demo estate and `partners`, with its journal in a
/// scratch directory.
async fn start(name: &str, partners: &str) -> Node {
    let dir = std::env::temp_dir().join(format!(
        "emob-roamd-{name}-{}-{}",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let http = free_port();
    let (empd, evaluated) = card_authority().await;
    let text = DEMO
        .replace("http://127.0.0.1:9583", &format!("http://{http}"))
        .replace("http://127.0.0.1:9585", &empd)
        .replace(
            "roles = [\"emsp\"]",
            "roles = [\"emsp\"]\ncdr_owners = [\"NL*TNM\"]",
        )
        .replace("\n[billing]\n", &format!("{partners}\n[billing]\n"));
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
    Node {
        dir,
        http,
        running,
        evaluated,
    }
}

/// A partner's way into the node: the module URLs it discovered with its
/// Token A, and the Token C it holds once registered.
struct Partner {
    client: OcpiClient,
    tokens: String,
    sessions: String,
    token_c: CredentialsToken,
}

/// The tokens and sessions modules `node` advertises to `token_a`.
async fn discover(node: &Node, token_a: &str) -> (String, String) {
    let client = OcpiClient::with_config(ClientConfig::for_testing()).unwrap();
    let selected = selected(node, token_a, &client).await;
    let url = |module: ModuleId| {
        selected
            .details()
            .endpoints
            .iter()
            .find(|e| e.identifier == module)
            .map(|e| e.url.as_str().trim_end_matches('/').to_owned())
            .expect("advertised")
    };
    (url(ModuleId::Tokens), url(ModuleId::Sessions))
}

async fn selected(node: &Node, token_a: &str, client: &OcpiClient) -> ocpi_kit::client::Selected {
    ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{}/ocpi/versions", node.http)),
        CredentialsToken::new(token_a).unwrap(),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details")
}

/// Register at `node` with `token_a`, declaring `role` for `party`.
async fn register(
    node: &Node,
    token_a: &str,
    role: ocpi_kit::v2_3_0::types::Role,
    party: &str,
) -> Partner {
    let peer = peer_platform().await;
    let client = OcpiClient::with_config(ClientConfig::for_testing()).unwrap();
    let (tokens, sessions) = discover(node, token_a).await;
    let selected = selected(node, token_a, &client).await;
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
        client,
        tokens,
        sessions,
        token_c: registered.token().clone(),
    }
}

impl Partner {
    async fn list(&self, token: &CredentialsToken) -> Result<Value, OcpiError> {
        let list = OcpiRequest::new(
            http::Method::GET,
            KitUrl::new_lenient(self.tokens.clone()),
            ModuleId::Tokens,
        );
        self.client
            .transport()
            .send::<Value>(&list, token, &Default::default())
            .await
    }

    async fn authorize(&self) -> Result<Value, OcpiError> {
        let ask = OcpiRequest::new(
            http::Method::POST,
            KitUrl::new_lenient(format!("{}/{CARD}/authorize", self.tokens)),
            ModuleId::Tokens,
        );
        self.client
            .transport()
            .send::<Value>(&ask, &self.token_c, &Default::default())
            .await
    }
}

fn refused(answer: &Result<Value, OcpiError>) -> bool {
    matches!(
        answer,
        Err(OcpiError::Unauthorized(_) | OcpiError::Status { code: 403, .. })
    )
}

// ── SR-150 ──────────────────────────────────────────────────────────────────

/// No token, Token A before and after the registration, and an eMSP-only
/// partner's Token C are each refused the token list with 401; a CPO's Token C
/// is answered.
// 050-ocpi-partner-flow/SR-150
#[tokio::test]
async fn sr_150_only_a_registered_cpo_partners_token_c_reads_the_cards() {
    let node = start("sr-150", PARTNERS).await;
    let tokens_url = discover(&node, TOKEN_A_CPO).await.0;

    // No token at all.
    let bare = reqwest::Client::new()
        .get(&tokens_url)
        .send()
        .await
        .expect("answered");
    assert!(
        matches!(bare.status().as_u16(), 401 | 403),
        "no token: {}",
        bare.status()
    );
    assert!(!bare.text().await.unwrap().contains(CARD));

    // Token A, before the registration it is for.
    let cpo_token_a = CredentialsToken::new(TOKEN_A_CPO).unwrap();
    let probe = Partner {
        client: OcpiClient::with_config(ClientConfig::for_testing()).unwrap(),
        tokens: tokens_url.clone(),
        sessions: String::new(),
        token_c: cpo_token_a.clone(),
    };
    let before = probe.list(&cpo_token_a).await;
    assert!(refused(&before), "Token A before registering: {before:?}");

    let cpo = register(
        &node,
        TOKEN_A_CPO,
        ocpi_kit::v2_3_0::types::Role::Cpo,
        "NL*TNM",
    )
    .await;
    assert_eq!(cpo.tokens, tokens_url);
    let cards = cpo.list(&cpo.token_c).await.expect("a CPO reads the cards");
    assert!(cards.to_string().contains(CARD), "{cards}");

    // Token A, after it has been spent on that registration.
    let after = cpo.list(&cpo_token_a).await;
    assert!(refused(&after), "Token A after registering: {after:?}");

    // An eMSP-only partner's own Token C.
    let emsp = register(
        &node,
        TOKEN_A_EMSP,
        ocpi_kit::v2_3_0::types::Role::Emsp,
        "DE*EMX",
    )
    .await;
    let theirs = emsp.list(&emsp.token_c).await;
    assert!(refused(&theirs), "an eMSP-only Token C: {theirs:?}");
    let asked = emsp.authorize().await;
    assert!(refused(&asked), "nor is it authorised: {asked:?}");
    for answer in [&before, &after, &theirs] {
        assert!(!format!("{answer:?}").contains(CARD), "{answer:?}");
    }
    node.running.kill().await;
}

// ── SR-151 ──────────────────────────────────────────────────────────────────

/// A registration from emob's side that fails at the credentials `POST` —
/// the partner even repeats both tokens in its refusal — leaves neither token
/// in the error, the registrations read model the desk shows, the logs, or
/// the journal.
// 050-ocpi-partner-flow/SR-151
#[tokio::test]
async fn sr_151_a_registration_refused_at_the_credentials_post_shows_no_token() {
    let _ = logs();
    let sent = Sent::default();
    let versions = refusing_partner(sent.clone()).await;
    let registering = format!(
        "{PARTNERS}
[[partners]]
party = \"DE*REG\"
token_a_env = \"EMOB_PARTNER_DE_REG_TOKEN_A\"
register = {{ versions = \"{versions}\", token_env = \"EMOB_PARTNER_DE_REG_REGISTER\" }}
billing = {{ name = \"REG GmbH\", street = \"Weg 3\", post_code = \"10115\", city = \"Berlin\", country = \"DE\", vat_id = \"DE123456782\" }}
"
    );
    let node = start("sr-151", &registering).await;

    let read = reqwest::Client::new();
    let mut desk = Value::Null;
    for _ in 0..100 {
        desk = read
            .get(format!("http://{}/v1/roamd/registrations", node.http))
            .bearer_auth(operator())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if desk["DE*REG"]["attempt"].is_object() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let attempt = &desk["DE*REG"]["attempt"];
    assert_eq!(attempt["registered"], false, "{desk}");
    let failed = attempt["failed"].as_str().expect("the clause that failed");
    assert!(failed.starts_with("credentials:"), "{failed}");

    let token_b = sent
        .token_b
        .lock()
        .unwrap()
        .clone()
        .expect("Token B was sent");
    let authorization = sent
        .authorization
        .lock()
        .unwrap()
        .clone()
        .expect("Token A was presented");
    assert!(!token_b.is_empty() && !authorization.is_empty());
    let secrets = [
        TOKEN_A_FROM_THE_PARTNER,
        token_b.as_str(),
        authorization.as_str(),
    ];
    let shown = desk.to_string();
    let logged = logs();
    assert!(
        logged.contains("the registration did not complete"),
        "the refusal is logged"
    );
    let journal = files_under(&node.dir);
    for secret in secrets {
        assert!(!shown.contains(secret), "the desk shows {secret}: {shown}");
        assert!(!logged.contains(secret), "a log line holds {secret}");
        for (path, bytes) in &journal {
            assert!(
                !contains(bytes, secret),
                "{} holds {secret}",
                path.display()
            );
        }
    }
    assert!(
        node.running
            .node
            .lock()
            .unwrap()
            .state()
            .peers()
            .registered()
            .all(|r| r.peer_id != "DE*REG"),
        "nothing is registered"
    );
    node.running.kill().await;
}

// ── SR-154 ──────────────────────────────────────────────────────────────────

/// A hundred authorisations at once from one partner: at most twenty a
/// second reach `empd`, the rest are answered HTTP 429 with `Retry-After`
/// (which the kit's client reads as `TooManyRequests`) without being
/// evaluated, each answer is logged with the partner and the outcome, and
/// another partner keeps its own budget.
// 050-ocpi-partner-flow/SR-154
#[tokio::test]
async fn sr_154_a_partner_past_twenty_authorisations_a_second_is_not_evaluated() {
    let _ = logs();
    let node = start("sr-154", PARTNERS).await;
    let busy = Arc::new(
        register(
            &node,
            TOKEN_A_CPO,
            ocpi_kit::v2_3_0::types::Role::Cpo,
            "NL*TNM",
        )
        .await,
    );
    let other = register(
        &node,
        TOKEN_A_OTHER_CPO,
        ocpi_kit::v2_3_0::types::Role::Cpo,
        "BE*ALT",
    )
    .await;

    let started = std::time::Instant::now();
    let mut burst = tokio::task::JoinSet::new();
    for _ in 0..100 {
        let busy = Arc::clone(&busy);
        burst.spawn(async move { busy.authorize().await });
    }
    let theirs = other.authorize().await;
    let answers = burst.join_all().await;
    let seconds = started.elapsed().as_secs() + 1;

    let allowed = answers
        .iter()
        .filter(|a| matches!(a, Ok(v) if v["allowed"] == "ALLOWED"))
        .count();
    let limited = answers
        .iter()
        .filter(|a| {
            matches!(a, Err(OcpiError::TooManyRequests { retry_after: Some(wait) })
                if *wait == std::time::Duration::from_secs(1))
        })
        .count();
    assert_eq!(allowed + limited, 100, "{answers:?}");
    let budget = 20 * usize::try_from(seconds).unwrap();
    assert!(
        allowed <= budget,
        "{allowed} evaluated in {seconds} s, over {budget}"
    );
    assert!(limited >= 100 - budget && limited > 0, "{limited} limited");
    assert_eq!(
        theirs.expect("another partner's own budget")["allowed"],
        "ALLOWED"
    );
    assert_eq!(
        node.evaluated.load(Ordering::SeqCst),
        allowed + 1,
        "only the answers within budget were evaluated against empd"
    );

    let logged = logs();
    let lines = |outcome: &str, peer: &str| {
        logged
            .lines()
            .filter(|l| {
                l.contains("real-time authorisation") && l.contains(outcome) && l.contains(peer)
            })
            .count()
    };
    assert!(lines("LIMITED", "DE*MSP") >= limited, "{logged}");
    assert!(lines("ALLOWED", "DE*MSP") >= allowed);
    assert!(lines("ALLOWED", "DE*CPB") >= 1);
    node.running.kill().await;
}

// ── SR-155 ──────────────────────────────────────────────────────────────────

/// A partner reports a session for card `04A1B2C3D4E5F6`: the node holds it,
/// no byte of the journal on disk spells the UID, and the sessions read model
/// the desk's roaming page reads shows it as `…E5F6`.
// 050-ocpi-partner-flow/SR-155
#[tokio::test]
async fn sr_155_a_received_sessions_card_is_sealed_in_the_journal_and_masked_on_the_desk() {
    let node = start("sr-155", PARTNERS).await;
    let cpo = register(
        &node,
        TOKEN_A_CPO,
        ocpi_kit::v2_3_0::types::Role::Cpo,
        "NL*TNM",
    )
    .await;
    let session = json!({
        "country_code": "NL", "party_id": "TNM", "id": "S-1",
        "start_date_time": "2026-12-03T10:00:00Z", "kwh": 0,
        "cdr_token": { "country_code": "DE", "party_id": "EMP", "uid": CARD,
                       "type": "RFID", "contract_id": "DE-EMP-C00000001-7" },
        "auth_method": "WHITELIST", "location_id": "LOC1", "evse_uid": "EVSE1",
        "connector_id": "1", "currency": "EUR", "status": "ACTIVE",
        "last_updated": "2026-12-03T10:00:00Z"
    });
    let put = OcpiRequest::new(
        http::Method::PUT,
        KitUrl::new_lenient(format!("{}/NL/TNM/S-1", cpo.sessions)),
        ModuleId::Sessions,
    )
    .with_body(&session)
    .unwrap();
    let taken = cpo
        .client
        .transport()
        .send::<Value>(&put, &cpo.token_c, &Default::default())
        .await;
    assert!(
        matches!(taken, Ok(_) | Err(OcpiError::MissingData { .. })),
        "{taken:?}"
    );
    assert_eq!(
        node.running
            .node
            .lock()
            .unwrap()
            .state()
            .session(&"NL*TNM".parse().unwrap(), "S-1")
            .expect("held")
            .cdr_token
            .uid
            .as_str(),
        CARD
    );

    // Every push agrees with its URL: a PUT whose body is another session, or
    // a patch that renames the one it patches, is refused with 2001 and
    // changes nothing.
    let mut elsewhere = session.clone();
    elsewhere["id"] = json!("S-2");
    let pushes = [
        (http::Method::PUT, elsewhere),
        (
            http::Method::PATCH,
            json!({ "id": "S-2", "last_updated": "2026-12-03T10:05:00Z" }),
        ),
        (
            http::Method::PATCH,
            json!({ "party_id": "XYZ", "last_updated": "2026-12-03T10:05:00Z" }),
        ),
    ];
    for (method, body) in pushes {
        let push = OcpiRequest::new(
            method.clone(),
            KitUrl::new_lenient(format!("{}/NL/TNM/S-1", cpo.sessions)),
            ModuleId::Sessions,
        )
        .with_body(&body)
        .unwrap();
        let answer = cpo
            .client
            .transport()
            .send::<Value>(&push, &cpo.token_c, &Default::default())
            .await;
        assert!(
            format!("{answer:?}").contains("2001"),
            "{method} {body}: {answer:?}"
        );
    }
    {
        let node = node.running.node.lock().unwrap();
        let tnm = "NL*TNM".parse().unwrap();
        assert!(
            node.state().session(&tnm, "S-2").is_none(),
            "no second session"
        );
        assert_eq!(
            node.state()
                .session(&tnm, "S-1")
                .map(|held| held.party_id.as_str().to_owned()),
            Some("TNM".to_owned())
        );
    }

    let desk = reqwest::Client::new()
        .get(format!("http://{}/v1/roamd/sessions", node.http))
        .bearer_auth(operator())
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let rows: Value = serde_json::from_str(&desk).unwrap();
    assert_eq!(rows[0]["owner"], "NL*TNM", "{desk}");
    assert_eq!(rows[0]["session"]["cdr_token"]["uid"], "…E5F6", "{desk}");
    assert!(!desk.contains(CARD), "{desk}");

    node.running.kill().await;
    let journal = files_under(&node.dir);
    assert!(!journal.is_empty(), "the journal is on disk");
    for (path, bytes) in &journal {
        for spelling in [CARD, &CARD.to_lowercase()] {
            assert!(
                !contains(bytes, spelling),
                "{} spells the card's UID",
                path.display()
            );
        }
    }
}
