//! The gates every daemon puts before its read models and `csmsd` before its
//! agents, against a provider on loopback: who gets in, and as whom.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::routing::get;
use emob_service::authority::{Agents, OperatorAccess, Operators, Token};
use emob_service::idp::{self, Idp, Options};
use emob_service::{Actor, serve};
use serde_json::{Value, json};
use tower_service::Service as _;

const START: i64 = 1_800_000_000;

/// A provider and the gates on one clock a test moves.
struct Fixture {
    idp: Idp,
    seconds: Arc<AtomicI64>,
    clock: emob_service::Clock,
}

impl Fixture {
    async fn new() -> Self {
        let seconds = Arc::new(AtomicI64::new(START));
        let read = Arc::clone(&seconds);
        let clock: emob_service::Clock = Arc::new(move || {
            time::OffsetDateTime::from_unix_timestamp(read.load(Ordering::SeqCst)).unwrap()
        });
        let idp = idp::start(Options {
            agents: vec!["support".into(), "unlisted".into()],
            ..Options::local(Arc::clone(&clock))
        })
        .await
        .unwrap();
        Self {
            idp,
            seconds,
            clock,
        }
    }

    fn operators(&self) -> Operators {
        Operators::of(Some(&self.idp.staff()), Arc::clone(&self.clock)).unwrap()
    }

    fn agents(&self) -> Agents {
        Agents::of(
            Some(&self.idp.staff()),
            [("support".to_owned(), Actor::agent("support").unwrap())],
            Arc::clone(&self.clock),
        )
        .unwrap()
    }

    fn claims(&self, change: impl FnOnce(&mut Value)) -> Value {
        let mut claims = json!({
            "iss": self.idp.issuer, "sub": "ada", "aud": idp::STAFF_AUDIENCE,
            "client_id": idp::DESK, "roles": ["emob-write"],
            "iat": START, "exp": START + 300,
        });
        change(&mut claims);
        claims
    }
}

/// A route that says who came in, and what they may do.
fn route() -> Router {
    Router::new().route(
        "/v1/testd",
        get(
            |axum::Extension(actor): axum::Extension<Actor>,
             access: Option<axum::Extension<OperatorAccess>>| async move {
                format!("{actor} {}", access.is_some_and(|a| a.can_write()))
            },
        ),
    )
}

async fn call(router: &mut Router, token: Option<&str>) -> (StatusCode, String, String) {
    let mut request = Request::builder().uri("/v1/testd");
    if let Some(token) = token {
        request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let answer = router
        .call(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = answer.status();
    let challenge = answer
        .headers()
        .get(header::WWW_AUTHENTICATE)
        .map(|value| value.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = axum::body::to_bytes(answer.into_body(), 1024)
        .await
        .unwrap();
    (status, challenge, String::from_utf8(body.to_vec()).unwrap())
}

// 066-staff-and-agents-sign-in/FR-003, FR-004
#[tokio::test]
async fn a_person_is_their_digest_and_may_what_their_role_says() {
    let f = Fixture::new().await;
    let mut read = serve::operator_only(route(), f.operators());
    let mut write = serve::operator_write(route(), f.operators());
    let ada = f.idp.staff_token("ada", &["write"]);
    let ben = f.idp.staff_token("ben", &["read"]);

    let (status, _, body) = call(&mut write, Some(&ada)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, format!("{} true", f.idp.operator("ada")));
    assert!(!body.contains("ada"), "a journal holds no provider id");

    assert_eq!(call(&mut read, Some(&ben)).await.0, StatusCode::OK);
    assert_eq!(call(&mut write, Some(&ben)).await.0, StatusCode::FORBIDDEN);

    let (status, challenge, body) = call(&mut read, None).await;
    assert_eq!(
        (status, challenge.as_str(), body.as_str()),
        (StatusCode::UNAUTHORIZED, "Bearer", "")
    );
    let mut nobody = serve::operator_only(route(), Operators::default());
    assert_eq!(
        call(&mut nobody, Some(&ada)).await.0,
        StatusCode::UNAUTHORIZED,
        "an estate without [staff] answers nobody, not everybody"
    );
}

// 066-staff-and-agents-sign-in/SR-472, SR-473
#[tokio::test]
async fn sr_472_a_token_for_another_use_opens_no_staff_route() {
    let f = Fixture::new().await;
    let mut gate = serve::operator_only(route(), f.operators());
    let good = f.idp.sign("at+jwt", &f.claims(|_| {}));
    assert_eq!(call(&mut gate, Some(&good)).await.0, StatusCode::OK);

    let sign = |change: fn(&mut Value)| f.idp.sign("at+jwt", &f.claims(change));
    for (name, token) in [
        ("a customer's", f.idp.access_token("ada")),
        ("an agent's", f.idp.agent_token("support")),
        ("an ID token", f.idp.sign("JWT", &f.claims(|_| {}))),
        ("a forged one", f.idp.forge("at+jwt", &f.claims(|_| {}))),
        ("an expired one", sign(|c| c["exp"] = json!(START - 61))),
        ("one without expiry", sign(|c| c["exp"] = Value::Null)),
        (
            "another issuer's",
            sign(|c| c["iss"] = json!("https://id.example")),
        ),
        ("a stale shared secret", "operator-token".to_owned()),
    ] {
        let (status, challenge, body) = call(&mut gate, Some(&token)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{name}");
        assert_eq!(challenge, "Bearer error=\"invalid_token\"", "{name}");
        assert!(body.is_empty(), "{name}: {body}");
    }
    for (name, token) in [
        ("no roles", sign(|c| c["roles"] = Value::Null)),
        (
            "a role nobody listed",
            sign(|c| c["roles"] = json!(["admin"])),
        ),
    ] {
        assert_eq!(
            call(&mut gate, Some(&token)).await.0,
            StatusCode::FORBIDDEN,
            "{name}: there is no default role"
        );
    }
}

#[tokio::test]
async fn roles_are_read_from_the_claim_the_estate_names() {
    let f = Fixture::new().await;
    let mut staff = f.idp.staff();
    staff.roles_claim = "realm_access.roles".into();
    let mut gate = serve::operator_write(
        route(),
        Operators::of(Some(&staff), Arc::clone(&f.clock)).unwrap(),
    );
    let nested = f.idp.sign(
        "at+jwt",
        &f.claims(|c| {
            c["roles"] = Value::Null;
            c["realm_access"] = json!({ "roles": ["offline_access", "emob-write"] });
        }),
    );
    assert_eq!(call(&mut gate, Some(&nested)).await.0, StatusCode::OK);
    let flat = f.idp.sign(
        "at+jwt",
        &f.claims(|c| c["realm_access.roles"] = json!("emob-write")),
    );
    assert_eq!(call(&mut gate, Some(&flat)).await.0, StatusCode::OK);
}

// 066-staff-and-agents-sign-in/SR-474, 064-the-estate-among-others/SR-457
#[tokio::test]
async fn sr_474_an_agents_expired_token_is_refused() {
    let f = Fixture::new().await;
    let mut gate = serve::agent_only(route(), f.agents());
    let token = f.idp.agent_token("support");

    let (status, _, body) = call(&mut gate, Some(&token)).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "agent:support false")
    );

    // Five minutes and the minute of skew allowed between two clocks.
    f.seconds.store(START + 361, Ordering::SeqCst);
    let (status, challenge, _) = call(&mut gate, Some(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(challenge.contains("invalid_token"), "{challenge}");

    let fresh = f.idp.agent_token("support");
    assert_eq!(call(&mut gate, Some(&fresh)).await.0, StatusCode::OK);
}

// 066-staff-and-agents-sign-in/FR-005
#[tokio::test]
async fn an_agents_route_takes_a_listed_client_and_no_person() {
    let f = Fixture::new().await;
    let mut gate = serve::agent_only(route(), f.agents());
    let person = f.idp.staff_token("ada", &["write"]);
    assert_eq!(
        call(&mut gate, Some(&person)).await.0,
        StatusCode::UNAUTHORIZED
    );
    let unlisted = f.idp.agent_token("unlisted");
    assert_eq!(
        call(&mut gate, Some(&unlisted)).await.0,
        StatusCode::FORBIDDEN
    );

    let mut staff = f.idp.staff();
    staff.agent_audience = None;
    let listed = || [("support".to_owned(), Actor::agent("support").unwrap())];
    for staff in [Some(&staff), None] {
        assert!(Agents::of(staff, listed(), Arc::clone(&f.clock)).is_err());
    }
    let mut unconfigured = serve::agent_only(route(), Agents::default());
    let token = f.idp.agent_token("support");
    assert_eq!(
        call(&mut unconfigured, Some(&token)).await.0,
        StatusCode::UNAUTHORIZED
    );
}

// 066-staff-and-agents-sign-in/FR-007
#[tokio::test]
async fn a_provider_that_is_away_is_503_and_not_a_refusal() {
    let f = Fixture::new().await;
    let token = f.idp.staff_token("ada", &["read"]);
    let mut gate = serve::operator_only(route(), f.operators());
    drop(f.idp);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    let (status, _, _) = call(&mut gate, Some(&token)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

// 066-staff-and-agents-sign-in/FR-009
#[tokio::test]
async fn a_journal_head_is_read_by_the_witness_and_by_staff() {
    let f = Fixture::new().await;
    let head = Router::new().route("/v1/testd", get(|| async { "head" }));
    let mut gate = serve::head_only(head, Token::new("service"), f.operators());
    let staff = f.idp.staff_token("ada", &["read"]);
    assert_eq!(call(&mut gate, Some("service")).await.0, StatusCode::OK);
    assert_eq!(call(&mut gate, Some(&staff)).await.0, StatusCode::OK);
    assert_eq!(
        call(&mut gate, Some("guess")).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(call(&mut gate, None).await.0, StatusCode::UNAUTHORIZED);
}
