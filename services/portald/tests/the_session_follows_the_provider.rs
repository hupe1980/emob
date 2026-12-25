//! A session lives as long as the provider lets it: refresh, key rotation,
//! the caps, and the page when the provider is gone (SR-439, SR-440, SR-441).
mod support;

use std::time::{Duration, Instant};

use axum::http::{StatusCode, header};
use support::{Browser, Fixture};

const SIGN_IN: &str = "/customer/signin";

async fn signed_in(f: &Fixture, browser: &mut Browser) -> bool {
    f.overview(browser).await.body.contains("Sign out")
}

#[tokio::test]
async fn the_access_token_is_renewed_and_a_refused_refresh_ends_the_session() {
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    assert!(signed_in(&f, &mut browser).await);
    let first = f.owner.bearers.lock().unwrap().last().unwrap().clone();
    assert_eq!(f.idp.asked().refreshes, 0);

    // Thirty seconds before it expires the token is renewed, once, for two requests at once.
    f.advance(271);
    let (mut a, mut b) = (browser.clone(), browser.clone());
    let (one, two) = tokio::join!(f.overview(&mut a), f.overview(&mut b));
    assert!(one.body.contains("Sign out") && two.body.contains("Sign out"));
    assert_eq!(f.idp.asked().refreshes, 1);
    let renewed = f.owner.bearers.lock().unwrap().last().unwrap().clone();
    assert_ne!(renewed, first);
    assert!(signed_in(&f, &mut browser).await);
    assert_eq!(f.idp.asked().refreshes, 1);

    // The provider refuses the next refresh: the session ends.
    f.idp.behave(|b| b.refuses_refresh = true);
    f.advance(271);
    let ended = f.overview(&mut browser).await;
    assert_eq!(ended.status, StatusCode::UNAUTHORIZED);
    assert!(browser.cookie.is_none());
    f.stop().await;
}

#[tokio::test]
async fn without_a_refresh_token_the_session_ends_with_the_access_token() {
    let f = Fixture::with(|idp| idp.behave(|b| b.without_refresh = true)).await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    f.advance(299);
    assert!(signed_in(&f, &mut browser).await);
    f.advance(1);
    assert_eq!(
        f.overview(&mut browser).await.status,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(f.idp.asked().refreshes, 0);
    f.stop().await;
}

#[tokio::test]
async fn a_new_key_is_one_fetch_and_a_withdrawn_one_is_trusted_no_longer_than_the_cache() {
    let f = Fixture::new().await;
    f.sign_in("mika", &mut Browser::default()).await;
    assert_eq!(f.idp.asked().keys, 1);

    // Rotation: the first token under the new key id fetches the keys, the next does not.
    f.idp.rotate();
    f.advance(61);
    for _ in 0..2 {
        let mut browser = Browser::default();
        assert_eq!(
            f.sign_in("mika", &mut browser).await.status,
            StatusCode::SEE_OTHER
        );
        assert_eq!(f.idp.asked().keys, 2);
    }

    // The provider publishes the key no longer: the cache trusts it for its hour.
    f.idp.retire();
    f.advance(3599);
    let mut browser = Browser::default();
    assert_eq!(
        f.sign_in("mika", &mut browser).await.status,
        StatusCode::SEE_OTHER
    );
    f.advance(1);
    let mut browser = Browser::default();
    assert_eq!(
        f.sign_in("mika", &mut browser).await.status,
        StatusCode::BAD_REQUEST
    );
    assert!(!signed_in(&f, &mut browser).await);
    f.stop().await;
}

#[tokio::test]
async fn ten_thousand_unfinished_sign_ins_do_not_keep_the_next_one_out() {
    let f = Fixture::new().await;
    let mut first = Browser::default();
    let oldest = f.begin(SIGN_IN, &mut first).await;
    f.advance(1);
    for _ in 0..10_000 {
        f.begin(SIGN_IN, &mut Browser::default()).await;
    }
    // The newest is taken; the oldest made room for it.
    let mut browser = Browser::default();
    assert_eq!(
        f.sign_in("mika", &mut browser).await.status,
        StatusCode::SEE_OTHER
    );
    let late = f.approve(&oldest, Some("mika")).await;
    assert_eq!(
        f.get(&late, &mut first).await.status,
        StatusCode::BAD_REQUEST
    );

    // And one that was begun is forgotten after ten minutes.
    let mut slow = Browser::default();
    let begun = f.begin(SIGN_IN, &mut slow).await;
    f.advance(600);
    let late = f.approve(&begun, Some("mika")).await;
    assert_eq!(
        f.get(&late, &mut slow).await.status,
        StatusCode::BAD_REQUEST
    );
    f.stop().await;
}

#[tokio::test]
async fn the_logout_receiver_remembers_ten_thousand_tokens_and_reads_sixteen_kibibytes() {
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    let sid = f.idp.sid("mika").unwrap();
    let post = |body: String| {
        let request = f
            .client
            .post(format!("{}/customer/backchannel-logout", f.base))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(body);
        async move { request.send().await.unwrap().status() }
    };
    let token = |sid: &str| f.idp.sign("logout+jwt", &f.idp.logout_claims(sid));

    // An oversized request is refused unread.
    let huge = format!("logout_token={}&pad={}", token(&sid), "x".repeat(16 * 1024));
    assert_eq!(post(huge).await, StatusCode::BAD_REQUEST);
    assert!(signed_in(&f, &mut browser).await);

    for _ in 0..10_000 {
        assert_eq!(
            post(format!("logout_token={}", token("another"))).await,
            StatusCode::OK
        );
    }
    // Full: the next one is refused, and ends nothing.
    assert_eq!(
        post(format!("logout_token={}", token(&sid))).await,
        StatusCode::BAD_REQUEST
    );
    assert!(signed_in(&f, &mut browser).await);
    // Three minutes on the remembered ones are too old to be replayed, and forgotten.
    f.advance(181);
    assert_eq!(
        post(format!("logout_token={}", token(&sid))).await,
        StatusCode::OK
    );
    assert!(!signed_in(&f, &mut browser).await);
    f.stop().await;
}

#[tokio::test]
async fn a_sixth_session_of_one_person_ends_their_idlest_and_nobody_elses() {
    let f = Fixture::new().await;
    let mut other = Browser::default();
    f.sign_in("erika", &mut other).await;
    let mut browsers = Vec::new();
    for _ in 0..6 {
        f.advance(1);
        let mut browser = Browser::default();
        f.sign_in("mika", &mut browser).await;
        browsers.push(browser);
    }
    assert!(!signed_in(&f, &mut browsers[0]).await);
    for browser in &mut browsers[1..] {
        assert!(signed_in(&f, browser).await);
    }
    // The idlest session of all is another person's, and stays.
    assert!(signed_in(&f, &mut other).await);
    f.stop().await;
}

/// The portal page for a provider at `issuer`, and how long the answer took.
async fn page(issuer: &str, path: &str) -> (StatusCode, String, Duration) {
    let section = format!(
        "[portal.sign_in]\nissuer = {issuer:?}\nclient_id = \"emob-portal\"\nclient_secret_env = \"EMOB_PORTAL_CLIENT_SECRET\"\naudience = \"https://emob.example/customer\"\n"
    );
    // The real clock: a frozen one would hide a second fetch behind the back-off.
    let clock = emob_service::system_clock();
    let portal = Fixture::portal(&section, "secret", "http://127.0.0.1:9", clock).await;
    let asked = Instant::now();
    let answer = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{}{path}", portal.http))
        .send()
        .await
        .unwrap();
    let status = answer.status();
    let body = answer.text().await.unwrap();
    let took = asked.elapsed();
    portal.kill().await;
    (status, body, took)
}

#[tokio::test]
async fn an_unreachable_provider_is_a_page_that_says_so_and_no_other_way_in() {
    // Nothing listens there.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    for path in ["/customer/?lang=en", "/customer/signin?lang=en"] {
        let (status, body, took) = page(&issuer, path).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{path}");
        assert!(body.contains("Sign-in service unreachable"), "{path}");
        assert!(body.contains("Nobody can sign in without it."));
        assert!(
            !body.contains("<form") && !body.contains("<input"),
            "{path}"
        );
        assert!(took < Duration::from_secs(2));
    }

    // Something listens and never answers: the page comes when the 10 s are
    // up, and the provider was asked once for it.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let issuer = format!("http://{}", silent.local_addr().unwrap());
    let (status, body, took) = page(&issuer, "/customer/?lang=en").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(body.contains("Sign-in service unreachable"));
    assert!(took < Duration::from_millis(10_500), "{took:?}");
    silent.set_nonblocking(true).unwrap();
    assert_eq!(std::iter::from_fn(|| silent.accept().ok()).count(), 1);
}
