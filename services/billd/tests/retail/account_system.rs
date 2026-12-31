//! An account system for the tests: it checks what konto checks on the way
//! in, records what it was sent and answers as scripted.
use super::{KONTO_SECRET, KONTO_TOKEN};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use emob_service::webhook;
use rust_decimal::Decimal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

/// One request it took.
#[derive(Clone, Debug)]
pub(super) struct Seen {
    pub path: String,
    /// `Idempotency-Key` of a holder, `webhook-id` of a batch.
    pub id: String,
    pub body: String,
}

impl Seen {
    pub(super) fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

type Answer = (u16, Vec<(&'static str, String)>, String);

#[derive(Clone, Default)]
pub(super) struct Konto {
    pub url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    answers: Arc<Mutex<VecDeque<Answer>>>,
    pages: Arc<Mutex<VecDeque<(u16, String)>>>,
    asked: Arc<Mutex<Vec<String>>>,
    booked: Arc<Mutex<BTreeMap<String, Booked>>>,
}

/// An invoice in its books.
struct Booked {
    content: Value,
    cancelled_by: Option<String>,
}

fn invalid(urn: &str, document: &Value) -> Option<String> {
    let validator = emob_service::dataschema::validator_among(billd::handover::CONTRACTS, urn);
    validator
        .iter_errors(document)
        .next()
        .map(|error| format!("{urn}: {error} at {}", error.instance_path()))
}

impl Konto {
    pub(super) async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let konto = Self {
            url: format!("http://{}/v1", listener.local_addr().unwrap()),
            ..Self::default()
        };
        let routes = axum::Router::new()
            .route("/v1/accounts/{account}/holder", axum::routing::post(holder))
            .route("/v1/events", axum::routing::post(events))
            .route("/v1/feed", axum::routing::get(feed))
            .route("/v1/receivables", axum::routing::post(receivables))
            .with_state(konto.clone());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        konto
    }

    /// Answer the next holder or batch with this instead of taking it.
    pub(super) fn answer(&self, status: u16, headers: &[(&'static str, &str)], body: &str) {
        self.answers.lock().unwrap().push_back((
            status,
            headers.iter().map(|(k, v)| (*k, (*v).to_owned())).collect(),
            body.to_owned(),
        ));
    }

    /// The next feed page.
    pub(super) fn page(&self, status: u16, body: impl ToString) {
        self.pages
            .lock()
            .unwrap()
            .push_back((status, body.to_string()));
    }

    /// The cursors the feed was asked with.
    pub(super) fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    pub(super) fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    /// Wait until `count` requests were taken.
    pub(super) async fn takes(&self, count: usize) -> Vec<Seen> {
        for _ in 0..400 {
            if self.seen().len() >= count {
                return self.seen();
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("{count} requests never came: {:#?}", self.seen());
    }

    /// What it holds a partner to owe, over all invoices it booked.
    pub(super) fn owed(&self) -> Decimal {
        self.booked
            .lock()
            .unwrap()
            .values()
            .map(|b| decimal(&b.content["gross"]))
            .sum()
    }

    /// Book `invoice` by konto's rules, or say why not.
    fn book(&self, invoice: &Value) -> Result<StatusCode, (u16, &'static str, String)> {
        let no = |code, why: String| Err((422, code, why));
        let number = invoice["number"].as_str().unwrap_or_default().to_owned();
        let known = [
            "number",
            "digest",
            "account",
            "issue_date",
            "due_date",
            "items",
            "gross",
            "mandate",
            "cancels",
        ];
        for field in invoice.as_object().unwrap().keys() {
            if !known.contains(&field.as_str()) {
                return no("invalid_request", format!("unknown field {field}"));
            }
        }
        let digest = invoice["digest"].as_str().unwrap_or_default();
        let hex = digest.strip_prefix("sha256:").unwrap_or(digest);
        if hex.len() != 64 || number.is_empty() || number.len() > 64 {
            return no("invalid_id", format!("{number} {digest}"));
        }
        if invoice["due_date"].as_str() < invoice["issue_date"].as_str() {
            return no("due_before_issue", number);
        }
        let mut groups: BTreeMap<(String, Decimal), (Decimal, Decimal, i64)> = BTreeMap::new();
        for item in invoice["items"].as_array().unwrap() {
            let contract = item["contract"].as_str().unwrap();
            if !contract.starts_with("emob:") {
                return Err((403, "foreign_contract", contract.to_owned()));
            }
            let (rate, net, tax) = (
                decimal(&item["rate"]),
                decimal(&item["net"]),
                decimal(&item["tax"]),
            );
            let category = item["category"].as_str().unwrap();
            let taxed = category == "S";
            if !["S", "Z", "E", "AE", "O"].contains(&category)
                || taxed != (rate > Decimal::ZERO)
                || (!taxed && !tax.is_zero())
                || net.scale() > 2
                || tax.scale() > 2
            {
                return no("invalid_amount", item.to_string());
            }
            let group = groups.entry((category.to_owned(), rate)).or_default();
            *group = (group.0 + net, group.1 + tax, group.2 + 1);
        }
        for ((_, rate), (net, tax, items)) in &groups {
            if (tax - net * rate / Decimal::ONE_HUNDRED).abs() > Decimal::new(*items, 2) {
                return no("invalid_amount", format!("{rate} % of {net} is not {tax}"));
            }
        }
        let sum: Decimal = groups.values().map(|(net, tax, _)| net + tax).sum();
        if sum != decimal(&invoice["gross"]) || sum.is_zero() {
            return no("invalid_amount", format!("the items add up to {sum}"));
        }
        let mut booked = self.booked.lock().unwrap();
        if let Some(held) = booked.get(&number) {
            return if held.content == *invoice {
                Ok(StatusCode::OK)
            } else {
                no("duplicate_id", number)
            };
        }
        if let Some(original) = invoice["cancels"].as_str() {
            let Some(held) = booked.get_mut(original) else {
                return Err((404, "not_booked", original.to_owned()));
            };
            if held.cancelled_by.is_some()
                || !held.content["cancels"].is_null()
                || legs(&held.content, Decimal::ONE) != legs(invoice, Decimal::NEGATIVE_ONE)
            {
                return no("cancellation_mismatch", original.to_owned());
            }
            held.cancelled_by = Some(number.clone());
        }
        booked.insert(
            number,
            Booked {
                content: invoice.clone(),
                cancelled_by: None,
            },
        );
        Ok(StatusCode::CREATED)
    }

    fn take(&self, path: String, id: &str, body: &Bytes, checked: Option<String>) -> Response {
        self.seen.lock().unwrap().push(Seen {
            path,
            id: id.to_owned(),
            body: String::from_utf8_lossy(body).into_owned(),
        });
        if let Some((status, headers, body)) = self.answers.lock().unwrap().pop_front() {
            let mut response = (StatusCode::from_u16(status).unwrap(), body).into_response();
            for (name, value) in headers {
                response.headers_mut().insert(name, value.parse().unwrap());
            }
            return response;
        }
        match checked {
            // What konto would refuse is a defect of the sender: say which.
            Some(why) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"title": why}).to_string(),
            )
                .into_response(),
            None => (StatusCode::OK, json!({"use": "now"}).to_string()).into_response(),
        }
    }
}

async fn holder(
    State(konto): State<Konto>,
    Path(account): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let document: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let checked = if headers.get("authorization").and_then(|v| v.to_str().ok())
        != Some(&format!("Bearer {KONTO_TOKEN}"))
    {
        Some("not the producer's token".to_owned())
    } else if document["client_reference"] != key {
        Some("the key is unlike client_reference".to_owned())
    } else if document["holder"] != format!("emob:holder/{account}") {
        Some("another holder".to_owned())
    } else {
        invalid(billd::handover::ACCOUNT_HOLDER, &document)
    };
    konto.take(format!("accounts/{account}/holder"), key, &body, checked)
}

fn decimal(value: &Value) -> Decimal {
    value.as_str().unwrap().parse().unwrap()
}

/// The account and the signed amounts of an invoice.
fn legs(invoice: &Value, sign: Decimal) -> Vec<(String, Decimal, Decimal)> {
    let mut legs: Vec<_> = invoice["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                format!(
                    "{}/{}/{}/{}/{}",
                    invoice["account"],
                    item["contract"],
                    item["section"],
                    item["category"],
                    item["rate"]
                ),
                decimal(&item["net"]) * sign,
                decimal(&item["tax"]) * sign,
            )
        })
        .collect();
    legs.sort();
    legs
}

async fn receivables(State(konto): State<Konto>, headers: HeaderMap, body: Bytes) -> Response {
    assert_eq!(headers["authorization"], format!("Bearer {KONTO_TOKEN}"));
    let invoice: Value = serde_json::from_slice(&body).unwrap();
    let scripted = !konto.answers.lock().unwrap().is_empty();
    let number = invoice["number"].as_str().unwrap_or_default().to_owned();
    let taken = konto.take("receivables".to_owned(), &number, &body, None);
    if scripted {
        return taken;
    }
    match konto.book(&invoice) {
        Ok(status) => status.into_response(),
        Err((status, code, detail)) => (
            StatusCode::from_u16(status).unwrap(),
            json!({
                "type": format!("urn:konto:refusal:{code}"),
                "title": code,
                "status": status,
                "detail": detail,
            })
            .to_string(),
        )
            .into_response(),
    }
}

async fn events(State(konto): State<Konto>, headers: HeaderMap, body: Bytes) -> Response {
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
    };
    let id = header("webhook-id");
    let delivery = webhook::Delivery {
        id,
        timestamp: header("webhook-timestamp").parse().unwrap_or_default(),
        payload: &body,
    };
    let secret = webhook::Secret::standard(KONTO_SECRET).unwrap();
    let batch: Vec<Value> = serde_json::from_slice(&body).unwrap_or_default();
    let checked = if !webhook::verify(&delivery, &[secret], header("webhook-signature")) {
        Some("the signature does not verify".to_owned())
    } else if header("content-type") != "application/cloudevents-batch+json" {
        Some("not a batch".to_owned())
    } else if batch.is_empty() || batch.len() > 1000 {
        Some(format!("a batch of {}", batch.len()))
    } else {
        batch.iter().find_map(|event| {
            let urn = event["dataschema"].as_str().unwrap_or_default();
            if event["id"].as_str().is_none_or(str::is_empty) || event["time"].is_null() {
                return Some("an event without id or time".to_owned());
            }
            invalid(urn, &event["data"])
        })
    };
    konto.take("events".to_owned(), id, &body, checked)
}

async fn feed(
    State(konto): State<Konto>,
    Query(query): Query<std::collections::BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    assert_eq!(headers["authorization"], format!("Bearer {KONTO_TOKEN}"));
    assert!(query.contains_key("filter"));
    let after = query.get("after").cloned().unwrap_or_default();
    konto.asked.lock().unwrap().push(after.clone());
    match konto.pages.lock().unwrap().pop_front() {
        Some((status, body)) => (StatusCode::from_u16(status).unwrap(), body).into_response(),
        None => json!({"events": [], "next": after.parse::<u64>().unwrap_or(0)})
            .to_string()
            .into_response(),
    }
}
