//! The meter readings of a session and why each was taken.
//!
//! A station reports its energy register at the start, at the end and in
//! between. Only `Sample.Clock` readings fall on quarter-hour boundaries by
//! design.

use emob_core::{Direction, Energy};

/// Why a reading was taken: the OCPP `ReadingContext` values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum ReadingContext {
    /// `Transaction.Begin` — the opening register value.
    TransactionBegin,
    /// `Transaction.End` — the closing register value.
    TransactionEnd,
    /// `Sample.Clock` — aligned to the clock, at `AlignedDataInterval`.
    SampleClock,
    /// `Sample.Periodic` — at `SampledDataTxUpdatedInterval`, from an arbitrary
    /// phase.
    SamplePeriodic,
    /// `Interruption.Begin` — charging stopped.
    InterruptionBegin,
    /// `Interruption.End` — charging resumed.
    InterruptionEnd,
    /// `Trigger` — the backend asked for it.
    Trigger,
    /// `Other`.
    Other,
}

impl ReadingContext {
    /// Whether this reading is aligned to the clock by design.
    ///
    /// Only `Sample.Clock` is. A periodic sample at `:15:00` is a coincidence.
    #[must_use]
    pub const fn is_clock_aligned(self) -> bool {
        matches!(self, Self::SampleClock)
    }

    /// Whether this reading bounds the transaction.
    #[must_use]
    pub const fn is_transaction_boundary(self) -> bool {
        matches!(self, Self::TransactionBegin | Self::TransactionEnd)
    }

    /// The OCPP spelling, identical in 1.6, 2.0.1 and 2.1.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TransactionBegin => "Transaction.Begin",
            Self::TransactionEnd => "Transaction.End",
            Self::SampleClock => "Sample.Clock",
            Self::SamplePeriodic => "Sample.Periodic",
            Self::InterruptionBegin => "Interruption.Begin",
            Self::InterruptionEnd => "Interruption.End",
            Self::Trigger => "Trigger",
            Self::Other => "Other",
        }
    }
}

impl core::fmt::Display for ReadingContext {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One reading of a cumulative energy register: the running total that OCMF
/// signs, not an increment.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MeterReading {
    /// When the register held this value.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub at: time::OffsetDateTime,
    /// The register's value.
    pub register: Energy,
    /// Which way the energy this register counts was flowing.
    pub direction: Direction,
    /// Why this reading was taken.
    pub context: ReadingContext,
    /// Whether a signed record backs this reading, set by the layer that has
    /// the evidence. An unsigned reading may not be billed `[MessEG §33]`.
    pub signed: bool,
}

impl MeterReading {
    /// A reading, unsigned.
    #[must_use]
    pub const fn new(
        at: time::OffsetDateTime,
        register: Energy,
        direction: Direction,
        context: ReadingContext,
    ) -> Self {
        Self {
            at,
            register,
            direction,
            context,
            signed: false,
        }
    }

    /// The same reading, marked as backed by a signed record.
    #[must_use]
    pub const fn signed(mut self) -> Self {
        self.signed = true;
        self
    }
}

/// A session's readings for one direction, in time order.
///
/// Import and export are separate registers and never net `[A6 §IV.1]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct MeterSeries {
    direction: Direction,
    readings: Vec<MeterReading>,
}

/// Reads through [`MeterSeries::new`], so a stored series is checked like a new
/// one.
#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for MeterSeries {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        #[derive(serde::Deserialize)]
        struct AsSent {
            direction: Direction,
            readings: Vec<MeterReading>,
        }

        let sent = AsSent::deserialize(deserializer)?;
        Self::new(sent.direction, sent.readings).map_err(D::Error::custom)
    }
}

impl MeterSeries {
    /// Build a series from readings, sorting them and checking their coherence.
    ///
    /// # Errors
    ///
    /// [`MeterError`] when the readings are empty, mix directions, contradict
    /// each other about one instant, or contain a register that runs backwards.
    pub fn new(direction: Direction, mut readings: Vec<MeterReading>) -> Result<Self, MeterError> {
        if readings.is_empty() {
            return Err(MeterError::Empty);
        }
        if let Some(wrong) = readings.iter().find(|r| r.direction != direction) {
            return Err(MeterError::MixedDirections {
                expected: direction,
                found: wrong.direction,
            });
        }

        readings.sort_by_key(|r| r.at);

        for pair in readings.windows(2) {
            // Asked before the monotonicity check: at equal instants the stable
            // sort keeps the arrival order, which would otherwise decide
            // whether the contradiction is reported, and as which fault.
            if pair[0].at == pair[1].at && pair[0].register != pair[1].register {
                return Err(MeterError::ContradictoryReading {
                    at: pair[0].at,
                    one: pair[0].register,
                    other: pair[1].register,
                });
            }
            if pair[1].register < pair[0].register {
                return Err(MeterError::RegisterRanBackwards {
                    at: pair[1].at,
                    from: pair[0].register,
                    to: pair[1].register,
                });
            }
        }

        Ok(Self {
            direction,
            readings,
        })
    }

    /// Which direction these readings count.
    #[must_use]
    pub const fn direction(&self) -> Direction {
        self.direction
    }

    /// The readings, in time order.
    #[must_use]
    pub fn readings(&self) -> &[MeterReading] {
        &self.readings
    }

    /// The first reading.
    #[must_use]
    pub fn first(&self) -> &MeterReading {
        // `new` refuses an empty series.
        &self.readings[0]
    }

    /// The last reading.
    #[must_use]
    pub fn last(&self) -> &MeterReading {
        &self.readings[self.readings.len() - 1]
    }

    /// The total energy across the whole series.
    ///
    /// # Errors
    ///
    /// [`MeterError::RegisterRanBackwards`] in the type only: `new` rejects
    /// such a series.
    pub fn total(&self) -> Result<Energy, MeterError> {
        self.last()
            .register
            .difference_from(self.first().register)
            .map_err(|_| MeterError::RegisterRanBackwards {
                at: self.last().at,
                from: self.first().register,
                to: self.last().register,
            })
    }

    /// How many readings land on a clock boundary, which decides whether a
    /// quarter-hour settlement is measured or interpolated.
    #[must_use]
    pub fn clock_aligned_count(&self) -> usize {
        self.readings
            .iter()
            .filter(|r| r.context.is_clock_aligned())
            .count()
    }

    /// Whether every reading is backed by a signed record.
    #[must_use]
    pub fn fully_signed(&self) -> bool {
        self.readings.iter().all(|r| r.signed)
    }
}

/// What can be wrong with a series of readings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum MeterError {
    /// No readings at all.
    #[error("a meter series needs at least one reading")]
    Empty,

    /// A reading counts the other direction.
    #[error("a {expected} series must not contain a {found} reading: the two never net")]
    MixedDirections {
        /// The series' direction.
        expected: Direction,
        /// The reading's direction.
        found: Direction,
    },

    /// The register decreased between two readings.
    #[error("the register ran backwards at {at}: {from} then {to}")]
    RegisterRanBackwards {
        /// When.
        at: time::OffsetDateTime,
        /// The earlier value.
        from: Energy,
        /// The later, smaller value.
        to: Energy,
    },

    /// Two readings state different values for one register at one instant, so
    /// one is wrong. Unlike [`Self::RegisterRanBackwards`], this points to a
    /// duplicated message and not to the meter.
    #[error(
        "two readings state different values for one register at {at}: {one} and {other}. A meter had one value at that instant"
    )]
    ContradictoryReading {
        /// When.
        at: time::OffsetDateTime,
        /// One of the two values.
        one: Energy,
        /// The other.
        other: Energy,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use time::macros::datetime;

    fn kwh(s: &str) -> Energy {
        Energy::from_kwh(Decimal::from_str(s).unwrap()).unwrap()
    }

    fn reading(minute: u8, value: &str, context: ReadingContext) -> MeterReading {
        MeterReading::new(
            datetime!(2026-01-02 10:00 +1) + time::Duration::minutes(i64::from(minute)),
            kwh(value),
            Direction::Import,
            context,
        )
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_series_arrives_through_the_constructor_that_orders_it() {
        // Reading back applies the same checks as `new`.
        let backwards = r#"{"direction":"import","readings":[
            {"at":"2026-01-02T10:00:00+01:00","register":"110.000","direction":"import","context":"TransactionBegin","signed":false},
            {"at":"2026-01-02T10:15:00+01:00","register":"100.000","direction":"import","context":"TransactionEnd","signed":false}]}"#;
        assert!(serde_json::from_str::<MeterSeries>(backwards).is_err());

        let mixed = r#"{"direction":"import","readings":[
            {"at":"2026-01-02T10:00:00+01:00","register":"100.000","direction":"export","context":"TransactionBegin","signed":false}]}"#;
        assert!(serde_json::from_str::<MeterSeries>(mixed).is_err());

        let ordinary = r#"{"direction":"import","readings":[
            {"at":"2026-01-02T10:00:00+01:00","register":"100.000","direction":"import","context":"TransactionBegin","signed":false},
            {"at":"2026-01-02T10:15:00+01:00","register":"110.000","direction":"import","context":"TransactionEnd","signed":false}]}"#;
        let series: MeterSeries = serde_json::from_str(ordinary).unwrap();
        assert_eq!(series.total().unwrap().to_string(), "10.000 kWh");
    }

    #[test]
    fn two_values_for_one_instant_are_a_contradiction_rather_than_an_order() {
        // The arrival order of the two readings must not change the finding.
        let descending = MeterSeries::new(
            Direction::Import,
            vec![
                reading(0, "10.000", ReadingContext::TransactionBegin),
                reading(30, "30.000", ReadingContext::SamplePeriodic),
                reading(30, "28.000", ReadingContext::TransactionEnd),
            ],
        );
        let ascending = MeterSeries::new(
            Direction::Import,
            vec![
                reading(0, "10.000", ReadingContext::TransactionBegin),
                reading(30, "28.000", ReadingContext::SamplePeriodic),
                reading(30, "30.000", ReadingContext::TransactionEnd),
            ],
        );
        for series in [descending, ascending] {
            assert!(
                matches!(series, Err(MeterError::ContradictoryReading { .. })),
                "the arrival order of two messages is not evidence about a meter: {series:?}"
            );
        }

        // A retransmission with the same value is not a contradiction.
        assert!(
            MeterSeries::new(
                Direction::Import,
                vec![
                    reading(0, "10.000", ReadingContext::TransactionBegin),
                    reading(30, "30.000", ReadingContext::TransactionEnd),
                    reading(30, "30.000", ReadingContext::TransactionEnd),
                ],
            )
            .is_ok()
        );
    }

    #[test]
    fn readings_are_sorted_and_totalled() {
        let series = MeterSeries::new(
            Direction::Import,
            vec![
                reading(30, "30.000", ReadingContext::TransactionEnd),
                reading(0, "10.000", ReadingContext::TransactionBegin),
                reading(15, "20.000", ReadingContext::SampleClock),
            ],
        )
        .unwrap();

        assert_eq!(series.readings().len(), 3);
        assert_eq!(series.first().register, kwh("10.000"));
        assert_eq!(series.last().register, kwh("30.000"));
        assert_eq!(series.total().unwrap().to_string(), "20.000 kWh");
    }

    #[test]
    fn a_series_refuses_the_other_direction() {
        let mut export = reading(0, "1", ReadingContext::TransactionBegin);
        export.direction = Direction::Export;
        let err = MeterSeries::new(
            Direction::Import,
            vec![reading(0, "1", ReadingContext::TransactionBegin), export],
        )
        .unwrap_err();
        assert!(matches!(err, MeterError::MixedDirections { .. }));
        assert!(err.to_string().contains("never net"));
    }

    #[test]
    fn a_backwards_register_is_a_fault() {
        let err = MeterSeries::new(
            Direction::Import,
            vec![
                reading(0, "30.000", ReadingContext::TransactionBegin),
                reading(15, "10.000", ReadingContext::TransactionEnd),
            ],
        )
        .unwrap_err();
        assert!(matches!(err, MeterError::RegisterRanBackwards { .. }));
    }

    #[test]
    fn an_empty_series_is_refused() {
        assert!(matches!(
            MeterSeries::new(Direction::Import, vec![]),
            Err(MeterError::Empty)
        ));
    }

    #[test]
    fn only_sample_clock_counts_as_aligned() {
        let series = MeterSeries::new(
            Direction::Import,
            vec![
                reading(0, "10", ReadingContext::TransactionBegin),
                reading(15, "20", ReadingContext::SampleClock),
                // On a boundary by coincidence, not aligned to one.
                reading(30, "25", ReadingContext::SamplePeriodic),
                reading(45, "30", ReadingContext::TransactionEnd),
            ],
        )
        .unwrap();
        assert_eq!(series.clock_aligned_count(), 1);
    }

    #[test]
    fn signing_is_tracked_per_reading() {
        let series = MeterSeries::new(
            Direction::Import,
            vec![
                reading(0, "10", ReadingContext::TransactionBegin).signed(),
                reading(15, "20", ReadingContext::TransactionEnd),
            ],
        )
        .unwrap();
        assert!(!series.fully_signed());
    }
}
