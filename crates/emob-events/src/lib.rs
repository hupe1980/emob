//! The `CloudEvents` emob sends: the catalogue, the payloads, the envelope.
//!
//! For a receiver of `de.emob.*` events (an ERP, a data warehouse, another platform) as
//! much as for emob's own daemons. With default features it has no dependencies and no
//! `std`; `serde` adds the payload types, `envelope` the envelope a sender builds and a
//! receiver opens.
//!
//! ```
//! use emob_events::{EventType, Level, cdr, matches};
//!
//! let kind: &EventType = "de.emob.cdr.issued".parse().expect("an emob type");
//! assert_eq!(kind, &cdr::ISSUED);
//! assert_eq!(kind.classification.level, Level::Confidential);
//! assert!(matches("de.emob.cdr.*", kind.kind));
//! assert!("de.emob.cdr.invented".parse::<&EventType>().is_err());
//! ```
//!
//! # The catalogue
//!
//! One [`EventType`] per type: its name, the schema its `data` follows and the
//! classification it carries. An envelope is built only from an `&'static EventType`
//! ([`envelope::Emitter::event`]), and outside this crate the only way to write one is
//! [`EventType::role`], so a type is either here or a role event its sender declares. The
//! test `every_type_is_emitted_by_the_daemon_it_names` checks each entry against its
//! emitter's source: add a type together with its emitter.
//!
//! Every event leaves through a daemon's journalled outbox, signed per Standard Webhooks,
//! to the receivers inside the estate and to every `[[subscribers]]` entry whose `types`
//! admit it.
//!
//! # Conventions
//!
//! - `de.emob.<entity>.<fact>`, entirely lowercase; a multi-word segment joins its words
//!   with `-`, never `_`. [`segments_are_well_formed`] enforces it.
//! - emob emits only `de.emob.*`, and every entry here has a schema emob publishes. Where
//!   a role contract of the Open Utility Stack covers the fact, the daemon declares the
//!   type with [`EventType::role`] and the contract's URN as its `dataschema`. Route by
//!   `dataschema`, never by another system's `type`.
//! - The last segment is a past participle: an event is a fact, not a command.
//! - Every event about a person or their contract is `confidential`, under `GDPR`,
//!   category `standard`. An emitter may raise a classification, never lower it.
//!
//! | Type | Emitted by | `dataschema` | Classification | When |
//! |---|---|---|---|---|
//! | `de.emob.cdr.received` | `roamd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.received.json) | confidential · GDPR · standard | a partner CPO's record for this provider's driver was received and its signed values checked |
//! | `de.emob.cdr.issued` | `csmsd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.issued.json) | confidential · GDPR · standard | a session's evidence verified and its record was stored |
//! | `de.emob.invoice.issued` | `billd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.invoice.issued.json) | confidential · GDPR · standard | an invoice was issued; `data` is the UBL or CII file |
//! | `de.emob.card.changed` | `empd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.card.changed.json) | confidential · GDPR · standard | a charging card was activated, blocked, unblocked or ended |
//! | `de.emob.session.changed` | `csmsd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.changed.json) | confidential · GDPR · standard | a roaming partner's card started, charged or ended a session here |
//! | `de.emob.session.refused` | `csmsd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.refused.json) | internal | a session reached no billable record; its explanation is `csmsd`'s to read |
//! | `de.emob.point.changed` | `csmsd` | [v1](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.point.changed.json) | internal | a charging point's status or presence changed |
//!
//! # Subscriptions
//!
//! A pattern is a concrete type or a `*`-terminated prefix; [`fn@matches`] is the matcher
//! every subscription uses.

#![cfg_attr(not(any(feature = "serde", test)), no_std)]
#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic, clippy::nursery)]

#[cfg(feature = "envelope")]
pub mod actor;
#[cfg(feature = "envelope")]
pub mod envelope;

#[cfg(feature = "envelope")]
pub use actor::{Actor, ActorError};

/// The base of emob's own schemas, as a literal for `concat!`.
macro_rules! schema_base {
    () => {
        "https://hupe1980.github.io/emob/schemas/events/v1/"
    };
}

/// An entry whose `data` follows emob's own schema, published as `<type>.json`.
macro_rules! own {
    ($kind:literal, $classification:expr, $emitter:literal) => {
        EventType {
            kind: $kind,
            dataschema: concat!(schema_base!(), $kind, ".json"),
            classification: $classification,
            emitter: $emitter,
        }
    };
}

/// The prefix every type in this workspace shares.
pub const PREFIX: &str = "de.emob.";

/// Where emob's own event schemas are published, major version in the path.
pub const SCHEMA_BASE: &str = schema_base!();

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

/// One type emob sends: a catalogue entry, or a role event its sender declares.
///
/// `#[non_exhaustive]`: outside this crate only [`EventType::role`] writes one. It
/// refuses at compile time emob's own schemas, a type outside `de.emob.`, and personal
/// data below `confidential`.
#[derive(Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct EventType {
    /// The `type` attribute.
    pub kind: &'static str,
    /// The `dataschema` attribute: emob's own versioned schema URL in the
    /// catalogue, a role contract's URN for a role event. Consumers route by it.
    pub dataschema: &'static str,
    /// The default classification; an emitter may raise it.
    pub classification: Classification,
    /// The daemon that emits it.
    pub emitter: &'static str,
}

impl EventType {
    /// A role event: an emob type whose `data` follows a contract emob does not
    /// own, declared by the daemon that sends it rather than in the catalogue.
    ///
    /// ```
    /// use emob_events::{Classification, EventType};
    ///
    /// static ERASED: EventType = EventType::role(
    ///     "de.emob.customer.erased",
    ///     "urn:example:erasure:1",
    ///     Classification::PERSONAL,
    ///     "empd",
    /// );
    /// assert!(ERASED.is_contract());
    /// assert!(emob_events::find(ERASED.kind).is_none()); // not in the catalogue
    /// ```
    ///
    /// A declaration that breaks a rule of the catalogue does not compile:
    ///
    /// ```compile_fail
    /// use emob_events::{Category, Classification, EventType, Level};
    ///
    /// // A person, below confidential.
    /// static LEAKY: EventType = EventType::role(
    ///     "de.emob.customer.erased",
    ///     "urn:example:erasure:1",
    ///     Classification { level: Level::Internal, personal: Some(Category::Standard) },
    ///     "empd",
    /// );
    /// ```
    ///
    /// ```compile_fail
    /// use emob_events::{Classification, EventType};
    ///
    /// // One of emob's own schemas: that type belongs in the catalogue.
    /// static OWN: EventType = EventType::role(
    ///     "de.emob.cdr.copied",
    ///     "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.copied.json",
    ///     Classification::PERSONAL,
    ///     "csmsd",
    /// );
    /// ```
    ///
    /// # Panics
    ///
    /// At compile time, in a `static` or `const`: when `kind` is not under
    /// `de.emob.`, `dataschema` is not a `urn:`, or the classification names a
    /// person below [`Level::Confidential`].
    #[must_use]
    pub const fn role(
        kind: &'static str,
        dataschema: &'static str,
        classification: Classification,
        emitter: &'static str,
    ) -> Self {
        assert!(
            starts_with(kind, PREFIX) && kind.len() > PREFIX.len(),
            "a role event is an emob type: `de.emob.<entity>.<fact>`"
        );
        assert!(
            starts_with(dataschema, "urn:"),
            "a role event's dataschema is the contract's URN; an emob schema is a catalogue entry"
        );
        assert!(
            classification.personal.is_none()
                || classification.level as u8 >= Level::Confidential as u8,
            "an event about a person is at least confidential"
        );
        assert!(!emitter.is_empty(), "a role event names its emitter");
        Self {
            kind,
            dataschema,
            classification,
            emitter,
        }
    }

    /// Whether `data` follows a role contract of the Open Utility Stack rather
    /// than one of emob's own schemas: true of a role event, never of an entry.
    #[must_use]
    pub const fn is_contract(&self) -> bool {
        starts_with(self.dataschema, "urn:")
    }
}

const fn starts_with(text: &str, prefix: &str) -> bool {
    let (text, prefix) = (text.as_bytes(), prefix.as_bytes());
    if text.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if text[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// A string that names no type in the catalogue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownEventType;

impl core::fmt::Display for UnknownEventType {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("not an event type emob sends")
    }
}

impl core::error::Error for UnknownEventType {}

impl core::str::FromStr for &'static EventType {
    type Err = UnknownEventType;

    fn from_str(kind: &str) -> Result<Self, Self::Err> {
        find(kind).ok_or(UnknownEventType)
    }
}

/// Charge detail records.
pub mod cdr {
    use super::{Classification, EventType};

    /// A record was issued: the session's signed values verified, the record
    /// was stored, and it is owed to the invoice and the partner.
    pub static ISSUED: EventType = own!("de.emob.cdr.issued", Classification::PERSONAL, "csmsd");

    /// A partner CPO's record for a charge by one of this provider's drivers was
    /// received, its signed values checked against emob's own meter keys: the input to
    /// the driver's retail line.
    pub static RECEIVED: EventType =
        own!("de.emob.cdr.received", Classification::PERSONAL, "roamd");

    /// Private link from a settled CDR to the provider's accepted terms.
    #[cfg(feature = "serde")]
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

    #[cfg(feature = "serde")]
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
    use super::{Classification, EventType};

    /// An invoice was issued; the data is the structured file
    /// `[UStG §14(1)]`. It names the buyer, so it is personal data.
    pub static ISSUED: EventType =
        own!("de.emob.invoice.issued", Classification::PERSONAL, "billd");
}

/// Charging cards.
pub mod card {
    use super::{Classification, EventType};

    /// A card was activated, blocked, unblocked or ended.
    pub static CHANGED: EventType = own!("de.emob.card.changed", Classification::PERSONAL, "empd");
}

/// Sessions at this estate's points that a roaming partner's card runs.
pub mod session {
    use super::{Classification, EventType};

    /// A partner's card started a session, the session charged, or it ended.
    /// It names the card, so it is personal data.
    pub static CHANGED: EventType =
        own!("de.emob.session.changed", Classification::PERSONAL, "csmsd");

    /// A session reached no billable record. It names the point and neither the
    /// card nor the transaction: a receiver reads why from `csmsd`.
    pub static REFUSED: EventType =
        own!("de.emob.session.refused", Classification::INTERNAL, "csmsd");

    /// `data` of `de.emob.session.refused`.
    #[cfg(feature = "serde")]
    #[derive(Debug, Clone, PartialEq, Eq)]
    #[cfg_attr(
        feature = "serde",
        derive(serde::Deserialize, serde::Serialize),
        serde(deny_unknown_fields)
    )]
    pub struct Refused {
        /// The station.
        pub station: String,
        /// The point.
        pub evse: emob_core::EvseId,
        /// When it was decided.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        pub at: time::OffsetDateTime,
    }

    /// Where a session stands.
    #[cfg(feature = "serde")]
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
    #[cfg(feature = "serde")]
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
    #[cfg(feature = "serde")]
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

/// Charging points.
pub mod point {
    use super::{Classification, EventType};

    /// A point's status or presence changed. It names no person.
    pub static CHANGED: EventType =
        own!("de.emob.point.changed", Classification::INTERNAL, "csmsd");

    /// `data` of `de.emob.point.changed`.
    #[cfg(feature = "serde")]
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
        /// What the station calls the fault while it is `faulted`: an OCPP 1.6
        /// error code. Absent when it names none; OCPP 2.x states no code here.
        #[cfg_attr(
            feature = "serde",
            serde(default, skip_serializing_if = "Option::is_none")
        )]
        pub fault: Option<String>,
        /// When the station said so, or went silent.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        pub at: time::OffsetDateTime,
    }
}

/// Every type in the catalogue: each has a schema emob publishes. Role events
/// are not here; their senders declare them ([`EventType::role`]).
pub static ALL: &[&EventType] = &[
    &cdr::ISSUED,
    &cdr::RECEIVED,
    &invoice::ISSUED,
    &card::CHANGED,
    &session::CHANGED,
    &session::REFUSED,
    &point::CHANGED,
];

/// The catalogue entry of a type, if emob emits it.
#[must_use]
pub fn find(kind: &str) -> Option<&'static EventType> {
    ALL.iter().copied().find(|entry| entry.kind == kind)
}

/// Whether a subscription pattern admits an event type.
///
/// A pattern is a concrete type or a `*`-terminated prefix, nothing richer, so that a
/// subscription table can be audited. The prefix ends at a segment boundary:
/// `de.emob.cdr.*` does not admit `de.emob.cdrs.issued`.
///
/// ```
/// use emob_events::{self as events, matches};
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
    fn the_catalogue_holds_only_emobs_own_schemas() {
        assert_eq!(
            cdr::ISSUED.dataschema,
            "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.issued.json"
        );
        for entry in ALL {
            assert!(!entry.is_contract(), "{} names a role contract", entry.kind);
            assert!(entry.dataschema.starts_with(SCHEMA_BASE), "{}", entry.kind);
        }
    }

    #[test]
    fn a_role_event_is_declared_with_the_rules_of_an_entry() {
        static ROLE: EventType = EventType::role(
            "de.emob.customer.erased",
            "urn:example:erasure:1",
            Classification::PERSONAL,
            "empd",
        );
        assert!(ROLE.is_contract());
        assert!(find(ROLE.kind).is_none());
        assert!(segments_are_well_formed(ROLE.kind));
    }

    #[test]
    fn every_own_schema_is_published_and_closed() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../schemas/events/v1");
        for entry in ALL {
            let path = root.join(format!("{}.json", entry.kind));
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|_| panic!("{} has no schema at {}", entry.kind, path.display()));
            let schema: serde_json::Value = serde_json::from_str(&text).expect("a JSON schema");
            assert_eq!(schema["$id"], entry.dataschema, "{}", entry.kind);
            if schema["type"] == "object" {
                assert_eq!(
                    schema["additionalProperties"], false,
                    "{} is not closed",
                    entry.kind
                );
            }
        }
    }

    /// The guide integrators read, the interface manifest and the
    /// catalogue name the same types and schemas.
    #[test]
    fn the_docs_and_the_manifest_list_every_type_and_schema() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| std::fs::read_to_string(root.join(path)).expect(path);
        let guide = read("site/content/docs/interfaces.md");
        let manifest = read("platform.toml");
        for entry in ALL {
            assert!(
                guide.contains(&format!("`{}`", entry.kind)),
                "interfaces.md does not list {}",
                entry.kind
            );
            let schema = entry.dataschema;
            assert!(guide.contains(schema), "{schema} is not linked");
            let file = format!("schemas/events/v1/{}.json", entry.kind);
            assert!(manifest.contains(&file), "platform.toml lacks {file}");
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
        // The last word of every type is a past participle, tested as "ends in `ed`". Add
        // an irregular participle here with its reason.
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
            ("card::CHANGED", &card::CHANGED),
            ("session::CHANGED", &session::CHANGED),
            ("session::REFUSED", &session::REFUSED),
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
            7,
            "a type added to ALL is added to this test with its emitter"
        );
    }
}
