//! What a decision about an agreement, a card or an order tells the systems
//! that follow it: `product-lifecycle@1`, `de.emob.card.changed` and
//! `order@1`, built in the step that decides, owed through the outbox.
//!
//! Nothing here decides. Each function turns a fact into the events it owes,
//! addressed to the subscribers that take their type — an order's outcome to
//! the sender's own subscription only, as an erasure's answer is.

use crate::roles;
use emob_events as events;
use emob_events::envelope::Cause;
use emob_service::Actor;
use emob_service::cloudevent::Emitter;
use emob_service::vault::DataKey;
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::outbox::Owed;

/// Where agreement, card and order events go.
#[derive(Debug, Clone)]
pub(crate) struct Announcer {
    pub(crate) emitter: Emitter,
    /// Subscribers taking `de.emob.agreement.changed`.
    pub(crate) agreements: Vec<String>,
    /// Subscribers taking `de.emob.card.changed`.
    pub(crate) cards: Vec<String>,
    /// Subscribers taking `de.emob.order.changed`: each sender's own.
    pub(crate) orders: Vec<String>,
}

/// The order that caused a change, for `client_reference` and the chain.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Caused<'a> {
    pub(crate) client_reference: &'a str,
    pub(crate) correlation: &'a str,
}

/// One state change of an agreement.
pub(crate) struct Change<'a> {
    pub(crate) agreement: &'a str,
    pub(crate) account: &'a str,
    pub(crate) card: &'a str,
    pub(crate) state: &'static str,
    pub(crate) previous: Option<&'static str>,
    pub(crate) card_state: &'static str,
    pub(crate) reason: Option<&'static str>,
    pub(crate) by: &'a Actor,
    pub(crate) at: OffsetDateTime,
}

fn zoned(at: OffsetDateTime) -> Value {
    json!({ "date": at.date().to_string(), "zone": "Europe/Berlin" })
}

fn instant(at: OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// One event to owe: what it is, about whom, and to whom.
struct Out<'a> {
    about: &'a str,
    entry: &'static events::EventType,
    id: String,
    subject: String,
    cause: &'a Cause<'a>,
    at: OffsetDateTime,
    data: Value,
    to: &'a [String],
}

impl Announcer {
    fn owe(&self, key: &DataKey, out: Out<'_>) -> Vec<Owed> {
        let Ok(event) = self.emitter.event(
            out.id,
            out.entry,
            out.subject.clone(),
            out.cause,
            out.at,
            out.data,
        ) else {
            return Vec::new();
        };
        let Ok(body) = serde_json::to_string(&event.about(out.subject)) else {
            return Vec::new();
        };
        let id = event_id(&body);
        out.to
            .iter()
            .map(|to| Owed::seal(key, out.about, id.clone(), to.clone(), &body))
            .collect()
    }

    /// `product-lifecycle@1` and `de.emob.card.changed` for one change.
    pub(crate) fn agreement(
        &self,
        key: &DataKey,
        change: &Change<'_>,
        order: Option<Caused<'_>>,
    ) -> Vec<Owed> {
        let about = format!("agreement/{}/{}", change.agreement, instant(change.at));
        let cause = match order {
            Some(order) => Cause::by(change.by).correlated(Some(order.correlation)),
            None => Cause::by(change.by),
        };
        let mut lifecycle = json!({
            "profile": "product-lifecycle@1",
            "product": { "id": change.agreement, "account": change.account },
            "contract": format!("emob:agreement/{}", change.agreement),
            "state": change.state,
            "effective": zoned(change.at),
            "sector": "charging",
            "extensions": { "de.emob": { "card": change.card } },
        });
        if let Some(previous) = change.previous {
            lifecycle["previous_state"] = json!(previous);
        }
        if let Some(reason) = change.reason {
            lifecycle["reason"] = json!({ "code": reason });
        }
        let mut card = json!({
            "card": change.card,
            "agreement": change.agreement,
            "state": change.card_state,
            "at": instant(change.at),
        });
        if let Some(order) = order {
            lifecycle["client_reference"] = json!(order.client_reference);
            card["client_reference"] = json!(order.client_reference);
        }
        let stamp = instant(change.at);
        let mut owed = self.owe(
            key,
            Out {
                about: &about,
                entry: &roles::agreement::CHANGED,
                id: format!("agreement/{}/{}/{stamp}", change.agreement, change.state),
                subject: format!("agreement/{}", change.agreement),
                cause: &cause,
                at: change.at,
                data: lifecycle,
                to: &self.agreements,
            },
        );
        owed.extend(self.owe(
            key,
            Out {
                about: &about,
                entry: &events::card::CHANGED,
                id: format!("card/{}/{}/{stamp}", change.agreement, change.card_state),
                subject: format!("agreement/{}", change.agreement),
                cause: &cause,
                at: change.at,
                data: card,
                to: &self.cards,
            },
        ));
        owed
    }

    /// `de.emob.card.changed` alone: a card replaced on a running agreement.
    pub(crate) fn card(
        &self,
        key: &DataKey,
        agreement: &str,
        card: &str,
        state: &'static str,
        by: &Actor,
        at: OffsetDateTime,
    ) -> Vec<Owed> {
        let data =
            json!({ "card": card, "agreement": agreement, "state": state, "at": instant(at) });
        self.owe(
            key,
            Out {
                about: &format!("agreement/{agreement}/{}", instant(at)),
                entry: &events::card::CHANGED,
                id: format!("card/{agreement}/{card}/{state}/{}", instant(at)),
                subject: format!("agreement/{agreement}"),
                cause: &Cause::by(by),
                at,
                data,
                to: &self.cards,
            },
        )
    }

    /// `de.emob.card.changed` alone: a card's first use.
    pub(crate) fn first_use(
        &self,
        key: &DataKey,
        agreement: &str,
        card: &str,
        at: OffsetDateTime,
    ) -> Vec<Owed> {
        let data = json!({
            "card": card, "agreement": agreement, "state": "first-used", "at": instant(at),
        });
        self.owe(
            key,
            Out {
                about: &format!("agreement/{agreement}/first-use"),
                entry: &events::card::CHANGED,
                id: format!("card/{agreement}/first-used"),
                subject: format!("agreement/{agreement}"),
                cause: &Cause::by(&Actor::Timer),
                at,
                data,
                to: &self.cards,
            },
        )
    }

    /// `order@1` for one order's state, to its sender's own subscription.
    pub(crate) fn order(
        &self,
        key: &DataKey,
        order: &crate::order::Order,
        at: OffsetDateTime,
    ) -> Vec<Owed> {
        let to: Vec<String> = self
            .orders
            .iter()
            .filter(|name| **name == order.sender)
            .cloned()
            .collect();
        let state = order.state();
        let items: Vec<Value> = order
            .items
            .iter()
            .map(crate::order::Item::document)
            .collect();
        let mut data = json!({
            "profile": "order@1",
            "client_reference": order.client_reference,
            "order": { "id": order.id },
            "state": state,
            "items": items,
            "at": instant(at),
        });
        if let Some(code) = order.reason() {
            data["reason"] = json!({ "code": code });
        }
        let by = Actor::subscriber(&order.sender).unwrap_or(Actor::Timer);
        self.owe(
            key,
            Out {
                about: &format!("order/{}/{}", order.sender, order.client_reference),
                entry: &roles::order::CHANGED,
                id: format!("order/{}/{state}/{}", order.id, order.revision),
                subject: order.client_reference.clone(),
                cause: &Cause::by(&by).correlated(Some(&order.correlation)),
                at,
                data,
                to: &to,
            },
        )
    }
}

/// The id of an encoded event.
fn event_id(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| v["id"].as_str().map(str::to_owned))
        .unwrap_or_default()
}
