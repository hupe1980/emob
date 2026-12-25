//! Spec 045: another platform's `erasure@1` is answered at once, reviewed by a
//! person, answered for good, and announced, over the real HTTP owner.
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use emob_service::cloudevent::Emitter;
use emob_service::estate::{Deployment, EnvRef, Operator, Sender, Subscriber};
use emob_service::webhook::{self, Secret};
use empd::roles;
use serde_json::{Value, json};

use super::customer_access::{
    ACCOUNT, People, SUBJECT as DRIVER, WRITER, api, fixture, grant, scopes,
};
use super::{journal_path, start_with};

const PRIVACY: &str = "privacy-token";
const KONTO_SEND: &str = "whsec_GvZKN+qcJ8DGI6w4AYhHNuBUAJyoxcXr";
const ESALES_SEND: &str = "whsec_WG6FzUJcaV9z6Y+T+PxbTpKBPKd1oPsK";
const KONTO_SUB: &str = "whsec_cfKbaU6uYLXt8zu93un87LYNtdNPECiT";

type Received = (axum::http::HeaderMap, String);

/// What the subscribers were sent: `(path, headers, body)`.
#[derive(Clone, Default)]
struct Inbox {
    seen: Arc<Mutex<Vec<(String, axum::http::HeaderMap, String)>>>,
    accepting: Arc<AtomicBool>,
}

impl Inbox {
    fn to(&self, path: &str) -> Vec<Received> {
        self.seen
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _, _)| p == path)
            .map(|(_, headers, body)| (headers.clone(), body.clone()))
            .collect()
    }

    async fn wait_for(&self, path: &str, count: usize) -> Vec<Received> {
        for _ in 0..100 {
            if self.to(path).len() >= count {
                return self.to(path);
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("{path} received {} events", self.to(path).len());
    }
}

async fn subscribers() -> (String, Inbox) {
    let inbox = Inbox::default();
    inbox.accepting.store(true, Ordering::SeqCst);
    let held = inbox.clone();
    let app = axum::Router::new().route(
        "/{who}",
        axum::routing::post(
            move |axum::extract::Path(who): axum::extract::Path<String>,
                  headers: axum::http::HeaderMap,
                  body: String| {
                let held = held.clone();
                async move {
                    if !held.accepting.load(Ordering::SeqCst) {
                        return axum::http::StatusCode::SERVICE_UNAVAILABLE;
                    }
                    held.seen.lock().unwrap().push((who, headers, body));
                    axum::http::StatusCode::OK
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, inbox)
}

async fn people(base: &str) -> People {
    let mut people = fixture().await;
    let estate = &mut people.estate;
    estate.operators.push(Operator {
        name: "privacy reviewer".into(),
        token_env: EnvRef::new("PRIVACY_TEST"),
        finance: false,
        write: false,
        privacy: true,
    });
    estate.subscribers = vec![
        Subscriber {
            name: "konto".into(),
            url: format!("{base}/konto"),
            secret_env: EnvRef::new("KONTO_SUB"),
            types: vec![
                roles::erasure::ANSWERED.kind.into(),
                roles::customer::ERASED.kind.into(),
            ],
        },
        Subscriber {
            name: "esales".into(),
            url: format!("{base}/esales"),
            secret_env: EnvRef::new("ESALES_SUB"),
            types: vec![roles::erasure::ANSWERED.kind.into()],
        },
    ];
    estate.senders = ["konto", "esales"]
        .into_iter()
        .map(|name| Sender {
            name: name.into(),
            secret_env: EnvRef::new(if name == "konto" {
                "KONTO_SEND"
            } else {
                "ESALES_SEND"
            }),
            dataschemas: vec![roles::ERASURE.into()],
        })
        .collect();
    people
}

/// An `erasure@1` event as a peer platform would send it. The peer's own
/// `type` and `source`: emob routes by `dataschema`.
fn erasure(id: &str, data: Value) -> Value {
    json!({
        "specversion": "1.0",
        "id": id,
        "source": "https://konto.example/tenants/swm/konto",
        "type": "de.konto.party.erased",
        "dataschema": roles::ERASURE,
        "datacontenttype": "application/json",
        "dataclassification": "confidential",
        "dataregulation": "GDPR",
        "datacategory": "standard",
        "data": data,
    })
}

async fn post(addr: SocketAddr, key: &str, event: &Value) -> (u16, Value) {
    let body = serde_json::to_vec(event).unwrap();
    let id = event["id"].as_str().unwrap();
    let now = time::OffsetDateTime::now_utc();
    let signature = webhook::sign(
        &webhook::Delivery::new(id, now, &body),
        &Secret::standard(key).unwrap(),
    )
    .unwrap();
    let response = reqwest::Client::new()
        .post(format!("http://{addr}/v1/empd/erasures"))
        .header(webhook::ID_HEADER, id)
        .header(webhook::TIMESTAMP_HEADER, now.unix_timestamp().to_string())
        .header(webhook::SIGNATURE_HEADER, signature)
        .header("content-type", emob_events::envelope::CONTENT_TYPE)
        .body(body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

/// Every event a subscriber received: signed with its key, classified, and
/// its data valid against the profile its `dataschema` names.
fn opened(received: &[Received], key: &str) -> Vec<Value> {
    let secret = Secret::standard(key).unwrap();
    received
        .iter()
        .map(|(headers, body)| {
            // The signature verifies under the subscriber's own key.
            let id = webhook::receive(
                headers,
                body.as_bytes(),
                std::slice::from_ref(&secret),
                time::OffsetDateTime::now_utc(),
                time::Duration::minutes(5),
            )
            .expect("signed with the subscriber's key");
            let event: Value = serde_json::from_str(body).unwrap();
            assert_eq!(event["id"], id.as_str());
            assert_eq!(event["dataclassification"], "confidential");
            assert_eq!(event["dataregulation"], "GDPR");
            assert_eq!(
                event["source"],
                "http://127.0.0.1/tenants/musterstadt/emob/empd"
            );
            let errors = roles::errors(event["dataschema"].as_str().unwrap(), &event["data"]);
            assert!(errors.is_empty(), "{errors:?}");
            event
        })
        .collect()
}

/// SR-106, SR-107, SR-109, SR-110, SR-111, SR-113, SR-114.
// 045-classified-events-erasure/SR-106 045-classified-events-erasure/SR-107 045-classified-events-erasure/SR-109 045-classified-events-erasure/SR-110
// 045-classified-events-erasure/SR-111 045-classified-events-erasure/SR-113 045-classified-events-erasure/SR-114
#[tokio::test]
async fn a_peers_erasure_is_answered_reviewed_answered_again_and_announced() {
    let (base, inbox) = subscribers().await;
    let path = journal_path("requested-erasure");
    let people = people(&base).await;
    let first = start_with(&path, people.estate.clone()).await;
    let addr = first.http;
    let session = people.token(DRIVER);
    let hash = people.subject(DRIVER);
    grant(addr, &session, "account", ACCOUNT).await;

    // SR-106: an unknown key, or a sender's key over another body, is refused.
    let named = erasure(
        "konto-erasure-1",
        json!({
            "profile": "erasure@1",
            "client_reference": "dsar-2026-11-0173",
            "subject": {"kind": "account", "id": ACCOUNT, "scheme": "konto"},
            "also_known_as": [{"kind": "party", "id": "p-77", "scheme": "konto"}],
            "basis": "request",
            "erased_at": "2026-11-30T09:00:00Z",
            "confirm_to": format!("{base}/decoy"),
        }),
    );
    assert_eq!(post(addr, KONTO_SUB, &named).await.0, 401);
    // SR-465: konto's erasure is taken from its `[[senders]]` entry only. The
    // same document from an operator, with a bearer and no signature, is refused.
    let unsigned = reqwest::Client::new()
        .post(format!("http://{addr}/v1/empd/erasures"))
        .bearer_auth(PRIVACY)
        .header("content-type", emob_events::envelope::CONTENT_TYPE)
        .body(serde_json::to_vec(&named).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(unsigned.status().as_u16(), 401);

    // Nothing is held, nothing is reviewed until someone confirms: pending.
    let (status, pending) = post(addr, KONTO_SEND, &named).await;
    assert_eq!(status, 202, "{pending}");
    assert_eq!(pending["outcome"], "pending");
    assert!(pending["expected_by"].is_string());
    assert!(roles::errors(roles::ERASURE_CONFIRMATION, &pending).is_empty());

    // SR-111: a repeat is answered the same and journals nothing.
    let requested = || {
        std::fs::read_to_string(path.join("journal.jsonl"))
            .unwrap()
            .matches(r#""kind":"erasure_requested""#)
            .count()
    };
    assert_eq!(requested(), 1);
    assert_eq!(post(addr, KONTO_SEND, &named).await, (200, pending.clone()));
    assert_eq!(requested(), 1);
    // SR-106: nothing is erased on a peer's word: the customer still signs in.
    scopes(addr, &session, json!([ACCOUNT])).await;

    // Another platform naming nobody emob holds: none-held, to it only.
    let (status, none) = post(
        addr,
        ESALES_SEND,
        &erasure(
            "esales-erasure-9",
            json!({"profile":"erasure@1","subject":{"kind":"party","id":"nobody"},"basis":"request","erased_at":"2026-11-30T09:00:00Z"}),
        ),
    )
    .await;
    assert_eq!((status, none["outcome"].as_str()), (202, Some("none-held")));

    // SR-110: too many references, an invalid document, a missing
    // classification: refused by name.
    let many: Vec<Value> = (0..64)
        .map(|n| json!({"kind":"other","id":format!("r-{n}")}))
        .collect();
    let (status, why) = post(
        addr,
        KONTO_SEND,
        &erasure("too-many", json!({"profile":"erasure@1","subject":{"kind":"party","id":"x"},"also_known_as":many,"basis":"request","erased_at":"2026-11-30T09:00:00Z"})),
    )
    .await;
    assert_eq!(status, 422, "{why}");
    assert!(why["reason"].as_str().unwrap().contains("at most 64"));
    let (status, why) = post(
        addr,
        KONTO_SEND,
        &erasure("invalid", json!({"profile":"erasure@1","subject":{"kind":"person","id":"x"},"basis":"request","erased_at":"now"})),
    )
    .await;
    assert_eq!(status, 422);
    assert!(why["reason"].as_str().unwrap().contains("erasure@1"));
    let mut unclassified = erasure("unclassified", named["data"].clone());
    unclassified
        .as_object_mut()
        .unwrap()
        .remove("dataclassification");
    let (status, why) = post(addr, KONTO_SEND, &unclassified).await;
    assert_eq!(status, 422);
    assert!(
        why["reason"]
            .as_str()
            .unwrap()
            .contains("dataclassification")
    );
    // Refusals journal nothing: still the one request, plus the none-held one.
    assert_eq!(requested(), 2);

    // SR-114: the review list is the privacy operator's.
    assert_eq!(
        api(addr, "erasure/requests", Some(WRITER), json!({}))
            .await
            .0,
        403
    );
    let (status, open) = api(addr, "erasure/requests", Some(PRIVACY), json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(open.as_array().unwrap().len(), 1, "{open}");
    assert_eq!(open[0]["sender"], "konto");
    assert_eq!(open[0]["client_reference"], "dsar-2026-11-0173");
    assert_eq!(open[0]["subjects"], json!([hash]));
    assert!(open[0]["days_left"].as_i64().unwrap() >= 28);

    // SR-107: the first answers went to each sender's own subscription.
    let konto = inbox.wait_for("konto", 1).await;
    assert_eq!(opened(&konto, KONTO_SUB)[0]["data"]["outcome"], "pending");
    assert_eq!(inbox.wait_for("esales", 1).await.len(), 1);

    // The subscribers stop answering; the privacy operator confirms.
    inbox.accepting.store(false, Ordering::SeqCst);
    let (status, review) = api(
        addr,
        "erasure/review",
        Some(PRIVACY),
        json!({"subject":hash}),
    )
    .await;
    assert_eq!(status, 200);
    let (status, erased) = api(
        addr,
        "erasure/confirm",
        Some(PRIVACY),
        json!({"subject":hash,"operation":review["operation"]}),
    )
    .await;
    assert_eq!((status, erased["state"].as_str()), (200, Some("erased")));
    assert_eq!(
        api(addr, "erasure/requests", Some(PRIVACY), json!({}))
            .await
            .1,
        json!([])
    );

    // SR-113: a crash before delivery loses nothing.
    first.kill().await;
    inbox.accepting.store(true, Ordering::SeqCst);
    let restarted = start_with(&path, people.estate.clone()).await;
    let konto = opened(&inbox.wait_for("konto", 3).await, KONTO_SUB);
    let last = konto
        .iter()
        .find(|e| e["type"] == roles::erasure::ANSWERED.kind && e["data"]["outcome"] != "pending")
        .expect("a final answer");
    assert_eq!(
        last["data"]["outcome"], "erased",
        "no agreement, no voucher"
    );
    assert_eq!(last["data"]["erasure"], "konto-erasure-1");
    assert_eq!(last["data"]["subject"]["id"], ACCOUNT);
    // CE-7 and CE-10: the answer names what caused it and who acted.
    assert_eq!(last["causationid"], "konto-erasure-1");
    assert_eq!(last["correlationid"], "konto-erasure-1");
    assert_eq!(last["authtype"], "user");
    assert_eq!(last["authid"], "operator:privacy reviewer");
    let first_answer = konto
        .iter()
        .find(|e| e["data"]["outcome"] == "pending")
        .unwrap();
    assert_eq!(first_answer["authtype"], "service_account");
    assert_eq!(first_answer["authid"], "service:empd");
    let announced = konto
        .iter()
        .find(|e| e["type"] == roles::customer::ERASED.kind)
        .expect("the erasure is announced");
    assert_eq!(announced["dataschema"], roles::ERASURE);
    assert_eq!(
        announced["data"]["subject"],
        json!({"kind":"account","id":ACCOUNT,"scheme":"emob"})
    );
    assert_eq!(announced["data"]["client_reference"], "dsar-2026-11-0173");
    assert_eq!(announced["causationid"], "konto-erasure-1");

    // SR-107: nothing went to confirm_to, and esales saw only its own answer.
    assert!(inbox.to("decoy").is_empty());
    assert_eq!(inbox.to("esales").len(), 1);

    // SR-109: the sign-in subject is nowhere in the journal or any event.
    let journal = std::fs::read_to_string(path.join("journal.jsonl")).unwrap();
    for person in [DRIVER, hash.as_str(), people.idp.issuer.as_str()] {
        assert!(!journal.contains(person), "{person}");
        for (_, body) in inbox.to("konto").iter().chain(&inbox.to("esales")) {
            assert!(!body.contains(person), "{body}");
        }
    }

    // The emitter writes its own events the same way any receiver reads them.
    let decoded: emob_events::envelope::CloudEvent<Value> = emob_events::envelope::open(
        inbox.to("konto")[0].1.as_bytes(),
        roles::ERASURE_CONFIRMATION,
    )
    .unwrap();
    assert_eq!(
        decoded.source,
        Emitter::new(
            &Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
            "empd"
        )
        .source()
    );
    restarted.kill().await;
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}

// 064-the-estate-among-others/SR-443
#[tokio::test]
async fn a_peer_names_a_person_by_the_providers_sub_and_by_nothing_else() {
    let (base, inbox) = subscribers().await;
    let path = journal_path("requested-erasure-party");
    let people = people(&base).await;
    let owner = start_with(&path, people.estate.clone()).await;
    let addr = owner.http;
    let (session, hash) = (people.token(DRIVER), people.subject(DRIVER));
    grant(addr, &session, "account", ACCOUNT).await;
    let issuer = people.idp.issuer.as_str();
    let asked = |id: &str, party: Value| {
        let data = json!({"profile":"erasure@1","subject":party,"basis":"request","erased_at":"2026-11-30T09:00:00Z"});
        erasure(id, data)
    };

    // Any other party is nobody: another system's id, no scheme, the hash itself, another `sub`.
    let strangers = [
        json!({"kind":"party","id":DRIVER,"scheme":"konto"}),
        json!({"kind":"party","id":DRIVER}),
        json!({"kind":"party","id":hash,"scheme":"oidc"}),
        json!({"kind":"party","id":hash}),
        json!({"kind":"party","id":"somebody-else","scheme":"oidc"}),
    ];
    for (n, party) in strangers.into_iter().enumerate() {
        let event = asked(&format!("stranger-{n}"), party.clone());
        let (status, answer) = post(addr, ESALES_SEND, &event).await;
        assert_eq!(
            (status, &answer["outcome"]),
            (202, &json!("none-held")),
            "{party}"
        );
    }
    let named = asked(
        "esales-erasure-1",
        json!({"kind":"party","id":DRIVER,"scheme":"oidc"}),
    );
    let (status, answer) = post(addr, ESALES_SEND, &named).await;
    assert_eq!((status, &answer["outcome"]), (202, &json!("pending")));
    let (_, open) = api(addr, "erasure/requests", Some(PRIVACY), json!({})).await;
    assert_eq!(open.as_array().unwrap().len(), 1, "{open}");
    assert_eq!(open[0]["subjects"], json!([hash]));

    let (_, review) = api(
        addr,
        "erasure/review",
        Some(PRIVACY),
        json!({"subject":hash}),
    )
    .await;
    let confirmation = json!({"subject":hash,"operation":review["operation"]});
    let (status, _) = api(addr, "erasure/confirm", Some(PRIVACY), confirmation).await;
    assert_eq!(status, 200);
    let answers = opened(
        &inbox.wait_for("esales", 7).await,
        "whsec_VkMu3R3O7KOZTMe4xZLB+F9+xflIF51p",
    );
    let last = answers
        .iter()
        .find(|e| e["data"]["erasure"] == "esales-erasure-1" && e["data"]["outcome"] != "pending")
        .expect("a final answer");
    assert_eq!(last["data"]["outcome"], "erased");
    // Asked again, the person is known as erased, and still signs in to nothing.
    let again = asked(
        "esales-erasure-2",
        json!({"kind":"party","id":DRIVER,"scheme":"oidc"}),
    );
    assert_eq!(post(addr, ESALES_SEND, &again).await.1["outcome"], "erased");
    scopes(addr, &session, json!([])).await;
    owner.kill().await;

    // The journal, with the spooled answers in it, names nobody: neither issuer nor `sub` nor their hash.
    let journal = std::fs::read_to_string(path.join("journal.jsonl")).unwrap();
    for person in [DRIVER, hash.as_str(), issuer] {
        assert!(!journal.contains(person), "{person}");
    }
    std::fs::remove_dir_all(super::fixture_root(&path)).unwrap();
}
