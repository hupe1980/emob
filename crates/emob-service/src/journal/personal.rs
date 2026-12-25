//! A value that names a person, kept in the journal's spool rather than in the record.
//!
//! A fact field typed [`Personal`] serialises as `{"$personal": {...}}`. The
//! [`super::Store`] finds those nodes on append, moves the values into one spool
//! entry per person and record — sealed under the daemon's data key — and leaves
//! the entry's salted reference and the person's blinded tag in their place. On
//! read it puts them back, or `null` where the entry was erased, which a
//! `Personal` reads as [`Personal::Erased`]: a fold keeps going without the bytes.

use core::fmt;

use serde::de::{Deserialize, Deserializer};
use serde::ser::{Serialize, Serializer};
use serde_json::{Map, Value, json};

use super::Index;
use crate::vault::{DataKey, Sealed};

/// The key that marks a personal node.
pub(super) const MARK: &str = "$personal";

/// The AEAD purpose of a spool entry.
const PURPOSE: &str = "journal/personal";

/// A value that names or identifies a person.
#[derive(Clone, PartialEq, Eq)]
pub enum Personal<T> {
    /// The value, the person it is about and how long the law keeps it.
    Held {
        /// The person's reference (an eMAID, an agreement, a card UID): what
        /// an erasure names.
        subject: String,
        /// The last day it must be kept; erased after it. `None` keeps it until
        /// an erasure names the subject.
        until: Option<time::Date>,
        /// The value.
        value: T,
    },
    /// Erased: by a request, or because its retention ended.
    Erased,
}

impl<T> fmt::Debug for Personal<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Held { .. } => f.write_str("Personal(…)"),
            Self::Erased => f.write_str("Personal(erased)"),
        }
    }
}

impl<T> Personal<T> {
    /// `value`, about `subject`, kept until an erasure names the subject.
    pub fn new(subject: impl Into<String>, value: T) -> Self {
        Self::Held {
            subject: subject.into(),
            until: None,
            value,
        }
    }

    /// Kept no longer than `date`.
    #[must_use]
    pub fn until(self, date: time::Date) -> Self {
        match self {
            Self::Held { subject, value, .. } => Self::Held {
                subject,
                until: Some(date),
                value,
            },
            Self::Erased => Self::Erased,
        }
    }

    /// The value, unless it was erased.
    pub const fn value(&self) -> Option<&T> {
        match self {
            Self::Held { value, .. } => Some(value),
            Self::Erased => None,
        }
    }

    /// The value, unless it was erased.
    pub fn into_value(self) -> Option<T> {
        match self {
            Self::Held { value, .. } => Some(value),
            Self::Erased => None,
        }
    }

    /// Whether it was erased.
    pub const fn is_erased(&self) -> bool {
        matches!(self, Self::Erased)
    }

    /// The person it is about, unless it was erased.
    pub fn subject(&self) -> Option<&str> {
        match self {
            Self::Held { subject, .. } => Some(subject),
            Self::Erased => None,
        }
    }
}

impl<T: Serialize> Serialize for Personal<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Node<'a, T> {
            subject: &'a str,
            until: Option<String>,
            value: &'a T,
        }
        #[derive(serde::Serialize)]
        struct Wrapped<'a, T> {
            #[serde(rename = "$personal")]
            personal: Option<Node<'a, T>>,
        }
        let personal = match self {
            Self::Held {
                subject,
                until,
                value,
            } => Some(Node {
                subject,
                until: until.map(|d| d.to_string()),
                value,
            }),
            Self::Erased => None,
        };
        Wrapped { personal }.serialize(serializer)
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Personal<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Node<T> {
            subject: String,
            until: Option<String>,
            value: T,
        }
        #[derive(serde::Deserialize)]
        struct Wrapped<T> {
            #[serde(rename = "$personal")]
            personal: Option<Node<T>>,
        }
        let wrapped = Wrapped::<T>::deserialize(deserializer)?;
        Ok(match wrapped.personal {
            None => Self::Erased,
            Some(node) => Self::Held {
                subject: node.subject,
                until: node
                    .until
                    .map(|d| parse_date(&d))
                    .transpose()
                    .map_err(serde::de::Error::custom)?,
                value: node.value,
            },
        })
    }
}

/// A `String` field kept in the spool for its retention, empty once erased.
///
/// For bytes that name a person but belong to no single one an erasure could
/// name, such as an encoded event body:
/// `#[serde(with = "emob_service::journal::kept")]`.
pub mod kept {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::Personal;

    /// Serialise as a personal value about nobody in particular.
    ///
    /// # Errors
    ///
    /// The serializer's.
    pub fn serialize<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
        Personal::new("", value).serialize(serializer)
    }

    /// The value, or empty when it was erased.
    ///
    /// # Errors
    ///
    /// When it is neither a personal value nor erased.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
        Ok(Personal::<String>::deserialize(deserializer)?
            .into_value()
            .unwrap_or_default())
    }
}

fn parse_date(text: &str) -> Result<time::Date, String> {
    time::Date::parse(text, &time::format_description::well_known::Iso8601::DATE)
        .map_err(|error| format!("{text:?} is not a date: {error}"))
}

/// A person's blinded tag: what an erasure is matched on, and all a record
/// keeps of who it is about.
pub(super) fn tag(key: &DataKey, subject: &str) -> String {
    key.digest("journal/personal-subject", subject.as_bytes())
        .hex()
        .to_owned()
}

/// Visit every personal node of `value`, in order, mutably.
fn visit(value: &mut Value, f: &mut impl FnMut(&mut Map<String, Value>)) {
    match value {
        Value::Object(map) if map.len() == 1 && map.contains_key(MARK) => f(map),
        Value::Object(map) => map.values_mut().for_each(|v| visit(v, f)),
        Value::Array(items) => items.iter_mut().for_each(|v| visit(v, f)),
        _ => {}
    }
}

/// Move the held values of `value` into the spool: one entry per subject.
pub(super) fn spool(
    value: &mut Value,
    key: &DataKey,
    default_until: Option<time::Date>,
    mut put: impl FnMut(&[u8]) -> Result<factlog::SpoolRef, factlog::Error>,
    index: &mut Index,
) -> Result<(), factlog::Error> {
    // First pass: group the held values by subject, in order.
    let mut groups: Vec<(String, Option<String>, Vec<Value>)> = Vec::new();
    visit(value, &mut |node| {
        let Some(Value::Object(held)) = node.get(MARK) else {
            return;
        };
        let subject = held
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let until = held
            .get("until")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| default_until.map(|d| d.to_string()));
        let value = held.get("value").cloned().unwrap_or(Value::Null);
        match groups
            .iter_mut()
            .find(|(s, u, _)| *s == subject && *u == until)
        {
            Some((_, _, values)) => values.push(json!({ "subject": subject, "value": value })),
            None => groups.push((
                subject.clone(),
                until,
                vec![json!({ "subject": subject, "value": value })],
            )),
        }
    });
    let mut placed = Vec::with_capacity(groups.len());
    for (subject, until, values) in &groups {
        let plain = serde_json::to_vec(values).map_err(factlog::Error::Json)?;
        let sealed =
            serde_json::to_vec(&key.seal(PURPOSE, &plain)).map_err(factlog::Error::Json)?;
        let at = put(&sealed)?;
        let tag = tag(key, subject);
        index.add(&tag, until.as_deref().and_then(|d| parse_date(d).ok()), at);
        placed.push((subject.clone(), until.clone(), at, tag, 0_usize));
    }
    // Second pass: replace each held value with its place in the spool.
    visit(value, &mut |node| {
        let Some(Value::Object(held)) = node.get(MARK) else {
            return;
        };
        let subject = held
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or_default();
        // The group it was put in: its own date, else the journal's retention.
        let until = held
            .get("until")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| default_until.map(|d| d.to_string()));
        let Some((_, until, at, tag, next)) = placed
            .iter_mut()
            .find(|(s, u, ..)| s == subject && *u == until)
        else {
            return;
        };
        let place = json!({ "ref": at.to_string(), "tag": tag, "until": until, "i": *next });
        *next += 1;
        node.insert(MARK.to_owned(), place);
    });
    Ok(())
}

/// Put the spooled values of `value` back, or `null` where they were erased.
pub(super) fn unspool(
    value: &mut Value,
    key: Option<&DataKey>,
    mut get: impl FnMut(&factlog::SpoolRef) -> Result<Option<Vec<u8>>, factlog::Error>,
    index: &mut Index,
) -> Result<(), factlog::Error> {
    let mut entries: std::collections::HashMap<factlog::SpoolRef, Option<Vec<Value>>> =
        std::collections::HashMap::new();
    let mut failed = None;
    visit(value, &mut |node| {
        if failed.is_some() {
            return;
        }
        let Some(Value::Object(place)) = node.get(MARK) else {
            return;
        };
        let Some(at) = place
            .get("ref")
            .and_then(Value::as_str)
            .and_then(|r| r.parse::<factlog::SpoolRef>().ok())
        else {
            return;
        };
        let tag = place
            .get("tag")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let until = place
            .get("until")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let i = place
            .get("i")
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .unwrap_or_default();
        if let std::collections::hash_map::Entry::Vacant(slot) = entries.entry(at) {
            // Without the key the entry cannot be read: a copy without it reads
            // as erased, never as an error.
            let read = key.map_or(Ok(None), |key| read(key, &at, &mut get));
            match read {
                Ok(entry) => {
                    if entry.is_some() {
                        index.add(&tag, until.as_deref().and_then(|d| parse_date(d).ok()), at);
                    }
                    slot.insert(entry);
                }
                Err(error) => {
                    failed = Some(error);
                    return;
                }
            }
        }
        let held = entries
            .get(&at)
            .and_then(Option::as_ref)
            .and_then(|values| values.get(i))
            .map(|held| {
                json!({
                    "subject": held.get("subject").cloned().unwrap_or(Value::Null),
                    "until": until,
                    "value": held.get("value").cloned().unwrap_or(Value::Null),
                })
            });
        node.insert(MARK.to_owned(), held.unwrap_or(Value::Null));
    });
    failed.map_or(Ok(()), Err)
}

/// One spool entry, opened; `None` when it was erased.
fn read(
    key: &DataKey,
    at: &factlog::SpoolRef,
    get: &mut impl FnMut(&factlog::SpoolRef) -> Result<Option<Vec<u8>>, factlog::Error>,
) -> Result<Option<Vec<Value>>, factlog::Error> {
    let Some(bytes) = get(at)? else {
        return Ok(None);
    };
    let sealed: Sealed = serde_json::from_slice(&bytes).map_err(factlog::Error::Json)?;
    let plain = key
        .open(PURPOSE, &sealed)
        .map_err(|_| factlog::Error::SpoolCorrupt(*at))?;
    serde_json::from_slice(&plain)
        .map(Some)
        .map_err(factlog::Error::Json)
}
