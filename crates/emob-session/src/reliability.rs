//! The month report: the charging success rate of one local calendar month,
//! with everything a second reader needs to recompute it (spec 018).
//!
//! # What it counts, and what it cannot
//!
//! The measure is the **observed settlement share**: of the charging outcomes
//! the estate recorded in the month, how many settled. The numerator is the
//! settled records; the denominator adds every terminal refusal tied to a
//! station and a transaction. It is not a driver success rate. A driver who
//! plugged in and never reached the backend left no record, so physical
//! coverage is always [`Coverage::physical`] `unknown`.
//!
//! External methods are named and marked unavailable with the stages the
//! estate does not observe: the interim session success of `ChargeX` needs plug-in
//! and charging-start events; VDA QMC's yellow volume needs the initialisation
//! stage. Nothing is mixed into the one figure that is published.
//!
//! # Reproducible
//!
//! The month's bounds are resolved once in the estate's zone and stated in UTC,
//! so a clock change is visible (October 2026 in `Europe/Berlin` has 745
//! hours). The counts are integers and are added before dividing, so a point
//! with one attempt does not weigh like one with ninety-nine. The figure is
//! rounded half-even to one decimal and written as a string beside its
//! fraction. The cut names the journal position the counts were folded to.
//!
//! # Safe to publish
//!
//! [`Report::public`] withholds every cell from one to [`MIN_CELL`]` - 1`, and
//! with it every value that would give that cell away by subtraction.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use emob_core::TimeZone;
use time::{Date, OffsetDateTime};

use crate::success::{Cause, Daily, Rate};

/// The method this report computes, with its edition.
pub const METHOD: &str = "observed-settlement-share/1";

/// The disclosure policy a public projection applies, with its edition.
pub const POLICY: &str = "min-cell-5/1";

/// The smallest nonzero count a public projection shows.
pub const MIN_CELL: u64 = 5;

/// One calendar month, `YYYY-MM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    first: Date,
}

/// A month that is not `YYYY-MM`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a month: write YYYY-MM")]
pub struct BadMonth(pub String);

impl Month {
    /// The month `month` of `year`.
    ///
    /// # Errors
    ///
    /// When `year` is out of `time`'s range.
    pub fn new(year: i32, month: time::Month) -> Result<Self, BadMonth> {
        Date::from_calendar_date(year, month, 1)
            .map(|first| Self { first })
            .map_err(|_| BadMonth(format!("{year}-{:02}", u8::from(month))))
    }

    /// The month `day` falls in.
    #[must_use]
    pub fn of(day: Date) -> Self {
        Self {
            first: day.replace_day(1).unwrap_or(day),
        }
    }

    /// Its first day.
    #[must_use]
    pub const fn first(self) -> Date {
        self.first
    }

    /// Its last day.
    #[must_use]
    pub fn last(self) -> Date {
        self.next().first.previous_day().unwrap_or(self.first)
    }

    /// The month after it.
    #[must_use]
    pub fn next(self) -> Self {
        let (year, month) = match self.first.month() {
            time::Month::December => (self.first.year() + 1, time::Month::January),
            other => (self.first.year(), other.next()),
        };
        Self::new(year, month).unwrap_or(self)
    }

    /// The month before it.
    #[must_use]
    pub fn previous(self) -> Self {
        Self::of(self.first.previous_day().unwrap_or(self.first))
    }

    /// The half-open span of instants the month covers in `zone`, in UTC.
    #[must_use]
    pub fn bounds(self, zone: &TimeZone) -> (OffsetDateTime, OffsetDateTime) {
        let start = |day: Date| {
            zone.instant_at(day, time::Time::MIDNIGHT)
                .unwrap_or_else(|| day.midnight().assume_utc())
                .to_offset(time::UtcOffset::UTC)
        };
        (start(self.first), start(self.next().first))
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}",
            self.first.year(),
            u8::from(self.first.month())
        )
    }
}

impl FromStr for Month {
    type Err = BadMonth;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let bad = || BadMonth(text.to_owned());
        let (year, month) = text.split_once('-').ok_or_else(bad)?;
        if year.len() != 4 || month.len() != 2 {
            return Err(bad());
        }
        let year: i32 = year.parse().map_err(|_| bad())?;
        let month: u8 = month.parse().map_err(|_| bad())?;
        let month = time::Month::try_from(month).map_err(|_| bad())?;
        Self::new(year, month).map_err(|_| bad())
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Month {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Month {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// The journal prefix the counts were folded from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Cut {
    /// The last record folded.
    pub position: u64,
    /// Its digest.
    pub hash: String,
}

/// Why a month has no figure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Unavailable {
    /// No outcome was recorded: a zero denominator.
    NoOutcome,
    /// The month starts before the retained daily counts.
    BeforeRetention,
    /// The month has not begun.
    NotBegun,
}

/// What the counts can and cannot speak for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Coverage {
    /// Days of the month with at least one recorded outcome.
    pub days_with_outcomes: u32,
    /// Days in the month.
    pub days: u32,
    /// Whether the month had ended at the cut.
    pub closed: bool,
    /// Whether every attempt reached the backend: never known from the
    /// journal alone.
    pub physical: &'static str,
}

/// A method this report does not compute, and the stages it would need.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct External {
    /// The method and its edition.
    pub method: &'static str,
    /// The stages the estate does not observe.
    pub missing: &'static [&'static str],
}

/// The methods named and not computed.
pub const EXTERNAL: [External; 2] = [
    External {
        method: "chargex-interim-session-success/2024-06",
        missing: &["plug-in", "charging-start"],
    },
    External {
        method: "vda-qmc-yellow-volume/2026-10-draft",
        missing: &["initialisation"],
    },
];

/// One point's month.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Point {
    /// Its OCPP identity.
    pub point: String,
    /// Its counts.
    pub rate: Rate,
    /// Its percent, one decimal, when it has a denominator.
    pub percent: Option<String>,
}

/// The staff report of one month.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Report {
    /// The month.
    pub month: Month,
    /// The zone its days are read in.
    pub zone: String,
    /// [`METHOD`].
    pub method: &'static str,
    /// The first instant, UTC.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub from: OffsetDateTime,
    /// The first instant after it, UTC.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub to: OffsetDateTime,
    /// Hours between the two: 743, 744 or 745 around a clock change.
    pub hours: i64,
    /// The journal prefix counted.
    pub cut: Cut,
    /// The estate's counts: settled, attempted, failures by cause.
    pub estate: Rate,
    /// The estate's percent, one decimal, half-even.
    pub percent: Option<String>,
    /// Why there is no percent.
    pub unavailable: Option<Unavailable>,
    /// Every point with an outcome, by identity.
    pub points: Vec<Point>,
    /// What the counts speak for.
    pub coverage: Coverage,
    /// Methods named and not computed.
    pub external: [External; 2],
}

impl Report {
    /// The report of `month` from `daily`, read in `zone`, folded to `cut`,
    /// asked at `now`.
    #[must_use]
    pub fn of(daily: &Daily, month: Month, zone: &TimeZone, cut: Cut, now: OffsetDateTime) -> Self {
        let (from, to) = month.bounds(zone);
        let tally = daily.window(month.first(), month.last());
        let days_with_outcomes = (0..=u32::from(month.last().day()))
            .filter_map(|d| month.first().replace_day(u8::try_from(d).ok()?).ok())
            .filter(|day| daily.on(*day).is_some_and(|t| t.estate.attempted > 0))
            .count();
        let unavailable = if now < from {
            Some(Unavailable::NotBegun)
        } else if daily
            .retained_from()
            .is_some_and(|kept| month.first() < kept)
        {
            Some(Unavailable::BeforeRetention)
        } else if tally.estate.attempted == 0 {
            Some(Unavailable::NoOutcome)
        } else {
            None
        };
        let points = tally
            .points
            .iter()
            .map(|(point, rate)| Point {
                point: point.clone(),
                percent: shown(rate),
                rate: rate.clone(),
            })
            .collect();
        Self {
            month,
            zone: zone.name().to_owned(),
            method: METHOD,
            from,
            to,
            hours: (to - from).whole_hours(),
            cut,
            percent: unavailable
                .is_none()
                .then(|| shown(&tally.estate))
                .flatten(),
            estate: tally.estate,
            unavailable,
            points,
            coverage: Coverage {
                days_with_outcomes: u32::try_from(days_with_outcomes).unwrap_or(u32::MAX),
                days: u32::from(month.last().day()),
                closed: now >= to,
                physical: "unknown",
            },
            external: EXTERNAL,
        }
    }

    /// The projection a member of the public may read: the estate only, no
    /// point, no cut, and no cell below [`MIN_CELL`] or one it could be
    /// subtracted from.
    #[must_use]
    pub fn public(&self) -> Public {
        let estate = &self.estate;
        let small = |n: u64| (1..MIN_CELL).contains(&n);
        let failed = estate.attempted - estate.billed;
        let mut public = Public {
            month: self.month,
            zone: self.zone.clone(),
            method: METHOD,
            policy: POLICY,
            from: self.from,
            to: self.to,
            hours: self.hours,
            attempted: Some(estate.attempted),
            billed: Some(estate.billed),
            failed: Some(failed),
            percent: self.percent.clone(),
            causes: Some(
                Cause::ALL
                    .iter()
                    .map(|cause| (*cause, estate.failed_by(*cause)))
                    .collect(),
            ),
            unavailable: self.unavailable,
            withheld: None,
        };
        if small(estate.attempted) {
            public.withhold(Withheld::FewAttempts);
            public.attempted = None;
        } else if small(estate.billed) || small(failed) {
            public.withhold(Withheld::SmallOutcome);
        } else if Cause::ALL
            .iter()
            .any(|cause| small(estate.failed_by(*cause)))
        {
            public.causes = None;
            public.withheld = Some(Withheld::SmallCause);
        }
        public
    }
}

/// The figure as text, when there is one.
fn shown(rate: &Rate) -> Option<String> {
    rate.percent().map(|p| format!("{p:.1}"))
}

/// Why a public projection shows less than the staff report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Withheld {
    /// Fewer than [`MIN_CELL`] attempts: nothing but the month is shown.
    FewAttempts,
    /// Fewer than [`MIN_CELL`] settled or failed: only the attempts are shown.
    SmallOutcome,
    /// A cause with fewer than [`MIN_CELL`]: no cause is shown.
    SmallCause,
}

/// What a member of the public reads about one month.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Public {
    /// The month.
    pub month: Month,
    /// The zone its days are read in.
    pub zone: String,
    /// [`METHOD`].
    #[cfg_attr(feature = "serde", serde(skip_deserializing, default = "method"))]
    pub method: &'static str,
    /// [`POLICY`].
    #[cfg_attr(feature = "serde", serde(skip_deserializing, default = "policy"))]
    pub policy: &'static str,
    /// The first instant, UTC.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub from: OffsetDateTime,
    /// The first instant after it, UTC.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub to: OffsetDateTime,
    /// Hours between the two.
    pub hours: i64,
    /// Outcomes recorded, unless withheld.
    pub attempted: Option<u64>,
    /// Settled, unless withheld.
    pub billed: Option<u64>,
    /// Not settled, unless withheld.
    pub failed: Option<u64>,
    /// The percent, one decimal, unless withheld or unavailable.
    pub percent: Option<String>,
    /// Failures by cause, unless withheld.
    pub causes: Option<BTreeMap<Cause, u64>>,
    /// Why there is no percent.
    pub unavailable: Option<Unavailable>,
    /// What was withheld, and why.
    pub withheld: Option<Withheld>,
}

#[cfg(feature = "serde")]
const fn method() -> &'static str {
    METHOD
}

#[cfg(feature = "serde")]
const fn policy() -> &'static str {
    POLICY
}

impl Public {
    fn withhold(&mut self, why: Withheld) {
        self.billed = None;
        self.failed = None;
        self.percent = None;
        self.causes = None;
        self.withheld = Some(why);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::success::Ending;
    use time::macros::{date, datetime};

    fn berlin() -> TimeZone {
        TimeZone::new("Europe/Berlin").unwrap()
    }

    fn cut() -> Cut {
        Cut {
            position: 7,
            hash: "abc".into(),
        }
    }

    #[test]
    fn a_month_is_written_and_read_as_yyyy_mm() {
        let october: Month = "2026-10".parse().unwrap();
        assert_eq!(october.to_string(), "2026-10");
        assert_eq!(october.last(), date!(2026 - 10 - 31));
        assert_eq!(october.next().to_string(), "2026-11");
        assert_eq!(
            "2026-12".parse::<Month>().unwrap().next().to_string(),
            "2027-01"
        );
        assert_eq!(october.previous().to_string(), "2026-09");
        for bad in ["2026-13", "2026-1", "26-10", "2026/10", "", "2026-00"] {
            assert!(bad.parse::<Month>().is_err(), "{bad}");
        }
    }

    // 018-a-reliability-report/SR-030
    #[test]
    fn october_2026_in_berlin_has_745_hours_and_its_bounds_are_stated_in_utc() {
        let (from, to) = "2026-10".parse::<Month>().unwrap().bounds(&berlin());
        assert_eq!(from, datetime!(2026-09-30 22:00 UTC));
        assert_eq!(to, datetime!(2026-10-31 23:00 UTC));
        assert_eq!((to - from).whole_hours(), 745);
    }

    /// The quickstart fixture: point A 1 of 1, point B 89 of 99.
    fn october() -> Daily {
        let mut daily = Daily::default();
        daily.record(date!(2026 - 10 - 01), "A", Ending::Billed);
        for n in 0..99 {
            let ending = if n < 89 {
                Ending::Billed
            } else if n < 95 {
                Ending::Failed(Cause::Evidence)
            } else {
                Ending::Failed(Cause::Authorisation)
            };
            daily.record(date!(2026 - 10 - 25), "B", ending);
        }
        daily
    }

    // 018-a-reliability-report/SR-030
    #[test]
    fn the_estate_figure_adds_counts_before_dividing_and_a_late_refusal_revises_it() {
        let now = datetime!(2026-11-02 12:00 UTC);
        let month = "2026-10".parse().unwrap();
        let mut daily = october();
        let report = Report::of(&daily, month, &berlin(), cut(), now);
        assert_eq!((report.estate.billed, report.estate.attempted), (90, 100));
        assert_eq!(
            report.percent.as_deref(),
            Some("90.0"),
            "not (100 + 89.9) / 2"
        );
        assert_eq!(report.coverage.days_with_outcomes, 2);
        assert_eq!(report.coverage.days, 31);
        assert!(report.coverage.closed);
        assert_eq!(report.points[0].percent.as_deref(), Some("100.0"));

        daily.record(
            date!(2026 - 10 - 31),
            "B",
            Ending::Failed(Cause::StationFault),
        );
        let revised = Report::of(&daily, month, &berlin(), cut(), now);
        assert_eq!(revised.percent.as_deref(), Some("89.1"), "90 / 101");
        assert_eq!(
            Report::of(&october(), month, &berlin(), cut(), now),
            report,
            "replay"
        );
    }

    #[test]
    fn an_empty_month_has_no_figure_and_says_why() {
        let now = datetime!(2026-12-02 12:00 UTC);
        let report = Report::of(
            &october(),
            "2026-11".parse().unwrap(),
            &berlin(),
            cut(),
            now,
        );
        assert_eq!(report.unavailable, Some(Unavailable::NoOutcome));
        assert_eq!(report.percent, None);
        let early = Report::of(
            &october(),
            "2027-01".parse().unwrap(),
            &berlin(),
            cut(),
            now,
        );
        assert_eq!(early.unavailable, Some(Unavailable::NotBegun));
        let mut late = october();
        late.record(date!(2028 - 01 - 01), "A", Ending::Billed);
        let old = Report::of(&late, "2026-10".parse().unwrap(), &berlin(), cut(), now);
        assert_eq!(old.unavailable, Some(Unavailable::BeforeRetention));
        assert!(
            !Report::of(
                &october(),
                "2026-12".parse().unwrap(),
                &berlin(),
                cut(),
                now
            )
            .coverage
            .closed
        );
    }

    // 018-a-reliability-report/SR-031
    #[test]
    fn a_public_month_withholds_a_small_cell_and_every_value_that_would_reveal_it() {
        let now = datetime!(2026-11-02 12:00 UTC);
        let month = "2026-10".parse().unwrap();
        let report = |entries: &[(u64, Ending)]| {
            let mut daily = Daily::default();
            for (n, ending) in entries {
                for _ in 0..*n {
                    daily.record(date!(2026 - 10 - 10), "A", *ending);
                }
            }
            Report::of(&daily, month, &berlin(), cut(), now).public()
        };
        // 1 failure in 20: the failure is the small cell.
        let sparse = report(&[(19, Ending::Billed), (1, Ending::Failed(Cause::Evidence))]);
        assert_eq!(sparse.withheld, Some(Withheld::SmallOutcome));
        assert_eq!(sparse.attempted, Some(20));
        assert_eq!(
            (sparse.billed, sparse.failed, sparse.percent.as_ref()),
            (None, None, None)
        );
        assert!(sparse.causes.is_none());

        // Ten failures, one of them a fault: no cause is shown, the rest is.
        let cause = report(&[
            (90, Ending::Billed),
            (9, Ending::Failed(Cause::Evidence)),
            (1, Ending::Failed(Cause::StationFault)),
        ]);
        assert_eq!(cause.withheld, Some(Withheld::SmallCause));
        assert_eq!(cause.percent.as_deref(), Some("90.0"));
        assert!(cause.causes.is_none());

        let few = report(&[(3, Ending::Billed)]);
        assert_eq!(few.withheld, Some(Withheld::FewAttempts));
        assert_eq!(few.attempted, None);

        let clean = report(&[(90, Ending::Billed), (10, Ending::Failed(Cause::Evidence))]);
        assert_eq!(clean.withheld, None);
        assert_eq!(clean.causes.unwrap()[&Cause::Evidence], 10);
    }
}
