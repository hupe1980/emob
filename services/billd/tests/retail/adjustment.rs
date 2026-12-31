//! A credit is a negative line on one handed-over line: never past what is
//! left, and never sent before the month it corrects.
use super::a_month_reaches_the_account_system::{close, until};
use super::account_system::Konto;
use super::{
    FLEET, NOWHERE, Scratch, dual, env, finance, fixture, journalled, provider, reader, run_with,
    second_finance_writer, writer,
};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use time::macros::datetime;

const JULY: time::OffsetDateTime = datetime!(2026-07-01 00:00 UTC);

pub(super) async fn post(
    owner: &billd::daemon::Running,
    route: &str,
    token: &str,
    data: &Value,
) -> (StatusCode, Value) {
    let reply = reqwest::Client::new()
        .post(format!("http://{}/v1/billd/{route}", owner.http))
        .bearer_auth(token)
        .json(data)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.headers()["cache-control"], "private, no-store");
    (reply.status(), reply.json().await.unwrap_or(Value::Null))
}

fn credit(line: &Value, amount: &str) -> Value {
    json!({"account": FLEET, "period": "2026-06", "line": line, "amount": amount, "reason": "goodwill"})
}

// 064-the-estate-among-others/SR-425
#[tokio::test]
async fn sr_425_a_credit_never_passes_what_is_left_and_names_its_original() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("line-credit");
    let keys = env();
    let owner = run_with(&dir, &url, Arc::clone(&keys), &konto.url, JULY).await;
    close(&owner).await;
    until(&owner, "month/", "accepted").await;

    let scope = json!({"account": FLEET, "period": "2026-06"});
    for token in [writer(), reader(), finance()] {
        let (status, _) = post(&owner, "adjustment/lookup", token, &scope).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "finance and write, both");
    }
    let (status, found) = post(&owner, "adjustment/lookup", dual(), &scope).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(found["revision"], 1);
    let line = found["lines"][0]["line"].clone();
    assert_eq!(found["lines"][0]["left"], "11.90");
    assert_eq!(
        line,
        konto.seen()[1].json()[2]["id"],
        "the handed-over reference"
    );

    // No request names an invoice number.
    let mut numbered = credit(&line, "1.00");
    numbered["number"] = json!("MSP-1");
    assert_ne!(
        post(&owner, "adjustment/review", dual(), &numbered).await.0,
        StatusCode::OK
    );
    for wrong in ["0", "-1.00", "1.005", "viel"] {
        let (status, _) = post(&owner, "adjustment/review", dual(), &credit(&line, wrong)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{wrong}");
    }
    let (status, _) = post(&owner, "adjustment/review", dual(), &credit(&line, "11.91")).await;
    assert_eq!(status, StatusCode::CONFLICT, "past what is left");
    let unknown = json!("PAYER-FLEET/2026-06/0000000000000000");
    let (status, _) = post(
        &owner,
        "adjustment/review",
        dual(),
        &credit(&unknown, "1.00"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, ready) = post(&owner, "adjustment/review", dual(), &credit(&line, "4.00")).await;
    assert_eq!(
        (status, &ready["state"], &ready["left"]),
        (StatusCode::OK, &json!("ready"), &json!("7.90"))
    );
    let mut confirm = credit(&line, "4.00");
    confirm["review"] = ready["review"].clone();
    // Another person's review token confirms nothing.
    let (status, _) = post(
        &owner,
        "adjustment/confirm",
        second_finance_writer(),
        &confirm,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, done) = post(&owner, "adjustment/confirm", dual(), &confirm).await;
    assert_eq!(
        (status, &done["state"]),
        (StatusCode::OK, &json!("credited"))
    );
    // A lost answer is asked for again and credits nothing twice.
    assert_eq!(
        post(&owner, "adjustment/confirm", dual(), &confirm).await.1["credit"],
        done["credit"]
    );
    let handed = until(&owner, "credit/", "accepted").await;
    assert_eq!(handed["kind"], "credit");
    let seen = konto.takes(3).await;
    let batch = seen[2].json();
    assert_eq!(seen[2].id, handed["reference"]);
    assert_eq!(batch.as_array().unwrap().len(), 1);
    let negative = &batch[0]["data"];
    assert_eq!(negative["corrects"], line);
    assert_eq!(negative["gross_amount"]["value"], "-4.00");
    assert_eq!(negative["client_reference"], done["credit"]);
    assert_eq!(negative["section"], "laden");

    let (_, found) = post(&owner, "adjustment/lookup", dual(), &scope).await;
    assert_eq!(found["lines"][0]["left"], "7.90");
    assert_eq!(found["lines"][1]["left"], "11.90");
    let (status, _) = post(&owner, "adjustment/review", dual(), &credit(&line, "7.91")).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "what is left counts the credit"
    );
    // A correction is never corrected.
    let (status, _) = post(
        &owner,
        "adjustment/review",
        dual(),
        &credit(&done["credit"], "1.00"),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!journalled(&owner).contains("<Invoice") && !journalled(&owner).contains("CreditNote"));

    // The credit survives a restart: what is left is still what is left.
    owner.kill().await;
    let owner = run_with(&dir, &url, keys, &konto.url, JULY).await;
    let (_, found) = post(&owner, "adjustment/lookup", dual(), &scope).await;
    assert_eq!(found["lines"][0]["left"], "7.90");
    assert_eq!(konto.seen().len(), 3, "nothing is sent twice");
    owner.kill().await;
}

// 064-the-estate-among-others/SR-425
#[tokio::test]
async fn sr_425_a_credit_on_a_month_not_yet_accepted_waits_behind_it() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let dir = Scratch::new("line-credit-waits");
    let keys = env();
    let away = run_with(&dir, &url, Arc::clone(&keys), NOWHERE, JULY).await;
    close(&away).await;
    let scope = json!({"account": FLEET, "period": "2026-06"});
    let (_, found) = post(&away, "adjustment/lookup", dual(), &scope).await;
    let line = found["lines"][0]["line"].clone();
    let (_, ready) = post(&away, "adjustment/review", dual(), &credit(&line, "2.00")).await;
    let mut confirm = credit(&line, "2.00");
    confirm["review"] = ready["review"].clone();
    assert_eq!(
        post(&away, "adjustment/confirm", dual(), &confirm).await.0,
        StatusCode::OK
    );
    until(&away, "holder/", "waiting").await;
    until(&away, "credit/", "due").await;
    away.kill().await;

    let konto = Konto::start().await;
    let back = run_with(&dir, &url, keys, &konto.url, JULY).await;
    until(&back, "credit/", "accepted").await;
    let order: Vec<String> = konto.seen().iter().map(|s| s.id.clone()).collect();
    assert!(
        order[0].starts_with("holder/") && order[1].starts_with("month/"),
        "{order:?}"
    );
    assert!(
        order[2].starts_with("credit/"),
        "the credit is never sent first: {order:?}"
    );
    back.kill().await;
}
