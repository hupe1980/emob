//! Heute, read from the real estate.
//!
//! `empd`, `billd`, `roamd`, `csmsd` and `deskd` start in-process on loopback from the demo
//! estate (`deploy/estate.example.toml`). One station charges three times, with a good card, a
//! tampered record and a blocked card, and the page is read as a browser reads it: signed in at
//! the provider, with the desk's cookie.
//!
//! The rate's numerator has to be the count of records `billd` received.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use emob_core::Energy;
use emob_service::estate::{self, Env};
use emob_service::{Identity, Shutdown, idp};
use emob_sim::{Fault, Rng, SessionPlan, VirtualStation};
use ocpp_kit::testkit::MockStation;
use ocpp_kit::types::DateTime;
use ocpp_kit::v1_6;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use tokio::sync::Mutex;

const DEMO: &str = include_str!("../../../deploy/estate.example.toml");
const GOOD_CARD: &str = "04A1B2C3D4E5F6";
const BLOCKED_CARD: &str = "04DEADBEEF0001";
/// The people at the desk, by the provider's `sub`.
const OPERATOR: &str = "leitstelle";
const READER: &str = "leser";
const FINANCE: &str = "kasse";
const FINANCE_WRITER: &str = "kasse-pruefung";
const PRIVACY: &str = "datenschutz";
/// The desk's own origin, as a browser states it.
const SITE: &str = "same-origin";
/// A private depot point whose car may feed back.
const FEED_BACK: &str = r#"
[[stations]]
publicly_accessible = false
identity = "V2G-1"
ocpp = "2.1"
security_profile = 1
password_hash = "$argon2id$v=19$m=19456,t=2,p=1$q1iothavEHNDTeGVTzaU5A$FPoYufVFH6pj8V/ENPoPB3jm497gMXbSv9Y82oKyfYA"
evse = "DE*ABC*E00301"
rated_power_kw = "11"
tariff = "ad-hoc"
connector = "iec62196_t2"
location = { id = "LOC-3", name = "Hof", street = "Ring", house_number = "9", postal_code = "10115", city = "Berlin", country = "DE", latitude = "52.531800", longitude = "13.384900", time_zone = "Europe/Berlin" }

[[feed_back]]
id = "hof"
name = "Hof"
stations = ["V2G-1"]
metering_concept = { reference = "NB-1", approved_on = "2026-10-20", formelsatz = "A2", assigned_from = "2026-11-01", operator_consent = true }
"#;
/// Typed in, and never answered.
const MARKER: &str = "PRIVATE-MARKER";
const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";

fn env() -> Env {
    let values: BTreeMap<&str, &str> = [
        ("EMOB_WEBHOOK_SECRET", SECRET),
        (
            "EMOB_KONTO_SIGNING_SECRET",
            "whsec_a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ==",
        ),
        ("EMOB_KONTO_PRODUCER_TOKEN", "konto-producer-token-0001"),
        ("EMOB_SERVICE_TOKEN", "service-token"),
        ("SITED_BETRIEBSHOF_TOKEN", "the-betriebshof-token"),
        (
            "SITED_SIGNING_KEY",
            "VVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVU=",
        ),
        ("EMOB_DESK_CLIENT_SECRET", "local-idp-secret"),
        ("EMOB_PORTAL_CLIENT_SECRET", "local-idp-secret"),
        ("EMPD_TOKEN_KEY", "a key nobody outside empd holds"),
        (
            "EMPD_DATA_KEY",
            "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
        ),
        (
            "ROAMD_DATA_KEY",
            "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=",
        ),
        (
            "CSMSD_DATA_KEY",
            "AwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwMDAwM=",
        ),
        (
            "BILLD_DATA_KEY",
            "BAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQ=",
        ),
        ("EMOB_PARTNER_DE_MSP_TOKEN_A", "token-a-for-de-msp"),
        (
            "EMPD_SIGNING_KEY",
            "ERERERERERERERERERERERERERERERERERERERERERE=",
        ),
        (
            "ROAMD_SIGNING_KEY",
            "IiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiIiI=",
        ),
        (
            "CSMSD_SIGNING_KEY",
            "MzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzMzM=",
        ),
        (
            "BILLD_SIGNING_KEY",
            "REREREREREREREREREREREREREREREREREREREREREQ=",
        ),
        (
            "AGENTD_SIGNING_KEY",
            "VVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVVU=",
        ),
        ("STATION_RECOVERY_CLIENT_SECRET", "local-idp-secret"),
        ("EVIDENCE_TRIAGE_CLIENT_SECRET", "local-idp-secret"),
        ("TARIFF_REVIEW_CLIENT_SECRET", "local-idp-secret"),
        ("COMPLIANCE_SWEEP_CLIENT_SECRET", "local-idp-secret"),
        ("INVOICE_CORRECTION_CLIENT_SECRET", "local-idp-secret"),
    ]
    .into_iter()
    .chain([
        (
            "STATION_RECOVERY_SIGNING_KEY",
            idp::agent_seed("station_recovery"),
        ),
        (
            "INVOICE_CORRECTION_SIGNING_KEY",
            idp::agent_seed("invoice_correction"),
        ),
    ])
    .collect();
    Arc::new(move |name| values.get(name).map(|value| (*value).to_owned()))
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

struct Estate {
    dir: PathBuf,
    empd: SocketAddr,
    billd: SocketAddr,
    roamd: SocketAddr,
    csmsd: SocketAddr,
    agentd: SocketAddr,
    text: String,
}

impl Estate {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "emob-heute-{}-{}",
            std::process::id(),
            time::OffsetDateTime::now_utc().unix_timestamp_nanos()
        ));
        let (empd, billd, roamd, csmsd) = (free_port(), free_port(), free_port(), free_port());
        let agentd = free_port();
        let text = idp::shared()
            .in_estate(DEMO)
            .replace("http://127.0.0.1:9584", &format!("http://{billd}"))
            .replace("http://127.0.0.1:9585", &format!("http://{empd}"))
            .replace("http://127.0.0.1:9583", &format!("http://{roamd}"))
            .replace("http://127.0.0.1:9001", &format!("http://{csmsd}"))
            .replace("http://127.0.0.1:9580", &format!("http://{agentd}"))
            .replace("retry_secs = 5", "retry_secs = 1")
            // `MockStation` speaks profile 1 over `ws://`.
            .replace("security_profile = 2", "security_profile = 1")
            .replace(r#"tls_cert = "../target/dev-tls/server.pem""#, "")
            .replace(r#"tls_key = "../target/dev-tls/server.key""#, "")
            .replace(r#"client_ca = "../target/dev-tls/ca.pem""#, "")
            + FEED_BACK;
        Self {
            dir,
            empd,
            billd,
            roamd,
            csmsd,
            agentd,
            text,
        }
    }

    fn sections<T: serde::de::DeserializeOwned>(&self) -> T {
        estate::from_str(&self.text).expect("the demo estate is one every daemon runs on")
    }
}

/// The day's sessions, an hour apart: a start sent twice is one session.
fn plan(hour: i64) -> SessionPlan {
    let started_at = time::macros::datetime!(2026-11-03 10:00 +1) + time::Duration::hours(hour);
    SessionPlan {
        started_at,
        ended_at: started_at + time::Duration::minutes(30),
        energy: Energy::from_kwh(Decimal::from_str_exact("11.250").unwrap()).unwrap(),
        clock_aligned: false,
        connected_before_charging: time::Duration::seconds(20),
    }
}

fn at(instant: time::OffsetDateTime) -> DateTime {
    DateTime::parse(
        &instant
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap(),
    )
    .unwrap()
}

fn sampled(record: &str, context: v1_6::ReadingContext) -> v1_6::SampledValue {
    let document = json!({
        "signedMeterData": record,
        "signingMethod": "",
        "encodingMethod": "OCMF",
    });
    v1_6::SampledValue::new(document.to_string())
        .with_format(v1_6::ValueFormat::SignedData)
        .with_context(context)
        .with_measurand(v1_6::Measurand::EnergyActiveImportRegister)
}

/// Authorise, start, the signed begin, stop with the signed end.
async fn charge(station: &MockStation, hour: i64, card: &str, faults: &[Fault]) {
    let plan = plan(hour);
    let session = VirtualStation::new(1, &mut Rng::stream(2026, "estate")).charge(&plan, faults);
    let handle = station.handle();
    handle
        .call(v1_6::AuthorizeRequest::new(card))
        .await
        .expect("Authorize");
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            card.to_owned(),
            0,
            at(plan.started_at),
        ))
        .await
        .expect("a start");
    if started.id_tag_info.status != v1_6::AuthorizationStatus::Accepted {
        return;
    }
    let (first, rest) = session.records.split_first().unwrap();
    let (last, middle) = rest.split_last().unwrap();
    let mut values = vec![v1_6::MeterValue::new(
        at(plan.started_at),
        vec![sampled(first, v1_6::ReadingContext::TransactionBegin)],
    )];
    values.extend(middle.iter().map(|record| {
        v1_6::MeterValue::new(
            at(plan.started_at),
            vec![sampled(record, v1_6::ReadingContext::SamplePeriodic)],
        )
    }));
    handle
        .call(v1_6::MeterValuesRequest::new(1, values).with_transaction_id(started.transaction_id))
        .await
        .expect("MeterValues");
    handle
        .call(
            v1_6::StopTransactionRequest::new(0, at(plan.ended_at), started.transaction_id)
                .with_reason(v1_6::Reason::Local)
                .with_transaction_data(vec![v1_6::MeterValue::new(
                    at(plan.ended_at),
                    vec![sampled(last, v1_6::ReadingContext::TransactionEnd)],
                )]),
        )
        .await
        .expect("a stop");
}

/// The desk's cookie for `who`, who signs in once per desk.
async fn cookie(page: &str, who: &str) -> String {
    static HELD: Mutex<BTreeMap<String, String>> = Mutex::const_new(BTreeMap::new());
    let mut held = HELD.lock().await;
    let key = format!("{who}@{page}");
    if let Some(cookie) = held.get(&key) {
        return cookie.clone();
    }
    let start = format!("{page}signin?to=/");
    let cookie = idp::shared().enter(&start, who).await.unwrap();
    held.insert(key, cookie.clone());
    cookie
}

/// The person's own access token, as their assistant presents it.
fn bearer(who: &str) -> &'static str {
    let roles: &[&str] = match who {
        OPERATOR => &["read", "write"],
        READER => &["read"],
        _ => unreachable!("{who} asks through the desk only"),
    };
    idp::bearer(who, roles)
}

/// Whose access token a request carries.
fn asked_by(headers: &axum::http::HeaderMap) -> String {
    use base64::Engine as _;
    let token = headers["authorization"].to_str().unwrap();
    let claims = token.strip_prefix("Bearer ").unwrap().split('.').nth(1);
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(claims.unwrap())
        .unwrap();
    let claims: Value = serde_json::from_slice(&claims).unwrap();
    text(&claims, "sub").to_owned()
}

/// How a record names `who`.
fn actor(who: &str) -> String {
    idp::shared().operator(who).to_string()
}

async fn get(url: &str, token: Option<&str>) -> (u16, String) {
    let browser = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let mut request = browser.get(url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.unwrap();
    (response.status().as_u16(), response.text().await.unwrap())
}

/// A read of the desk's API: the status and the view or the refusal.
async fn read(page: &str, path: &str, token: &str) -> (u16, Value) {
    ask(page, reqwest::Method::GET, path, token, SITE, &Value::Null).await
}

/// A call as the desk's own script makes it.
async fn send(page: &str, path: &str, token: &str, body: &Value) -> (u16, Value) {
    ask(page, reqwest::Method::POST, path, token, SITE, body).await
}

async fn ask(
    page: &str,
    method: reqwest::Method,
    path: &str,
    token: &str,
    site: &str,
    body: &Value,
) -> (u16, Value) {
    let mut request = reqwest::Client::new()
        .request(method.clone(), format!("{page}api/{path}"))
        .header("cookie", cookie(page, token).await);
    if method != reqwest::Method::GET {
        let origin = if site == SITE {
            page.trim_end_matches('/')
        } else {
            "https://elsewhere.example"
        };
        request = request
            .header("origin", origin)
            .header("sec-fetch-site", site)
            .json(body);
    }
    let response = request.send().await.unwrap();
    let headers = response.headers();
    assert_eq!(headers["cache-control"], "no-store", "{path}");
    assert_eq!(headers["x-content-type-options"], "nosniff", "{path}");
    let policy = headers["content-security-policy"].to_str().unwrap();
    assert!(policy.starts_with("default-src 'none'"), "{path}: {policy}");
    assert!(!policy.contains("script-src"), "{path}: {policy}");
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    // A refusal carries the desk's code, or the server's before it, and never
    // what was typed.
    if status >= 400 {
        let problem: Value = serde_json::from_str(&text).unwrap();
        assert!(
            problem["code"].is_string() || problem["title"].is_string(),
            "{path}: {text}"
        );
        assert!(!text.contains(MARKER), "{path}: {text}");
    }
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Nobody but `may` reaches `path`, and nobody at all from another site.
async fn only(page: &str, path: &str, may: &[&str], body: &Value) {
    let cross = ask(
        page,
        reqwest::Method::POST,
        path,
        may[0],
        "cross-site",
        body,
    )
    .await;
    assert_eq!(cross.0, 403, "{path}");
    for token in [READER, OPERATOR, FINANCE, FINANCE_WRITER, PRIVACY] {
        if !may.contains(&token) {
            let (status, refused) = send(page, path, token, body).await;
            assert_eq!(
                (status, &refused["code"]),
                (403, &json!("read_only")),
                "{path}"
            );
        }
    }
}

fn text<'a>(view: &'a Value, field: &str) -> &'a str {
    view[field]
        .as_str()
        .unwrap_or_else(|| panic!("{field}: {view}"))
}

/// Every address opens the same document, which holds no data.
async fn the_desk_is_one_document(page: &str) {
    let client = reqwest::Client::new();
    let mut shells = std::collections::BTreeSet::new();
    for (path, unsigned, status) in [
        ("", 303, 200),
        ("station/CP-1?tab=x", 303, 200),
        // No view: the same document says so, to anybody.
        ("nowhere", 404, 404),
    ] {
        assert_eq!(
            get(&format!("{page}{path}"), None).await.0,
            unsigned,
            "{path}"
        );
        let response = client
            .get(format!("{page}{path}"))
            .header("cookie", cookie(page, READER).await)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status().as_u16(), status, "{path}");
        assert_eq!(response.headers()["cache-control"], "no-store");
        let policy = response.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .to_owned();
        for rule in [
            "default-src 'none'",
            "connect-src 'self'",
            "form-action 'none'",
            "frame-ancestors 'none'",
            "require-trusted-types-for 'script'",
            "trusted-types 'none'",
            "'strict-dynamic'",
        ] {
            assert!(policy.contains(rule), "{rule}: {policy}");
        }
        assert!(!policy.contains("unsafe"), "{policy}");
        let nonce = policy
            .split("'nonce-")
            .nth(1)
            .and_then(|rest| rest.split('\'').next())
            .unwrap_or_else(|| panic!("a nonce: {policy}"))
            .to_owned();
        let html = response.text().await.unwrap();
        assert!(html.contains(&format!("nonce=\"{nonce}\"")), "{html}");
        shells.insert(html.replace(&nonce, ""));
    }
    assert_eq!(shells.len(), 1, "{shells:?}");
    let file = format!("{page}desk/desk.js");
    let first = client.get(&file).send().await.unwrap();
    let tag = first.headers()["etag"].clone();
    let again = client
        .get(&file)
        .header("if-none-match", tag)
        .send()
        .await
        .unwrap();
    assert_eq!(again.status().as_u16(), 304);
    // A form cannot reach the API, and an unknown path under it is refused there.
    let form = client
        .post(format!("{page}api/handovers/resend"))
        .header("cookie", cookie(page, FINANCE_WRITER).await)
        .header("origin", page.trim_end_matches('/'))
        .header("sec-fetch-site", SITE)
        .header("content-type", "application/x-www-form-urlencoded")
        .body("reference=x")
        .send()
        .await
        .unwrap();
    assert_eq!(form.status().as_u16(), 415);
    assert_eq!(read(page, "nowhere", OPERATOR).await.0, 404);
}

/// fleet-navigation/SR-032: every view is offered by the current operator's grants.
/// 071-agents-do-the-work/SR-498: the switch is `csmsd`'s.
async fn an_agent_is_paused_by_a_writer_and_by_nobody_else(page: &str) {
    let recovery = async || {
        let (_, heute) = read(page, "today", READER).await;
        assert_eq!(heute["agents"]["state"], "up", "{heute}");
        let agents = heute["agents"]["view"]["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 5, "every agent the estate names");
        let one = agents.iter().find(|a| a["name"] == "station_recovery");
        one.unwrap()["paused"].clone()
    };
    let turn = async |to: &str, who| {
        let path = format!("agents/station_recovery/{to}");
        send(page, &path, who, &json!({})).await.0
    };
    assert_eq!(recovery().await, Value::Null);
    assert_eq!(turn("pause", READER).await, 403);
    assert_eq!(turn("pause", FINANCE).await, 403);
    assert_eq!(recovery().await, Value::Null);
    assert!(turn("pause", OPERATOR).await < 300);
    let by = recovery().await["by"].as_str().unwrap().to_owned();
    assert!(actor(OPERATOR).ends_with(&by), "{by}");
    assert!(turn("resume", OPERATOR).await < 300);
    assert_eq!(recovery().await, Value::Null);
    let (code, _) = send(page, "agents/nobody/pause", OPERATOR, &json!({})).await;
    assert_eq!(code, 404);
}

async fn the_session_says_what_the_operator_may_do(page: &str) {
    for (who, name, write, finance, privacy) in [
        (READER, "Leserin", false, false, false),
        (OPERATOR, "Leitstelle", true, false, false),
        (FINANCE, "Kasse", false, true, false),
        (FINANCE_WRITER, "Kassenprüfung", true, true, false),
        (PRIVACY, "Datenschutz", false, false, true),
    ] {
        let (status, session) = read(page, "session", who).await;
        assert_eq!(status, 200);
        assert_eq!(
            (&session["write"], &session["finance"], &session["privacy"]),
            (&json!(write), &json!(finance), &json!(privacy)),
            "{who}"
        );
        assert_eq!(session["name"], name);
        assert_eq!(session["zone"], "Europe/Berlin");
        // Whoever signed in is shown by name where a record names them.
        let digest = actor(who);
        assert_eq!(
            session["people"][digest.trim_start_matches("operator:")],
            name
        );
    }
}

/// From a refusal on Heute to what it stands on, and back by its transaction.
async fn investigate(page: &str, refusal: &Value) {
    let position = &refusal["position"];
    let (status, session) = read(page, &format!("sessions/{position}"), OPERATOR).await;
    assert_eq!(status, 200, "{session}");
    assert_eq!(session["identity"], "CP-1");
    assert_eq!(session["station_registered"], true);
    assert_eq!(session["billed"], false);
    assert_eq!(session["why"]["cite"], "[MessEG §33]");
    let body = session.to_string();
    assert!(!body.contains(GOOD_CARD) && !body.contains(BLOCKED_CARD));
    let search = json!({"kind": "transaction", "value": refusal["transaction"]});
    let site = ask(
        page,
        reqwest::Method::POST,
        "lookup",
        READER,
        "cross-site",
        &search,
    )
    .await;
    assert_eq!(site.0, 403);
    let (status, found) = send(page, "lookup", READER, &search).await;
    assert_eq!(status, 200);
    assert_eq!(found["items"][0]["position"], *position, "{found}");
}

async fn line_credits_need_a_finance_writer(page: &str) {
    let month = json!({"account": "PAYER-PRIVATE", "period": "2026-01", "page": 0});
    only(page, "credits/lines", &[FINANCE_WRITER], &month).await;
    let credit = json!({"reason": "goodwill", "account": "PAYER-PRIVATE", "period": "2026-01",
                        "line": "L/1", "amount": "1.00", "review": "0".repeat(64)});
    for path in ["credits/review", "credits/confirm"] {
        only(page, path, &[FINANCE_WRITER], &credit).await;
    }
    // A month nobody closed has no line to credit.
    let (status, problem) = send(page, "credits/lines", FINANCE_WRITER, &month).await;
    assert_eq!((status, &problem["code"]), (404, &json!("not_found")));
    let typo = json!({"account": MARKER, "period": "2026-13", "page": 0});
    assert_eq!(
        send(page, "credits/lines", FINANCE_WRITER, &typo).await.0,
        400
    );
}

/// A writer invites, the desk shows the code once, the signed-in person redeems it, and the
/// desk lists what that person holds.
async fn a_writer_invites_and_the_code_is_shown_once(
    page: &str,
    empd: SocketAddr,
    idp: &idp::Idp,
) -> String {
    let path = "customer-access/invite";
    let invite = json!({"kind": "account", "reference": "PAYER-PRIVATE"});
    only(page, path, &[OPERATOR, FINANCE_WRITER], &invite).await;
    for (wrong, status) in [
        (json!({"kind": "account", "reference": "NO-SUCH"}), 404),
        (
            json!({"kind": "agreement", "reference": "PAYER-PRIVATE"}),
            400,
        ),
        (json!({"kind": "card", "reference": "PAYER-PRIVATE"}), 422),
    ] {
        assert_eq!(
            send(page, path, OPERATOR, &wrong).await.0,
            status,
            "{wrong}"
        );
    }
    let (status, made) = send(page, path, OPERATOR, &invite).await;
    assert_eq!(status, 200, "{made}");
    let code = text(&made, "code");
    assert_eq!(code.len(), 39);
    // Asked again, it is another code: the desk keeps none.
    assert_ne!(send(page, path, OPERATOR, &invite).await.1["code"], code);

    let subject = emob_service::oidc::subject(&idp.issuer, "private-fixture");
    let open = json!({"subject": subject});
    // Nobody the desk can open before the code is redeemed.
    assert_eq!(
        send(page, "customer-access/open", OPERATOR, &open).await.0,
        404
    );
    let redeemed = reqwest::Client::new()
        .post(format!("http://{empd}/v1/empd/customer/invitations/redeem"))
        .bearer_auth(idp.access_token("private-fixture"))
        .json(&json!({"code": code}))
        .send()
        .await
        .unwrap();
    assert_eq!(redeemed.status().as_u16(), 204);
    let (status, held) = send(page, "customer-access/open", OPERATOR, &open).await;
    assert_eq!(status, 200, "{held}");
    assert_eq!(held["accounts"], json!(["PAYER-PRIVATE"]));
    subject
}

/// Privacy-only staff can review a subject and reopen the same owner receipt.
// 045-classified-events-erasure/SR-114
async fn erasure_is_reviewed_by_a_named_privacy_operator(page: &str, subject: &str) {
    for role in [READER, OPERATOR, FINANCE] {
        assert_eq!(read(page, "customer-erasure", role).await.0, 403);
    }
    let (status, requests) = read(page, "customer-erasure", PRIVACY).await;
    assert_eq!((status, &requests["items"]), (200, &json!([])));
    let person = json!({"subject": subject});
    for action in ["review", "status", "confirm"] {
        let body = json!({"subject": MARKER, "operation": MARKER});
        only(
            page,
            &format!("customer-erasure/{action}"),
            &[PRIVACY],
            &body,
        )
        .await;
    }
    let (status, current) = send(page, "customer-erasure/status", PRIVACY, &person).await;
    assert_eq!((status, &current["state"]), (200, &json!("active")));
    let (status, review) = send(page, "customer-erasure/review", PRIVACY, &person).await;
    assert_eq!((status, &review["state"]), (200, &json!("ready")));
    assert_eq!(review["accounts"], 1);
    let confirm = json!({"subject": subject, "operation": review["operation"]});
    let path = "customer-erasure/confirm";
    let (status, receipt) = send(page, path, PRIVACY, &confirm).await;
    assert_eq!((status, &receipt["state"]), (200, &json!("erased")));
    assert_eq!(receipt["actor"], actor(PRIVACY));
    assert!(receipt["erased_at"].is_string());
    assert_eq!(send(page, path, PRIVACY, &confirm).await.1, receipt);
    let (_, later) = send(page, "customer-erasure/status", PRIVACY, &person).await;
    assert_eq!(later, receipt);
}

/// Finance reads the handovers billd keeps; sending one again takes a finance writer, from this
/// page.
async fn handovers_are_read_by_finance_and_resent_by_a_writer(page: &str) {
    for (token, status) in [
        (READER, 403),
        (OPERATOR, 403),
        (PRIVACY, 403),
        (FINANCE, 200),
        (FINANCE_WRITER, 200),
    ] {
        assert_eq!(read(page, "handovers", token).await.0, status);
    }
    assert_eq!(
        read(page, "handovers?state=%3Cscript%3E", FINANCE).await.0,
        400
    );
    let gone = json!({"reference": "month/PAYER-PRIVATE/2026-01/1"});
    only(page, "handovers/resend", &[FINANCE_WRITER], &gone).await;
    assert_eq!(
        send(page, "handovers/resend", FINANCE_WRITER, &gone)
            .await
            .0,
        404
    );
}

/// Finance reads the invoices; each step of a cancellation takes a finance writer, from this
/// page.
async fn invoices_are_read_by_finance_and_cancelled_by_a_writer(page: &str) {
    for (token, status) in [
        (READER, 403),
        (OPERATOR, 403),
        (PRIVACY, 403),
        (FINANCE, 200),
        (FINANCE_WRITER, 200),
    ] {
        assert_eq!(read(page, "invoices", token).await.0, status);
    }
    assert_eq!(read(page, "invoices/R-GONE", READER).await.0, 403);
    assert_eq!(read(page, "invoices/R-GONE", FINANCE).await.0, 404);
    let digest = "ab".repeat(32);
    let asked = json!({"number": "R-GONE", "reason": "wrong", "reissue": false});
    let mut confirmed = asked.clone();
    confirmed["review"] = json!(digest);
    let dismissed = json!({"number": "R-GONE", "proposal": digest});
    for (step, body) in [
        ("preview", &asked),
        ("confirm", &confirmed),
        ("dismiss", &dismissed),
    ] {
        let path = format!("invoices/{step}");
        only(page, &path, &[FINANCE_WRITER], body).await;
        assert_eq!(send(page, &path, FINANCE_WRITER, body).await.0, 404);
    }
}

/// One MCP call to the desk, as an assistant makes it: bearer, JSON-RPC.
async fn mcp(
    page: &str,
    token: Option<&str>,
    host: Option<&str>,
    method: &str,
    params: Value,
) -> (u16, Value) {
    let mut request = reqwest::Client::new()
        .post(format!("{page}mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2025-06-18")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}));
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(host) = host {
        request = request.header("host", host);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

async fn call(page: &str, tool: &str, arguments: Value) -> Value {
    let (status, answer) = mcp(
        page,
        Some(bearer(READER)),
        None,
        "tools/call",
        json!({"name":tool,"arguments":arguments}),
    )
    .await;
    assert_eq!(status, 200, "{tool}: {answer}");
    let result = &answer["result"];
    assert_ne!(result["isError"], true, "{tool}: {answer}");
    result["structuredContent"].clone()
}

/// Spec 046: an operator's assistant reads what the operator reads, with the
/// operator's own credential, and every tool is `read`.
// 046-agent-read-tools/SR-116 046-agent-read-tools/SR-117 046-agent-read-tools/SR-118 046-agent-read-tools/SR-119
async fn an_assistant_reads_sessions_faults_and_disputes(page: &str) {
    // No bearer, or an unknown one, is refused before any tool.
    assert_eq!(mcp(page, None, None, "tools/list", json!({})).await.0, 401);
    assert_eq!(
        mcp(page, Some("not-the-token"), None, "tools/list", json!({}))
            .await
            .0,
        401
    );
    // A rebound host is refused.
    assert_ne!(
        mcp(
            page,
            Some(bearer(READER)),
            Some("attacker.example"),
            "tools/list",
            json!({})
        )
        .await
        .0,
        200
    );
    // Every tool is read, and says so.
    let (status, listed) = mcp(page, Some(bearer(READER)), None, "tools/list", json!({})).await;
    assert_eq!(status, 200, "{listed}");
    let tools = listed["result"]["tools"]
        .as_array()
        .unwrap_or_else(|| panic!("{listed}"));
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(names.len(), deskd::mcp::LEVELS.len(), "{names:?}");
    for tool in tools {
        assert_eq!(tool["_meta"]["x-mcp"]["level"], "read", "{tool}");
        assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
    }
    // Why did a session fail, from faults to the evidence.
    let faults = call(page, "faults", json!({"limit": 5})).await;
    let refused = &faults["refused"]["sessions"][0];
    assert!(
        refused["why"]["what"]
            .as_str()
            .unwrap_or_else(|| panic!("{faults}"))
            .contains("signature"),
        "{faults}"
    );
    assert_eq!(refused["why"]["citation"], "[MessEG §33]");
    let found = call(
        page,
        "find_sessions",
        json!({"transaction": refused["transaction"]}),
    )
    .await;
    assert_eq!(
        found["sessions"][0]["position"], refused["position"],
        "{found}"
    );
    let session = call(page, "session", json!({"position": refused["position"]})).await;
    assert_eq!(session["billed"], false);
    assert!(session["why"]["fix"].is_string(), "{session}");
    // Nothing that identifies a card, and no bearer link.
    for absent in ["card_reference", "receipt"] {
        assert!(session.get(absent).is_none(), "{absent}: {session}");
    }
    let everything = format!("{faults}{found}{session}");
    for absent in [GOOD_CARD, BLOCKED_CARD] {
        assert!(
            !everything.contains(absent),
            "{absent} reached the assistant"
        );
    }
    // What partners have not accepted.
    let disputes = call(page, "disputes", json!({})).await;
    assert!(disputes["records"].is_array(), "{disputes}");
}

/// Heute reads `csmsd`'s holds at their own cursor, and the desk's decision goes to `csmsd`
/// under a writer's token from this origin only. The hold itself is raised in `csmsd`'s
/// `an_agent_acts_through_the_gate`.
async fn agent_holds_are_read_and_settled_through_the_desk(page: &str) {
    let (status, heute) = read(page, "today?agent=0", OPERATOR).await;
    assert_eq!(status, 200);
    assert_eq!(heute["csmsd"]["state"], "up", "csmsd takes the cursor");
    assert_eq!(heute["csmsd"]["view"]["agent_holds"]["items"], json!([]));
    let settle = "stations/CP-1/agent-holds/reset/settle";
    only(page, settle, &[OPERATOR, FINANCE_WRITER], &json!({})).await;
    let other = "stations/CP-1/agent-holds/remote_start/settle";
    assert_eq!(send(page, other, OPERATOR, &json!({})).await.0, 404);
    // Nothing is held: `csmsd` says so.
    let (status, _) = send(page, settle, OPERATOR, &json!({})).await;
    assert!(status == 204 || status == 404, "{status}");
}

/// heute-acts/SR-030, heute-acts/SR-032, heute-acts/SR-034: a reader can inspect both owners' evidence. Only a writer
/// can review and confirm on the same origin; the result names that writer.
async fn control_card(page: &str) -> Value {
    let by_visual = json!({"kind": "visual", "value": "MOB-1001"});
    let (status, found) = send(page, "lookup", READER, &by_visual).await;
    assert_eq!((status, &found["found"]), (200, &json!("cards")), "{found}");
    let reference = text(&found["items"][0], "reference").to_owned();
    let lookup = json!({"kind": "reference", "value": reference});
    let (_, card) = send(page, "lookup", READER, &lookup).await;
    assert_eq!(card["card"]["blocked"], false, "{card}");
    assert_eq!(card["card"]["history"], json!([]));

    let writers = [OPERATOR, FINANCE_WRITER];
    let block = json!({"reference": reference, "blocked": true, "reason": "lost"});
    only(page, "cards/preview", &writers, &block).await;
    let (status, review) = send(page, "cards/preview", OPERATOR, &block).await;
    assert_eq!(status, 200, "{review}");
    assert_eq!(review["effect"], "refuse_online");
    assert_eq!(review["offline_cache"], "unchanged");
    let operation = text(&review, "operation");
    let confirm = json!({"operation": operation, "reference": reference});
    only(page, "cards/confirm", &writers, &confirm).await;
    let (status, applied) = send(page, "cards/confirm", OPERATOR, &confirm).await;
    assert_eq!(status, 200, "{applied}");
    let (_, card) = send(page, "lookup", READER, &lookup).await;
    let change = &card["card"]["history"][0];
    assert_eq!(card["card"]["blocked"], true);
    assert_eq!(change["operation"], operation);
    assert_eq!(change["actor"], actor(OPERATOR));
    assert!(!card.to_string().contains(GOOD_CARD) && !card.to_string().contains(OPERATOR));
    let (status, stale) = send(page, "cards/confirm", OPERATOR, &confirm).await;
    assert_eq!((status, &stale["code"]), (409, &json!("conflict")));

    let unblock = json!({"reference": reference, "blocked": false, "reason": "recovered"});
    let (status, review) = send(page, "cards/preview", OPERATOR, &unblock).await;
    assert_eq!(
        (status, &review["effect"]),
        (200, &json!("evaluate_contract"))
    );
    let confirm = json!({"operation": review["operation"], "reference": reference});
    assert_eq!(send(page, "cards/confirm", OPERATOR, &confirm).await.0, 200);
    let (_, card) = send(page, "lookup", READER, &lookup).await;
    let reasons: Vec<_> = card["card"]["history"]
        .as_array()
        .unwrap()
        .iter()
        .map(|change| text(change, "reason"))
        .collect();
    assert_eq!(reasons, ["recovered", "lost"], "newest first");
    confirm
}

/// native-driver-enrolment/SR-303 and native-driver-enrolment/SR-305.
/// The signed-in writer reviews the owner's rates, confirms once, and a reader
/// can reconcile the accepted agreement with the original point and fee version.
async fn enrol_card(page: &str) -> Value {
    let (status, options) = read(page, "contracts", OPERATOR).await;
    assert_eq!(status, 200, "{options}");
    let offer = options["offers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|offer| offer["point"] == "DE*ABC*E00001" && offer["plan"] == "standard")
        .unwrap_or_else(|| panic!("{options}"));
    assert_eq!(read(page, "contracts", READER).await.0, 403);

    let writers = [OPERATOR, FINANCE_WRITER];
    let intake = json!({"point": offer["point"], "plan": offer["plan"], "stock": "STOCK-1004",
                        "account": "PAYER-FLEET"});
    only(page, "contracts/preview", &writers, &intake).await;
    let (status, review) = send(page, "contracts/preview", OPERATOR, &intake).await;
    assert_eq!(status, 200, "{review}");
    let terms = &review["offer"];
    assert_eq!(terms["name"], "MSP Standard");
    assert_eq!(terms["point"], "DE*ABC*E00001");
    assert_eq!(
        terms["prices"][0],
        json!({"per": "energy", "amount": "0.60"})
    );
    assert!(terms["monthly"].is_string() && terms["version"].is_string());
    let id = text(&review, "operation");
    let confirm = json!({"operation": id});
    let lookup = json!({"agreement": id});
    assert_eq!(send(page, "contracts/lookup", READER, &lookup).await.0, 404);
    only(page, "contracts/confirm", &writers, &confirm).await;
    let (status, issued) = send(page, "contracts/confirm", OPERATOR, &confirm).await;
    assert_eq!(status, 200, "{issued}");
    assert_eq!(issued["reference"], id);
    assert_eq!(issued["actor"], actor(OPERATOR));
    assert_eq!(
        send(page, "contracts/confirm", OPERATOR, &confirm).await.1,
        issued
    );
    let site = ask(
        page,
        reqwest::Method::POST,
        "contracts/lookup",
        READER,
        "cross-site",
        &lookup,
    );
    assert_eq!(site.await.0, 403);
    assert_eq!(
        send(page, "contracts/lookup", READER, &lookup).await,
        (200, issued.clone())
    );

    let change = json!({"agreement": id, "action": "replace", "stock": "STOCK-1006"});
    only(page, "contracts/change/preview", &writers, &change).await;
    let changed = json!({"agreement": id, "operation": id});
    only(page, "contracts/change/confirm", &writers, &changed).await;
    let (status, pending) = send(page, "contracts/change/preview", OPERATOR, &change).await;
    assert_eq!((status, &pending["account"]), (200, &json!("PAYER-FLEET")));
    for view in [&review, &issued, &pending] {
        let view = view.to_string();
        for private in [
            "STOCK-1004",
            "STOCK-1006",
            "04AB0000000004",
            "04AB0000000006",
            OPERATOR,
        ] {
            assert!(!view.contains(private), "{private}: {view}");
        }
    }
    confirm
}

/// A writer records a private request and confirms the exact review. A reader, a
/// finance-only account and a cross-origin submission cannot enter the case.
async fn review_private_withdrawal(page: &str) {
    let writers = [OPERATOR, FINANCE_WRITER];
    let private = json!({"private": MARKER});
    for action in ["lookup", "intake", "review", "confirm"] {
        only(
            page,
            &format!("contracts/withdrawal/{action}"),
            &writers,
            &private,
        )
        .await;
    }
    let intake = json!({"point": "DE*ABC*E00001", "plan": "standard", "stock": "STOCK-1005",
                        "account": "PAYER-PRIVATE"});
    let (status, enrolment) = send(page, "contracts/preview", OPERATOR, &intake).await;
    assert_eq!(status, 200, "{enrolment}");
    let agreement = &enrolment["operation"];
    let (status, _) = send(
        page,
        "contracts/confirm",
        OPERATOR,
        &json!({"operation": agreement}),
    )
    .await;
    assert_eq!(status, 200);

    let lookup = json!({"agreement": agreement});
    let path = "contracts/withdrawal";
    let (status, fresh) = send(page, &format!("{path}/lookup"), OPERATOR, &lookup).await;
    assert_eq!((status, &fresh["case"]), (200, &Value::Null));
    let received = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let request = json!({"agreement": agreement, "request_ref": "MAIL-DESK-1", "channel": "email",
                         "received_at": received});
    let (status, saved) = send(page, &format!("{path}/intake"), OPERATOR, &request).await;
    assert_eq!(
        (status, &saved["stage"]),
        (200, &json!("received")),
        "{saved}"
    );
    assert_eq!(saved["request_ref"], "MAIL-DESK-1");
    let draft = json!({"agreement": agreement, "outcome": "approve", "evidence_ref": "FILE-904",
                       "billing": "review_required"});
    let (status, review) = send(page, &format!("{path}/review"), OPERATOR, &draft).await;
    assert_eq!(
        (status, &review["blocks_online"]),
        (200, &json!(true)),
        "{review}"
    );
    let confirm = json!({"agreement": agreement, "operation": review["operation"]});
    let (status, approved) = send(page, &format!("{path}/confirm"), OPERATOR, &confirm).await;
    assert_eq!(
        (status, &approved["stage"]),
        (200, &json!("approved")),
        "{approved}"
    );
    assert_eq!(approved["decision"]["evidence_ref"], "FILE-904");
    let (_, again) = send(page, &format!("{path}/confirm"), OPERATOR, &confirm).await;
    assert_eq!(again, approved);
    let (_, file) = send(page, &format!("{path}/lookup"), OPERATOR, &lookup).await;
    assert_eq!(file["case"], approved);
    let (_, view) = send(page, "contracts/lookup", OPERATOR, &lookup).await;
    assert_eq!(view["withdrawal"], "approved");
    // Its lines are a finance writer's to credit.
    let credit = json!({"agreement": agreement, "account": "PAYER-PRIVATE", "period": "2026-11",
                        "line": "L/1", "amount": "1.00"});
    assert_eq!(send(page, "credits/review", OPERATOR, &credit).await.0, 403);
}

/// Spec 073: every member of staff reads the quota's year, finance and writers
/// change it, and `csmsd`'s refusal arrives as a sentence at its field.
async fn the_quota_is_read_by_staff_and_filed_by_two_roles(page: &str) {
    let put = |path: &'static str, token: &'static str, site: &'static str, body: Value| async move {
        ask(page, reqwest::Method::PUT, path, token, site, &body).await
    };
    let year = |token| async move {
        let (status, year) = read(page, "quota?year=2026", token).await;
        assert_eq!(status, 200, "{year}");
        year
    };
    let point = |year: &Value| {
        let points = year["points"]["lines"]["items"].as_array().unwrap();
        points
            .iter()
            .find(|point| point["station"] == "CP-1")
            .unwrap()
            .clone()
    };
    let before = point(&year(READER).await);
    assert_eq!(before["standing"], "refused");
    assert_eq!(
        before["gaps"],
        json!(["no_conformity_declaration", "no_operator_code"])
    );
    assert_eq!(
        (&before["mwh"], &before["sessions"]),
        (&json!("0.01125"), &json!(1)),
        "the one signed session"
    );

    let declared = json!({
        "operator_name": "Stadtwerke Musterstadt GmbH", "conformity_signed_on": "2026-06-01",
        "operator_code": true, "third_party": null,
    });
    let path = "quota/2026/declaration";
    for token in [READER, PRIVACY] {
        let (status, refused) = put(path, token, SITE, declared.clone()).await;
        assert_eq!((status, &refused["code"]), (403, &json!("read_only")));
    }
    assert_eq!(
        put(path, FINANCE, "cross-site", declared.clone()).await.0,
        403
    );
    let saved = put(path, FINANCE, SITE, declared).await;
    assert_eq!(saved.0, 204, "{}", saved.1);
    assert_eq!(point(&year(READER).await)["standing"], "counted");

    for path in [
        "quota/2026/points/make",
        "quota/2026/points/filed",
        "quota-vehicles/BUS%2012/remove",
    ] {
        let sent = json!({"digest": "0", "on": "2027-01-04", "reference": null});
        only(page, path, &[OPERATOR, FINANCE, FINANCE_WRITER], &sent).await;
    }
    let (status, ahead) = send(page, "quota/2099/vehicles/make", OPERATOR, &json!({})).await;
    assert_eq!(
        (status, &ahead["code"]),
        (422, &json!("refused")),
        "{ahead}"
    );
    assert_eq!(ahead["reason"]["en"], "The year has not begun.");

    // The register's entry is part of the station's form, and refused at its field.
    let (_, form) = read(page, "stations/CP-1/form", OPERATOR).await;
    assert_eq!(form["register_id"], "1000001");
    for (field, value) in [("register_notified", "2099-01-01"), ("register_id", "")] {
        let mut form = form.clone();
        form["reason"] = json!("Correct the register entry");
        form[field] = json!(value);
        let (status, refused) = put("stations/CP-1", OPERATOR, SITE, form).await;
        assert_eq!(
            (status, &refused["field"]),
            (422, &json!(field)),
            "{refused}"
        );
    }

    let bus = json!({
        "class": "m3", "registered_on": "2025-04-01", "copy_on": "2026-10-01",
        "designated_on": null, "battery_electric": true,
        "certificate": {"holder": MARKER, "vin": "WVWZZZ1JZXW000001", "check_digit": "4"},
    });
    let (status, plate) = put("quota-vehicles/AC-EM%20123E", FINANCE, SITE, bus.clone()).await;
    assert_eq!((status, &plate["field"]), (422, &json!("reference")));
    let kept = put("quota-vehicles/BUS%2012", OPERATOR, SITE, bus).await;
    assert_eq!(kept.0, 204, "{}", kept.1);
    let vehicles = year(READER).await["vehicles"].clone();
    assert_eq!(vehicles["lines"]["items"][0]["reference"], "BUS 12");
    for named in [MARKER, "WVWZZZ1JZXW000001"] {
        assert!(!vehicles.to_string().contains(named), "{vehicles}");
    }
}

/// Spec 074: a writer sets the plan, finance or a writer nets the month, and
/// each refusal of `csmsd` arrives as a sentence at its field.
async fn a_feed_back_month_is_netted_from_the_desk(page: &str) {
    let put = |path: &'static str, token: &'static str, body: Value| async move {
        ask(page, reqwest::Method::PUT, path, token, SITE, &body).await
    };
    let (status, view) = read(page, "feed-back", READER).await;
    assert_eq!(status, 200, "{view}");
    let site = &view["sites"][0];
    assert_eq!((&site["id"], &site["plan"]), (&json!("hof"), &Value::Null));
    assert_eq!(site["points"][0]["station"], "V2G-1");
    let (_, heute) = read(page, "today", READER).await;
    let waits = &heute["csmsd"]["view"]["feed_back"][0];
    assert_eq!(
        (&waits["month"], &waits["standing"]),
        (&json!("2026-11"), &json!("grid_missing")),
        "{waits}"
    );

    let window = |kw: &str| {
        json!({"min_soc": 40, "windows": [
            {"from": "2099-01-01T17:00:00Z", "until": "2099-01-01T20:00:00Z", "kw": kw, "station": null}]})
    };
    let plan = "feed-back/hof/plan";
    for token in [READER, FINANCE] {
        assert_eq!(put(plan, token, window("8")).await.0, 403);
    }
    let (status, strong) = put(plan, OPERATOR, window("50")).await;
    assert_eq!(
        (status, &strong["field"]),
        (422, &json!("windows[0].kw")),
        "{strong}"
    );
    assert_eq!(put(plan, OPERATOR, window("8")).await.0, 204);
    let (_, view) = read(page, "feed-back", READER).await;
    assert_eq!(view["sites"][0]["plan"]["windows"][0]["kw"], "8", "{view}");

    let month = "feed-back/hof/months/2026-11";
    let (_, waiting) = read(page, month, READER).await;
    assert!(
        text(&waiting["refused"], "en").contains("Upload its file"),
        "{waiting}"
    );
    let mut csv = "quarter_hour;draw_kwh;feed_in_kwh\n".to_owned();
    let first = time::macros::datetime!(2026-11-01 00:00 +1);
    for quarter in 0..2880 {
        let at = first + time::Duration::minutes(15 * quarter);
        let at = at
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        csv += &format!("{at};2.5;0\n");
    }
    let grid = "feed-back/hof/months/2026-11/grid";
    assert_eq!(put(grid, READER, json!({ "csv": csv })).await.0, 403);
    let half = csv.lines().take(97).collect::<Vec<_>>().join("\n");
    let (status, short) = put(grid, FINANCE, json!({ "csv": half })).await;
    assert_eq!((status, &short["field"]), (422, &json!("csv")), "{short}");
    assert!(
        text(&short["reason"], "en").contains("96 of 2880"),
        "{short}"
    );
    assert_eq!(put(grid, FINANCE, json!({ "csv": csv })).await.0, 204);

    let settle = "feed-back/hof/months/2026-11/settle";
    only(
        page,
        settle,
        &[OPERATOR, FINANCE, FINANCE_WRITER],
        &json!({}),
    )
    .await;
    assert_eq!(send(page, settle, FINANCE, &json!({})).await.0, 204);
    let (status, again) = send(page, settle, FINANCE, &json!({})).await;
    assert_eq!(
        (status, &again["code"]),
        (422, &json!("refused")),
        "{again}"
    );
    let (_, settled) = read(page, month, READER).await;
    assert_eq!(settled["settled"]["outdated"], false, "{settled}");
    assert_eq!(
        settled["settled"]["figures"][0],
        json!({"number": "3", "value": "7200.0"})
    );
    let (_, heute) = read(page, "today", READER).await;
    let waits = heute["csmsd"]["view"]["feed_back"].as_array().unwrap();
    assert!(
        waits.iter().all(|waits| waits["month"] != "2026-11"),
        "{waits:?}"
    );
}

async fn edit_publication_settings(page: &str, csmsd: SocketAddr) {
    let path = "stations/CP-1";
    let (status, mut form) = read(page, "stations/CP-1/form", OPERATOR).await;
    assert_eq!(status, 200, "{form}");
    assert_eq!(read(page, "stations/CP-1/form", READER).await.0, 403);
    // 062-http-as-the-rfcs-mean-it/SR-117: the form carries the version it
    // was opened on.
    assert_eq!(text(&form, "version").len(), 32);
    assert_eq!(form["publicly_accessible"], true);
    assert_eq!(form["fully_renewable"], Value::Null);
    form["reason"] = json!("Verify electricity declaration");
    form["fully_renewable"] = json!(false);
    let put = |site: &'static str, token: &'static str, form: Value| async move {
        ask(page, reqwest::Method::PUT, path, token, site, &form).await
    };
    // An older or tampered form must not silently turn off a public station.
    let mut missing = form.clone();
    missing
        .as_object_mut()
        .unwrap()
        .remove("publicly_accessible");
    assert_eq!(put(SITE, OPERATOR, missing).await.0, 422);
    assert_eq!(put(SITE, READER, form.clone()).await.0, 403);
    assert_eq!(put("cross-site", OPERATOR, form.clone()).await.0, 403);
    let saved = put(SITE, OPERATOR, form.clone()).await;
    assert_eq!(saved.0, 204, "{}", saved.1);
    // A second operator who opened the form before that change saves nothing.
    let late = put(SITE, OPERATOR, form).await;
    assert_eq!((late.0, &late.1["code"]), (409, &json!("changed")));
    let (_, view) = get(
        &format!("http://{csmsd}/v1/csmsd/stations/CP-1"),
        Some(bearer(OPERATOR)),
    )
    .await;
    let station: deskd::station::StationPage = serde_json::from_str(&view).unwrap();
    assert!(station.publicly_accessible);
    assert_eq!(station.fully_renewable, Some(false));
    assert!(!station.show_price);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_rate_heute_shows_is_the_count_billd_received() {
    tokio::time::timeout(Duration::from_secs(30), async {
        let estate = Estate::new();
        // Customers and staff sign in at the local provider.
        let idp = idp::shared();
        let empd = empd::daemon::run(empd::daemon::Options {
            http: estate.empd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: estate.dir.join("journals/empd"),
            custody: estate.dir.join("custody"),
            estate: estate.sections(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("empd", "test"),
        })
        .await
        .expect("empd starts");
        let billd = billd::daemon::run(billd::daemon::Options {
            http: estate.billd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: estate.dir.join("journals/billd"),
            estate: estate.sections(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("billd", "test"),
        })
        .await
        .expect("billd starts");
        let roamd = roamd::daemon::run(roamd::daemon::Options {
            http: estate.roamd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: estate.dir.join("journals/roamd"),
            estate: estate.sections(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("roamd", "test"),
        })
        .await
        .expect("roamd starts");
        let csmsd = csmsd::daemon::run(csmsd::daemon::Options {
            ocpp: "127.0.0.1:0".parse().unwrap(),
            http: estate.csmsd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: estate.dir.join("journals/csmsd"),
            estate: estate.sections(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("csmsd", "test"),
            clock: emob_service::system_clock(),
        })
        .await
        .expect("csmsd starts");
        let agentd = agentd::daemon::run(agentd::daemon::Options {
            http: estate.agentd,
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: estate.dir.join("journals/agentd"),
            estate: estate.sections(),
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("agentd", "test"),
            clock: emob_service::system_clock(),
            rhythm: None,
        })
        .await
        .expect("agentd starts");
        // The publisher fixture serves only its bounded evidence route. Heute must
        // use the configured origin and its operator token.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let publisher = listener.local_addr().unwrap();
        let routes = axum::Router::new().route(
            "/v1/poid/dynamic",
            axum::routing::get(|headers: axum::http::HeaderMap| async move {
                assert_eq!(asked_by(&headers), OPERATOR, "each with their own token");
                axum::Json(json!({
                    "accepted_at": "2026-11-25T09:10:33Z", "snapshot_at": "2026-11-25T09:00:00Z",
                    "static_attempts": 4, "static_last_attempt": "2026-11-25T08:51:00Z", "static_accepted_at": "2026-11-25T08:51:12Z",
                    "attempts": 13, "last_attempt": "2026-11-25T09:10:31Z",
                    "changes": 12, "missed_deadlines": 1, "problem": null,
                }))
            }),
        );
        let serving = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        let mut desk_estate: deskd::Estate = estate.sections();
        desk_estate.desk.poid = Some(format!("http://{publisher}"));
        let desk = deskd::run(deskd::Options {
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            estate: desk_estate,
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("deskd", "test"),
            clock: deskd::system_clock(),
            witness: estate.dir.join("witness"),
        })
        .await
        .expect("deskd starts");
        let page = format!("http://{}/", desk.http);
        line_credits_need_a_finance_writer(&page).await;
        handovers_are_read_by_finance_and_resent_by_a_writer(&page).await;
        invoices_are_read_by_finance_and_cancelled_by_a_writer(&page).await;
        let person = a_writer_invites_and_the_code_is_shown_once(&page, estate.empd, idp).await;
        erasure_is_reviewed_by_a_named_privacy_operator(&page, &person).await;

        // deskd witnesses every journalled daemon it reads.
        let rounds = desk.watch.round().await;
        let (here, away): (Vec<_>, Vec<_>) = rounds.iter().partition(|(_, verdict)| verdict.is_ok());
        assert_eq!(here.len(), 5, "{rounds:?}");
        assert!(
            here.iter()
                .all(|(_, verdict)| verdict.as_ref().is_ok_and(|v| !v.is_alarm())),
            "{rounds:?}"
        );
        // The site's own controller does not run here.
        let away: Vec<&str> = away.iter().map(|(name, _)| name.as_str()).collect();
        assert_eq!(away, ["sited/betriebshof"]);

        // Without a sign-in, no page and no data; a bearer opens no page.
        for token in [None, Some(bearer(OPERATOR))] {
            assert_eq!(get(&page, token).await, (303, String::new()));
            for path in ["api/session", "api/today"] {
                let (status, body) = get(&format!("{page}{path}"), token).await;
                assert_eq!(status, 401);
                assert!(body.contains("signed_out"), "{body}");
            }
        }
        the_desk_is_one_document(&page).await;
        the_session_says_what_the_operator_may_do(&page).await;
        an_agent_is_paused_by_a_writer_and_by_nobody_else(&page).await;
        // A cursor is a number or the desk refuses, echoing nothing.
        for query in ["refused=PRIVATE-MARKER", "silent=-1", "invoices=1e3"] {
            assert_eq!(read(&page, &format!("today?{query}"), OPERATOR).await.0, 400, "{query}");
        }
        assert_eq!(
            read(&page, "today?refused=0", OPERATOR).await.0,
            200,
            "a cursor past the oldest is an empty page"
        );

        let station =
            MockStation::builder("CP-1")
        .versions([ocpp_kit::Version::V1_6])
        .connect(&format!("ws://{}/ocpp", csmsd.ocpp)).expect("a station");
        station.boot(ocpp_kit::Version::V1_6).await.expect("a boot");
        charge(&station, 0, GOOD_CARD, &[]).await;
        charge(&station, 1, GOOD_CARD, &[Fault::TamperedValue]).await;
        charge(&station, 2, BLOCKED_CARD, &[]).await;

        // The good session reaches billd through csmsd's outbox.
        let billd_view = format!("http://{}/v1/billd/today", estate.billd);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        let received = loop {
            let (_, body) = get(&billd_view, Some(bearer(OPERATOR))).await;
            let view: Value = serde_json::from_str(&body).unwrap();
            let received = usize::try_from(view["received"].as_u64().unwrap()).unwrap();
            if received > 0 {
                break received;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "billd never received the record"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        };

        // Today's numerator is billd's count: every session here ran today.
        let (_, body) = get(
            &format!("http://{}/v1/csmsd/today", estate.csmsd),
            Some(bearer(OPERATOR)),
        )
        .await;
        let csmsd_view: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            csmsd_view["success"]["today"]["estate"],
            csmsd_view["success"]["week"]["estate"]
        );
        let estate_rate = &csmsd_view["success"]["today"]["estate"];
        assert_eq!(estate_rate["billed"].as_u64().unwrap(), received as u64);
        assert_eq!(estate_rate["attempted"], 3, "{estate_rate}");
        assert_eq!(estate_rate["failed"]["evidence"], 1);
        assert_eq!(estate_rate["failed"]["authorisation"], 1);

        // On Heute, as an operator reads it.
        let (status, heute) = read(&page, "today", OPERATOR).await;
        assert_eq!(status, 200);
        let fleet = &heute["csmsd"]["view"];
        assert_eq!(fleet["today"]["estate"]["billed"], received);
        assert_eq!(fleet["today"]["estate"]["attempted"], 3);
        let causes: Vec<_> = fleet["today"]["estate"]["failed"]
            .as_array()
            .unwrap()
            .iter()
            .map(|failed| (text(&failed["cause"], "de"), failed["count"].clone()))
            .collect();
        assert!(causes.contains(&("Nachweis", json!(1))), "{causes:?}");
        assert!(causes.contains(&("Autorisierung", json!(1))), "{causes:?}");
        // The tampered session comes with its reason and paragraph.
        let refusal = &fleet["refused"]["items"][0];
        assert_eq!(refusal["position"], csmsd_view["refused"]["items"][0]["position"]);
        assert!(text(&refusal["why"]["headline"], "de").contains("Eine Signatur passt nicht"));
        assert_eq!(refusal["why"]["cite"], "[MessEG §33]");
        investigate(&page, refusal).await;
        let sent = &heute["publication"]["view"];
        assert_eq!(sent["accepted_at"], "2026-11-25T09:10:33Z");
        assert_eq!(sent["last_attempt"], "2026-11-25T09:10:31Z");
        assert_eq!((&sent["static_attempts"], &sent["missed_deadlines"]), (&json!(4), &json!(1)));
        // No card, no contract on the page.
        for absent in [GOOD_CARD, BLOCKED_CARD, "DE-MSP-C00000001", OPERATOR] {
            assert!(!heute.to_string().contains(absent), "{absent} is on Heute");
        }
        let (status, station_page) = read(&page, "stations/CP-1", READER).await;
        assert_eq!(status, 200, "{station_page}");
        assert_eq!(station_page["station"]["identity"], "CP-1");
        let (status, index) = read(&page, "stations", READER).await;
        assert_eq!(status, 200);
        assert_eq!(index["items"][0]["identity"], "CP-1", "{index}");
        let nothing = json!({"publicly_accessible": true, "fully_renewable": null, "show_price": false});
        only(&page, "stations", &[OPERATOR, FINANCE_WRITER], &nothing).await;
        agent_holds_are_read_and_settled_through_the_desk(&page).await;
        let confirmation = control_card(&page).await;
        let enrolment = enrol_card(&page).await;
        review_private_withdrawal(&page).await;
        the_quota_is_read_by_staff_and_filed_by_two_roles(&page).await;
        a_feed_back_month_is_netted_from_the_desk(&page).await;
        edit_publication_settings(&page, estate.csmsd).await;
        an_assistant_reads_sessions_faults_and_disputes(&page).await;
        serving.abort();

        // A billd that does not answer, here a port nothing listens on, is named, and the rest
        // still renders.
        let nobody = free_port();
        let mut blind: deskd::Estate = estate::from_str(&estate.text.replace(
            &format!("http://{}", estate.billd),
            &format!("http://{nobody}"),
        ))
        .unwrap();
        blind.services.empd = format!("http://{nobody}");
        blind.services.roamd = format!("http://{nobody}");
        let blind = deskd::run(deskd::Options {
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            estate: blind,
            env: env(),
            shutdown: Shutdown::new(),
            identity: Identity::new("deskd", "test"),
            // A page's "today" is the clock it was given, not the host's.
            clock: std::sync::Arc::new(|| time::macros::datetime!(2026-06-01 08:00 UTC)),
            witness: estate.dir.join("witness-blind"),
        })
        .await
        .expect("a second deskd starts");
        let blind_page = format!("http://{}/", blind.http);
        let (_, heute) = read(&blind_page, "today", OPERATOR).await;
        assert_eq!(heute["billd"]["state"], "down", "{heute}");
        assert!(heute["billd"]["since"].is_string());
        assert_eq!(heute["csmsd"]["state"], "up");
        assert_eq!(heute["now"], "2026-06-01T08:00:00Z", "today is its clock's");
        // A confirmation that got no answer may have taken effect.
        for (path, body) in [("cards/confirm", &confirmation), ("contracts/confirm", &enrolment)] {
            let (status, unknown) = send(&blind_page, path, OPERATOR, body).await;
            assert_eq!((status, &unknown["code"]), (502, &json!("unconfirmed")), "{path}");
            assert_eq!(unknown["owner"], "empd");
        }
        // An owner that does not answer is named, never an empty answer.
        let (_, down) = mcp(&blind_page, Some(bearer(READER)), None, "tools/call", json!({"name":"disputes","arguments":{}})).await;
        assert_eq!(down["result"]["isError"], true, "{down}");
        assert!(down.to_string().contains("roamd is unavailable"), "{down}");
        blind.kill().await;
        station.shutdown(Duration::from_secs(1)).await;
        empd.kill().await;
        desk.kill().await;
        billd.kill().await;
        agentd.kill().await;
        csmsd.kill().await;
        roamd.kill().await;
    })
    .await
    .expect("the story ran in under thirty seconds");
}

/// A handover's row. What the account system said is text, a month shows what was reported
/// paid, and a refused one is sent again under the clerk's own credential.
#[tokio::test]
async fn a_refused_handover_carries_its_reason_and_is_sent_again() {
    use axum::extract::{Json, Path};
    use axum::http::{HeaderMap, StatusCode};

    const REFERENCE: &str = "month/PAYER-PRIVATE/2026-10/1";
    let owner = axum::Router::new()
        .route(
            "/v1/billd/handovers",
            axum::routing::get(async |headers: HeaderMap| {
                assert_eq!(asked_by(&headers), FINANCE);
                Json(json!({"items":[
                    {"reference":REFERENCE,"account":"PAYER-PRIVATE","kind":"month","period":"2026-10",
                     "state":"refused","status":422,"reason":"<script>alert(1)</script> unknown contract",
                     "at":"2026-11-01T06:00:00Z","settled":"12.50"},
                    {"reference":"holder/PAYER-PRIVATE/0011223344556677","account":"PAYER-PRIVATE","kind":"holder",
                     "period":null,"state":"accepted","status":200,"reason":null,
                     "at":"2026-11-01T05:59:00Z","settled":null}
                ],"next":7}))
            }),
        )
        .route(
            "/v1/billd/handovers/{reference}/resend",
            axum::routing::post(async |headers: HeaderMap, Path(reference): Path<String>| {
                assert_eq!(asked_by(&headers), FINANCE_WRITER);
                assert_eq!(reference, REFERENCE, "the reference is one encoded segment");
                StatusCode::ACCEPTED
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let estate = Estate::new();
    let mut config: deskd::Estate = estate.sections();
    config.services.billd = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, owner).await.unwrap() });
    let desk = deskd::run(deskd::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        estate: config,
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("deskd", "test"),
        clock: deskd::system_clock(),
        witness: estate.dir.join("witness"),
    })
    .await
    .unwrap();
    let page = format!("http://{}/", desk.http);

    let (code, list) = read(&page, "handovers", FINANCE).await;
    assert_eq!(code, 200, "{list}");
    let refused = &list["items"][0];
    assert_eq!(
        refused["reason"],
        "<script>alert(1)</script> unknown contract"
    );
    assert_eq!(
        (&refused["settled"], &refused["status"]),
        (&json!("12.50"), &json!(422))
    );
    assert_eq!(list["items"][1]["state"], "accepted");
    assert_eq!(list["next"], 7);
    let again = json!({"reference": REFERENCE});
    assert_eq!(
        send(&page, "handovers/resend", FINANCE, &again).await.0,
        403
    );
    assert_eq!(
        send(&page, "handovers/resend", FINANCE_WRITER, &again)
            .await
            .0,
        204
    );
    desk.kill().await;
    server.abort();
}

/// A document as `billd` answers it.
fn cancelled_invoice() -> Value {
    json!({
        "number": "R-2026-0001", "kind": "invoice", "partner": "NL*XYZ", "period": "2026-05",
        "issued_on": "2026-06-01", "due_on": null, "total": "119.00", "currency": "EUR",
        "submission": {"accepted": {}}, "cancels": null, "replaces": null,
        "cancelled_by": "R-2026-0002", "replaced_by": null, "proposed": false,
        "net": "100.00", "tax": "19.00", "sessions": 2, "notes": [],
        "page": "javascript:alert(1)", "collection": null, "cancellable": false,
        "proposal": null,
    })
}

// 070-invoice-cancel-and-zone/SR-485
/// The confirmation carries the preview's digest to `billd` under the clerk's
/// own credential; what changed since, and an answer about another invoice, are
/// never shown as done.
#[tokio::test]
async fn sr_485_a_cancellation_is_confirmed_as_it_was_previewed() {
    use axum::extract::Json;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{get, post};

    const STEPS: &str = "/v1/billd/invoices/R-2026-0001/cancellation";
    let sums = json!({"net": "-100.00", "tax": "-19.00", "total": "-119.00", "sessions": -2});
    let (current, stale) = ("ab".repeat(32), "cd".repeat(32));
    let review = current.clone();
    let preview = json!({
        "review": current, "number": "R-2026-0001", "partner": "NL*XYZ", "currency": "EUR",
        "reissue": false, "issued_on": "2026-06-20", "original": sums, "cancellation": sums,
        "invoice": null, "difference": sums, "changes": [], "changes_omitted": 0, "terms": [],
    });
    let owner = axum::Router::new()
        .route(
            "/v1/billd/invoices",
            get(async || Json(json!({"total": 1, "older": null, "items": [cancelled_invoice()]}))),
        )
        .route(
            "/v1/billd/invoices/R-2026-0001",
            get(async || Json(cancelled_invoice())),
        )
        .route(
            &format!("{STEPS}/preview"),
            post(async move |headers: HeaderMap, Json(body): Json<Value>| {
                assert_eq!(asked_by(&headers), FINANCE_WRITER);
                assert_eq!(body, json!({"reason": "wrong", "reissue": false}));
                Json(preview)
            }),
        )
        .route(
            &format!("{STEPS}/confirm"),
            post(async move |headers: HeaderMap, Json(body): Json<Value>| {
                assert_eq!(asked_by(&headers), FINANCE_WRITER);
                let done = |number| {
                    json!({"number": number, "cancellation": "R-2026-0002", "invoice": null})
                };
                if body["review"] != json!(review) {
                    let changed = json!({"code": "changed", "reason": "the records changed"});
                    (StatusCode::CONFLICT, Json(changed))
                } else if body["reason"] == "wrong" {
                    (StatusCode::OK, Json(done("R-2026-0001")))
                } else {
                    (StatusCode::OK, Json(done("R-2026-0009")))
                }
            }),
        )
        .route(
            &format!("{STEPS}/dismiss"),
            post(async |Json(body): Json<Value>| {
                assert_eq!(body, json!({"proposal": "ef".repeat(32)}));
                StatusCode::NO_CONTENT
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let estate = Estate::new();
    let mut config: deskd::Estate = estate.sections();
    config.services.billd = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, owner).await.unwrap() });
    let desk = deskd::run(deskd::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        estate: config,
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("deskd", "test"),
        clock: deskd::system_clock(),
        witness: estate.dir.join("witness"),
    })
    .await
    .unwrap();
    let page = format!("http://{}/", desk.http);

    let (code, list) = read(&page, "invoices", FINANCE).await;
    assert_eq!(code, 200, "{list}");
    assert_eq!(list["items"][0]["cancelled_by"], "R-2026-0002");
    let (code, view) = read(&page, "invoices/R-2026-0001", FINANCE).await;
    assert_eq!((code, &view["net"]), (200, &json!("100.00")));
    assert_eq!(
        view["page"],
        Value::Null,
        "only a page on the web is a link"
    );

    let mut asked = json!({"number": "R-2026-0001", "reason": "wrong", "reissue": false});
    let (code, shown) = send(&page, "invoices/preview", FINANCE_WRITER, &asked).await;
    assert_eq!((code, &shown["review"]), (200, &json!(current)), "{shown}");
    let confirm = async |body: &Value| send(&page, "invoices/confirm", FINANCE_WRITER, body).await;
    assert_eq!(confirm(&asked).await.0, 400, "without a preview");
    asked["review"] = json!(stale);
    let (code, refused) = confirm(&asked).await;
    assert_eq!((code, &refused["code"]), (409, &json!("conflict")));
    asked["review"] = json!(current);
    let (code, done) = confirm(&asked).await;
    assert_eq!((code, &done["cancellation"]), (200, &json!("R-2026-0002")));
    asked["reason"] = json!("another");
    let (_, unsure) = confirm(&asked).await;
    assert_eq!(unsure["code"], "unconfirmed", "{unsure}");

    let proposal = json!({"number": "R-2026-0001", "proposal": "ef".repeat(32)});
    let dismissed = send(&page, "invoices/dismiss", FINANCE_WRITER, &proposal).await;
    assert_eq!(dismissed.0, 204);
    desk.kill().await;
    server.abort();
}

// 064-the-estate-among-others/SR-450
/// A uid two partners hold, on Heute and on the roaming page: four characters
/// of it, both holders, the last tap — and `roamd` is asked for its page of
/// collisions by cursor.
#[tokio::test]
async fn sr_450_a_shared_card_shows_four_characters_and_both_holders() {
    use axum::extract::{Json, Query};

    let owner = axum::Router::new().route(
        "/v1/roamd/today",
        axum::routing::get(async |Query(asked): Query<BTreeMap<String, String>>| {
            let older = (!asked.contains_key("collisions")).then_some(4);
            Json(json!({
                "limit": 50, "partners": [], "refused_deliveries": 0,
                "consignments": { "total": 0, "items": [], "older": null },
                "collisions": { "total": 2, "older": older, "items": [{
                    "card": "ab".repeat(32), "last4": "AB12",
                    "holders": ["DE*EMT", "NL*XYZ"],
                    "since": "2026-12-01T08:00:00Z",
                    "last": { "outcome": "accepted", "party": "NL*XYZ",
                              "at": "2026-12-04T10:05:00Z" },
                }]},
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let estate = Estate::new();
    let mut config: deskd::Estate = estate.sections();
    config.services.roamd = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, owner).await.unwrap() });
    let desk = deskd::run(deskd::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        estate: config,
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("deskd", "test"),
        clock: deskd::system_clock(),
        witness: estate.dir.join("witness"),
    })
    .await
    .unwrap();
    let page = format!("http://{}/", desk.http);

    let (code, heute) = read(&page, "today", OPERATOR).await;
    assert_eq!(code, 200, "{heute}");
    let shared = &heute["roamd"]["view"]["collisions"];
    let card = &shared["items"][0];
    assert_eq!(card["last4"], "AB12");
    assert_eq!(card["holders"], json!(["DE*EMT", "NL*XYZ"]));
    assert_eq!(card["last"]["party"], "NL*XYZ");
    assert_eq!(
        shared["older"], 4,
        "the older collisions are one cursor away"
    );
    let (_, older) = read(&page, "today?collisions=4", OPERATOR).await;
    let older = &older["roamd"]["view"]["collisions"];
    assert_eq!(older["older"], Value::Null, "the cursor reached roamd");
    let (code, roaming) = read(&page, "roaming", OPERATOR).await;
    assert_eq!(code, 200, "{roaming}");
    assert_eq!(roaming["collisions"]["items"][0], *card);
    assert_eq!(roaming["collisions"]["total"], 2);
    desk.kill().await;
    server.abort();
}

/// The quota's file reaches the browser as `csmsd` made it, under a name, and
/// is fetched with the reader's own token.
#[tokio::test]
async fn the_quota_file_is_handed_through() {
    use axum::http::{HeaderMap, StatusCode};

    const CSV: &str = "\u{feff}Lfd. Nr.;Name\r\n1;Stadtwerke\r\n";
    let digest = "ab".repeat(32);
    let owner =
        axum::Router::new().route(
            "/v1/csmsd/quota/2026/{route}/{digest}/file",
            axum::routing::get(
                async |headers: HeaderMap,
                       axum::extract::Path((route, digest)): axum::extract::Path<(
                    String,
                    String,
                )>| {
                    assert_eq!(
                        (asked_by(&headers).as_str(), digest.as_str()),
                        (READER, "ab".repeat(32).as_str())
                    );
                    match route.as_str() {
                        "points" => Ok(CSV),
                        _ => Err(StatusCode::FORBIDDEN),
                    }
                },
            ),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let estate = Estate::new();
    let mut config: deskd::Estate = estate.sections();
    config.services.csmsd = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, owner).await.unwrap() });
    let desk = deskd::run(deskd::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        estate: config,
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("deskd", "test"),
        clock: deskd::system_clock(),
        witness: estate.dir.join("witness"),
    })
    .await
    .unwrap();
    let page = format!("http://{}/", desk.http);
    let file = reqwest::Client::new()
        .get(format!("{page}api/quota/2026/points/{digest}/file"))
        .header("cookie", cookie(&page, READER).await)
        .send()
        .await
        .unwrap();
    assert_eq!(file.status(), 200);
    assert_eq!(file.headers()["content-type"], "text/csv; charset=utf-8");
    assert_eq!(
        file.headers()["content-disposition"],
        "attachment; filename=\"thg-2026-ladepunkte.csv\""
    );
    assert_eq!(file.headers()["cache-control"], "no-store");
    assert_eq!(file.bytes().await.unwrap(), CSV.as_bytes());
    // The file that names people is refused to a reader, and nothing else is a
    // route.
    for (path, status) in [("vehicles", 403), ("..%2Fpoints", 404)] {
        let (code, _) = read(&page, &format!("quota/2026/{path}/{digest}/file"), READER).await;
        assert_eq!(code, status, "{path}");
    }
    desk.kill().await;
    server.abort();
}

/// Spec 072: the desk reads a site with the site's own token, shows it on Heute
/// while its control box is silent, and hands its evidence through.
#[tokio::test]
async fn sr_511_a_site_is_read_and_its_evidence_handed_through() {
    let mut estate = Estate::new();
    let controller = free_port();
    estate.text = estate
        .text
        .replace("http://127.0.0.1:9586", &format!("http://{controller}"))
        .replace("127.0.0.1:4712", "127.0.0.1:0")
        .replace("../target/dev-tls/sited", "sited");
    std::fs::create_dir_all(&estate.dir).unwrap();
    let sections: sited::daemon::Estate = estate.sections();
    let site = sections.site(None).unwrap();
    sited::identity::create(&site, &estate.dir).unwrap();
    let sited = sited::daemon::run(sited::daemon::Options {
        http: controller,
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: estate.dir.join("journals/sited"),
        dir: estate.dir.clone(),
        site,
        estate: sections,
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("sited", "test"),
        clock: emob_service::system_clock(),
    })
    .await
    .expect("sited starts");
    let desk = deskd::run(deskd::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        estate: estate.sections(),
        env: env(),
        shutdown: Shutdown::new(),
        identity: Identity::new("deskd", "test"),
        clock: deskd::system_clock(),
        witness: estate.dir.join("witness"),
    })
    .await
    .expect("deskd starts");
    let page = format!("http://{}/", desk.http);

    let (status, sites) = read(&page, "sites", READER).await;
    assert_eq!(status, 200, "{sites}");
    let view = &sites["sites"][0]["sited"]["view"];
    assert_eq!(view["state"], "init", "{sites}");
    assert_eq!(view["ceiling_kw"], "7.56");
    assert_eq!(view["points"][1]["identity"], "DEPOT-2");
    let (_, one) = read(&page, "sites/betriebshof", READER).await;
    assert_eq!(one["id"], "betriebshof");
    assert_eq!(read(&page, "sites/elsewhere", READER).await.0, 404);
    let (_, today) = read(&page, "today", READER).await;
    let there = &today["sites"][0]["sited"]["view"]["control_box"]["connected"];
    assert_eq!(there, false);

    let day = time::OffsetDateTime::now_utc().date();
    let (from, to) = (day.previous_day().unwrap(), day.next_day().unwrap());
    let file = format!("sites/betriebshof/evidence?from={from}&to={to}");
    let answer = reqwest::Client::new()
        .get(format!("{page}api/{file}"))
        .header("cookie", cookie(&page, READER).await)
        .send()
        .await
        .unwrap();
    assert_eq!(answer.status(), 200);
    let named = answer.headers()["content-disposition"].to_str().unwrap();
    assert!(named.contains("steuerung-betriebshof-"), "{named}");
    let text = answer.text().await.unwrap();
    assert!(text.contains("Steuerung gestartet"), "{text}");
    for period in [
        "from=2026-02-30&to=2026-03-01",
        "from=2020-01-01&to=2026-01-01",
        "from=now&to=now",
    ] {
        let path = format!("sites/betriebshof/evidence?{period}");
        let (status, said) = read(&page, &path, READER).await;
        assert!((400..500).contains(&status), "{period}: {status} {said}");
    }
    assert_eq!(get(&format!("{page}api/{file}"), None).await.0, 401);
    sited.kill().await;
}
