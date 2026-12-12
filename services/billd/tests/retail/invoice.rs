//! Retail closes through the signed receiver and the operator HTTP routes.
use super::{Scratch, dec, session};
use axum::Json;
use axum::http::StatusCode;
use emob_cdr::{Cdr, CdrBuilder, EvidenceRef};
use emob_core::Direction;
use emob_service::estate::{Env, Estate, RetailOffer, RetailTerms};
use emob_service::webhook;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use time::macros::datetime;

const ESTATE: &str = include_str!("../../../../deploy/estate.example.toml");
const FLEET: &str = "PAYER-FLEET";
const FINANCE: &str = "receivables-finance-test";
const SECOND_FINANCE_WRITER: &str = "second-test-finance-writer";
const DUAL: &str = "withdrawal-finance-writer";
const WRITER: &str = "retail-clerk";
const READER: &str = "retail-reader";
const SECRET: &str = "whsec_c2VjcmV0LXNlY3JldC1zZWNyZXQ=";

fn fixture() -> (Value, RetailOffer) {
    let estate: Estate = emob_service::estate::from_str(ESTATE).unwrap();
    let acct = estate
        .retail_accounts
        .iter()
        .find(|a| a.id == FLEET)
        .unwrap();
    let plan = &estate.public_plans[0];
    let mut fees = plan.schedules[0].clone();
    fees.monthly = dec("11.90");
    let mut base = estate.tariffs[0].to_tariff(0).unwrap();
    base.elements[0].components.clear();
    base.elements[0].components.push(
        emob_tariff::PriceComponent::new(emob_tariff::Dimension::Energy, dec("0.49"))
            .with_vat(dec("19")),
    );
    let terms = RetailTerms {
        point: "DE*AB7*E840*6487".parse().unwrap(),
        provider: plan.provider.clone(),
        operator: estate.parties.operator,
        code: plan.code.clone(),
        name: plan.name.clone(),
        fees,
        base,
        superseded: None,
    };
    let offer = RetailOffer {
        reference: terms.reference(),
        terms,
    };
    let agreements=['a','b'].into_iter().map(|id|json!({
        "agreement": id.to_string().repeat(64), "account":FLEET,"emaid":format!("driver-{id}"),"at":"2026-05-17T00:00:00Z","offer":offer
    })).collect::<Vec<_>>();
    (json!({"account":acct,"agreements":agreements}), offer)
}

fn env() -> Env {
    let data = emob_service::vault::DataKey::generate();
    let signing = emob_service::head::SigningKey::generate();
    Arc::new(move |key| match key {
        "EMOB_TEST_SECOND_FINANCE_WRITER_TOKEN" => Some(SECOND_FINANCE_WRITER.into()),
        "EMOB_TEST_DUAL_TOKEN" => Some(DUAL.into()),
        "EMOB_TEST_FINANCE_TOKEN" => Some(FINANCE.into()),
        "BILLD_DATA_KEY" => Some(data.clone()),
        "BILLD_SIGNING_KEY" => Some(signing.clone()),
        "EMOB_OPERATOR_TOKEN" => Some(WRITER.into()),
        "EMOB_DESK_READ_TOKEN" => Some(READER.into()),
        "EMOB_WEBHOOK_SECRET" => Some(SECRET.into()),
        _ => None,
    })
}

type CustomerAccess = Arc<Mutex<std::collections::BTreeMap<String, Value>>>;

async fn provider(profile: Arc<Mutex<Value>>) -> String {
    provider_with_customers(profile, CustomerAccess::default()).await
}

async fn provider_with_customers(profile: Arc<Mutex<Value>>, customers: CustomerAccess) -> String {
    provider_with_case(profile, customers, Arc::new(Mutex::new(Value::Null))).await
}

async fn provider_with_case(
    profile: Arc<Mutex<Value>>,
    customers: CustomerAccess,
    case: Arc<Mutex<Value>>,
) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let routes = axum::Router::new().route(
        "/v1/empd/contracts/billing-agreements",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, Json(req): Json<Value>| {
                let profile = Arc::clone(&profile);
                async move {
                    let token = headers[axum::http::header::AUTHORIZATION].to_str().unwrap();
                    assert!(token == "Bearer retail-clerk" || token == "Bearer retail-reader");
                    if req["account"] != FLEET {
                        return Err(StatusCode::NOT_FOUND);
                    }
                    Ok(Json(profile.lock().unwrap().clone()))
                }
            },
        ),
    );
    let routes = routes.route(
        "/v1/empd/customer/me",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, Json(body): Json<Value>| {
                let access = Arc::clone(&customers);
                async move {
                    assert_eq!(body, json!({}));
                    let session = headers
                        .get("authorization")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.strip_prefix("Bearer "))
                        .ok_or(StatusCode::UNAUTHORIZED)?;
                    let grants = access
                        .lock()
                        .unwrap()
                        .get(session)
                        .cloned()
                        .ok_or(StatusCode::UNAUTHORIZED)?;
                    Ok::<_, StatusCode>(Json(grants))
                }
            },
        ),
    );
    let routes = routes.route(
        "/v1/empd/contracts/withdrawal/lookup",
        axum::routing::post(
            move |headers: axum::http::HeaderMap, Json(req): Json<Value>| {
                let case = Arc::clone(&case);
                async move {
                    assert_eq!(headers["authorization"], format!("Bearer {DUAL}"));
                    let row = case.lock().unwrap();
                    if row["agreement"] != req["agreement"] {
                        return Err(StatusCode::NOT_FOUND);
                    }
                    Ok(Json(row.clone()))
                }
            },
        ),
    );
    tokio::spawn(async move {
        axum::serve(listener, routes).await.unwrap();
    });
    format!("http://{addr}")
}

async fn run(scratch: &Scratch, provider: &str, env: Env) -> billd::daemon::Running {
    let mut estate: billd::daemon::Estate = emob_service::estate::from_str(ESTATE).unwrap();
    estate.operators.push(
        serde_json::from_value(json!({
            "name": "receivables-test", "token_env": "EMOB_TEST_FINANCE_TOKEN", "finance": true
        }))
        .unwrap(),
    );
    estate.operators.push(serde_json::from_value(json!({"name":"withdrawal-finance","token_env":"EMOB_TEST_DUAL_TOKEN","write":true,"finance":true})).unwrap());
    estate.operators.push(serde_json::from_value(json!({"name":"second finance writer","token_env":"EMOB_TEST_SECOND_FINANCE_WRITER_TOKEN","write":true,"finance":true})).unwrap());
    estate.services.empd = provider.to_owned();
    estate.partners.clear();
    estate.billing.vat_rate = dec("7"); // Wholesale configuration is independent.
    // A restart in one process: the previous instance's last connections
    // hold the journal for a moment, and factlog admits one writer.
    for _ in 0..200 {
        match billd::daemon::run_with_clock(
            billd::daemon::Options {
                http: "127.0.0.1:0".parse().unwrap(),
                ops: "127.0.0.1:0".parse().unwrap(),
                journal: scratch.0.clone(),
                estate: estate.clone(),
                env: env.clone(),
                shutdown: emob_service::Shutdown::new(),
                identity: emob_service::Identity::new("billd", "test"),
            },
            Arc::new(|| datetime!(2026-07-01 00:00 UTC)),
        )
        .await
        {
            Ok(running) => return running,
            Err(error) if format!("{error:#}").contains("held by another writer") => {
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
            Err(error) => panic!("{error:#}"),
        }
    }
    panic!("the previous instance never released the journal")
}

fn cdr(offer: &RetailOffer, n: i64) -> Cdr {
    let (s, e) = session(n, &format!("retail-{n}"), "150.0", "160.0");
    CdrBuilder::from_session(&s, Direction::Import)
        .unwrap()
        .key(
            offer.terms.operator.clone(),
            format!("retail-{n}").parse().unwrap(),
        )
        .evidence(EvidenceRef::from_evidence(&e, "OCMF"))
        .rated_with(&offer.terms.base)
        .build()
        .unwrap()
}

async fn deliver(
    running: &billd::daemon::Running,
    offer: &RetailOffer,
    n: i64,
    bound: bool,
) -> StatusCode {
    let record = cdr(offer, n);
    let mut data =
        json!({"cdr":record, "token":{"issuer":offer.terms.provider,"contract_id":"driver-a"}});
    if bound {
        data["retail"] = json!({"agreement":"a".repeat(64),"reference":offer.reference});
    }
    signed_delivery(running, &record.key.to_string(), data).await
}

async fn signed_delivery(running: &billd::daemon::Running, key: &str, data: Value) -> StatusCode {
    signed_envelope(running, key, data, |_| {}).await.0
}

/// Post a CDR as `csmsd` would, after `change` has edited the envelope.
async fn signed_envelope(
    running: &billd::daemon::Running,
    key: &str,
    data: Value,
    change: impl FnOnce(&mut Value),
) -> (StatusCode, String) {
    let csmsd = emob_service::cloudevent::Emitter::new(
        &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
        "csmsd",
    );
    let mut event = serde_json::to_value(
        csmsd
            .event(
                key,
                &emob_events::cdr::ISSUED,
                "session/S-1",
                &emob_events::envelope::Cause::by(&emob_service::Actor::Timer),
                time::macros::datetime!(2026-11-19 12:00 UTC),
                data,
            )
            .unwrap(),
    )
    .unwrap();
    change(&mut event);
    post_signed(running, key, &event, SECRET, &[]).await
}

/// Post `event` as delivery `key`, signed under `secret`, with `headers`.
async fn post_signed(
    running: &billd::daemon::Running,
    key: &str,
    event: &Value,
    secret: &str,
    headers: &[(&str, String)],
) -> (StatusCode, String) {
    let payload = serde_json::to_vec(event).unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let sig = webhook::sign(
        &webhook::Delivery {
            id: key,
            timestamp: now,
            payload: &payload,
        },
        &webhook::Secret::standard(secret).unwrap(),
    )
    .unwrap();
    let mut request = reqwest::Client::new()
        .post(format!("http://{}/v1/deliveries", running.http))
        .header(webhook::ID_HEADER, key)
        .header(webhook::TIMESTAMP_HEADER, now.to_string())
        .header(webhook::SIGNATURE_HEADER, sig);
    for (name, value) in headers {
        request = request.header(*name, value);
    }
    let response = request.body(payload).send().await.unwrap();
    (response.status(), response.text().await.unwrap())
}

/// The event `csmsd` would emit for `data` under delivery `key`.
fn cdr_event(key: &str, data: Value) -> Value {
    let csmsd = emob_service::cloudevent::Emitter::new(
        &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
        "csmsd",
    );
    serde_json::to_value(
        csmsd
            .event(
                key,
                &emob_events::cdr::ISSUED,
                "session/S-1",
                &emob_events::envelope::Cause::by(&emob_service::Actor::Timer),
                time::macros::datetime!(2026-11-19 12:00 UTC),
                data,
            )
            .unwrap(),
    )
    .unwrap()
}

/// Every journalled fact, opened.
fn journalled(running: &billd::daemon::Running) -> String {
    use emob_service::journal::Journal as _;
    running
        .books
        .lock()
        .unwrap()
        .journal()
        .records()
        .unwrap()
        .into_iter()
        .map(|record| format!("{} {}\n", record.kind, record.body))
        .collect()
}

/// A delivery carrying a malformed `traceparent` (as a header and as the
/// event's own extension) and a 10 KiB `tracestate` is processed, and nothing
/// of either is journalled.
// 048-stack-conformance/SR-133
#[tokio::test]
async fn sr_133_a_malformed_trace_context_is_dropped_not_journalled() {
    let (profile, offer) = fixture();
    let url = provider(Arc::new(Mutex::new(profile))).await;
    let dir = Scratch::new("retail-trace-context");
    let running = run(&dir, &url, env()).await;
    let record = cdr(&offer, 1);
    let key = record.key.to_string();
    let mut event = cdr_event(
        &key,
        json!({"cdr": record, "token": {"issuer": offer.terms.provider, "contract_id": "driver-a"},
               "retail": {"agreement": "a".repeat(64), "reference": offer.reference}}),
    );
    event["traceparent"] = json!("x-TRACEPARENT-MARKER");
    event["tracestate"] = json!("vendor=TRACESTATE-BODY-MARKER");
    let tracestate = format!("vendor=TRACESTATE-MARKER{}", "a".repeat(10 * 1024));
    let (status, body) = post_signed(
        &running,
        &key,
        &event,
        SECRET,
        &[("traceparent", "x".to_owned()), ("tracestate", tracestate)],
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"duplicate\":false"), "{body}");
    let facts = journalled(&running);
    assert!(
        facts.contains(r#""id":"retail-1""#),
        "the record is booked: {facts}"
    );
    for absent in [
        "TRACEPARENT-MARKER",
        "TRACESTATE-MARKER",
        "TRACESTATE-BODY-MARKER",
        "traceparent",
        "tracestate",
    ] {
        assert!(!facts.contains(absent), "{absent} is journalled: {facts}");
    }
    running.kill().await;
}

/// The same CDR again is a duplicate; another record under the same key from
/// `csmsd` is answered 409 and books nothing; the same source and id signed
/// by any other sender is refused before it is read.
// 048-stack-conformance/SR-134
#[tokio::test]
async fn sr_134_a_conflicting_copy_is_409_and_books_nothing() {
    let (profile, offer) = fixture();
    let url = provider(Arc::new(Mutex::new(profile))).await;
    let dir = Scratch::new("retail-dedupe");
    let running = run(&dir, &url, env()).await;
    let record = cdr(&offer, 1);
    let key = record.key.to_string();
    let data = |driver: &str| {
        json!({"cdr": record, "token": {"issuer": offer.terms.provider, "contract_id": driver},
               "retail": {"agreement": "a".repeat(64), "reference": offer.reference}})
    };
    let (status, body) = post_signed(
        &running,
        &key,
        &cdr_event(&key, data("driver-a")),
        SECRET,
        &[],
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, r#"{"duplicate":false}"#)
    );
    let booked = journalled(&running);
    let (status, body) = post_signed(
        &running,
        &key,
        &cdr_event(&key, data("driver-a")),
        SECRET,
        &[],
    )
    .await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, r#"{"duplicate":true}"#)
    );
    let (status, body) = post_signed(
        &running,
        &key,
        &cdr_event(&key, data("driver-b")),
        SECRET,
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.contains("conflicting delivery"), "{body}");
    let (status, body) = post_signed(
        &running,
        &key,
        &cdr_event(&key, data("driver-b")),
        "whsec_YW5vdGhlci1zZW5kZXJzLXNlY3JldC1rZXk=",
        &[],
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(journalled(&running), booked, "nothing more is booked");
    running.kill().await;
}

/// SR-108: a signed CDR without a known classification, or from another
/// deployment's `csmsd`, is refused by name and books nothing.
// 045-classified-events-erasure/SR-108
#[tokio::test]
async fn sr_108_an_unclassified_or_foreign_record_is_refused_by_name() {
    let (profile, offer) = fixture();
    let url = provider(Arc::new(Mutex::new(profile))).await;
    let dir = Scratch::new("retail-classification");
    let running = run(&dir, &url, env()).await;
    let initial = json_call(&running, "review", &june()).await;
    let record = cdr(&offer, 1);
    let data = json!({"cdr": record, "token": {"issuer": offer.terms.provider, "contract_id":"ordinary-seed"}});
    let key = record.key.to_string();
    for (change, names) in [
        (
            Box::new(|e: &mut Value| {
                e.as_object_mut().unwrap().remove("dataclassification");
            }) as Box<dyn FnOnce(&mut Value)>,
            "dataclassification",
        ),
        (
            Box::new(|e: &mut Value| e["dataclassification"] = json!("secret")),
            "dataclassification",
        ),
        (
            Box::new(|e: &mut Value| {
                e.as_object_mut().unwrap().remove("datacategory");
            }),
            "datacategory",
        ),
        (
            Box::new(|e: &mut Value| e["dataclassification"] = json!("internal")),
            "below confidential",
        ),
        (
            Box::new(|e: &mut Value| e["dataschema"] = json!("urn:example:cdr:1")),
            "dataschema",
        ),
        (
            Box::new(|e: &mut Value| {
                e["source"] = json!("http://127.0.0.1/tenants/elsewhere/emob/csmsd");
            }),
            "source",
        ),
    ] {
        let (status, body) = signed_envelope(&running, &key, data.clone(), change).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{names}: {body}");
        assert!(body.contains(names), "{body} does not name {names}");
    }
    assert_eq!(json_call(&running, "review", &june()).await, initial);
    running.kill().await;
}

fn june() -> Value {
    json!({"account":FLEET,"period":"2026-06"})
}
async fn call(
    running: &billd::daemon::Running,
    action: &str,
    token: &str,
    request: &Value,
) -> reqwest::Response {
    reqwest::Client::new()
        .post(format!("http://{}/v1/billd/retail/{action}", running.http))
        .bearer_auth(token)
        .json(request)
        .send()
        .await
        .unwrap()
}
async fn json_call(running: &billd::daemon::Running, action: &str, request: &Value) -> Value {
    let res = call(running, action, WRITER, request).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(res.headers()["cache-control"], "private, no-store");
    res.json().await.unwrap()
}

// driver-monthly-invoice/SR-304
#[tokio::test]
async fn account_close_replays_without_usage_and_credits_a_late_signed_charge() {
    let (roster, offer) = fixture();
    let roster = Arc::new(Mutex::new(roster));
    let url = provider(Arc::clone(&roster)).await;
    let dir = Scratch::new("retail-replay");
    let env = env();
    let first = run(&dir, &url, Arc::clone(&env)).await;
    let ready = json_call(&first, "review", &june()).await;
    assert_eq!(ready["state"], "ready", "{ready}");
    assert_eq!(ready["payable"], "23.80");
    assert_eq!(ready["net"], "20.00");
    let mut close = june();
    close["review"] = ready["review"].clone();
    assert_eq!(
        call(&first, "close", READER, &close).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&first, "lookup", "unrelated-customer", &june())
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let (issued, retry) = tokio::join!(
        json_call(&first, "close", &close),
        json_call(&first, "close", &close)
    );
    assert_eq!(issued, retry);
    let mut original = june();
    original["number"] = issued["number"].clone();
    for token in [WRITER, READER] {
        assert_eq!(
            call(&first, "document", token, &original).await.status(),
            StatusCode::FORBIDDEN
        );
    }
    let file = call(&first, "document", FINANCE, &original)
        .await
        .text()
        .await
        .unwrap();
    assert!(!file.contains("CDR ") && !file.contains("ZZ*SUB"));
    assert!(file.contains("MSP Mobility GmbH") && file.contains("Musterflotte GmbH"));
    assert_eq!(json_call(&first, "close", &close).await, issued);
    first.kill().await;
    let second = run(&dir, &url, env).await;
    assert_eq!(json_call(&second, "lookup", &june()).await, issued);
    assert_eq!(deliver(&second, &offer, 1, true).await, StatusCode::OK);
    assert_eq!(deliver(&second, &offer, 1, true).await, StatusCode::OK);
    assert_eq!(
        deliver(&second, &offer, 1, false).await,
        StatusCode::CONFLICT
    );
    let revised = json_call(&second, "review", &june()).await;
    assert_eq!(revised["payable"], "30.10", "{revised}");
    assert_eq!(revised["supersedes"], issued["number"]);
    let mut correction = june();
    correction["review"] = revised["review"].clone();
    let corrected = json_call(&second, "close", &correction).await;
    assert!(corrected["credit"].is_string());
    assert_ne!(issued["number"], corrected["number"]);
    assert_eq!(
        call(&second, "document", FINANCE, &original)
            .await
            .text()
            .await
            .unwrap(),
        file
    );
    let mut other = original.clone();
    other["account"] = Value::from("PAYER-PRIVATE");
    assert_eq!(
        call(&second, "document", FINANCE, &other).await.status(),
        StatusCode::NOT_FOUND
    );
    let mut credit = june();
    credit["number"] = corrected["credit"].clone();
    assert!(
        call(&second, "document", FINANCE, &credit)
            .await
            .text()
            .await
            .unwrap()
            .contains("CreditNote")
    );
    assert_eq!(json_call(&second, "close", &close).await, issued);
    assert_eq!(deliver(&second, &offer, 2, false).await, StatusCode::OK);
    let held = json_call(&second, "review", &june()).await;
    assert_eq!(held["state"], "held");
    assert_eq!(held["withheld"][0]["reason"], "authorization_mismatch");
    assert_eq!(json_call(&second, "lookup", &june()).await, corrected);
    let mut open = june();
    open["period"] = Value::from("2026-07");
    assert_eq!(
        call(&second, "review", READER, &open).await.status(),
        StatusCode::CONFLICT
    );
    second.kill().await;
}

// driver-monthly-invoice/SR-303
#[tokio::test]
async fn changed_profile_or_partial_fee_refuses_confirmation() {
    let (profile, _) = fixture();
    let roster = Arc::new(Mutex::new(profile));
    let url = provider(Arc::clone(&roster)).await;
    let dir = Scratch::new("retail-refusal");
    let running = run(&dir, &url, env()).await;
    let initial = json_call(&running, "review", &june()).await;
    let mut confirmation = june();
    confirmation["review"] = initial["review"].clone();
    roster.lock().unwrap()["agreements"][0]["at"] = Value::from("2026-06-02T08:00:00Z");
    let held = json_call(&running, "review", &june()).await;
    assert_eq!(held["state"], "held");
    assert_eq!(held["withheld"][0]["reason"], "partial_month");
    assert_eq!(
        call(&running, "close", WRITER, &confirmation)
            .await
            .status(),
        StatusCode::CONFLICT
    );
    assert_eq!(
        call(&running, "lookup", WRITER, &june()).await.status(),
        StatusCode::NOT_FOUND
    );
    {
        let mut roster = roster.lock().unwrap();
        roster["agreements"][0]["at"] = Value::from("2026-05-17T00:00:00Z");
        roster["agreements"][0]["ended_at"] = Value::from("2026-07-01T00:00:00Z");
        roster["agreements"].as_array_mut().unwrap().reverse();
    }
    assert_eq!(json_call(&running, "review", &june()).await, initial);
    roster.lock().unwrap()["agreements"][1]["ended_at"] = Value::from("2026-06-15T00:00:00Z");
    assert_eq!(
        json_call(&running, "review", &june()).await["withheld"][0]["reason"],
        "partial_month"
    );
    roster.lock().unwrap()["agreements"][1]["ended_at"] = Value::from("2026-06-01T00:00:00Z");
    assert_eq!(
        json_call(&running, "review", &june()).await["payable"],
        "11.90"
    );
    running.kill().await;
}

#[tokio::test]
async fn unrelated_card_is_excluded_and_unsigned_meter_data_holds_the_native_period() {
    let (profile, offer) = fixture();
    let url = provider(Arc::new(Mutex::new(profile))).await;
    let dir = Scratch::new("retail-evidence");
    let running = run(&dir, &url, env()).await;
    let initial = json_call(&running, "review", &june()).await;

    let ordinary = cdr(&offer, 1);
    let data = json!({"cdr": ordinary, "token": {"issuer": offer.terms.provider, "contract_id":"ordinary-seed"}});
    assert_eq!(
        signed_delivery(&running, &ordinary.key.to_string(), data).await,
        StatusCode::OK
    );
    assert_eq!(json_call(&running, "review", &june()).await, initial);

    let mut unsigned = cdr(&offer, 2);
    unsigned.evidence = None;
    let data = json!({"cdr": unsigned, "token": {"issuer": offer.terms.provider, "contract_id":"driver-a"}, "retail": {"agreement": "a".repeat(64), "reference":offer.reference}});
    assert_eq!(
        signed_delivery(&running, &unsigned.key.to_string(), data).await,
        StatusCode::OK
    );
    let held = json_call(&running, "review", &june()).await;
    assert_eq!(held["state"], "held");
    assert_eq!(held["withheld"][0]["reason"], "unverified_evidence");
    let mut close = june();
    close["review"] = initial["review"].clone();
    assert_eq!(
        call(&running, "close", WRITER, &close).await.status(),
        StatusCode::CONFLICT
    );
    running.kill().await;
}

#[tokio::test]
async fn confirmed_result_and_archived_xml_survive_provider_unavailability() {
    let (profile, _) = fixture();
    let roster = Arc::new(Mutex::new(profile));
    let url = provider(Arc::clone(&roster)).await;
    let dir = Scratch::new("retail-provider-offline");
    let running = run(&dir, &url, env()).await;
    let ready = json_call(&running, "review", &june()).await;
    let mut close = june();
    close["review"] = ready["review"].clone();
    let issued = json_call(&running, "close", &close).await;
    let before = call(&running, "document", FINANCE, &june())
        .await
        .bytes()
        .await
        .unwrap();
    *roster.lock().unwrap() = Value::Null;
    assert_eq!(
        call(&running, "review", WRITER, &june()).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(json_call(&running, "close", &close).await, issued);
    assert_eq!(json_call(&running, "lookup", &june()).await, issued);
    assert_eq!(
        call(&running, "document", FINANCE, &june())
            .await
            .bytes()
            .await
            .unwrap(),
        before
    );
    running.kill().await;
}

#[path = "customer.rs"]
mod customer;

#[path = "feed.rs"]
mod feed;

#[path = "withdrawal.rs"]
mod withdrawal;

#[path = "adjustment.rs"]
mod adjustment;

/// Spec 043: an agreement at a partner CPO's point. The base is the partner's
/// published ad-hoc price, 0.357 €/kWh gross; the plan adds 0.119 €/kWh.
fn roaming_fixture() -> (Value, RetailOffer, String) {
    let (_, local) = fixture();
    let mut fees = local.terms.fees.clone();
    fees.energy = dec("0.119");
    fees.session = dec("0");
    fees.roaming = dec("0");
    fees.monthly = dec("0");
    let mut base = local.terms.base.clone();
    base.elements[0].components.clear();
    base.elements[0].components.push(
        emob_tariff::PriceComponent::new(emob_tariff::Dimension::Energy, dec("0.357"))
            .with_vat(dec("19")),
    );
    let terms = RetailTerms {
        operator: "DE*PRT".parse().unwrap(),
        fees,
        base,
        ..local.terms
    };
    let offer = RetailOffer {
        reference: terms.reference(),
        terms,
    };
    let agreement = "r".repeat(64);
    let account = fixture().0["account"].clone();
    let roster = json!({"account": account, "agreements": [{
        "agreement": agreement, "account": FLEET, "emaid": "driver-r",
        "at": "2026-05-17T00:00:00Z", "offer": offer,
    }]});
    (roster, offer, agreement)
}

/// The partner's record of session `n`, as `roamd` hands it over: unpriced,
/// its signed values verified, `reference` echoed, 3.57 € claimed.
async fn hand_over(
    running: &billd::daemon::Running,
    offer: &RetailOffer,
    n: i64,
    id: &str,
    reference: &str,
    verified: bool,
) -> StatusCode {
    let (s, e) = session(n, id, "150.0", "160.0");
    let mut builder = CdrBuilder::from_session(&s, Direction::Import)
        .unwrap()
        .key(offer.terms.operator.clone(), id.parse().unwrap());
    if verified {
        builder = builder.evidence(EvidenceRef::from_evidence(&e, "OCMF"));
    }
    let mut record = builder.build().unwrap();
    record.authorization_reference = Some(reference.to_owned());
    let roamd = emob_service::cloudevent::Emitter::new(
        &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
        "roamd",
    );
    let event = serde_json::to_value(
        roamd
            .event(
                record.key.to_string(),
                &emob_events::cdr::RECEIVED,
                format!("cdr/{id}"),
                &emob_events::envelope::Cause::by(&emob_service::Actor::Timer),
                time::macros::datetime!(2026-11-19 12:00 UTC),
                json!({
                    "cdr": record,
                    "token": {"issuer": offer.terms.provider, "contract_id": "driver-r"},
                    "partner": "DE*PRT", "stated_gross": "3.57", "currency": "EUR",
                    "signed_values": [{"nature": "End", "signed_data": format!("OCMF|{id}")}],
                }),
            )
            .unwrap(),
    )
    .unwrap();
    post_signed(running, &record.key.to_string(), &event, SECRET, &[])
        .await
        .0
}

// 043-roaming-retail-close/SR-030
#[tokio::test]
async fn sr_030_a_charge_at_a_partner_point_bills_the_offer_and_keeps_the_partners_claim() {
    let (roster, offer, agreement) = roaming_fixture();
    let url = provider(Arc::new(Mutex::new(roster))).await;
    let dir = Scratch::new("retail-roaming");
    let env = env();
    let running = run(&dir, &url, Arc::clone(&env)).await;
    let reference = emob_service::estate::roaming_reference(&agreement);
    assert_eq!(reference.len(), 36, "fits OCPI's authorization_reference");

    // The worked charge; a second record restating the same signed values
    // under another id; one without verifiable values; one naming another
    // authorisation.
    assert_eq!(
        hand_over(&running, &offer, 1, "PRT-1", &reference, true).await,
        StatusCode::OK
    );
    assert_eq!(
        hand_over(&running, &offer, 1, "PRT-1B", &reference, true).await,
        StatusCode::OK
    );
    assert_eq!(
        hand_over(&running, &offer, 2, "PRT-2", &reference, false).await,
        StatusCode::OK
    );
    assert_eq!(
        hand_over(
            &running,
            &offer,
            3,
            "PRT-3",
            "A0000000000000000000000000000000000",
            true
        )
        .await,
        StatusCode::OK
    );
    assert_eq!(
        hand_over(&running, &offer, 1, "PRT-1", &reference, true).await,
        StatusCode::OK,
        "a retry is a duplicate"
    );

    let review = json_call(&running, "review", &june()).await;
    assert_eq!(
        review["state"], "ready",
        "set-aside partner records do not hold the month: {review}"
    );
    let lines = review["lines"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "{review}");
    assert_eq!(lines[0]["gross"], "4.76", "10 kWh × (0.357 + 0.119)");
    assert_eq!(
        lines[0]["cpo_gross"], "3.57",
        "the partner's own claim, kept beside it"
    );
    assert_eq!(lines[0]["cpo"], "DE*PRT");
    let aside: Vec<(&str, &str)> = review["set_aside"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| (h["source"].as_str().unwrap(), h["reason"].as_str().unwrap()))
        .collect();
    assert!(
        aside.contains(&("DE*PRT/PRT-1B", "measurement_already_billed")),
        "{aside:?}"
    );
    assert!(
        aside.contains(&("DE*PRT/PRT-2", "unverified_evidence")),
        "{aside:?}"
    );
    assert!(
        aside.contains(&("DE*PRT/PRT-3", "unknown_authorization")),
        "{aside:?}"
    );

    // Closed once; a repeat close and a restart give the same invoice.
    let mut close = june();
    close["review"] = review["review"].clone();
    let issued = json_call(&running, "close", &close).await;
    assert_eq!(issued["gross"], "4.76", "{issued}");
    assert_eq!(json_call(&running, "close", &close).await, issued);
    running.kill().await;
    let again = run(&dir, &url, env).await;
    assert_eq!(json_call(&again, "lookup", &june()).await, issued);
    again.kill().await;
}

// 043-roaming-retail-close/SR-031
#[tokio::test]
async fn sr_031_the_payer_reads_the_roamed_invoice_and_nobody_sees_the_partners_claim() {
    let (roster, offer, agreement) = roaming_fixture();
    let access = CustomerAccess::default();
    // A driver's grant names its home point; a partner's record is theirs by
    // the agreement's reference and their contract, wherever they charged.
    let grant = |agreement: &str, emaid: &str| {
        json!({"agreement": agreement, "emaid": emaid,
               "reference": offer.reference, "point": "DE*ABC*E00001"})
    };
    {
        let mut users = access.lock().unwrap();
        users.insert(
            "payer-session".into(),
            json!({"subject":"driver-r", "accounts":[FLEET],
                   "agreements":[grant(&agreement, "driver-r")]}),
        );
        users.insert(
            "stranger-session".into(),
            json!({"subject":"other", "accounts":["PAYER-PRIVATE"],
                   "agreements":[grant(&agreement, "driver-x"), grant(&"s".repeat(64), "driver-r")]}),
        );
    }
    let url = provider_with_customers(Arc::new(Mutex::new(roster)), Arc::clone(&access)).await;
    let dir = Scratch::new("retail-roaming-read");
    let running = run(&dir, &url, env()).await;
    let reference = emob_service::estate::roaming_reference(&agreement);
    assert_eq!(
        hand_over(&running, &offer, 1, "PRT-1", &reference, true).await,
        StatusCode::OK
    );
    let mut close = june();
    close["review"] = json_call(&running, "review", &june()).await["review"].clone();
    let issued = json_call(&running, "close", &close).await;
    assert_eq!(issued["gross"], "4.76", "{issued}");

    let read = |session: &'static str, route: &'static str, body: Value| {
        let http = running.http;
        async move {
            reqwest::Client::new()
                .post(format!("http://{http}/v1/billd/customer/{route}"))
                .bearer_auth(session)
                .json(&body)
                .send()
                .await
                .unwrap()
        }
    };
    let number = json!({"number": issued["number"]});

    // The payer finds it in their history and opens it.
    let history: Value = read("payer-session", "history", json!({}))
        .await
        .json()
        .await
        .unwrap();
    assert!(
        history["invoices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["number"] == issued["number"]),
        "{history}"
    );
    // The charge is in the driver's history with the partner's signed values.
    let session = &history["receipts"][0];
    assert_eq!(session["source"], "DE*PRT/PRT-1", "{history}");
    assert_eq!(session["cpo"], "DE*PRT");
    assert_eq!(
        session["signed_values"],
        json!([{"nature": "End", "signed_data": "OCMF|PRT-1"}])
    );
    assert!(session.get("receipt").is_none(), "{session}");
    let document = read("payer-session", "document", number.clone()).await;
    assert_eq!(document.status(), StatusCode::OK);
    let xml = document.text().await.unwrap();
    assert!(xml.contains("4.76"), "the retail amount");
    assert!(
        !xml.contains("3.57"),
        "the partner's wholesale claim is finance's, never the customer's"
    );

    // Another payer gets nothing, not even that it exists.
    let stranger: Value = read("stranger-session", "history", json!({}))
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(stranger["invoices"], json!([]), "{stranger}");
    assert_eq!(
        stranger["receipts"],
        json!([]),
        "neither another contract on the agreement nor the contract on another agreement sees it"
    );
    assert_eq!(
        read("stranger-session", "document", number).await.status(),
        StatusCode::NOT_FOUND
    );
    running.kill().await;
}
