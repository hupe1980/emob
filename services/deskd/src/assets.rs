//! The desk's document and files, built from `web/desk` and compiled in.

use axum::Router;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{Html, IntoResponse as _, Response};
use axum::routing::get;
use emob_service::ui;

/// The built document.
const DOCUMENT: &str = include_str!("../../../web/desk/dist/index.html");

/// The desk's script.
pub const SCRIPT: &str = include_str!("../../../web/desk/dist/desk/desk.js");

/// The desk's stylesheet.
pub const STYLE: &str = include_str!("../../../web/desk/dist/desk/desk.css");

/// The licences of what the script contains.
const LICENSES: &str = include_str!("../../../web/desk/dist/desk/licenses.txt");

/// Only the desk's own script runs, it writes no HTML, and it talks to `deskd`
/// alone (SR-467). React needs no Trusted Types policy, so none is allowed.
pub const POLICY: &str = "default-src 'none'; img-src 'self' data:; style-src 'self'; \
                          script-src 'self'; connect-src 'self'; object-src 'none'; \
                          frame-ancestors 'none'; base-uri 'none'; form-action 'none'; \
                          require-trusted-types-for 'script'; trusted-types 'none'";

/// Every address of the desk answers the same document; the address says which
/// view it opens.
pub(crate) async fn document() -> Response {
    let nonce = ui::nonce().unwrap_or_default();
    let page = DOCUMENT.replace("<script ", &format!("<script nonce=\"{nonce}\" "));
    ui::hardened(Html(page).into_response(), POLICY)
}

/// The document for an address that is none of the desk's, with the status that
/// says so.
pub(crate) async fn missing() -> Response {
    (StatusCode::NOT_FOUND, document().await).into_response()
}

/// A file of the build, revalidated by its content: a new `deskd` is a new desk
/// at the next load, and an unchanged file costs one `304`.
fn file(path: &'static str, body: &'static str, kind: &'static str) -> Router {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::hash::DefaultHasher::new();
    body.hash(&mut hasher);
    let tag = format!("\"{:016x}\"", hasher.finish());
    Router::new().route(
        path,
        get(move |headers: HeaderMap| {
            let tag = tag.clone();
            async move {
                let held = headers
                    .get(header::IF_NONE_MATCH)
                    .and_then(|value| value.to_str().ok())
                    .is_some_and(|held| held.split(',').any(|held| held.trim() == tag));
                let mut response = if held {
                    StatusCode::NOT_MODIFIED.into_response()
                } else {
                    body.into_response()
                };
                let headers = response.headers_mut();
                headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(kind));
                headers.insert(
                    header::CACHE_CONTROL,
                    HeaderValue::from_static("public, no-cache"),
                );
                if let Ok(tag) = HeaderValue::from_str(&tag) {
                    headers.insert(header::ETAG, tag);
                }
                response
            }
        }),
    )
}

/// The build's files. They hold no data and need no credential.
pub(crate) fn files() -> Router {
    file("/desk/desk.js", SCRIPT, "text/javascript; charset=utf-8")
        .merge(file("/desk/desk.css", STYLE, "text/css; charset=utf-8"))
        .merge(file(
            "/desk/licenses.txt",
            LICENSES,
            "text/plain; charset=utf-8",
        ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_467_sr_470_the_desk_is_one_script_of_its_own_and_keeps_no_secret() {
        assert_eq!(DOCUMENT.matches("<script ").count(), 1);
        assert!(DOCUMENT.contains("src=\"/desk/desk.js\""));
        assert!(!DOCUMENT.contains("http://") && !DOCUMENT.contains("https://"));
        for forbidden in ["sessionStorage", "indexedDB", "document.cookie", "eval("] {
            assert!(!SCRIPT.contains(forbidden), "the desk names {forbidden}");
        }
        // The language and the appearance, written in one place (web/desk/src/preferences.ts).
        assert_eq!(SCRIPT.matches("localStorage.setItem").count(), 1);
        assert!(STYLE.contains("--accent") && !STYLE.contains("@import"));
        assert!(LICENSES.contains("MIT"));
    }
}
