//! Every schema an event's `dataschema` can name, and a validator for each.
//!
//! emob's own (`schemas/events/v1/`) and the Open Utility Stack role contracts
//! it emits or receives (`schemas/contracts/`, copied unchanged from the
//! umbrella's `contracts/` so the test measures against text emob did not
//! write). Tests hold every payload a daemon sends to the schema its envelope
//! names.

use serde_json::Value;

/// Every schema, as `(id, text)`.
pub const SCHEMAS: &[(&str, &str)] = &[
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/envelope.json",
        include_str!("../../../schemas/events/v1/envelope.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.issued.json",
        include_str!("../../../schemas/events/v1/de.emob.cdr.issued.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.received.json",
        include_str!("../../../schemas/events/v1/de.emob.cdr.received.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.invoice.issued.json",
        include_str!("../../../schemas/events/v1/de.emob.invoice.issued.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.card.changed.json",
        include_str!("../../../schemas/events/v1/de.emob.card.changed.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.changed.json",
        include_str!("../../../schemas/events/v1/de.emob.session.changed.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.point.changed.json",
        include_str!("../../../schemas/events/v1/de.emob.point.changed.json"),
    ),
    (
        "urn:open-utility-stack:erasure:1",
        include_str!("../../../schemas/contracts/erasure@1.schema.json"),
    ),
    (
        "urn:open-utility-stack:order:1",
        include_str!("../../../schemas/contracts/order@1.schema.json"),
    ),
    (
        "urn:open-utility-stack:product-lifecycle:1",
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

/// A validator for the schema `dataschema` names, fragment included
/// (`urn:open-utility-stack:erasure:1#/$defs/Confirmation`).
///
/// # Panics
///
/// When a bundled schema does not parse or `dataschema` names none of them:
/// both are defects of this crate, found by its own tests.
#[must_use]
pub fn validator(dataschema: &str) -> jsonschema::Validator {
    let mut registry = jsonschema::Registry::new();
    for (id, text) in SCHEMAS {
        let schema: Value = serde_json::from_str(text).expect("a bundled schema parses");
        registry = registry
            .add(*id, schema)
            .expect("a bundled schema registers");
    }
    let registry = registry.prepare().expect("the bundled schemas resolve");
    jsonschema::options()
        .should_validate_formats(true)
        .with_registry(&registry)
        .build(&serde_json::json!({ "$ref": dataschema }))
        .unwrap_or_else(|error| panic!("{dataschema}: {error}"))
}

/// Every message the `dataschema`'s schema has against `document`.
#[must_use]
pub fn errors(dataschema: &str, document: &Value) -> Vec<String> {
    validator(dataschema)
        .iter_errors(document)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_umbrellas_own_examples_pass_and_its_invalid_cases_fail() {
        let example: Value = serde_json::json!({
            "profile": "erasure@1",
            "subject": {"kind": "party", "id": "p-1", "scheme": "esales"},
            "basis": "request",
            "erased_at": "2026-11-29T09:30:00Z"
        });
        assert_eq!(
            errors(crate::events::ERASURE, &example),
            Vec::<String>::new()
        );
        let answer: Value = serde_json::json!({
            "profile": "erasure@1",
            "subject": {"kind": "party", "id": "p-1"},
            "consumer": "emob",
            "done_at": "2026-11-29T09:31:12Z",
            "outcome": "pending"
        });
        assert!(
            !errors(crate::events::ERASURE_CONFIRMATION, &answer).is_empty(),
            "pending without expected_by is refused"
        );
    }

    #[test]
    fn every_catalogue_schema_is_bundled() {
        for entry in crate::events::ALL {
            let schema = entry.dataschema();
            let id = schema.split('#').next().unwrap_or_default();
            assert!(
                SCHEMAS.iter().any(|(bundled, _)| *bundled == id),
                "{} names {schema}, which is not bundled",
                entry.kind
            );
        }
    }
}
