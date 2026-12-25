//! The local identity provider answers on loopback and nowhere else (SR-444).
use std::sync::Arc;

use portald::idp::{self, Options};

fn options(listen: &str) -> Options {
    Options {
        listen: listen.parse().unwrap(),
        ..Options::local(Arc::new(time::OffsetDateTime::now_utc))
    }
}

#[tokio::test]
async fn an_address_that_is_not_loopback_is_refused() {
    for listen in ["0.0.0.0:0", "[::]:0", "192.0.2.1:0"] {
        let Err(error) = idp::start(options(listen)).await else {
            panic!("the provider bound {listen}");
        };
        assert!(error.to_string().contains("loopback only"), "{error}");
    }
}

#[tokio::test]
async fn its_keys_are_made_at_start() {
    let keys = |idp: &idp::Idp| {
        let url = format!("{}/keys", idp.issuer);
        async move { reqwest::get(url).await.unwrap().text().await.unwrap() }
    };
    let (one, two) = (
        idp::start(options("127.0.0.1:0")).await.unwrap(),
        idp::start(options("[::1]:0")).await.unwrap(),
    );
    let (first, second) = (keys(&one).await, keys(&two).await);
    assert!(first.contains("\"kid\":\"key-1\"") && first.contains("\"crv\":\"P-256\""));
    assert!(!first.contains("\"d\""), "a private key is published");
    assert_ne!(first, second);
    // It sends a browser back to loopback only.
    let page = reqwest::get(format!(
        "{}/authorize?client_id=emob-portal&response_type=code&state=s&code_challenge=c&code_challenge_method=S256&redirect_uri=https%3A%2F%2Fportal.example%2Fcustomer%2Fcallback",
        one.issuer
    ))
    .await
    .unwrap();
    assert_eq!(page.status(), 400);
}
