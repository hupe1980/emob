//! The account system's feed: a payer's delivery choice and what was paid are
//! taken, everything else is ignored by name, and the cursor only moves over
//! what was read.
use super::a_month_reaches_the_account_system::{close, until};
use super::account_system::Konto;
use super::{FLEET, Scratch, deliver, env, fixture, journalled, provider, run_with};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use time::macros::datetime;

fn entry(id: &str, kind: &str, data: Value) -> Value {
    json!({"specversion": "1.0", "id": id, "source": "https://konto.example", "type": kind, "data": data})
}

fn changed(account: &str) -> Value {
    json!({
        "profile": "account-holder@1", "client_reference": "konto-change-7", "producer": "konto",
        "holder": format!("emob:holder/{account}"),
        "party": {"kind": "organization", "name": "Somebody Else AG"},
        "contracts": ["emob:agreement/x"],
        "postal_address": {"street": "Falsche Gasse 1", "postal_code": "99999", "city": "Anderswo", "country": "DE"},
        "contact": {"email": "rechnung@musterflotte.example"},
        "delivery": {"channel": "email", "consented_on": "2026-07-02"},
        "language": "de", "valid_from": "2026-07-02"
    })
}

fn outcome(payment: &str, state: &str, charge: &str) -> Value {
    let mut data = json!({
        "profile": "payment-outcome@1", "client_reference": format!("out-{payment}-{state}"),
        "account": FLEET, "payment": payment, "state": state, "direction": "in", "on": "2026-07-05",
        "amount": {"currency": "EUR", "value": "11.90", "scale": 2},
        "settled": [{"charge": charge, "amount": {"currency": "EUR", "value": "11.90", "scale": 2}}]
    });
    if state == "returned" {
        data["reason"] = json!("AC04");
    }
    data
}

async fn eventually(what: &str, mut holds: impl FnMut() -> bool) {
    for _ in 0..400 {
        if holds() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("never: {what}");
}

// 064-the-estate-among-others/SR-426, SR-428
#[tokio::test]
async fn sr_426_the_feed_gives_a_delivery_choice_and_what_was_paid_and_nothing_else() {
    let (roster, offer) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("handover-feed");
    let running = run_with(
        &dir,
        &url,
        env(),
        &konto.url,
        datetime!(2026-07-01 00:00 UTC),
    )
    .await;
    close(&running).await;
    until(&running, "month/", "accepted").await;
    let line = konto.seen()[1].json()[2]["id"].as_str().unwrap().to_owned();

    konto.page(
        200,
        json!({"next": 5, "events": [
            entry("e1", "de.konto.holder.changed", changed(FLEET)),
            entry("e2", "de.konto.holder.changed", changed("SOMEBODY-ELSE")),
            entry("e3", "de.konto.payment.outcome", outcome("pay-1", "booked", &line)),
            entry("e4", "de.konto.payment.outcome", outcome("pay-2", "booked", "PAYER-FLEET/2026-06/0000000000000000")),
            entry("e5", "de.konto.bill.issued", json!({"account": FLEET})),
        ]}),
    );
    assert_eq!(
        until(&running, "month/", "accepted").await["settled"],
        "0.00"
    );
    eventually("the cursor moved", || {
        konto.asked().contains(&"5".to_owned())
    })
    .await;
    assert_eq!(
        until(&running, "month/", "accepted").await["settled"],
        "11.90"
    );
    let facts = journalled(&running);
    assert_eq!(
        facts.matches("\"fact\":\"delivery_changed\"").count(),
        1,
        "{facts}"
    );
    for (event, why) in [
        ("e2", "foreign_account"),
        ("e4", "unknown_charge"),
        ("e5", "unknown_type"),
    ] {
        assert!(
            facts.contains(&format!(r#""event":"{event}","type""#)) && facts.contains(why),
            "{event} {why}: {facts}"
        );
    }
    // What the entry says of party and address is not emob's to take.
    assert!(!facts.contains("Somebody Else") && !facts.contains("Falsche Gasse"));

    // A return takes the payment back; the same outcome read twice counts once.
    let returned = entry(
        "e6",
        "de.konto.payment.outcome",
        outcome("pay-1", "returned", &line),
    );
    let booked = entry(
        "e3",
        "de.konto.payment.outcome",
        outcome("pay-1", "booked", &line),
    );
    konto.page(200, json!({"next": 7, "events": [booked, returned]}));
    eventually("the cursor moved", || {
        konto.asked().contains(&"7".to_owned())
    })
    .await;
    assert_eq!(
        until(&running, "month/", "accepted").await["settled"],
        "0.00"
    );

    // What was not read is gone: the feed says where to go on.
    konto.page(410, json!({"title": "Gone", "next": 40}));
    eventually("410 follows next", || {
        konto.asked().contains(&"40".to_owned())
    })
    .await;

    // A page over 1 MiB is not read, the cursor stays, and it is said once.
    let filler = "x".repeat(2 * 1024 * 1024);
    for _ in 0..2 {
        konto.page(
            200,
            json!({"next": 99, "events": [entry("big", "de.konto.x", json!({"x": filler}))]}),
        );
    }
    eventually("both large pages were asked for", || {
        konto.asked().iter().filter(|a| *a == "40").count() >= 3
    })
    .await;
    assert!(!konto.asked().contains(&"99".to_owned()));
    assert_eq!(
        journalled(&running)
            .matches("\"why\":\"too_large\"")
            .count(),
        1
    );

    // The next holder carries the payer's choice, and the estate's address.
    let before = konto.seen().len();
    assert_eq!(deliver(&running, &offer, 1, true).await, StatusCode::OK);
    close(&running).await;
    let seen = konto.takes(before + 2).await;
    let holder = seen[before].json();
    assert_eq!(
        holder["delivery"],
        json!({"channel": "email", "consented_on": "2026-07-02"})
    );
    assert_eq!(holder["contact"]["email"], "rechnung@musterflotte.example");
    assert_ne!(holder["postal_address"]["street"], "Falsche Gasse 1");
    assert_eq!(holder["party"]["name"], "Musterflotte GmbH");
    assert_eq!(seen[before + 1].id, "month/PAYER-FLEET/2026-06/2");
    running.kill().await;
}

// 064-the-estate-among-others/SR-426
#[tokio::test]
async fn sr_426_an_entry_that_cannot_be_taken_as_it_stands_changes_nothing() {
    let (roster, _) = fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let konto = Konto::start().await;
    let dir = Scratch::new("handover-feed-refused");
    let running = run_with(
        &dir,
        &url,
        env(),
        &konto.url,
        datetime!(2026-07-01 00:00 UTC),
    )
    .await;
    close(&running).await;
    until(&running, "month/", "accepted").await;
    let batch = konto.seen()[1].json();
    let line = |n: usize| batch[n]["id"].as_str().unwrap().to_owned();

    let holder = |change: &dyn Fn(&mut Value)| {
        let mut data = changed(FLEET);
        change(&mut data);
        data
    };
    let paid = |payment: &str, parts: &[(String, &str, &str)]| {
        let mut data = outcome(payment, "booked", "");
        data["settled"] = parts
            .iter()
            .map(|(charge, value, currency)| {
                json!({"charge": charge, "amount": {"currency": currency, "value": value, "scale": 2}})
            })
            .collect();
        data
    };
    let huge = "40000000000000000000000000000";
    let mut state = outcome("p7", "booked", &line(2));
    state["state"] = json!("refunded");
    let mut day = outcome("p8", "booked", &line(2));
    day["on"] = json!("yesterday");
    let entries = [
        (
            "h1",
            holder(&|d| {
                d["contact"] = json!({"phone": "+4989123456"});
            }),
        ),
        (
            "h2",
            holder(&|d| d["delivery"]["consented_on"] = json!("tomorrow")),
        ),
        ("h3", holder(&|d| d["delivery"]["channel"] = json!("post"))),
        (
            "h4",
            holder(&|d| d["delivery"] = json!({"channel": "peppol", "peppol_id": "0204:991-1"})),
        ),
        (
            "h5",
            holder(&|d| d["contact"]["email"] = json!("no address")),
        ),
        // Two parts that overflow a decimal when they are added.
        (
            "p1",
            paid("p1", &[(line(2), huge, "EUR"), (line(3), huge, "EUR")]),
        ),
        ("p2", paid("p2", &[(line(2), "-5.00", "EUR")])),
        ("p3", paid("p3", &[(line(2), "0.001", "EUR")])),
        ("p4", paid("p4", &[(line(2), "11.90", "USD")])),
        ("p5", paid("p5", &[(line(2), "11.91", "EUR")])),
        ("p6", paid("p6", &[(line(2), "1e1", "EUR")])),
        ("p7", state),
        ("p8", day),
    ];
    let mut events: Vec<Value> = entries
        .iter()
        .map(|(id, data)| {
            let kind = if id.starts_with('h') {
                "holder.changed"
            } else {
                "payment.outcome"
            };
            entry(id, &format!("de.konto.{kind}"), data.clone())
        })
        .collect();
    // What can be taken still is, after all of them.
    events.push(entry(
        "ok",
        "de.konto.payment.outcome",
        paid("ok", &[(line(2), "11.9", "EUR")]),
    ));
    konto.page(200, json!({"next": 20, "events": events}));
    eventually("the cursor moved", || {
        konto.asked().contains(&"20".to_owned())
    })
    .await;
    assert_eq!(
        until(&running, "month/", "accepted").await["settled"],
        "11.90"
    );
    let facts = journalled(&running);
    assert_eq!(facts.matches("\"fact\":\"delivery_changed\"").count(), 0);
    assert_eq!(facts.matches("\"fact\":\"payment_reported\"").count(), 1);
    assert!(facts.contains(r#""amount":"11.90""#), "{facts}");
    for (id, _) in &entries {
        assert!(
            facts.contains(&format!(r#""event":"{id}","type":"de.konto"#)),
            "{id}: {facts}"
        );
    }
    assert_eq!(
        facts.matches("\"why\":\"unknown_type\"").count(),
        entries.len()
    );
    assert!(!facts.contains(huge));
    running.kill().await;
}
