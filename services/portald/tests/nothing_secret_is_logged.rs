//! What the portal logs holds no token and no client secret (SR-430, SR-435).
//! The one test of this file, so the log it reads is its own.
mod support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use portald::idp::Signer;
use support::{Browser, Fixture, ORIGIN};

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// One thread: the portal's tasks log to this test's subscriber.
#[tokio::test]
async fn a_sign_in_a_refusal_a_refresh_and_a_sign_out_log_no_token() {
    let log = Log::default();
    let writer = log.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_max_level(tracing::Level::TRACE)
            .finish(),
    );
    let f = Fixture::new().await;
    let mut browser = Browser::default();
    f.sign_in("mika", &mut browser).await;
    f.overview(&mut browser).await;

    // Refusals, each logged with its reason.
    let stray = f
        .get("/customer/callback?code=c&state=s", &mut Browser::default())
        .await;
    assert_eq!(stray.status, StatusCode::BAD_REQUEST);
    f.idp.behave(|b| b.id_signer = Signer::Forger);
    assert_eq!(
        f.sign_in("mika", &mut Browser::default()).await.status,
        StatusCode::BAD_REQUEST
    );
    f.idp.behave(|b| b.id_signer = Signer::Published);
    let forged = f.idp.forge("logout+jwt", &f.idp.logout_claims("s"));
    let refused = f
        .client
        .post(format!("{}/customer/backchannel-logout", f.base))
        .form(&[("logout_token", &forged)])
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), StatusCode::BAD_REQUEST);

    // A refresh, a refused one, and a sign-out.
    f.advance(271);
    f.overview(&mut browser).await;
    let mut other = Browser::default();
    f.sign_in("mika", &mut other).await;
    f.post("/customer/logout", &[], ORIGIN, &mut other).await;
    f.idp.behave(|b| b.refuses_refresh = true);
    f.advance(271);
    assert_eq!(
        f.overview(&mut browser).await.status,
        StatusCode::UNAUTHORIZED
    );

    let logged = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(
        logged.contains("a callback without an open sign-in"),
        "{logged}"
    );
    assert!(logged.contains("back-channel logout:"), "{logged}");
    assert!(!logged.contains("eyJ"), "a token is logged");
    assert!(!logged.contains(f.idp.client_secret()));
    for bearer in f.owner.bearers.lock().unwrap().iter() {
        assert!(!logged.contains(bearer.as_str()));
    }
    f.stop().await;
}
