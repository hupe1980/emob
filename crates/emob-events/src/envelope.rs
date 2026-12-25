//! The `CloudEvents` 1.0 envelope of every event emob sends.
//!
//! One shape for every receiver — `billd` and `roamd` inside the estate, an
//! ERP, a field-service adapter or a data warehouse outside it — so a receiver
//! implements one reader. Structured mode (`application/cloudevents+json`):
//! the whole envelope is the body, so the Standard Webhooks signature over the
//! body covers `type`, `dataschema`, the classification and `time` too, which
//! binary mode's `ce-*` headers would leave unsigned.
//!
//! An envelope is built only by an [`Emitter`] from an [`EventType`], a
//! catalogue entry or a declared role event: it decides `type`, `dataschema` and the least
//! classification, and the emitter's `source` names who sent it. The aggregate an event
//! is about (`partitionkey`) and what caused it ([`Cause`]) are arguments, so
//! neither can be left out.
//!
//! Sans-I/O: nothing here reads a clock, mints an id or looks at the current
//! trace. The sender passes all three in; `emob-service`'s emitter fills the
//! trace from the running span.
//!
//! ```
//! use emob_events::{Actor, cdr};
//! use emob_events::envelope::{Cause, Emitter, open_as};
//!
//! let csmsd = Emitter::new("https://emob.example/tenants/swm/emob/csmsd");
//! let at = time::macros::datetime!(2026-11-19 12:00 UTC);
//! let event = csmsd
//!     .event(
//!         "DE*ABC*E0001*1",
//!         &cdr::ISSUED,
//!         "session/S-1",
//!         &Cause::by(&Actor::station("CP-1")?),
//!         at,
//!         42,
//!     )?
//!     .about("cdr/DE*ABC*E0001*1");
//! let json = serde_json::to_value(&event)?;
//! assert_eq!(json["source"], "https://emob.example/tenants/swm/emob/csmsd");
//! assert_eq!(json["type"], "de.emob.cdr.issued");
//! assert_eq!(json["dataclassification"], "confidential");
//! assert_eq!(json["dataregulation"], "GDPR");
//! assert_eq!(json["datacategory"], "standard");
//! assert_eq!(json["partitionkey"], "session/S-1");
//! assert_eq!(json["authid"], "station:CP-1");
//! assert_eq!(json["time"], "2026-11-19T12:00:00Z");
//!
//! // A receiver opens it against the same entry.
//! let read = open_as::<u32>(&serde_json::to_vec(&event)?, &cdr::ISSUED)?;
//! assert_eq!(read.data, 42);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use std::collections::BTreeMap;

use cloudevents_kit::Profile;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::{Actor, Category, Classification, EventType, GDPR, Level};

/// The `CloudEvents` version every envelope states.
pub const SPEC_VERSION: &str = "1.0";

/// The media type a structured-mode event is posted as.
pub const CONTENT_TYPE: &str = "application/cloudevents+json";

/// The longest `id` an envelope carries; consumers deduplicate on `source` and `id`.
pub const MAX_ID: usize = 256;

/// One event, as it goes on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudEvent<D> {
    /// Always [`SPEC_VERSION`].
    pub specversion: String,
    /// Unique per source; the receiver's idempotency key, and the `webhook-id`.
    pub id: String,
    /// Who emitted it: the [`Emitter`]'s source.
    pub source: String,
    /// The `type` of a catalogue entry.
    #[serde(rename = "type")]
    pub kind: String,
    /// The schema `data` follows; consumers route by it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataschema: Option<String>,
    /// What it is about, as `<entity>/<id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// When the fact happened, where the emitter knows the instant.
    #[serde(with = "time::serde::rfc3339::option")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<time::OffsetDateTime>,
    /// The media type of `data`.
    pub datacontenttype: String,
    /// How sensitive it is ([`Level`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataclassification: Option<String>,
    /// `GDPR` on every event about a person.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataregulation: Option<String>,
    /// The personal data's [`Category`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub datacategory: Option<String>,
    /// The fact. A document that is not JSON (an XML invoice) is a string.
    pub data: D,
    /// Extension attributes, flat beside the core ones (`CloudEvents` §3.3),
    /// so a router reads one without parsing `data`.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, serde_json::Value>,
}

/// Why an envelope cannot be built.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Envelope {
    /// The id is empty or longer than [`MAX_ID`].
    #[error("an event id is 1 to {MAX_ID} characters, not {0}")]
    Id(usize),
    /// The partition key is empty (CE-5).
    #[error("an event names the aggregate it is about in partitionkey")]
    Partition,
}

/// The one way an event is made: a sender's `source`, an [`EventType`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Emitter {
    source: String,
}

impl Emitter {
    /// The emitter whose events say they come from `source`: for emob,
    /// `<origin>/tenants/<tenant>/emob/<daemon>`.
    #[must_use]
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
        }
    }

    /// The `source` it stamps.
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// An event of `entry`'s type, with JSON data and the type's
    /// classification.
    ///
    /// `partition` is the aggregate it is about (`session/<id>`,
    /// `agreement/<id>`): events with one key are ordered (CE-5). `cause` says
    /// who or what caused it, which sets `correlationid`, `causationid`,
    /// `authtype`/`authid` and `traceparent` (CE-7, CE-8, CE-10). `at` is when
    /// the fact happened, written in UTC. None of them can be left out.
    ///
    /// # Errors
    ///
    /// [`Envelope::Id`] for an empty id or one over [`MAX_ID`] characters, and
    /// [`Envelope::Partition`] for an empty partition key.
    pub fn event<D>(
        &self,
        id: impl Into<String>,
        entry: &'static EventType,
        partition: impl Into<String>,
        cause: &Cause<'_>,
        at: time::OffsetDateTime,
        data: D,
    ) -> Result<CloudEvent<D>, Envelope> {
        let id = id.into();
        let length = id.chars().count();
        if length == 0 || length > MAX_ID {
            return Err(Envelope::Id(length));
        }
        let partition = partition.into();
        if partition.is_empty() {
            return Err(Envelope::Partition);
        }
        let mut extensions = BTreeMap::new();
        let mut put = |name: &str, value: String| {
            extensions.insert(name.to_owned(), serde_json::Value::String(value));
        };
        put("partitionkey", partition);
        put(
            "correlationid",
            cause.correlation.or(cause.event).unwrap_or(&id).to_owned(),
        );
        if let Some(event) = cause.event {
            put("causationid", event.to_owned());
        }
        put("authtype", authtype(cause.actor).to_owned());
        put("authid", cause.actor.to_string());
        if let Some(traceparent) = cause
            .traceparent
            .filter(|t| is_traceparent(t))
            .map(str::to_owned)
        {
            put("traceparent", traceparent);
        }
        let mut event = CloudEvent {
            specversion: SPEC_VERSION.to_owned(),
            id,
            source: self.source.clone(),
            kind: entry.kind.to_owned(),
            dataschema: Some(entry.dataschema.to_owned()),
            subject: None,
            time: Some(at.to_offset(time::UtcOffset::UTC)),
            datacontenttype: "application/json".to_owned(),
            dataclassification: None,
            dataregulation: None,
            datacategory: None,
            data,
            extensions,
        };
        event.classify(entry.classification);
        Ok(event)
    }
}

/// What caused an event: who acted, and the event or chain it continues.
#[derive(Debug, Clone, Copy)]
pub struct Cause<'a> {
    actor: &'a Actor,
    event: Option<&'a str>,
    correlation: Option<&'a str>,
    traceparent: Option<&'a str>,
}

impl<'a> Cause<'a> {
    /// Caused by `actor`, starting a new chain.
    #[must_use]
    pub const fn by(actor: &'a Actor) -> Self {
        Self {
            actor,
            event: None,
            correlation: None,
            traceparent: None,
        }
    }

    /// Caused by the event `id`: its `causationid`, and the chain's
    /// `correlationid` unless [`Self::correlated`] names an older one.
    #[must_use]
    pub const fn after(mut self, id: &'a str) -> Self {
        self.event = Some(id);
        self
    }

    /// Part of the chain `correlation`.
    #[must_use]
    pub const fn correlated(mut self, correlation: Option<&'a str>) -> Self {
        self.correlation = correlation;
        self
    }

    /// The `traceparent` it carries, if any.
    #[must_use]
    pub const fn traceparent(&self) -> Option<&'a str> {
        self.traceparent
    }

    /// The trace that started the chain (the causing event's `traceparent`),
    /// kept as it is rather than rewritten per hop (CE-8).
    #[must_use]
    pub const fn traced(mut self, traceparent: Option<&'a str>) -> Self {
        self.traceparent = traceparent;
        self
    }
}

/// CE-10: who acted, for an event a person, a partner or another system caused.
const fn authtype(actor: &Actor) -> &'static str {
    match actor {
        Actor::Operator(_) => "user",
        Actor::Partner(_)
        | Actor::Service(_)
        | Actor::Subscriber(_)
        | Actor::Station(_)
        | Actor::Agent(_) => "service_account",
        Actor::Timer | Actor::Estate => "system",
    }
}

/// Whether `value` is a W3C Trace Context `traceparent`, by the kit's rule: the
/// one the receiver applies, so the emitter never writes one a receiver drops.
fn is_traceparent(value: &str) -> bool {
    cloudevents_kit::ext::is_traceparent(value)
}

impl<D> CloudEvent<D> {
    fn classify(&mut self, classification: Classification) {
        self.dataclassification = Some(classification.level.as_str().to_owned());
        self.dataregulation = classification.personal.map(|_| GDPR.to_owned());
        self.datacategory = classification.personal.map(|c| c.as_str().to_owned());
    }

    /// What it is about, as `<entity>/<id>`.
    #[must_use]
    pub fn about(mut self, subject: impl Into<String>) -> Self {
        self.subject = Some(subject.into());
        self
    }

    /// Data in another media type than JSON.
    #[must_use]
    pub fn content_type(mut self, media_type: &str) -> Self {
        media_type.clone_into(&mut self.datacontenttype);
        self
    }

    /// Raise the classification to `level`. A lower level leaves it as it is:
    /// an emitter may raise a type's default, never lower it.
    #[must_use]
    pub fn raise(mut self, level: Level) -> Self {
        if let Ok(current) = self.classification() {
            self.classify(current.raised(level));
        }
        self
    }

    /// The classification the envelope states.
    ///
    /// # Errors
    ///
    /// A [`Refusal::Classification`] naming the missing or unknown attribute.
    pub fn classification(&self) -> Result<Classification, Refusal> {
        let refuse = |why: &str| Err(Refusal::Classification(why.to_owned()));
        let Some(level) = self.dataclassification.as_deref() else {
            return refuse("dataclassification is missing");
        };
        let Some(level) = Level::parse(level) else {
            return refuse(
                "dataclassification is not public, internal, confidential or restricted",
            );
        };
        // `dataregulation` is a comma-delimited list [EXT data-classification]:
        // `GDPR,ISO-27001` is one event under two regimes, and personal data
        // wherever GDPR stands in it.
        let gdpr = match self.dataregulation.as_deref() {
            None => None,
            Some(list) => {
                let mut gdpr = false;
                for entry in list.split(',').map(str::trim) {
                    if entry.is_empty() || entry.contains(char::is_whitespace) {
                        return refuse(
                            "dataregulation has an empty entry or one with inner whitespace",
                        );
                    }
                    gdpr |= entry == GDPR;
                }
                Some(gdpr)
            }
        };
        let personal = match (gdpr, self.datacategory.as_deref()) {
            (None | Some(false), None) => None,
            (Some(true), Some(category)) => match Category::parse(category) {
                Some(category) => Some(category),
                None => {
                    return refuse("datacategory is not standard, sensitive or special-category");
                }
            },
            (Some(true), None) => return refuse("datacategory is missing"),
            // The category is GDPR's own term (Art. 9): without GDPR it
            // classifies nothing.
            (Some(false), Some(_)) => return refuse("datacategory needs GDPR in dataregulation"),
            (None, Some(_)) => return refuse("dataregulation is missing"),
        };
        if personal.is_some() && level < Level::Confidential {
            return refuse("personal data is classified below confidential");
        }
        Ok(Classification { level, personal })
    }

    /// An extension attribute. Its name is lowercase ASCII letters and digits
    /// (`CloudEvents` §3.1.2).
    #[must_use]
    pub fn with_extension(mut self, name: &'static str, value: impl Into<String>) -> Self {
        debug_assert!(
            name.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
            "{name}"
        );
        self.extensions
            .insert(name.to_owned(), serde_json::Value::String(value.into()));
        self
    }
}

/// Why a body is not the event a receiver takes.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Refusal {
    /// Not one valid `CloudEvents` 1.0 event, or without an attribute every emob
    /// event carries. The kit's `code()` and `attribute()` are stable: a metric
    /// label and the attribute a problem names.
    #[error(transparent)]
    CloudEvent(#[from] cloudevents_kit::Refusal),
    /// A valid event that is not the one this receiver reads: its data has
    /// another shape, or it came from another sender.
    #[error("not the event this receiver reads: {0}")]
    Malformed(String),
    /// Another schema than the one this endpoint routes.
    #[error("this endpoint takes dataschema {expected}, not {}", found.as_deref().unwrap_or("none"))]
    Schema {
        /// What it takes.
        expected: String,
        /// What arrived.
        found: Option<String>,
    },
    /// The classification is missing, unknown or too low.
    #[error("{0}")]
    Classification(String),
    /// `type` is not the one the entry is read as (same schema, another type).
    #[error("this endpoint takes {expected}, not {found}")]
    Type {
        /// The entry's type.
        expected: &'static str,
        /// What the event said.
        found: String,
    },
}

/// What [`open`] requires beyond the `CloudEvents` specification: nothing; the
/// schema and the classification are emob's own checks.
const ANY: Profile = Profile::new();

/// What every catalogue event carries (CE-5, CE-12).
const CATALOGUED: Profile = Profile::new().require(&["time", "partitionkey"]);

/// Read `body` by the kit's rules, then as emob's typed view.
fn read<D: DeserializeOwned>(body: &[u8], profile: &Profile) -> Result<CloudEvent<D>, Refusal> {
    let checked = cloudevents_kit::json::from_slice(body)?;
    profile.check(&checked)?;
    let length = checked.id().chars().count();
    if length > MAX_ID {
        return Err(Refusal::Malformed(format!(
            "an event id is 1 to {MAX_ID} characters, not {length}"
        )));
    }
    let mut event: CloudEvent<D> =
        serde_json::from_slice(body).map_err(|error| Refusal::Malformed(error.to_string()))?;
    // A `traceparent` that is not W3C is ignored [EXT distributed-tracing]:
    // it never reaches a cause, so it is never forwarded.
    if checked.traceparent().is_none() {
        event.extensions.remove("traceparent");
    }
    Ok(event)
}

/// Read a body as an event whose `data` follows `dataschema`.
///
/// Routes by `dataschema`, never by the sender's `type`, and refuses an event
/// without a well-formed classification.
///
/// # Errors
///
/// A [`Refusal`] naming what is wrong.
pub fn open<D: DeserializeOwned>(body: &[u8], dataschema: &str) -> Result<CloudEvent<D>, Refusal> {
    let event = read::<D>(body, &ANY)?;
    if event.dataschema.as_deref() != Some(dataschema) {
        return Err(Refusal::Schema {
            expected: dataschema.to_owned(),
            found: event.dataschema,
        });
    }
    event.classification()?;
    Ok(event)
}

/// Read a body as an event of `entry`'s type, at no less
/// than the type's classification.
///
/// # Errors
///
/// A [`Refusal`] naming what is wrong.
pub fn open_as<D: DeserializeOwned>(
    body: &[u8],
    entry: &'static EventType,
) -> Result<CloudEvent<D>, Refusal> {
    let event = read::<D>(body, &CATALOGUED)?;
    if event.dataschema.as_deref() != Some(entry.dataschema) {
        return Err(Refusal::Schema {
            expected: entry.dataschema.to_owned(),
            found: event.dataschema,
        });
    }
    if event.kind != entry.kind {
        return Err(Refusal::Type {
            expected: entry.kind,
            found: event.kind,
        });
    }
    let partitioned = event
        .extensions
        .get("partitionkey")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|key| !key.is_empty());
    if !partitioned {
        return Err(Refusal::CloudEvent(cloudevents_kit::Refusal::Invalid {
            attribute: "partitionkey".into(),
            reason: "is empty; an emob event names the aggregate it is about (CE-5)",
        }));
    }
    let stated = event.classification()?;
    let floor = entry.classification;
    let below = stated.level < floor.level;
    let unregulated = floor.personal.is_some() && stated.personal.is_none();
    if below || unregulated {
        return Err(Refusal::Classification(format!(
            "{} is at least {}{}",
            entry.kind,
            floor.level.as_str(),
            if floor.personal.is_some() {
                " under GDPR"
            } else {
                ""
            }
        )));
    }
    Ok(event)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate as events;

    fn emitter(daemon: &str) -> Emitter {
        Emitter::new(format!("https://emob.example/tenants/swm/emob/{daemon}"))
    }

    fn at() -> time::OffsetDateTime {
        time::macros::datetime!(2026-11-19 12:00 UTC)
    }

    #[test]
    fn an_event_reads_back_as_it_was_written() {
        let event = emitter("billd")
            .event(
                "A-1",
                &events::invoice::ISSUED,
                "session/S-1",
                &Cause::by(&Actor::Timer),
                at(),
                "<Invoice/>".to_owned(),
            )
            .unwrap()
            .about("invoice/A-1")
            .content_type("application/xml")
            .with_extension("invoiceurl", "https://billd.example/i/x");
        let bytes = serde_json::to_vec(&event).unwrap();
        let read: CloudEvent<String> = open_as(&bytes, &events::invoice::ISSUED).unwrap();
        assert_eq!(read, event);
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(
            json["invoiceurl"], "https://billd.example/i/x",
            "extensions are flat"
        );
        assert_eq!(
            json["dataschema"],
            "https://hupe1980.github.io/emob/schemas/events/v1/de.emob.invoice.issued.json"
        );
    }

    #[test]
    fn another_schema_is_refused_by_name() {
        let event = emitter("billd")
            .event(
                "A-1",
                &events::invoice::ISSUED,
                "session/S-1",
                &Cause::by(&Actor::Timer),
                at(),
                1,
            )
            .unwrap();
        let bytes = serde_json::to_vec(&event).unwrap();
        assert!(matches!(
            open_as::<u8>(&bytes, &events::cdr::ISSUED),
            Err(Refusal::Schema { found: Some(found), .. }) if found.ends_with("de.emob.invoice.issued.json")
        ));
    }

    #[test]
    fn a_bare_body_is_not_an_event() {
        assert!(matches!(
            open::<serde_json::Value>(br#"{"cdr":{}}"#, events::cdr::ISSUED.dataschema),
            Err(Refusal::CloudEvent(refusal)) if refusal.code() == "missing-attribute"
        ));
    }

    #[test]
    fn another_spec_version_is_refused() {
        let mut event = emitter("csmsd")
            .event(
                "A-1",
                &events::cdr::ISSUED,
                "session/S-1",
                &Cause::by(&Actor::Timer),
                at(),
                1,
            )
            .unwrap();
        event.specversion = "0.3".to_owned();
        let bytes = serde_json::to_vec(&event).unwrap();
        assert!(matches!(
            open_as::<u8>(&bytes, &events::cdr::ISSUED),
            Err(Refusal::CloudEvent(refusal)) if refusal.code() == "unsupported-version"
        ));
    }

    /// SR-108: a receiver refuses an event whose classification is missing,
    /// unknown, incomplete or below the type's.
    // 045-classified-events-erasure/SR-108
    #[test]
    fn sr_108_an_unclassified_or_downgraded_event_is_refused_by_attribute() {
        let good = serde_json::to_value(
            emitter("csmsd")
                .event(
                    "A-1",
                    &events::cdr::ISSUED,
                    "session/S-1",
                    &Cause::by(&Actor::Timer),
                    at(),
                    1,
                )
                .unwrap(),
        )
        .unwrap();
        let refused = |change: &dyn Fn(&mut serde_json::Value), why: &str| {
            let mut event = good.clone();
            change(&mut event);
            let bytes = serde_json::to_vec(&event).unwrap();
            match open_as::<u8>(&bytes, &events::cdr::ISSUED) {
                Err(Refusal::Classification(reason)) => {
                    assert!(reason.contains(why), "{reason} does not name {why}");
                }
                other => panic!("{why}: {other:?}"),
            }
        };
        refused(
            &|e| {
                e.as_object_mut().unwrap().remove("dataclassification");
            },
            "dataclassification",
        );
        refused(
            &|e| e["dataclassification"] = "secret".into(),
            "dataclassification",
        );
        refused(
            &|e| {
                e.as_object_mut().unwrap().remove("dataregulation");
            },
            "dataregulation",
        );
        refused(&|e| e["datacategory"] = "health".into(), "datacategory");
        refused(
            &|e| e["dataclassification"] = "internal".into(),
            "below confidential",
        );
        refused(
            &|e| {
                let o = e.as_object_mut().unwrap();
                o.remove("dataregulation");
                o.remove("datacategory");
            },
            "at least confidential under GDPR",
        );
    }

    /// SR-417: `dataregulation` is a list, read the way cloudevents-kit
    /// reads it; GDPR in any position is personal data.
    // 057-eichfrist-from-metering/SR-417
    #[test]
    fn sr_417_dataregulation_is_a_list() {
        let good = serde_json::to_value(
            emitter("csmsd")
                .event(
                    "A-1",
                    &events::cdr::ISSUED,
                    "session/S-1",
                    &Cause::by(&Actor::Timer),
                    at(),
                    1,
                )
                .unwrap(),
        )
        .unwrap();
        let open = |regulation: Option<&str>, category: Option<&str>| {
            let mut event = good.clone();
            let o = event.as_object_mut().unwrap();
            match regulation {
                Some(r) => o.insert("dataregulation".into(), r.into()),
                None => o.remove("dataregulation"),
            };
            match category {
                Some(c) => o.insert("datacategory".into(), c.into()),
                None => o.remove("datacategory"),
            };
            o.insert("type".into(), events::point::CHANGED.kind.into());
            o.insert(
                "dataschema".into(),
                events::point::CHANGED.dataschema.into(),
            );
            let bytes = serde_json::to_vec(&event).unwrap();
            open_as::<u8>(&bytes, &events::point::CHANGED).map(|e| e.classification())
        };
        for list in ["GDPR,ISO-27001", "ISO-27001,GDPR", " GDPR , HIPAA "] {
            let read = open(Some(list), Some("standard")).unwrap().unwrap();
            assert_eq!(read.personal, Some(Category::Standard), "{list}");
        }
        let read = open(Some("ISO-27001"), None).unwrap().unwrap();
        assert_eq!(read.personal, None);
        for bad in ["GDPR,", ",GDPR", "GD PR", ""] {
            match open(Some(bad), Some("standard")) {
                Err(Refusal::Classification(why)) => {
                    assert!(why.contains("dataregulation"), "{bad}: {why}");
                }
                other => panic!("{bad}: {other:?}"),
            }
        }
        match open(Some("ISO-27001"), Some("standard")) {
            Err(Refusal::Classification(why)) => assert!(why.contains("GDPR"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    // 045-classified-events-erasure/SR-108
    #[test]
    fn sr_108_raising_never_lowers() {
        let event = emitter("csmsd")
            .event(
                "A-1",
                &events::cdr::ISSUED,
                "session/S-1",
                &Cause::by(&Actor::Timer),
                at(),
                1,
            )
            .unwrap();
        let lowered = event.clone().raise(Level::Internal);
        assert_eq!(lowered.dataclassification.as_deref(), Some("confidential"));
        let raised = event.raise(Level::Restricted);
        assert_eq!(raised.dataclassification.as_deref(), Some("restricted"));
        assert_eq!(raised.datacategory.as_deref(), Some("standard"));
    }

    /// SR-115: an id is bounded.
    // 045-classified-events-erasure/SR-115
    #[test]
    fn sr_115_ids_are_bounded() {
        assert_eq!(
            emitter("csmsd").event(
                "x".repeat(257),
                &events::cdr::ISSUED,
                "session/S-1",
                &Cause::by(&Actor::Timer),
                at(),
                ()
            ),
            Err(Envelope::Id(257))
        );
        assert!(
            emitter("csmsd")
                .event(
                    "x".repeat(256),
                    &events::cdr::ISSUED,
                    "session/S-1",
                    &Cause::by(&Actor::Timer),
                    at(),
                    ()
                )
                .is_ok()
        );
        assert_eq!(
            emitter("csmsd").event(
                "",
                &events::cdr::ISSUED,
                "session/S-1",
                &Cause::by(&Actor::Timer),
                at(),
                ()
            ),
            Err(Envelope::Id(0))
        );
    }

    // 064-the-estate-among-others/SR-460
    #[test]
    fn sr_460_an_event_an_agent_caused_names_the_agent() {
        let agent = Actor::agent("support").unwrap();
        let event = emitter("csmsd")
            .event(
                "CDR-1",
                &events::cdr::ISSUED,
                "session/S-1",
                &Cause::by(&agent),
                at(),
                (),
            )
            .unwrap();
        assert_eq!(event.extensions["authtype"], "service_account");
        assert_eq!(event.extensions["authid"], "agent:support");
        assert_eq!("agent:support".parse::<Actor>().unwrap(), agent);
        assert!(Actor::agent("a token\n").is_err());
    }

    // 048-stack-conformance/SR-136
    #[test]
    fn sr_136_an_event_names_its_aggregate_its_chain_and_who_acted() {
        let operator = Actor::operator("leitstelle").unwrap();
        let first = emitter("csmsd")
            .event(
                "CDR-1",
                &events::cdr::ISSUED,
                "session/S-1",
                &Cause::by(&operator),
                at(),
                (),
            )
            .unwrap();
        assert_eq!(first.extensions["partitionkey"], "session/S-1");
        assert_eq!(first.extensions["correlationid"], "CDR-1");
        assert_eq!(first.extensions["authtype"], "user");
        assert_eq!(first.extensions["authid"], "operator:leitstelle");
        assert!(!first.extensions.contains_key("causationid"));

        let traceparent = "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01";
        let next = emitter("billd")
            .event(
                "R-1",
                &events::invoice::ISSUED,
                "invoice/R-1",
                &Cause::by(&Actor::Timer)
                    .after("CDR-1")
                    .traced(Some(traceparent)),
                at(),
                (),
            )
            .unwrap();
        assert_eq!(next.extensions["correlationid"], "CDR-1");
        assert_eq!(next.extensions["causationid"], "CDR-1");
        assert_eq!(next.extensions["traceparent"], traceparent);
        assert_eq!(next.extensions["authtype"], "system");
        assert_eq!(
            emitter("csmsd").event(
                "A",
                &events::cdr::ISSUED,
                "",
                &Cause::by(&Actor::Timer),
                at(),
                ()
            ),
            Err(Envelope::Partition)
        );
    }

    // 048-stack-conformance/SR-133
    // 058-afir-evidence/SR-420
    #[test]
    fn sr_133_only_a_w3c_traceparent_is_kept() {
        // A later version is read as version 00 (W3C Trace Context, section 4.3).
        for good in [
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            "01-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        ] {
            assert!(is_traceparent(good), "{good}");
        }
        for bad in [
            "x",
            "ff-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
            "00-00000000000000000000000000000000-b7ad6b7169203331-01",
            "00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-01",
        ] {
            assert!(!is_traceparent(bad), "{bad}");
        }
        let event = emitter("csmsd")
            .event(
                "A",
                &events::cdr::ISSUED,
                "session/S",
                &Cause::by(&Actor::Timer).traced(Some("x")),
                at(),
                (),
            )
            .unwrap();
        assert!(!event.extensions.contains_key("traceparent"));

        // A receiver drops one that is not W3C, so it is never forwarded.
        let mut wire = serde_json::to_value(&event).unwrap();
        wire["traceparent"] = "00-xyz".into();
        let read =
            open_as::<()>(&serde_json::to_vec(&wire).unwrap(), &events::cdr::ISSUED).unwrap();
        assert!(!read.extensions.contains_key("traceparent"));
    }

    #[test]
    fn a_receiver_refuses_another_type_and_a_missing_time_or_partition() {
        let good = serde_json::to_value(
            emitter("csmsd")
                .event(
                    "A-1",
                    &events::cdr::ISSUED,
                    "session/S-1",
                    &Cause::by(&Actor::Timer),
                    at(),
                    1,
                )
                .unwrap(),
        )
        .unwrap();
        let open = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut event = good.clone();
            change(&mut event);
            open_as::<u8>(&serde_json::to_vec(&event).unwrap(), &events::cdr::ISSUED)
        };
        assert!(open(&|_| {}).is_ok());
        assert!(matches!(
            open(&|e| e["type"] = "de.emob.cdr.received".into()),
            Err(Refusal::Type { found, .. }) if found == "de.emob.cdr.received"
        ));
        assert_eq!(
            open(&|e| {
                e.as_object_mut().unwrap().remove("time");
            }),
            Err(Refusal::CloudEvent(cloudevents_kit::Refusal::Missing {
                attribute: "time".into()
            }))
        );
        assert_eq!(
            open(&|e| {
                e.as_object_mut().unwrap().remove("partitionkey");
            }),
            Err(Refusal::CloudEvent(cloudevents_kit::Refusal::Missing {
                attribute: "partitionkey".into()
            }))
        );
    }
}
