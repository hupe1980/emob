//! Splitting a session across quarter hours, exactly.
//!
//! Under pass-through charging (NZR-EMob, Modell 2) the operator assigns each
//! quarter hour's energy to the balance group of the driver's supplier
//! `[A6 §IV.1]`, so the slots must add up to the session.
//!
//! The split computes the cumulative energy at each boundary once and takes
//! differences:
//!
//! ```text
//! slot[i] = cumulative(boundary[i+1]) − cumulative(boundary[i])
//! ```
//!
//! Every interior boundary appears once positive and once negative, so the sum
//! is the session total whatever a boundary was rounded to.
//!
//! # Cuts and idle time
//!
//! [`into_periods`] also cuts at the session's state changes, because time
//! connected and not charging has a price of its own `[AFIR Art. 5(4)]`. It
//! holds the register flat across idle intervals and spreads a gap's energy
//! over the charging time. If a gap has no charging time and the register moved
//! anyway, it draws a line across the whole gap and leaves the contradiction
//! for the CDR builder to report. [`Session::split`] passes both from the
//! session's history.
//!
//! [`Session::split`]: crate::Session::split
//!
//! # Provenance
//!
//! A boundary on a `Sample.Clock` reading is [`Provenance::Measured`]. Between
//! two readings it is [`Provenance::Interpolated`] at constant power, which a
//! tapering charge does not keep.
//!
//! # Clock changes
//!
//! Every civil UTC offset is a whole number of quarter hours, so a UTC boundary
//! is a local one. Days with 92 or 100 slots need no special case.

use emob_core::{Direction, Energy, QuarterHour, apportion};
use rust_decimal::Decimal;

use crate::meter::{MeterSeries, ReadingContext};

/// Where a number came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Provenance {
    /// A meter reading landed on this instant.
    Measured,
    /// The register was held at a measured value across an interval in which
    /// the session says nothing flowed.
    ///
    /// Exact, but on the word of the state machine and not of a second reading.
    Held,
    /// Derived by assuming constant power between two readings.
    ///
    /// A tapering charge draws less at the end of a gap, so this gives too much
    /// to the later side. `AlignedDataInterval = 900` avoids it.
    Interpolated,
}

impl Provenance {
    /// The weaker of two provenances — what a slot inherits from its two
    /// boundaries.
    #[must_use]
    pub const fn weaker(self, other: Self) -> Self {
        match (self, other) {
            (Self::Measured, Self::Measured) => Self::Measured,
            (Self::Interpolated, _) | (_, Self::Interpolated) => Self::Interpolated,
            _ => Self::Held,
        }
    }

    /// Whether the number is exact: measured, or held at a measurement.
    #[must_use]
    pub const fn is_exact(self) -> bool {
        !matches!(self, Self::Interpolated)
    }

    /// The provenance of a boundary whose value was carried unchanged from a
    /// reading: a held measurement, or an interpolation that was already one.
    const fn held_from(reading: Self) -> Self {
        match reading {
            Self::Measured | Self::Held => Self::Held,
            Self::Interpolated => Self::Interpolated,
        }
    }
}

/// One slice of a session, inside one quarter hour.
///
/// A session measured from 10:07 has its first slot in the quarter hour that
/// begins at 10:00 `[A6 §IV.1]`, while `from` is 10:07. A quarter hour holds
/// several slots when a cut falls inside it; [`SessionSplit::market_series`]
/// sums them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Slot {
    /// Which quarter hour this energy settles in.
    pub quarter_hour: QuarterHour,
    /// The first instant the readings cover inside that quarter hour: its
    /// start, the first reading or a cut.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub from: time::OffsetDateTime,
    /// The last instant they cover: its end, the last reading or a cut.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub to: time::OffsetDateTime,
    /// How much energy the session moved inside it.
    pub energy: Energy,
    /// Which way.
    pub direction: Direction,
    /// How the number was arrived at.
    pub provenance: Provenance,
}

impl Slot {
    /// How long the measured window lasted.
    #[must_use]
    pub fn duration(&self) -> time::Duration {
        self.to - self.from
    }

    /// Whether the slot covers its whole quarter hour. Usually false for a
    /// session's first and last slot, and for every slice that a cut divided.
    #[must_use]
    pub fn covers_the_whole_quarter_hour(&self) -> bool {
        self.from == self.quarter_hour.start() && self.to == self.quarter_hour.end()
    }
}

/// A session, split across the quarter hours it touched.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SessionSplit {
    /// The slots, in time order, with no gaps.
    pub slots: Vec<Slot>,
    /// The session total the split was taken from.
    pub total: Energy,
    /// The direction of every slot.
    pub direction: Direction,
}

impl SessionSplit {
    /// Whether the slots add up to the total. True by construction.
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.slots.iter().map(|s| s.energy).sum::<Energy>() == self.total
    }

    /// The slots whose energy was interpolated rather than measured.
    pub fn interpolated(&self) -> impl Iterator<Item = &Slot> {
        self.slots
            .iter()
            .filter(|s| s.provenance == Provenance::Interpolated)
    }

    /// Whether nothing in the split is interpolated. Ask this before treating
    /// it as authoritative for settlement.
    #[must_use]
    pub fn fully_measured(&self) -> bool {
        self.slots.iter().all(|s| s.provenance.is_exact())
    }

    /// The series as the market reads it: one entry per quarter hour, labelled
    /// by its end `[PTB-A 50.7 §3.1.7.2]`, as MSCONS and `mako-emob` do.
    ///
    /// Internally a quarter hour is named by its start. Mixing the two shifts
    /// every slot by fifteen minutes. Slices of one quarter hour are summed,
    /// because the market settles a whole Messperiode `[A6 §IV.1]`.
    #[must_use]
    pub fn market_series(&self) -> Vec<(time::OffsetDateTime, Energy)> {
        let mut series: Vec<(time::OffsetDateTime, Energy)> = Vec::new();
        for slot in &self.slots {
            let at = slot.quarter_hour.metering_timestamp();
            match series.last_mut() {
                Some((last, energy)) if *last == at => *energy += slot.energy,
                _ => series.push((at, slot.energy)),
            }
        }
        series
    }
}

/// Split a session's meter series across quarter hours.
///
/// ```
/// use emob_session::{MeterReading, MeterSeries, ReadingContext, split};
/// use emob_core::{Direction, Energy, QuarterHour};
/// use rust_decimal::Decimal;
/// use std::str::FromStr;
/// use time::macros::datetime;
///
/// let kwh = |s: &str| Energy::from_kwh(Decimal::from_str(s).unwrap()).unwrap();
/// let series = MeterSeries::new(Direction::Import, vec![
///     MeterReading::new(datetime!(2026-01-02 10:00 +1), kwh("100.000"), Direction::Import, ReadingContext::TransactionBegin),
///     MeterReading::new(datetime!(2026-01-02 10:15 +1), kwh("110.000"), Direction::Import, ReadingContext::SampleClock),
///     MeterReading::new(datetime!(2026-01-02 10:30 +1), kwh("118.000"), Direction::Import, ReadingContext::TransactionEnd),
/// ])?;
///
/// let split = split::into_quarter_hours(&series)?;
/// assert_eq!(split.slots.len(), 2);
/// assert_eq!(split.slots[0].energy.to_string(), "10.000 kWh");
/// assert_eq!(split.slots[1].energy.to_string(), "8.000 kWh");
/// assert!(split.conserves());
/// assert!(split.fully_measured());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// [`SplitError`] when the session has no duration or spans more than a year.
pub fn into_quarter_hours(series: &MeterSeries) -> Result<SessionSplit, SplitError> {
    into_periods(series, &[], &[])
}

/// An interval `[from, to)` in which the session says no energy flowed, from
/// [`crate::Session::idle_intervals`]. A meter series alone cannot tell a taper
/// from a suspension.
pub type Idle = (time::OffsetDateTime, time::OffsetDateTime);

/// Split a session's meter series across quarter hours, cutting also at every
/// instant in `cuts` and interpolating only across the time outside `idle`.
///
/// Cuts and idle intervals outside the series change nothing, nor does a cut on
/// a boundary of the grid. See the module documentation.
///
/// ```
/// use emob_session::{MeterReading, MeterSeries, ReadingContext, split};
/// use emob_core::{Direction, Energy};
/// use rust_decimal::Decimal;
/// use time::macros::datetime;
///
/// # let kwh = |s: &str| Energy::from_kwh(<Decimal as std::str::FromStr>::from_str(s).unwrap()).unwrap();
/// let series = MeterSeries::new(Direction::Import, vec![
///     MeterReading::new(datetime!(2026-01-02 10:00 +1), kwh("100.000"), Direction::Import, ReadingContext::TransactionBegin),
///     MeterReading::new(datetime!(2026-01-02 10:30 +1), kwh("110.000"), Direction::Import, ReadingContext::TransactionEnd),
/// ])?;
///
/// // The charge finished at 10:20, in the middle of the second quarter hour,
/// // and the car sat there until 10:30.
/// let stopped = datetime!(2026-01-02 10:20 +1);
/// let split = split::into_periods(&series, &[stopped], &[(stopped, datetime!(2026-01-02 10:30 +1))])?;
/// assert_eq!(split.slots.len(), 3, "10:00–10:15, 10:15–10:20, 10:20–10:30");
/// assert!(split.slots[2].energy.is_zero(), "nothing flowed while it sat there");
/// assert!(split.conserves());
/// // …and the market side still sees two Messperioden.
/// assert_eq!(split.market_series().len(), 2);
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// The same as [`into_quarter_hours`].
pub fn into_periods(
    series: &MeterSeries,
    cuts: &[time::OffsetDateTime],
    idle: &[Idle],
) -> Result<SessionSplit, SplitError> {
    let start = series.first().at;
    let end = series.last().at;

    if end <= start {
        return Err(SplitError::NoDuration { at: start });
    }

    // A guard against corrupt input, not a rule: more than a year is a clock
    // fault and would build 35 000 slots.
    let span = end - start;
    if span > time::Duration::days(366) {
        return Err(SplitError::ImplausiblyLong {
            days: span.whole_days(),
        });
    }

    // The first and last boundary are the session's own and usually not on the
    // grid.
    let mut boundaries: Vec<time::OffsetDateTime> = vec![start];
    let mut cursor = QuarterHour::containing(start).next();
    while cursor.start() < end {
        boundaries.push(cursor.start());
        cursor = cursor.next();
    }
    boundaries.extend(cuts.iter().copied().filter(|&at| at > start && at < end));
    boundaries.push(end);
    // A cut on a grid boundary would make an empty slice.
    boundaries.sort_unstable();
    boundaries.dedup();

    // Each boundary's cumulative value is computed once, so the sum telescopes.
    let idle = normalised_idle(idle, start, end);
    let cumulative = cumulative_along(series, &boundaries, &idle);

    let mut slots = Vec::with_capacity(boundaries.len().saturating_sub(1));
    for i in 0..boundaries.len() - 1 {
        let (from, from_prov) = cumulative[i];
        let (to, to_prov) = cumulative[i + 1];
        let energy = Energy::from_kwh(to - from).map_err(|_| SplitError::NonMonotonic {
            at: boundaries[i + 1],
        })?;
        slots.push(Slot {
            quarter_hour: QuarterHour::containing(boundaries[i]),
            // The window the readings cover, not the quarter hour clamped to
            // the session.
            from: boundaries[i],
            to: boundaries[i + 1],
            energy,
            direction: series.direction(),
            provenance: from_prov.weaker(to_prov),
        });
    }

    let total = series
        .total()
        .map_err(|_| SplitError::NonMonotonic { at: end })?;

    let split = SessionSplit {
        slots,
        total,
        direction: series.direction(),
    };

    debug_assert!(
        split.conserves(),
        "the telescoping sum must equal the total exactly"
    );

    Ok(split)
}

/// The register's cumulative value at every boundary, and how each was arrived
/// at.
///
/// Boundaries and readings are both ascending and are walked together, which
/// keeps this linear for month-long sessions.
fn cumulative_along(
    series: &MeterSeries,
    boundaries: &[time::OffsetDateTime],
    idle: &[Idle],
) -> Vec<(Decimal, Provenance)> {
    let readings = series.readings();
    let last = &readings[readings.len() - 1];
    // The last reading at or before the current boundary. It only moves
    // forward.
    let mut index = 0usize;

    boundaries
        .iter()
        .map(|&at| {
            // At or beyond an endpoint, the value is that reading's.
            if at <= readings[0].at {
                return (readings[0].register.kwh(), Provenance::Measured);
            }
            if at >= last.at {
                return (last.register.kwh(), Provenance::Measured);
            }
            while index + 1 < readings.len() && readings[index + 1].at <= at {
                index += 1;
            }
            let before = &readings[index];
            if at == before.at {
                return (before.register.kwh(), measured_if_useful(before.context));
            }
            let after = &readings[index + 1];

            // Constant power across the charging time of the gap. A gap without
            // charging time in which the register moved is interpolated across
            // its whole length, and the CDR builder reports it.
            let (gap, offset) = {
                let active_gap = charging_nanos(before.at, after.at, idle);
                if active_gap > 0 {
                    let active_offset = charging_nanos(before.at, at, idle);
                    // No charging time between a reading and this boundary: the
                    // value is that reading's, held.
                    if active_offset == 0 {
                        return (
                            before.register.kwh(),
                            Provenance::held_from(measured_if_useful(before.context)),
                        );
                    }
                    if active_offset == active_gap {
                        return (
                            after.register.kwh(),
                            Provenance::held_from(measured_if_useful(after.context)),
                        );
                    }
                    (active_gap, active_offset)
                } else {
                    (
                        (after.at - before.at).whole_nanoseconds(),
                        (at - before.at).whole_nanoseconds(),
                    )
                }
            };
            if gap <= 0 {
                return (before.register.kwh(), Provenance::Interpolated);
            }
            let delta = after.register.kwh() - before.register.kwh();
            // Multiplies before dividing, at a scale that sums of such values
            // can carry.
            (
                apportion(before.register.kwh(), delta, nanos(offset), nanos(gap)),
                Provenance::Interpolated,
            )
        })
        .collect()
}

/// The idle intervals clipped to the series, sorted, and merged where they
/// touch or overlap, so that [`charging_nanos`] subtracts each second once.
fn normalised_idle(
    idle: &[Idle],
    start: time::OffsetDateTime,
    end: time::OffsetDateTime,
) -> Vec<Idle> {
    let mut clipped: Vec<Idle> = idle
        .iter()
        .map(|&(from, to)| (from.max(start), to.min(end)))
        .filter(|(from, to)| to > from)
        .collect();
    clipped.sort_unstable();
    let mut merged: Vec<Idle> = Vec::with_capacity(clipped.len());
    for (from, to) in clipped {
        match merged.last_mut() {
            Some((_, last_to)) if from <= *last_to => *last_to = (*last_to).max(to),
            _ => merged.push((from, to)),
        }
    }
    merged
}

/// The nanoseconds of `[from, to)` outside every idle interval.
///
/// `idle` is [`normalised_idle`]'s output, disjoint and ascending. Whole
/// seconds would not do: rounding each interval on its own would move the
/// register while the car was idle.
fn charging_nanos(from: time::OffsetDateTime, to: time::OffsetDateTime, idle: &[Idle]) -> i128 {
    let total = (to - from).whole_nanoseconds();
    let idle_inside: i128 = idle
        .iter()
        .map(|&(a, b)| (b.min(to) - a.max(from)).whole_nanoseconds().max(0))
        .sum();
    total - idle_inside
}

/// A span inside a split, which is refused past 366 days: far below `u64::MAX`.
fn nanos(span: i128) -> u64 {
    u64::try_from(span).unwrap_or(0)
}

/// Whether a reading counts as measuring its boundary. A `Sample.Periodic`
/// reading at `:15:00` does not, because its phase may drift; transaction
/// boundaries do.
const fn measured_if_useful(context: ReadingContext) -> Provenance {
    if context.is_clock_aligned() || context.is_transaction_boundary() {
        Provenance::Measured
    } else {
        Provenance::Interpolated
    }
}

/// Why a session could not be split.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SplitError {
    /// The first and last readings are at the same instant.
    #[error("the session has no duration: every reading is at {at}")]
    NoDuration {
        /// The instant.
        at: time::OffsetDateTime,
    },

    /// The session spans more than a year.
    #[error("the session spans {days} days, which is a clock fault rather than a charge")]
    ImplausiblyLong {
        /// How many days.
        days: i64,
    },

    /// A cumulative value decreased.
    #[error("the cumulative register decreased at {at}")]
    NonMonotonic {
        /// Where.
        at: time::OffsetDateTime,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meter::MeterReading;
    use std::str::FromStr;
    use time::macros::datetime;

    fn kwh(s: &str) -> Energy {
        Energy::from_kwh(Decimal::from_str(s).unwrap()).unwrap()
    }

    fn at(minute: i64) -> time::OffsetDateTime {
        datetime!(2026-01-02 10:00 +1) + time::Duration::minutes(minute)
    }

    fn series(points: &[(i64, &str, ReadingContext)]) -> MeterSeries {
        MeterSeries::new(
            Direction::Import,
            points
                .iter()
                .map(|&(m, v, c)| MeterReading::new(at(m), kwh(v), Direction::Import, c))
                .collect(),
        )
        .unwrap()
    }

    #[test]
    fn a_session_on_the_boundaries_is_fully_measured() {
        let s = series(&[
            (0, "100.000", ReadingContext::TransactionBegin),
            (15, "110.000", ReadingContext::SampleClock),
            (30, "118.000", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();

        assert_eq!(split.slots.len(), 2);
        assert_eq!(split.slots[0].energy.to_string(), "10.000 kWh");
        assert_eq!(split.slots[1].energy.to_string(), "8.000 kWh");
        assert!(split.fully_measured());
        assert!(split.conserves());
        assert!(
            split.slots.iter().all(Slot::covers_the_whole_quarter_hour),
            "a session on the boundaries covers every slot it touches"
        );
    }

    #[test]
    fn an_interpolation_that_does_not_terminate_still_conserves() {
        // The boundary falls 840/1260 of the way through 10:01 to 10:22, and
        // `7 × 840 / 1260` has no finite decimal. It is quoted at a scale that
        // still adds exactly.
        let s = series(&[
            (1, "0", ReadingContext::TransactionBegin),
            (22, "7", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();

        assert_eq!(
            split.slots[0].energy.kwh(),
            emob_core::apportion(Decimal::ZERO, Decimal::from(7), 840, 1260)
        );
        assert_eq!(split.slots[0].energy.kwh().to_string(), "4.666666666667");
        assert!(split.conserves(), "and the pieces still telescope exactly");
        assert!(!split.fully_measured());
    }

    #[test]
    fn a_state_change_within_a_second_moves_no_energy_into_the_idle_time() {
        let second =
            |s: i64, ms: i64| at(0) + time::Duration::seconds(s) + time::Duration::milliseconds(ms);
        let half = second(14 * 60 + 30, 500);

        // The slot after the transition carries nothing.
        let s = series(&[
            (0, "0", ReadingContext::TransactionBegin),
            (30, "10", ReadingContext::TransactionEnd),
        ]);
        let split = into_periods(&s, &[half], &[(half, at(30))]).unwrap();
        assert_eq!(split.slots[0].energy.to_string(), "10 kWh");
        assert!(split.slots[1..].iter().all(|slot| slot.energy.is_zero()));

        // Idle across a boundary: the register never runs backwards.
        let back = second(15 * 60 + 10, 500);
        let split = into_periods(&s, &[half, back], &[(half, back)]).unwrap();
        assert!(split.conserves());
    }

    #[test]
    fn a_session_starting_mid_slot_reports_under_the_slot_it_belongs_to() {
        // 10:07 to 10:23 touches the quarter hours beginning 10:00 and 10:15.
        let s = series(&[
            (7, "100.0", ReadingContext::TransactionBegin),
            (23, "108.0", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();

        assert_eq!(split.slots.len(), 2);
        assert_eq!(split.slots[0].quarter_hour.to_string(), "2026-01-02T10:00");
        assert_eq!(split.slots[1].quarter_hour.to_string(), "2026-01-02T10:15");

        assert_eq!(split.slots[0].from, at(7), "the readings begin at 10:07");
        assert_eq!(split.slots[0].to, at(15));
        assert_eq!(split.slots[0].duration(), time::Duration::minutes(8));
        assert!(!split.slots[0].covers_the_whole_quarter_hour());
        assert_eq!(split.slots[1].from, at(15));
        assert_eq!(split.slots[1].to, at(23));

        assert!(split.conserves());
        // Nothing measured 10:15, so both slots are interpolated.
        assert!(!split.fully_measured());
        assert_eq!(split.interpolated().count(), 2);
    }

    #[test]
    fn conservation_survives_a_ratio_that_does_not_divide() {
        // 10:15 is 14/21 of the way from 10:01 to 10:22, and 7 kWh × 2/3 is a
        // repeating decimal.
        let s = series(&[
            (1, "0", ReadingContext::TransactionBegin),
            (22, "7", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();

        assert_eq!(split.slots.len(), 2);
        assert!(
            split.conserves(),
            "slots {:?} must sum to {}",
            split.slots.iter().map(|s| s.energy).collect::<Vec<_>>(),
            split.total
        );
        assert_eq!(
            split.slots.iter().map(|s| s.energy).sum::<Energy>(),
            kwh("7")
        );
    }

    #[test]
    fn a_long_session_conserves_across_many_slots() {
        // Six hours with readings only at the ends: 24 slots.
        let s = series(&[
            (0, "0", ReadingContext::TransactionBegin),
            (360, "123.456", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();

        assert_eq!(split.slots.len(), 24);
        assert!(split.conserves());
        assert_eq!(
            split.slots.iter().map(|s| s.energy).sum::<Energy>(),
            kwh("123.456")
        );
    }

    #[test]
    fn conservation_holds_over_many_generated_sessions() {
        // A spread of start offsets, durations and totals, for awkward ratios.
        let mut checked = 0;
        for start_min in [0_i64, 1, 4, 7, 13, 14] {
            for duration in [3_i64, 16, 21, 47, 90, 133] {
                for total in ["0.001", "7", "13.37", "123.456789"] {
                    let s = series(&[
                        (start_min, "0", ReadingContext::TransactionBegin),
                        (start_min + duration, total, ReadingContext::TransactionEnd),
                    ]);
                    let split = into_quarter_hours(&s).unwrap();
                    assert!(
                        split.conserves(),
                        "start={start_min} duration={duration} total={total}"
                    );
                    assert_eq!(
                        split.slots.iter().map(|x| x.energy).sum::<Energy>(),
                        kwh(total)
                    );
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, 144);
    }

    #[test]
    fn the_market_series_labels_each_period_by_its_end() {
        // `[PTB-A 50.7 §3.1.7.2]`: "der Zeitstempel 00:15:00 [gehört] zur
        // ersten Messperiode eines Tages".
        let s = series(&[
            (0, "100.000", ReadingContext::TransactionBegin),
            (15, "110.000", ReadingContext::SampleClock),
            (30, "118.000", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();

        assert_eq!(
            split.market_series(),
            vec![(at(15), kwh("10.000")), (at(30), kwh("8.000"))],
            "the first period ends at 10:15 and is labelled 10:15"
        );
        assert_eq!(
            split.slots[0].quarter_hour.start(),
            at(0),
            "…and starts at 10:00"
        );

        assert_eq!(
            split
                .market_series()
                .iter()
                .map(|(_, e)| *e)
                .sum::<Energy>(),
            split.total
        );
    }

    #[test]
    fn a_periodic_sample_on_a_boundary_is_still_interpolated() {
        // A coincidence, not a clock-aligned measurement.
        let s = series(&[
            (0, "100", ReadingContext::TransactionBegin),
            (15, "110", ReadingContext::SamplePeriodic),
            (30, "118", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();
        assert!(!split.fully_measured());

        // The same reading marked `Sample.Clock` is one.
        let s = series(&[
            (0, "100", ReadingContext::TransactionBegin),
            (15, "110", ReadingContext::SampleClock),
            (30, "118", ReadingContext::TransactionEnd),
        ]);
        assert!(into_quarter_hours(&s).unwrap().fully_measured());
    }

    #[test]
    fn a_session_inside_one_quarter_hour_is_one_slot() {
        let s = series(&[
            (1, "100", ReadingContext::TransactionBegin),
            (9, "104", ReadingContext::TransactionEnd),
        ]);
        let split = into_quarter_hours(&s).unwrap();
        assert_eq!(split.slots.len(), 1);
        assert_eq!(split.slots[0].energy.to_string(), "4 kWh");
        assert!(split.conserves());
    }

    #[test]
    fn a_session_with_no_duration_is_refused() {
        let s = MeterSeries::new(
            Direction::Import,
            vec![
                MeterReading::new(
                    at(0),
                    kwh("100"),
                    Direction::Import,
                    ReadingContext::TransactionBegin,
                ),
                MeterReading::new(
                    at(0),
                    kwh("100"),
                    Direction::Import,
                    ReadingContext::TransactionEnd,
                ),
            ],
        )
        .unwrap();
        assert!(matches!(
            into_quarter_hours(&s),
            Err(SplitError::NoDuration { .. })
        ));
    }

    #[test]
    fn an_implausibly_long_session_is_refused_before_it_allocates() {
        let s = MeterSeries::new(
            Direction::Import,
            vec![
                MeterReading::new(
                    at(0),
                    kwh("0"),
                    Direction::Import,
                    ReadingContext::TransactionBegin,
                ),
                MeterReading::new(
                    at(0) + time::Duration::days(400),
                    kwh("1"),
                    Direction::Import,
                    ReadingContext::TransactionEnd,
                ),
            ],
        )
        .unwrap();
        assert!(matches!(
            into_quarter_hours(&s),
            Err(SplitError::ImplausiblyLong { .. })
        ));
    }

    #[test]
    fn quarter_hours_align_on_the_utc_grid() {
        for (minute, expected) in [
            (0, 0),
            (7, 0),
            (14, 0),
            (15, 15),
            (29, 15),
            (30, 30),
            (59, 45),
        ] {
            let q = QuarterHour::containing(at(minute));
            assert_eq!(q.start().minute(), expected, "minute {minute}");
        }
    }

    #[test]
    fn a_clock_change_needs_no_special_case() {
        // Europe/Berlin springs forward at 02:00 local on 2026-03-29. Each slot
        // is still fifteen minutes of real time.
        let before = datetime!(2026-03-29 01:45:00 +1);
        let after = before + time::Duration::minutes(30);
        let s = MeterSeries::new(
            Direction::Import,
            vec![
                MeterReading::new(
                    before,
                    kwh("0"),
                    Direction::Import,
                    ReadingContext::TransactionBegin,
                ),
                MeterReading::new(
                    after,
                    kwh("6"),
                    Direction::Import,
                    ReadingContext::TransactionEnd,
                ),
            ],
        )
        .unwrap();
        let split = into_quarter_hours(&s).unwrap();
        assert_eq!(split.slots.len(), 2, "two quarter hours of real time");
        assert!(split.conserves());
    }

    #[test]
    fn a_cut_divides_a_quarter_hour_without_moving_any_energy() {
        // The charge finishes at 10:20, inside the second quarter hour.
        let s = series(&[
            (0, "100.000", ReadingContext::TransactionBegin),
            (20, "110.000", ReadingContext::InterruptionBegin),
            (45, "110.000", ReadingContext::TransactionEnd),
        ]);
        let split = into_periods(&s, &[at(20)], &[]).unwrap();

        let windows: Vec<(i64, i64)> = split
            .slots
            .iter()
            .map(|slot| {
                (
                    (slot.from - at(0)).whole_minutes(),
                    (slot.to - at(0)).whole_minutes(),
                )
            })
            .collect();
        assert_eq!(windows, vec![(0, 15), (15, 20), (20, 30), (30, 45)]);
        assert_eq!(split.slots[1].quarter_hour, split.slots[2].quarter_hour);
        assert!(split.conserves());
        assert_eq!(
            split.slots.iter().map(|x| x.energy).sum::<Energy>(),
            kwh("10.000")
        );
    }

    #[test]
    fn the_market_series_sums_the_slices_of_one_messperiode() {
        // The market settles a whole Messperiode `[A6 §IV.1]`, so there may be
        // only one entry per timestamp.
        let s = series(&[
            (0, "100.000", ReadingContext::TransactionBegin),
            (30, "110.000", ReadingContext::TransactionEnd),
        ]);
        let split = into_periods(&s, &[at(20), at(25)], &[]).unwrap();
        assert_eq!(split.slots.len(), 4, "10:00, 10:15, 10:20, 10:25");

        let market = split.market_series();
        assert_eq!(
            market,
            vec![(at(15), kwh("5.000")), (at(30), kwh("5.000"))],
            "two quarter hours, whatever the pricing cuts did inside them"
        );
        assert_eq!(market.iter().map(|(_, e)| *e).sum::<Energy>(), split.total);
    }

    #[test]
    fn a_cut_outside_the_series_or_on_a_boundary_changes_nothing() {
        let s = series(&[
            (0, "100.000", ReadingContext::TransactionBegin),
            (30, "118.000", ReadingContext::TransactionEnd),
        ]);
        let plain = into_quarter_hours(&s).unwrap();
        // Before the start, after the end, on both, and on a grid boundary.
        let cut = into_periods(&s, &[at(-5), at(0), at(15), at(30), at(99)], &[]).unwrap();
        assert_eq!(cut, plain);
        // An idle interval outside the series changes nothing.
        let idle = into_periods(&s, &[], &[(at(-30), at(-5)), (at(30), at(60))]).unwrap();
        assert_eq!(idle, plain);
    }

    #[test]
    fn energy_is_interpolated_over_charging_time_only() {
        // The usual OCPP 2.0.1 shape: `Transaction.Begin` at `EVConnected`,
        // charging thirty seconds later, the next meter value at the quarter
        // hour. A straight line would give the first thirty seconds 1/30 of the
        // energy.
        let begin = at(0);
        let charging_from = at(0) + time::Duration::seconds(30);
        let s = series(&[
            (0, "100.000", ReadingContext::TransactionBegin),
            (15, "105.000", ReadingContext::SampleClock),
        ]);

        let naive = into_periods(&s, &[charging_from], &[]).unwrap();
        assert!(
            !naive.slots[0].energy.is_zero(),
            "a straight line invents energy in the suspended interval: {}",
            naive.slots[0].energy
        );

        let split = into_periods(&s, &[charging_from], &[(begin, charging_from)]).unwrap();
        assert_eq!(split.slots.len(), 2);
        assert!(
            split.slots[0].energy.is_zero(),
            "the register is held flat while nothing flows"
        );
        assert_eq!(split.slots[1].energy, kwh("5.000"));
        assert!(split.conserves());
        // 10:00:30 holds the opening reading's value.
        assert_eq!(split.slots[0].provenance, Provenance::Held);
        assert_eq!(split.slots[1].provenance, Provenance::Held);
        assert!(split.fully_measured(), "nothing was interpolated");
        assert_eq!(split.interpolated().count(), 0);
    }

    #[test]
    fn a_held_value_is_only_as_good_as_the_reading_it_is_held_from() {
        // Held from a `Sample.Periodic` reading is still an assumption.
        let charging_from = at(15) + time::Duration::seconds(30);
        let s = series(&[
            (0, "100.000", ReadingContext::TransactionBegin),
            (15, "105.000", ReadingContext::SamplePeriodic),
            (30, "110.000", ReadingContext::TransactionEnd),
        ]);
        let split = into_periods(&s, &[charging_from], &[(at(15), charging_from)]).unwrap();
        assert_eq!(split.slots[1].energy, Energy::ZERO);
        assert_eq!(split.slots[1].provenance, Provenance::Interpolated);
        assert!(!split.fully_measured());

        // Provenance orders as measured > held > interpolated.
        assert_eq!(
            Provenance::Measured.weaker(Provenance::Held),
            Provenance::Held
        );
        assert_eq!(Provenance::Held.weaker(Provenance::Held), Provenance::Held);
        assert_eq!(
            Provenance::Held.weaker(Provenance::Interpolated),
            Provenance::Interpolated
        );
        assert!(Provenance::Held.is_exact());
        assert!(!Provenance::Interpolated.is_exact());
    }

    #[test]
    fn an_idle_interval_in_the_middle_of_a_gap_moves_energy_to_the_charging_sides() {
        // 12 kWh between 10:00 and 10:30, suspended from 10:10 to 10:20: six
        // before the pause and six after.
        let s = series(&[
            (0, "0", ReadingContext::TransactionBegin),
            (30, "12", ReadingContext::TransactionEnd),
        ]);
        let split = into_periods(&s, &[at(10), at(20)], &[(at(10), at(20))]).unwrap();
        let energies: Vec<String> = split
            .slots
            .iter()
            .map(|slot| slot.energy.kwh().normalize().to_string())
            .collect();
        assert_eq!(energies, ["6", "0", "0", "6"]);
        assert!(split.conserves());
    }

    #[test]
    fn a_register_that_moves_across_a_wholly_idle_gap_is_left_for_the_builder() {
        // The session says nothing flowed and the meter says 5 kWh did: the
        // line covers the whole gap.
        let s = series(&[
            (0, "100", ReadingContext::TransactionBegin),
            (30, "105", ReadingContext::TransactionEnd),
        ]);
        let split = into_periods(&s, &[], &[(at(0), at(30))]).unwrap();
        assert_eq!(split.slots.len(), 2);
        assert_eq!(split.slots[0].energy.kwh().normalize().to_string(), "2.5");
        assert!(split.conserves());
    }

    #[test]
    fn overlapping_and_touching_idle_intervals_count_each_second_once() {
        let s = series(&[
            (0, "0", ReadingContext::TransactionBegin),
            (30, "12", ReadingContext::TransactionEnd),
        ]);
        // 10:10 to 10:20 in pieces that overlap and touch.
        let messy = [(at(10), at(16)), (at(14), at(18)), (at(18), at(20))];
        let clean = [(at(10), at(20))];
        assert_eq!(
            into_periods(&s, &[at(10), at(20)], &messy).unwrap(),
            into_periods(&s, &[at(10), at(20)], &clean).unwrap()
        );
    }

    #[test]
    fn provenance_takes_the_weaker_of_two_boundaries() {
        assert_eq!(
            Provenance::Measured.weaker(Provenance::Measured),
            Provenance::Measured
        );
        assert_eq!(
            Provenance::Measured.weaker(Provenance::Interpolated),
            Provenance::Interpolated
        );
        assert_eq!(
            Provenance::Interpolated.weaker(Provenance::Measured),
            Provenance::Interpolated
        );
    }

    #[test]
    fn export_sessions_split_the_same_way_and_stay_export() {
        let s = MeterSeries::new(
            Direction::Export,
            vec![
                MeterReading::new(
                    at(0),
                    kwh("0"),
                    Direction::Export,
                    ReadingContext::TransactionBegin,
                ),
                MeterReading::new(
                    at(30),
                    kwh("5"),
                    Direction::Export,
                    ReadingContext::TransactionEnd,
                ),
            ],
        )
        .unwrap();
        let split = into_quarter_hours(&s).unwrap();
        assert_eq!(split.direction, Direction::Export);
        assert!(split.slots.iter().all(|x| x.direction == Direction::Export));
        assert!(split.conserves());
    }
}
