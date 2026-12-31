//! Energy a car fed back: its own line on the driver's month, and never on a
//! partner's invoice.
use super::a_month_reaches_the_account_system::{close, until};
use super::account_system::Konto;
use super::{
    CustomerAccess, FLEET, Scratch, cdr, dec, deliver, env, fixture, provider_with_customers,
    session, signed_delivery,
};
use axum::http::StatusCode;
use emob_cdr::{Cdr, FeedBackCredit};
use emob_core::Direction;
use emob_service::estate::RetailOffer;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use time::macros::datetime;

const JULY: time::OffsetDateTime = datetime!(2026-07-01 00:00 UTC);

/// The fixture with a price for fed-back energy, on a private person's account
/// or on the fleet's.
fn paying(private: bool) -> (Value, RetailOffer) {
    let (mut profile, mut offer) = fixture();
    offer.terms.base.feed_back = Some(dec("0.30"));
    offer.reference = offer.terms.reference();
    for agreement in profile["agreements"].as_array_mut().unwrap() {
        agreement["offer"] = serde_json::to_value(&offer).unwrap();
    }
    if private {
        profile["account"]["kind"] = json!("private");
        profile["account"].as_object_mut().unwrap().remove("vat_id");
    }
    (profile, offer)
}

/// `billd` with the tax adviser's answer in its estate.
async fn started(dir: &Scratch, url: &str, konto: &str) -> billd::daemon::Running {
    let mut estate = super::estate_for(url, konto);
    estate.billing.feed_back_vat = Some(emob_service::estate::FeedBackVat::NotSubject);
    super::run_estate(dir, estate, env(), JULY).await
}

/// 10 kWh fed back in session `n`, with its credit.
fn fed_back(offer: &RetailOffer, n: i64) -> (Cdr, FeedBackCredit) {
    let (_, evidence) = session(n, "ignored", "150.0", "160.0");
    let mut record = cdr(offer, n);
    record.key.id = format!("retail-{n}-V2G").parse().unwrap();
    record.direction = Direction::Export;
    record.cost = None;
    let mut reference = emob_cdr::EvidenceRef::from_evidence(&evidence, "OCMF");
    reference.direction = Some(Direction::Export);
    record.evidence = Some(reference);
    let credit = FeedBackCredit::of(&record, &offer.terms.base)
        .unwrap()
        .unwrap();
    (record, credit)
}

fn data(offer: &RetailOffer, record: &Cdr, credit: Option<&FeedBackCredit>) -> Value {
    let mut data = json!({
        "cdr": record,
        "token": {"issuer": offer.terms.provider, "contract_id": "driver-a"},
        "retail": {"agreement": "a".repeat(64), "reference": offer.reference},
    });
    if let Some(credit) = credit {
        data["feed_back"] = json!(credit);
    }
    data
}

// 074-feed-back-charging/SR-518, FR-005
#[tokio::test]
async fn sr_518_energy_fed_back_is_its_own_line_and_takes_nothing_off_the_draw() {
    let (profile, offer) = paying(true);
    let customers = CustomerAccess::start().await;
    customers.grant(
        "driver",
        json!({"subject": "driver", "accounts": [], "agreements": [{
            "agreement": "a".repeat(64), "emaid": "driver-a",
            "reference": offer.reference, "point": offer.terms.point}]}),
    );
    let driver = customers.token("driver");
    let url = provider_with_customers(Arc::new(Mutex::new(profile)), customers).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("feed-back-month");
    let running = started(&dir, &url, &konto.url).await;
    assert_eq!(deliver(&running, &offer, 1, true).await, StatusCode::OK);
    let without = super::json_call(&running, "review", &super::june()).await;

    let (record, credit) = fed_back(&offer, 1);
    let key = record.key.to_string();
    let delivered = data(&offer, &record, Some(&credit));
    assert_eq!(
        signed_delivery(&running, &key, delivered.clone()).await,
        StatusCode::OK
    );
    assert_eq!(
        signed_delivery(&running, &key, delivered).await,
        StatusCode::OK,
        "again"
    );

    let month = close(&running).await;
    assert_eq!(month["state"], "closed", "{month:#}");
    // The draw's sums are what they were; the credit stands beside them.
    for sum in ["net", "tax", "gross"] {
        assert_eq!(month[sum], without[sum], "{sum}");
    }
    assert_eq!(month["fed_back"], "3.00");
    let payable = |month: &Value| dec(month["payable"].as_str().unwrap());
    assert_eq!(payable(&month), payable(&without) - dec("3.00"));

    until(&running, "month/", "accepted").await;
    let sent = konto.seen().last().unwrap().json();
    let line = sent
        .as_array()
        .unwrap()
        .iter()
        .map(|event| &event["data"])
        .find(|data| data["product"] == "FEED_BACK")
        .expect("a line of its own");
    assert_eq!(line["gross_amount"]["value"], "-3.00");
    assert_eq!(line["tax_category"], "O");
    assert_eq!(line["tax_exemption"]["code"], "VATEX-EU-O");
    assert!(line.get("tax_rate").is_none());
    assert!(
        line["description"]
            .as_str()
            .unwrap()
            .contains("10 kWh zurückgespeist")
    );
    let charging = sent
        .as_array()
        .unwrap()
        .iter()
        .map(|event| &event["data"])
        .find(|data| data["product"] == "CHARGING")
        .expect("the draw");
    assert_eq!(charging["tax_category"], "S");

    // The driver reads both, and what the car earned.
    let history: Value = reqwest::Client::new()
        .post(format!("http://{}/v1/billd/customer/history", running.http))
        .bearer_auth(driver)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(history["receipts"][0]["earned"], "3.00", "{history:#}");
    assert_eq!(history["receipts"][0]["kwh"], "10");

    // A late charge re-closes the month: the credit is taken back with the
    // opposite sign and given again.
    assert_eq!(deliver(&running, &offer, 2, true).await, StatusCode::OK);
    let again = close(&running).await;
    assert_eq!(again["fed_back"], "3.00");
    until(&running, &format!("month/{FLEET}/2026-06/2"), "accepted").await;
    let sent = konto.seen().last().unwrap().json();
    let amounts: Vec<&str> = sent
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["data"]["product"] == "FEED_BACK")
        .map(|event| event["data"]["gross_amount"]["value"].as_str().unwrap())
        .collect();
    assert_eq!(amounts, ["3.00", "-3.00"]);
}

// 074-feed-back-charging/FR-005
#[tokio::test]
async fn a_month_a_car_only_fed_back_in_is_a_credit() {
    let (mut profile, offer) = paying(true);
    let mut free = offer;
    free.terms.fees.monthly = dec("0");
    free.reference = free.terms.reference();
    for agreement in profile["agreements"].as_array_mut().unwrap() {
        agreement["offer"] = serde_json::to_value(&free).unwrap();
    }
    let url = super::provider(Arc::new(Mutex::new(profile))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("feed-back-only");
    let running = started(&dir, &url, &konto.url).await;
    let (record, credit) = fed_back(&free, 1);
    let status = signed_delivery(
        &running,
        &record.key.to_string(),
        data(&free, &record, Some(&credit)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let month = close(&running).await;
    assert_eq!(month["payable"], "-3.00", "{month:#}");
    assert_eq!(month["gross"], "0.00");
    until(&running, "month/", "accepted").await;
}

// 074-feed-back-charging/FR-005
#[tokio::test]
async fn a_business_is_not_credited_and_the_clerk_reads_why() {
    let (profile, offer) = paying(false);
    let url = super::provider(Arc::new(Mutex::new(profile))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("feed-back-fleet");
    let running = started(&dir, &url, &konto.url).await;
    let (record, credit) = fed_back(&offer, 1);
    let key = record.key.to_string();
    let status = signed_delivery(&running, &key, data(&offer, &record, Some(&credit))).await;
    assert_eq!(status, StatusCode::OK);
    let month = close(&running).await;
    assert_eq!(month["state"], "closed", "the fees are billed");
    assert!(month.get("fed_back").is_none());
    assert_eq!(
        month["set_aside"],
        json!([{"source": key, "reason": "feed_back_of_a_business"}])
    );
}

// 074-feed-back-charging/SR-519
#[tokio::test]
async fn sr_519_a_month_waits_while_nobody_said_how_a_credit_is_taxed() {
    let (profile, offer) = paying(true);
    let url = super::provider(Arc::new(Mutex::new(profile))).await;
    let dir = Scratch::new("feed-back-vat");
    let running = super::run_with(&dir, &url, env(), super::NOWHERE, JULY).await;
    let (record, credit) = fed_back(&offer, 1);
    let key = record.key.to_string();
    let status = signed_delivery(&running, &key, data(&offer, &record, Some(&credit))).await;
    assert_eq!(status, StatusCode::OK);
    let review = super::json_call(&running, "review", &super::june()).await;
    assert_eq!(review["state"], "held");
    assert_eq!(
        review["withheld"],
        json!([{"source": key, "reason": "feed_back_vat_not_stated"}])
    );
}

// 074-feed-back-charging/SR-520
#[tokio::test]
async fn sr_520_no_partner_is_billed_for_and_no_partner_paid_for_energy_fed_back() {
    let (profile, offer) = paying(true);
    let url = super::provider(Arc::new(Mutex::new(profile))).await;
    let dir = Scratch::new("feed-back-partner");
    let mut estate = super::estate_for(&url, super::NOWHERE);
    let partner: billd::daemon::Estate = emob_service::estate::from_str(&super::ESTATE).unwrap();
    estate.partners = partner.partners;
    let issuer: emob_core::PartyId = "NL*TNM".parse().unwrap();
    estate.partners[0].party = issuer.clone();
    let running = super::run_estate(&dir, estate, env(), JULY).await;
    let (record, credit) = fed_back(&offer, 1);
    let key = record.key.to_string();

    // To a partner's driver, with or without a credit.
    let mut foreign = data(&offer, &record, Some(&credit));
    foreign["token"]["issuer"] = json!(issuer);
    let refused = StatusCode::UNPROCESSABLE_ENTITY;
    assert_eq!(signed_delivery(&running, &key, foreign).await, refused);
    let mut bare = data(&offer, &record, None);
    bare["token"]["issuer"] = json!(issuer);
    assert_eq!(signed_delivery(&running, &key, bare).await, refused);
    // As a charge of the own driver, or with another amount.
    let charge = data(&offer, &record, None);
    assert_eq!(signed_delivery(&running, &key, charge).await, refused);
    let mut more = credit.clone();
    more.amount = emob_core::Money::new(dec("30"), emob_core::Currency::EUR);
    let more = data(&offer, &record, Some(&more));
    assert_eq!(signed_delivery(&running, &key, more).await, refused);
    // And a draw with a credit.
    let draw = cdr(&offer, 1);
    let paid = data(&offer, &draw, Some(&credit));
    assert_eq!(
        signed_delivery(&running, &draw.key.to_string(), paid).await,
        refused
    );
    assert_eq!(running.books.lock().unwrap().state().received().count(), 0);
}
