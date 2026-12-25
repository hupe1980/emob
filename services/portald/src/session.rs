//! Who is signed in. Sessions, unfinished sign-ins and the logout tokens
//! already taken live in memory: a restart signs everyone out. The tokens stay
//! here; the browser holds one cookie, the session id.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use emob_service::oidc::{Metadata, Provider, Refused};
use emob_service::{Clock, Secret};
use reqwest::Url;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// Sessions, unfinished sign-ins and remembered logout tokens each stop at this many.
const MOST: usize = 10_000;
/// An unfinished sign-in is forgotten after ten minutes.
const SIGN_IN_SECONDS: i64 = 600;
/// A logout token's `jti` is remembered as long as its `iat` is taken: up to
/// 60 s ahead when it comes, until 120 s old.
const JTI_SECONDS: i64 = 180;
/// One person's sessions stop at this many; the idlest makes room.
const MOST_EACH: usize = 5;
/// The access token is renewed this long before it expires.
const RENEW_SECONDS: i64 = 30;
/// The longest answer read from the token endpoint.
const MAX_ANSWER: usize = 256 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// 32 random bytes in hex: a session id, a binding, a `state`.
fn random() -> String {
    let mut bytes = [0_u8; 32];
    aws_lc_rs::rand::fill(&mut bytes).expect("the system's randomness");
    bytes.iter().fold(String::with_capacity(64), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

struct Tokens {
    access: String,
    refresh: Option<String>,
    /// When the access token expires, in Unix seconds.
    expires: i64,
}

struct Session {
    /// Whom the session is for, as [`emob_service::oidc::subject`] names them.
    subject: String,
    /// The provider's session, which a logout token names.
    sid: String,
    id_token: String,
    issued: i64,
    seen: i64,
    /// Locked across a refresh, so a session makes one at a time.
    tokens: Arc<tokio::sync::Mutex<Tokens>>,
}

/// A sign-in between the redirect to the provider and its callback.
struct Transaction {
    nonce: String,
    verifier: String,
    path: String,
    /// The cookie of the browser that began; it names nobody.
    binding: String,
    started: i64,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    sign_ins: HashMap<String, Transaction>,
    jti: HashMap<String, i64>,
}

/// Why a session has no access token to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// There is none, or it ended: sign in again.
    SignedOut,
    /// The provider did not answer; the session stays.
    Unavailable,
}

/// How a callback ended.
pub(crate) enum Finished {
    /// A new session: its id for the cookie, and where to go.
    Session { id: String, path: String },
    /// This browser was signed in already (a second tab): nothing changed.
    Already { path: String },
    /// No session. The reason is for the log, never the page.
    Failed(String),
    /// The provider did not answer.
    Unreachable(String),
}

/// What the provider answered a callback with.
#[derive(Deserialize)]
pub(crate) struct Callback {
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    iss: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

#[derive(Deserialize)]
struct Answer {
    access_token: String,
    #[serde(default)]
    id_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<i64>,
}

enum Grant {
    /// The provider said no: the code or the refresh token is spent.
    Refused(String),
    Unreachable(String),
}

/// A return path inside the portal: one leading slash, no scheme, host,
/// backslash or control character; otherwise the overview.
pub(crate) fn return_path(path: Option<&str>) -> String {
    match path {
        Some(path)
            if path.starts_with('/')
                && !path.starts_with("//")
                && path.len() <= 200
                && !path.chars().any(|c| c == '\\' || c.is_control()) =>
        {
            path.to_owned()
        }
        _ => "/customer/".to_owned(),
    }
}

/// `application/x-www-form-urlencoded`, for the parts of HTTP basic credentials [RFC 6749 §2.3.1].
fn form_encode(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'*' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            _ => {
                let _ = write!(out, "%{byte:02X}");
            }
        }
    }
    out
}

/// The portal as the provider's confidential client, and everyone signed in.
pub(crate) struct SignIn {
    pub(crate) provider: Provider,
    client_id: String,
    secret: Secret,
    audience: String,
    scopes: String,
    redirect_uri: String,
    /// Where the browser lands after sign-out: the estate's `portal.public_url`.
    public_url: String,
    idle: i64,
    absolute: i64,
    clock: Clock,
    state: Mutex<State>,
}

impl SignIn {
    pub(crate) fn new(
        section: &emob_service::estate::SignIn,
        secret: Secret,
        origin: &str,
        public_url: &str,
        clock: Clock,
    ) -> Self {
        Self {
            provider: Provider::new(section),
            client_id: section.client_id.clone(),
            secret,
            audience: section.audience.clone(),
            scopes: section.scopes.join(" "),
            redirect_uri: format!("{origin}/customer/callback"),
            public_url: public_url.to_owned(),
            idle: i64::from(section.idle_minutes) * 60,
            absolute: i64::from(section.absolute_hours) * 3600,
            clock,
            state: Mutex::default(),
        }
    }

    pub(crate) fn now(&self) -> i64 {
        (self.clock)().unix_timestamp()
    }

    fn live(&self, session: &Session, now: i64) -> bool {
        now - session.issued < self.absolute && now - session.seen < self.idle
    }

    /// Whether the cookie names a session. Nothing is touched.
    pub(crate) fn signed_in(&self, cookie: Option<&str>) -> bool {
        let now = self.now();
        cookie.is_some_and(|id| {
            lock(&self.state)
                .sessions
                .get(id)
                .is_some_and(|session| self.live(session, now))
        })
    }

    /// Begin a sign-in: the provider's address to send the browser to, and the
    /// binding to set as its cookie.
    pub(crate) async fn begin(
        &self,
        cookie: Option<&str>,
        path: String,
    ) -> Result<(String, String), Refused> {
        let now = self.now();
        let metadata = self.provider.metadata(now).await?;
        let mut url = Url::parse(&metadata.authorization_endpoint)
            .map_err(|e| Refused::Provider(e.to_string()))?;
        let (state, nonce, verifier) = (random(), random(), random());
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", &self.redirect_uri)
            .append_pair("scope", &self.scopes)
            .append_pair("state", &state)
            .append_pair("nonce", &nonce)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("resource", &self.audience);
        let mut all = lock(&self.state);
        all.sign_ins
            .retain(|_, t| now - t.started < SIGN_IN_SECONDS);
        // A second tab of the same browser keeps the binding the first one set.
        let binding = cookie
            .filter(|id| all.sign_ins.values().any(|t| t.binding == *id))
            .map_or_else(random, str::to_owned);
        if all.sign_ins.len() >= MOST
            && let Some(oldest) = all
                .sign_ins
                .iter()
                .min_by_key(|(_, t)| t.started)
                .map(|(state, _)| state.clone())
        {
            all.sign_ins.remove(&oldest);
        }
        all.sign_ins.insert(
            state,
            Transaction {
                nonce,
                verifier,
                path,
                binding: binding.clone(),
                started: now,
            },
        );
        Ok((url.into(), binding))
    }

    /// Finish a sign-in. The `state` is spent whatever happens next.
    pub(crate) async fn finish(&self, cookie: Option<&str>, answer: &Callback) -> Finished {
        let now = self.now();
        let begun = answer
            .state
            .as_deref()
            .and_then(|state| lock(&self.state).sign_ins.remove(state))
            .filter(|t| now - t.started < SIGN_IN_SECONDS);
        let Some(begun) = begun else {
            return Finished::Failed("a callback without an open sign-in".into());
        };
        if self.signed_in(cookie) {
            return Finished::Already { path: begun.path };
        }
        if cookie != Some(begun.binding.as_str()) {
            return Finished::Failed("the callback reached another browser than the start".into());
        }
        if let Some(error) = &answer.error {
            return Finished::Failed(format!("the provider answered {:?}", error.escape_debug()));
        }
        let metadata = match self.provider.metadata(now).await {
            Ok(metadata) => metadata,
            Err(refused) => return Finished::Unreachable(refused.to_string()),
        };
        // The response names its issuer when discovery says it does [RFC 9207 §2.4].
        if answer.iss.as_deref().map_or(
            metadata.authorization_response_iss_parameter_supported,
            |iss| iss != self.provider.issuer(),
        ) {
            return Finished::Failed("the callback names another issuer, or none".into());
        }
        let Some(code) = answer.code.as_deref() else {
            return Finished::Failed("a callback without a code".into());
        };
        let granted = self
            .grant(
                &metadata,
                &[
                    ("grant_type", "authorization_code"),
                    ("code", code),
                    ("redirect_uri", &self.redirect_uri),
                    ("code_verifier", &begun.verifier),
                ],
            )
            .await;
        let tokens = match granted {
            Ok(tokens) => tokens,
            Err(Grant::Refused(why)) => {
                return Finished::Failed(format!("the code exchange was refused: {why}"));
            }
            Err(Grant::Unreachable(why)) => return Finished::Unreachable(why),
        };
        let (Some(id_token), Some(expires_in)) = (tokens.id_token, tokens.expires_in) else {
            return Finished::Failed("the token answer lacks id_token or expires_in".into());
        };
        let login = match self.provider.id(&id_token, &begun.nonce, now).await {
            Ok(login) => login,
            Err(Refused::Provider(why)) => return Finished::Unreachable(why),
            Err(refused) => return Finished::Failed(refused.to_string()),
        };
        let id = random();
        let mut all = lock(&self.state);
        all.sessions.retain(|_, session| self.live(session, now));
        // Room is made by the person's own idlest session first: signing in
        // again and again signs out nobody else.
        let own = |session: &Session| session.subject == login.subject;
        let theirs = all.sessions.values().filter(|s| own(s)).count();
        if theirs >= MOST_EACH || all.sessions.len() >= MOST {
            let idlest = all
                .sessions
                .iter()
                .filter(|(_, session)| theirs < MOST_EACH || own(session))
                .min_by_key(|(_, session)| session.seen)
                .map(|(id, _)| id.clone());
            if let Some(idlest) = idlest {
                all.sessions.remove(&idlest);
            }
        }
        all.sessions.insert(
            id.clone(),
            Session {
                subject: login.subject,
                sid: login.sid,
                id_token,
                issued: now,
                seen: now,
                tokens: Arc::new(tokio::sync::Mutex::new(Tokens {
                    access: tokens.access_token,
                    refresh: tokens.refresh_token,
                    expires: now + expires_in,
                })),
            },
        );
        Finished::Session {
            id,
            path: begun.path,
        }
    }

    /// The access token of a session, renewed when it is about to expire.
    pub(crate) async fn access(&self, cookie: Option<&str>) -> Result<String, Ended> {
        let id = cookie.ok_or(Ended::SignedOut)?;
        let now = self.now();
        let tokens = {
            let mut all = lock(&self.state);
            let session = all.sessions.get_mut(id).ok_or(Ended::SignedOut)?;
            if !self.live(session, now) {
                all.sessions.remove(id);
                return Err(Ended::SignedOut);
            }
            session.seen = now;
            session.tokens.clone()
        };
        let mut tokens = tokens.lock().await;
        if now < tokens.expires - RENEW_SECONDS {
            return Ok(tokens.access.clone());
        }
        let Some(refresh) = tokens.refresh.clone() else {
            // Nothing renews it: the session lasts as long as its access token.
            if now < tokens.expires {
                return Ok(tokens.access.clone());
            }
            self.end(id);
            return Err(Ended::SignedOut);
        };
        let metadata = self.provider.metadata(now).await.map_err(|refused| {
            tracing::warn!("sign-in: {refused}");
            Ended::Unavailable
        })?;
        let form = [("grant_type", "refresh_token"), ("refresh_token", &refresh)];
        match self.grant(&metadata, &form).await {
            Ok(Answer {
                access_token,
                refresh_token,
                expires_in: Some(expires_in),
                ..
            }) => {
                tokens.access = access_token;
                tokens.expires = now + expires_in;
                if refresh_token.is_some() {
                    tokens.refresh = refresh_token;
                }
                Ok(tokens.access.clone())
            }
            Ok(_) | Err(Grant::Refused(_)) => {
                self.end(id);
                Err(Ended::SignedOut)
            }
            Err(Grant::Unreachable(why)) => {
                tracing::warn!("sign-in: {why}");
                Err(Ended::Unavailable)
            }
        }
    }

    /// End a session; its ID token, for the provider's sign-out.
    pub(crate) fn end(&self, id: &str) -> Option<String> {
        lock(&self.state)
            .sessions
            .remove(id)
            .map(|session| session.id_token)
    }

    /// Where the browser goes after sign-out: the provider's end-session
    /// address when it has one, else the portal. Never an address from the request.
    pub(crate) async fn signed_out_at(&self, id_token: Option<&str>) -> String {
        let end = match self.provider.metadata(self.now()).await {
            Ok(metadata) => metadata.end_session_endpoint,
            Err(_) => None,
        };
        let (Some(id_token), Some(mut url)) = (id_token, end.and_then(|e| Url::parse(&e).ok()))
        else {
            return self.public_url.clone();
        };
        url.query_pairs_mut()
            .append_pair("id_token_hint", id_token)
            .append_pair("client_id", &self.client_id)
            .append_pair("post_logout_redirect_uri", &self.public_url);
        url.into()
    }

    /// The origin of the provider's end-session address, when one is known.
    /// Every response asks this, so the provider is not asked.
    pub(crate) fn signed_out_origin(&self) -> Option<String> {
        let metadata = self.provider.known()?;
        let end = Url::parse(&metadata.end_session_endpoint?).ok()?;
        Some(end.origin().ascii_serialization())
    }

    /// Take a logout token: every session of its `sid` is gone when this returns [OIDC BCL 1.0 §2.8].
    pub(crate) async fn logout(&self, token: &str) -> Result<(), String> {
        let now = self.now();
        let logout = self
            .provider
            .logout(token, now)
            .await
            .map_err(|refused| refused.to_string())?;
        let mut all = lock(&self.state);
        all.jti.retain(|_, seen| now - *seen <= JTI_SECONDS);
        if all.jti.contains_key(&logout.jti) {
            return Err("a logout token sent twice".into());
        }
        if all.jti.len() >= MOST {
            return Err("too many logout tokens to remember".into());
        }
        all.jti.insert(logout.jti, now);
        all.sessions.retain(|_, session| session.sid != logout.sid);
        Ok(())
    }

    /// Ask the token endpoint, as the confidential client.
    async fn grant(&self, metadata: &Metadata, form: &[(&str, &str)]) -> Result<Answer, Grant> {
        let unreachable = |e: reqwest::Error| Grant::Unreachable(e.without_url().to_string());
        let mut form = form.to_vec();
        // `client_secret_basic` is the default [OIDC Discovery 1.0 §3].
        let basic = metadata
            .token_endpoint_auth_methods_supported
            .as_ref()
            .is_none_or(|methods| methods.iter().any(|m| m == "client_secret_basic"));
        let mut request = self.provider.http().post(&metadata.token_endpoint);
        if basic {
            let credentials = format!(
                "{}:{}",
                form_encode(&self.client_id),
                form_encode(self.secret.expose())
            );
            request = request.header(
                "Authorization",
                format!("Basic {}", STANDARD.encode(credentials)),
            );
        } else {
            form.push(("client_id", &self.client_id));
            form.push(("client_secret", self.secret.expose()));
        }
        let mut answer = request
            .header("Accept", "application/json")
            .form(&form)
            .send()
            .await
            .map_err(unreachable)?;
        let status = answer.status();
        if status.is_client_error() {
            return Err(Grant::Refused(status.to_string()));
        }
        if !status.is_success() {
            return Err(Grant::Unreachable(format!(
                "the token endpoint answered {status}"
            )));
        }
        let mut body = Vec::new();
        while let Some(chunk) = answer.chunk().await.map_err(unreachable)? {
            if body.len() + chunk.len() > MAX_ANSWER {
                return Err(Grant::Unreachable(
                    "the token answer is larger than 256 KiB".into(),
                ));
            }
            body.extend_from_slice(&chunk);
        }
        // The body holds tokens: a parse error names its place, never its text.
        serde_json::from_slice(&body)
            .map_err(|e| Grant::Unreachable(format!("the token answer: {:?}", e.classify())))
    }
}
