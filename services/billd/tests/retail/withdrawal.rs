//! A case decision and a credit have separate owners: the credit of a line
//! after a withdrawal needs the approved case and a finance writer.
use super::a_month_reaches_the_account_system::{close, until};
use super::account_system::Konto;
use super::adjustment::post;
use super::{
    CustomerAccess, FLEET, Scratch, dual, env, finance, fixture, provider_with_case, run_with,
    writer,
};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use time::macros::datetime;

// 064-the-estate-among-others/SR-425
#[tokio::test]
async fn sr_425_a_withdrawal_credit_needs_the_approved_case_and_is_a_negative_line() {
    let (roster, _) = fixture();
    let agreement = "a".repeat(64);
    let case = Arc::new(Mutex::new(
        json!({"agreement":agreement,"account":FLEET,"stage":"held","decision":null}),
    ));
    let url = provider_with_case(
        Arc::new(Mutex::new(roster)),
        CustomerAccess::start().await,
        Arc::clone(&case),
    )
    .await;
    let konto = Konto::start().await;
    let dir = Scratch::new("withdrawal-credit");
    let owner = run_with(
        &dir,
        &url,
        env(),
        &konto.url,
        datetime!(2026-07-01 00:00 UTC),
    )
    .await;
    close(&owner).await;
    until(&owner, "month/", "accepted").await;

    let scope = json!({"agreement": agreement, "account": FLEET, "period": "2026-06"});
    let (status, evidence) = post(&owner, "withdrawal/evidence", writer(), &scope).await;
    assert_eq!(status, StatusCode::OK);
    let lines = evidence["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "only the agreement's own line: {evidence}");
    assert_eq!(
        (&lines[0]["left"], &lines[0]["credit"]),
        (&json!("11.90"), &Value::Null)
    );
    let line = lines[0]["line"].clone();
    let ask = |amount: &str| json!({"agreement": agreement, "account": FLEET, "period": "2026-06", "line": line, "amount": amount});

    // No approved case, no credit; a writer without finance, none either.
    assert_eq!(
        post(&owner, "withdrawal/review", dual(), &ask("11.90"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    *case.lock().unwrap() = json!({"agreement":agreement,"account":FLEET,"stage":"approved","decision":{"billing":"review_required","operation":"b".repeat(64)}});
    assert_eq!(
        post(&owner, "withdrawal/review", writer(), &ask("11.90"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&owner, "withdrawal/review", finance(), &ask("11.90"))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        post(&owner, "withdrawal/review", dual(), &ask("11.91"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    // Another agreement's line is not this withdrawal's.
    let other = json!({"agreement": "b".repeat(64), "account": FLEET, "period": "2026-06", "line": line, "amount": "1.00"});
    assert_ne!(
        post(&owner, "withdrawal/review", dual(), &other).await.0,
        StatusCode::OK
    );

    let (status, ready) = post(&owner, "withdrawal/review", dual(), &ask("11.90")).await;
    assert_eq!((status, &ready["left"]), (StatusCode::OK, &json!("0.00")));
    let mut confirm = ask("11.90");
    confirm["review"] = ready["review"].clone();
    // The case changed since the review: the token no longer confirms.
    case.lock().unwrap()["decision"]["operation"] = json!("c".repeat(64));
    assert_eq!(
        post(&owner, "withdrawal/confirm", dual(), &confirm).await.0,
        StatusCode::CONFLICT
    );
    case.lock().unwrap()["decision"]["operation"] = json!("b".repeat(64));
    let (status, done) = post(&owner, "withdrawal/confirm", dual(), &confirm).await;
    assert_eq!(
        (status, &done["state"]),
        (StatusCode::OK, &json!("credited"))
    );
    assert_eq!(
        post(&owner, "withdrawal/confirm", dual(), &confirm).await.1,
        done
    );

    until(&owner, "credit/", "accepted").await;
    let negative = konto.takes(3).await[2].json()[0]["data"].clone();
    assert_eq!(negative["corrects"], line);
    assert_eq!(negative["gross_amount"]["value"], "-11.90");
    let (_, evidence) = post(&owner, "withdrawal/evidence", writer(), &scope).await;
    assert_eq!(evidence["lines"][0]["left"], "0.00");
    assert_eq!(evidence["lines"][0]["credit"], done["credit"]);
    assert_eq!(
        post(&owner, "withdrawal/review", dual(), &ask("0.01"))
            .await
            .0,
        StatusCode::CONFLICT
    );
    owner.kill().await;
}
