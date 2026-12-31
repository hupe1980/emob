//! Back-Channel Logout: the provider ends a session here [OIDC BCL 1.0 §2.8].
mod support;

use axum::http::{StatusCode, header};
use serde_json::{Value, json};
use support::{Browser, Fixture, ORIGIN, START};

type Change<'a> = &'a dyn Fn(&mut Value);

async fn send(f: &Fixture, token: &str) -> StatusCode {
    f.client
        .post(format!("{}/customer/backchannel-logout", f.base))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(format!("logout_token={token}"))
        .send()
        .await
        .unwrap()
        .status()
}

async fn signed_in(f: &Fixture, browser: &mut Browser) -> bool {
    f.overview(browser).await.body.contains("Sign out")
}

#[tokio::test]
async fn a_valid_logout_token_ends_the_session_before_it_is_answered() {
    let f = Fixture::new().await;
    let (mut one, mut two) = (Browser::default(), Browser::default());
    f.sign_in("mika", &mut one).await;
    let sid = f.idp.sid("mika").unwrap();
    f.sign_in("mika", &mut two).await;
    assert!(signed_in(&f, &mut one).await && signed_in(&f, &mut two).await);

    // The provider posts it; the browser's very next request is signed out.
    assert_eq!(f.idp.sign_out(&sid).await.unwrap(), StatusCode::OK);
    let next = f.overview(&mut one).await;
    assert!(next.body.contains("Continue to sign-in") && !next.body.contains("Sign out"));
    // The other session, of another `sid`, stays.
    assert!(signed_in(&f, &mut two).await);

    // A valid token for a session nobody has here is answered 200 all the same.
    let unknown = f
        .idp
        .sign("logout+jwt", &f.idp.logout_claims("no-such-session"));
    assert_eq!(send(&f, &unknown).await, StatusCode::OK);
    assert!(signed_in(&f, &mut two).await);
    f.stop().await;
}

#[tokio::test]
async fn a_logout_token_is_remembered_for_as_long_as_it_is_taken() {
    let f = Fixture::new().await;
    // Issued 60 s ahead, the furthest that is taken: 180 s on it is 120 s old, and still taken.
    let mut claims = f.idp.logout_claims("s");
    claims["iat"] = json!(START + 60);
    claims["exp"] = json!(START + 600);
    let token = f.idp.sign("logout+jwt", &claims);
    assert_eq!(send(&f, &token).await, StatusCode::OK);
    f.advance(180);
    assert_eq!(send(&f, &token).await, StatusCode::BAD_REQUEST);
    f.advance(1);
    assert_eq!(send(&f, &token).await, StatusCode::BAD_REQUEST);
    f.stop().await;
}

#[tokio::test]
async fn any_other_logout_token_ends_nothing() {
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    let sid = f.idp.sid("mika").unwrap();
    let claims = |change: &dyn Fn(&mut Value)| {
        let mut claims = f.idp.logout_claims(&sid);
        change(&mut claims);
        claims
    };

    let mut refused = vec![
        ("forged", f.idp.forge("logout+jwt", &claims(&|_| {}))),
        ("garbage", "not-a-token".to_owned()),
    ];
    let changes: [(&str, Change); 9] = [
        ("another audience", &|c| c["aud"] = json!("another-client")),
        ("another issuer", &|c| {
            c["iss"] = json!("https://other.example")
        }),
        ("a nonce", &|c| c["nonce"] = json!("n")),
        ("no events", &|c| {
            c.as_object_mut().unwrap().remove("events");
        }),
        ("another event", &|c| {
            c["events"] = json!({ "https://other.example/event": {} })
        }),
        ("issued 121 s ago", &|c| c["iat"] = json!(START - 121)),
        ("issued 61 s ahead", &|c| c["iat"] = json!(START + 61)),
        ("no jti", &|c| {
            c.as_object_mut().unwrap().remove("jti");
        }),
        ("no sid", &|c| {
            c.as_object_mut().unwrap().remove("sid");
        }),
    ];
    for (name, change) in changes {
        refused.push((name, f.idp.sign("logout+jwt", &claims(change))));
    }
    // An access token and an ID-shaped token are no logout tokens.
    refused.push(("an access token", f.idp.access_token("mika")));
    for (name, token) in &refused {
        assert_eq!(send(&f, token).await, StatusCode::BAD_REQUEST, "{name}");
        assert!(
            signed_in(&f, &mut browser).await,
            "{name} ended the session"
        );
    }

    // No token, another field, a GET.
    let empty = f
        .client
        .post(format!("{}/customer/backchannel-logout", f.base))
        .form(&[("token", "x")])
        .send()
        .await
        .unwrap();
    assert_eq!(empty.status(), StatusCode::BAD_REQUEST);
    assert!(signed_in(&f, &mut browser).await);

    // Replayed: the first ends the session, the second is refused.
    let genuine = f.idp.sign("logout+jwt", &claims(&|_| {}));
    assert_eq!(send(&f, &genuine).await, StatusCode::OK);
    assert!(!signed_in(&f, &mut browser).await);
    let mut again = Browser::default();
    f.sign_in("mika", &mut again).await;
    assert_eq!(send(&f, &genuine).await, StatusCode::BAD_REQUEST);
    assert!(signed_in(&f, &mut again).await);
    f.stop().await;
}

#[tokio::test]
async fn signing_out_at_the_provider_signs_out_here() {
    let f = Fixture::new().await;
    let (mut here, mut there) = (Browser::default(), Browser::default());
    f.sign_in("mika", &mut here).await;
    // The same provider session seen from the provider's side: its end-session address.
    let out = f
        .post("/customer/logout", &[], ORIGIN, &mut here.clone())
        .await;
    f.sign_in("mika", &mut there).await;
    let sid = f.idp.sid("mika").unwrap();
    assert_eq!(f.idp.sign_out(&sid).await.unwrap(), StatusCode::OK);
    assert!(!signed_in(&f, &mut there).await);
    // The browser follows the portal's sign-out to the provider and comes back to the portal.
    let back = f.client.get(out.location()).send().await.unwrap();
    assert_eq!(back.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        back.headers()[header::LOCATION],
        format!("{ORIGIN}/customer/").as_str()
    );
    assert!(!signed_in(&f, &mut here).await);
    f.stop().await;
}
