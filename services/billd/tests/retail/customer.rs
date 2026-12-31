//! Evidence for customer-invoice-access/SR-343 against the billing owner's HTTP boundary.
use super::{
    CustomerAccess, Scratch, cdr, env, fixture, json_call, june, provider_with_customers, run,
    signed_delivery, writer,
};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const DRIVER: &str = "vehicle-driver";
const RECEIPT: &str = "http://127.0.0.1:9001/r/AAAAAAAAAAAAAAAAAAAAAA";

async fn customer(
    owner: &billd::daemon::Running,
    route: &str,
    session: &str,
    input: &Value,
) -> reqwest::Response {
    let response = reqwest::Client::new()
        .post(format!("http://{}/v1/billd/customer/{route}", owner.http))
        .bearer_auth(session)
        .json(input)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    response
}

fn grants(subject: &str, accounts: &[&str], agreements: &[Value]) -> Value {
    json!({"subject":subject, "accounts":accounts, "agreements":agreements})
}

async fn issue(owner: &billd::daemon::Running) -> Value {
    let mut req = june();
    req["review"] = json_call(owner, "review", &req).await["review"].clone();
    json_call(owner, "close", &req).await
}

async fn statement(
    owner: &billd::daemon::Running,
    offer: &emob_service::estate::RetailOffer,
    n: i64,
    receipt: &str,
) -> String {
    let cdr = cdr(offer, n);
    let key = cdr.key.to_string();
    let data = json!({
        "cdr":cdr, "token":{"issuer":offer.terms.provider,"contract_id":"driver-a"},
        "retail":{"agreement":"a".repeat(64), "reference":offer.reference}, "receipt":receipt
    });
    assert_eq!(signed_delivery(owner, &key, data).await, StatusCode::OK);
    key
}

#[tokio::test]
async fn only_the_assigned_agreement_discovers_its_verified_receipts() {
    let (profile, offer) = fixture();
    let agreement = json!({"agreement":"a".repeat(64), "emaid":"driver-a","reference":offer.reference,"point":offer.terms.point});
    let access = CustomerAccess::start().await;
    access.grant(
        DRIVER,
        grants("driver", &[], std::slice::from_ref(&agreement)),
    );
    let driver = access.token(DRIVER);
    let url = provider_with_customers(Arc::new(Mutex::new(profile)), access.clone()).await;
    let dir = Scratch::new("customer-receipt");
    let owner = run(&dir, &url, env()).await;
    issue(&owner).await;
    let key = statement(&owner, &offer, 1, RECEIPT).await;
    statement(
        &owner,
        &offer,
        2,
        "https://another.example/r/AAAAAAAAAAAAAAAAAAAAAA",
    )
    .await;
    statement(
        &owner,
        &offer,
        3,
        "http://127.0.0.1:9001/r/AAAAAAAAAAAAAAAAAAAAAA?customer=x",
    )
    .await;
    let end = cdr(&offer, 1)
        .ended_at
        .to_offset(time::macros::offset!(+2))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let expected = json!([{"agreement":agreement["agreement"],"source":key,"receipt":RECEIPT,"point":offer.terms.point,"kwh":"10","ended_at":end}]);
    let list = customer(&owner, "history", &driver, &json!({}))
        .await
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(list["receipts"], expected);
    assert!(
        list.get("invoices").is_none(),
        "the bill is the account system's"
    );
    assert_eq!(list["next_page"], Value::Null);
    // Neither a document nor a balance is served: both are the account system's.
    for route in ["document", "balance-basis"] {
        let gone = reqwest::Client::new()
            .post(format!("http://{}/v1/billd/customer/{route}", owner.http))
            .bearer_auth(&driver)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(gone.status(), StatusCode::NOT_FOUND, "{route}");
    }
    // 064-the-estate-among-others/SR-434
    // Only this provider's access token for this audience reads a history.
    let claims = |change: &dyn Fn(&mut Value)| {
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let mut claims = json!({
            "iss": access.idp.issuer, "sub": DRIVER,
            "aud": "https://emob.example/customer", "exp": now + 300,
        });
        change(&mut claims);
        claims
    };
    let genuine = claims(&|_| {});
    let taken = access.idp.sign("at+jwt", &genuine);
    assert_eq!(
        customer(&owner, "history", &taken, &json!({}))
            .await
            .status(),
        StatusCode::OK
    );
    for (name, bearer) in [
        (
            "another audience",
            access
                .idp
                .sign("at+jwt", &claims(&|c| c["aud"] = json!("emob-portal"))),
        ),
        (
            "expired",
            access.idp.sign("at+jwt", &claims(&|c| c["exp"] = json!(0))),
        ),
        ("an unknown key", access.idp.forge("at+jwt", &genuine)),
        ("an ID token", access.idp.sign("JWT", &genuine)),
        ("a staff token", writer().to_owned()),
    ] {
        assert_eq!(
            customer(&owner, "history", &bearer, &json!({}))
                .await
                .status(),
            StatusCode::UNAUTHORIZED,
            "{name}"
        );
    }
    for field in ["emaid", "reference", "agreement", "point"] {
        let mut wrong = agreement.clone();
        wrong[field] = if field == "point" {
            json!("DE*AAA*E1000")
        } else {
            json!("somebody-else")
        };
        access.grant(DRIVER, grants("driver", &[], &[wrong]));
        let history = customer(&owner, "history", &driver, &json!({}))
            .await
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(history["receipts"], json!([]), "{field}");
    }
    owner.kill().await;
}

#[tokio::test]
async fn customer_pages_are_bounded_and_the_receipt_index_replays() {
    let (profile, offer) = fixture();
    let agreement = json!({"agreement":"a".repeat(64), "emaid":"driver-a","reference":offer.reference,"point":offer.terms.point});
    let access = CustomerAccess::start().await;
    access.grant(DRIVER, grants("driver", &[], &[agreement]));
    let driver = access.token(DRIVER);
    let url = provider_with_customers(Arc::new(Mutex::new(profile)), access).await;
    let dir = Scratch::new("customer-receipt-pages");
    let env = env();
    let owner = run(&dir, &url, Arc::clone(&env)).await;
    for n in 1..=27 {
        statement(&owner, &offer, n, RECEIPT).await;
    }
    owner.kill().await;
    let owner = run(&dir, &url, env).await;
    let first = customer(&owner, "history", &driver, &json!({}))
        .await
        .json::<Value>()
        .await
        .unwrap();
    let second = customer(&owner, "history", &driver, &json!({"page":1}))
        .await
        .json::<Value>()
        .await
        .unwrap();
    let first_rows = first["receipts"].as_array().unwrap();
    let second_rows = second["receipts"].as_array().unwrap();
    assert_eq!(first_rows.len(), 25);
    assert_eq!(first["next_page"], 1);
    assert_eq!(second_rows.len(), 2);
    assert!(second["next_page"].is_null());
    let all: std::collections::BTreeSet<_> = first_rows
        .iter()
        .chain(second_rows)
        .map(|r| r["source"].as_str().unwrap())
        .collect();
    assert_eq!(all.len(), 27);
    assert_eq!(first_rows[0]["source"], cdr(&offer, 27).key.to_string());
    assert_eq!(second_rows[1]["source"], cdr(&offer, 1).key.to_string());
    owner.kill().await;
}
