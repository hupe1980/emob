//! Who is at the desk: the sign-in at the operator's provider, and the gate in
//! front of `/api`.
//!
//! `deskd` is the provider's confidential client. The browser holds one
//! `__Host-` cookie naming a session here; the tokens stay in this process. Each
//! call is made with the person's own access token, so the daemon that owns a
//! fact checks the person itself and records who it was. `deskd` has no
//! credential that reads for somebody.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::rejection::FormRejection;
use axum::extract::{DefaultBodyLimit, Form, FromRequestParts, Query, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use emob_service::authority::Denied;
use emob_service::config::Secret;
use emob_service::session::{Callback, Ended, Finished, Sessions};
use emob_service::{Actor, Operators, serve};
use serde::Deserialize;

use crate::api::{Code, Problem};
use crate::{Page, fetch};

/// Where a browser lands that nobody is signed in at any more.
pub(crate) const SIGNED_OUT: &str = "/signed-out";

/// Where the provider sends the browser back to.
pub(crate) const CALLBACK: &str = "/callback";

/// A logout request holds one signed token [OIDC BCL 1.0 §2.5].
const LOGOUT_LIMIT: usize = 16 * 1024;

/// The most names kept to show who did something.
const NAMES: usize = 1000;

/// Who may open the desk.
pub(crate) struct Gate {
    pub(crate) sessions: Arc<Sessions>,
    pub(crate) operators: Operators,
    /// What the people who signed in since the start are called, by the digest
    /// a record names them with.
    names: Mutex<BTreeMap<String, String>>,
}

impl Gate {
    pub(crate) fn new(sessions: Arc<Sessions>, operators: Operators) -> Self {
        Self {
            sessions,
            operators,
            names: Mutex::default(),
        }
    }

    fn remember(&self, actor: &Actor, name: Option<String>) {
        let (Actor::Operator(subject), Some(name)) = (actor, name) else {
            return;
        };
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        if names.len() < NAMES || names.contains_key(subject) {
            names.insert(subject.clone(), name);
        }
    }

    /// The people seen here, by the digest a record names them with.
    pub(crate) fn people(&self) -> BTreeMap<String, String> {
        self.names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// The access token of the person a request is made for.
#[derive(Clone)]
pub(crate) struct Bearer(Arc<Secret>);

impl Bearer {
    fn new(token: &str) -> Self {
        Self(Arc::new(Secret::new(token.to_owned())))
    }
}

/// The desk as one person sees it: the page, and a reader with their own token.
#[derive(Clone)]
pub(crate) struct Desk {
    page: Arc<Page>,
    pub(crate) reader: fetch::Reader,
}

impl Desk {
    /// The desk for whoever the gate admitted; `None` past no gate.
    pub(crate) fn of(page: &Arc<Page>, parts: &Parts) -> Option<Self> {
        let Bearer(token) = parts.extensions.get::<Bearer>()?;
        Some(Self {
            reader: page.sources.with(Arc::clone(token)),
            page: Arc::clone(page),
        })
    }
}

impl core::ops::Deref for Desk {
    type Target = Page;
    fn deref(&self) -> &Page {
        &self.page
    }
}

impl FromRequestParts<Arc<Page>> for Desk {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, page: &Arc<Page>) -> Result<Self, Problem> {
        Self::of(page, parts).ok_or(SIGN_IN)
    }
}

const SIGN_IN: Problem = Problem::new(StatusCode::UNAUTHORIZED, Code::SignedOut);
const AWAY: Problem = Problem::new(StatusCode::SERVICE_UNAVAILABLE, Code::SignInUnavailable);

/// The gate of `/api`: the session of the cookie, its token renewed when due,
/// and what the token's roles allow. `401` says that this session is over and
/// nothing else does.
pub(crate) async fn admit(
    State(page): State<Arc<Page>>,
    mut request: Request,
    next: Next,
) -> Response {
    let gate = &page.gate;
    let cookie = gate.sessions.cookie(request.headers()).map(str::to_owned);
    let cookie = cookie.as_deref();
    let token = match gate.sessions.access(cookie).await {
        Ok(token) => token,
        Err(Ended::SignedOut) => return SIGN_IN.into_response(),
        Err(Ended::Unavailable) => return AWAY.into_response(),
    };
    let (actor, access) = match gate.operators.admit(Some(&token)).await {
        Ok(admitted) => admitted,
        Err(Denied::NoRole) => {
            return Problem::new(StatusCode::FORBIDDEN, Code::NoRole).into_response();
        }
        Err(Denied::Unavailable) => return AWAY.into_response(),
        Err(Denied::Nobody | Denied::Token) => {
            if let Some(id) = cookie {
                gate.sessions.end(id);
            }
            return SIGN_IN.into_response();
        }
    };
    gate.remember(&actor, gate.sessions.name(cookie));
    serve::acting(&mut request, actor);
    request.extensions_mut().insert(access);
    request.extensions_mut().insert(Bearer::new(&token));
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A view needs somebody signed in: without a session the browser goes to the
/// provider and comes back to the address it asked for. The document holds no
/// data, so nothing else is checked here.
pub(crate) async fn or_sign_in(
    State(page): State<Arc<Page>>,
    request: Request,
    next: Next,
) -> Response {
    let sessions = &page.gate.sessions;
    if sessions.signed_in(sessions.cookie(request.headers())) {
        return next.run(request).await;
    }
    let to = request
        .uri()
        .path_and_query()
        .map_or("/", axum::http::uri::PathAndQuery::as_str);
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.append_pair("to", to);
    elsewhere(&format!("/signin?{}", query.finish()))
}

/// A redirect no cache keeps.
fn elsewhere(to: &str) -> Response {
    let mut response = Redirect::to(to).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// The routes that begin and end a session, in front of the gate.
pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/signin", get(signin))
        .route(CALLBACK, get(callback))
        .route("/signout", post(signout))
        .route(
            "/backchannel-logout",
            post(backchannel).layer(DefaultBodyLimit::max(LOGOUT_LIMIT)),
        )
}

#[derive(Deserialize)]
struct Begin {
    to: Option<String>,
}

/// To the provider. A browser that is signed in goes straight to its page: this
/// GET never ends or replaces a session.
async fn signin(
    State(page): State<Arc<Page>>,
    Query(asked): Query<Begin>,
    headers: HeaderMap,
) -> Response {
    let sessions = &page.gate.sessions;
    let to = sessions.return_path(asked.to.as_deref());
    let held = sessions.cookie(&headers);
    if sessions.signed_in(held) {
        return elsewhere(&to);
    }
    match sessions.begin(held, to).await {
        Ok((url, binding)) => {
            let mut response = elsewhere(&url);
            sessions.set_cookie(Some(&binding), response.headers_mut());
            response
        }
        Err(refused) => {
            tracing::warn!("sign-in: {refused}");
            elsewhere("/signed-out?why=unavailable")
        }
    }
}

/// Back from the provider: the only GET that sets a session.
async fn callback(
    State(page): State<Arc<Page>>,
    Query(answer): Query<Callback>,
    headers: HeaderMap,
) -> Response {
    let sessions = &page.gate.sessions;
    match sessions.finish(sessions.cookie(&headers), &answer).await {
        Finished::Session { id, path } => {
            let mut response = elsewhere(&path);
            sessions.set_cookie(Some(&id), response.headers_mut());
            response
        }
        Finished::Already { path } => elsewhere(&path),
        Finished::Failed(why) => {
            tracing::warn!("sign-in: {why}");
            elsewhere("/signed-out?why=failed")
        }
        Finished::Unreachable(why) => {
            tracing::warn!("sign-in: {why}");
            elsewhere("/signed-out?why=unavailable")
        }
    }
}

/// Where the browser goes to end the session at the provider too.
#[derive(serde::Serialize)]
struct Left {
    to: String,
}

/// Sign out here, and say where the provider ends its session. The address
/// comes from the estate and the provider's discovery, never from the request.
async fn signout(State(page): State<Arc<Page>>, headers: HeaderMap) -> Response {
    let sessions = &page.gate.sessions;
    if !sessions.same_origin(&headers) {
        return Problem::new(StatusCode::FORBIDDEN, Code::OtherOrigin).into_response();
    }
    let id_token = sessions.cookie(&headers).and_then(|id| sessions.end(id));
    let to = sessions.signed_out_at(id_token.as_deref()).await;
    let mut response = ([(header::CACHE_CONTROL, "no-store")], Json(Left { to })).into_response();
    sessions.set_cookie(None, response.headers_mut());
    response
}

#[derive(Deserialize)]
struct LogoutToken {
    logout_token: String,
}

/// The provider says a session ended. 200 for every valid token, 400 for any other.
async fn backchannel(
    State(page): State<Arc<Page>>,
    data: Result<Form<LogoutToken>, FormRejection>,
) -> Response {
    let taken = match data {
        Ok(Form(form)) => page.gate.sessions.logout(&form.logout_token).await,
        Err(rejection) => Err(rejection.status().to_string()),
    };
    let status = match taken {
        Ok(()) => StatusCode::OK,
        Err(why) => {
            tracing::warn!("back-channel logout: {why}");
            StatusCode::BAD_REQUEST
        }
    };
    (status, [(header::CACHE_CONTROL, "no-store")]).into_response()
}

/// Where an assistant learns how to get a token for `/mcp` [RFC 9728 §3.1].
pub(crate) const RESOURCE_METADATA: &str = "/.well-known/oauth-protected-resource/mcp";

/// `/mcp`, for a person's assistant: a staff access token as a bearer, never
/// the cookie. A `401` names the metadata the client finds the provider by.
pub(crate) fn assistants(mcp: Router, page: &Arc<Page>, issuer: Option<String>) -> Router {
    let origin = page.origin.clone();
    let metadata = serde_json::json!({
        "resource": format!("{origin}/mcp"),
        "authorization_servers": issuer.into_iter().collect::<Vec<_>>(),
        "bearer_methods_supported": ["header"],
        "resource_name": "emob desk",
    });
    let gated = mcp.layer(axum::middleware::from_fn_with_state(
        Arc::clone(page),
        move |State(page): State<Arc<Page>>, mut request: Request, next: Next| {
            let challenge = format!("Bearer resource_metadata=\"{origin}{RESOURCE_METADATA}\"");
            async move {
                let token = serve::bearer(request.headers()).map(str::to_owned);
                match page.gate.operators.admit(token.as_deref()).await {
                    Ok((actor, access)) => {
                        serve::acting(&mut request, actor);
                        request.extensions_mut().insert(access);
                        request
                            .extensions_mut()
                            .insert(Bearer::new(&token.unwrap_or_default()));
                        next.run(request).await
                    }
                    Err(denied) => {
                        let mut response = denied.into_response();
                        if let (StatusCode::UNAUTHORIZED, Ok(challenge)) =
                            (response.status(), HeaderValue::from_str(&challenge))
                        {
                            response
                                .headers_mut()
                                .insert(header::WWW_AUTHENTICATE, challenge);
                        }
                        response
                    }
                }
            }
        },
    ));
    gated.route(
        RESOURCE_METADATA,
        get(move || {
            let metadata = metadata.clone();
            async move { Json(metadata) }
        }),
    )
}
