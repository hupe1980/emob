//! The role events `empd` sends and the role contracts it receives.
//!
//! Four facts `empd` states follow a contract of the Open Utility Stack rather
//! than an emob schema. Their types are emob's (`de.emob.*`); their
//! `dataschema` is the contract's URN. They are declared here, by their
//! sender, and not in the published catalogue ([`emob_events::ALL`]), which
//! holds only types whose schema emob publishes. The contracts are bundled from
//! `schemas/contracts/`, vendored unchanged from the umbrella, so the tests
//! measure against text emob did not write.
//!
//! `[[senders]]` is checked here too: only `empd` receives role contracts.

use emob_events::{Classification, EventType};
use emob_service::estate::{Env, EstateError, Sender, Subscription};

/// The URN of the `erasure@1` role contract.
pub const ERASURE: &str = "urn:open-utility-stack:erasure:1";

/// The URN of an `erasure@1` answer.
pub const ERASURE_CONFIRMATION: &str = "urn:open-utility-stack:erasure:1:confirmation";

/// The URN of the `order@1` role contract: an order's outcome.
pub const ORDER: &str = "urn:open-utility-stack:order:1";

/// The URN of an `order@1` request: the command another platform hands over.
pub const ORDER_REQUEST: &str = "urn:open-utility-stack:order:1:request";

/// The URN of the `product-lifecycle@1` role contract.
pub const PRODUCT_LIFECYCLE: &str = "urn:open-utility-stack:product-lifecycle:1";

/// Portal customers.
pub mod customer {
    use super::{Classification, ERASURE, EventType};

    /// A privacy operator confirmed a customer's erasure; `data` is `erasure@1`.
    pub static ERASED: EventType = EventType::role(
        "de.emob.customer.erased",
        ERASURE,
        Classification::PERSONAL,
        "empd",
    );
}

/// Erasures other platforms asked for.
pub mod erasure {
    use super::{Classification, ERASURE_CONFIRMATION, EventType};

    /// `empd` answered another platform's `erasure@1`; `data` is its confirmation.
    pub static ANSWERED: EventType = EventType::role(
        "de.emob.erasure.answered",
        ERASURE_CONFIRMATION,
        Classification::PERSONAL,
        "empd",
    );
}

/// Orders other platforms hand over (`order@1`).
pub mod order {
    use super::{Classification, EventType, ORDER};

    /// An order changed state; `data` is `order@1`.
    pub static CHANGED: EventType = EventType::role(
        "de.emob.order.changed",
        ORDER,
        Classification::PERSONAL,
        "empd",
    );
}

/// Charging agreements (`product-lifecycle@1`).
pub mod agreement {
    use super::{Classification, EventType, PRODUCT_LIFECYCLE};

    /// An agreement changed state; `data` is `product-lifecycle@1`.
    pub static CHANGED: EventType = EventType::role(
        "de.emob.agreement.changed",
        PRODUCT_LIFECYCLE,
        Classification::PERSONAL,
        "empd",
    );
}

/// Every role event `empd` sends.
pub static ALL: &[&EventType] = &[
    &customer::ERASED,
    &erasure::ANSWERED,
    &order::CHANGED,
    &agreement::CHANGED,
];

/// Every type the estate sends: the catalogue and these role events.
#[must_use]
pub fn every() -> Vec<&'static EventType> {
    emob_events::ALL.iter().chain(ALL).copied().collect()
}

/// The role contracts, as `(id, text)`, for [`emob_service::dataschema::validator_among`].
pub const CONTRACTS: &[(&str, &str)] = &[
    (
        ERASURE,
        include_str!("../../../schemas/contracts/erasure@1.schema.json"),
    ),
    (
        ORDER,
        include_str!("../../../schemas/contracts/order@1.schema.json"),
    ),
    (
        PRODUCT_LIFECYCLE,
        include_str!("../../../schemas/contracts/product-lifecycle@1.schema.json"),
    ),
    (
        "urn:open-utility-stack:common:time:1",
        include_str!("../../../schemas/contracts/common-time.schema.json"),
    ),
    (
        "urn:open-utility-stack:common:reference:1",
        include_str!("../../../schemas/contracts/common-reference.schema.json"),
    ),
];

/// A validator for `dataschema`, a role contract or one of emob's own
/// schemas, by its `$id` (`…erasure:1:confirmation` names a definition with
/// its own `$id` inside its profile, D-025).
///
/// # Panics
///
/// When `dataschema` names no bundled schema: a defect, found by the tests.
#[must_use]
pub fn validator(dataschema: &str) -> jsonschema::Validator {
    emob_service::dataschema::validator_among(CONTRACTS, dataschema)
}

/// Every message `dataschema`'s schema has against `document`.
#[must_use]
pub fn errors(dataschema: &str, document: &serde_json::Value) -> Vec<String> {
    validator(dataschema)
        .iter_errors(document)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect()
}

/// A sender, checked and with its own secret.
#[derive(Debug, Clone)]
pub struct Sending {
    /// Its name.
    pub name: String,
    /// What it signs with.
    pub secret: emob_service::webhook::Secret,
    /// What it may send.
    pub dataschemas: Vec<String>,
}

/// The `dataschema` URIs a sender may send.
pub const RECEIVED: &[&str] = &[ERASURE, ORDER_REQUEST];

/// Check every sender against the subscribers and resolve its secret.
///
/// # Errors
///
/// [`EstateError::Invalid`] for a name outside the actor alphabet or used
/// twice, a `dataschema` emob does not receive, a secret shared with a
/// subscriber or another sender, and a sender of `erasure@1` without a
/// subscriber of its name taking `de.emob.erasure.answered` — its answers
/// would have nowhere to go; [`EstateError::Unset`] for a missing secret.
pub fn senders(
    senders: &[Sender],
    subscriptions: &[Subscription],
    env: &Env,
) -> Result<Vec<Sending>, EstateError> {
    let mut out: Vec<Sending> = Vec::with_capacity(senders.len());
    for (index, sender) in senders.iter().enumerate() {
        let invalid = |field: &str, reason: String| EstateError::Invalid {
            key: format!("senders[{index}].{field}"),
            reason,
        };
        emob_events::Actor::subscriber(&sender.name)
            .map_err(|error| invalid("name", error.to_string()))?;
        if out.iter().any(|seen| seen.name == sender.name) {
            return Err(invalid("name", format!("{} is named twice", sender.name)));
        }
        if sender.dataschemas.is_empty() {
            return Err(invalid("dataschemas", "names no schema".to_owned()));
        }
        for schema in &sender.dataschemas {
            if !RECEIVED.contains(&schema.as_str()) {
                return Err(invalid(
                    "dataschemas",
                    format!(
                        "{schema} is not one emob receives ({})",
                        RECEIVED.join(", ")
                    ),
                ));
            }
        }
        let outcome = order::CHANGED.kind;
        if sender.dataschemas.iter().any(|s| s == ORDER_REQUEST)
            && !subscriptions
                .iter()
                .any(|s| s.name == sender.name && s.takes(outcome))
        {
            return Err(invalid(
                "name",
                format!(
                    "{} sends order@1 requests, so a [[subscribers]] entry named {} must take {outcome} for their outcomes",
                    sender.name, sender.name
                ),
            ));
        }
        let answered = erasure::ANSWERED.kind;
        if sender.dataschemas.iter().any(|s| s == ERASURE)
            && !subscriptions
                .iter()
                .any(|s| s.name == sender.name && s.takes(answered))
        {
            return Err(invalid(
                "name",
                format!(
                    "{} sends erasure@1, so a [[subscribers]] entry named {} must take {answered} for its answers",
                    sender.name, sender.name
                ),
            ));
        }
        let key = format!("senders[{index}].secret_env");
        let secret = sender.secret_env.resolve_in(&key, env)?;
        let secret = emob_service::webhook::Secret::standard(secret.expose()).map_err(|error| {
            EstateError::Invalid {
                key: key.clone(),
                reason: format!("{} holds {error}", sender.secret_env.variable()),
            }
        })?;
        if out.iter().any(|prior| prior.secret == secret)
            || subscriptions.iter().any(|s| s.secret == secret)
        {
            return Err(invalid(
                "secret_env",
                "each sender needs its own key, shared with no subscriber".to_owned(),
            ));
        }
        out.push(Sending {
            name: sender.name.clone(),
            secret,
            dataschemas: sender.dataschemas.clone(),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_service::estate::{EnvRef, Subscriber};

    const SENDER_KEY: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
    const SUBSCRIBER_KEY: &str = "whsec_C2FVsBQIhrscChlQIMV+b5sSYspob7oD";

    fn env() -> Env {
        std::sync::Arc::new(|name| match name {
            "SENDER" => Some(SENDER_KEY.to_owned()),
            "SUBSCRIBER" | "SHARED" => Some(SUBSCRIBER_KEY.to_owned()),
            _ => None,
        })
    }

    fn subscribed(types: &[&str]) -> Vec<Subscription> {
        emob_service::estate::subscriptions(
            &[Subscriber {
                name: "esales".into(),
                url: "https://esales.example/in".into(),
                secret_env: EnvRef::new("SUBSCRIBER"),
                types: types.iter().map(|t| (*t).to_owned()).collect(),
            }],
            &env(),
        )
        .unwrap()
    }

    fn sender(secret: &str, dataschemas: &[&str]) -> Sender {
        Sender {
            name: "esales".into(),
            secret_env: EnvRef::new(secret),
            dataschemas: dataschemas.iter().map(|d| (*d).to_owned()).collect(),
        }
    }

    #[test]
    fn sr_407_the_role_events_keep_their_wire_attributes() {
        for (entry, schema) in [
            (&customer::ERASED, ERASURE),
            (&erasure::ANSWERED, ERASURE_CONFIRMATION),
            (&order::CHANGED, ORDER),
            (&agreement::CHANGED, PRODUCT_LIFECYCLE),
        ] {
            assert_eq!(entry.dataschema, schema);
            assert_eq!(entry.classification, Classification::PERSONAL);
            assert_eq!(entry.emitter, "empd");
            assert!(emob_events::segments_are_well_formed(entry.kind));
            assert!(emob_events::find(entry.kind).is_none(), "{}", entry.kind);
        }
        assert_eq!(every().len(), emob_events::ALL.len() + ALL.len());
    }

    #[test]
    fn every_type_validates_against_a_bundled_schema() {
        for entry in every() {
            let _ = validator(entry.dataschema);
        }
        let _ = validator(ORDER_REQUEST);
    }

    #[test]
    fn the_umbrellas_own_examples_pass_and_its_invalid_cases_fail() {
        let example = serde_json::json!({
            "profile": "erasure@1",
            "subject": {"kind": "party", "id": "p-1", "scheme": "esales"},
            "basis": "request",
            "erased_at": "2026-11-29T09:30:00Z"
        });
        assert_eq!(errors(ERASURE, &example), Vec::<String>::new());
        let answer = serde_json::json!({
            "profile": "erasure@1",
            "subject": {"kind": "party", "id": "p-1"},
            "consumer": "emob",
            "done_at": "2026-11-29T09:31:12Z",
            "outcome": "pending"
        });
        assert!(
            !errors(ERASURE_CONFIRMATION, &answer).is_empty(),
            "pending without expected_by is refused"
        );
    }

    #[test]
    fn sr_408_a_role_pattern_is_checked_where_every_type_is_known() {
        let ok = subscribed(&["de.emob.customer.erased", "de.emob.cdr.*"]);
        assert!(emob_service::estate::check_types(&ok, &every()).is_ok());
        for typo in ["de.emob.customer.erasd", "de.emob.custmer.erased"] {
            // The shell cannot know; empd can.
            let list = subscribed(&[typo]);
            let refused = emob_service::estate::check_types(&list, &every())
                .unwrap_err()
                .to_string();
            assert!(refused.contains("subscribers[0].types"), "{refused}");
            assert!(refused.contains(typo), "{refused}");
        }
    }

    #[test]
    fn sr_409_a_sender_is_refused_unless_empd_receives_its_schema_and_can_answer() {
        let answering = subscribed(&[erasure::ANSWERED.kind, order::CHANGED.kind]);
        let fine = senders(&[sender("SENDER", RECEIVED)], &answering, &env()).unwrap();
        assert_eq!(fine[0].dataschemas, RECEIVED);

        let refused =
            |s: Sender, list: &[Subscription]| senders(&[s], list, &env()).unwrap_err().to_string();
        let own = emob_events::cdr::ISSUED.dataschema;
        assert!(refused(sender("SENDER", &[own]), &answering).contains("not one emob receives"));
        assert!(refused(sender("SENDER", &[]), &answering).contains("names no schema"));
        assert!(
            refused(sender("SHARED", &[ERASURE]), &answering).contains("own key"),
            "a sender holding a subscriber's secret"
        );
        let silent = subscribed(&[emob_events::card::CHANGED.kind]);
        assert!(refused(sender("SENDER", &[ERASURE]), &silent).contains(erasure::ANSWERED.kind));
        assert!(refused(sender("SENDER", &[ORDER_REQUEST]), &silent).contains(order::CHANGED.kind));
        assert!(refused(sender("UNSET", &[ERASURE]), &answering).contains("UNSET"));
    }
}
