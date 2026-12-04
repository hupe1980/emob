//! The catalogue of every `CloudEvents` `type` emob emits — and only those.
//!
//! One [`EventType`] per type: its name, the schema its `data` follows and
//! the classification it carries. An envelope is built only from an entry
//! ([`crate::cloudevent::Emitter::event`] takes `&'static EventType`), so a type
//! that is not here cannot leave a daemon. The test
//! `every_type_is_emitted_by_the_daemon_it_names` holds each entry to its
//! emitter's source: a type is added with its emitter, in one change.
//!
//! Every event leaves through a daemon's journalled outbox, signed per Standard
//! Webhooks, to the receivers inside the estate and to every `[[subscribers]]`
//! entry whose `types` admit it ([`crate::estate::Subscriber`]).
//!
//! # Conventions
//!
//! - `de.emob.<entity>.<fact>`, entirely lowercase; a multi-word segment joins
//!   its words with `-`, never `_`. [`segments_are_well_formed`] enforces it.
//! - A namespace belongs to its owner. emob emits only `de.emob.*`. Where a
//!   role contract of the Open Utility Stack covers the fact, the type is still
//!   emob's and the contract's URN is the `dataschema`: consumers route by
//!   `dataschema`, never by another system's `type`.
//! - The last segment is a **past participle**: an event is a fact, not a
//!   command.
//! - Every event about a person or their contract is `confidential`, under
//!   `GDPR`, category `standard`. An emitter may raise a classification, never
//!   lower it.
//!
//! | Type | Emitted by | `dataschema` | Classification | When |
//! |---|---|---|---|---|
//! | `de.emob.cdr.received` | `roamd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.received.json) | confidential · GDPR · standard | a partner CPO's record for this provider's driver was received and its signed values checked |
//! | `de.emob.cdr.issued` | `csmsd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.issued.json) | confidential · GDPR · standard | a session's evidence verified and its record was stored |
//! | `de.emob.invoice.issued` | `billd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.invoice.issued.json) | confidential · GDPR · standard | an invoice was issued; `data` is the UBL or CII file |
//! | `de.emob.customer.erased` | `empd` | `urn:open-utility-stack:erasure:1` | confidential · GDPR · standard | a privacy operator confirmed a portal customer's erasure |
//! | `de.emob.erasure.answered` | `empd` | `urn:open-utility-stack:erasure:1#/$defs/Confirmation` | confidential · GDPR · standard | emob answered another platform's erasure |
//! | `de.emob.order.changed` | `empd` | `urn:open-utility-stack:order:1` | confidential · GDPR · standard | an order another platform handed over changed state |
//! | `de.emob.agreement.changed` | `empd` | `urn:open-utility-stack:product-lifecycle:1` | confidential · GDPR · standard | a charging agreement started, was suspended, resumed or ended |
//! | `de.emob.card.changed` | `empd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.card.changed.json) | confidential · GDPR · standard | a charging card was activated, first used, blocked, unblocked or ended |
//! | `de.emob.session.changed` | `csmsd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.changed.json) | confidential · GDPR · standard | a roaming partner's card started, charged or ended a session here |
//! | `de.emob.point.changed` | `csmsd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.point.changed.json) | internal | a charging point's status or presence changed |
//!
//! # What a subscription may say
//!
//! A pattern is a concrete type or a `*`-terminated prefix; [`fn@matches`] is
//! the one matcher every subscription uses.

use std::borrow::Cow;

/// The prefix every type in this workspace shares.
pub const PREFIX: &str = "de.emob.";

/// Where emob's own event schemas are published, major version in the path.
pub const SCHEMA_BASE: &str = "https://hupe1980.github.io/emob/schemas/events/v1/";

/// How sensitive an event is (`dataclassification`), lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// Anyone may read it.
    Public,
    /// The estate and its subscribers.
    Internal,
    /// Named recipients only; every event about a person is at least this.
    Confidential,
    /// Named recipients, with extra handling the operator states.
    Restricted,
}

impl Level {
    /// Every level, lowest first.
    pub const ALL: [Self; 4] = [
        Self::Public,
        Self::Internal,
        Self::Confidential,
        Self::Restricted,
    ];

    /// The attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Internal => "internal",
            Self::Confidential => "confidential",
            Self::Restricted => "restricted",
        }
    }

    /// The level an attribute value names, if it names one.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.as_str() == value)
    }
}

/// What kind of personal data an event carries (`datacategory`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    /// Ordinary personal data: contracts, references, invoices.
    Standard,
    /// Data whose loss harms the person more: payment details, location trails.
    Sensitive,
    /// Art. 9 GDPR data.
    SpecialCategory,
}

impl Category {
    /// Every category.
    pub const ALL: [Self; 3] = [Self::Standard, Self::Sensitive, Self::SpecialCategory];

    /// The attribute value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Sensitive => "sensitive",
            Self::SpecialCategory => "special-category",
        }
    }

    /// The category an attribute value names, if it names one.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|category| category.as_str() == value)
    }
}

/// The regulation every personal-data event is under (`dataregulation`).
pub const GDPR: &str = "GDPR";

/// An event's classification: its level and, for personal data, its category.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Classification {
    /// `dataclassification`.
    pub level: Level,
    /// `datacategory` under `dataregulation: GDPR`; `None` when no person is named.
    pub personal: Option<Category>,
}

impl Classification {
    /// An event about a person or their contract.
    pub const PERSONAL: Self = Self {
        level: Level::Confidential,
        personal: Some(Category::Standard),
    };

    /// An event about the estate that names nobody, such as a site's status.
    pub const INTERNAL: Self = Self {
        level: Level::Internal,
        personal: None,
    };

    /// This classification, raised to `level` if that is higher. Never lower.
    #[must_use]
    pub fn raised(self, level: Level) -> Self {
        Self {
            level: self.level.max(level),
            ..self
        }
    }
}

/// Which schema an event's `data` follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schema {
    /// emob's own, published under [`SCHEMA_BASE`] as `<type>.json`.
    Own,
    /// A role contract of the Open Utility Stack, by URN.
    Contract(&'static str),
}

/// One type in the catalogue.
#[derive(Debug, PartialEq, Eq)]
pub struct EventType {
    /// The `type` attribute.
    pub kind: &'static str,
    /// The schema of `data`.
    pub schema: Schema,
    /// The default classification; an emitter may raise it.
    pub classification: Classification,
    /// The daemon that emits it.
    pub emitter: &'static str,
}

impl EventType {
    /// The `dataschema` attribute.
    #[must_use]
    pub fn dataschema(&self) -> Cow<'static, str> {
        match self.schema {
            Schema::Own => Cow::Owned(format!("{SCHEMA_BASE}{}.json", self.kind)),
            Schema::Contract(urn) => Cow::Borrowed(urn),
        }
    }
}

/// The URN of the `erasure@1` role contract.
pub const ERASURE: &str = "urn:open-utility-stack:erasure:1";

/// The URN of an `erasure@1` answer.
pub const ERASURE_CONFIRMATION: &str = "urn:open-utility-stack:erasure:1#/$defs/Confirmation";

/// The URN of the `order@1` role contract: an order's outcome.
pub const ORDER: &str = "urn:open-utility-stack:order:1";

/// The URN of an `order@1` request: the command another platform hands over.
pub const ORDER_REQUEST: &str = "urn:open-utility-stack:order:1#/$defs/Request";

/// The URN of the `product-lifecycle@1` role contract.
pub const PRODUCT_LIFECYCLE: &str = "urn:open-utility-stack:product-lifecycle:1";

/// Charge detail records.
pub mod cdr {
    use super::{Classification, EventType, Schema};

    /// A record was issued: the session's signed values verified, the record
    /// was stored, and it is owed to the invoice and the partner.
    pub static ISSUED: EventType = EventType {
        kind: "de.emob.cdr.issued",
        schema: Schema::Own,
        classification: Classification::PERSONAL,
        emitter: "csmsd",
    };

    /// A partner CPO's record for a charge by one of this provider's drivers
    /// was received, its signed values checked against emob's own meter keys:
    /// the input to the driver's retail line (spec 043).
    pub static RECEIVED: EventType = EventType {
        kind: "de.emob.cdr.received",
        schema: Schema::Own,
        classification: Classification::PERSONAL,
        emitter: "roamd",
    };

    /// Private link from a settled CDR to the provider's accepted terms.
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[cfg_attr(
        feature = "serde",
        derive(serde::Deserialize, serde::Serialize),
        serde(deny_unknown_fields)
    )]
    pub struct RetailAuthorization {
        /// Provider-issued agreement handle. A legacy authorization has no binding.
        #[cfg_attr(feature = "serde", serde(default))]
        pub agreement: String,
        /// SHA-256 of the gross retail offer checked at authorization.
        pub reference: String,
    }

    impl RetailAuthorization {
        /// Both handles use the provider's canonical lowercase, 32-byte hex encoding.
        #[must_use]
        pub fn is_well_formed(&self) -> bool {
            [&self.agreement, &self.reference].into_iter().all(|id| {
                id.len() == 64
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        }
    }
}

/// Invoices.
pub mod invoice {
    use super::{Classification, EventType, Schema};

    /// An invoice was issued; the data is the structured file
    /// `[UStG §14(1)]`. It names the buyer, so it is personal data.
    pub static ISSUED: EventType = EventType {
        kind: "de.emob.invoice.issued",
        schema: Schema::Own,
        classification: Classification::PERSONAL,
        emitter: "billd",
    };
}

/// Portal customers.
pub mod customer {
    use super::{Classification, ERASURE, EventType, Schema};

    /// A privacy operator confirmed a customer's erasure; `data` is `erasure@1`.
    pub static ERASED: EventType = EventType {
        kind: "de.emob.customer.erased",
        schema: Schema::Contract(ERASURE),
        classification: Classification::PERSONAL,
        emitter: "empd",
    };
}

/// Erasures other platforms asked for.
pub mod erasure {
    use super::{Classification, ERASURE_CONFIRMATION, EventType, Schema};

    /// emob answered another platform's `erasure@1`; `data` is its confirmation.
    pub static ANSWERED: EventType = EventType {
        kind: "de.emob.erasure.answered",
        schema: Schema::Contract(ERASURE_CONFIRMATION),
        classification: Classification::PERSONAL,
        emitter: "empd",
    };
}

/// Orders other platforms hand over (`order@1`).
pub mod order {
    use super::{Classification, EventType, ORDER, Schema};

    /// An order changed state; `data` is `order@1`.
    pub static CHANGED: EventType = EventType {
        kind: "de.emob.order.changed",
        schema: Schema::Contract(ORDER),
        classification: Classification::PERSONAL,
        emitter: "empd",
    };
}

/// Charging agreements (`product-lifecycle@1`).
pub mod agreement {
    use super::{Classification, EventType, PRODUCT_LIFECYCLE, Schema};

    /// An agreement changed state; `data` is `product-lifecycle@1`.
    pub static CHANGED: EventType = EventType {
        kind: "de.emob.agreement.changed",
        schema: Schema::Contract(PRODUCT_LIFECYCLE),
        classification: Classification::PERSONAL,
        emitter: "empd",
    };
}

/// Charging cards.
pub mod card {
    use super::{Classification, EventType, Schema};

    /// A card was activated, first used, blocked, unblocked or ended.
    pub static CHANGED: EventType = EventType {
        kind: "de.emob.card.changed",
        schema: Schema::Own,
        classification: Classification::PERSONAL,
        emitter: "empd",
    };
}

/// Sessions at this estate's points that a roaming partner's card runs (spec 051).
pub mod session {
    use super::{Classification, EventType, Schema};

    /// A partner's card started a session, the session charged, or it ended.
    /// It names the card, so it is personal data.
    pub static CHANGED: EventType = EventType {
        kind: "de.emob.session.changed",
        schema: Schema::Own,
        classification: Classification::PERSONAL,
        emitter: "csmsd",
    };

    /// Where a session stands.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[cfg_attr(
        feature = "serde",
        derive(serde::Deserialize, serde::Serialize),
        serde(rename_all = "lowercase")
    )]
    pub enum State {
        /// Started, and running.
        Active,
        /// The station ended it; the record follows as `de.emob.cdr.issued`.
        Completed,
        /// The station ended it and its signed readings state no energy: no
        /// record follows, and nobody is billed.
        Invalid,
    }

    /// The card, as `de.emob.cdr.issued` names it.
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[cfg_attr(
        feature = "serde",
        derive(serde::Deserialize, serde::Serialize),
        serde(deny_unknown_fields)
    )]
    pub struct Card {
        /// The party that issued it.
        pub issuer: emob_core::PartyId,
        /// The uid it carries.
        pub uid: String,
        /// What was presented: `Rfid`, `AppUser`, …
        pub token_type: String,
        /// The contract it bills against.
        pub contract_id: String,
    }

    /// `data` of `de.emob.session.changed`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[cfg_attr(
        feature = "serde",
        derive(serde::Deserialize, serde::Serialize),
        serde(deny_unknown_fields)
    )]
    pub struct Changed {
        /// The session: the station's transaction id, which its record carries
        /// as `session_id`.
        pub session: String,
        /// The station.
        pub station: String,
        /// The site it stands at: the OCPI Location id.
        pub location: String,
        /// The point.
        pub evse: emob_core::EvseId,
        /// The card.
        pub card: Card,
        /// The issuer's reference for this authorisation, when it gave one;
        /// `roamd` tells by it how the card was let charge.
        #[cfg_attr(feature = "serde", serde(default))]
        pub authorization_reference: Option<String>,
        /// Where it stands.
        pub state: State,
        /// When it started.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        pub started_at: time::OffsetDateTime,
        /// When it ended.
        #[cfg_attr(
            feature = "serde",
            serde(with = "time::serde::rfc3339::option", default)
        )]
        pub ended_at: Option<time::OffsetDateTime>,
        /// Energy so far, from the signed readings, kWh.
        pub kwh: rust_decimal::Decimal,
        /// The currency the session is priced in.
        pub currency: String,
        /// When this was known.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        pub at: time::OffsetDateTime,
    }
}

/// Charging points (spec 051).
pub mod point {
    use super::{Classification, EventType, Schema};

    /// A point's status or presence changed. It names no person.
    pub static CHANGED: EventType = EventType {
        kind: "de.emob.point.changed",
        schema: Schema::Own,
        classification: Classification::INTERNAL,
        emitter: "csmsd",
    };

    /// `data` of `de.emob.point.changed`.
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[cfg_attr(
        feature = "serde",
        derive(serde::Deserialize, serde::Serialize),
        serde(deny_unknown_fields)
    )]
    pub struct Changed {
        /// The station serving it.
        pub station: String,
        /// The point.
        pub evse: emob_core::EvseId,
        /// What it is doing, in the national access point profile's words
        /// (`available`, `charging`, `occupied`, `reserved`, `faulted`,
        /// `unavailable`, `unknown`); `unknown` while the station is offline.
        pub status: String,
        /// When the station said so, or went silent.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        pub at: time::OffsetDateTime,
    }
}

/// Every type in the catalogue.
pub static ALL: &[&EventType] = &[
    &cdr::ISSUED,
    &cdr::RECEIVED,
    &invoice::ISSUED,
    &customer::ERASED,
    &erasure::ANSWERED,
    &order::CHANGED,
    &agreement::CHANGED,
    &card::CHANGED,
    &session::CHANGED,
    &point::CHANGED,
];

/// The catalogue entry of a type, if emob emits it.
#[must_use]
pub fn find(kind: &str) -> Option<&'static EventType> {
    ALL.iter().copied().find(|entry| entry.kind == kind)
}

/// Whether a subscription pattern admits an event type.
///
/// The one matcher every subscription mechanism uses. Two forms and no more —
/// a concrete type, or a `*`-terminated prefix — for the reason
/// [`crate::authority::Capabilities`] gives: a richer grammar makes containment
/// undecidable, and a subscription table nobody can reason about is one nobody
/// can audit.
///
/// The prefix widens at a **segment** boundary, so `de.emob.cdr.*` does not
/// admit `de.emob.cdrs.issued`.
///
/// ```
/// use emob_service::events::{self, matches};
///
/// assert!(matches("de.emob.cdr.*", events::cdr::ISSUED.kind));
/// assert!(matches("*", events::cdr::ISSUED.kind));
/// assert!(!matches("de.emob.cdr.*", events::invoice::ISSUED.kind));
/// ```
#[must_use]
pub fn matches(pattern: &str, event_type: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    pattern.strip_suffix(".*").map_or_else(
        || pattern == event_type,
        |prefix| event_type.starts_with(prefix) && event_type[prefix.len()..].starts_with('.'),
    )
}

/// Whether a type follows the conventions the module documents.
///
/// Exposed so a workspace adding a type gets the same answer the test does,
/// rather than a review comment.
#[must_use]
pub fn segments_are_well_formed(event_type: &str) -> bool {
    event_type.starts_with(PREFIX)
        && event_type
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b == b'.' || b == b'-')
        && !event_type.contains('_')
        && event_type.split('.').all(|segment| {
            !segment.is_empty() && !segment.starts_with('-') && !segment.ends_with('-')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_type_follows_the_convention() {
        for entry in ALL {
            assert!(
                segments_are_well_formed(entry.kind),
                "{} does not follow the naming convention",
                entry.kind
            );
        }
    }

    #[test]
    fn the_catalogue_holds_each_type_once() {
        // Two entries with one value is two names for one fact, and a
        // subscriber matching on the other one is a bug nothing reports.
        let mut seen: Vec<&str> = ALL.iter().map(|entry| entry.kind).collect();
        seen.sort_unstable();
        let count = seen.len();
        seen.dedup();
        assert_eq!(seen.len(), count, "a type appears twice in the catalogue");
    }

    #[test]
    fn personal_data_is_never_below_confidential() {
        for entry in ALL {
            if entry.classification.personal.is_some() {
                assert!(
                    entry.classification.level >= Level::Confidential,
                    "{} names a person below confidential",
                    entry.kind
                );
            }
        }
    }

    #[test]
    fn raising_never_lowers() {
        let personal = Classification::PERSONAL;
        assert_eq!(personal.raised(Level::Internal), personal);
        assert_eq!(personal.raised(Level::Public).level, Level::Confidential);
        assert_eq!(personal.raised(Level::Restricted).level, Level::Restricted);
        assert_eq!(
            personal.raised(Level::Restricted).personal,
            Some(Category::Standard)
        );
    }

    #[test]
    fn an_own_schema_carries_its_major_and_a_contract_its_urn() {
        assert_eq!(
            cdr::ISSUED.dataschema(),
            "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.issued.json"
        );
        assert_eq!(
            customer::ERASED.dataschema(),
            "urn:open-utility-stack:erasure:1"
        );
    }

    #[test]
    fn every_own_schema_is_published_and_closed() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas/events/v1");
        for entry in ALL.iter().filter(|e| e.schema == Schema::Own) {
            let path = root.join(format!("{}.json", entry.kind));
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|_| panic!("{} has no schema at {}", entry.kind, path.display()));
            let schema: serde_json::Value = serde_json::from_str(&text).expect("a JSON schema");
            assert_eq!(schema["$id"], entry.dataschema().as_ref(), "{}", entry.kind);
            if schema["type"] == "object" {
                assert_eq!(
                    schema["additionalProperties"], false,
                    "{} is not closed",
                    entry.kind
                );
            }
        }
    }

    /// FR-006: the guide integrators read, the interface manifest and the
    /// catalogue name the same types and schemas.
    #[test]
    fn the_docs_and_the_manifest_list_every_type_and_schema() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect(path);
        let guide = read("site/content/docs/run-the-estate.md");
        let manifest = read("platform.toml");
        for entry in ALL {
            assert!(
                guide.contains(&format!("`{}`", entry.kind)),
                "run-the-estate.md does not list {}",
                entry.kind
            );
            let schema = entry.dataschema();
            match entry.schema {
                Schema::Own => {
                    assert!(guide.contains(schema.as_ref()), "{schema} is not linked");
                    let file = format!("schemas/events/v1/{}.json", entry.kind);
                    assert!(manifest.contains(&file), "platform.toml lacks {file}");
                }
                Schema::Contract(urn) => assert!(guide.contains(urn), "{urn} is not named"),
            }
        }
    }

    #[test]
    fn a_pattern_widens_at_a_segment_boundary() {
        let cdr = cdr::ISSUED.kind;
        assert!(matches(cdr, cdr));
        assert!(matches("de.emob.cdr.*", cdr));
        assert!(matches("de.emob.*", cdr));
        assert!(matches("*", cdr));

        assert!(!matches("de.emob.cdr.*", invoice::ISSUED.kind));
        assert!(!matches("de.emob.cdrs.*", cdr));
        // A grant of the children is not a grant of the parent.
        assert!(!matches("de.emob.cdr.issued.*", cdr));
    }

    #[test]
    fn a_malformed_type_is_rejected_by_the_same_function_the_test_uses() {
        assert!(!segments_are_well_formed("de.emob.cdr.Issued"));
        assert!(!segments_are_well_formed("de.emob.cdr.issued_now"));
        assert!(!segments_are_well_formed("cdr.issued"));
        assert!(!segments_are_well_formed("de.emob..issued"));
        assert!(!segments_are_well_formed("de.emob.cdr.-issued"));
    }

    #[test]
    fn every_type_is_a_fact_rather_than_a_command() {
        // A type in the imperative is a command wearing an event's clothes, and
        // a subscriber cannot tell the difference at runtime — so the last word
        // of every type is a past participle. The proxy is "ends in `ed`"; an
        // irregular participle is added here with its reason.
        const IRREGULAR: &[&str] = &[];

        for entry in ALL {
            let last = entry.kind.rsplit('.').next().expect("a segment");
            let verb = last.rsplit('-').next().expect("a word");
            assert!(
                verb.ends_with("ed") || IRREGULAR.contains(&verb),
                "{} does not end in a past participle: `{verb}`",
                entry.kind
            );
        }
    }

    /// Every entry is named in its emitter's source — the rule the module
    /// documentation states. A type nothing emits is removed, not kept "for
    /// later".
    #[test]
    fn every_type_is_emitted_by_the_daemon_it_names() {
        let services = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../services");
        for (name, entry) in [
            ("cdr::ISSUED", &cdr::ISSUED),
            ("cdr::RECEIVED", &cdr::RECEIVED),
            ("invoice::ISSUED", &invoice::ISSUED),
            ("customer::ERASED", &customer::ERASED),
            ("erasure::ANSWERED", &erasure::ANSWERED),
            ("order::CHANGED", &order::CHANGED),
            ("agreement::CHANGED", &agreement::CHANGED),
            ("card::CHANGED", &card::CHANGED),
            ("session::CHANGED", &session::CHANGED),
            ("point::CHANGED", &point::CHANGED),
        ] {
            let mut source = String::new();
            let mut stack = vec![services.join(entry.emitter).join("src")];
            while let Some(dir) = stack.pop() {
                for item in std::fs::read_dir(&dir).expect("the emitter's src/ is readable") {
                    let path = item.expect("an entry").path();
                    if path.is_dir() {
                        stack.push(path);
                    } else if path.extension().is_some_and(|e| e == "rs") {
                        source.push_str(&std::fs::read_to_string(&path).expect("a source file"));
                    }
                }
            }
            assert!(
                source.contains(&format!("events::{name}")),
                "{} is in the catalogue and {} does not emit it",
                entry.kind,
                entry.emitter
            );
        }
        assert_eq!(
            ALL.len(),
            10,
            "a type added to ALL is added to this test with its emitter"
        );
    }
}
