//! The identity provider of the demo and the tests.
//!
//! An `OpenID` Connect provider with discovery, keys, a sign-in page, the token endpoint
//! (JWT access tokens with `aud` and `sid`, refresh, client credentials), logout and
//! Back-Channel Logout. It knows three kinds of client: the customer portal, the
//! operator's desk and the agents. Its keys are made at start; it binds nothing but
//! loopback.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};

use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::jwk::Jwk;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::Clock;
use crate::ui::escape;

/// The variable an estate written by [`Idp::section`] names for the portal's secret.
pub const SECRET_ENV: &str = "EMOB_PORTAL_CLIENT_SECRET";
/// The variable an estate written by [`Idp::staff_section`] names for the desk's secret.
pub const DESK_SECRET_ENV: &str = "EMOB_DESK_CLIENT_SECRET";
/// The portal's client id.
pub const PORTAL: &str = "emob-portal";
/// The desk's client id.
pub const DESK: &str = "emob-desk";
/// Whom a customer's access token is for.
pub const CUSTOMER_AUDIENCE: &str = "https://emob.example/customer";
/// Whom a staff access token is for.
pub const STAFF_AUDIENCE: &str = "https://emob.example/staff";
/// Whom an agent's access token is for.
pub const AGENT_AUDIENCE: &str = "https://emob.example/agents";
/// The member of `events` that makes a token a logout token [OIDC BCL 1.0 §2.4].
const LOGOUT_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

/// Somebody on the sign-in page.
#[derive(Debug, Clone)]
pub struct Person {
    /// The provider's id for them.
    pub sub: String,
    /// What they are called.
    pub name: String,
    /// Their roles, by the short names of `[staff.roles]`: `read`, `write`,
    /// `finance`, `privacy`. A customer has none.
    pub roles: Vec<&'static str>,
}

impl Person {
    /// Somebody with these roles.
    #[must_use]
    pub fn new(sub: &str, name: &str, roles: &[&'static str]) -> Self {
        Self {
            sub: sub.to_owned(),
            name: name.to_owned(),
            roles: roles.to_vec(),
        }
    }
}

/// What the provider is started with.
pub struct Options {
    /// Where it listens: loopback, or it refuses.
    pub listen: SocketAddr,
    /// The secret of every client.
    pub client_secret: String,
    /// The people the sign-in page offers: staff to the desk, the others to the portal.
    pub people: Vec<Person>,
    /// The client ids of the agents.
    pub agents: Vec<String>,
    /// Its clock.
    pub clock: Clock,
}

impl Options {
    /// The demo's clients on a free loopback port.
    #[must_use]
    pub fn local(clock: Clock) -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            client_secret: "local-idp-secret".into(),
            people: Vec::new(),
            agents: Vec::new(),
            clock,
        }
    }
}

/// What a test makes the provider do differently.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each is one switch a test flips"
)]
pub struct Behaviour {
    /// Announce and send `iss` with the authorization response [RFC 9207].
    pub announce_iss: bool,
    /// The `iss` sent back in place of the issuer; `Some("")` sends none.
    pub callback_iss: Option<String>,
    /// Claims set in the ID token; `null` removes one.
    pub id_claims: serde_json::Map<String, Value>,
    /// How the ID token is signed.
    pub id_signer: Signer,
    /// Issue no refresh token.
    pub without_refresh: bool,
    /// Refuse every refresh.
    pub refuses_refresh: bool,
    /// Publish no `end_session_endpoint`.
    pub without_end_session: bool,
    /// How long an access token lives.
    pub access_seconds: i64,
    /// Where the portal's logout tokens are posted: its `/customer/backchannel-logout`.
    pub backchannel: Option<String>,
    /// Where the desk's logout tokens are posted: its `/backchannel-logout`.
    pub desk_backchannel: Option<String>,
}

impl Default for Behaviour {
    fn default() -> Self {
        Self {
            announce_iss: true,
            callback_iss: None,
            id_claims: serde_json::Map::new(),
            id_signer: Signer::Published,
            without_refresh: false,
            refuses_refresh: false,
            without_end_session: false,
            access_seconds: 300,
            backchannel: None,
            desk_backchannel: None,
        }
    }
}

/// How a token is signed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signer {
    /// With the published key.
    Published,
    /// With a key the provider never published, under the published key's id.
    Forger,
    /// HS256, keyed with the published key as a confused verifier would take it.
    SharedSecret,
    /// Not at all: `alg` is `none`.
    Unsigned,
}

/// How often each endpoint was asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Asked {
    /// The key set.
    pub keys: u32,
    /// Code exchanges.
    pub codes: u32,
    /// Refreshes.
    pub refreshes: u32,
}

struct Pending {
    client: &'static str,
    sub: String,
    nonce: Option<String>,
    challenge: String,
    redirect_uri: String,
}

struct Keys {
    signing: EncodingKey,
    kid: String,
    published: Vec<Jwk>,
}

/// Somebody signed in at one client.
#[derive(Clone)]
struct SignedIn {
    client: &'static str,
    sub: String,
    sid: String,
}

struct Shared {
    issuer: String,
    options: Options,
    keys: Mutex<Keys>,
    /// A key the provider never publishes: what a forger holds.
    forger: EncodingKey,
    codes: Mutex<HashMap<String, Pending>>,
    /// Every sign-in, in order.
    sids: Mutex<Vec<SignedIn>>,
    /// What each refresh token renews.
    refresh: Mutex<HashMap<String, SignedIn>>,
    behaviour: Mutex<Behaviour>,
    asked: Mutex<Asked>,
    http: reqwest::Client,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn key() -> EncodingKey {
    let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).expect("a P-256 key");
    EncodingKey::from_ec_der(pair.to_pkcs8v1().expect("its PKCS#8 form").as_ref())
}

fn published(key: &EncodingKey, kid: &str) -> Jwk {
    let mut jwk = Jwk::from_encoding_key(key, Algorithm::ES256).expect("a P-256 public key");
    jwk.common.key_id = Some(kid.into());
    jwk
}

fn random() -> String {
    let mut bytes = [0_u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).expect("the system's randomness");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn signed(key: &EncodingKey, kid: &str, typ: &str, claims: &Value) -> String {
    let mut header = Header::new(Algorithm::ES256);
    header.typ = Some(typ.into());
    header.kid = Some(kid.into());
    jsonwebtoken::encode(&header, claims, key).expect("claims serialize")
}

fn loopback(uri: &str) -> bool {
    uri.starts_with("http://") && crate::webhook::secure_target(uri)
}

/// A running provider.
pub struct Idp {
    /// Its issuer, `http://127.0.0.1:<port>`.
    pub issuer: String,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Idp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Start the provider.
///
/// # Errors
/// An address that is not loopback, or one that cannot be bound.
pub async fn start(options: Options) -> std::io::Result<Idp> {
    if !options.listen.ip().is_loopback() {
        return Err(std::io::Error::other(format!(
            "the local identity provider binds loopback only, not {}",
            options.listen
        )));
    }
    let listener = tokio::net::TcpListener::bind(options.listen).await?;
    let issuer = format!("http://{}", listener.local_addr()?);
    let signing = key();
    let shared = Arc::new(Shared {
        issuer: issuer.clone(),
        options,
        keys: Mutex::new(Keys {
            published: vec![published(&signing, "key-1")],
            signing,
            kid: "key-1".into(),
        }),
        forger: key(),
        codes: Mutex::default(),
        refresh: Mutex::default(),
        sids: Mutex::default(),
        behaviour: Mutex::default(),
        asked: Mutex::default(),
        http: reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(std::io::Error::other)?,
    });
    let app = Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/keys", get(keys))
        .route("/authorize", get(page).post(authorize))
        .route("/token", post(token))
        .route("/logout", get(logout))
        .with_state(shared.clone());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok(Idp {
        issuer,
        shared,
        task,
    })
}

/// Who the [`shared`] provider knows, each named by what they may do.
fn cast() -> Vec<Person> {
    [
        ("leitstelle", "Leitstelle", &["read", "write"][..]),
        ("leser", "Leserin", &["read"]),
        ("kasse", "Kasse", &["read", "finance"]),
        ("kasse-pruefung", "Kassenprüfung", &["write", "finance"]),
        ("datenschutz", "Datenschutz", &["read", "privacy"]),
        ("kollege", "Kollege", &["write"]),
    ]
    .into_iter()
    .map(|(sub, name, roles)| Person::new(sub, name, roles))
    .collect()
}

/// The agents the [`shared`] provider knows: the ones emob brings, and two of
/// somebody else's.
pub const AGENTS: [&str; 7] = [
    "station_recovery",
    "evidence_triage",
    "tariff_review",
    "compliance_sweep",
    "invoice_correction",
    "support",
    "field",
];

/// The one provider of a test binary, on a thread of its own.
///
/// It starts when it is first asked for, with a small cast of staff and the [`AGENTS`].
/// Its access tokens last for years, so a test's daemons take them whatever clock they
/// run on.
///
/// # Panics
///
/// When loopback has no free port.
pub fn shared() -> &'static Idp {
    static SHARED: std::sync::OnceLock<Idp> = std::sync::OnceLock::new();
    SHARED.get_or_init(|| {
        let (started, idp) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime");
            runtime.block_on(async {
                let idp = start(Options {
                    people: cast(),
                    agents: AGENTS.map(Into::into).into(),
                    ..Options::local(crate::system_clock())
                })
                .await
                .expect("a loopback port");
                idp.behave(|b| b.access_seconds = 100 * 366 * 86_400);
                started.send(idp).expect("the caller waits");
                std::future::pending::<()>().await;
            });
        });
        idp.recv().expect("the provider starts")
    })
}

/// A staff token of the [`shared`] provider for `sub`, the same one each time
/// within a test binary.
#[must_use]
pub fn bearer(sub: &str, roles: &[&str]) -> &'static str {
    kept(format!("{sub}|{}", roles.join(",")), || {
        shared().staff_token(sub, roles)
    })
}

/// A token of the [`shared`] provider for the agent `client`, the same one each
/// time within a test binary.
#[must_use]
pub fn agent_bearer(client: &str) -> &'static str {
    kept(format!("agent {client}"), || shared().agent_token(client))
}

/// The seed of the agent `name`'s own key, the same one each time within a process.
#[must_use]
pub fn agent_seed(name: &str) -> &'static str {
    kept(format!("key {name}"), crate::head::SigningKey::generate)
}

/// The agent `name`'s own key ([`agent_seed`]).
///
/// # Panics
/// Never: the seed is one.
#[must_use]
pub fn agent_key(name: &str) -> crate::agent::AgentKey {
    crate::agent::AgentKey::read(agent_seed(name)).expect("a seed")
}

/// The headers that make a `POST` of `body` to `path` under `once` the agent
/// `name`'s, signed now.
///
/// # Panics
///
/// `once` is no header value.
#[must_use]
pub fn agent_signs(name: &str, path: &str, once: &str, body: &[u8]) -> axum::http::HeaderMap {
    let call = crate::agent::Call { path, once, body };
    agent_key(name)
        .sign(name, &call, time::OffsetDateTime::now_utc())
        .into_iter()
        .map(|(name, value)| (name.parse().expect("a name"), value.parse().expect("ASCII")))
        .collect()
}

fn kept(name: String, make: impl FnOnce() -> String) -> &'static str {
    static KEPT: Mutex<std::collections::BTreeMap<String, &'static str>> =
        Mutex::new(std::collections::BTreeMap::new());
    KEPT.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry(name)
        .or_insert_with(|| Box::leak(make().into_boxed_str()))
}

/// The issuers the example estates name, which [`Idp::in_estate`] takes over.
const EXAMPLE_ISSUERS: [&str; 2] = [
    "https://id.example/realms/kunden",
    "https://id.example/realms/betreiber",
];

impl Idp {
    /// An example estate, with this provider in place of the ones it names and
    /// each agent's own public key ([`agent_key`]).
    #[must_use]
    pub fn in_estate(&self, estate: &str) -> String {
        let mut agent = String::new();
        let mut text = String::with_capacity(estate.len());
        for line in estate.lines() {
            if let Some(name) = line.strip_prefix("name = ") {
                name.trim_matches('"').clone_into(&mut agent);
            }
            if line.starts_with("public_key = ") {
                text += "public_key = \"";
                text += &agent_key(&agent).public().to_string();
                text.push('"');
            } else {
                text += line;
            }
            text.push('\n');
        }
        EXAMPLE_ISSUERS
            .iter()
            .fold(text, |text, issuer| text.replace(issuer, &self.issuer))
    }

    /// The `[portal.sign_in]` section an estate names this provider with.
    #[must_use]
    pub fn section(&self) -> String {
        format!(
            "[portal.sign_in]\nissuer = {:?}\nclient_id = {PORTAL:?}\nclient_secret_env = {SECRET_ENV:?}\naudience = {CUSTOMER_AUDIENCE:?}\n",
            self.issuer
        )
    }

    /// The `[staff]` section an estate names this provider with.
    #[must_use]
    pub fn staff_section(&self) -> String {
        format!(
            "[staff]\nagent_audience = {AGENT_AUDIENCE:?}\n[staff.sign_in]\nissuer = {:?}\nclient_id = {DESK:?}\nclient_secret_env = {DESK_SECRET_ENV:?}\naudience = {STAFF_AUDIENCE:?}\nscopes = [\"openid\", \"profile\"]\n[staff.roles]\nread = \"emob-read\"\nwrite = \"emob-write\"\nfinance = \"emob-finance\"\nprivacy = \"emob-privacy\"\n",
            self.issuer
        )
    }

    /// The same section, read.
    ///
    /// # Panics
    /// Never: the section is one the estate takes.
    #[must_use]
    pub fn staff(&self) -> crate::estate::Staff {
        #[derive(serde::Deserialize)]
        struct Estate {
            staff: crate::estate::Staff,
        }
        toml::from_str::<Estate>(&self.staff_section())
            .expect("a [staff] section")
            .staff
    }

    /// The client secret, for the environment an estate is read with.
    #[must_use]
    pub fn client_secret(&self) -> &str {
        &self.shared.options.client_secret
    }

    /// Change what the provider does.
    pub fn behave(&self, change: impl FnOnce(&mut Behaviour)) {
        change(&mut lock(&self.shared.behaviour));
    }

    /// How often each endpoint was asked.
    #[must_use]
    pub fn asked(&self) -> Asked {
        *lock(&self.shared.asked)
    }

    /// A customer's access token for `sub`, as the token endpoint issues one.
    #[must_use]
    pub fn access_token(&self, sub: &str) -> String {
        self.shared.access(PORTAL, sub, &random(), &[])
    }

    /// A staff access token for `sub` with these roles (`read`, `write`,
    /// `finance`, `privacy`), whether or not the sign-in page offers them.
    #[must_use]
    pub fn staff_token(&self, sub: &str, roles: &[&str]) -> String {
        self.shared.access(DESK, sub, &random(), roles)
    }

    /// The access token the agent `client` gets with its client credentials.
    #[must_use]
    pub fn agent_token(&self, client: &str) -> String {
        self.shared.agent(client)
    }

    /// Who `sub` is in a journal and a log line.
    ///
    /// # Panics
    /// Never: a digest is an actor's name.
    #[must_use]
    pub fn operator(&self, sub: &str) -> crate::Actor {
        crate::Actor::operator(&crate::oidc::subject(&self.issuer, sub)).expect("a digest")
    }

    /// A token signed with the current key; `claims` are taken as they are.
    #[must_use]
    pub fn sign(&self, typ: &str, claims: &Value) -> String {
        let keys = lock(&self.shared.keys);
        signed(&keys.signing, &keys.kid, typ, claims)
    }

    /// The same token signed by a key the provider never published, under the current key id.
    #[must_use]
    pub fn forge(&self, typ: &str, claims: &Value) -> String {
        signed(
            &self.shared.forger,
            &lock(&self.shared.keys).kid,
            typ,
            claims,
        )
    }

    /// The claims of a logout token for `sid`, issued now.
    #[must_use]
    pub fn logout_claims(&self, sid: &str) -> Value {
        self.shared.logout_claims(sid)
    }

    /// Sign with a new key from now on. The old one stays published.
    pub fn rotate(&self) {
        let mut keys = lock(&self.shared.keys);
        let kid = format!("key-{}", keys.published.len() + 1);
        keys.signing = key();
        let jwk = published(&keys.signing, &kid);
        keys.published.push(jwk);
        keys.kid = kid;
    }

    /// Publish no key any more, and go on signing with the current one.
    pub fn retire(&self) {
        lock(&self.shared.keys).published.clear();
    }

    /// The provider's session of the last sign-in of `sub`.
    #[must_use]
    pub fn sid(&self, sub: &str) -> Option<String> {
        let sids = lock(&self.shared.sids);
        sids.iter()
            .rev()
            .find(|signed_in| signed_in.sub == sub)
            .map(|signed_in| signed_in.sid.clone())
    }

    /// Sign `sub` in the way a browser does, from the client's address that
    /// starts a sign-in: the cookie, `name=value`, the client answers with.
    ///
    /// # Errors
    /// An answer that is no redirect, or one that sets no cookie.
    pub async fn enter(&self, start: &str, sub: &str) -> std::io::Result<String> {
        let base = reqwest::Url::parse(start).map_err(std::io::Error::other)?;
        let browser = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(std::io::Error::other)?;
        let step = |answer: &reqwest::Response| {
            let header = |name| answer.headers().get(name)?.to_str().ok().map(str::to_owned);
            let to = header(header::LOCATION).ok_or_else(|| {
                std::io::Error::other(format!("no redirect: {}", answer.status()))
            })?;
            let cookie = header(header::SET_COOKIE)
                .map(|value| value.split(';').next().unwrap_or_default().to_owned());
            Ok::<_, std::io::Error>((base.join(&to).map_err(std::io::Error::other)?, cookie))
        };
        let begun = browser
            .get(start)
            .send()
            .await
            .map_err(std::io::Error::other)?;
        let (mut authorize, binding) = step(&begun)?;
        let mut form: Vec<(String, String)> = authorize.query_pairs().into_owned().collect();
        form.push(("sub".into(), sub.into()));
        authorize.set_query(None);
        let chosen = browser.post(authorize).form(&form).send().await;
        let (back, _) = step(&chosen.map_err(std::io::Error::other)?)?;
        // The client may be registered under another origin than the one asked.
        let mut callback = base.clone();
        callback.set_path(back.path());
        callback.set_query(back.query());
        let entered = browser
            .get(callback)
            .header(header::COOKIE, binding.unwrap_or_default())
            .send()
            .await
            .map_err(std::io::Error::other)?;
        step(&entered)?
            .1
            .ok_or_else(|| std::io::Error::other("the sign-in set no cookie"))
    }

    /// Post a logout token for `sid` to the client it is signed in at; the
    /// answer's status.
    ///
    /// # Errors
    /// No back channel is set, or the client does not answer.
    pub async fn sign_out(&self, sid: &str) -> std::io::Result<StatusCode> {
        self.shared.sign_out(sid).await
    }
}

impl Shared {
    fn now(&self) -> i64 {
        (self.options.clock)().unix_timestamp()
    }

    fn sign(&self, typ: &str, claims: &Value) -> String {
        let keys = lock(&self.keys);
        signed(&keys.signing, &keys.kid, typ, claims)
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "one signature, under the key it names"
    )]
    fn id_token(&self, signer: Signer, claims: &Value) -> String {
        let keys = lock(&self.keys);
        match signer {
            Signer::Published => signed(&keys.signing, &keys.kid, "JWT", claims),
            Signer::Forger => signed(&self.forger, &keys.kid, "JWT", claims),
            Signer::SharedSecret => {
                let public = serde_json::to_vec(&keys.published.last()).expect("a key");
                let mut header = Header::new(Algorithm::HS256);
                header.kid = Some(keys.kid.clone());
                let key = EncodingKey::from_secret(&public).expect("a secret");
                jsonwebtoken::encode(&header, claims, &key).expect("claims serialize")
            }
            Signer::Unsigned => {
                let part = |v: &Value| URL_SAFE_NO_PAD.encode(v.to_string());
                format!(
                    "{}.{}.",
                    part(&json!({ "alg": "none", "typ": "JWT", "kid": keys.kid })),
                    part(claims)
                )
            }
        }
    }

    fn access(&self, client: &str, sub: &str, sid: &str, roles: &[&str]) -> String {
        let now = self.now();
        let audience = if client == DESK {
            STAFF_AUDIENCE
        } else {
            CUSTOMER_AUDIENCE
        };
        let roles: Vec<String> = roles.iter().map(|role| format!("emob-{role}")).collect();
        self.sign(
            "at+jwt",
            &json!({
                "iss": self.issuer, "sub": sub, "aud": audience, "roles": roles,
                "client_id": client, "sid": sid, "jti": random(),
                "iat": now, "exp": now + lock(&self.behaviour).access_seconds,
            }),
        )
    }

    /// An agent acts for itself: its subject is the client [RFC 9068 §2.2].
    fn agent(&self, client: &str) -> String {
        let now = self.now();
        self.sign(
            "at+jwt",
            &json!({
                "iss": self.issuer, "sub": client, "aud": AGENT_AUDIENCE,
                "client_id": client, "jti": random(),
                "iat": now, "exp": now + lock(&self.behaviour).access_seconds,
            }),
        )
    }

    fn signed_in(&self, sid: &str) -> Option<SignedIn> {
        lock(&self.sids).iter().find(|s| s.sid == sid).cloned()
    }

    fn logout_claims(&self, sid: &str) -> Value {
        let now = self.now();
        json!({
            "iss": self.issuer, "aud": self.signed_in(sid).map_or(PORTAL, |s| s.client),
            "iat": now, "exp": now + 120,
            "jti": random(), "sid": sid, "events": { LOGOUT_EVENT: {} },
        })
    }

    async fn sign_out(&self, sid: &str) -> std::io::Result<StatusCode> {
        let url = {
            let behaviour = lock(&self.behaviour);
            if self.signed_in(sid).is_some_and(|s| s.client == DESK) {
                behaviour.desk_backchannel.clone()
            } else {
                behaviour.backchannel.clone()
            }
        }
        .ok_or_else(|| std::io::Error::other("no back channel is set"))?;
        let token = self.sign("logout+jwt", &self.logout_claims(sid));
        let answer = self
            .http
            .post(url)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(format!("logout_token={token}"))
            .send()
            .await
            .map_err(std::io::Error::other)?;
        Ok(answer.status())
    }

    /// The token endpoint's answer for a person and their provider session.
    fn tokens(&self, signed_in: &SignedIn, nonce: Option<&str>) -> Value {
        let SignedIn { client, sub, sid } = signed_in;
        let now = self.now();
        let person = self.options.people.iter().find(|p| &p.sub == sub);
        let roles = person.map_or(&[][..], |p| &p.roles);
        let behaviour = lock(&self.behaviour).clone();
        let mut id = json!({
            "iss": self.issuer, "sub": sub, "aud": client,
            "iat": now, "exp": now + 300, "sid": sid,
        });
        if let Some(person) = person.filter(|_| *client == DESK) {
            id["name"] = json!(person.name);
        }
        if let Some(nonce) = nonce {
            id["nonce"] = json!(nonce);
        }
        for (name, value) in &behaviour.id_claims {
            if value.is_null() {
                id.as_object_mut().expect("an object").remove(name);
            } else {
                id[name] = value.clone();
            }
        }
        let mut answer = json!({
            "access_token": self.access(client, sub, sid, roles),
            "token_type": "Bearer",
            "expires_in": behaviour.access_seconds,
            "id_token": self.id_token(behaviour.id_signer, &id),
        });
        if !behaviour.without_refresh {
            let refresh = random();
            lock(&self.refresh).insert(refresh.clone(), signed_in.clone());
            answer["refresh_token"] = json!(refresh);
        }
        answer
    }
}

async fn discovery(State(s): State<Arc<Shared>>) -> Json<Value> {
    let behaviour = lock(&s.behaviour).clone();
    let i = &s.issuer;
    let mut document = json!({
        "issuer": i,
        "authorization_endpoint": format!("{i}/authorize"),
        "token_endpoint": format!("{i}/token"),
        "jwks_uri": format!("{i}/keys"),
        "end_session_endpoint": format!("{i}/logout"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token", "client_credentials"],
        "subject_types_supported": ["public"],
        "id_token_signing_alg_values_supported": ["ES256"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["client_secret_basic"],
        "authorization_response_iss_parameter_supported": behaviour.announce_iss,
        "backchannel_logout_supported": true,
        "backchannel_logout_session_supported": true,
    });
    if behaviour.without_end_session {
        document
            .as_object_mut()
            .expect("an object")
            .remove("end_session_endpoint");
    }
    Json(document)
}

async fn keys(State(s): State<Arc<Shared>>) -> Json<Value> {
    lock(&s.asked).keys += 1;
    Json(json!({ "keys": lock(&s.keys).published }))
}

fn refused(why: &str) -> Response {
    (StatusCode::BAD_REQUEST, why.to_owned()).into_response()
}

/// The request is one of our sites': its client, a loopback redirect, PKCE with `S256`.
fn site_asks(query: &HashMap<String, String>) -> Result<&'static str, &'static str> {
    let is = |name: &str, value: &str| query.get(name).is_some_and(|v| v == value);
    let client = [PORTAL, DESK]
        .into_iter()
        .find(|client| is("client_id", client))
        .filter(|_| is("response_type", "code"))
        .ok_or("another client or response type")?;
    if !query.get("redirect_uri").is_some_and(|uri| loopback(uri)) {
        return Err("the redirect address is not on loopback");
    }
    if !is("code_challenge_method", "S256") || !query.contains_key("code_challenge") {
        return Err("no PKCE challenge with S256");
    }
    if !query.contains_key("state") {
        return Err("no state");
    }
    Ok(client)
}

/// The sign-in page: one button per person, and a cancel.
async fn page(
    State(s): State<Arc<Shared>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let client = match site_asks(&query) {
        Ok(client) => client,
        Err(why) => return refused(why),
    };
    let mut fields = String::new();
    for (name, value) in &query {
        let _ = write!(
            fields,
            r#"<input type="hidden" name="{}" value="{}">"#,
            escape(name),
            escape(value)
        );
    }
    let staff = client == DESK;
    for Person { sub, name, .. } in s
        .options
        .people
        .iter()
        .filter(|person| person.roles.is_empty() != staff)
    {
        let _ = write!(
            fields,
            r#"<p><button name="sub" value="{}">Als {} anmelden · Sign in as {}</button></p>"#,
            escape(sub),
            escape(name),
            escape(name)
        );
    }
    Html(format!(
        r#"<!doctype html><html lang="de"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Demo-Anmeldung</title>
<style>body{{font:1rem/1.5 system-ui,sans-serif;max-width:28rem;margin:3rem auto;padding:0 1rem}}button{{width:100%;padding:.75rem;font:inherit}}</style>
<main><h1>Demo-Anmeldung</h1><p>Ein Anmeldedienst nur für die Demo und die Tests, wie ihn sonst der Betreiber stellt.<br><span lang="en">A sign-in service for the demo and the tests only, in place of the operator's own.</span></p>
<form method="post" action="/authorize">{fields}<p><button name="cancel" value="1">Abbrechen · Cancel</button></p></form></main>"#
    ))
    .into_response()
}

/// The answer to the sign-in page: a code for the chosen person, or a cancel.
async fn authorize(
    State(s): State<Arc<Shared>>,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let client = match site_asks(&form) {
        Ok(client) => client,
        Err(why) => return refused(why),
    };
    let behaviour = lock(&s.behaviour).clone();
    let redirect_uri = &form["redirect_uri"];
    let mut target = reqwest::Url::parse(redirect_uri).expect("checked above");
    {
        let mut query = target.query_pairs_mut();
        query.append_pair("state", &form["state"]);
        match form.get("sub").filter(|_| !form.contains_key("cancel")) {
            Some(sub) => {
                let code = random();
                lock(&s.codes).insert(
                    code.clone(),
                    Pending {
                        client,
                        sub: sub.clone(),
                        nonce: form.get("nonce").cloned(),
                        challenge: form["code_challenge"].clone(),
                        redirect_uri: redirect_uri.clone(),
                    },
                );
                query.append_pair("code", &code);
            }
            None => {
                query.append_pair("error", "access_denied");
            }
        }
        let iss = behaviour
            .callback_iss
            .or_else(|| behaviour.announce_iss.then(|| s.issuer.clone()));
        if let Some(iss) = iss.filter(|iss| !iss.is_empty()) {
            query.append_pair("iss", &iss);
        }
    }
    Redirect::to(target.as_str()).into_response()
}

/// The code exchange and the refresh: client credentials, then the grant.
async fn token(
    State(s): State<Arc<Shared>>,
    headers: HeaderMap,
    Form(form): Form<HashMap<String, String>>,
) -> Response {
    let invalid =
        |error: &str| (StatusCode::BAD_REQUEST, Json(json!({ "error": error }))).into_response();
    let client = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok()?.strip_prefix("Basic "))
        .and_then(|encoded| String::from_utf8(STANDARD.decode(encoded).ok()?).ok())
        .and_then(|pair| {
            let (id, secret) = pair.split_once(':')?;
            (secret == s.options.client_secret).then(|| id.to_owned())
        })
        .filter(|id| [PORTAL, DESK].contains(&id.as_str()) || s.options.agents.contains(id));
    let Some(client) = client else {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_client" })),
        )
            .into_response();
    };
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            lock(&s.asked).codes += 1;
            let Some(pending) = form.get("code").and_then(|c| lock(&s.codes).remove(c)) else {
                return invalid("invalid_grant");
            };
            let verifier = form.get("code_verifier").map_or("", String::as_str);
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            if client != pending.client
                || challenge != pending.challenge
                || form.get("redirect_uri") != Some(&pending.redirect_uri)
            {
                return invalid("invalid_grant");
            }
            let signed_in = SignedIn {
                client: pending.client,
                sub: pending.sub,
                sid: random(),
            };
            lock(&s.sids).push(signed_in.clone());
            Json(s.tokens(&signed_in, pending.nonce.as_deref())).into_response()
        }
        Some("refresh_token") => {
            lock(&s.asked).refreshes += 1;
            if lock(&s.behaviour).refuses_refresh {
                return invalid("invalid_grant");
            }
            // Rotated: a refresh token is taken once.
            let Some(signed_in) = form
                .get("refresh_token")
                .and_then(|token| lock(&s.refresh).remove(token))
                .filter(|signed_in| signed_in.client == client)
            else {
                return invalid("invalid_grant");
            };
            Json(s.tokens(&signed_in, None)).into_response()
        }
        // An agent, for itself [RFC 6749 §4.4].
        Some("client_credentials") if s.options.agents.contains(&client) => Json(json!({
            "access_token": s.agent(&client),
            "token_type": "Bearer",
            "expires_in": lock(&s.behaviour).access_seconds,
        }))
        .into_response(),
        _ => invalid("unsupported_grant_type"),
    }
}

/// Sign-out: tell the site over the back channel, then send the browser back to it.
async fn logout(
    State(s): State<Arc<Shared>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let Some(back) = query
        .get("post_logout_redirect_uri")
        .filter(|uri| loopback(uri))
    else {
        return refused("no loopback address to return to");
    };
    let sid = query
        .get("id_token_hint")
        .and_then(|hint| hint.split('.').nth(1))
        .and_then(|claims| URL_SAFE_NO_PAD.decode(claims).ok())
        .and_then(|claims| serde_json::from_slice::<Value>(&claims).ok())
        .and_then(|claims| claims["sid"].as_str().map(str::to_owned));
    if let Some(sid) = sid {
        let _ = s.sign_out(&sid).await;
    }
    Redirect::to(back).into_response()
}
