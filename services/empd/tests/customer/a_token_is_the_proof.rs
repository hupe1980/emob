//! The access token is the proof: `empd` checks type, signature, issuer,
//! audience and expiry on every customer request (SR-434, SR-440).
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use serde_json::json;

use super::customer_access::{ACCOUNT, SUBJECT, WRITER, api, fixture_on, grant, scopes};
use super::{call, get, journal_path, post_to, raw_call, start_with_clock};

const START: i64 = 1_800_000_000;
const AUDIENCE: &str = "https://emob.example/customer";

/// The status alone, where the answer is the server's own and not the customer routes'.
async fn status(addr: std::net::SocketAddr, action: &str, token: &str) -> u16 {
    let request = post_to(
        addr,
        &format!("/v1/empd/customer/{action}"),
        Some(token),
        "{}",
    );
    raw_call(addr, &request).await[9..12].parse().unwrap()
}

fn clock() -> (Arc<AtomicI64>, emob_service::Clock) {
    let now = Arc::new(AtomicI64::new(START));
    let read = now.clone();
    (
        now,
        Arc::new(move || {
            time::OffsetDateTime::from_unix_timestamp(read.load(Ordering::SeqCst)).unwrap()
        }),
    )
}

#[tokio::test]
async fn only_this_providers_access_token_for_this_audience_names_a_customer() {
    let path = journal_path("customer-proof");
    let (now, clock) = clock();
    let people = fixture_on(clock.clone()).await;
    let owner = start_with_clock(&path, people.estate.clone(), clock).await;
    let addr = owner.http;
    let token = people.token(SUBJECT);
    grant(addr, &token, "account", ACCOUNT).await;
    scopes(addr, &token, json!([ACCOUNT])).await;

    let claims = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut claims = json!({
            "iss": people.idp.issuer, "sub": SUBJECT, "aud": AUDIENCE, "exp": START + 300,
        });
        change(&mut claims);
        claims
    };
    let genuine = claims(&|_| {});
    let refused = [
        (
            "another audience",
            people
                .idp
                .sign("at+jwt", &claims(&|c| c["aud"] = json!("emob-portal"))),
        ),
        (
            "another issuer",
            people.idp.sign(
                "at+jwt",
                &claims(&|c| c["iss"] = json!("https://other.example")),
            ),
        ),
        (
            "expired",
            people
                .idp
                .sign("at+jwt", &claims(&|c| c["exp"] = json!(START - 61))),
        ),
        ("an unknown key", people.idp.forge("at+jwt", &genuine)),
        ("an ID token", people.idp.sign("JWT", &genuine)),
        ("a logout token", people.idp.sign("logout+jwt", &genuine)),
        (
            "no subject",
            people
                .idp
                .sign("at+jwt", &claims(&|c| c["sub"] = json!(""))),
        ),
        ("a staff token", WRITER.to_owned()),
        ("an old session handle", "9a".repeat(32)),
    ];
    for (name, bearer) in &refused {
        assert_eq!(
            api(addr, "me", Some(bearer), json!({})).await.0,
            401,
            "{name}"
        );
        assert_eq!(
            api(
                addr,
                "invitations/redeem",
                Some(bearer),
                json!({"code":"x"})
            )
            .await
            .0,
            401,
            "{name}"
        );
    }
    assert_eq!(api(addr, "me", None, json!({})).await.0, 401);
    // The same token signed as it should be is taken, so each refusal above is its own.
    scopes(addr, &people.idp.sign("at+jwt", &genuine), json!([ACCOUNT])).await;

    // A token names its person and nobody the request asks for; it opens no staff route.
    assert_eq!(
        api(addr, "me", Some(&token), json!({"subject":"other"}))
            .await
            .0,
        400
    );
    let options = get(addr, "/v1/empd/contracts/options", Some(&token));
    assert_eq!(call(addr, &options).await.0, 401);
    // There is no sign-in at `empd`.
    for gone in ["login", "logout"] {
        assert_eq!(status(addr, gone, &token).await, 404, "{gone}");
    }

    // The token is refused once it has expired.
    now.fetch_add(361, Ordering::SeqCst);
    assert_eq!(api(addr, "me", Some(&token), json!({})).await.0, 401);
    owner.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

#[tokio::test]
async fn an_unknown_key_id_fetches_once_a_minute_while_a_cached_key_still_answers() {
    let path = journal_path("customer-keys");
    let (now, clock) = clock();
    let people = fixture_on(clock.clone()).await;
    people.idp.behave(|b| b.access_seconds = 3600);
    let owner = start_with_clock(&path, people.estate.clone(), clock).await;
    let addr = owner.http;
    let token = people.token(SUBJECT);
    scopes(addr, &token, json!([])).await;
    assert_eq!(people.idp.asked().keys, 1);

    // A stream of tokens under a key id nobody published.
    let stranger = {
        let claims =
            json!({"iss": people.idp.issuer, "sub": SUBJECT, "aud": AUDIENCE, "exp": START + 3600});
        let forged = people.idp.forge("at+jwt", &claims);
        let (header, rest) = forged.split_once('.').unwrap();
        use base64::Engine as _;
        let engine = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let mut header: serde_json::Value =
            serde_json::from_slice(&engine.decode(header).unwrap()).unwrap();
        header["kid"] = json!("key-nobody-has");
        format!("{}.{rest}", engine.encode(header.to_string()))
    };
    for second in 0..120 {
        assert_eq!(api(addr, "me", Some(&stranger), json!({})).await.0, 401);
        scopes(addr, &token, json!([])).await;
        if second == 58 {
            assert_eq!(people.idp.asked().keys, 1, "within the first minute");
        }
        now.fetch_add(1, Ordering::SeqCst);
    }
    assert_eq!(people.idp.asked().keys, 2, "one fetch in the second minute");

    // Rotation: the new key's first token is one more fetch, the next none.
    now.fetch_add(60, Ordering::SeqCst);
    people.idp.rotate();
    let rotated = people.token(SUBJECT);
    scopes(addr, &rotated, json!([])).await;
    scopes(addr, &rotated, json!([])).await;
    scopes(addr, &token, json!([])).await;
    assert_eq!(people.idp.asked().keys, 3);
    owner.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}
