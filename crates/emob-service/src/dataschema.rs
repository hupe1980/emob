//! emob's own event schemas, and a validator for each.
//!
//! Every schema a catalogue entry's `dataschema` names, and the envelope's
//! (`schemas/events/v1/`). Tests hold every payload a daemon sends to the
//! schema its envelope names. A role event's contract is not emob's: the
//! daemon that sends it bundles the contract and validates through
//! [`validator_among`].

use serde_json::Value;

/// Every own schema, as `(id, text)`.
pub const SCHEMAS: &[(&str, &str)] = &[
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/envelope.json",
        include_str!("../schemas/events/v1/envelope.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.issued.json",
        include_str!("../schemas/events/v1/de.emob.cdr.issued.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.received.json",
        include_str!("../schemas/events/v1/de.emob.cdr.received.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.invoice.issued.json",
        include_str!("../schemas/events/v1/de.emob.invoice.issued.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.card.changed.json",
        include_str!("../schemas/events/v1/de.emob.card.changed.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.changed.json",
        include_str!("../schemas/events/v1/de.emob.session.changed.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.refused.json",
        include_str!("../schemas/events/v1/de.emob.session.refused.json"),
    ),
    (
        "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.point.changed.json",
        include_str!("../schemas/events/v1/de.emob.point.changed.json"),
    ),
];

/// A validator for the own schema `dataschema` names, fragment included.
///
/// # Panics
///
/// When a bundled schema does not parse or `dataschema` names none of them:
/// both are defects of this crate, found by its own tests.
#[must_use]
pub fn validator(dataschema: &str) -> jsonschema::Validator {
    validator_among(&[], dataschema)
}

/// A validator for `dataschema` among the own schemas and `extra`, such as
/// the role contracts a daemon sends or receives, each as `(id, text)`.
///
/// # Panics
///
/// As [`validator`], for `extra` too.
#[must_use]
pub fn validator_among(extra: &[(&str, &str)], dataschema: &str) -> jsonschema::Validator {
    let mut registry = jsonschema::Registry::new();
    for (id, text) in SCHEMAS.iter().chain(extra) {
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
    fn every_catalogue_schema_is_bundled_and_no_contract_is() {
        assert!(
            SCHEMAS
                .iter()
                .all(|(id, _)| id.starts_with(emob_events::SCHEMA_BASE))
        );
        for entry in emob_events::ALL {
            let schema = entry.dataschema;
            let id = schema.split('#').next().unwrap_or_default();
            assert!(
                SCHEMAS.iter().any(|(bundled, _)| *bundled == id),
                "{} names {schema}, which is not bundled",
                entry.kind
            );
        }
    }
}
