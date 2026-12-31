//! The sign-in routes: to the provider and back, sign-out from here and from
//! the provider, and an invitation code redeemed for the person signed in.

use axum::Router;
use axum::extract::rejection::FormRejection;
use axum::extract::{DefaultBodyLimit, Form, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Redirect, Response};
use axum::routing::{get, post};
use emob_service::session::{Callback, Ended, Finished};
use emob_service::ui::Lang;
use serde::Deserialize;

use crate::browser::{App, Params};
use crate::views;

/// A logout request holds one signed token [OIDC BCL 1.0 §2.5].
const LOGOUT_LIMIT: usize = 16 * 1024;

pub(crate) fn routes() -> Router<std::sync::Arc<crate::client::Owners>> {
    Router::new()
        .route("/customer/signin", get(signin))
        .route("/customer/callback", get(callback))
        .route("/customer/logout", post(logout))
        .route("/customer/invitation", post(invitation))
        .layer(DefaultBodyLimit::max(2048))
        .merge(
            Router::new()
                .route("/customer/backchannel-logout", post(backchannel))
                .layer(DefaultBodyLimit::max(LOGOUT_LIMIT)),
        )
}

#[derive(Deserialize)]
struct Begin {
    #[serde(rename = "return")]
    path: Option<String>,
    lang: Option<String>,
}

fn accepted(headers: &HeaderMap, lang: Option<&str>) -> Lang {
    Lang::negotiate(
        lang,
        headers
            .get(header::ACCEPT_LANGUAGE)
            .and_then(|h| h.to_str().ok()),
    )
}

/// To the provider. A browser that is signed in goes straight to its page:
/// this GET never ends or replaces a session.
async fn signin(State(app): App, Query(q): Query<Begin>, headers: HeaderMap) -> Response {
    let path = app.sign_in.return_path(q.path.as_deref());
    let held = app.sign_in.cookie(&headers);
    if app.sign_in.signed_in(held) {
        return Redirect::to(&path).into_response();
    }
    match app.sign_in.begin(held, path).await {
        Ok((url, binding)) => {
            let mut response = Redirect::to(&url).into_response();
            app.sign_in
                .set_cookie(Some(&binding), response.headers_mut());
            response
        }
        Err(refused) => {
            tracing::warn!("sign-in: {refused}");
            views::unreachable(&app, accepted(&headers, q.lang.as_deref()))
        }
    }
}

/// Back from the provider: the only GET that sets a session.
async fn callback(State(app): App, Query(answer): Query<Callback>, headers: HeaderMap) -> Response {
    let lang = accepted(&headers, None);
    match app
        .sign_in
        .finish(app.sign_in.cookie(&headers), &answer)
        .await
    {
        Finished::Session { id, path } => {
            let mut response = Redirect::to(&path).into_response();
            app.sign_in.set_cookie(Some(&id), response.headers_mut());
            response
        }
        Finished::Already { path } => Redirect::to(&path).into_response(),
        Finished::Failed(why) => {
            tracing::warn!("sign-in: {why}");
            views::signed_out(
                &app,
                lang,
                StatusCode::BAD_REQUEST,
                Some(lang.pick(
                    "Die Anmeldung wurde nicht abgeschlossen. Bitte melden Sie sich erneut an.",
                    "The sign-in was not completed. Please sign in again.",
                )),
            )
        }
        Finished::Unreachable(why) => {
            tracing::warn!("sign-in: {why}");
            views::unreachable(&app, lang)
        }
    }
}

/// Sign out here, then at the provider. The address comes from the estate
/// and the provider's discovery, never from the request.
async fn logout(State(app): App, Query(q): Query<Params>, headers: HeaderMap) -> Response {
    if !app.sign_in.same_origin(&headers) {
        return views::problem(&app, q.lang(&headers), StatusCode::FORBIDDEN, true);
    }
    let id_token = app
        .sign_in
        .cookie(&headers)
        .and_then(|id| app.sign_in.end(id));
    let to = app.sign_in.signed_out_at(id_token.as_deref()).await;
    let mut response = (StatusCode::SEE_OTHER, [(header::LOCATION, to)]).into_response();
    app.sign_in.set_cookie(None, response.headers_mut());
    // What the browser kept of the session goes with it. Not "cookies": that
    // clears every site under the operator's domain, the desk's too.
    response.headers_mut().insert(
        "clear-site-data",
        HeaderValue::from_static(r#""cache", "storage""#),
    );
    response
}

#[derive(Deserialize)]
struct LogoutToken {
    logout_token: String,
}

/// The provider says a session ended. 200 for every valid token, 400 for any other.
async fn backchannel(State(app): App, data: Result<Form<LogoutToken>, FormRejection>) -> Response {
    let taken = match data {
        Ok(Form(form)) => app.sign_in.logout(&form.logout_token).await,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Invitation {
    code: String,
}

/// Redeem an invitation code for the person signed in.
async fn invitation(
    State(app): App,
    Query(q): Query<Params>,
    headers: HeaderMap,
    data: Result<Form<Invitation>, FormRejection>,
) -> Response {
    let lang = q.lang(&headers);
    if !app.sign_in.same_origin(&headers) {
        return views::problem(&app, lang, StatusCode::FORBIDDEN, true);
    }
    let token = match app.sign_in.access(app.sign_in.cookie(&headers)).await {
        Ok(token) => token,
        Err(Ended::SignedOut) => return crate::browser::expired(&app, lang),
        Err(Ended::Unavailable) => return views::unreachable(&app, lang),
    };
    let Ok(Form(input)) = data else {
        return views::problem(&app, lang, StatusCode::BAD_REQUEST, true);
    };
    let code: String = input.code.split_whitespace().collect();
    if code.is_empty() || code.len() > 64 {
        return views::invitation_refused(&app, lang, StatusCode::NOT_FOUND);
    }
    match app.redeem(&token, &code).await {
        Ok(()) => Redirect::to(&format!("/customer/?lang={}", lang.tag())).into_response(),
        Err(StatusCode::UNAUTHORIZED) => crate::browser::expired(&app, lang),
        Err(status @ (StatusCode::NOT_FOUND | StatusCode::TOO_MANY_REQUESTS)) => {
            views::invitation_refused(&app, lang, status)
        }
        Err(status) => views::problem(&app, lang, status, true),
    }
}
