//! The access token is the proof: `empd` checks type, signature, issuer,
//! audience and expiry on every customer request (SR-434, SR-440).
use serde_json::json;

use super::customer_access::{ACCOUNT, SUBJECT, api, fixture, grant, scopes, writer};
use super::{call, get, journal_path, post_to, raw_call, start_with};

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

#[tokio::test]
async fn only_this_providers_access_token_for_this_audience_names_a_customer() {
    let path = journal_path("customer-proof");
    let people = fixture().await;
    let owner = start_with(&path, people.estate.clone()).await;
    let addr = owner.http;
    let token = people.token(SUBJECT);
    grant(addr, &token, "account", ACCOUNT).await;
    scopes(addr, &token, json!([ACCOUNT])).await;

    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let claims = |change: &dyn Fn(&mut serde_json::Value)| {
        let mut claims = json!({
            "iss": people.idp.issuer, "sub": SUBJECT, "aud": AUDIENCE, "exp": now + 300,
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
                .sign("at+jwt", &claims(&|c| c["exp"] = json!(now - 61))),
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
        ("a staff token", writer().to_owned()),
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

    owner.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}
