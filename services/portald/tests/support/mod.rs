//! The portal between a local identity provider and stand-ins for `empd` and
//! `billd`, with a browser that keeps one cookie and a clock the test moves.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::{Json, Router, routing::post};
use emob_service::idp::{self, Idp};
use emob_service::{Identity, Shutdown, estate};
use reqwest::Url;
use serde_json::{Value, json};

/// The portal's public origin: loopback, so the provider sends browsers back to it.
pub const ORIGIN: &str = "http://localhost:9589";
pub const START: i64 = 1_800_000_000;
pub const COOKIE: &str = "__Host-emob_customer";

/// What `empd` and `billd` saw and answer.
#[derive(Default)]
pub struct Owner {
    pub granted: AtomicBool,
    /// Every bearer presented, in order.
    pub bearers: Mutex<Vec<String>>,
    /// Every invitation code redeemed.
    pub codes: Mutex<Vec<String>>,
    /// `empd` refuses the token.
    pub refuses: AtomicBool,
    /// `billd` holds charges for the agreement.
    pub charged: AtomicBool,
    /// `billd` does not answer.
    pub unavailable: AtomicBool,
}

pub const RECEIPT: &str = "https://receipts.example/r/AAAAAAAAAAAAAAAAAAAAAA";

fn bearer(owner: &Owner, headers: &HeaderMap) -> Result<(), StatusCode> {
    assert!(!headers.contains_key(header::COOKIE));
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    owner.bearers.lock().unwrap().push(token.to_owned());
    if owner.refuses.load(Ordering::SeqCst) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(())
}

async fn me(State(o): State<Arc<Owner>>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    bearer(&o, &headers)?;
    Ok(Json(if o.granted.load(Ordering::SeqCst) {
        json!({"subject":"h","accounts":["PAYER"],"agreements":[{"agreement":"agreement","emaid":"DE-MSP-123","point":"CP-1","plan":"<basic>","reference":"a".repeat(64)}]})
    } else {
        json!({"subject":"h","accounts":[],"agreements":[]})
    }))
}

async fn history(
    State(o): State<Arc<Owner>>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    bearer(&o, &headers)?;
    if o.unavailable.load(Ordering::SeqCst) {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    if !o.charged.load(Ordering::SeqCst) {
        return Ok(Json(json!({"receipts":[],"next_page":null})));
    }
    // Two at emob's points, one link of them elsewhere; one at a partner's, with its signed values.
    let mut receipts = [RECEIPT, "https://foreign.example/r/AAAAAAAAAAAAAAAAAAAAAA"]
        .map(|r| json!({"agreement":"agreement","source":"CDR","receipt":r,"ended_at":"2026-10-12T10:05:00Z","point":"CP-1","kwh":"4.21"}))
        .to_vec();
    receipts.push(json!({"agreement":"agreement","source":"BACK","ended_at":"2026-10-13T18:00:00Z","point":"CP-1","kwh":"6.5","earned":"1.95"}));
    receipts.push(json!({"agreement":"agreement","source":"DE*PRT/PRT-1","ended_at":"2026-10-14T18:00:00Z","point":"DE*PRT*E1","kwh":"10","cpo":"DE*PRT","signed_values":[{"nature":"End","signed_data":"OCMF|{\"RD\":[]}|<sig>"}]}));
    Ok(Json(json!({"receipts":receipts,"next_page":null})))
}

async fn redeem(
    State(o): State<Arc<Owner>>,
    headers: HeaderMap,
    Json(input): Json<Value>,
) -> Result<StatusCode, StatusCode> {
    bearer(&o, &headers)?;
    let code = input["code"].as_str().unwrap().to_owned();
    if code != "GOOD-CODE" {
        return Err(StatusCode::NOT_FOUND);
    }
    o.codes.lock().unwrap().push(code);
    o.granted.store(true, Ordering::SeqCst);
    Ok(StatusCode::NO_CONTENT)
}

/// One answer of the portal, read whole.
pub struct Seen {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: String,
}

impl Seen {
    pub fn location(&self) -> &str {
        self.headers[header::LOCATION].to_str().unwrap()
    }

    pub fn cookies(&self) -> Vec<&str> {
        self.headers
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect()
    }
}

/// A browser: the one cookie it holds.
#[derive(Default, Clone)]
pub struct Browser {
    pub cookie: Option<String>,
}

pub struct Fixture {
    pub idp: Idp,
    pub owner: Arc<Owner>,
    pub portal: portald::Running,
    /// Where the portal listens.
    pub base: String,
    pub clock: Arc<AtomicI64>,
    pub client: reqwest::Client,
    /// Everything the portal answered: status, headers and body.
    pub transcript: Mutex<String>,
    owner_task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    pub async fn new() -> Self {
        Self::with(|_| {}).await
    }

    /// A portal whose provider is prepared by `prepare` before the portal starts.
    pub async fn with(prepare: impl FnOnce(&Idp)) -> Self {
        let clock = Arc::new(AtomicI64::new(START));
        let now = clock.clone();
        let time: emob_service::Clock = Arc::new(move || {
            time::OffsetDateTime::from_unix_timestamp(now.load(Ordering::SeqCst)).unwrap()
        });
        let idp = idp::start(idp::Options {
            people: vec![idp::Person::new("mika", "Mika", &[])],
            ..idp::Options::local(time.clone())
        })
        .await
        .unwrap();
        prepare(&idp);
        let owner = Arc::new(Owner::default());
        let routes = Router::new()
            .route("/v1/empd/customer/me", post(me))
            .route("/v1/empd/customer/invitations/redeem", post(redeem))
            .route("/v1/billd/customer/history", post(history))
            .with_state(owner.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let owner_task = tokio::spawn(async move {
            axum::serve(listener, routes).await.unwrap();
        });
        let portal = Self::portal(&idp.section(), idp.client_secret(), &url, time).await;
        let base = format!("http://{}", portal.http);
        idp.behave(|b| b.backchannel = Some(format!("{base}/customer/backchannel-logout")));
        Self {
            idp,
            owner,
            portal,
            base,
            clock,
            client: reqwest::Client::builder()
                .default_headers(
                    [(header::ACCEPT_LANGUAGE, "en".parse().unwrap())]
                        .into_iter()
                        .collect(),
                )
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap(),
            transcript: Mutex::default(),
            owner_task,
        }
    }

    /// A portal for the `[portal.sign_in]` section given, beside owners at `owners`.
    pub async fn portal(
        section: &str,
        secret: &str,
        owners: &str,
        clock: emob_service::Clock,
    ) -> portald::Running {
        let config = format!(
            r#"[services]
empd = "{owners}"
billd = "{owners}"
roamd = "{owners}"
csmsd = "{owners}"
webhook_secret_env = "UNUSED_WEBHOOK"
service_token_env = "UNUSED_SERVICE"
[receipts]
public_url = "https://receipts.example"
[portal]
public_url = "{ORIGIN}"
imprint_url = "https://operator.example/impressum"
{section}"#
        );
        let secret = secret.to_owned();
        portald::run_with_clock(
            portald::Options {
                http: "127.0.0.1:0".parse().unwrap(),
                ops: "127.0.0.1:0".parse().unwrap(),
                estate: estate::from_str(&config).unwrap(),
                env: Arc::new(move |name| (name == idp::SECRET_ENV).then(|| secret.clone())),
                identity: Identity::new("portald", "test"),
                shutdown: Shutdown::new(),
            },
            clock,
        )
        .await
        .unwrap()
    }

    pub fn advance(&self, seconds: i64) {
        self.clock.fetch_add(seconds, Ordering::SeqCst);
    }

    async fn seen(&self, request: reqwest::RequestBuilder, browser: &mut Browser) -> Seen {
        let request = match &browser.cookie {
            Some(id) => request.header(header::COOKIE, format!("{COOKIE}={id}")),
            None => request,
        };
        let response = request.send().await.unwrap();
        let (status, headers) = (response.status(), response.headers().clone());
        let body = response.text().await.unwrap();
        for cookie in headers.get_all(header::SET_COOKIE) {
            let cookie = cookie.to_str().unwrap();
            let value = cookie
                .strip_prefix(&format!("{COOKIE}="))
                .expect("the one cookie")
                .split(';')
                .next()
                .unwrap();
            browser.cookie = (!cookie.contains("Max-Age=0")).then(|| value.to_owned());
        }
        self.transcript
            .lock()
            .unwrap()
            .push_str(&format!("{status}\n{headers:?}\n{body}\n"));
        Seen {
            status,
            headers,
            body,
        }
    }

    /// GET a path of the portal as `browser`.
    pub async fn get(&self, path: &str, browser: &mut Browser) -> Seen {
        self.seen(self.client.get(format!("{}{path}", self.base)), browser)
            .await
    }

    /// POST a form to the portal as `browser`, from `origin`.
    pub async fn post(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        origin: &str,
        browser: &mut Browser,
    ) -> Seen {
        let request = self
            .client
            .post(format!("{}{path}", self.base))
            .header(header::ORIGIN, origin)
            .form(fields);
        self.seen(request, browser).await
    }

    /// Start a sign-in: the provider's address the portal sends the browser to.
    pub async fn begin(&self, path: &str, browser: &mut Browser) -> Url {
        let seen = self.get(path, browser).await;
        assert_eq!(seen.status, StatusCode::SEE_OTHER, "{}", seen.body);
        Url::parse(seen.location()).unwrap()
    }

    /// Answer the provider's page as `sub` (or cancel): the callback's path and query.
    pub async fn approve(&self, authorize: &Url, sub: Option<&str>) -> String {
        let mut form: Vec<(String, String)> = authorize.query_pairs().into_owned().collect();
        form.push(match sub {
            Some(sub) => ("sub".into(), sub.into()),
            None => ("cancel".into(), "1".into()),
        });
        let mut target = authorize.clone();
        target.set_query(None);
        let answer = self.client.post(target).form(&form).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::SEE_OTHER);
        let back = answer.headers()[header::LOCATION].to_str().unwrap();
        back.strip_prefix(ORIGIN)
            .expect("back to the portal")
            .to_owned()
    }

    /// Sign `sub` in: the callback's answer.
    pub async fn sign_in(&self, sub: &str, browser: &mut Browser) -> Seen {
        let authorize = self
            .begin(
                "/customer/signin?return=%2Fcustomer%2F%3Flang%3Den",
                browser,
            )
            .await;
        let callback = self.approve(&authorize, Some(sub)).await;
        self.get(&callback, browser).await
    }

    pub async fn overview(&self, browser: &mut Browser) -> Seen {
        self.get("/customer/?lang=en", browser).await
    }

    pub async fn stop(self) {
        self.portal.kill().await;
        self.owner_task.abort();
        let _ = self.owner_task.await;
    }
}
