//! What a notification refuses, and the fix beside it.

use std::fmt;

use thiserror::Error;

/// Why a public charge point's kilowatt-hours do not reach the notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum PointGap {
    /// Not publicly accessible: `[38k §6]` does not apply.
    NotPublic,
    /// Outside the German electricity-tax territory `[38k §5(1)]`.
    OutsideGermany,
    /// The EVSE-ID names another operator `[38k §5(2)]`.
    OtherOperator,
    /// The commissioning notice is not on record `[LSV26 §4(1)]`.
    NotNotified,
    /// The register's id for the point is not on record: a mandatory column.
    NoRegisterId,
    /// Neither published in the register nor consented to `[38k §6(3) Nr. 1]`.
    NotPublished,
    /// The conformity declaration is not signed `[38k §6(3) Nr. 2, §6(4)]`.
    NoConformityDeclaration,
    /// No operator code from the ID registration organisation
    /// `[38k §6(3) Nr. 3]`.
    NoOperatorCode,
    /// A further identifier the authority announced is missing
    /// `[38k §6(3) Nr. 4]`.
    NoFurtherIdentifier,
    /// Part of the address is missing: mandatory columns.
    NoAddress,
    /// More electricity is stated from the plant than the meter measured.
    DirectExceedsMeasured,
    /// No emission value is known for the plant's source in this year.
    NoSourceValue,
}

impl PointGap {
    /// What to do about it.
    #[must_use]
    pub const fn fix(self) -> &'static str {
        match self {
            Self::NotPublic => {
                "not publicly accessible: count the vehicles charging here under `[38k §7]`"
            }
            Self::OutsideGermany => "outside Germany: nothing to do",
            Self::OtherOperator => "the EVSE-ID names another operator, who files for it",
            Self::NotNotified => {
                "notify the point to the Bundesnetzagentur and record the date of the notice"
            }
            Self::NoRegisterId => "record the id the Bundesnetzagentur gave the point",
            Self::NotPublished => {
                "consent to the publication in the Bundesnetzagentur's register and record it"
            }
            Self::NoConformityDeclaration => {
                "sign the authority's declaration on calibrated metering and record its date"
            }
            Self::NoOperatorCode => {
                "obtain an EVSE operator id from Energie Codes und Services GmbH and record it"
            }
            Self::NoFurtherIdentifier => "record the further identifier the authority announced",
            Self::NoAddress => "complete street, house number, postal code and city",
            Self::NoSourceValue => {
                "state the year's emission value of this source with its Bundesanzeiger notice"
            }
            Self::DirectExceedsMeasured => {
                "correct the energy from the plant: it is more than the meter measured"
            }
        }
    }
}

impl fmt::Display for PointGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.fix())
    }
}

/// Why a vehicle does not reach the notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum VehicleGap {
    /// Registered only after the obligation year.
    RegisteredLater,
    /// The copy of the registration certificate is over a year old
    /// `[38k §7(2) S. 3]`.
    CopyOutdated,
    /// The holder's data was erased.
    Erased,
}

impl VehicleGap {
    /// What to do about it.
    #[must_use]
    pub const fn fix(self) -> &'static str {
        match self {
            Self::RegisteredLater => "registered after this year: it counts from the next one",
            Self::CopyOutdated => "file a copy of the current registration certificate",
            Self::Erased => "the holder's data was erased: record the vehicle again",
        }
    }
}

impl fmt::Display for VehicleGap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.fix())
    }
}

/// Everything that stops a notification or one of its lines.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThgError {
    /// A year before the counting factor `[38k §5(3)]`.
    #[error("obligation year {year} has no counting factor `[38k §5(3)]`; the first is {first}")]
    YearNotCounted {
        /// The year asked about.
        year: i32,
        /// The first year with a factor.
        first: i32,
    },

    /// A year without an announcement.
    #[error(
        "no {what} is known for obligation year {year}: state it with its Bundesanzeiger notice"
    )]
    NotAnnounced {
        /// What is missing.
        what: &'static str,
        /// The year asked about.
        year: i32,
    },

    /// An announced value that cannot be one.
    #[error("{what} cannot be {value}")]
    Implausible {
        /// Which value.
        what: &'static str,
        /// What was stated.
        value: String,
    },

    /// A point that does not count, with every reason.
    #[error("{evse_id} does not count: {}", join(gaps))]
    PointRefused {
        /// The point.
        evse_id: String,
        /// Every condition it misses.
        gaps: Vec<PointGap>,
    },

    /// A second line for one point `[38k §8(1) S. 3]`.
    #[error("{evse_id} is already in this notification `[38k §8(1) S. 3]`")]
    PointTwice {
        /// The point.
        evse_id: String,
    },

    /// A vehicle that does not count, with every reason.
    #[error("{reference} does not count: {}", join(gaps))]
    VehicleRefused {
        /// The filer's reference.
        reference: String,
        /// Every condition it misses.
        gaps: Vec<VehicleGap>,
    },

    /// A second line for one vehicle `[38k §7(4) S. 2]`.
    #[error("{reference} is already in this notification `[38k §7(4) S. 2]`")]
    VehicleTwice {
        /// The filer's reference.
        reference: String,
    },

    /// A vehicle identification number that is not one.
    #[error("a vehicle identification number has 17 letters and digits, without I, O and Q")]
    NotAVin,

    /// A check digit that is not one.
    #[error("the check digit (field 3) is one digit, X or -")]
    NotACheckDigit,

    /// Nothing countable.
    #[error("nothing to notify: no line counts")]
    NothingToReport,
}

fn join<T: fmt::Display>(gaps: &[T]) -> String {
    gaps.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}
