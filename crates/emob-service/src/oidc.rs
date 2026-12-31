//! The tokens of the `OpenID` Connect providers customers and staff sign in at.
//!
//! [`Provider`] reads the provider's discovery document and keys and checks
//! what it signed: an access token ([`Provider::access`], in every daemon), an ID
//! token ([`Provider::id`]) and a logout token ([`Provider::logout`], both for
//! [`crate::session`]). Signatures are asymmetric only, and every instant is an argument.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::jwk::{AlgorithmParameters, Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Header, Validation};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use sha2::{Digest as _, Sha256};

use crate::estate::SignIn;
use crate::webhook::secure_target;

/// How long the discovery document and the keys are kept.
pub const CACHE_SECONDS: i64 = 3600;
/// The least time between two fetches of the keys for a key id nobody holds.
pub const REFETCH_SECONDS: i64 = 60;
/// How long an unreachable provider is not asked again. A failure is stamped
/// with the instant its caller began, so this outlasts the 10 s a fetch may take.
const BACKOFF_SECONDS: i64 = 15;
/// Clock skew allowed between this host and the provider.
const LEEWAY: i64 = 60;
/// A logout token's `iat` is taken at most this old [OIDC BCL 1.0 §2.6].
const LOGOUT_AGE: i64 = 120;
/// The longest answer read from the provider.
const MAX_ANSWER: usize = 256 * 1024;
/// The member of `events` that makes a token a logout token [OIDC BCL 1.0 §2.4].
const LOGOUT_EVENT: &str = "http://schemas.openid.net/event/backchannel-logout";

/// Why a token is not taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refused {
    /// The provider did not answer, or answered something unusable.
    #[error("the identity provider: {0}")]
    Provider(String),
    /// The token is not one this provider issued for this use.
    #[error("the token: {0}")]
    Token(String),
}

fn token(why: impl Into<String>) -> Refused {
    Refused::Token(why.into())
}

/// What the provider publishes at `/.well-known/openid-configuration`.
#[derive(Debug, Clone, Deserialize)]
pub struct Metadata {
    issuer: String,
    /// Where the browser is sent to sign in.
    pub authorization_endpoint: String,
    /// Where a code or a refresh token is exchanged.
    pub token_endpoint: String,
    jwks_uri: String,
    /// Where the browser is sent to sign out, if the provider offers it.
    #[serde(default)]
    pub end_session_endpoint: Option<String>,
    /// How the client may authenticate; absent means `client_secret_basic`.
    #[serde(default)]
    pub token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    /// The authorization response names its issuer [RFC 9207 §3].
    #[serde(default)]
    pub authorization_response_iss_parameter_supported: bool,
}

#[derive(Default)]
struct Cache {
    metadata: Option<(Metadata, i64)>,
    keys: Option<(JwkSet, i64)>,
    /// When the keys were last asked for, answered or not.
    asked: Option<i64>,
    /// The last failure, answered again without asking for a few seconds.
    failed: Option<(Refused, i64)>,
}

impl Cache {
    /// The last failure, while the provider is not asked again.
    fn backed_off(&self, now: i64) -> Option<Refused> {
        self.failed
            .as_ref()
            .filter(|(_, at)| (0..BACKOFF_SECONDS).contains(&(now - at)))
            .map(|(refused, _)| refused.clone())
    }
}

/// What a verified access token says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    /// [`subject`] of the token's issuer and `sub`: the person, or the agent.
    pub subject: String,
    /// When the token expires, in Unix seconds.
    pub expires: i64,
    /// The client it was issued to [RFC 9068 §2.2].
    pub client: Option<String>,
    claims: serde_json::Map<String, serde_json::Value>,
}

impl Access {
    /// The texts under `claim`: a string or a list of them. The claim is taken
    /// by its exact name, else as a path (`realm_access.roles`).
    #[must_use]
    pub fn values(&self, claim: &str) -> Vec<&str> {
        let found = self.claims.get(claim).or_else(|| {
            let mut parts = claim.split('.');
            let first = self.claims.get(parts.next()?)?;
            parts.try_fold(first, |value, part| value.get(part))
        });
        match found {
            Some(serde_json::Value::String(one)) => vec![one],
            Some(serde_json::Value::Array(many)) => {
                many.iter().filter_map(serde_json::Value::as_str).collect()
            }
            _ => Vec::new(),
        }
    }
}

/// What a verified ID token says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    /// [`subject`] of the token's issuer and `sub`.
    pub subject: String,
    /// The provider's session, which a logout token names.
    pub sid: String,
    /// What the person is called, when the provider says so (`profile`).
    pub name: Option<String>,
}

/// What a verified logout token says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Logout {
    /// The provider's session that ended.
    pub sid: String,
    /// The token's id, taken once.
    pub jti: String,
}

/// How a person is named everywhere: `base64url(sha256(iss ‖ 0x00 ‖ sub))`, 43 characters.
///
/// Journals, grants and the desk hold this; the pair itself is kept nowhere.
#[must_use]
pub fn subject(issuer: &str, sub: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(issuer.as_bytes());
    hash.update([0]);
    hash.update(sub.as_bytes());
    URL_SAFE_NO_PAD.encode(hash.finalize())
}

/// The configured provider and what was last read from it.
pub struct Provider {
    issuer: String,
    client_id: String,
    audience: String,
    http: reqwest::Client,
    cache: tokio::sync::Mutex<Cache>,
    /// The document last read, for [`Self::known`]: never behind a fetch.
    known: std::sync::RwLock<Option<Metadata>>,
}

impl core::fmt::Debug for Provider {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Provider")
            .field("issuer", &self.issuer)
            .finish_non_exhaustive()
    }
}

impl Provider {
    /// The provider a `sign_in` section names. Nothing is fetched yet.
    ///
    /// # Panics
    /// When the TLS backend cannot start, which a build with its features never does.
    #[must_use]
    pub fn new(sign_in: &SignIn) -> Self {
        // No redirect is followed: a discovery document or key set served from
        // elsewhere is not the issuer's.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .no_proxy()
            .build()
            .expect("the HTTP client builds");
        Self {
            issuer: sign_in.issuer.clone(),
            client_id: sign_in.client_id.clone(),
            audience: sign_in.audience.clone(),
            http,
            cache: tokio::sync::Mutex::new(Cache::default()),
            known: std::sync::RwLock::default(),
        }
    }

    /// The configured issuer.
    #[must_use]
    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    /// The client that asks the provider: no redirects, 5 s to connect, 10 s in all.
    #[must_use]
    pub const fn http(&self) -> &reqwest::Client {
        &self.http
    }

    async fn fetch<T: DeserializeOwned>(&self, url: &str) -> Result<T, Refused> {
        let unusable = |why: String| Refused::Provider(format!("{url}: {why}"));
        let mut answer = self
            .http
            .get(url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| unusable(e.without_url().to_string()))?;
        if !answer.status().is_success() {
            return Err(unusable(format!("answered {}", answer.status())));
        }
        let mut body = Vec::new();
        while let Some(chunk) = answer
            .chunk()
            .await
            .map_err(|e| unusable(e.without_url().to_string()))?
        {
            if body.len() + chunk.len() > MAX_ANSWER {
                return Err(unusable("the answer is larger than 256 KiB".into()));
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|e| unusable(e.to_string()))
    }

    async fn metadata_in(&self, cache: &mut Cache, now: i64) -> Result<Metadata, Refused> {
        if let Some((metadata, at)) = &cache.metadata
            && now - at < CACHE_SECONDS
        {
            return Ok(metadata.clone());
        }
        if let Some(refused) = cache.backed_off(now) {
            return Err(refused);
        }
        let read = self.discover().await;
        match &read {
            Ok(metadata) => {
                cache.metadata = Some((metadata.clone(), now));
                cache.failed = None;
                *self
                    .known
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(metadata.clone());
            }
            Err(refused) => cache.failed = Some((refused.clone(), now)),
        }
        read
    }

    async fn discover(&self) -> Result<Metadata, Refused> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.issuer.trim_end_matches('/')
        );
        let metadata: Metadata = self.fetch(&url).await?;
        if metadata.issuer != self.issuer {
            return Err(Refused::Provider(format!(
                "the discovery document names the issuer {:?}, configured is {:?}",
                metadata.issuer, self.issuer
            )));
        }
        let endpoints = [
            Some(&metadata.authorization_endpoint),
            Some(&metadata.token_endpoint),
            Some(&metadata.jwks_uri),
            metadata.end_session_endpoint.as_ref(),
        ];
        for endpoint in endpoints.into_iter().flatten() {
            if !secure_target(endpoint) {
                return Err(Refused::Provider(format!(
                    "the endpoint {endpoint:?} is not https"
                )));
            }
        }
        if !metadata
            .code_challenge_methods_supported
            .iter()
            .any(|method| method == "S256")
        {
            return Err(Refused::Provider(
                "the provider does not offer PKCE with S256 [RFC 7636]".into(),
            ));
        }
        Ok(metadata)
    }

    /// The provider's discovery document, read at most once an hour.
    ///
    /// # Errors
    /// [`Refused::Provider`] when it cannot be read, names another issuer, an
    /// endpoint over plain http outside loopback, or no PKCE with `S256`.
    pub async fn metadata(&self, now: i64) -> Result<Metadata, Refused> {
        let mut cache = self.cache.lock().await;
        self.metadata_in(&mut cache, now).await
    }

    /// An access token for the client itself [RFC 6749 §4.4], and when it
    /// expires in Unix seconds: how `agentd` signs an agent in.
    ///
    /// # Errors
    /// [`Refused::Provider`] when the provider cannot be asked, refuses the
    /// client or answers no bearer token.
    pub async fn client_credentials(
        &self,
        secret: &crate::config::Secret,
        now: i64,
    ) -> Result<(crate::config::Secret, i64), Refused> {
        #[derive(Deserialize)]
        struct Granted {
            access_token: String,
            token_type: String,
            #[serde(default)]
            expires_in: Option<i64>,
        }
        let metadata = self.metadata(now).await?;
        let unusable =
            |why: String| Refused::Provider(format!("{}: {why}", metadata.token_endpoint));
        // `client_secret_basic` is the default [OIDC Discovery 1.0 §3].
        let basic = metadata
            .token_endpoint_auth_methods_supported
            .as_ref()
            .is_none_or(|methods| methods.iter().any(|m| m == "client_secret_basic"));
        // Some providers take the audience from the request, the others ignore it.
        let mut form = vec![
            ("grant_type", "client_credentials"),
            ("audience", self.audience.as_str()),
        ];
        let mut request = self.http.post(&metadata.token_endpoint);
        if basic {
            let encode = crate::session::form_encode;
            let pair = format!("{}:{}", encode(&self.client_id), encode(secret.expose()));
            let pair = base64::engine::general_purpose::STANDARD.encode(pair);
            request = request.header("Authorization", format!("Basic {pair}"));
        } else {
            form.push(("client_id", &self.client_id));
            form.push(("client_secret", secret.expose()));
        }
        let mut answer = request
            .header("Accept", "application/json")
            .form(&form)
            .send()
            .await
            .map_err(|e| unusable(e.without_url().to_string()))?;
        if !answer.status().is_success() {
            return Err(unusable(format!("answered {}", answer.status())));
        }
        let mut body = Vec::new();
        while let Some(chunk) = answer
            .chunk()
            .await
            .map_err(|e| unusable(e.without_url().to_string()))?
        {
            if body.len() + chunk.len() > MAX_ANSWER {
                return Err(unusable("the answer is larger than 256 KiB".into()));
            }
            body.extend_from_slice(&chunk);
        }
        // The body holds a token: a parse error names its place, never its text.
        let granted: Granted = serde_json::from_slice(&body)
            .map_err(|e| unusable(format!("the token answer: {:?}", e.classify())))?;
        if !granted.token_type.eq_ignore_ascii_case("bearer") {
            return Err(unusable("the token is no bearer token".into()));
        }
        // Without a lifetime it is used once [RFC 6749 §5.1].
        let expires = now + granted.expires_in.unwrap_or(0).clamp(0, 86_400);
        Ok((crate::config::Secret::new(granted.access_token), expires))
    }

    /// The discovery document as it was last read; the provider is not asked.
    #[must_use]
    pub fn known(&self) -> Option<Metadata> {
        self.known
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Read the keys, unless the provider just failed.
    async fn read_keys(&self, cache: &mut Cache, uri: &str, now: i64) -> Result<(), Refused> {
        if let Some(refused) = cache.backed_off(now) {
            return Err(refused);
        }
        cache.asked = Some(now);
        match self.fetch(uri).await {
            Ok(keys) => {
                cache.keys = Some((keys, now));
                cache.failed = None;
                Ok(())
            }
            Err(refused) => {
                cache.failed = Some((refused.clone(), now));
                Err(refused)
            }
        }
    }

    /// The key a token's header names. An unknown key id fetches the keys
    /// again, at most once a minute; a key the cache holds answers meanwhile.
    async fn key(&self, header: &Header, now: i64) -> Result<DecodingKey, Refused> {
        let mut cache = self.cache.lock().await;
        let metadata = self.metadata_in(&mut cache, now).await?;
        let stale = cache
            .keys
            .as_ref()
            .is_none_or(|(_, at)| now - at >= CACHE_SECONDS);
        if stale {
            // Past its life the cache answers nothing: a withdrawn key is not trusted on.
            cache.keys = None;
            self.read_keys(&mut cache, &metadata.jwks_uri, now).await?;
        }
        if let Some(key) = cache.keys.as_ref().and_then(|(keys, _)| pick(keys, header)) {
            return key;
        }
        if cache.asked.is_none_or(|at| now - at >= REFETCH_SECONDS) {
            self.read_keys(&mut cache, &metadata.jwks_uri, now).await?;
            if let Some(key) = cache.keys.as_ref().and_then(|(keys, _)| pick(keys, header)) {
                return key;
            }
        }
        Err(token(format!("no published key for {:?}", header.kid)))
    }

    /// The header and claims of a token this provider signed.
    async fn verified(&self, text: &str, now: i64) -> Result<(Header, Claims), Refused> {
        let header = jsonwebtoken::decode_header(text).map_err(|e| token(e.to_string()))?;
        if !asymmetric(header.alg) {
            return Err(token(format!(
                "the algorithm {:?} is not allowed",
                header.alg
            )));
        }
        let key = self.key(&header, now).await?;
        let mut validation = Validation::new(header.alg);
        // The claims are checked below, against the clock the caller gives.
        validation.validate_exp = false;
        validation.validate_nbf = false;
        validation.validate_aud = false;
        validation.required_spec_claims.clear();
        let claims = jsonwebtoken::decode::<Claims>(text, &key, &validation)
            .map_err(|e| token(e.to_string()))?
            .claims;
        if claims.iss != self.issuer {
            return Err(token("another issuer"));
        }
        Ok((header, claims))
    }

    /// Check an access token: type `at+jwt`, signature, issuer, the estate's
    /// audience and expiry [RFC 9068 §4].
    ///
    /// # Errors
    /// [`Refused::Token`] with the check that failed; [`Refused::Provider`]
    /// when the keys cannot be read.
    pub async fn access(&self, text: &str, now: i64) -> Result<Access, Refused> {
        let (header, claims) = self.verified(text, now).await?;
        if kind(&header) != Some("at+jwt") {
            return Err(token(
                "not an access token: its typ is not at+jwt [RFC 9068 §2.1]; Keycloak sets it with the \
                 client's \"Use \\\"at+jwt\\\" as access token header type\"",
            ));
        }
        if !claims.aud.all().contains(&self.audience) {
            return Err(token("another audience"));
        }
        let expires = claims.unexpired(now)?;
        Ok(Access {
            subject: subject(&self.issuer, claims.sub()?),
            expires,
            client: claims.client_id.or(claims.azp),
            claims: claims.rest,
        })
    }

    /// Check the ID token of a sign-in begun with `nonce` [OIDC Core 1.0 §3.1.3.7].
    ///
    /// # Errors
    /// As [`Self::access`]; a token without `sid` is refused, because no
    /// logout token could end its session.
    pub async fn id(&self, text: &str, nonce: &str, now: i64) -> Result<Login, Refused> {
        let (header, claims) = self.verified(text, now).await?;
        if !matches!(kind(&header), None | Some("jwt")) {
            return Err(token("not an ID token"));
        }
        self.for_client(&claims)?;
        claims.unexpired(now)?;
        if claims.nonce.as_ref().and_then(|n| n.as_str()) != Some(nonce) {
            return Err(token("another nonce"));
        }
        let subject = subject(&self.issuer, claims.sub()?);
        let name = ["name", "preferred_username"]
            .iter()
            .find_map(|claim| claims.rest.get(*claim)?.as_str())
            .map(called)
            .filter(|name| !name.is_empty());
        let sid = claims.sid.ok_or_else(|| token("no sid"))?;
        Ok(Login { subject, sid, name })
    }

    /// Check a logout token [OIDC BCL 1.0 §2.6].
    ///
    /// # Errors
    /// As [`Self::access`]; also a token with a `nonce`, without the logout
    /// event, `sid` or `jti`, or whose `iat` is older than 120 s or more than
    /// 60 s ahead.
    pub async fn logout(&self, text: &str, now: i64) -> Result<Logout, Refused> {
        let (header, claims) = self.verified(text, now).await?;
        if !matches!(kind(&header), None | Some("jwt" | "logout+jwt")) {
            return Err(token("not a logout token"));
        }
        self.for_client(&claims)?;
        if claims.nonce.is_some() {
            return Err(token("a logout token carries no nonce"));
        }
        if !claims
            .events
            .as_ref()
            .and_then(|events| events.get(LOGOUT_EVENT))
            .is_some_and(serde_json::Value::is_object)
        {
            return Err(token("no logout event"));
        }
        match claims.iat {
            Some(iat) if (now - LOGOUT_AGE..=now + LEEWAY).contains(&iat) => {}
            _ => return Err(token("not issued just now")),
        }
        if claims.exp.is_some() {
            claims.unexpired(now)?;
        }
        Ok(Logout {
            sid: claims.sid.ok_or_else(|| token("no sid"))?,
            jti: claims.jti.ok_or_else(|| token("no jti"))?,
        })
    }

    /// The token is for the portal's client, and for nobody beside it.
    fn for_client(&self, claims: &Claims) -> Result<(), Refused> {
        let audiences = claims.aud.all();
        if !audiences.contains(&self.client_id) {
            return Err(token("another audience"));
        }
        if (audiences.len() > 1 || claims.azp.is_some())
            && claims.azp.as_deref() != Some(&self.client_id)
        {
            return Err(token("another authorized party"));
        }
        Ok(())
    }
}

/// A name as it is shown: one line, 80 characters at most.
fn called(name: &str) -> String {
    let line: String = name.chars().filter(|c| !c.is_control()).take(80).collect();
    line.trim().to_owned()
}

/// The `typ` of a token, lower case and without `application/` [RFC 9068 §2.1].
fn kind(header: &Header) -> Option<&'static str> {
    let typ = header.typ.as_deref()?.to_ascii_lowercase();
    Some(match typ.strip_prefix("application/").unwrap_or(&typ) {
        "at+jwt" => "at+jwt",
        "logout+jwt" => "logout+jwt",
        "jwt" => "jwt",
        _ => "other",
    })
}

/// Asymmetric only: no `none`, and no shared secret keyed with a public key.
const fn asymmetric(alg: Algorithm) -> bool {
    matches!(
        alg,
        Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512
            | Algorithm::ES256
            | Algorithm::ES384
            | Algorithm::EdDSA
    )
}

/// The one published key a header can name: by key id, of the header's
/// algorithm and key type, never a shared secret.
fn pick(keys: &JwkSet, header: &Header) -> Option<Result<DecodingKey, Refused>> {
    let fits = |jwk: &&Jwk| {
        let family = matches!(
            (&jwk.algorithm, header.alg),
            (
                AlgorithmParameters::RSA(_),
                Algorithm::RS256
                    | Algorithm::RS384
                    | Algorithm::RS512
                    | Algorithm::PS256
                    | Algorithm::PS384
                    | Algorithm::PS512
            ) | (
                AlgorithmParameters::EllipticCurve(_),
                Algorithm::ES256 | Algorithm::ES384
            ) | (AlgorithmParameters::OctetKeyPair(_), Algorithm::EdDSA)
        );
        let alg = jwk.common.key_algorithm.is_none_or(|a| {
            a.to_string()
                .parse::<Algorithm>()
                .is_ok_and(|a| a == header.alg)
        });
        let kid = header
            .kid
            .as_deref()
            .is_none_or(|kid| jwk.common.key_id.as_deref() == Some(kid));
        family && alg && kid
    };
    let mut candidates = keys.keys.iter().filter(fits);
    let key = candidates.next()?;
    if header.kid.is_none() && candidates.next().is_some() {
        return Some(Err(token("several keys fit a token without a key id")));
    }
    Some(DecodingKey::from_jwk(key).map_err(|e| token(e.to_string())))
}

#[derive(Debug, Deserialize)]
struct Claims {
    iss: String,
    #[serde(default)]
    sub: Option<String>,
    aud: Audience,
    #[serde(default)]
    exp: Option<i64>,
    #[serde(default)]
    iat: Option<i64>,
    #[serde(default)]
    nonce: Option<serde_json::Value>,
    #[serde(default)]
    azp: Option<String>,
    #[serde(default)]
    sid: Option<String>,
    #[serde(default)]
    jti: Option<String>,
    #[serde(default)]
    client_id: Option<String>,
    #[serde(default)]
    events: Option<serde_json::Map<String, serde_json::Value>>,
    /// Everything else: the roles, under the name the estate gives.
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

impl Claims {
    fn unexpired(&self, now: i64) -> Result<i64, Refused> {
        match self.exp {
            Some(exp) if exp + LEEWAY > now => Ok(exp),
            Some(_) => Err(token("expired")),
            None => Err(token("no expiry")),
        }
    }

    /// A subject the hash can take: the separator of [`subject`] is a NUL.
    fn sub(&self) -> Result<&str, Refused> {
        match self.sub.as_deref() {
            Some(sub)
                if !sub.is_empty() && sub.len() <= 255 && !sub.chars().any(char::is_control) =>
            {
                Ok(sub)
            }
            _ => Err(token("no usable subject")),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

impl Audience {
    fn all(&self) -> &[String] {
        match self {
            Self::One(one) => core::slice::from_ref(one),
            Self::Many(many) => many,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair};
    use axum::extract::State;
    use axum::http::{StatusCode, header};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;
    use axum::{Json, Router};
    use jsonwebtoken::EncodingKey;
    use serde_json::{Value, json};

    use super::*;

    const NOW: i64 = 1_800_000_000;
    const CLIENT: &str = "emob-portal";
    const AUDIENCE: &str = "https://emob.example/customer";

    fn key() -> EncodingKey {
        let pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING).unwrap();
        EncodingKey::from_ec_der(pair.to_pkcs8v1().unwrap().as_ref())
    }

    fn published(key: &EncodingKey, kid: &str) -> Jwk {
        let mut jwk = Jwk::from_encoding_key(key, Algorithm::ES256).unwrap();
        jwk.common.key_id = Some(kid.into());
        jwk
    }

    /// A provider on loopback whose answers a test changes.
    struct Idp {
        issuer: String,
        key: EncodingKey,
        /// A second key the provider never publishes: what a forger holds.
        forger: EncodingKey,
        discovery: Mutex<Value>,
        keys: Mutex<Vec<Jwk>>,
        key_reads: AtomicU32,
        /// Answer the keys with a 500.
        keys_fail: Mutex<bool>,
        /// Answer discovery with a redirect to the document.
        redirects: Mutex<bool>,
    }

    impl Idp {
        async fn start() -> (Arc<Self>, Provider) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let issuer = format!("http://{}", listener.local_addr().unwrap());
            let key = key();
            let idp = Arc::new(Self {
                discovery: Mutex::new(json!({
                    "issuer": issuer,
                    "authorization_endpoint": format!("{issuer}/authorize"),
                    "token_endpoint": format!("{issuer}/token"),
                    "jwks_uri": format!("{issuer}/keys"),
                    "code_challenge_methods_supported": ["S256"],
                })),
                keys: Mutex::new(vec![published(&key, "key-1")]),
                key,
                forger: self::key(),
                key_reads: AtomicU32::new(0),
                keys_fail: Mutex::new(false),
                redirects: Mutex::new(false),
                issuer: issuer.clone(),
            });
            let app = Router::new()
                .route("/.well-known/openid-configuration", get(discovery))
                .route("/elsewhere", get(document))
                .route("/keys", get(keys))
                .with_state(idp.clone());
            tokio::spawn(async move { axum::serve(listener, app).await });
            let sign_in: SignIn = toml::from_str(&format!(
                "issuer = {issuer:?}\nclient_id = {CLIENT:?}\nclient_secret_env = \"SECRET\"\naudience = {AUDIENCE:?}\n"
            ))
            .unwrap();
            (idp, Provider::new(&sign_in))
        }

        fn discovery(&self, change: impl FnOnce(&mut Value)) {
            change(&mut self.discovery.lock().unwrap());
        }

        fn sign(&self, typ: Option<&str>, claims: &Value) -> String {
            signed(&self.key, Algorithm::ES256, "key-1", typ, claims)
        }

        fn access(&self, change: impl FnOnce(&mut Value)) -> String {
            let mut claims = json!({
                "iss": self.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 300,
                "iat": NOW, "client_id": CLIENT, "jti": "a-1",
            });
            change(&mut claims);
            self.sign(Some("at+jwt"), &claims)
        }

        fn id(&self, change: impl FnOnce(&mut Value)) -> String {
            let mut claims = json!({
                "iss": self.issuer, "sub": "erika", "aud": CLIENT, "exp": NOW + 300,
                "iat": NOW, "nonce": "n-1", "sid": "s-1",
            });
            change(&mut claims);
            self.sign(Some("JWT"), &claims)
        }

        fn logout(&self, change: impl FnOnce(&mut Value)) -> String {
            let mut claims = json!({
                "iss": self.issuer, "aud": CLIENT, "iat": NOW, "exp": NOW + 120, "jti": "l-1",
                "sid": "s-1", "events": { LOGOUT_EVENT: {} },
            });
            change(&mut claims);
            self.sign(Some("logout+jwt"), &claims)
        }
    }

    fn signed(
        key: &EncodingKey,
        alg: Algorithm,
        kid: &str,
        typ: Option<&str>,
        claims: &Value,
    ) -> String {
        let mut header = Header::new(alg);
        header.typ = typ.map(str::to_owned);
        header.kid = Some(kid.into());
        jsonwebtoken::encode(&header, claims, key).unwrap()
    }

    async fn discovery(State(idp): State<Arc<Idp>>) -> Response {
        if *idp.redirects.lock().unwrap() {
            return (StatusCode::FOUND, [(header::LOCATION, "/elsewhere")]).into_response();
        }
        document(State(idp)).await.into_response()
    }

    async fn document(State(idp): State<Arc<Idp>>) -> Json<Value> {
        Json(idp.discovery.lock().unwrap().clone())
    }

    async fn keys(State(idp): State<Arc<Idp>>) -> Response {
        idp.key_reads.fetch_add(1, Ordering::SeqCst);
        if *idp.keys_fail.lock().unwrap() {
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
        Json(json!({ "keys": *idp.keys.lock().unwrap() })).into_response()
    }

    fn why(refused: Result<impl core::fmt::Debug, Refused>) -> String {
        match refused.unwrap_err() {
            Refused::Token(why) => why,
            Refused::Provider(why) => panic!("the provider was refused: {why}"),
        }
    }

    #[test]
    fn a_subject_is_the_hash_of_issuer_and_sub() {
        let one = subject("https://id.example", "erika");
        assert_eq!(one.len(), 43);
        assert_eq!(one, subject("https://id.example", "erika"));
        assert_ne!(one, subject("https://id.example", "erikb"));
        // The separator keeps the two halves apart.
        assert_ne!(
            subject("https://id.example", "a"),
            subject("https://id.examplea", "")
        );
        assert!(!one.contains("erika"));
    }

    #[tokio::test]
    async fn an_access_token_names_its_person() {
        let (idp, provider) = Idp::start().await;
        let person = provider.access(&idp.access(|_| {}), NOW).await.unwrap();
        assert_eq!(person.subject, subject(&idp.issuer, "erika"));
        assert_eq!(person.expires, NOW + 300);
        let many = idp.access(|c| c["aud"] = json!(["https://other.example", AUDIENCE]));
        provider.access(&many, NOW).await.unwrap();
    }

    #[tokio::test]
    async fn an_access_token_is_checked_claim_by_claim() {
        let (idp, provider) = Idp::start().await;
        for (change, expected) in [
            (json!({ "iss": "https://other.example" }), "another issuer"),
            (
                json!({ "aud": "https://other.example" }),
                "another audience",
            ),
            // The client's own id is the ID token's audience, never the access token's.
            (json!({ "aud": CLIENT }), "another audience"),
            (json!({ "exp": NOW - 61 }), "expired"),
            (json!({ "exp": null }), "no expiry"),
            (json!({ "sub": "eri\u{0}ka" }), "no usable subject"),
            (json!({ "sub": "" }), "no usable subject"),
            (json!({ "sub": null }), "no usable subject"),
        ] {
            let text = idp.access(|claims| {
                for (name, value) in change.as_object().unwrap() {
                    claims[name] = value.clone();
                }
            });
            assert_eq!(why(provider.access(&text, NOW).await), expected, "{change}");
        }
        // The same token is taken until it expires, and not after.
        let text = idp.access(|_| {});
        provider.access(&text, NOW + 300).await.unwrap();
        assert_eq!(why(provider.access(&text, NOW + 361).await), "expired");
    }

    #[tokio::test]
    async fn an_id_token_and_a_logout_token_are_no_bearer() {
        let (idp, provider) = Idp::start().await;
        // Both carry the estate's audience here, so only the type refuses them.
        let id = idp.id(|c| c["aud"] = json!(AUDIENCE));
        let logout = idp.logout(|c| c["aud"] = json!(AUDIENCE));
        let untyped = idp.sign(
            None,
            &json!({ "iss": idp.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 300 }),
        );
        for text in [id, logout, untyped] {
            assert!(why(provider.access(&text, NOW).await).contains("typ is not at+jwt"));
        }
        // And an access token is no ID token and no logout token.
        let access = idp.access(|c| {
            c["aud"] = json!(CLIENT);
            c["nonce"] = json!("n-1");
            c["sid"] = json!("s-1");
            c["events"] = json!({ LOGOUT_EVENT: {} });
        });
        assert_eq!(
            why(provider.id(&access, "n-1", NOW).await),
            "not an ID token"
        );
        assert_eq!(
            why(provider.logout(&access, NOW).await),
            "not a logout token"
        );
        let typed = idp.sign(
            Some("application/at+jwt"),
            &json!({ "iss": idp.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 300 }),
        );
        provider.access(&typed, NOW).await.unwrap();
    }

    #[tokio::test]
    async fn only_an_asymmetric_signature_of_a_published_key_counts() {
        let (idp, provider) = Idp::start().await;
        let claims =
            json!({ "iss": idp.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 300 });

        // `none`: an unsigned token in the same shape.
        let part = |v: &Value| URL_SAFE_NO_PAD.encode(serde_json::to_vec(v).unwrap());
        let none = format!(
            "{}.{}.",
            part(&json!({ "alg": "none", "typ": "at+jwt", "kid": "key-1" })),
            part(&claims)
        );
        assert!(matches!(
            provider.access(&none, NOW).await,
            Err(Refused::Token(_))
        ));

        // HS256 keyed with the published key, as a confused verifier would take it.
        let public = serde_json::to_vec(&idp.keys.lock().unwrap()[0]).unwrap();
        let shared = EncodingKey::from_secret(&public).unwrap();
        let hs = signed(&shared, Algorithm::HS256, "key-1", Some("at+jwt"), &claims);
        assert!(why(provider.access(&hs, NOW).await).contains("not allowed"));

        // The forger's own key, under the published key's id and under its own.
        let same_kid = signed(
            &idp.forger,
            Algorithm::ES256,
            "key-1",
            Some("at+jwt"),
            &claims,
        );
        assert!(matches!(
            provider.access(&same_kid, NOW).await,
            Err(Refused::Token(_))
        ));
        let own_kid = signed(
            &idp.forger,
            Algorithm::ES256,
            "key-9",
            Some("at+jwt"),
            &claims,
        );
        assert!(why(provider.access(&own_kid, NOW).await).contains("no published key"));

        // A changed payload under a genuine signature.
        let genuine = idp.access(|_| {});
        let mut parts: Vec<&str> = genuine.split('.').collect();
        let forged = part(
            &json!({ "iss": idp.issuer, "sub": "someone-else", "aud": AUDIENCE, "exp": NOW + 300 }),
        );
        parts[1] = &forged;
        assert!(matches!(
            provider.access(&parts.join("."), NOW).await,
            Err(Refused::Token(_))
        ));
        assert!(matches!(
            provider.access("not a token", NOW).await,
            Err(Refused::Token(_))
        ));
    }

    #[tokio::test]
    async fn a_symmetric_published_key_is_never_picked() {
        let (idp, provider) = Idp::start().await;
        let secret = EncodingKey::from_secret(b"0123456789abcdef0123456789abcdef").unwrap();
        let mut octet = Jwk::from_encoding_key(&secret, Algorithm::HS256).unwrap();
        octet.common.key_id = Some("key-1".into());
        octet.common.key_algorithm = None;
        // The shared secret is the only key the provider publishes under that id.
        *idp.keys.lock().unwrap() = vec![octet];
        let claims =
            json!({ "iss": idp.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 300 });
        let hs = signed(&secret, Algorithm::HS256, "key-1", Some("at+jwt"), &claims);
        assert!(why(provider.access(&hs, NOW).await).contains("not allowed"));
        let es = signed(
            &idp.forger,
            Algorithm::ES256,
            "key-1",
            Some("at+jwt"),
            &claims,
        );
        assert!(why(provider.access(&es, NOW).await).contains("no published key"));
    }

    #[tokio::test]
    async fn an_id_token_is_for_this_client_and_this_sign_in() {
        let (idp, provider) = Idp::start().await;
        let login = provider.id(&idp.id(|_| {}), "n-1", NOW).await.unwrap();
        assert_eq!(login.subject, subject(&idp.issuer, "erika"));
        assert_eq!(login.sid, "s-1");
        for (change, expected) in [
            (json!({ "iss": "https://other.example" }), "another issuer"),
            (json!({ "aud": "another-client" }), "another audience"),
            (
                json!({ "aud": [CLIENT, "another-client"] }),
                "another authorized party",
            ),
            (
                json!({ "azp": "another-client" }),
                "another authorized party",
            ),
            (json!({ "exp": NOW - 61 }), "expired"),
            (json!({ "nonce": "n-2" }), "another nonce"),
            (json!({ "nonce": null }), "another nonce"),
            (json!({ "sub": "a\u{0}b" }), "no usable subject"),
            (json!({ "sid": null }), "no sid"),
        ] {
            let text = idp.id(|claims| {
                for (name, value) in change.as_object().unwrap() {
                    claims[name] = value.clone();
                }
            });
            assert_eq!(
                why(provider.id(&text, "n-1", NOW).await),
                expected,
                "{change}"
            );
        }
    }

    #[tokio::test]
    async fn a_logout_token_is_fresh_and_says_logout() {
        let (idp, provider) = Idp::start().await;
        let logout = provider.logout(&idp.logout(|_| {}), NOW).await.unwrap();
        assert_eq!((logout.sid.as_str(), logout.jti.as_str()), ("s-1", "l-1"));
        provider
            .logout(&idp.logout(|c| c["iat"] = json!(NOW - 120)), NOW)
            .await
            .unwrap();
        provider
            .logout(&idp.logout(|c| c["iat"] = json!(NOW + 60)), NOW)
            .await
            .unwrap();
        for (change, expected) in [
            (json!({ "iss": "https://other.example" }), "another issuer"),
            (json!({ "aud": "another-client" }), "another audience"),
            (json!({ "nonce": "n-1" }), "a logout token carries no nonce"),
            (json!({ "events": null }), "no logout event"),
            (
                json!({ "events": { "https://other.example/event": {} } }),
                "no logout event",
            ),
            (json!({ "iat": NOW - 121 }), "not issued just now"),
            (json!({ "iat": NOW + 61 }), "not issued just now"),
            (json!({ "iat": null }), "not issued just now"),
            (json!({ "sid": null }), "no sid"),
            (json!({ "jti": null }), "no jti"),
        ] {
            let text = idp.logout(|claims| {
                for (name, value) in change.as_object().unwrap() {
                    claims[name] = value.clone();
                }
            });
            assert_eq!(why(provider.logout(&text, NOW).await), expected, "{change}");
        }
        let forged = signed(
            &idp.forger,
            Algorithm::ES256,
            "key-1",
            Some("logout+jwt"),
            &json!({ "iss": idp.issuer, "aud": CLIENT, "iat": NOW, "jti": "l-2", "sid": "s-1", "events": { LOGOUT_EVENT: {} } }),
        );
        assert!(matches!(
            provider.logout(&forged, NOW).await,
            Err(Refused::Token(_))
        ));
    }

    #[tokio::test]
    async fn a_discovery_document_is_the_issuers_own() {
        for (change, expected) in [
            (
                json!({ "issuer": "https://other.example" }),
                "names the issuer",
            ),
            (
                json!({ "token_endpoint": "http://id.example/token" }),
                "is not https",
            ),
            (
                json!({ "jwks_uri": "http://id.example/keys" }),
                "is not https",
            ),
            (
                json!({ "end_session_endpoint": "http://id.example/logout" }),
                "is not https",
            ),
            (
                json!({ "code_challenge_methods_supported": ["plain"] }),
                "S256",
            ),
            (json!({ "code_challenge_methods_supported": null }), "S256"),
        ] {
            let (idp, provider) = Idp::start().await;
            idp.discovery(|document| {
                for (name, value) in change.as_object().unwrap() {
                    if value.is_null() {
                        document.as_object_mut().unwrap().remove(name);
                    } else {
                        document[name] = value.clone();
                    }
                }
            });
            let Err(Refused::Provider(why)) = provider.metadata(NOW).await else {
                panic!("{change} was taken");
            };
            assert!(why.contains(expected), "{change}: {why}");
            // No token is taken from a provider whose document is refused.
            assert!(matches!(
                provider.access(&idp.access(|_| {}), NOW).await,
                Err(Refused::Provider(_))
            ));
        }
    }

    #[tokio::test]
    async fn a_discovery_document_behind_a_redirect_is_refused() {
        let (idp, provider) = Idp::start().await;
        *idp.redirects.lock().unwrap() = true;
        let Err(Refused::Provider(why)) = provider.metadata(NOW).await else {
            panic!("a redirect was followed");
        };
        assert!(why.contains("302"), "{why}");
        // The failure is answered again for a few seconds, then the provider is asked anew.
        *idp.redirects.lock().unwrap() = false;
        assert!(provider.metadata(NOW + BACKOFF_SECONDS - 1).await.is_err());
        let metadata = provider.metadata(NOW + BACKOFF_SECONDS).await.unwrap();
        assert_eq!(metadata.token_endpoint, format!("{}/token", idp.issuer));
        assert!(metadata.end_session_endpoint.is_none());
    }

    #[tokio::test]
    async fn the_known_document_is_the_last_one_read_and_asks_nobody() {
        let (idp, provider) = Idp::start().await;
        assert!(provider.known().is_none());
        provider.metadata(NOW).await.unwrap();
        // The provider goes; what it said stays known.
        *idp.redirects.lock().unwrap() = true;
        assert!(provider.metadata(NOW + CACHE_SECONDS).await.is_err());
        let known = provider.known().unwrap();
        assert_eq!(known.token_endpoint, format!("{}/token", idp.issuer));
    }

    #[tokio::test]
    async fn failing_keys_are_asked_for_once_per_back_off() {
        let (idp, provider) = Idp::start().await;
        let reads = || idp.key_reads.load(Ordering::SeqCst);
        let text = idp.access(|_| {});
        *idp.keys_fail.lock().unwrap() = true;
        for second in 0..BACKOFF_SECONDS {
            assert!(matches!(
                provider.access(&text, NOW + second).await,
                Err(Refused::Provider(_))
            ));
        }
        assert_eq!(reads(), 1);
        assert!(provider.access(&text, NOW + BACKOFF_SECONDS).await.is_err());
        assert_eq!(reads(), 2);
        *idp.keys_fail.lock().unwrap() = false;
        provider
            .access(&text, NOW + 2 * BACKOFF_SECONDS)
            .await
            .unwrap();
        assert_eq!(reads(), 3);

        // An unknown key id while the keys fail: asked once, and the cached key answers.
        let unknown = signed(
            &idp.forger,
            Algorithm::ES256,
            "key-9",
            Some("at+jwt"),
            &json!({ "iss": idp.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 900 }),
        );
        *idp.keys_fail.lock().unwrap() = true;
        for second in 100..110 {
            assert!(provider.access(&unknown, NOW + second).await.is_err());
            provider.access(&text, NOW + second).await.unwrap();
        }
        assert_eq!(reads(), 4);
    }

    #[tokio::test]
    async fn an_unreachable_provider_is_the_providers_fault_not_the_tokens() {
        let (idp, _) = Idp::start().await;
        let text = idp.access(|_| {});
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let issuer = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let sign_in: SignIn = toml::from_str(&format!(
            "issuer = {issuer:?}\nclient_id = {CLIENT:?}\nclient_secret_env = \"SECRET\"\naudience = {AUDIENCE:?}\n"
        ))
        .unwrap();
        let provider = Provider::new(&sign_in);
        assert!(matches!(
            provider.access(&text, NOW).await,
            Err(Refused::Provider(_))
        ));
    }

    #[tokio::test]
    async fn the_keys_are_read_once_an_hour_and_once_a_minute_for_an_unknown_key() {
        let (idp, provider) = Idp::start().await;
        let reads = || idp.key_reads.load(Ordering::SeqCst);
        let known = idp.access(|_| {});
        let claims =
            json!({ "iss": idp.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 90_000 });
        let unknown = signed(
            &idp.forger,
            Algorithm::ES256,
            "key-9",
            Some("at+jwt"),
            &claims,
        );

        provider.access(&known, NOW).await.unwrap();
        provider.access(&known, NOW + 1).await.unwrap();
        assert_eq!(reads(), 1);

        // A stream of tokens under an unknown key id: one fetch a minute, and
        // the cached key answers all the while.
        for second in 2..60 {
            assert!(provider.access(&unknown, NOW + second).await.is_err());
            provider.access(&known, NOW + second).await.unwrap();
        }
        assert_eq!(reads(), 1);
        for second in 60..120 {
            assert!(provider.access(&unknown, NOW + second).await.is_err());
            provider.access(&known, NOW + second).await.unwrap();
        }
        assert_eq!(reads(), 2);

        // Rotation: the new key's first token is one fetch.
        let next = key();
        idp.keys.lock().unwrap().push(published(&next, "key-2"));
        let long =
            json!({ "iss": idp.issuer, "sub": "erika", "aud": AUDIENCE, "exp": NOW + 90_000 });
        let rotated = signed(&next, Algorithm::ES256, "key-2", Some("at+jwt"), &long);
        provider.access(&rotated, NOW + 200).await.unwrap();
        provider.access(&rotated, NOW + 201).await.unwrap();
        assert_eq!(reads(), 3);

        // Withdrawal: the old key is trusted for the cache's life and no longer.
        idp.keys.lock().unwrap().remove(0);
        let old = signed(&idp.key, Algorithm::ES256, "key-1", Some("at+jwt"), &long);
        provider
            .access(&old, NOW + 200 + CACHE_SECONDS - 1)
            .await
            .unwrap();
        assert_eq!(
            why(provider.access(&old, NOW + 200 + CACHE_SECONDS).await),
            "no published key for Some(\"key-1\")"
        );
        provider
            .access(&rotated, NOW + 200 + CACHE_SECONDS)
            .await
            .unwrap();
    }
}
