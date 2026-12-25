use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Redirect, Response};
use axum::routing::get;
use axum::{Router, middleware};
use emob_service::ui::{self, Lang};
use serde::Deserialize;

use crate::client::{Owners, valid_reference};
use crate::session::Ended;
use crate::views;

#[derive(Deserialize, Default)]
pub(crate) struct Params {
    lang: Option<String>,
    #[serde(default)]
    page: u32,
}

impl Params {
    pub(crate) fn lang(&self, headers: &HeaderMap) -> Lang {
        Lang::negotiate(
            self.lang.as_deref(),
            headers
                .get(header::ACCEPT_LANGUAGE)
                .and_then(|h| h.to_str().ok()),
        )
    }
}

pub(crate) type App = State<Arc<Owners>>;

pub(crate) fn routes(owners: Owners) -> Router {
    let owners = Arc::new(owners);
    let pages = Router::new()
        .route("/", get(root))
        .route("/customer/", get(overview))
        .route(views::ACCESSIBILITY_PATH, get(accessibility))
        .layer(DefaultBodyLimit::max(2048))
        .merge(crate::signin::routes())
        .layer(middleware::map_response_with_state(owners.clone(), private))
        .with_state(owners);
    pages.merge(ui::assets()).merge(ui::gallery())
}

async fn private(State(app): App, response: Response) -> Response {
    let mut response = ui::hardened(response, ui::CSP);
    // Chromium holds a form's redirects to `form-action` too [CSP 3 §6.3.1]:
    // the sign-out form ends at the provider, so its origin is named.
    if let Some(provider) = app.sign_in.signed_out_origin() {
        let policy = response.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap_or(ui::CSP)
            .replace(
                "form-action 'self'",
                &format!("form-action 'self' {provider}"),
            );
        if let Ok(policy) = HeaderValue::from_str(&policy) {
            response
                .headers_mut()
                .insert(header::CONTENT_SECURITY_POLICY, policy);
        }
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(crate) fn same_origin(app: &Owners, headers: &HeaderMap) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    origins
        .next()
        .is_some_and(|value| value.as_bytes() == app.origin.as_bytes())
        && origins.next().is_none()
        && headers
            .get("sec-fetch-site")
            .is_none_or(|site| site.as_bytes() == b"same-origin")
}

/// The one cookie. The browser takes a `__Host-` name only with `Secure`,
/// `Path=/` and no `Domain`, so no sibling host or path can plant one; loopback
/// counts as secure. `Lax`, because the provider sends the browser back with a
/// cross-site navigation.
const COOKIE: &str = "__Host-emob_customer";

/// The session id or sign-in binding this browser holds.
pub(crate) fn cookie(headers: &HeaderMap) -> Option<&str> {
    let mut matched = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .filter(|(key, _)| *key == COOKIE);
    let (_, id) = matched.next()?;
    (matched.next().is_none() && valid_reference(id)).then_some(id)
}

pub(crate) fn set_cookie(value: Option<&str>, response: &mut Response) {
    let expiry = if value.is_none() { "; Max-Age=0" } else { "" };
    let cookie = format!(
        "{COOKIE}={}; Path=/; Secure; HttpOnly; SameSite=Lax{expiry}",
        value.unwrap_or("")
    );
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).expect("a hex id and static attributes"),
    );
}

fn home(lang: Lang) -> Response {
    Redirect::to(&format!("/customer/?lang={}", lang.tag())).into_response()
}

async fn accessibility(State(app): App, Query(q): Query<Params>, headers: HeaderMap) -> Response {
    views::accessibility(&app, q.lang(&headers))
}

async fn root(Query(q): Query<Params>, headers: HeaderMap) -> Response {
    home(q.lang(&headers))
}

/// The session ended: the sign-in page, and the cookie goes.
pub(crate) fn expired(app: &Owners, lang: Lang) -> Response {
    let mut r = views::signed_out(
        app,
        lang,
        StatusCode::UNAUTHORIZED,
        Some(lang.pick("Bitte melden Sie sich erneut an.", "Please sign in again.")),
    );
    set_cookie(None, &mut r);
    r
}

async fn overview(State(app): App, Query(q): Query<Params>, headers: HeaderMap) -> Response {
    let lang = q.lang(&headers);
    let held = cookie(&headers);
    if !app.sign_in.signed_in(held) {
        // A session that ran out is gone for good, whatever the clock does next.
        if held.and_then(|id| app.sign_in.end(id)).is_some() {
            return expired(&app, lang);
        }
        // Nobody is signed in: say so, or say that nobody can be just now.
        return match app.sign_in.provider.metadata(app.sign_in.now()).await {
            Ok(_) => views::signed_out(&app, lang, StatusCode::OK, None),
            Err(refused) => {
                tracing::warn!("sign-in: {refused}");
                views::unreachable(&app, lang)
            }
        };
    }
    let token = match app.sign_in.access(held).await {
        Ok(token) => token,
        Err(Ended::SignedOut) => return expired(&app, lang),
        Err(Ended::Unavailable) => return views::unreachable(&app, lang),
    };
    let customer = match app.customer(&token).await {
        Ok(me) => me,
        Err(StatusCode::UNAUTHORIZED) => {
            if let Some(id) = held {
                app.sign_in.end(id);
            }
            return expired(&app, lang);
        }
        Err(status) => return views::problem(&app, lang, status, true),
    };
    match app.history(&token, q.page).await {
        Ok(history) => views::overview(lang, &customer, Some(&history), q.page, &app),
        Err(StatusCode::UNAUTHORIZED) => expired(&app, lang),
        Err(_) => views::overview(lang, &customer, None, q.page, &app),
    }
}
