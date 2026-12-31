//! `cargo xtask account-system`: the account system `billd` hands its closed months and
//! the partners' invoices to, as a receiver for the demo and the Python tests.
//!
//! It issues no bill. It checks what konto checks on the way in (the signature, the
//! vendored contracts, a holder before its lines, a section before its charges, a
//! correction inside its original, a cancellation that takes its whole invoice back) and
//! keeps what it took in memory, so a run can say what arrived and in which order.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use billd::handover::{ACCOUNT_HOLDER, BILL_SECTION, CONTRACTS, RATED_CHARGE};
use emob_service::webhook;
use rust_decimal::Decimal;
use serde::Serialize;
use serde_json::{Value, json};

/// The estate's names for the two secrets.
pub const SIGNING_SECRET: &str = "EMOB_KONTO_SIGNING_SECRET";
/// The bearer of the holder and the feed.
pub const PRODUCER_TOKEN: &str = "EMOB_KONTO_PRODUCER_TOKEN";

const USAGE: &str = "usage: cargo xtask account-system [--listen ADDR] [--source PREFIX]\n\n\
    Takes what billd hands over, on ADDR (default 127.0.0.1:9591), checked as konto\n\
    checks it. EMOB_KONTO_SIGNING_SECRET and EMOB_KONTO_PRODUCER_TOKEN are the\n\
    estate's. GET /taken lists what arrived. It issues no bill: konto does.\n";

/// One thing it took, in the order it came.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// The contract account.
    pub account: String,
    /// `holder`, `section`, `charge`, `correction`, `invoice` or `cancellation`.
    pub kind: &'static str,
    /// The holder's or line's `client_reference`, a section's key, an
    /// invoice's number.
    pub reference: String,
    /// A line's or an invoice's signed gross.
    pub amount: Option<String>,
    /// The line a correction corrects, the invoice a cancellation cancels.
    pub corrects: Option<String>,
}

#[derive(Clone)]
struct Line {
    account: String,
    /// What stands on it after its corrections.
    left: Decimal,
    correction: bool,
}

#[derive(Clone, Default)]
struct Taken {
    /// Per account: the contracts its holder names.
    holders: BTreeMap<String, BTreeSet<String>>,
    /// Every key and event id it answered, with the body it came with.
    bodies: BTreeMap<String, Value>,
    sections: BTreeSet<(String, String)>,
    lines: BTreeMap<String, Line>,
    /// Per number: the invoice, and whether it was cancelled.
    invoices: BTreeMap<String, (Value, bool)>,
    log: Vec<Entry>,
}

/// The receiver, shared with whoever started it.
#[derive(Clone)]
pub struct Receiver {
    secret: webhook::Secret,
    token: String,
    /// Events come from a source under this prefix, when one is set.
    source: Option<String>,
    taken: Arc<Mutex<Taken>>,
}

fn problem(status: StatusCode, title: impl Into<String>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/problem+json")],
        json!({"title": title.into(), "status": status.as_u16()}).to_string(),
    )
        .into_response()
}

fn invalid(urn: &str, document: &Value) -> Option<String> {
    emob_service::dataschema::validator_among(CONTRACTS, urn)
        .iter_errors(document)
        .next()
        .map(|error| format!("{urn}: {error} at {}", error.instance_path()))
}

fn text<'a>(document: &'a Value, field: &str) -> &'a str {
    document[field].as_str().unwrap_or_default()
}

impl Taken {
    /// `Ok(false)` for a repeat of what was taken, a refusal for the same key with another body.
    fn first(&mut self, key: &str, body: &Value) -> Result<bool, String> {
        match self.bodies.get(key) {
            Some(known) if known == body => Ok(false),
            Some(_) => Err(format!("{key} came before with another body")),
            None => {
                self.bodies.insert(key.to_owned(), body.clone());
                Ok(true)
            }
        }
    }

    fn section(&mut self, data: &Value) -> Result<(), String> {
        let contract = text(data, "contract");
        let Some(account) = self
            .holders
            .iter()
            .find(|(_, contracts)| contracts.contains(contract))
            .map(|(account, _)| account.clone())
        else {
            return Err(format!("no holder names the contract {contract}"));
        };
        let key = text(data, "key").to_owned();
        self.sections.insert((account.clone(), key.clone()));
        self.log.push(Entry {
            account,
            kind: "section",
            reference: key,
            amount: None,
            corrects: None,
        });
        Ok(())
    }

    fn charge(&mut self, data: &Value) -> Result<(), String> {
        let reference = text(data, "client_reference").to_owned();
        let account = text(data, "account").to_owned();
        let contract = text(data, "source_reference");
        if !self
            .holders
            .get(&account)
            .is_some_and(|contracts| contracts.contains(contract))
        {
            return Err(format!(
                "{reference}: the account {account} has no holder for {contract}"
            ));
        }
        let section = text(data, "section").to_owned();
        if !self.sections.contains(&(account.clone(), section.clone())) {
            return Err(format!(
                "{reference}: a charge before its section {section}"
            ));
        }
        let amount = text(&data["gross_amount"], "value");
        let gross: Decimal = amount
            .parse()
            .map_err(|_| format!("{reference}: no gross amount"))?;
        let corrects = data["corrects"].as_str().map(str::to_owned);
        if let Some(original) = &corrects {
            let line = self
                .lines
                .get_mut(original)
                .filter(|line| line.account == account)
                .ok_or_else(|| format!("{reference}: corrects the unknown line {original}"))?;
            if line.correction {
                return Err(format!("{reference}: corrects a correction, {original}"));
            }
            if !gross.is_sign_negative() || line.left + gross < Decimal::ZERO {
                return Err(format!("{reference}: takes {original} past zero"));
            }
            line.left += gross;
        }
        self.lines.insert(
            reference.clone(),
            Line {
                account: account.clone(),
                left: gross,
                correction: corrects.is_some(),
            },
        );
        self.log.push(Entry {
            account,
            kind: if corrects.is_some() {
                "correction"
            } else {
                "charge"
            },
            reference,
            amount: Some(amount.to_owned()),
            corrects,
        });
        Ok(())
    }
}

/// What a document moves, per contract, section, category and rate.
fn moves(invoice: &Value, sign: Decimal) -> Result<Vec<(String, Decimal, Decimal)>, String> {
    let amount = |value: &Value| {
        value
            .as_str()
            .and_then(|text| text.parse::<Decimal>().ok())
            .map(|amount| amount * sign)
            .ok_or_else(|| format!("{value} is no amount"))
    };
    let mut moves = Vec::new();
    for item in invoice["items"].as_array().into_iter().flatten() {
        let contract = text(item, "contract");
        if !contract.starts_with("emob:") {
            return Err(format!("the contract {contract} is not the producer's"));
        }
        let leg = [
            contract,
            text(item, "section"),
            text(item, "category"),
            text(item, "rate"),
        ];
        moves.push((leg.join("|"), amount(&item["net"])?, amount(&item["tax"])?));
    }
    moves.sort();
    Ok(moves)
}

impl Taken {
    /// Books an invoice another system numbered; `Ok(false)` for a repeat.
    fn invoice(&mut self, invoice: &Value) -> Result<bool, String> {
        let number = text(invoice, "number").to_owned();
        if number.is_empty() || !text(invoice, "digest").starts_with("sha256:") {
            return Err("an invoice has a number and a digest".to_owned());
        }
        if let Some((held, _)) = self.invoices.get(&number) {
            return if held == invoice {
                Ok(false)
            } else {
                Err(format!("{number} came before with another content"))
            };
        }
        let own = moves(invoice, Decimal::ONE)?;
        let sum: Decimal = own.iter().map(|(_, net, tax)| net + tax).sum();
        let gross = text(invoice, "gross");
        if gross.parse() != Ok(sum) || sum.is_zero() {
            return Err(format!(
                "{number}: the items add up to {sum}, not to {gross}"
            ));
        }
        let cancels = invoice["cancels"].as_str().map(str::to_owned);
        if let Some(original) = &cancels {
            let (held, cancelled) = self
                .invoices
                .get_mut(original)
                .ok_or_else(|| format!("{number}: cancels the unknown {original}"))?;
            if *cancelled
                || !held["cancels"].is_null()
                || moves(held, Decimal::NEGATIVE_ONE)? != own
            {
                return Err(format!("{number}: does not take back {original}"));
            }
            *cancelled = true;
        }
        self.log.push(Entry {
            account: text(invoice, "account").to_owned(),
            kind: if cancels.is_some() {
                "cancellation"
            } else {
                "invoice"
            },
            reference: number.clone(),
            amount: Some(gross.to_owned()),
            corrects: cancels,
        });
        self.invoices.insert(number, (invoice.clone(), false));
        Ok(true)
    }
}

impl Receiver {
    /// A receiver that takes what is signed with `secret` and borne by `token`.
    ///
    /// # Errors
    /// A signing secret that is not `whsec_<base64>`.
    pub fn new(secret: &str, token: &str, source: Option<String>) -> anyhow::Result<Self> {
        Ok(Self {
            secret: webhook::Secret::standard(secret)
                .map_err(|error| anyhow::anyhow!("{SIGNING_SECRET}: {error}"))?,
            token: token.to_owned(),
            source,
            taken: Arc::default(),
        })
    }

    /// What it took, in the order it came.
    #[must_use]
    pub fn taken(&self) -> Vec<Entry> {
        self.lock().log.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Taken> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn borne(&self, headers: &HeaderMap) -> bool {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            == Some(&format!("Bearer {}", self.token))
    }

    /// The routes, for a listener of the caller's.
    pub fn router(&self) -> Router {
        Router::new()
            .route("/", get(front))
            .route("/taken", get(taken))
            .route("/v1/accounts/{account}/holder", post(holder))
            .route("/v1/receivables", post(receivables))
            .route("/v1/events", post(events))
            .route("/v1/feed", get(feed))
            .with_state(self.clone())
    }

    /// Serve on `listener` until the task is dropped.
    pub fn serve(&self, listener: tokio::net::TcpListener) -> tokio::task::JoinHandle<()> {
        let routes = self.router();
        tokio::spawn(async move {
            let _ = axum::serve(listener, routes).await;
        })
    }
}

async fn front(State(receiver): State<Receiver>) -> String {
    let taken = receiver.lock();
    format!(
        "emob's test account system: {} holders, {} lines taken. It issues no bill; konto does.\n",
        taken.holders.len(),
        taken.lines.len()
    )
}

async fn taken(State(receiver): State<Receiver>, headers: HeaderMap) -> Response {
    if !receiver.borne(&headers) {
        return problem(StatusCode::UNAUTHORIZED, "not the producer's token");
    }
    Json(receiver.taken()).into_response()
}

async fn holder(
    State(receiver): State<Receiver>,
    Path(account): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !receiver.borne(&headers) {
        return problem(StatusCode::UNAUTHORIZED, "not the producer's token");
    }
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let Ok(document) = serde_json::from_slice::<Value>(&body) else {
        return problem(StatusCode::BAD_REQUEST, "the holder is not JSON");
    };
    if key.is_empty() || text(&document, "client_reference") != key {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the Idempotency-Key is unlike client_reference",
        );
    }
    if let Some(why) = invalid(ACCOUNT_HOLDER, &document) {
        return problem(StatusCode::UNPROCESSABLE_ENTITY, why);
    }
    let mut taken = receiver.lock();
    match taken.first(key, &document) {
        Err(why) => return problem(StatusCode::CONFLICT, why),
        Ok(false) => return Json(json!({"use": "now"})).into_response(),
        Ok(true) => {}
    }
    let contracts = document["contracts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|contract| contract.as_str().map(str::to_owned))
        .collect();
    taken.holders.insert(account.clone(), contracts);
    taken.log.push(Entry {
        account,
        kind: "holder",
        reference: key.to_owned(),
        amount: None,
        corrects: None,
    });
    Json(json!({"use": "now"})).into_response()
}

async fn receivables(
    State(receiver): State<Receiver>,
    headers: HeaderMap,
    Json(invoice): Json<Value>,
) -> Response {
    if !receiver.borne(&headers) {
        return problem(StatusCode::UNAUTHORIZED, "not the producer's token");
    }
    match receiver.lock().invoice(&invoice) {
        Ok(true) => StatusCode::CREATED.into_response(),
        Ok(false) => StatusCode::OK.into_response(),
        Err(why) => problem(StatusCode::UNPROCESSABLE_ENTITY, why),
    }
}

async fn events(State(receiver): State<Receiver>, headers: HeaderMap, body: Bytes) -> Response {
    let field = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
    };
    let delivery = webhook::Delivery {
        id: field("webhook-id"),
        timestamp: field("webhook-timestamp").parse().unwrap_or_default(),
        payload: &body,
    };
    if !webhook::verify(
        &delivery,
        std::slice::from_ref(&receiver.secret),
        field("webhook-signature"),
    ) {
        return problem(StatusCode::UNAUTHORIZED, "the signature does not verify");
    }
    if field("content-type") != "application/cloudevents-batch+json" {
        return problem(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "not a CloudEvents batch",
        );
    }
    let batch: Vec<Value> = serde_json::from_slice(&body).unwrap_or_default();
    if batch.is_empty() || batch.len() > 1000 {
        return problem(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("a batch of {} events", batch.len()),
        );
    }
    let mut taken = receiver.lock();
    // A batch is taken whole or not at all: each event is checked against
    // what the earlier ones of the same batch brought.
    let mut next = taken.clone();
    for event in &batch {
        let id = text(event, "id");
        let data = &event["data"];
        let urn = text(event, "dataschema");
        let outcome = if id.is_empty() || event["time"].is_null() {
            Err("an event without id or time".to_owned())
        } else if receiver
            .source
            .as_ref()
            .is_some_and(|prefix| !text(event, "source").starts_with(prefix.as_str()))
        {
            Err(format!(
                "{id}: the source {} is outside the sender's prefix",
                text(event, "source")
            ))
        } else if urn != RATED_CHARGE && urn != BILL_SECTION {
            Err(format!("{id}: the dataschema {urn} is not taken here"))
        } else if let Some(why) = invalid(urn, data) {
            Err(why)
        } else {
            match next.first(id, data) {
                Err(why) => Err(why),
                Ok(false) => Ok(()),
                Ok(true) if urn == BILL_SECTION => next.section(data),
                Ok(true) => next.charge(data),
            }
        };
        if let Err(why) = outcome {
            return problem(StatusCode::UNPROCESSABLE_ENTITY, why);
        }
    }
    *taken = next;
    StatusCode::ACCEPTED.into_response()
}

async fn feed(
    State(receiver): State<Receiver>,
    Query(query): Query<BTreeMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    if !receiver.borne(&headers) {
        return problem(StatusCode::UNAUTHORIZED, "not the producer's token");
    }
    // It books no payment and changes no holder: the feed stays where it is.
    let after: u64 = query
        .get("after")
        .and_then(|after| after.parse().ok())
        .unwrap_or(0);
    Json(json!({"events": [], "next": after})).into_response()
}

/// One sentence per way what arrived is out of order; empty when it is not.
/// The receiver refuses these on the way in; `demo --check` reads the log
/// again so that a receiver gone lenient fails the check too.
#[must_use]
pub fn judge(log: &[Entry], payers: &[&str]) -> Vec<String> {
    let mut failures = Vec::new();
    for payer in payers {
        let own: Vec<&Entry> = log.iter().filter(|entry| entry.account == *payer).collect();
        if own.first().is_none_or(|first| first.kind != "holder") {
            failures.push(format!("{payer}: its holder arrives before anything else"));
        }
        if !own.iter().any(|entry| entry.kind == "charge") {
            failures.push(format!("{payer}: a closed month's charges arrive"));
        }
        let first = |kind: &str| own.iter().position(|entry| entry.kind == kind);
        if let (Some(section), Some(charge)) = (first("section"), first("charge"))
            && charge < section
        {
            failures.push(format!("{payer}: its sections arrive before its charges"));
        }
        if first("section").is_none() {
            failures.push(format!("{payer}: a bill section arrives"));
        }
        let mut left: BTreeMap<&str, Decimal> = BTreeMap::new();
        for entry in &own {
            let amount: Decimal = entry
                .amount
                .as_deref()
                .and_then(|amount| amount.parse().ok())
                .unwrap_or_default();
            match (&entry.corrects, entry.kind) {
                (None, "charge") => {
                    left.insert(&entry.reference, amount);
                }
                (Some(original), "correction") => match left.get_mut(original.as_str()) {
                    Some(stands) if *stands + amount >= Decimal::ZERO => *stands += amount,
                    _ => failures.push(format!(
                        "{payer}: the correction {} stays inside its original",
                        entry.reference
                    )),
                },
                _ => {}
            }
        }
    }
    failures
}

/// `cargo xtask account-system`.
pub fn main(args: &[String]) -> ExitCode {
    let mut listen: SocketAddr = ([127, 0, 0, 1], 9591).into();
    let mut source = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--listen", Some(addr)) => match addr.parse() {
                Ok(addr) => listen = addr,
                Err(_) => return usage(),
            },
            ("--source", Some(prefix)) => source = Some(prefix.clone()),
            ("-h" | "--help", _) => {
                print!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            _ => return usage(),
        }
    }
    let secret = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    let (Some(signing), Some(token)) = (secret(SIGNING_SECRET), secret(PRODUCER_TOKEN)) else {
        eprintln!("xtask account-system: set {SIGNING_SECRET} and {PRODUCER_TOKEN}, the estate's");
        return ExitCode::from(64);
    };
    let run = async {
        let receiver = Receiver::new(&signing, &token, source)?;
        let listener = tokio::net::TcpListener::bind(listen).await?;
        println!("account system on http://{listen}/v1 · what arrived: GET /taken");
        axum::serve(listener, receiver.router()).await?;
        anyhow::Ok(())
    };
    let outcome = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| runtime.block_on(run));
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("xtask account-system: {error:#}");
            ExitCode::from(2)
        }
    }
}

fn usage() -> ExitCode {
    eprint!("{USAGE}");
    ExitCode::from(64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        kind: &'static str,
        reference: &str,
        amount: Option<&str>,
        corrects: Option<&str>,
    ) -> Entry {
        Entry {
            account: "PAYER-1".into(),
            kind,
            reference: reference.into(),
            amount: amount.map(str::to_owned),
            corrects: corrects.map(str::to_owned),
        }
    }

    #[test]
    fn what_arrives_out_of_order_fails_by_name() {
        let good = [
            entry("holder", "holder/PAYER-1/00", None, None),
            entry("section", "laden", None, None),
            entry("charge", "L1", Some("10.00"), None),
            entry("correction", "C1", Some("-4.00"), Some("L1")),
            entry("correction", "C2", Some("-6.00"), Some("L1")),
        ];
        assert_eq!(judge(&good, &["PAYER-1"]), Vec::<String>::new());
        assert_eq!(judge(&good, &["PAYER-2"]).len(), 3, "nothing came for it");

        let mut late_holder = good.to_vec();
        late_holder.swap(0, 1);
        assert!(judge(&late_holder, &["PAYER-1"])[0].contains("holder arrives before"));
        let mut charge_first = good.to_vec();
        charge_first.swap(1, 2);
        assert!(judge(&charge_first, &["PAYER-1"])[0].contains("sections arrive before"));
        let mut past_zero = good.to_vec();
        past_zero.push(entry("correction", "C3", Some("-0.01"), Some("L1")));
        assert!(judge(&past_zero, &["PAYER-1"])[0].contains("C3 stays inside"));
    }

    fn section(contract: &str) -> Value {
        json!({"profile":"bill-section@1","key":"laden","producer":"emob","contract":contract,
            "title":"Laden","legal_basis":["PAngV §14"],"blocks":[]})
    }

    fn line(reference: &str, gross: &str, corrects: Option<&str>) -> Value {
        let mut line = json!({"client_reference":reference,"account":"PAYER-1",
            "source_reference":"emob:agreement/a1","section":"laden",
            "gross_amount":{"currency":"EUR","value":gross,"scale":2}});
        if let Some(original) = corrects {
            line["corrects"] = json!(original);
        }
        line
    }

    #[test]
    fn an_invoice_is_booked_once_and_taken_back_whole() {
        let invoice = |number: &str, net: &str, tax: &str, gross: &str, cancels: Option<&str>| {
            let mut invoice = json!({"number":number,"digest":"sha256:00","account":"MSP",
                "items":[{"contract":"emob:partner/MSP","section":"roaming","category":"S",
                    "rate":"19","net":net,"tax":tax}],"gross":gross});
            if let Some(original) = cancels {
                invoice["cancels"] = json!(original);
            }
            invoice
        };
        let mut taken = Taken::default();
        let first = invoice("R-1", "100.00", "19.00", "119.00", None);
        let wrong = invoice("R-1", "100.00", "19.00", "120.00", None);
        assert!(taken.invoice(&wrong).unwrap_err().contains("add up to 119"));
        assert_eq!(taken.invoice(&first), Ok(true));
        assert_eq!(taken.invoice(&first), Ok(false));
        let other = invoice("R-1", "10.00", "1.90", "11.90", None);
        assert!(
            taken
                .invoice(&other)
                .unwrap_err()
                .contains("another content")
        );
        let back =
            |number, original| invoice(number, "-100.00", "-19.00", "-119.00", Some(original));
        assert!(
            taken
                .invoice(&back("R-2", "R-9"))
                .unwrap_err()
                .contains("unknown")
        );
        let part = invoice("R-2", "-10.00", "-1.90", "-11.90", Some("R-1"));
        assert!(taken.invoice(&part).unwrap_err().contains("not take back"));
        assert_eq!(taken.invoice(&back("R-2", "R-1")), Ok(true));
        assert!(taken.invoice(&back("R-3", "R-1")).is_err());
        assert!(taken.invoice(&back("R-3", "R-2")).is_err());
    }

    #[test]
    fn it_refuses_what_konto_refuses() {
        let mut taken = Taken::default();
        // A holder absent.
        assert!(
            taken
                .section(&section("emob:agreement/a1"))
                .unwrap_err()
                .contains("no holder")
        );
        taken.holders.insert(
            "PAYER-1".into(),
            BTreeSet::from(["emob:agreement/a1".to_owned()]),
        );
        // A charge before its section.
        assert!(
            taken
                .charge(&line("L1", "10.00", None))
                .unwrap_err()
                .contains("before its section")
        );
        taken.section(&section("emob:agreement/a1")).unwrap();
        taken.charge(&line("L1", "10.00", None)).unwrap();
        // `corrects` unknown, past zero, of a correction.
        assert!(
            taken
                .charge(&line("C0", "-1.00", Some("L9")))
                .unwrap_err()
                .contains("unknown line")
        );
        assert!(
            taken
                .charge(&line("C0", "-10.01", Some("L1")))
                .unwrap_err()
                .contains("past zero")
        );
        taken.charge(&line("C1", "-10.00", Some("L1"))).unwrap();
        assert!(
            taken
                .charge(&line("C2", "-0.01", Some("L1")))
                .unwrap_err()
                .contains("past zero")
        );
        assert!(
            taken
                .charge(&line("C3", "-1.00", Some("C1")))
                .unwrap_err()
                .contains("a correction")
        );
        // The same key with another body.
        assert_eq!(taken.first("k", &json!({"a":1})), Ok(true));
        assert_eq!(taken.first("k", &json!({"a":1})), Ok(false));
        assert!(taken.first("k", &json!({"a":2})).is_err());
    }
}
