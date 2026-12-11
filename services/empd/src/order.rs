//! Orders another platform hands over: `POST /v1/empd/orders` takes an
//! `order@1` request from a configured sender, signed with that sender's own
//! key (Standard Webhooks, `webhook-id` = `client_reference`).
//!
//! | Item | Decided | Outcome |
//! |---|---|---|
//! | `add` | the account and the offer (`extensions["de.emob"]` `point`, `plan`) exist | `inProgress`, on the desk's enrolment queue; `completed` when an operator issues the card |
//! | `suspend` | the sender ordered the agreement and it is active | `completed`: every card of it refused until `resume` |
//! | `resume` | the sender ordered it | `completed`: what the suspension blocked authorises again |
//! | `delete` | the sender ordered it | `completed`: the agreement ends, its card is retired |
//! | `modify`, `noChange` | — | `failed`, `order.invalid` |
//!
//! A repeated `client_reference` with the same body gets the first answer and
//! records nothing; with another body it is `409`. A probe
//! (`extensions["de.emob"].probe = true`) is assessed and answered, and leaves
//! nothing behind.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::roles;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use emob_service::Actor;
use emob_service::journal::Journal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::announce::{Caused, Change};
use crate::http::{Shared, lock};
use crate::{Book, Event};

/// The largest order taken.
pub(crate) const BODY_LIMIT: usize = 64 * 1024;
/// The most items one order holds.
const MAX_ITEMS: usize = 16;
/// The most orders one sender may have waiting for a card.
const MAX_OPEN: usize = 1000;
/// How far a webhook's timestamp may be from this clock.
const TOLERANCE: time::Duration = time::Duration::minutes(5);

/// One order item, as decided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    /// The item id from the hand-over.
    pub id: String,
    /// What it asks.
    pub action: String,
    /// The agreement it created or changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agreement: Option<String>,
    /// For `add`: the account, the point and the plan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offer: Option<Offer>,
    /// `inProgress`, `completed` or `failed`.
    pub state: String,
    /// The profile's reason code, for `failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// What an `add` asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// The bill-to account.
    pub account: String,
    /// The charge point the provider plan is offered at.
    pub point: String,
    /// The plan.
    pub plan: String,
}

impl Item {
    /// The item as `order@1` writes it.
    pub(crate) fn document(&self) -> Value {
        let mut item = json!({ "id": self.id, "action": self.action, "state": self.state });
        if let Some(agreement) = &self.agreement {
            item["product"] = json!({ "id": agreement });
        }
        if let Some(code) = &self.reason {
            item["reason"] = json!({ "code": code });
        }
        item
    }

    fn finished(&self) -> bool {
        self.state == "completed" || self.state == "failed"
    }
}

/// One order, by its sender and `client_reference`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    /// The configured sender it came from.
    pub sender: String,
    /// The hand-over's reference.
    pub client_reference: String,
    /// emob's own id for it.
    pub id: String,
    /// The SHA-256 of the request body: a repeat must match it.
    pub digest: String,
    /// The chain it belongs to.
    pub correlation: String,
    /// Its items.
    pub items: Vec<Item>,
    /// How often its state changed: part of each outcome event's id.
    pub revision: u32,
}

impl Order {
    /// The order's state by `order@1`'s rules: finished only when every
    /// item is.
    pub(crate) fn state(&self) -> &'static str {
        if !self.items.iter().all(Item::finished) {
            return "inProgress";
        }
        let failed = self.items.iter().filter(|i| i.state == "failed").count();
        match failed {
            0 => "completed",
            n if n == self.items.len() => "failed",
            _ => "partial",
        }
    }

    /// The reason a finished order needs.
    pub(crate) fn reason(&self) -> Option<&str> {
        matches!(self.state(), "failed" | "partial")
            .then(|| self.items.iter().find_map(|i| i.reason.as_deref()))
            .flatten()
    }
}

/// The order item an enrolment fulfils.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    /// The sender.
    pub sender: String,
    /// Its order.
    pub client_reference: String,
    /// The `add` item.
    pub item: String,
}

/// A suspension an account system ordered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Suspension {
    /// The sender that ordered it.
    pub sender: String,
    /// Its order.
    pub client_reference: String,
    /// The suspend item's `id` in that order: what a resume's `lifts` names.
    pub item: String,
    /// Who decided it at the sender, as the sender says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// When, as the sender says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_on: Option<String>,
    /// The digest of the evidence the sender holds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

/// Every order and what it decided.
#[derive(Debug, Default, Clone)]
pub(crate) struct Orders {
    by_key: BTreeMap<(String, String), Order>,
    /// Agreement → the sender whose order created it.
    owners: BTreeMap<String, String>,
    suspended: BTreeMap<String, Suspension>,
    first_used: BTreeSet<String>,
}

impl Orders {
    pub(crate) fn record(
        &mut self,
        order: Order,
        suspend: &[(String, Suspension)],
        resume: &[String],
    ) {
        for (agreement, suspension) in suspend {
            self.suspended.insert(agreement.clone(), suspension.clone());
        }
        for agreement in resume {
            self.suspended.remove(agreement);
        }
        self.by_key.insert(
            (order.sender.clone(), order.client_reference.clone()),
            order,
        );
    }

    pub(crate) fn fulfil(&mut self, sender: &str, reference: &str, item: &str, agreement: &str) {
        if let Some(order) = self
            .by_key
            .get_mut(&(sender.to_owned(), reference.to_owned()))
        {
            for it in &mut order.items {
                if it.id == item {
                    "completed".clone_into(&mut it.state);
                    it.agreement = Some(agreement.to_owned());
                }
            }
            order.revision += 1;
        }
        self.owners.insert(agreement.to_owned(), sender.to_owned());
    }

    pub(crate) fn find(&self, sender: &str, reference: &str) -> Option<&Order> {
        self.by_key.get(&(sender.to_owned(), reference.to_owned()))
    }

    /// Whether an agreement's cards are suspended.
    pub(crate) fn is_suspended(&self, agreement: &str) -> bool {
        self.suspended.contains_key(agreement)
    }

    pub(crate) fn mark_first_use(&mut self, agreement: &str) -> bool {
        self.first_used.insert(agreement.to_owned())
    }

    pub(crate) fn has_first_use(&self, agreement: &str) -> bool {
        self.first_used.contains(agreement)
    }

    /// The `add` items waiting for a card, oldest first.
    pub(crate) fn open(&self) -> impl Iterator<Item = (&Order, &Item)> {
        self.by_key.values().flat_map(|order| {
            order
                .items
                .iter()
                .filter(|i| i.action == "add" && i.state == "inProgress")
                .map(move |item| (order, item))
        })
    }

    fn waiting(&self, sender: &str) -> usize {
        self.open().filter(|(o, _)| o.sender == sender).count()
    }
}

fn refuse(status: StatusCode, reason: impl Into<String>) -> Response {
    (status, Json(json!({ "reason": reason.into() }))).into_response()
}

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| roles::validator(roles::ORDER_REQUEST))
}

/// `POST /v1/empd/orders`.
pub(crate) async fn intake<J: Journal>(
    State(shared): State<Shared<J>>,
    request: axum::extract::Request,
) -> Response {
    let Ok((headers, body)) = emob_service::serve::read_bounded(request, BODY_LIMIT).await else {
        return refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("an order is at most {BODY_LIMIT} bytes"),
        );
    };
    let now = (shared.clock)();
    let Some(sender) = shared.senders.iter().find(|sender| {
        emob_service::webhook::receive(
            &headers,
            &body,
            std::slice::from_ref(&sender.secret),
            now,
            TOLERANCE,
        )
        .is_ok()
    }) else {
        return refuse(
            StatusCode::UNAUTHORIZED,
            "no configured sender's key verifies this body",
        );
    };
    if !sender.dataschemas.iter().any(|s| s == roles::ORDER_REQUEST) {
        return refuse(
            StatusCode::FORBIDDEN,
            format!("{} may not send order@1 requests", sender.name),
        );
    }
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return refuse(StatusCode::UNPROCESSABLE_ENTITY, "not JSON");
    };
    let errors: Vec<String> = validator()
        .iter_errors(&request)
        .take(3)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    if !errors.is_empty() {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("not an order@1 request: {}", errors.join("; ")),
        );
    }
    let items = request["items"].as_array().map_or(0, Vec::len);
    if items > MAX_ITEMS {
        return refuse(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!("an order holds at most {MAX_ITEMS} items"),
        );
    }
    let digest = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&body));
    let decided = decide(&shared, &sender.name, &request, digest, now);
    match decided {
        Ok((status, answer)) => {
            shared.owed.notify_one();
            (status, Json(answer)).into_response()
        }
        Err(response) => *response,
    }
}

fn ext<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.get("extensions")?.get("de.emob")?.get(key)
}

/// The suspension a resume item names it ends: its order's `client_reference`
/// and the suspend item's `id`.
fn lifts(item: &Value) -> Option<(&str, &str)> {
    let lifts = item.get("lifts")?;
    Some((
        lifts["client_reference"].as_str().unwrap_or_default(),
        lifts["item"].as_str().unwrap_or_default(),
    ))
}

fn decide<J: Journal>(
    shared: &Shared<J>,
    sender: &str,
    request: &Value,
    digest: String,
    now: OffsetDateTime,
) -> Result<(StatusCode, Value), Box<Response>> {
    let reference = request["client_reference"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let probe = ext(request, "probe").and_then(Value::as_bool) == Some(true);
    let mut book = lock(&shared.book);
    if let Some(found) = book.state().orders.find(sender, &reference) {
        return if found.digest == digest {
            Ok((StatusCode::OK, answer(found)))
        } else {
            Err(Box::new(refuse(
                StatusCode::CONFLICT,
                "this client_reference was already used for another order",
            )))
        };
    }
    if book.state().orders.waiting(sender) >= MAX_OPEN {
        return Err(Box::new(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            format!("{sender} has {MAX_OPEN} orders waiting for a card"),
        )));
    }
    let account = request["account"].as_str();
    let mut items = Vec::new();
    for raw in request["items"].as_array().into_iter().flatten() {
        let id = raw["id"].as_str().unwrap_or_default().to_owned();
        let action = raw["action"].as_str().unwrap_or_default().to_owned();
        let agreement = raw["product"]["id"].as_str().map(str::to_owned);
        let (state, reason, offer) = match action.as_str() {
            "add" => match add(shared, account, raw) {
                Ok(offer) => ("inProgress", None, Some(offer)),
                Err(code) => ("failed", Some(code), None),
            },
            "suspend" | "resume" | "delete" => {
                match book.change_allowed(sender, agreement.as_deref(), &action, lifts(raw)) {
                    Ok(()) => ("completed", None, None),
                    Err(code) => ("failed", Some(code), None),
                }
            }
            _ => ("failed", Some("order.invalid"), None),
        };
        items.push(Item {
            id,
            action,
            agreement,
            offer,
            state: state.to_owned(),
            reason: reason.map(str::to_owned),
        });
    }
    let mut id = [0_u8; 8];
    aws_lc_rs::rand::fill(&mut id)
        .map_err(|_| Box::new(refuse(StatusCode::SERVICE_UNAVAILABLE, "no randomness")))?;
    let order = Order {
        sender: sender.to_owned(),
        client_reference: reference,
        id: format!("O-{}", hex::encode(id)),
        digest,
        correlation: request["client_reference"]
            .as_str()
            .unwrap_or_default()
            .to_owned(),
        items,
        revision: 0,
    };
    if probe {
        return Ok((StatusCode::OK, answer(&order)));
    }
    let suspension = Suspension {
        sender: sender.to_owned(),
        client_reference: order.client_reference.clone(),
        item: String::new(),
        reviewer: None,
        decided_on: None,
        evidence: None,
    };
    // Each suspend item carries its own review: one order may suspend several
    // agreements, each decided on its own evidence.
    let suspensions: std::collections::BTreeMap<String, Suspension> = request["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|raw| {
            let s = raw.get("suspension")?;
            Some((
                raw["id"].as_str()?.to_owned(),
                Suspension {
                    reviewer: s["reviewer"].as_str().map(str::to_owned),
                    decided_on: s["decided_on"].as_str().map(str::to_owned),
                    evidence: s["evidence_digest"].as_str().map(str::to_owned),
                    ..suspension.clone()
                },
            ))
        })
        .collect();
    book.receive_order(order, &suspension, &suspensions, now)
        .map_err(|status| Box::new(refuse(status, "the provider cannot record an order now")))
        .map(|order| (StatusCode::ACCEPTED, answer(&order)))
}

/// Check an `add` item against the estate's accounts and the plans on offer.
fn add<J: Journal>(
    shared: &Shared<J>,
    account: Option<&str>,
    raw: &Value,
) -> Result<Offer, &'static str> {
    let account = account.ok_or("order.invalid")?;
    shared
        .catalog
        .account(account)
        .map_err(|_| "order.invalid")?;
    let point = ext(raw, "point")
        .and_then(Value::as_str)
        .ok_or("order.invalid")?;
    let plan = ext(raw, "plan")
        .and_then(Value::as_str)
        .ok_or("order.invalid")?;
    shared
        .catalog
        .options()
        .iter()
        .find(|s| s.point.to_string() == point && s.plan == plan)
        .ok_or("order.invalid")?;
    Ok(Offer {
        account: account.to_owned(),
        point: point.to_owned(),
        plan: plan.to_owned(),
    })
}

fn answer(order: &Order) -> Value {
    json!({
        "profile": "order@1",
        "client_reference": order.client_reference,
        "order": { "id": order.id },
        "state": if order.items.iter().all(|i| i.state == "failed") { "failed" } else { "acknowledged" },
        "items": order.items.iter().map(Item::document).collect::<Vec<_>>(),
    })
}

/// `GET /v1/empd/orders`: the `add` items waiting for a card (operators).
pub(crate) async fn open<J: Journal>(State(shared): State<Shared<J>>) -> Json<Value> {
    let book = lock(&shared.book);
    let open: Vec<Value> = book
        .state()
        .orders
        .open()
        .map(|(order, item)| {
            json!({
                "sender": order.sender,
                "client_reference": order.client_reference,
                "item": item.id,
                "offer": item.offer,
            })
        })
        .collect();
    Json(json!({ "orders": open }))
}

impl<J: Journal> Book<J> {
    /// Whether `sender` may change `agreement` with `action`; the profile's
    /// reason code when not.
    fn change_allowed(
        &self,
        sender: &str,
        agreement: Option<&str>,
        action: &str,
        lifts: Option<(&str, &str)>,
    ) -> Result<(), &'static str> {
        let unknown = if action == "suspend" {
            "suspension.unknown-product"
        } else {
            "order.refused"
        };
        let agreement = agreement.ok_or(unknown)?;
        let state = self.state();
        if state.orders.owners.get(agreement).map(String::as_str) != Some(sender) {
            return Err(unknown);
        }
        let Some(found) = state.agreements.receipt(agreement) else {
            return Err(unknown);
        };
        let ended = state.changes.active(found).is_err();
        if ended && action != "resume" {
            return Err(if action == "suspend" {
                "suspension.not-active"
            } else {
                "order.refused"
            });
        }
        // A resume that names the suspension it ends lifts that one and no
        // other (order@1): a stale or foreign reference changes nothing.
        if let Some((client_reference, item)) = lifts {
            let named = state.orders.suspended.get(agreement).is_some_and(|held| {
                held.sender == sender
                    && held.client_reference == client_reference
                    && held.item == item
            });
            if !named {
                return Err("order.refused");
            }
        }
        Ok(())
    }

    /// Record an order and every immediate effect of it in one fact.
    pub(crate) fn receive_order(
        &mut self,
        mut order: Order,
        suspension: &Suspension,
        suspensions: &std::collections::BTreeMap<String, Suspension>,
        now: OffsetDateTime,
    ) -> Result<Order, StatusCode> {
        let by = Actor::subscriber(&order.sender).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let key = self.state().key.clone();
        let announcer = self.announcer.clone();
        let announcer = announcer.as_deref();
        let caused = Caused {
            client_reference: &order.client_reference,
            correlation: &order.correlation,
        };
        let mut suspend = Vec::new();
        let mut resume = Vec::new();
        let mut ended = Vec::new();
        let mut owed = Vec::new();
        for item in order.items.iter().filter(|i| i.state == "completed") {
            let Some(agreement) = item.agreement.as_deref() else {
                continue;
            };
            let Some(found) = self.state().agreements.receipt(agreement).cloned() else {
                continue;
            };
            let card = found.card.clone();
            let (state, previous, card_state) = match item.action.as_str() {
                "suspend" => {
                    let review = suspensions.get(&item.id).unwrap_or(suspension);
                    suspend.push((
                        agreement.to_owned(),
                        Suspension {
                            item: item.id.clone(),
                            ..review.clone()
                        },
                    ));
                    ("suspended", Some("active"), "blocked")
                }
                "resume" => {
                    resume.push(agreement.to_owned());
                    ("active", Some("suspended"), "unblocked")
                }
                _ => {
                    let previous = self
                        .state()
                        .changes
                        .active(&found)
                        .map_err(|_| StatusCode::CONFLICT)?
                        .clone();
                    ended.push((
                        crate::AgreementChange {
                            operation: format!("{}-{}", order.id, item.id),
                            agreement: agreement.to_owned(),
                            action: crate::lifecycle::ChangeKind::End,
                            account: found.account.clone(),
                            previous_card: card.clone(),
                            current_card: None,
                            actor: by.clone(),
                            at: now,
                        },
                        previous,
                    ));
                    ("terminated", Some("active"), "ended")
                }
            };
            if let Some(announcer) = announcer {
                owed.extend(announcer.agreement(
                    &key,
                    &Change {
                        agreement,
                        account: &found.account,
                        card: &card,
                        state,
                        previous,
                        card_state,
                        reason: None,
                        by: &by,
                        at: now,
                    },
                    Some(caused),
                ));
            }
        }
        order.revision = 1;
        if let Some(announcer) = announcer {
            owed.extend(announcer.order(&key, &order, now));
        }
        self.record_fact(
            &by,
            Event::OrderReceived {
                order: Box::new(order.clone()),
                suspend,
                resume,
                ended,
                owed,
            },
        )
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(order)
    }
}
