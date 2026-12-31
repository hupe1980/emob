//! A customer signs in at the operator's identity provider (requirement 62's test).
mod support;

use std::sync::atomic::Ordering;

use axum::http::StatusCode;
use emob_service::idp::Signer;
use reqwest::Url;
use serde_json::json;
use support::{Browser, COOKIE, Fixture, ORIGIN};

const AUDIENCE: &str = "https://emob.example/customer";

fn hex(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn pair(url: &Url, name: &str) -> String {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .unwrap_or_else(|| panic!("the request lacks {name}"))
        .1
        .into_owned()
}

#[tokio::test]
async fn a_sign_in_is_two_redirects_one_cookie_and_no_token_in_sight() {
    let f = Fixture::new().await;
    f.owner.granted.store(true, Ordering::SeqCst);
    let mut browser = Browser::default();

    // Nobody is signed in: one link to the sign-in, no form, no cookie.
    let page = f.overview(&mut browser).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains(r#"href="/customer/signin?lang=en&amp;return="#)
    );
    assert!(!page.body.contains("<form") && !page.body.contains("type=\"password\""));
    assert!(page.cookies().is_empty() && browser.cookie.is_none());

    // The first redirect, to the provider, with everything it needs.
    let first = f
        .get(
            "/customer/signin?return=%2Fcustomer%2F%3Flang%3Den",
            &mut browser,
        )
        .await;
    assert_eq!(first.status, StatusCode::SEE_OTHER);
    let authorize = Url::parse(first.location()).unwrap();
    assert!(
        authorize
            .as_str()
            .starts_with(&format!("{}/authorize?", f.idp.issuer))
    );
    assert_eq!(pair(&authorize, "response_type"), "code");
    assert_eq!(pair(&authorize, "client_id"), "emob-portal");
    assert_eq!(pair(&authorize, "code_challenge_method"), "S256");
    assert_eq!(pair(&authorize, "code_challenge").len(), 43);
    assert_eq!(pair(&authorize, "resource"), AUDIENCE);
    assert_eq!(pair(&authorize, "scope"), "openid");
    assert_eq!(
        pair(&authorize, "redirect_uri"),
        format!("{ORIGIN}/customer/callback")
    );
    assert!(hex(&pair(&authorize, "state")) && hex(&pair(&authorize, "nonce")));
    let binding = browser.cookie.clone().expect("a binding");
    assert_eq!(
        first.cookies(),
        [format!(
            "{COOKIE}={binding}; Path=/; Secure; HttpOnly; SameSite=Lax"
        )]
    );
    // The binding names nobody: it opens nothing.
    assert!(
        f.overview(&mut browser.clone())
            .await
            .body
            .contains("Continue to sign-in")
    );

    // The second redirect, from the callback to the page asked for, with a new id.
    let callback = f.approve(&authorize, Some("mika")).await;
    assert!(callback.contains(&format!(
        "iss={}",
        f.idp.issuer.replace(':', "%3A").replace('/', "%2F")
    )));
    let second = f.get(&callback, &mut browser).await;
    assert_eq!(second.status, StatusCode::SEE_OTHER);
    assert_eq!(second.location(), "/customer/?lang=en");
    let id = browser.cookie.clone().unwrap();
    assert!(hex(&id) && id != binding);
    assert_eq!(
        second.cookies(),
        [format!(
            "{COOKIE}={id}; Path=/; Secure; HttpOnly; SameSite=Lax"
        )]
    );
    assert_eq!(f.idp.asked().codes, 1);

    // Signed in: the contract, and the owners were asked with the access token.
    let page = f.overview(&mut browser).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("DE-MSP-123") && page.body.contains("Sign out"));
    // Support finds the person by this ID, and a further agreement is linked by a code.
    assert!(
        page.body
            .contains("<dt>Your customer ID for support</dt><dd><code>h</code></dd>")
    );
    assert!(
        page.body
            .contains(r#"action="/customer/invitation?lang=en""#)
    );
    assert!(page.cookies().is_empty());
    let bearers = f.owner.bearers.lock().unwrap().clone();
    assert_eq!(bearers.len(), 2, "empd and billd");
    assert!(bearers.iter().all(|token| token.split('.').count() == 3));

    // A second sign-in is a new id.
    let mut other = Browser::default();
    f.sign_in("mika", &mut other).await;
    assert_ne!(other.cookie, browser.cookie);

    // No token and no secret in any answer or in `/about`; the log is `nothing_secret_is_logged.rs`.
    let about = f.get("/about", &mut Browser::default()).await;
    assert_eq!(about.status, StatusCode::OK);
    let transcript = f.transcript.lock().unwrap().clone();
    assert!(!transcript.contains("eyJ"), "a token is shown");
    assert!(!transcript.contains(f.idp.client_secret()));
    assert!(
        bearers
            .iter()
            .all(|token| !transcript.contains(token.as_str()))
    );
    assert!(transcript.contains("DE-MSP-123"));
    f.stop().await;
}

#[tokio::test]
async fn without_a_grant_the_page_says_how_to_get_one() {
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    let page = f.overview(&mut browser).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("No agreement is linked to your sign-in yet.")
    );
    assert!(
        page.body
            .contains(r#"action="/customer/invitation?lang=en""#)
    );
    assert!(!page.body.contains("DE-MSP-123") && !page.body.contains("Charging agreements"));

    // A wrong code says so; from another origin nothing is asked at all.
    let asked = f.owner.bearers.lock().unwrap().len();
    let foreign = f
        .post(
            "/customer/invitation?lang=en",
            &[("code", "GOOD-CODE")],
            "https://evil.example",
            &mut browser,
        )
        .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    assert_eq!(f.owner.bearers.lock().unwrap().len(), asked);
    let wrong = f
        .post(
            "/customer/invitation?lang=en",
            &[("code", "NO-SUCH")],
            ORIGIN,
            &mut browser,
        )
        .await;
    assert_eq!(wrong.status, StatusCode::NOT_FOUND);
    assert!(wrong.body.contains("unknown, already redeemed or expired"));

    // The right one links the contract; spaces typed with it do not matter.
    let taken = f
        .post(
            "/customer/invitation?lang=en",
            &[("code", " GOOD-CODE ")],
            ORIGIN,
            &mut browser,
        )
        .await;
    assert_eq!(taken.status, StatusCode::SEE_OTHER);
    assert_eq!(*f.owner.codes.lock().unwrap(), ["GOOD-CODE"]);
    assert!(f.overview(&mut browser).await.body.contains("DE-MSP-123"));

    // Signed out, the form is not there to post to.
    let nobody = f
        .post(
            "/customer/invitation?lang=en",
            &[("code", "GOOD-CODE")],
            ORIGIN,
            &mut Browser::default(),
        )
        .await;
    assert_eq!(nobody.status, StatusCode::UNAUTHORIZED);
    f.stop().await;
}

/// The callback was refused: no session, and the page says to sign in again.
async fn refused(f: &Fixture, callback: &str, browser: &mut Browser) {
    let held = browser.cookie.clone();
    let answer = f.get(callback, browser).await;
    assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{callback}");
    assert!(answer.body.contains("The sign-in was not completed."));
    assert!(answer.cookies().is_empty());
    assert_eq!(browser.cookie, held);
    let page = f.overview(browser).await;
    assert!(page.body.contains("Continue to sign-in"), "{callback}");
}

const SIGN_IN: &str = "/customer/signin";

#[tokio::test]
async fn a_callback_is_taken_once_in_the_browser_that_began() {
    let f = Fixture::new().await;

    // In another browser: one without a cookie, one with its own binding.
    let mut browser = Browser::default();
    let callback = f
        .approve(&f.begin(SIGN_IN, &mut browser).await, Some("mika"))
        .await;
    refused(&f, &callback, &mut Browser::default()).await;
    // The state is spent: the right browser is too late now.
    refused(&f, &callback, &mut browser).await;
    let mut thief = Browser::default();
    f.begin(SIGN_IN, &mut thief).await;
    let callback = f
        .approve(&f.begin(SIGN_IN, &mut browser).await, Some("mika"))
        .await;
    refused(&f, &callback, &mut thief).await;
    assert_eq!(f.idp.asked().codes, 0, "no code was exchanged");

    // An unknown state, and none.
    let mut browser = Browser::default();
    f.begin(SIGN_IN, &mut browser).await;
    refused(
        &f,
        &format!("/customer/callback?code=c&state={}", "0".repeat(64)),
        &mut browser,
    )
    .await;
    refused(&f, "/customer/callback?code=c", &mut browser).await;

    // The provider's error: the state is spent and no token is asked for.
    let mut browser = Browser::default();
    let authorize = f.begin(SIGN_IN, &mut browser).await;
    let cancelled = f.approve(&authorize, None).await;
    assert!(cancelled.contains("error=access_denied"));
    refused(&f, &cancelled, &mut browser).await;
    let late = f.approve(&authorize, Some("mika")).await;
    refused(&f, &late, &mut browser).await;
    assert_eq!(f.idp.asked().codes, 0);

    // Replayed after it worked: refused, and the session it made stays.
    let mut browser = Browser::default();
    let callback = f
        .approve(&f.begin(SIGN_IN, &mut browser).await, Some("mika"))
        .await;
    assert_eq!(
        f.get(&callback, &mut browser).await.status,
        StatusCode::SEE_OTHER
    );
    let id = browser.cookie.clone();
    let again = f.get(&callback, &mut browser).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(browser.cookie, id);
    assert_eq!(f.overview(&mut browser).await.status, StatusCode::OK);
    assert!(f.overview(&mut browser).await.body.contains("Sign out"));
    assert_eq!(f.idp.asked().codes, 1);
    f.stop().await;
}

#[tokio::test]
async fn a_callback_names_the_issuer_discovery_promised() {
    let f = Fixture::new().await;
    for iss in ["https://other.example", ""] {
        f.idp.behave(|b| b.callback_iss = Some(iss.into()));
        let mut browser = Browser::default();
        let callback = f
            .approve(&f.begin(SIGN_IN, &mut browser).await, Some("mika"))
            .await;
        refused(&f, &callback, &mut browser).await;
    }
    assert_eq!(f.idp.asked().codes, 0);
    f.stop().await;

    // A provider that does not announce it may leave it out, but not name another.
    let f = Fixture::with(|idp| idp.behave(|b| b.announce_iss = false)).await;
    let mut browser = Browser::default();
    assert_eq!(
        f.sign_in("mika", &mut browser).await.status,
        StatusCode::SEE_OTHER
    );
    f.idp
        .behave(|b| b.callback_iss = Some("https://other.example".into()));
    let mut browser = Browser::default();
    let callback = f
        .approve(&f.begin(SIGN_IN, &mut browser).await, Some("mika"))
        .await;
    refused(&f, &callback, &mut browser).await;
    f.stop().await;
}

#[tokio::test]
async fn an_id_token_that_does_not_hold_sets_no_session() {
    let f = Fixture::new().await;
    for (claim, value) in [
        ("sid", json!(null)),
        ("nonce", json!("another")),
        ("aud", json!("another-client")),
        ("aud", json!(AUDIENCE)),
        ("iss", json!("https://other.example")),
        ("exp", json!(support::START - 3600)),
        ("sub", json!("mi\u{0}ka")),
    ] {
        f.idp
            .behave(|b| b.id_claims = [(claim.to_owned(), value.clone())].into_iter().collect());
        let mut browser = Browser::default();
        let callback = f
            .approve(&f.begin(SIGN_IN, &mut browser).await, Some("mika"))
            .await;
        refused(&f, &callback, &mut browser).await;
    }
    f.idp.behave(|b| b.id_claims.clear());
    for signer in [Signer::Forger, Signer::SharedSecret, Signer::Unsigned] {
        f.idp.behave(|b| b.id_signer = signer);
        let mut browser = Browser::default();
        let callback = f
            .approve(&f.begin(SIGN_IN, &mut browser).await, Some("mika"))
            .await;
        refused(&f, &callback, &mut browser).await;
    }
    // The same provider, signing as it should, signs in.
    f.idp.behave(|b| b.id_signer = Signer::Published);
    let mut browser = Browser::default();
    assert_eq!(
        f.sign_in("mika", &mut browser).await.status,
        StatusCode::SEE_OTHER
    );
    f.stop().await;
}

#[tokio::test]
async fn two_tabs_sign_in_at_once() {
    let f = Fixture::new().await;
    f.owner.granted.store(true, Ordering::SeqCst);
    let mut browser = Browser::default();
    let one = f
        .begin(
            "/customer/signin?return=%2Fcustomer%2F%3Fpage%3D1",
            &mut browser,
        )
        .await;
    let binding = browser.cookie.clone();
    let two = f
        .begin(
            "/customer/signin?return=%2Fcustomer%2F%3Fpage%3D2",
            &mut browser,
        )
        .await;
    assert_eq!(
        browser.cookie, binding,
        "the second tab keeps the first one's binding"
    );
    let (one, two) = (
        f.approve(&one, Some("mika")).await,
        f.approve(&two, Some("mika")).await,
    );

    // The first callback sets the session.
    let first = f.get(&one, &mut browser).await;
    assert_eq!(
        (first.status, first.location()),
        (StatusCode::SEE_OTHER, "/customer/?page=1")
    );
    let id = browser.cookie.clone();
    // The second consumes its state, exchanges nothing and replaces nothing.
    let second = f.get(&two, &mut browser).await;
    assert_eq!(
        (second.status, second.location()),
        (StatusCode::SEE_OTHER, "/customer/?page=2")
    );
    assert!(second.cookies().is_empty());
    assert_eq!(browser.cookie, id);
    assert_eq!(f.idp.asked().codes, 1);
    assert_eq!(
        f.get(&two, &mut browser).await.status,
        StatusCode::BAD_REQUEST
    );
    assert!(f.overview(&mut browser).await.body.contains("DE-MSP-123"));
    f.stop().await;
}

#[tokio::test]
async fn a_session_ends_idle_and_at_its_absolute_time() {
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    let id = browser.cookie.clone();
    f.advance(29 * 60);
    assert!(f.overview(&mut browser).await.body.contains("Sign out"));
    f.advance(29 * 60);
    assert!(f.overview(&mut browser).await.body.contains("Sign out"));
    // Thirty minutes without a request.
    f.advance(30 * 60);
    let ended = f.overview(&mut browser).await;
    assert_eq!(ended.status, StatusCode::UNAUTHORIZED);
    assert!(ended.body.contains("Please sign in again."));
    assert!(browser.cookie.is_none());
    browser.cookie = id;
    // And it does not come back when the clock does.
    f.advance(-30 * 60);
    assert!(
        f.overview(&mut browser)
            .await
            .body
            .contains("Continue to sign-in")
    );

    // Eight hours after sign-in, however busy.
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    for _ in 0..23 {
        f.advance(20 * 60);
        assert!(f.overview(&mut browser).await.body.contains("Sign out"));
    }
    f.advance(19 * 60 + 59);
    assert!(f.overview(&mut browser).await.body.contains("Sign out"));
    f.advance(1);
    let ended = f.overview(&mut browser).await;
    assert_eq!(ended.status, StatusCode::UNAUTHORIZED);
    assert!(ended.body.contains("Please sign in again."));
    assert_eq!(
        ended.cookies(),
        [format!(
            "{COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0"
        )]
    );
    f.stop().await;
}

#[tokio::test]
async fn signing_out_ends_the_session_here_and_goes_to_the_provider() {
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;

    // From another origin, or as a GET, nothing ends.
    let foreign = f
        .post(
            "/customer/logout",
            &[],
            "https://evil.example",
            &mut browser,
        )
        .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    assert_eq!(
        f.get("/customer/logout", &mut browser).await.status,
        StatusCode::METHOD_NOT_ALLOWED
    );
    let page = f.overview(&mut browser).await;
    assert!(page.body.contains("Sign out"));
    // The form's redirect ends at the provider: the page's policy lets it, and nothing else.
    let policy = page.headers["content-security-policy"].to_str().unwrap();
    assert!(
        policy.contains(&format!("form-action 'self' {};", f.idp.issuer)),
        "{policy}"
    );

    // The address comes from discovery and the estate, whatever the request names.
    let mut signed_in = browser.clone();
    let out = f
        .post(
            "/customer/logout?return=https%3A%2F%2Fevil.example",
            &[("post_logout_redirect_uri", "https://evil.example")],
            ORIGIN,
            &mut browser,
        )
        .await;
    assert_eq!(out.status, StatusCode::SEE_OTHER);
    let to = Url::parse(out.location()).unwrap();
    assert!(
        to.as_str()
            .starts_with(&format!("{}/logout?", f.idp.issuer))
    );
    assert_eq!(
        pair(&to, "post_logout_redirect_uri"),
        format!("{ORIGIN}/customer/")
    );
    assert_eq!(pair(&to, "client_id"), "emob-portal");
    assert_eq!(pair(&to, "id_token_hint").split('.').count(), 3);
    assert!(!out.location().contains("evil"));
    assert_eq!(
        out.cookies(),
        [format!(
            "{COOKIE}=; Path=/; Secure; HttpOnly; SameSite=Lax; Max-Age=0"
        )]
    );
    assert_eq!(out.headers["clear-site-data"], r#""cache", "storage""#);
    assert!(browser.cookie.is_none());
    // The old cookie opens nothing.
    assert!(
        f.overview(&mut signed_in)
            .await
            .body
            .contains("Continue to sign-in")
    );

    // A provider without an end-session address: back to the portal.
    f.stop().await;
    let f = Fixture::with(|idp| idp.behave(|b| b.without_end_session = true)).await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    let page = f.overview(&mut browser).await;
    let policy = page.headers["content-security-policy"].to_str().unwrap();
    assert!(policy.contains("form-action 'self';"), "{policy}");
    let out = f.post("/customer/logout", &[], ORIGIN, &mut browser).await;
    assert_eq!(
        (out.status, out.location()),
        (
            StatusCode::SEE_OTHER,
            format!("{ORIGIN}/customer/").as_str()
        )
    );
    // Signed out already: the same answer, and nothing to end.
    let out = f.post("/customer/logout", &[], ORIGIN, &mut browser).await;
    assert_eq!(
        (out.status, out.location()),
        (
            StatusCode::SEE_OTHER,
            format!("{ORIGIN}/customer/").as_str()
        )
    );
    f.stop().await;
}

#[tokio::test]
async fn the_return_path_stays_in_the_portal() {
    let f = Fixture::new().await;
    for (asked, lands) in [
        ("https%3A%2F%2Fevil.example%2F", "/customer/"),
        ("%2F%2Fevil.example", "/customer/"),
        ("%2F%5Cevil.example", "/customer/"),
        ("customer", "/customer/"),
        (
            "%2Fcustomer%2F%3Flang%3Dde%26page%3D2",
            "/customer/?lang=de&page=2",
        ),
    ] {
        let mut browser = Browser::default();
        let authorize = f
            .begin(&format!("/customer/signin?return={asked}"), &mut browser)
            .await;
        let back = f
            .get(&f.approve(&authorize, Some("mika")).await, &mut browser)
            .await;
        assert_eq!(back.location(), lands, "{asked}");
    }
    f.stop().await;
}

#[tokio::test]
async fn no_get_ends_or_replaces_a_session() {
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    let id = browser.cookie.clone();
    let codes = f.idp.asked().codes;

    // Signed in, the sign-in goes straight to the page asked for and touches nothing.
    let again = f
        .get(
            "/customer/signin?return=%2Fcustomer%2F%3Fpage%3D3",
            &mut browser,
        )
        .await;
    assert_eq!(
        (again.status, again.location()),
        (StatusCode::SEE_OTHER, "/customer/?page=3")
    );
    assert!(again.cookies().is_empty());
    for path in [
        "/customer/callback",
        "/customer/callback?error=access_denied",
        "/customer/logout",
        "/customer/backchannel-logout",
        "/customer/invitation?code=GOOD-CODE",
        "/",
        "/accessibility",
    ] {
        let answer = f.get(path, &mut browser).await;
        assert!(answer.cookies().is_empty(), "{path}");
    }
    assert_eq!(browser.cookie, id);
    assert_eq!(f.idp.asked().codes, codes);
    assert!(f.owner.codes.lock().unwrap().is_empty());
    assert!(f.overview(&mut browser).await.body.contains("Sign out"));
    f.stop().await;
}
