//! The identity provider of the demo and the tests: an `OpenID` Connect provider
//! on loopback with discovery, keys, a sign-in page, the token endpoint
//! (JWT access tokens with `aud` and `sid`, refresh), logout and Back-Channel
//! Logout. Its keys are made at start; it binds nothing but loopback.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{Result, ensure};
use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use emob_service::Clock;
use emob_service::ui::escape;
use jsonwebtoken::jwk::Jwk;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// The variable an estate written by [`Idp::section`] names for the client secret.
pub const SECRET_ENV: &str = "EMOB_PORTAL_CLIENT_SECRET";
/// The member of `events` that makes a token a logout token [OIDC BCL 1.0 §2.4].
const LOGOUT_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

/// What the provider is started with.
pub struct Options {
    /// Where it listens: loopback, or it refuses.
    pub listen: SocketAddr,
    /// The portal's client id.
    pub client_id: String,
    /// The portal's client secret.
    pub client_secret: String,
    /// The audience of the access tokens.
    pub audience: String,
    /// The people the sign-in page offers, as `(sub, name)`.
    pub people: Vec<(String, String)>,
    /// Its clock.
    pub clock: Clock,
}

impl Options {
    /// The demo's client on a free loopback port.
    #[must_use]
    pub fn local(clock: Clock) -> Self {
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            client_id: "emob-portal".into(),
            client_secret: "local-idp-secret".into(),
            audience: "https://emob.example/customer".into(),
            people: Vec::new(),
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
    /// Where logout tokens are posted: the portal's `/customer/backchannel-logout`.
    pub backchannel: Option<String>,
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

struct Shared {
    issuer: String,
    options: Options,
    keys: Mutex<Keys>,
    /// A key the provider never publishes: what a forger holds.
    forger: EncodingKey,
    codes: Mutex<HashMap<String, Pending>>,
    /// Every sign-in, as `(sub, sid)`.
    sids: Mutex<Vec<(String, String)>>,
    /// Refresh token → `(sub, sid)`.
    refresh: Mutex<HashMap<String, (String, String)>>,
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
    uri.starts_with("http://") && emob_service::webhook::secure_target(uri)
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
pub async fn start(options: Options) -> Result<Idp> {
    ensure!(
        options.listen.ip().is_loopback(),
        "the local identity provider binds loopback only, not {}",
        options.listen
    );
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
        http: reqwest::Client::builder().no_proxy().build()?,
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

impl Idp {
    /// The `[portal.sign_in]` section an estate names this provider with.
    #[must_use]
    pub fn section(&self) -> String {
        format!(
            "[portal.sign_in]\nissuer = {:?}\nclient_id = {:?}\nclient_secret_env = {SECRET_ENV:?}\naudience = {:?}\n",
            self.issuer, self.shared.options.client_id, self.shared.options.audience
        )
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

    /// An access token for `sub`, as the token endpoint issues one.
    #[must_use]
    pub fn access_token(&self, sub: &str) -> String {
        self.shared.access(sub, &random())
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
            .find(|(person, _)| person == sub)
            .map(|(_, sid)| sid.clone())
    }

    /// Post a logout token for `sid` to the portal; its answer's status.
    ///
    /// # Errors
    /// No back channel is set, or the portal does not answer.
    pub async fn sign_out(&self, sid: &str) -> Result<StatusCode> {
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

    fn access(&self, sub: &str, sid: &str) -> String {
        let now = self.now();
        self.sign(
            "at+jwt",
            &json!({
                "iss": self.issuer, "sub": sub, "aud": self.options.audience,
                "client_id": self.options.client_id, "sid": sid, "jti": random(),
                "iat": now, "exp": now + lock(&self.behaviour).access_seconds,
            }),
        )
    }

    fn logout_claims(&self, sid: &str) -> Value {
        let now = self.now();
        json!({
            "iss": self.issuer, "aud": self.options.client_id, "iat": now, "exp": now + 120,
            "jti": random(), "sid": sid, "events": { LOGOUT_EVENT: {} },
        })
    }

    async fn sign_out(&self, sid: &str) -> Result<StatusCode> {
        let Some(url) = lock(&self.behaviour).backchannel.clone() else {
            anyhow::bail!("no back channel is set");
        };
        let token = self.sign("logout+jwt", &self.logout_claims(sid));
        let answer = self
            .http
            .post(url)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(format!("logout_token={token}"))
            .send()
            .await?;
        Ok(answer.status())
    }

    /// The token endpoint's answer for a person and their provider session.
    fn tokens(&self, sub: &str, sid: &str, nonce: Option<&str>) -> Value {
        let now = self.now();
        let behaviour = lock(&self.behaviour).clone();
        let mut id = json!({
            "iss": self.issuer, "sub": sub, "aud": self.options.client_id,
            "iat": now, "exp": now + 300, "sid": sid,
        });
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
            "access_token": self.access(sub, sid),
            "token_type": "Bearer",
            "expires_in": behaviour.access_seconds,
            "id_token": self.id_token(behaviour.id_signer, &id),
        });
        if !behaviour.without_refresh {
            let refresh = random();
            lock(&self.refresh).insert(refresh.clone(), (sub.to_owned(), sid.to_owned()));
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

/// The request is the portal's own: its client, a loopback redirect, PKCE with `S256`.
fn portal_asks(s: &Shared, query: &HashMap<String, String>) -> Result<(), &'static str> {
    let is = |name: &str, value: &str| query.get(name).is_some_and(|v| v == value);
    if !is("client_id", &s.options.client_id) || !is("response_type", "code") {
        return Err("another client or response type");
    }
    if !query.get("redirect_uri").is_some_and(|uri| loopback(uri)) {
        return Err("the redirect address is not on loopback");
    }
    if !is("code_challenge_method", "S256") || !query.contains_key("code_challenge") {
        return Err("no PKCE challenge with S256");
    }
    if !query.contains_key("state") {
        return Err("no state");
    }
    Ok(())
}

/// The sign-in page: one button per person, and a cancel.
async fn page(
    State(s): State<Arc<Shared>>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(why) = portal_asks(&s, &query) {
        return refused(why);
    }
    let mut fields = String::new();
    for (name, value) in &query {
        let _ = write!(
            fields,
            r#"<input type="hidden" name="{}" value="{}">"#,
            escape(name),
            escape(value)
        );
    }
    for (sub, name) in &s.options.people {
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
    if let Err(why) = portal_asks(&s, &form) {
        return refused(why);
    }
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
    let basic = format!(
        "Basic {}",
        STANDARD.encode(format!(
            "{}:{}",
            s.options.client_id, s.options.client_secret
        ))
    );
    if headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        != Some(basic.as_str())
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "invalid_client" })),
        )
            .into_response();
    }
    match form.get("grant_type").map(String::as_str) {
        Some("authorization_code") => {
            lock(&s.asked).codes += 1;
            let Some(pending) = form.get("code").and_then(|c| lock(&s.codes).remove(c)) else {
                return invalid("invalid_grant");
            };
            let verifier = form.get("code_verifier").map_or("", String::as_str);
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
            if challenge != pending.challenge
                || form.get("redirect_uri") != Some(&pending.redirect_uri)
            {
                return invalid("invalid_grant");
            }
            let sid = random();
            lock(&s.sids).push((pending.sub.clone(), sid.clone()));
            Json(s.tokens(&pending.sub, &sid, pending.nonce.as_deref())).into_response()
        }
        Some("refresh_token") => {
            lock(&s.asked).refreshes += 1;
            if lock(&s.behaviour).refuses_refresh {
                return invalid("invalid_grant");
            }
            // Rotated: a refresh token is taken once.
            let Some((sub, sid)) = form
                .get("refresh_token")
                .and_then(|token| lock(&s.refresh).remove(token))
            else {
                return invalid("invalid_grant");
            };
            Json(s.tokens(&sub, &sid, None)).into_response()
        }
        _ => invalid("unsupported_grant_type"),
    }
}

/// Sign-out: tell the portal over the back channel, then send the browser back to it.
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
