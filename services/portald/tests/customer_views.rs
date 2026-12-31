//! What a signed-in customer sees: each owner's answer, escaped, and no more than it gave.
mod support;

use std::sync::atomic::Ordering;

use axum::http::{StatusCode, header};
use portald::Estate;
use support::{Browser, Fixture, RECEIPT};

// Only what the owners gave crosses the browser boundary.
#[tokio::test]
async fn the_overview_shows_what_each_owner_gave() {
    let f = Fixture::new().await;
    f.owner.granted.store(true, Ordering::SeqCst);
    f.owner.charged.store(true, Ordering::SeqCst);
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    let page = f.overview(&mut browser).await;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.headers[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(
        page.headers[header::REFERRER_POLICY],
        "strict-origin-when-cross-origin"
    );
    for part in [
        "My overview",
        "DE-MSP-123",
        "&lt;basic&gt;",
        RECEIPT,
        "4.21 kWh",
        "View agreed prices",
        "Operator",
        "DE*PRT",
        "Signed values (OCMF)",
        "OCMF|{&quot;RD&quot;:[]}|&lt;sig&gt;",
        "Receipt link unavailable.",
    ] {
        assert!(page.body.contains(part), "{part}");
    }
    // A receipt link elsewhere than the operator's receipts is not a link here.
    assert!(!page.body.contains("foreign.example"));
    // Bills are the account system's: without one configured, no word of them.
    assert!(!page.body.contains("Bills and balance"));

    // In German the same numbers, written the German way.
    let german = f.get("/customer/?lang=de", &mut browser).await;
    assert!(german.body.contains("4,21 kWh") && german.body.contains("Meine Übersicht"));

    // What the car fed back stands on its own, with what it earned.
    assert!(page.body.contains("6.5 kWh fed back") && page.body.contains("1.95 EUR"));
    assert!(german.body.contains("6,5 kWh zurückgespeist") && german.body.contains("1,95 EUR"));

    // The grant goes: the next page shows no contract and no charge.
    f.owner.granted.store(false, Ordering::SeqCst);
    f.owner.charged.store(false, Ordering::SeqCst);
    let page = f.overview(&mut browser).await;
    assert!(!page.body.contains("DE-MSP-123") && !page.body.contains("4.21"));
    f.stop().await;
}

#[tokio::test]
async fn an_outage_at_billing_keeps_the_agreements_readable() {
    let f = Fixture::new().await;
    f.owner.granted.store(true, Ordering::SeqCst);
    f.owner.charged.store(true, Ordering::SeqCst);
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    f.owner.unavailable.store(true, Ordering::SeqCst);
    let page = f.overview(&mut browser).await;
    assert_eq!(page.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        page.body.contains("DE-MSP-123")
            && page.body.contains("Billing temporarily unavailable")
            && !page.body.contains("4.21")
    );
    // The session outlives the outage.
    f.owner.unavailable.store(false, Ordering::SeqCst);
    assert!(f.overview(&mut browser).await.body.contains("4.21 kWh"));
    f.stop().await;
}

// 061-every-answer-hardened: who runs the portal and how it is accessible
// [DDG § 5] [BFSG § 14].
#[tokio::test]
async fn every_page_says_who_runs_the_portal_and_how_it_is_accessible() {
    let f = Fixture::new().await;
    let mut nobody = Browser::default();
    let sign_in = f.get("/customer/?lang=de", &mut nobody).await.body;
    let footer = sign_in
        .split("<footer")
        .nth(1)
        .expect("a footer after main");
    assert!(
        footer.contains(r#"<a href="https://operator.example/impressum">Impressum</a>"#),
        "{footer}"
    );
    assert!(footer.contains(r#"<a href="/accessibility?lang=de">Barrierefreiheit</a>"#));
    assert!(
        !footer.contains("Datenschutz"),
        "no privacy link the operator did not give"
    );
    let page = f.get("/accessibility?lang=en", &mut nobody).await;
    assert_eq!(page.status, StatusCode::OK);
    for part in [
        "The service",
        "How to use it",
        "WCAG 2.2",
        "EN 301 549",
        "MLBF",
    ] {
        assert!(page.body.contains(part), "{part}");
    }
    let ready = f
        .client
        .get(format!("http://{}/readyz", f.portal.ops))
        .send()
        .await
        .unwrap();
    assert_eq!(ready.status(), 200, "a missing link is no reason to drain");
    let notes = ready.text().await.unwrap();
    assert!(notes.contains("portal.privacy_url is not set"), "{notes}");
    assert!(!notes.contains("imprint_url"), "{notes}");
    f.stop().await;
}

#[test]
fn public_http_is_limited_to_loopback() {
    let estate = serde_json::json!({
        "portal":{"public_url":"http://outside.example","sign_in":{
            "issuer":"https://id.example","client_id":"emob-portal",
            "client_secret_env":"EMOB_PORTAL_CLIENT_SECRET","audience":"https://emob.example/customer"}},
        "services":{"empd":"http://127.0.0.1:9585","billd":"http://127.0.0.1:9584",
            "roamd":"http://127.0.0.1:9583","csmsd":"http://127.0.0.1:9001","webhook_secret_env":"WEBHOOK","service_token_env":"SERVICE"}
    });
    let mut config: Estate = serde_json::from_value(estate).unwrap();
    let refused = config.validate().unwrap_err().to_string();
    assert!(refused.contains("HTTPS outside loopback"), "{refused}");
    for url in [
        "http://127.0.0.1:9589",
        "http://[::1]:9589",
        "https://portal.example",
    ] {
        config.portal.public_url = url.into();
        config.validate().unwrap();
    }
    config.portal.imprint_url = Some("http://operator.example/impressum".into());
    assert!(config.validate().is_err(), "an imprint over plain HTTP");
}
