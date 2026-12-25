//! Only a finance writer of this estate sends a refused handover again, and
//! the journal names them.
use super::a_month_reaches_the_account_system::{close, handovers, resend, until};
use super::account_system::Konto;
use super::{DUAL, FINANCE, READER, Scratch, WRITER, env, fixture, journalled, provider, run_with};
use axum::http::StatusCode;
use serde_json::Value;
use std::sync::{Arc, Mutex};
use time::macros::datetime;

// 064-the-estate-among-others/SR-431
#[tokio::test]
async fn sr_431_a_finance_writer_resends_and_nobody_else_reads_or_sends() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("handover-resend");
    let running = run_with(
        &dir,
        &url,
        env(),
        &konto.url,
        datetime!(2026-07-01 00:00 UTC),
    )
    .await;
    konto.answer(422, &[], r#"{"title":"Die Lieferart fehlt"}"#);
    close(&running).await;
    let refused = until(&running, "holder/", "refused").await;
    assert_eq!(refused["reason"], "Die Lieferart fehlt");

    // The list is finance's; another estate's clerk has no token here.
    for (token, want) in [
        (FINANCE, StatusCode::OK),
        (DUAL, StatusCode::OK),
        (WRITER, StatusCode::FORBIDDEN),
        (READER, StatusCode::FORBIDDEN),
        ("another-partys-finance-writer", StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(handovers(&running, token).await.status(), want, "{token}");
    }
    // Nor does the day's view tell anybody else which account, or why.
    for (token, finance) in [
        (FINANCE, true),
        (DUAL, true),
        (WRITER, false),
        (READER, false),
    ] {
        let today: Value = reqwest::Client::new()
            .get(format!("http://{}/v1/billd/today", running.http))
            .bearer_auth(token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let listed = &today["handovers"];
        // The refused holder, and the month that waits behind it.
        assert_eq!(listed["total"], 2, "{token}");
        assert_eq!(
            listed["items"].as_array().unwrap().len(),
            if finance { 2 } else { 0 },
            "{token}"
        );
        assert_eq!(
            listed.to_string().contains("Die Lieferart fehlt"),
            finance,
            "{token}: {listed}"
        );
    }
    let holder = refused["reference"].as_str().unwrap();
    for (token, want) in [
        (FINANCE, StatusCode::FORBIDDEN),
        (WRITER, StatusCode::FORBIDDEN),
        ("another-partys-finance-writer", StatusCode::UNAUTHORIZED),
    ] {
        assert_eq!(resend(&running, holder, token).await, want, "{token}");
    }
    assert!(!journalled(&running).contains("handover_resent"));
    assert_eq!(
        resend(&running, "holder/PAYER-FLEET/0000000000000000", DUAL).await,
        StatusCode::NOT_FOUND
    );
    let listed: Value = handovers(&running, FINANCE).await.json().await.unwrap();
    let month = listed["items"][0]["reference"].as_str().unwrap().to_owned();
    assert_eq!(
        resend(&running, &month, DUAL).await,
        StatusCode::CONFLICT,
        "only a refused one"
    );

    assert_eq!(resend(&running, holder, DUAL).await, StatusCode::ACCEPTED);
    let month = until(&running, "month/", "accepted").await;
    assert_eq!(month["settled"], "0.00", "nothing was paid yet");
    assert_eq!(konto.seen().len(), 3);
    use emob_service::journal::Journal as _;
    let records = running.books.lock().unwrap().journal().records().unwrap();
    let resent = records
        .iter()
        .find(|r| r.kind == "handover_resent")
        .unwrap();
    assert_eq!(resent.actor.to_string(), "operator:withdrawal-finance");
    assert_eq!(resend(&running, holder, DUAL).await, StatusCode::CONFLICT);
    running.kill().await;
}
