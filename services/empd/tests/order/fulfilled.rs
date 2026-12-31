//! An order another platform hands over is acknowledged, fulfilled by
//! an operator issuing the card, then suspended, resumed and ended — each step
//! told as `order@1`, `product-lifecycle@1` and `de.emob.card.changed`.
use std::sync::{Arc, Mutex};

use axum::{Router, http::StatusCode, routing::get};
use emob_events as events;
use emob_service::estate::{EnvRef, Sender, Subscriber};
use emob_service::journal::Journal as _;
use emob_service::webhook::{self, Secret};
use empd::roles;
use serde_json::{Value, json};

use super::{authorize_card, demo, enrol_action, journal_path, retail_fixture, start_with_clock};

fn operator() -> &'static str {
    emob_service::idp::bearer("leitstelle", &["read", "write"])
}

const ESALES_SEND: &str = "whsec_WG6FzUJcaV9z6Y+T+PxbTpKBPKd1oPsK";
const KONTO_SEND: &str = "whsec_GvZKN+qcJ8DGI6w4AYhHNuBUAJyoxcXr";

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

async fn subscriber() -> (String, Seen) {
    let seen: Seen = Arc::default();
    let held = Arc::clone(&seen);
    let app = Router::new().route(
        "/{who}",
        axum::routing::post(
            move |axum::extract::Path(who): axum::extract::Path<String>, body: String| {
                let held = Arc::clone(&held);
                async move {
                    held.lock()
                        .unwrap()
                        .push((who, serde_json::from_str(&body).unwrap()));
                    StatusCode::OK
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, seen)
}

async fn events_of(seen: &Seen, kind: &str, count: usize) -> Vec<Value> {
    for _ in 0..100 {
        let found: Vec<Value> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, e)| e["type"] == kind)
            .map(|(_, e)| e.clone())
            .collect();
        if found.len() >= count {
            for event in &found {
                let schema = event["dataschema"].as_str().unwrap();
                let errors = roles::errors(schema, &event["data"]);
                assert!(errors.is_empty(), "{kind}: {errors:?}");
                assert_eq!(event["dataclassification"], "confidential");
                assert!(event["partitionkey"].is_string());
            }
            return found;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    panic!("{kind}: fewer than {count} events");
}

async fn order(
    addr: std::net::SocketAddr,
    key: &str,
    at: time::OffsetDateTime,
    body: &Value,
) -> (u16, Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    let id = body["client_reference"].as_str().unwrap();
    let signature = webhook::sign(
        &webhook::Delivery::new(id, at, &bytes),
        &Secret::standard(key).unwrap(),
    )
    .unwrap();
    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/empd/orders"))
        .header(webhook::ID_HEADER, id)
        .header(webhook::TIMESTAMP_HEADER, at.unix_timestamp().to_string())
        .header(webhook::SIGNATURE_HEADER, signature)
        .header("content-type", "application/json")
        .header("idempotency-key", id)
        .body(bytes)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// An `empd` taking orders from `esales` and erasures from `konto`, its
/// events told to a recording subscriber, its clock frozen.
struct Ordering {
    running: empd::daemon::Running,
    seen: Seen,
    live: emob_service::estate::RetailOffer,
    frozen: time::OffsetDateTime,
    addr: std::net::SocketAddr,
}

async fn ordering(name: &str) -> Ordering {
    let mut live = retail_fixture();
    let frozen = time::macros::datetime!(2020-02-01 12:00 UTC);
    live.terms.fees.until = Some(frozen + time::Duration::days(1));
    live.reference = live.terms.reference();
    let clock: emob_service::Clock = Arc::new(move || frozen);
    let terms = serde_json::to_string(&live).unwrap();
    let routes = Router::new().route(
        "/v1/csmsd/retail-offers/{point}/{provider}/{plan}",
        get(move || {
            let terms = terms.clone();
            async move { (StatusCode::OK, terms) }
        }),
    );
    let prices = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut estate = demo();
    estate.services.csmsd = format!("http://{}", prices.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(prices, routes).await.unwrap() });
    let (base, seen) = subscriber().await;
    estate.subscribers = vec![
        Subscriber {
            name: "esales".into(),
            url: format!("{base}/esales"),
            secret_env: EnvRef::new("ESALES_SUB"),
            types: vec![
                roles::order::CHANGED.kind.into(),
                roles::agreement::CHANGED.kind.into(),
                events::card::CHANGED.kind.into(),
            ],
        },
        Subscriber {
            name: "konto".into(),
            url: format!("{base}/konto"),
            secret_env: EnvRef::new("KONTO_SUB"),
            types: vec![roles::erasure::ANSWERED.kind.into()],
        },
    ];
    estate.senders = vec![
        Sender {
            name: "esales".into(),
            secret_env: EnvRef::new("ESALES_SEND"),
            dataschemas: vec![roles::ORDER_REQUEST.into()],
        },
        Sender {
            name: "konto".into(),
            secret_env: EnvRef::new("KONTO_SEND"),
            dataschemas: vec![roles::ERASURE.into()],
        },
    ];
    let path = journal_path(name);
    let running = start_with_clock(&path, estate, Arc::clone(&clock)).await;
    let addr = running.http;
    Ordering {
        running,
        seen,
        live,
        frozen,
        addr,
    }
}

/// SR-140, SR-141, SR-142, SR-144.
// 049-seller-intake-lifecycle/SR-140 049-seller-intake-lifecycle/SR-141 049-seller-intake-lifecycle/SR-142 049-seller-intake-lifecycle/SR-144
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_order_is_fulfilled_suspended_resumed_and_ended() {
    let Ordering {
        running,
        seen,
        live,
        frozen,
        addr,
    } = ordering("orders").await;
    let point = live.terms.point.to_string();
    let add = json!({
        "profile": "order@1",
        "client_reference": "ORD-2026-000417",
        "account": "PAYER-FLEET",
        "items": [{ "id": "1", "action": "add",
                    "extensions": { "de.emob": { "point": point, "plan": live.terms.code } } }]
    });

    // SR-140: only a sender configured for orders, under its own key.
    assert_eq!(order(addr, KONTO_SEND, frozen, &add).await.0, 403);
    assert_eq!(
        order(addr, "whsec_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA", frozen, &add)
            .await
            .0,
        401
    );

    let (status, first) = order(addr, ESALES_SEND, frozen, &add).await;
    assert_eq!(status, 202, "{first}");
    assert_eq!(first["state"], "acknowledged");
    assert_eq!(first["items"][0]["state"], "inProgress");
    // SR-142: the same body answers the same; another body under its reference is 409.
    assert_eq!(
        order(addr, ESALES_SEND, frozen, &add).await,
        (200, first.clone())
    );
    let mut other = add.clone();
    other["account"] = json!("PAYER-PRIVATE");
    assert_eq!(order(addr, ESALES_SEND, frozen, &other).await.0, 409);
    // A probe is answered and leaves nothing behind.
    let mut probe = add.clone();
    probe["client_reference"] = json!("ORD-PROBE");
    probe["extensions"] = json!({ "de.emob": { "probe": true } });
    let head = running.book.lock().unwrap().journal().head().unwrap();
    assert_eq!(order(addr, ESALES_SEND, frozen, &probe).await.0, 200);
    assert_eq!(running.book.lock().unwrap().journal().head().unwrap(), head);

    // The operator issues the card for it.
    let writer = Some(operator());
    let input = json!({"account":"PAYER-FLEET","stock":"STOCK-1004","point":live.terms.point,"plan":live.terms.code});
    let (status, review) = enrol_action(addr, "preview", writer, &input).await;
    assert_eq!(status, 200, "{review}");
    let link = json!({"sender":"esales","client_reference":"ORD-2026-000417","item":"1"});
    let (status, issued) = enrol_action(
        addr,
        "confirm",
        writer,
        &json!({"operation": review["operation"], "order": link}),
    )
    .await;
    assert_eq!(status, 200, "{issued}");
    let agreement = issued["agreement"].as_str().unwrap().to_owned();
    let outcomes = events_of(&seen, roles::order::CHANGED.kind, 2).await;
    let completed = outcomes.last().unwrap();
    assert_eq!(completed["data"]["state"], "completed");
    assert_eq!(completed["subject"], "ORD-2026-000417");
    assert_eq!(completed["data"]["items"][0]["product"]["id"], agreement);
    let active = events_of(&seen, roles::agreement::CHANGED.kind, 1).await;
    assert_eq!(active[0]["data"]["state"], "active");
    assert_eq!(active[0]["data"]["client_reference"], "ORD-2026-000417");
    assert_eq!(active[0]["correlationid"], completed["correlationid"]);
    assert_eq!(
        events_of(&seen, events::card::CHANGED.kind, 1).await[0]["data"]["state"],
        "activated"
    );
    assert_eq!(
        authorize_card(addr, "04AB0000000004").await["status"],
        "Accepted"
    );

    // SR-141, SR-144: konto suspends through the same sender rules; the card stops.
    let suspend = json!({
        "profile": "order@1", "client_reference": "SUSP-1", "account": "PAYER-FLEET", "creditor": "swm",
        "items": [{ "id": "1", "action": "suspend", "product": { "id": agreement },
            "suspension": { "earliest": { "date": "2020-02-01", "zone": "Europe/Berlin" },
                            "reviewer": "staff-12", "decided_on": "2020-01-30",
                            "evidence_digest": "sha256:5d41402abc4b2a76b9719d911017c592ae0f0b6c2e3f4a5b6c7d8e9f0a1b2c3d" } }]
    });
    let (status, answer) = order(addr, ESALES_SEND, frozen, &suspend).await;
    assert_eq!(status, 202, "{answer}");
    assert_eq!(answer["items"][0]["state"], "completed");
    assert_eq!(
        authorize_card(addr, "04AB0000000004").await["status"],
        "Blocked"
    );
    let lifecycle = events_of(&seen, roles::agreement::CHANGED.kind, 2).await;
    assert_eq!(lifecycle[1]["data"]["state"], "suspended");

    // 058-afir-evidence/SR-421
    // A resume that names another suspension lifts nothing.
    let stale = json!({
        "profile": "order@1", "client_reference": "RES-0",
        "items": [{ "id": "1", "action": "resume", "product": { "id": agreement },
                    "lifts": { "client_reference": "SUSP-0", "item": "1" } }]
    });
    let (_, refused) = order(addr, ESALES_SEND, frozen, &stale).await;
    assert_eq!(
        refused["items"][0]["reason"]["code"], "order.refused",
        "{refused}"
    );
    assert_eq!(
        authorize_card(addr, "04AB0000000004").await["status"],
        "Blocked"
    );

    let resume = json!({
        "profile": "order@1", "client_reference": "RES-1",
        "items": [{ "id": "1", "action": "resume", "product": { "id": agreement },
                    "lifts": { "client_reference": "SUSP-1", "item": "1" } }]
    });
    assert_eq!(order(addr, ESALES_SEND, frozen, &resume).await.0, 202);
    assert_eq!(
        authorize_card(addr, "04AB0000000004").await["status"],
        "Accepted"
    );

    // An agreement nobody ordered through this sender is not this sender's to suspend.
    let foreign = json!({
        "profile": "order@1", "client_reference": "SUSP-2", "account": "PAYER-FLEET", "creditor": "swm",
        "items": [{ "id": "1", "action": "suspend", "product": { "id": "NOT-ORDERED" },
            "suspension": { "earliest": { "date": "2020-02-01", "zone": "Europe/Berlin" },
                            "reviewer": "staff-12", "decided_on": "2020-01-30",
                            "evidence_digest": "sha256:5d41402abc4b2a76b9719d911017c592ae0f0b6c2e3f4a5b6c7d8e9f0a1b2c3d" } }]
    });
    let (_, refused) = order(addr, ESALES_SEND, frozen, &foreign).await;
    assert_eq!(refused["items"][0]["state"], "failed");
    assert_eq!(
        refused["items"][0]["reason"]["code"],
        "suspension.unknown-product"
    );
    let modify = json!({
        "profile": "order@1", "client_reference": "MOD-1",
        "items": [{ "id": "1", "action": "modify", "product": { "id": agreement } }]
    });
    assert_eq!(
        order(addr, ESALES_SEND, frozen, &modify).await.1["state"],
        "failed"
    );

    let end = json!({
        "profile": "order@1", "client_reference": "END-1",
        "items": [{ "id": "1", "action": "delete", "product": { "id": agreement } }]
    });
    assert_eq!(order(addr, ESALES_SEND, frozen, &end).await.0, 202);
    assert_eq!(
        authorize_card(addr, "04AB0000000004").await["status"],
        "Blocked"
    );
    let lifecycle = events_of(&seen, roles::agreement::CHANGED.kind, 4).await;
    assert_eq!(lifecycle[3]["data"]["state"], "terminated");
    running.kill().await;
}

/// The operator issues stock card `STOCK-1004` (`04AB0000000004`) on the
/// fleet account, for `order` when one is named; the agreement's id.
async fn enrol(o: &Ordering, order: Option<Value>) -> String {
    let writer = Some(operator());
    let input = json!({"account":"PAYER-FLEET","stock":"STOCK-1004","point":o.live.terms.point,"plan":o.live.terms.code});
    let (status, review) = enrol_action(o.addr, "preview", writer, &input).await;
    assert_eq!(status, 200, "{review}");
    let mut confirm = json!({"operation": review["operation"]});
    if let Some(order) = order {
        confirm["order"] = order;
    }
    let (status, issued) = enrol_action(o.addr, "confirm", writer, &confirm).await;
    assert_eq!(status, 200, "{issued}");
    issued["agreement"].as_str().unwrap().to_owned()
}

fn suspend(reference: &str, agreement: &str) -> Value {
    json!({
        "profile": "order@1", "client_reference": reference, "account": "PAYER-FLEET", "creditor": "swm",
        "items": [{ "id": "1", "action": "suspend", "product": { "id": agreement },
            "suspension": { "earliest": { "date": "2020-02-01", "zone": "Europe/Berlin" },
                            "reviewer": "staff-12", "decided_on": "2020-01-30",
                            "evidence_digest": "sha256:5d41402abc4b2a76b9719d911017c592ae0f0b6c2e3f4a5b6c7d8e9f0a1b2c3d" } }]
    })
}

/// Every journalled fact of `kind`, opened, as JSON.
fn facts(running: &empd::daemon::Running, kind: &str) -> Vec<Value> {
    running
        .book
        .lock()
        .unwrap()
        .journal()
        .records()
        .unwrap()
        .into_iter()
        .filter(|record| record.kind == kind)
        .map(|record| serde_json::from_str(&record.body).unwrap())
        .collect()
}

/// An agreement an operator enrolled for an emob-invoiced account was never
/// ordered by the sender: its suspend, resume and delete each fail and the
/// card keeps authorising.
// 049-seller-intake-lifecycle/SR-141
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_141_an_operator_enrolled_agreement_is_not_the_senders_to_change() {
    let o = ordering("sr-141").await;
    let agreement = enrol(&o, None).await;
    assert_eq!(
        authorize_card(o.addr, "04AB0000000004").await["status"],
        "Accepted"
    );
    let resume = json!({
        "profile": "order@1", "client_reference": "RES-OP",
        "items": [{ "id": "1", "action": "resume", "product": { "id": agreement } }]
    });
    let end = json!({
        "profile": "order@1", "client_reference": "END-OP",
        "items": [{ "id": "1", "action": "delete", "product": { "id": agreement } }]
    });
    for (body, code) in [
        (suspend("SUSP-OP", &agreement), "suspension.unknown-product"),
        (resume, "order.refused"),
        (end, "order.refused"),
    ] {
        let (_, answer) = order(o.addr, ESALES_SEND, o.frozen, &body).await;
        assert_eq!(answer["items"][0]["state"], "failed", "{answer}");
        assert_eq!(answer["items"][0]["reason"]["code"], code, "{answer}");
        assert_eq!(
            authorize_card(o.addr, "04AB0000000004").await["status"],
            "Accepted",
            "{body}"
        );
    }
    for fact in facts(&o.running, "order_received") {
        assert!(fact.get("suspend").is_none(), "{fact}");
        assert!(fact.get("ended").is_none(), "{fact}");
    }
    o.running.kill().await;
}

/// A `resume` lifts a suspension. On an agreement that is running, or that has
/// ended, there is none: the item fails and nothing is told as active.
// 068-audit-fixes/FR-034
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resume_without_a_suspension_is_refused() {
    let o = ordering("fr-034").await;
    let add = json!({
        "profile": "order@1", "client_reference": "ORD-34", "account": "PAYER-FLEET",
        "items": [{ "id": "1", "action": "add",
                    "extensions": { "de.emob": { "point": o.live.terms.point.to_string(), "plan": o.live.terms.code } } }]
    });
    assert_eq!(order(o.addr, ESALES_SEND, o.frozen, &add).await.0, 202);
    let agreement = enrol(
        &o,
        Some(json!({"sender":"esales","client_reference":"ORD-34","item":"1"})),
    )
    .await;
    let change = |action: &str, reference: &str| {
        json!({
            "profile": "order@1", "client_reference": reference,
            "items": [{ "id": "1", "action": action, "product": { "id": agreement } }]
        })
    };
    let refused = async |body: Value| {
        let (_, answer) = order(o.addr, ESALES_SEND, o.frozen, &body).await;
        assert_eq!(answer["items"][0]["state"], "failed", "{answer}");
        assert_eq!(
            answer["items"][0]["reason"]["code"], "order.refused",
            "{answer}"
        );
    };

    refused(change("resume", "RES-RUNNING")).await;
    // Ended while suspended: still nothing to resume.
    let stop = suspend("SUSP-34", &agreement);
    assert_eq!(order(o.addr, ESALES_SEND, o.frozen, &stop).await.0, 202);
    let end = change("delete", "END-34");
    let (_, ended) = order(o.addr, ESALES_SEND, o.frozen, &end).await;
    assert_eq!(ended["items"][0]["state"], "completed", "{ended}");
    refused(change("resume", "RES-ENDED")).await;

    for fact in facts(&o.running, "order_received") {
        assert!(fact.get("resume").is_none(), "{fact}");
    }
    assert_eq!(
        authorize_card(o.addr, "04AB0000000004").await["status"],
        "Blocked"
    );
    o.running.kill().await;
}

/// A suspension is journalled with the sender, the reviewer, the decision
/// date and the evidence digest; a resumption with the sender and its order.
// 049-seller-intake-lifecycle/SR-144
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_144_a_suspension_is_journalled_with_who_decided_it_when_and_on_what() {
    let o = ordering("sr-144").await;
    let add = json!({
        "profile": "order@1", "client_reference": "ORD-144", "account": "PAYER-FLEET",
        "items": [{ "id": "1", "action": "add",
                    "extensions": { "de.emob": { "point": o.live.terms.point.to_string(), "plan": o.live.terms.code } } }]
    });
    assert_eq!(order(o.addr, ESALES_SEND, o.frozen, &add).await.0, 202);
    let agreement = enrol(
        &o,
        Some(json!({"sender":"esales","client_reference":"ORD-144","item":"1"})),
    )
    .await;
    assert_eq!(
        order(
            o.addr,
            ESALES_SEND,
            o.frozen,
            &suspend("SUSP-144", &agreement)
        )
        .await
        .0,
        202
    );
    let resume = json!({
        "profile": "order@1", "client_reference": "RES-144",
        "items": [{ "id": "1", "action": "resume", "product": { "id": agreement } }]
    });
    assert_eq!(order(o.addr, ESALES_SEND, o.frozen, &resume).await.0, 202);

    let received = facts(&o.running, "order_received");
    let of = |reference: &str| {
        received
            .iter()
            .find(|f| f["order"]["client_reference"] == reference)
            .unwrap_or_else(|| panic!("{reference} is journalled: {received:?}"))
            .clone()
    };
    let suspended = of("SUSP-144");
    let (named, suspension) = (&suspended["suspend"][0][0], &suspended["suspend"][0][1]);
    assert_eq!(named, &json!(agreement), "{suspended}");
    assert_eq!(suspension["sender"], "esales", "{suspended}");
    assert_eq!(suspension["reviewer"], "staff-12", "{suspended}");
    assert_eq!(suspension["decided_on"], "2020-01-30", "{suspended}");
    assert_eq!(
        suspension["evidence"],
        "sha256:5d41402abc4b2a76b9719d911017c592ae0f0b6c2e3f4a5b6c7d8e9f0a1b2c3d",
        "{suspended}"
    );
    let resumed = of("RES-144");
    assert_eq!(resumed["order"]["sender"], "esales", "{resumed}");
    assert_eq!(resumed["resume"], json!([agreement]), "{resumed}");
    o.running.kill().await;
}

/// An order fulfilled and its agreement activated: the journal holds the
/// order's digest and references and nothing else of its body, and the
/// order, agreement and card events carry no card UID, name or address.
// 049-seller-intake-lifecycle/SR-145
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_145_an_order_is_journalled_as_its_digest_and_references_only() {
    const UID: &str = "04AB0000000004";
    let o = ordering("sr-145").await;
    let add = json!({
        "profile": "order@1", "client_reference": "ORD-145", "account": "PAYER-FLEET",
        "extensions": { "de.esales": { "name": "Erika Mustermann", "street": "Hauptstrasse 5", "uid": UID } },
        "items": [{ "id": "1", "action": "add",
                    "extensions": { "de.emob": { "point": o.live.terms.point.to_string(), "plan": o.live.terms.code },
                                    "de.esales": { "postal": "80331 Muenchen" } } }]
    });
    let (status, answer) = order(o.addr, ESALES_SEND, o.frozen, &add).await;
    assert_eq!(status, 202, "{answer}");
    let agreement = enrol(
        &o,
        Some(json!({"sender":"esales","client_reference":"ORD-145","item":"1"})),
    )
    .await;
    let told = [
        events_of(&o.seen, roles::order::CHANGED.kind, 2).await,
        events_of(&o.seen, roles::agreement::CHANGED.kind, 1).await,
        events_of(&o.seen, events::card::CHANGED.kind, 1).await,
    ]
    .concat();

    let received = facts(&o.running, "order_received");
    let journalled = received
        .iter()
        .find(|f| f["order"]["client_reference"] == "ORD-145")
        .expect("the order is journalled");
    let digest = journalled["order"]["digest"].as_str().expect("its digest");
    assert!(!digest.is_empty(), "{journalled}");
    assert_eq!(journalled["order"]["sender"], "esales");
    assert_eq!(
        journalled["order"]["items"][0]["offer"]["account"], "PAYER-FLEET",
        "{journalled}"
    );
    let every_order_fact: String = received.iter().map(Value::to_string).collect();
    for part in [
        "Erika",
        "Mustermann",
        "Hauptstrasse",
        "Muenchen",
        "de.esales",
        "extensions",
        UID,
    ] {
        assert!(
            !every_order_fact.contains(part),
            "{part} is journalled: {every_order_fact}"
        );
    }
    for event in &told {
        let text = event.to_string();
        for part in ["Erika", "Hauptstrasse", "Muenchen", UID] {
            assert!(!text.contains(part), "{part} is told: {text}");
        }
    }
    let card = told
        .iter()
        .find(|e| e["type"] == events::card::CHANGED.kind)
        .and_then(|e| e["data"]["card"].as_str())
        .expect("the card event names the card by its label");
    assert!(!card.is_empty() && !card.contains(UID), "{card}");
    assert!(
        told.iter().any(|e| e["data"]["product"]["id"] == agreement
            || e["subject"] == agreement
            || e.to_string().contains(&agreement)),
        "the events name the agreement"
    );
    o.running.kill().await;
}
