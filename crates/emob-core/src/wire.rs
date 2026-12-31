//! How a date, a time and an instant are written when a record leaves this process.
//!
//! `time`'s derived `Serialize` writes its internal fields: an `OffsetDateTime` as a
//! nine-element array, a `Date` as `[year, ordinal]`. No partner can read that, and
//! `time` does not promise to keep it. So every date and instant in a serialisable type
//! uses this module or `time`'s own RFC 3339 support; [`date`] and [`clock`] write ISO
//! 8601. `cargo xtask check-wire` finds a field that does not.
//!
//! ```
//! # #[cfg(feature = "serde")] {
//! use emob_core::QuarterHour;
//! use time::macros::datetime;
//!
//! let quarter = QuarterHour::containing(datetime!(2026-01-02 10:07 +1));
//! assert_eq!(
//!     serde_json::to_string(&quarter)?,
//!     r#""2026-01-02T10:00:00+01:00""#,
//! );
//! # }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

// `date` — a calendar date as `YYYY-MM-DD`: ISO 8601, and what every
// regulator's own document writes. The default is `[year, ordinal]`, which is
// not a date anybody reads.
/// A calendar date as `YYYY-MM-DD`: ISO 8601.
///
/// Written by hand because `time::serde::format_description!` makes a private module,
/// which other crates could not name in `serde(with = …)`.
#[cfg(feature = "serde")]
pub mod date {
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    /// The one spelling, pinned here so no dependency chooses it.
    const FORMAT: &[time::format_description::FormatItem<'_>] =
        time::macros::format_description!("[year]-[month]-[day]");

    /// Write a date as `YYYY-MM-DD`.
    ///
    /// # Errors
    ///
    /// Whatever the serializer returns.
    pub fn serialize<S: Serializer>(value: &time::Date, serializer: S) -> Result<S::Ok, S::Error> {
        let text = value
            .format(FORMAT)
            .map_err(|e| serde::ser::Error::custom(e.to_string()))?;
        serializer.serialize_str(&text)
    }

    /// Read one back.
    ///
    /// # Errors
    ///
    /// [`serde::de::Error`] for text that is not a date in this spelling.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<time::Date, D::Error> {
        let text = <std::borrow::Cow<'_, str>>::deserialize(deserializer)?;
        time::Date::parse(&text, FORMAT).map_err(D::Error::custom)
    }

    /// The same, for an optional date.
    pub mod option {
        use serde::{Deserialize as _, Deserializer, Serializer};

        /// Write an optional date, or null.
        ///
        /// # Errors
        ///
        /// Whatever the serializer returns.
        pub fn serialize<S: Serializer>(
            value: &Option<time::Date>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                Some(date) => {
                    let text = date
                        .format(super::FORMAT)
                        .map_err(|e| serde::ser::Error::custom(e.to_string()))?;
                    serializer.serialize_some(&text)
                }
                None => serializer.serialize_none(),
            }
        }

        /// Read one back.
        ///
        /// # Errors
        ///
        /// [`serde::de::Error`] for text that is not a date in this spelling.
        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<time::Date>, D::Error> {
            use serde::de::Error as _;
            match Option::<std::borrow::Cow<'_, str>>::deserialize(deserializer)? {
                Some(text) => time::Date::parse(&text, super::FORMAT)
                    .map(Some)
                    .map_err(D::Error::custom),
                None => Ok(None),
            }
        }
    }
}

/// A time of day as `HH:MM:SS`, always with seconds, so one window has one spelling.
#[cfg(feature = "serde")]
pub mod clock {
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    /// The one spelling.
    const FORMAT: &[time::format_description::FormatItem<'_>] =
        time::macros::format_description!("[hour]:[minute]:[second]");

    /// Write a time of day as `HH:MM:SS`.
    ///
    /// # Errors
    ///
    /// Whatever the serializer returns.
    pub fn serialize<S: Serializer>(value: &time::Time, serializer: S) -> Result<S::Ok, S::Error> {
        let text = value
            .format(FORMAT)
            .map_err(|e| serde::ser::Error::custom(e.to_string()))?;
        serializer.serialize_str(&text)
    }

    /// Read one back.
    ///
    /// # Errors
    ///
    /// [`serde::de::Error`] for text that is not a time in this spelling.
    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<time::Time, D::Error> {
        let text = <std::borrow::Cow<'_, str>>::deserialize(deserializer)?;
        time::Time::parse(&text, FORMAT).map_err(D::Error::custom)
    }

    /// The same, for an optional time of day.
    pub mod option {
        use serde::{Deserialize as _, Deserializer, Serializer};

        /// Write an optional time, or null.
        ///
        /// # Errors
        ///
        /// Whatever the serializer returns.
        pub fn serialize<S: Serializer>(
            value: &Option<time::Time>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                Some(at) => {
                    let text = at
                        .format(super::FORMAT)
                        .map_err(|e| serde::ser::Error::custom(e.to_string()))?;
                    serializer.serialize_some(&text)
                }
                None => serializer.serialize_none(),
            }
        }

        /// Read one back.
        ///
        /// # Errors
        ///
        /// [`serde::de::Error`] for text that is not a time in this spelling.
        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<time::Time>, D::Error> {
            use serde::de::Error as _;
            match Option::<std::borrow::Cow<'_, str>>::deserialize(deserializer)? {
                Some(text) => time::Time::parse(&text, super::FORMAT)
                    .map(Some)
                    .map_err(D::Error::custom),
                None => Ok(None),
            }
        }
    }
}

/// A list of instants, each as RFC 3339. `time` offers this only for one instant and for
/// an option.
#[cfg(feature = "serde")]
pub mod rfc3339_list {
    use serde::{Deserialize as _, Deserializer, Serializer, ser::SerializeSeq as _};

    /// Write each instant as RFC 3339.
    ///
    /// # Errors
    ///
    /// Whatever the serializer returns.
    pub fn serialize<S: Serializer>(
        value: &[time::OffsetDateTime],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(value.len()))?;
        for at in value {
            let text = at
                .format(&time::format_description::well_known::Rfc3339)
                .map_err(|e| serde::ser::Error::custom(e.to_string()))?;
            seq.serialize_element(&text)?;
        }
        seq.end()
    }

    /// Read them back.
    ///
    /// # Errors
    ///
    /// [`serde::de::Error`] for an element that is not an RFC 3339 instant.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<time::OffsetDateTime>, D::Error> {
        use serde::de::Error as _;
        let raw = <Vec<std::borrow::Cow<'_, str>>>::deserialize(deserializer)?;
        raw.into_iter()
            .map(|text| {
                time::OffsetDateTime::parse(&text, &time::format_description::well_known::Rfc3339)
                    .map_err(D::Error::custom)
            })
            .collect()
    }
}

/// A duration as a whole number of seconds. `time::Duration` would serialise as
/// `[seconds, nanoseconds]`.
#[cfg(feature = "serde")]
pub mod duration_seconds {
    use serde::{Deserialize as _, Deserializer, Serializer};

    /// Write a duration as its whole seconds.
    ///
    /// # Errors
    ///
    /// Whatever the serializer returns.
    pub fn serialize<S: Serializer>(
        value: &time::Duration,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_i64(value.whole_seconds())
    }

    /// Read one back.
    ///
    /// # Errors
    ///
    /// Whatever the deserializer returns.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<time::Duration, D::Error> {
        i64::deserialize(deserializer).map(time::Duration::seconds)
    }

    /// The same, for an optional duration.
    pub mod option {
        use serde::{Deserialize as _, Deserializer, Serializer};

        /// Write an optional duration as whole seconds, or null.
        ///
        /// # Errors
        ///
        /// Whatever the serializer returns.
        pub fn serialize<S: Serializer>(
            value: &Option<time::Duration>,
            serializer: S,
        ) -> Result<S::Ok, S::Error> {
            match value {
                Some(duration) => serializer.serialize_some(&duration.whole_seconds()),
                None => serializer.serialize_none(),
            }
        }

        /// Read one back.
        ///
        /// # Errors
        ///
        /// Whatever the deserializer returns.
        pub fn deserialize<'de, D: Deserializer<'de>>(
            deserializer: D,
        ) -> Result<Option<time::Duration>, D::Error> {
            Ok(Option::<i64>::deserialize(deserializer)?.map(time::Duration::seconds))
        }
    }
}

/// A weekday by its English name, lower case. `[OCPI 2.3.0 §Tariff]` writes the day
/// names; `time::Weekday` would serialise as a bare integer.
#[cfg(feature = "serde")]
pub mod weekday {
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    /// The seven names, in `time::Weekday`'s own order.
    const NAMES: [(&str, time::Weekday); 7] = [
        ("monday", time::Weekday::Monday),
        ("tuesday", time::Weekday::Tuesday),
        ("wednesday", time::Weekday::Wednesday),
        ("thursday", time::Weekday::Thursday),
        ("friday", time::Weekday::Friday),
        ("saturday", time::Weekday::Saturday),
        ("sunday", time::Weekday::Sunday),
    ];

    /// Write a weekday as its name.
    ///
    /// # Errors
    ///
    /// Whatever the serializer returns.
    #[allow(
        clippy::ptr_arg,
        reason = "serde's `with` contract passes the field type by reference, and the field is a Vec"
    )]
    pub fn serialize<S: Serializer>(
        value: &Vec<time::Weekday>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let names: Vec<&str> = value
            .iter()
            .map(|day| {
                NAMES
                    .iter()
                    .find(|(_, d)| d == day)
                    .map_or("monday", |(name, _)| *name)
            })
            .collect();
        serde::Serialize::serialize(&names, serializer)
    }

    /// Read them back.
    ///
    /// # Errors
    ///
    /// [`serde::de::Error`] for a name outside the seven.
    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<time::Weekday>, D::Error> {
        Vec::<String>::deserialize(deserializer)?
            .into_iter()
            .map(|name| {
                NAMES
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&name))
                    .map(|(_, day)| *day)
                    .ok_or_else(|| D::Error::custom(format!("{name} is not a weekday")))
            })
            .collect()
    }
}

#[cfg(all(test, feature = "serde"))]
mod tests {
    #[test]
    fn a_list_of_instants_crosses_as_rfc_3339_rather_than_as_arrays() {
        // `time` has no RFC 3339 spelling for a `Vec`, so a field without `rfc3339_list`
        // would write nine-element arrays.
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        struct Sample {
            #[serde(with = "super::rfc3339_list")]
            at: Vec<time::OffsetDateTime>,
        }

        let sample = Sample {
            at: vec![
                time::macros::datetime!(2026-01-02 10:15:00 +1),
                time::macros::datetime!(2026-01-02 10:30:00 +1),
            ],
        };
        let json = serde_json::to_string(&sample).unwrap();
        assert_eq!(
            json,
            r#"{"at":["2026-01-02T10:15:00+01:00","2026-01-02T10:30:00+01:00"]}"#
        );
        assert_eq!(serde_json::from_str::<Sample>(&json).unwrap(), sample);

        // …and an empty list is an empty list rather than null.
        let none = Sample { at: Vec::new() };
        assert_eq!(serde_json::to_string(&none).unwrap(), r#"{"at":[]}"#);
    }

    use time::macros::{date, datetime, time as clock_time};

    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Sample {
        #[serde(with = "super::date")]
        on: time::Date,
        #[serde(with = "super::clock::option")]
        from: Option<time::Time>,
        #[serde(with = "super::duration_seconds")]
        lasted: time::Duration,
        #[serde(with = "super::weekday")]
        days: Vec<time::Weekday>,
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    }

    #[test]
    fn every_temporal_field_is_written_in_a_form_a_partner_can_read() {
        let sample = Sample {
            on: date!(2026 - 01 - 02),
            from: Some(clock_time!(22:00)),
            lasted: time::Duration::seconds(1800),
            days: vec![time::Weekday::Monday, time::Weekday::Sunday],
            at: datetime!(2026-01-02 10:00 +1),
        };
        let json = serde_json::to_string(&sample).unwrap();

        assert_eq!(
            json,
            concat!(
                r#"{"on":"2026-01-02","from":"22:00:00","lasted":1800,"#,
                r#""days":["monday","sunday"],"at":"2026-01-02T10:00:00+01:00"}"#,
            ),
            "a partner has to be able to read this without owning our types"
        );
        assert_eq!(serde_json::from_str::<Sample>(&json).unwrap(), sample);
    }

    #[test]
    fn an_absent_time_is_null_rather_than_an_empty_shape() {
        let sample = Sample {
            on: date!(2026 - 01 - 02),
            from: None,
            lasted: time::Duration::ZERO,
            days: Vec::new(),
            at: datetime!(2026-01-02 10:00 UTC),
        };
        let json = serde_json::to_string(&sample).unwrap();
        assert!(json.contains(r#""from":null"#), "{json}");
        assert!(json.contains(r#""at":"2026-01-02T10:00:00Z""#), "{json}");
        assert_eq!(serde_json::from_str::<Sample>(&json).unwrap(), sample);
    }

    #[test]
    fn a_name_outside_the_seven_is_refused() {
        let broken = r#"{"on":"2026-01-02","from":null,"lasted":0,"days":["funday"],"at":"2026-01-02T10:00:00Z"}"#;
        let error = serde_json::from_str::<Sample>(broken).unwrap_err();
        assert!(error.to_string().contains("not a weekday"), "{error}");
    }
}
