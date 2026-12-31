//! People sign in at the operator's provider, and what they do is theirs.
//!
//! `deskd` runs from the demo estate beside an owner that records whose access token each
//! request carried.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use base64::Engine as _;
use emob_service::idp::{self, Idp, Person};
use emob_service::{Identity, Shutdown, estate};
use reqwest::{Client, Response, redirect};
use serde_json::{Value, json};

const DEMO: &str = include_str!("../../../deploy/estate.example.toml");

struct Fixture {
    idp: Idp,
    desk: deskd::Running,
    page: String,
    /// Whose token each request to the owner carried, by `sub`.
    asked: Arc<Mutex<Vec<String>>>,
    browser: Client,
}

/// Whose access token a request carries.
fn sub(headers: &HeaderMap) -> String {
    let token = headers["authorization"].to_str().unwrap();
    let claims = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(token.split('.').nth(1).unwrap())
        .unwrap();
    let claims: Value = serde_json::from_slice(&claims).unwrap();
    claims["sub"].as_str().unwrap().to_owned()
}

impl Fixture {
    async fn new() -> Self {
        let idp = idp::start(idp::Options {
            people: vec![
                Person::new("ada", "Ada", &["read", "write"]),
                Person::new("ben", "Ben", &["read", "write"]),
                Person::new("eve", "Eve", &[]),
            ],
            ..idp::Options::local(emob_service::system_clock())
        })
        .await
        .unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let owner = axum::Router::new().fallback(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen);
            async move {
                // The witness asks for journal heads with the service's credential.
                if headers["authorization"] != "Bearer service-token" {
                    seen.lock().unwrap().push(sub(&headers));
                }
                StatusCode::NOT_FOUND
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, owner).await.unwrap() });
        let mut text = idp.in_estate(DEMO);
        for port in [9001, 9583, 9584, 9585] {
            text = text.replace(&format!("127.0.0.1:{port}"), &addr.to_string());
        }
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let desk = deskd::run(deskd::Options {
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            estate: estate::from_str(&text).unwrap(),
            env: Arc::new(|name| {
                match name {
                    "EMOB_SERVICE_TOKEN" => Some("service-token"),
                    "SITED_BETRIEBSHOF_TOKEN" => Some("the-betriebshof-token"),
                    "EMOB_DESK_CLIENT_SECRET" => Some("local-idp-secret"),
                    _ => None,
                }
                .map(str::to_owned)
            }),
            shutdown: Shutdown::new(),
            identity: Identity::new("deskd", "test"),
            // The page's day is not the day a sign-in is judged by.
            clock: Arc::new(|| time::macros::datetime!(2020-01-01 08:00 UTC)),
            witness: std::env::temp_dir().join(format!(
                "emob-desk-sign-in-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            )),
        })
        .await
        .unwrap();
        let page = format!("http://{}", desk.http);
        idp.behave(|b| b.desk_backchannel = Some(format!("{page}/backchannel-logout")));
        let browser = Client::builder()
            .no_proxy()
            .redirect(redirect::Policy::none())
            .build()
            .unwrap();
        Self {
            idp,
            desk,
            page,
            asked,
            browser,
        }
    }

    async fn enter(&self, who: &str) -> String {
        let start = format!("{}/signin?to=/", self.page);
        self.idp.enter(&start, who).await.unwrap()
    }

    async fn get(&self, path: &str, cookie: &str) -> Response {
        self.browser
            .get(format!("{}{path}", self.page))
            .header("cookie", cookie)
            .send()
            .await
            .unwrap()
    }

    async fn post(&self, path: &str, cookie: &str, origin: &str) -> Response {
        self.browser
            .post(format!("{}{path}", self.page))
            .header("cookie", cookie)
            .header("origin", origin)
            .json(&json!({"kind": "account", "reference": "PAYER-PRIVATE"}))
            .send()
            .await
            .unwrap()
    }

    /// The status of the session, and the code when it is refused.
    async fn session(&self, cookie: &str) -> (u16, Value) {
        let answer = self.get("/api/session", cookie).await;
        assert_eq!(answer.headers()["cache-control"], "no-store");
        let status = answer.status().as_u16();
        let body: Value = answer.json().await.unwrap();
        (status, body["code"].clone())
    }
}

fn location(answer: &Response) -> &str {
    answer.headers()["location"].to_str().unwrap()
}

/// Two people at two browsers are two people to the owner of a fact.
#[tokio::test]
async fn each_person_acts_under_their_own_token() {
    let f = Fixture::new().await;
    let (ada, ben) = (f.enter("ada").await, f.enter("ben").await);
    assert_ne!(ada, ben);
    for (who, cookie) in [("ada", &ada), ("ben", &ben), ("ada", &ada)] {
        f.asked.lock().unwrap().clear();
        let answer = f.post("/api/customer-access/invite", cookie, &f.page).await;
        assert_eq!(answer.status(), 404, "the owner knows no such account");
        assert_eq!(*f.asked.lock().unwrap(), [who]);
    }
    // Each sees the other by name, from the digest a record holds.
    let session: Value = f.get("/api/session", &ben).await.json().await.unwrap();
    assert_eq!(session["name"], "Ben");
    let people: BTreeMap<String, String> =
        serde_json::from_value(session["people"].clone()).unwrap();
    for (who, name) in [("ada", "Ada"), ("ben", "Ben")] {
        assert_eq!(
            people[&emob_service::oidc::subject(&f.idp.issuer, who)],
            name
        );
    }
    f.desk.kill().await;
}

#[tokio::test]
async fn a_browser_comes_back_to_the_address_it_asked_for() {
    let f = Fixture::new().await;
    let asked = f.get("/station/CP-1?tab=x", "").await;
    assert_eq!(asked.status(), 303);
    assert_eq!(location(&asked), "/signin?to=%2Fstation%2FCP-1%3Ftab%3Dx");
    // Never to another site, however the address is written.
    for elsewhere in ["https://evil.example/", "//evil.example", "/\\evil.example"] {
        let cookie = f.enter("ada").await;
        let mut start = reqwest::Url::parse(&format!("{}/signin", f.page)).unwrap();
        start.query_pairs_mut().append_pair("to", elsewhere);
        let path = start.query().unwrap();
        let back = f.get(&format!("/signin?{path}"), &cookie).await;
        assert_eq!(location(&back), "/", "{elsewhere}");
    }
    // The cookie is the browser's alone.
    let answer = f.get("/signin?to=/", "").await;
    let set = answer.headers()["set-cookie"].to_str().unwrap();
    for rule in [
        "__Host-emob_desk=",
        "HttpOnly",
        "Secure",
        "SameSite=Lax",
        "Path=/",
    ] {
        assert!(set.contains(rule), "{rule}: {set}");
    }
    f.desk.kill().await;
}

#[tokio::test]
async fn somebody_without_a_role_reads_nothing_and_can_leave() {
    let f = Fixture::new().await;
    let eve = f.enter("eve").await;
    assert_eq!(f.session(&eve).await, (403, json!("no_role")));
    assert!(f.asked.lock().unwrap().is_empty());
    assert_eq!(f.post("/signout", &eve, &f.page).await.status(), 200);
    assert_eq!(f.session(&eve).await, (401, json!("signed_out")));
    f.desk.kill().await;
}

#[tokio::test]
async fn signing_out_ends_the_session_here_and_at_the_provider() {
    let f = Fixture::new().await;
    let ada = f.enter("ada").await;
    let cross = f.post("/signout", &ada, "https://evil.example").await;
    assert_eq!(cross.status(), 403);
    assert_eq!(
        f.session(&ada).await.0,
        200,
        "another site signs nobody out"
    );
    let out = f.post("/signout", &ada, &f.page).await;
    assert_eq!(out.status(), 200);
    let set = out.headers()["set-cookie"].to_str().unwrap().to_owned();
    assert!(set.contains("Max-Age=0"), "{set}");
    let to: Value = out.json().await.unwrap();
    let to = to["to"].as_str().unwrap();
    assert!(to.starts_with(&format!("{}/logout?", f.idp.issuer)), "{to}");
    assert_eq!(f.session(&ada).await.0, 401, "the cookie names nothing now");
    // The provider sends the browser back to a page anybody may see.
    let back = f.browser.get(to).send().await.unwrap();
    assert_eq!(location(&back), format!("{}/signed-out", f.page));
    assert_eq!(f.get("/signed-out", "").await.status(), 200);
    f.desk.kill().await;
}

#[tokio::test]
async fn the_provider_ends_a_session() {
    let f = Fixture::new().await;
    let (ada, ben) = (f.enter("ada").await, f.enter("ben").await);
    let sid = f.idp.sid("ada").unwrap();
    assert_eq!(f.idp.sign_out(&sid).await.unwrap(), StatusCode::OK);
    assert_eq!(f.session(&ada).await, (401, json!("signed_out")));
    assert_eq!(f.session(&ben).await.0, 200);
    f.desk.kill().await;
}

#[tokio::test]
async fn an_expired_token_that_nothing_renews_is_signed_out() {
    let f = Fixture::new().await;
    f.idp.behave(|b| {
        b.access_seconds = 1;
        b.refuses_refresh = true;
    });
    let ada = f.enter("ada").await;
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    assert_eq!(f.session(&ada).await, (401, json!("signed_out")));
    f.desk.kill().await;
}

// 066-staff-and-agents-sign-in/SR-477
#[tokio::test]
async fn sr_477_no_token_reaches_the_browser() {
    let f = Fixture::new().await;
    let ada = f.enter("ada").await;
    for path in [
        "/",
        "/api/session",
        "/api/today",
        "/api/nowhere",
        "/signin?to=/",
    ] {
        let answer = f.get(path, &ada).await;
        let head = format!("{:?}", answer.headers());
        let body = answer.text().await.unwrap();
        // Every JWT starts with `{"` in base64url.
        assert!(
            !head.contains("eyJ") && !body.contains("eyJ"),
            "{path}: {head}"
        );
    }
    f.desk.kill().await;
}

/// An assistant finds the provider from the refusal, and the browser's cookie opens nothing
/// there.
#[tokio::test]
async fn an_assistant_learns_where_its_person_signs_in() {
    let f = Fixture::new().await;
    let ada = f.enter("ada").await;
    let refused = f.post("/mcp", &ada, &f.page).await;
    assert_eq!(refused.status(), 401, "a cookie is no bearer");
    let challenge = refused.headers()["www-authenticate"].to_str().unwrap();
    let metadata = challenge
        .strip_prefix("Bearer resource_metadata=\"")
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_else(|| panic!("{challenge}"));
    let resource: Value = f
        .browser
        .get(metadata)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(resource["resource"], format!("{}/mcp", f.page));
    assert_eq!(resource["authorization_servers"], json!([f.idp.issuer]));
    f.desk.kill().await;
}
