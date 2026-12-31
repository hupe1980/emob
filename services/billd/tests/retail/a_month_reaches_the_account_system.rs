//! A closed month reaches the account system: the holder first, sections
//! before lines, the same bytes on every retry, and nothing past a refusal.
use super::account_system::Konto;
use super::{
    FLEET, KONTO_SECRET, KONTO_TOKEN, NOWHERE, Scratch, call, deliver, dual, env, estate_for,
    finance, fixture, journalled, json_call, june, provider, run_estate, run_with,
};
use axum::http::StatusCode;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use time::macros::datetime;

const JULY: time::OffsetDateTime = datetime!(2026-07-01 00:00 UTC);

pub(super) async fn close(running: &billd::daemon::Running) -> Value {
    let mut request = june();
    request["review"] = json_call(running, "review", &request).await["review"].clone();
    json_call(running, "close", &request).await
}

pub(super) async fn handovers(running: &billd::daemon::Running, token: &str) -> reqwest::Response {
    reqwest::Client::new()
        .get(format!("http://{}/v1/billd/handovers", running.http))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
}

/// Wait until the handover whose reference starts with `prefix` is in `state`.
pub(super) async fn until(running: &billd::daemon::Running, prefix: &str, state: &str) -> Value {
    let mut last = Value::Null;
    for _ in 0..400 {
        last = handovers(running, finance()).await.json().await.unwrap();
        let found = last["items"].as_array().unwrap().iter().find(|item| {
            item["reference"].as_str().unwrap().starts_with(prefix) && item["state"] == state
        });
        if let Some(found) = found {
            return found.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("{prefix} never was {state}: {last:#}");
}

/// Ask for a refused handover to be sent again.
pub(super) async fn resend(
    running: &billd::daemon::Running,
    reference: &str,
    token: &str,
) -> StatusCode {
    // A reference holds slashes: one path segment, encoded.
    let reference = reference.replace('/', "%2F");
    reqwest::Client::new()
        .post(format!(
            "http://{}/v1/billd/handovers/{reference}/resend",
            running.http
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap()
        .status()
}

/// `sha256:<hex>` over the JSON of what a line was rated from.
fn evidence(of: &Value) -> String {
    use sha2::Digest as _;
    format!(
        "sha256:{}",
        hex::encode(sha2::Sha256::digest(of.to_string()))
    )
}

fn gross(event: &Value) -> Decimal {
    event["data"]["gross_amount"]["value"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap()
}

// 064-the-estate-among-others/SR-423, SR-424, SR-427, SR-464
#[tokio::test]
async fn the_holder_goes_first_and_a_retry_sends_the_same_bytes_under_the_same_id() {
    let (roster, offer) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("handover-replay");
    let env = env();
    let first = run_with(&dir, &url, Arc::clone(&env), &konto.url, JULY).await;
    // The answer to the month's batch is lost.
    konto.answer(200, &[], r#"{"use":"now"}"#);
    konto.answer(503, &[], "");
    close(&first).await;
    let seen = konto.takes(2).await;
    until(&first, "month/", "waiting").await;
    first.kill().await;

    assert_eq!(seen[0].path, format!("accounts/{FLEET}/holder"));
    let holder = seen[0].json();
    assert_eq!(holder["client_reference"], seen[0].id);
    assert!(seen[0].id.starts_with(&format!("holder/{FLEET}/")));
    assert_eq!(holder["producer"], "emob");
    assert_eq!(holder["holder"], format!("emob:holder/{FLEET}"));
    assert_eq!(
        holder["contracts"],
        json!([
            format!("emob:agreement/{}", "a".repeat(64)),
            format!("emob:agreement/{}", "b".repeat(64))
        ])
    );
    assert_eq!(holder["party"]["kind"], "organization");
    assert_eq!(holder["valid_from"], "2026-07-01");

    // Sections before charges, one event id per reference, the close's instant on each.
    assert_eq!(
        (seen[1].path.as_str(), seen[1].id.as_str()),
        ("events", "month/PAYER-FLEET/2026-06/1")
    );
    let batch = seen[1].json();
    let types: Vec<_> = batch
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(
        types,
        [
            "de.emob.bill-section.stated",
            "de.emob.bill-section.stated",
            "de.emob.charge.rated",
            "de.emob.charge.rated"
        ]
    );
    assert_eq!(batch[0]["data"]["key"], "laden");
    assert_eq!(batch[1]["data"]["key"], "laden-2");
    assert_eq!(batch[2]["id"], batch[2]["data"]["client_reference"]);
    assert_eq!(batch[2]["partitionkey"], format!("account/{FLEET}"));
    assert_eq!(batch[2]["time"], "2026-07-01T00:00:00Z");
    assert_eq!(batch[2]["data"]["product"], "FEE");
    assert_eq!(batch[2]["data"]["tax_rate"], "0.19");
    // A line's digest is over what it was rated from.
    assert_eq!(
        batch[2]["data"]["rating_evidence_digest"],
        evidence(&json!([
            "fee/1",
            "a".repeat(64),
            offer.reference,
            "2026-06-01"
        ]))
    );
    let sum: Decimal = batch.as_array().unwrap()[2..].iter().map(gross).sum();
    assert_eq!(sum.to_string(), "23.80", "the lines sum to the payable");

    // Killed between send and answer; a day later the same batch goes again.
    let second = run_with(&dir, &url, env, &konto.url, datetime!(2026-07-02 09:00 UTC)).await;
    let seen = konto.takes(3).await;
    until(&second, "month/", "accepted").await;
    assert_eq!(seen[2].id, seen[1].id);
    assert_eq!(seen[2].body, seen[1].body, "byte for byte");
    assert_eq!(
        konto.seen().len(),
        3,
        "the accepted holder is not sent again"
    );

    // No configured secret in the journal or in what the daemon says of itself.
    let about = reqwest::get(format!("http://{}/about", second.ops))
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    for secret in [
        KONTO_TOKEN,
        KONTO_SECRET,
        "a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ",
    ] {
        assert!(!journalled(&second).contains(secret) && !about.contains(secret));
    }

    // A late charge re-closes the month: what stood is taken back, then the new lines.
    assert_eq!(deliver(&second, &offer, 1, true).await, StatusCode::OK);
    let again = close(&second).await;
    assert_eq!(again["payable"], "30.10");
    let seen = konto.takes(4).await;
    until(&second, "month/PAYER-FLEET/2026-06/2", "accepted").await;
    assert_eq!(seen[3].id, "month/PAYER-FLEET/2026-06/2");
    let batch = seen[3].json();
    let charges: Vec<&Value> = batch
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == "de.emob.charge.rated")
        .collect();
    let first_lines: Vec<Value> = seen[1].json().as_array().unwrap()[2..]
        .iter()
        .map(|e| e["id"].clone())
        .collect();
    assert_eq!(
        charges[..2]
            .iter()
            .map(|e| e["data"]["corrects"].clone())
            .collect::<Vec<_>>(),
        first_lines,
        "one negative line per line of the close before, first"
    );
    assert!(
        charges[2..]
            .iter()
            .all(|e| e["data"].get("corrects").is_none())
    );
    let record = super::cdr(&offer, 1);
    let payloads: Vec<String> = record
        .evidence
        .as_ref()
        .unwrap()
        .payload_digests
        .iter()
        .map(hex::encode)
        .collect();
    assert!(!payloads.is_empty());
    let session = charges
        .iter()
        .find(|e| e["data"]["product"] == "CHARGING")
        .unwrap();
    assert_eq!(
        session["data"]["rating_evidence_digest"],
        evidence(&json!([
            "session/1",
            record.key.to_string(),
            payloads,
            offer.reference
        ]))
    );
    let net: Decimal = sum + charges.iter().map(|e| gross(e)).sum::<Decimal>();
    assert_eq!(
        net.to_string(),
        "30.10",
        "the account nets to the new payable"
    );
    assert_eq!(konto.seen().len(), 4, "the holder did not change");
    second.kill().await;
}

// 064-the-estate-among-others/SR-428, SR-429, SR-430, SR-465
#[tokio::test]
async fn a_refusal_stops_the_account_and_is_kept_bounded() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let elsewhere = Konto::start().await;
    let dir = Scratch::new("handover-refused");
    let env = env();
    let running = run_with(&dir, &url, Arc::clone(&env), &konto.url, JULY).await;
    // A redirect is never followed, least of all to another host.
    konto.answer(
        307,
        &[("location", &format!("{}/accounts/x/holder", elsewhere.url))],
        "",
    );
    close(&running).await;
    let refused = until(&running, "holder/", "refused").await;
    assert_eq!(refused["status"], 307);
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    assert!(elsewhere.seen().is_empty());
    assert_eq!(
        konto.seen().len(),
        1,
        "refused is not retried, and the month waits behind it"
    );
    let listed: Value = handovers(&running, finance()).await.json().await.unwrap();
    let month = &listed["items"][0];
    assert_eq!(
        (&month["kind"], &month["state"]),
        (&json!("month"), &json!("due"))
    );
    assert_eq!(month["settled"], "0.00");
    let today: Value = reqwest::Client::new()
        .get(format!("http://{}/v1/billd/today", running.http))
        .bearer_auth(finance())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        today["handovers"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["reference"] == refused["reference"]),
        "{today}"
    );

    // A 404 for an account the account system erased: its title, and no retry.
    // The problem's detail may quote the person and is not kept for a holder.
    let holder = refused["reference"].as_str().unwrap().to_owned();
    let gone =
        json!({"title": "Konto gelöscht\u{1b}[31m", "detail": "Erika Mustermann, Musterweg 1"});
    konto.answer(404, &[], &gone.to_string());
    assert_eq!(
        resend(&running, &holder, dual()).await,
        StatusCode::ACCEPTED
    );
    let seen = konto.takes(2).await;
    assert_eq!(
        seen[1].body, seen[0].body,
        "the same holder under the same key"
    );
    assert_eq!(seen[1].id, seen[0].id);
    let status = |want: u64| {
        let running = &running;
        async move {
            loop {
                let item = until(running, "holder/", "refused").await;
                if item["status"] == want {
                    break item;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        }
    };
    assert_eq!(status(404).await["reason"], "Konto gelöscht[31m");
    assert!(!journalled(&running).contains("Mustermann"));

    // A 10 MB answer is cut at its bound: the journal grows by two short facts.
    konto.answer(422, &[], &"Erika Mustermann ".repeat(600_000));
    let before = journalled(&running).len();
    assert_eq!(
        resend(&running, &holder, dual()).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(status(422).await["reason"], Value::Null);
    assert!(journalled(&running).len() - before < 1024);
    assert!(!journalled(&running).contains("Mustermann"));
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(konto.seen().len(), 3, "a refusal is not retried");

    // The payer is erased: nothing is left to compose, and a resend says so.
    {
        use emob_service::journal::Journal as _;
        let books = running.books.lock().unwrap();
        let erased = books
            .journal()
            .erase(FLEET, &emob_service::Actor::operator("privacy").unwrap())
            .unwrap();
        assert_eq!(erased, 1, "the month and its section keys, one entry");
    }
    running.kill().await;
    let running = run_with(&dir, &url, env, &konto.url, JULY).await;
    assert_eq!(
        resend(&running, &holder, dual()).await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let facts = journalled(&running);
    assert!(
        !facts.contains(&"a".repeat(64)) && !facts.contains("driver-a"),
        "{facts}"
    );
    assert_eq!(konto.seen().len(), 3);
    running.kill().await;
}

// 064-the-estate-among-others/SR-427
#[tokio::test]
async fn an_account_system_that_is_away_is_one_fact_and_the_month_stays_closed() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let dir = Scratch::new("handover-away");
    let running = run_with(&dir, &url, env(), NOWHERE, JULY).await;
    let closed = close(&running).await;
    until(&running, "holder/", "waiting").await;
    // Several passes later it is still one answer.
    tokio::time::sleep(std::time::Duration::from_millis(3500)).await;
    let facts = journalled(&running);
    assert_eq!(
        facts.matches("\"fact\":\"handover_answered\"").count(),
        1,
        "{facts}"
    );
    assert_eq!(json_call(&running, "lookup", &june()).await, closed);
    let mut request = june();
    request["review"] = closed["review"].clone();
    assert_eq!(
        call(&running, "review", super::writer(), &june())
            .await
            .status(),
        StatusCode::OK
    );
    running.kill().await;
}

// 064-the-estate-among-others/SR-423
#[tokio::test]
async fn a_holder_that_changed_before_it_was_sent_is_superseded_not_sent() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let dir = Scratch::new("handover-superseded");
    let env = env();
    let away = run_with(&dir, &url, Arc::clone(&env), NOWHERE, JULY).await;
    close(&away).await;
    let due = until(&away, "holder/", "waiting").await;
    away.kill().await;

    // The estate moves the payer before the account system is back.
    let konto = Konto::start().await;
    let mut estate = estate_for(&url, &konto.url);
    let payer = estate
        .retail_accounts
        .iter_mut()
        .find(|a| a.id == FLEET)
        .unwrap();
    payer.street = "Neue Straße 5".into();
    let back = run_estate(&dir, estate, env, datetime!(2026-07-03 08:00 UTC)).await;
    let seen = konto.takes(2).await;
    until(&back, "month/", "accepted").await;
    let superseded = until(&back, "holder/", "superseded").await;
    assert_eq!(superseded["reference"], due["reference"]);
    assert_ne!(seen[0].id, due["reference"], "never under the old key");
    let holder = seen[0].json();
    assert_eq!(holder["postal_address"]["street"], "Neue Straße 5");
    assert_eq!(holder["valid_from"], "2026-07-03");
    assert_eq!(seen[1].path, "events");
    back.kill().await;
}

// 064-the-estate-among-others/SR-430
#[tokio::test]
async fn an_account_with_101_agreements_is_refused_at_close_naming_the_count() {
    let (mut roster, _) = fixture();
    let one = roster["agreements"][0].clone();
    roster["agreements"] = (0..101)
        .map(|n| {
            let mut agreement = one.clone();
            agreement["agreement"] = json!(format!("{n:064x}"));
            agreement["emaid"] = json!(format!("driver-{n}"));
            agreement
        })
        .collect();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let dir = Scratch::new("handover-101");
    let running = run_with(&dir, &url, env(), NOWHERE, JULY).await;
    let review = json_call(&running, "review", &june()).await;
    assert_eq!(review["state"], "held", "{}", review["withheld"]);
    assert_eq!(review["withheld"][0]["reason"], "101_agreements_exceed_100");
    assert!(review["review"].is_null(), "nothing to confirm");
    assert!(!journalled(&running).contains("month_closed"));
    running.kill().await;
}

// 064-the-estate-among-others/SR-424, SR-427
#[tokio::test]
async fn nothing_later_goes_past_a_refused_month_and_its_refusal_quotes_nothing() {
    let (roster, _) = fixture();
    let roster = Arc::new(Mutex::new(roster));
    let url = provider(Arc::clone(&roster)).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("handover-order");
    let running = run_with(&dir, &url, env(), &konto.url, JULY).await;
    // The detail, and a body that is no problem, repeat what was sent.
    let quoted = format!("QUOTED-LINE driver-a, emob:agreement/{}", "a".repeat(64));
    konto.answer(200, &[], r#"{"use":"now"}"#);
    konto.answer(
        422,
        &[],
        &json!({"title": "Abschnitt unbekannt", "detail": quoted}).to_string(),
    );
    close(&running).await;
    let month = until(&running, "month/", "refused").await;
    assert_eq!(month["reason"], "Abschnitt unbekannt");
    let month = month["reference"].as_str().unwrap().to_owned();
    konto.answer(502, &[], &format!("<html>{quoted}</html>"));
    assert_eq!(resend(&running, &month, dual()).await, StatusCode::ACCEPTED);
    konto.takes(3).await;
    konto.answer(400, &[], &format!("<html>{quoted}</html>"));
    konto.takes(4).await;
    let again = until(&running, "month/", "refused").await;
    assert_eq!(
        (&again["status"], &again["reason"]),
        (&json!(400), &Value::Null)
    );
    let facts = journalled(&running);
    assert!(
        !facts.contains("QUOTED-LINE") && !facts.contains("emob:agreement/"),
        "{facts}"
    );

    // A third agreement re-closes the month: its holder is due behind the refusal.
    {
        let mut roster = roster.lock().unwrap();
        let mut third = roster["agreements"][0].clone();
        third["agreement"] = json!("c".repeat(64));
        third["emaid"] = json!("driver-c");
        roster["agreements"].as_array_mut().unwrap().push(third);
    }
    assert_eq!(close(&running).await["revision"], 2);
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    assert_eq!(konto.seen().len(), 4, "nothing goes past the refused month");
    until(&running, "holder/", "due").await;

    assert_eq!(resend(&running, &month, dual()).await, StatusCode::ACCEPTED);
    let seen = konto.takes(7).await;
    until(&running, "month/PAYER-FLEET/2026-06/2", "accepted").await;
    let went: Vec<&str> = seen[4..].iter().map(|s| s.id.as_str()).collect();
    assert_eq!(went[0], month);
    assert!(went[1].starts_with("holder/"), "{went:?}");
    assert_eq!(went[2], "month/PAYER-FLEET/2026-06/2");
    assert_eq!(seen[5].json()["contracts"].as_array().unwrap().len(), 3);
    running.kill().await;
}

// 064-the-estate-among-others/SR-429
#[tokio::test]
async fn a_handover_the_account_system_cannot_take_yet_is_tried_ever_later() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("handover-backoff");
    let running = run_with(&dir, &url, env(), &konto.url, JULY).await;
    konto.answer(200, &[], r#"{"use":"now"}"#);
    for _ in 0..10 {
        konto.answer(500, &[], "");
    }
    close(&running).await;
    konto.takes(2).await;
    // Every second without a backoff: five by now. Doubling from one second: two.
    tokio::time::sleep(std::time::Duration::from_millis(4500)).await;
    let months = konto.seen().iter().filter(|s| s.path == "events").count();
    assert!((2..=3).contains(&months), "{months} tries in 4.5 s");
    assert_eq!(until(&running, "month/", "waiting").await["status"], 500);
    running.kill().await;
}

// 064-the-estate-among-others/SR-430
#[tokio::test]
async fn a_plan_name_the_account_system_cannot_head_a_section_with_holds_the_month() {
    let (roster, _) = fixture();
    let roster = Arc::new(Mutex::new(roster));
    let named = |length: usize| {
        let mut roster = roster.lock().unwrap();
        for agreement in roster["agreements"].as_array_mut().unwrap() {
            let mut offer: emob_service::estate::RetailOffer =
                serde_json::from_value(agreement["offer"].clone()).unwrap();
            offer.terms.name = "ü".repeat(length);
            offer.reference = offer.terms.reference();
            agreement["offer"] = json!(offer);
        }
    };
    let url = provider(Arc::clone(&roster)).await;
    let dir = Scratch::new("handover-title");
    let running = run_with(&dir, &url, env(), NOWHERE, JULY).await;
    named(81);
    let review = json_call(&running, "review", &june()).await;
    assert_eq!(review["state"], "held", "{}", review["withheld"]);
    let held: Vec<_> = review["withheld"].as_array().unwrap().iter().collect();
    assert_eq!(held.len(), 2, "once per agreement: {held:?}");
    assert!(held.iter().all(|h| h["reason"] == "offer_name_exceeds_80"));
    assert!(review["review"].is_null(), "nothing to confirm");
    // 80 characters, whatever their bytes, are a title.
    named(80);
    assert_eq!(
        json_call(&running, "review", &june()).await["state"],
        "ready"
    );
    running.kill().await;
}

/// A credit outlives the close it was given on: a re-close takes back what
/// stands, bills the item again and carries the credit onto the new line.
// 068-audit-fixes/FR-031
#[tokio::test]
async fn a_month_closed_again_keeps_the_credits_given_on_it() {
    use super::adjustment::post;
    let (roster, offer) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("handover-credit-carried");
    let env = env();
    let owner = run_with(&dir, &url, Arc::clone(&env), &konto.url, JULY).await;
    close(&owner).await;
    let scope = json!({"account": FLEET, "period": "2026-06"});
    let (_, found) = post(&owner, "adjustment/lookup", dual(), &scope).await;
    let credit = async |line: &Value, amount: &str| {
        let mut body = json!({"account": FLEET, "period": "2026-06", "line": line, "amount": amount, "reason": "goodwill"});
        let (_, ready) = post(&owner, "adjustment/review", dual(), &body).await;
        body["review"] = ready["review"].clone();
        let (status, _) = post(&owner, "adjustment/confirm", dual(), &body).await;
        assert_eq!(status, StatusCode::OK);
    };
    credit(&found["lines"][0]["line"], "4.00").await;
    until(&owner, "credit/", "accepted").await;

    assert_eq!(deliver(&owner, &offer, 1, true).await, StatusCode::OK);
    // A credit given after the review is one the review did not show.
    let mut stale = june();
    stale["review"] = json_call(&owner, "review", &june()).await["review"].clone();
    credit(&found["lines"][0]["line"], "1.00").await;
    assert_eq!(
        call(&owner, "close", super::writer(), &stale)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    let again = close(&owner).await;
    assert_eq!(again["payable"], "30.10");
    until(&owner, "month/PAYER-FLEET/2026-06/2", "accepted").await;

    let handed: Vec<Value> = konto
        .seen()
        .iter()
        .filter(|s| s.path == "events")
        .flat_map(|s| s.json().as_array().unwrap().clone())
        .filter(|e| e["type"] == "de.emob.charge.rated")
        .collect();
    let net: Decimal = handed.iter().map(gross).sum();
    assert_eq!(net.to_string(), "25.10", "30.10 less the credits of 5.00");
    // Every line nets to zero or more, and nothing corrects a correction.
    for event in &handed {
        let id = &event["id"];
        let taken: Vec<_> = handed
            .iter()
            .filter(|e| &e["data"]["corrects"] == id)
            .collect();
        let left = gross(event) + taken.iter().map(|e| gross(e)).sum::<Decimal>();
        if event["data"]["corrects"].is_null() {
            assert!(left >= Decimal::ZERO, "{event}");
        } else {
            assert!(taken.is_empty(), "{event}");
        }
    }

    // What is left on the new line counts the carried credit, after a restart too.
    owner.kill().await;
    let owner = run_with(&dir, &url, env, &konto.url, JULY).await;
    let (_, found) = post(&owner, "adjustment/lookup", dual(), &scope).await;
    assert_eq!(found["revision"], 2);
    let left: Vec<_> = found["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|line| line["left"].as_str().unwrap())
        .collect();
    assert_eq!(left, ["6.90", "11.90", "6.30"]);

    // A third close carries them once more, and once.
    assert_eq!(deliver(&owner, &offer, 2, true).await, StatusCode::OK);
    assert_eq!(close(&owner).await["payable"], "36.40");
    until(&owner, "month/PAYER-FLEET/2026-06/3", "accepted").await;
    let net: Decimal = konto
        .seen()
        .iter()
        .filter(|s| s.path == "events")
        .flat_map(|s| s.json().as_array().unwrap().clone())
        .filter(|e| e["type"] == "de.emob.charge.rated")
        .map(|e| gross(&e))
        .sum();
    assert_eq!(net.to_string(), "31.40");
    owner.kill().await;
}

/// A credit with no line to go onto stops the re-close and is named: a person
/// decides, and nobody loses it unseen.
// 068-audit-fixes/FR-031
#[tokio::test]
async fn a_credit_a_re_close_has_no_line_for_holds_the_month() {
    use super::adjustment::post;
    let (roster, _) = fixture();
    let roster = Arc::new(Mutex::new(roster));
    let url = provider(Arc::clone(&roster)).await;
    let dir = Scratch::new("handover-credit-held");
    let owner = run_with(&dir, &url, env(), NOWHERE, JULY).await;
    close(&owner).await;
    let scope = json!({"account": FLEET, "period": "2026-06"});
    let (_, found) = post(&owner, "adjustment/lookup", dual(), &scope).await;
    let line = &found["lines"][0];
    let mut body = json!({"account": FLEET, "period": "2026-06", "line": line["line"], "amount": "4.00", "reason": "goodwill"});
    let (_, ready) = post(&owner, "adjustment/review", dual(), &body).await;
    body["review"] = ready["review"].clone();
    assert_eq!(
        post(&owner, "adjustment/confirm", dual(), &body).await.0,
        StatusCode::OK
    );

    let agreements = roster.lock().unwrap()["agreements"]
        .as_array()
        .unwrap()
        .clone();
    roster.lock().unwrap()["agreements"] = json!(agreements[1..]);
    let review = json_call(&owner, "review", &june()).await;
    assert_eq!(review["state"], "held", "{review}");
    assert_eq!(
        review["withheld"],
        json!([{ "source": line["source"], "reason": "credit_not_carried" }])
    );
    assert!(review["review"].is_null(), "nothing to confirm");
    owner.kill().await;
}
