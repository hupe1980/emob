//! Turning a session into money.
//!
//! # Periods and cuts
//!
//! [`rate`] walks [`Chargeable::periods`] in order and carries the energy and time so far,
//! because "the first 10 kWh at 0.39" restricts on what has been delivered *so far*
//! `[OCPI 2.3.0 §Tariff]`. It cuts a period at every energy, duration and clock threshold
//! inside it, so the total does not depend on how the caller sliced the session.
//!
//! Average power is the exception. A period does not say how its power varied, so nothing can
//! be cut: the total depends on the periods passed, and [`RatingNote::PowerJudgedPerPeriod`]
//! says so.
//!
//! # What is charged
//!
//! | Dimension | Quantity | Unit |
//! |---|---|---|
//! | `Energy` | delivered energy | kWh |
//! | `Time` | time in periods that were charging | hours |
//! | `ParkingTime` | time in periods in which the vehicle asked for no power | hours |
//! | `Flat` | the session itself, once | once |
//!
//! The element is chosen per dimension, not per period: the first in the list that prices the
//! dimension and whose restrictions match `[OCPI 2.3.0 §Tariff]`. A quantity no element prices
//! is free and reported as [`RatingNote::Unpriced`].
//!
//! The total is the sum of the [`Line`]s, one per distinct price, plus at most one
//! [`Adjustment`].
//!
//! # The clock
//!
//! Dates, weekdays and times of day are read on the wall clock of [`Tariff::time_zone`]
//! `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`, not on the offset a timestamp carries:
//! a partner's session usually arrives in UTC. See [`emob_core::TimeZone::instants_at`] for the
//! days on which a civil time occurs twice or not at all.
//!
//! # Rounding
//!
//! Lines stay exact. Only [`Rated::total`] and the tax breakdown round, to the currency's minor
//! unit, half away from zero.

use emob_core::quantity::{Currency, Money};
use emob_core::{APPORTIONED_SCALE, Activity, ClockResolution, Energy, Local, TimeZone, apportion};
use rust_decimal::Decimal;

use crate::tariff::{Dimension, PriceComponent, Restrictions, Tariff, TariffElement, TaxIncluded};

/// Seconds in an hour, as a decimal.
const SECONDS_PER_HOUR: Decimal = Decimal::from_parts(3600, 0, 0, false, 0);
/// Watt-hours in a kilowatt-hour, as a decimal.
const WH_PER_KWH: Decimal = Decimal::from_parts(1000, 0, 0, false, 0);
/// Percent, as a decimal.
const HUNDRED: Decimal = Decimal::from_parts(100, 0, 0, false, 0);

/// One slice of a session, in the terms a tariff prices.
///
/// [`Self::activity`] is stated, not derived from the energy: an occupancy fee is for a vehicle
/// that stopped asking for power `[AFIR Art. 5(4)]`, not for one the operator curtailed. See
/// [`Activity`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Period {
    /// When the slice begins.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub start: time::OffsetDateTime,
    /// When it ends.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub end: time::OffsetDateTime,
    /// The energy delivered inside it.
    pub energy: Energy,
    /// What the slice was.
    pub activity: Activity,
}

impl Period {
    /// A period in which energy flowed.
    #[must_use]
    pub const fn charging(
        start: time::OffsetDateTime,
        end: time::OffsetDateTime,
        energy: Energy,
    ) -> Self {
        Self {
            start,
            end,
            energy,
            activity: Activity::Charging,
        }
    }

    /// A period in which the vehicle stopped asking for power.
    #[must_use]
    pub const fn parked(start: time::OffsetDateTime, end: time::OffsetDateTime) -> Self {
        Self {
            start,
            end,
            energy: Energy::ZERO,
            activity: Activity::Parked,
        }
    }

    /// A period in which the operator stopped offering power while the
    /// vehicle was still asking for it.
    #[must_use]
    pub const fn withheld(start: time::OffsetDateTime, end: time::OffsetDateTime) -> Self {
        Self {
            start,
            end,
            energy: Energy::ZERO,
            activity: Activity::Withheld,
        }
    }

    /// How long the period lasted, in whole seconds. Never negative.
    #[must_use]
    pub fn seconds(&self) -> u64 {
        (self.end - self.start)
            .whole_seconds()
            .max(0)
            .unsigned_abs()
    }

    /// The average power across the period, in kW — `None` for a period with
    /// no duration, because a power restriction cannot be judged against it.
    #[must_use]
    pub fn average_power_kw(&self) -> Option<Decimal> {
        let seconds = self.seconds();
        if seconds == 0 {
            return None;
        }
        Some(self.energy.kwh() * SECONDS_PER_HOUR / Decimal::from(seconds))
    }
}

/// What a session did, period by period, and how finely its clock could tell.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Chargeable {
    periods: Vec<Period>,
    /// The shortest span the station's clock may be billed for `[REA 6-A §3.1]`.
    ///
    /// The default is the regulation's cap of sixty seconds; a type approval may state better.
    #[cfg_attr(feature = "serde", serde(default))]
    clock: ClockResolution,
}

/// Read back through [`Chargeable::new`], so that a stored or a partner's session cannot hold
/// overlapping periods and be charged twice for a minute.
#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Chargeable {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        #[derive(serde::Deserialize)]
        struct AsSent {
            periods: Vec<Period>,
            #[serde(default)]
            clock: ClockResolution,
        }

        let sent = AsSent::deserialize(deserializer)?;
        Self::new(sent.periods)
            .map(|chargeable| chargeable.with_clock(sent.clock))
            .map_err(D::Error::custom)
    }
}

impl Chargeable {
    /// Build a chargeable session from its periods.
    ///
    /// # Errors
    ///
    /// [`ChargeableError`] when there are no periods, one ends before it starts, or two overlap.
    pub fn new(mut periods: Vec<Period>) -> Result<Self, ChargeableError> {
        if periods.is_empty() {
            return Err(ChargeableError::Empty);
        }
        periods.sort_by_key(|p| p.start);

        for period in &periods {
            if period.end < period.start {
                return Err(ChargeableError::EndsBeforeItStarts {
                    start: period.start,
                });
            }
        }
        for pair in periods.windows(2) {
            if pair[1].start < pair[0].end {
                return Err(ChargeableError::Overlap { at: pair[1].start });
            }
        }

        Ok(Self {
            periods,
            clock: ClockResolution::conforming(),
        })
    }

    /// The same session, measured by a clock whose resolution is known.
    ///
    /// The figure comes from the station's type approval `[REA 6-A §3.1]`; a
    /// station that states none is judged at the regulation's cap.
    #[must_use]
    pub const fn with_clock(mut self, clock: ClockResolution) -> Self {
        self.clock = clock;
        self
    }

    /// The shortest span this session's clock may be billed for.
    #[must_use]
    pub const fn clock(&self) -> ClockResolution {
        self.clock
    }

    /// A session that is one period of delivered energy.
    ///
    /// # Errors
    ///
    /// [`ChargeableError::EndsBeforeItStarts`] when `end` precedes `start`.
    pub fn energy_only(
        energy: Energy,
        start: time::OffsetDateTime,
        end: time::OffsetDateTime,
    ) -> Result<Self, ChargeableError> {
        Self::new(vec![Period::charging(start, end, energy)])
    }

    /// The periods, in time order.
    #[must_use]
    pub fn periods(&self) -> &[Period] {
        &self.periods
    }

    /// When the session started.
    #[must_use]
    pub fn started_at(&self) -> time::OffsetDateTime {
        self.periods[0].start
    }

    /// When it ended.
    #[must_use]
    pub fn ended_at(&self) -> time::OffsetDateTime {
        self.periods[self.periods.len() - 1].end
    }

    /// The energy across every period.
    #[must_use]
    pub fn total_energy(&self) -> Energy {
        self.periods.iter().map(|p| p.energy).sum()
    }

    /// Seconds spent in periods where energy was flowing.
    #[must_use]
    pub fn charging_seconds(&self) -> u64 {
        self.seconds_where(|a| a == Activity::Charging)
    }

    /// Seconds the vehicle spent not asking for power — what an occupancy
    /// fee prices, and nothing else.
    #[must_use]
    pub fn parking_seconds(&self) -> u64 {
        self.seconds_where(|a| a == Activity::Parked)
    }

    /// Seconds the operator spent not offering power to a vehicle that was
    /// asking for it. Priced by nothing; reported so it is not lost.
    #[must_use]
    pub fn withheld_seconds(&self) -> u64 {
        self.seconds_where(|a| a == Activity::Withheld)
    }

    fn seconds_where(&self, keep: impl Fn(Activity) -> bool) -> u64 {
        self.periods
            .iter()
            .filter(|p| keep(p.activity))
            .map(Period::seconds)
            .sum()
    }
}

/// What can be wrong with a set of periods.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ChargeableError {
    /// No periods at all.
    #[error("a chargeable session needs at least one period")]
    Empty,

    /// A period ends before it starts.
    #[error("the period beginning {start} ends before it starts")]
    EndsBeforeItStarts {
        /// Which period.
        start: time::OffsetDateTime,
    },

    /// Two periods overlap, so a minute would be charged twice.
    #[error("two periods overlap at {at}: the same minute would be charged twice")]
    Overlap {
        /// Where they overlap.
        at: time::OffsetDateTime,
    },
}

/// What the session had done when a period began: what the restrictions read.
///
/// Built with [`SessionState::new`], which derives [`Self::local`] from [`Self::at`] in the
/// tariff's zone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionState {
    /// Energy delivered before this period.
    pub energy_kwh: Decimal,
    /// Seconds elapsed before this period.
    pub elapsed_seconds: u64,
    /// When the period begins.
    pub at: time::OffsetDateTime,
    /// The wall clock [`Tariff::time_zone`] puts [`Self::at`] on.
    ///
    /// What every date, weekday and time-of-day restriction is judged against.
    /// Derived rather than supplied — see [`SessionState::new`].
    pub local: Local,
    /// The average power across this period, if it has a duration.
    pub power_kw: Option<Decimal>,
    /// What is being priced: a charging session (`None`), or a reservation and how it ended.
    ///
    /// An element restricted to a reservation never prices a session, and any other never prices a
    /// reservation `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`. See
    /// [`crate::rate_reservation`].
    pub reserving: Option<ReservationOutcome>,
}

/// What became of a reservation `[OCPI 2.3.0
/// §mod_tariffs_reservation_restriction_type]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ReservationOutcome {
    /// The driver started charging on the reserved point. The reservation ran
    /// from when it was made until the session began.
    Honoured,
    /// It expired unused, and there is no charging session: the one case in which a CDR may omit
    /// its `session_id` `[OCPI 2.3.0 §mod_cdrs_cdr_object]`.
    Expired,
}

/// A reservation, in the terms a tariff prices.
///
/// Its window runs from the reservation until charging starts or the reservation expires
/// `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`, so it ends before any session begins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Reservation {
    /// When the reservation was made.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub from: time::OffsetDateTime,
    /// When it ended — the moment charging began, or the moment it expired.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub to: time::OffsetDateTime,
    /// Which of those two it was.
    pub outcome: ReservationOutcome,
}

impl Reservation {
    /// A reservation the driver used.
    #[must_use]
    pub const fn honoured(from: time::OffsetDateTime, to: time::OffsetDateTime) -> Self {
        Self {
            from,
            to,
            outcome: ReservationOutcome::Honoured,
        }
    }

    /// A reservation that ran out unused.
    #[must_use]
    pub const fn expired(from: time::OffsetDateTime, to: time::OffsetDateTime) -> Self {
        Self {
            from,
            to,
            outcome: ReservationOutcome::Expired,
        }
    }

    /// How long it lasted, in whole seconds. Never negative.
    #[must_use]
    pub fn seconds(&self) -> u64 {
        (self.to - self.from).whole_seconds().max(0).unsigned_abs()
    }
}

impl SessionState {
    /// The state at the start of a session, in a tariff's zone: no energy, no elapsed time, no
    /// power.
    #[must_use]
    pub fn new(zone: &TimeZone, at: time::OffsetDateTime) -> Self {
        Self {
            energy_kwh: Decimal::ZERO,
            elapsed_seconds: 0,
            at,
            local: zone.local(at),
            power_kw: None,
            reserving: None,
        }
    }

    /// The same state, after a session has delivered `energy_kwh` over
    /// `elapsed_seconds`.
    #[must_use]
    pub const fn after(mut self, energy_kwh: Decimal, elapsed_seconds: u64) -> Self {
        self.energy_kwh = energy_kwh;
        self.elapsed_seconds = elapsed_seconds;
        self
    }

    /// The same state, at an average power — `None` for a period with no
    /// duration, against which a power restriction cannot be judged.
    #[must_use]
    pub const fn at_power(mut self, power_kw: Option<Decimal>) -> Self {
        self.power_kw = power_kw;
        self
    }

    /// The same state, pricing a reservation rather than a session.
    #[must_use]
    pub const fn reserving(mut self, outcome: ReservationOutcome) -> Self {
        self.reserving = Some(outcome);
        self
    }
}

/// One priced line of a session: one dimension at one price.
///
/// [`Self::quantity`] is in the unit of the price, which for time is the hour. Most durations
/// have no exact decimal in hours: 25 minutes are `0.41666…`. [`Self::amount`] is therefore
/// computed from [`Self::base_quantity`], in whole seconds, and the identity that holds is
/// `base_quantity × unit_price / base_units_per_unit == amount`. [`Self::reconciles`] checks
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Line {
    /// What was charged for.
    pub dimension: Dimension,
    /// How much of it, in the unit [`Self::unit_price`] is quoted in (kWh, hours, one session),
    /// after any block rounding. Not rounded otherwise, and for time not always exact.
    pub quantity: Decimal,
    /// The same quantity in the dimension's base unit: kWh for energy, whole seconds for time, one
    /// for a flat fee. Exact, and what [`Self::amount`] was computed from.
    pub base_quantity: Decimal,
    /// The price per unit that was applied, in the unit [`Self::quantity`] is
    /// stated in.
    pub unit_price: Decimal,
    /// The amount, exact and unrounded.
    pub amount: Decimal,
    /// The VAT percentage, when the component carried one.
    pub vat: Option<Decimal>,
}

impl Line {
    /// How many base units make one of the unit the price is quoted in —
    /// 3600 for the time dimensions, one for everything else.
    #[must_use]
    pub const fn base_units_per_unit(dimension: Dimension) -> Decimal {
        match dimension {
            Dimension::Time | Dimension::ParkingTime => SECONDS_PER_HOUR,
            Dimension::Energy | Dimension::Flat => Decimal::ONE,
        }
    }

    /// Whether the base quantity at the unit price is exactly the amount.
    #[must_use]
    pub fn reconciles(&self) -> bool {
        self.base_quantity * self.unit_price / Self::base_units_per_unit(self.dimension)
            == self.amount
    }
}

/// A minimum or maximum the tariff imposed on the total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Adjustment {
    /// Whether the total was raised or capped.
    pub kind: AdjustmentKind,
    /// What the lines came to before it.
    pub lines_total: Decimal,
    /// The signed amount added to reach the bound. Positive for a minimum,
    /// negative for a maximum.
    pub amount: Decimal,
    /// The VAT rate applied to it: that of the largest line by amount.
    ///
    /// This is a choice, not a derivation. A minimum charge is economically more of whatever the
    /// session mostly was.
    pub vat: Option<Decimal>,
}

/// One part of an [`Adjustment`], as it lands in a single VAT category.
///
/// See [`Rated::adjustment_parts`], the only thing that produces one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct AdjustmentPart {
    /// The category this part falls in.
    pub vat: Option<Decimal>,
    /// The signed amount in it, in the tariff's own basis. Same sign as
    /// [`Adjustment::amount`], and the parts sum to it exactly.
    pub amount: Decimal,
}

/// Which bound moved the total.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum AdjustmentKind {
    /// The total was raised to the tariff's minimum.
    Minimum,
    /// The total was capped at the tariff's maximum.
    Maximum,
}

/// Something the rating had to assume, or refused to assume.
///
/// Serialisable, because a note travels with the record to the partner who settles against it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum RatingNote {
    /// A price the session's quantity cannot be multiplied by.
    ///
    /// `Decimal` panics on overflow, and a tariff can come from a partner. Nothing is charged for
    /// the dimension, and this note says so.
    PriceOutOfRange {
        /// Which dimension went unpriced.
        dimension: Dimension,
        /// What the session delivered, in the dimension's base unit.
        base_quantity: Decimal,
        /// The price that could not be applied.
        unit_price: Decimal,
    },

    /// A published bound whose figures the arithmetic cannot carry.
    ///
    /// OCPI sets no ceiling on a `PriceLimit` `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`, and one
    /// near `Decimal::MAX` would overflow in the tax split. The total stays unadjusted and both
    /// limits are left unapplied.
    LimitOutOfRange {
        /// Which of the two limits could not be carried.
        kind: AdjustmentKind,
        /// The limit as the tariff published it.
        limit: crate::tariff::PriceLimit,
    },

    /// A quantity the tariff did not price.
    ///
    /// No element with this dimension matched, and then there are "no costs for that Tariff
    /// Dimension" `[OCPI 2.3.0 §Tariff]`. One note per dimension, however many periods it covered.
    Unpriced {
        /// Which dimension went unpriced.
        dimension: Dimension,
        /// When the first unpriced period began.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        at: time::OffsetDateTime,
        /// How many periods it covered.
        periods: usize,
        /// How much went unpriced, in the dimension's base unit — kWh,
        /// whole seconds, one session — which is exact.
        base_quantity: Decimal,
    },
    /// An element restricts on average power, so the total depends on the periods passed.
    ///
    /// 60 kWh in an hour averages 60 kW; the same hour as two halves of 55 and 5 kWh averages 110
    /// and
    /// 10. Raised once per element, from the tariff alone.
    PowerJudgedPerPeriod {
        /// Which element, by position.
        index: usize,
        /// The lower bound, when it carries one.
        min_kw: Option<Decimal>,
        /// The upper bound, when it carries one.
        max_kw: Option<Decimal>,
    },
    /// An element was skipped because this build cannot evaluate one of its restrictions. It is
    /// never applied as if it were unrestricted.
    UnevaluableRestriction {
        /// Which element, by position.
        index: usize,
        /// The restrictions that could not be judged.
        restrictions: Vec<String>,
    },
    /// A duration was charged for that the station's clock cannot resolve, so it was not billed
    /// `[REA 6-A §3.1]`.
    ///
    /// Only this line is dropped. The energy still bills.
    DurationBelowResolution {
        /// Which time dimension.
        dimension: Dimension,
        /// What the periods measured, in whole seconds.
        measured_seconds: Decimal,
        /// The shortest span the clock may be billed for, in seconds.
        shortest_seconds: Decimal,
    },
    /// The operator withheld power from a vehicle that asked for it, and no dimension prices those
    /// seconds `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`.
    ///
    /// Reported because the session's clock ran on while the invoice prices less.
    WithheldNotPriced {
        /// How long, in whole seconds.
        seconds: Decimal,
        /// How many periods it was spread over.
        periods: usize,
    },
    /// A quantity was rounded up to the component's block size.
    ///
    /// The figures are in the dimension's base unit, kWh or whole seconds, as in
    /// [`Line::base_quantity`]: `emob_cdr::validate` subtracts them, and hours are not always
    /// exact. [`Display`](core::fmt::Display) converts to the unit a driver reads.
    RoundedToBlock {
        /// Which dimension.
        dimension: Dimension,
        /// What was actually used, in the dimension's base unit.
        actual: Decimal,
        /// What was billed, in the same unit. Never below `actual`.
        billed: Decimal,
    },
    /// The total was moved by a minimum or maximum.
    Adjusted(Adjustment),
    /// The minimum and the maximum both bind on this session and ask for opposite movements.
    ///
    /// The maximum is applied, because it is the ceiling the driver was shown `[AFIR Art. 5(4)]`.
    /// The lift the minimum asked for is reported.
    LimitsContradict {
        /// What the lines came to before either bound.
        lines_total: Decimal,
        /// The lift the minimum asked for, in the lines' own basis.
        minimum_asks: Decimal,
        /// The cut the maximum asked for, in the same basis. Negative.
        maximum_asks: Decimal,
    },
    /// A maximum asked for a cut deeper than the session's own total, and the total was held at
    /// zero: below it would be a payment to the driver.
    AdjustmentClampedAtZero {
        /// What the lines came to.
        lines_total: Decimal,
        /// The movement the bound asked for.
        asked: Decimal,
    },
    /// The bound was deeper than the tax category it is attributed to, so it is drawn from more
    /// than one.
    ///
    /// An EN 16931 allowance has one tax category (BT-95, BT-96), and `[BR-S-08]` subtracts it from
    /// that category's taxable amount, which must not go negative. [`Rated::adjustment_parts`]
    /// states the split. Reported because the split decides how much tax is due.
    AdjustmentSpread {
        /// The rate the bound is attributed to — the one drawn from first.
        vat: Option<Decimal>,
        /// What the lines at that rate came to.
        in_category: Decimal,
        /// The bound.
        amount: Decimal,
        /// How many categories it was drawn from, this one included.
        categories: usize,
    },
    /// A reservation's window ends before it starts.
    ///
    /// The window is taken as empty: no minutes are priced, and a `FLAT` reservation fee is still
    /// charged.
    ReservationWindowReversed {
        /// When the record says the reservation was made.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        from: time::OffsetDateTime,
        /// When it says it ended.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        to: time::OffsetDateTime,
    },
    /// A component carries a VAT rate of −100 % or below, from which no net-and-tax split can be
    /// computed.
    ///
    /// A gross amount is `net × (1 + rate/100)`. At zero or below, no positive gross corresponds to
    /// a positive net. The amount is still charged. Raised whether prices are quoted net or gross.
    VatRateNotUsable {
        /// Which dimension carried it.
        dimension: Dimension,
        /// The rate that arrived.
        rate: Decimal,
    },

    /// A limit published in the basis the prices are not quoted in, which this rating could not
    /// solve for.
    ///
    /// A bound has a figure before taxes and one after, and both apply
    /// `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`. The one in the tariff's own basis always
    /// binds. The other has no answer where:
    ///
    /// - the VAT rate of the category a lift lands in makes the other basis stand still, or
    /// - a rate below −100 % makes the gross fall as the net rises.
    BoundUnreachable {
        /// Which limit it was.
        kind: AdjustmentKind,
        /// The figure the tariff published, in the basis it published it in.
        target: Decimal,
    },
}

impl RatingNote {
    /// Whether this note belongs on the payer's bill, or only in a report to the operator.
    ///
    /// It concerns the payer when a quantity was billed differently from how it was measured
    /// `[AFIR Art. 5(4)]`. Everything else is a fault in the tariff or the record.
    ///
    /// | Note | Audience |
    /// |---|---|
    /// | [`Self::Unpriced`] | payer: delivered and not charged for |
    /// | [`Self::RoundedToBlock`] | payer: more billed than delivered |
    /// | [`Self::DurationBelowResolution`] | payer: a line dropped |
    /// | [`Self::WithheldNotPriced`] | payer: session time that is not billed |
    /// | [`Self::Adjusted`] | neither: already an EN 16931 allowance or charge |
    /// | every other variant | operator |
    #[must_use]
    pub const fn concerns_the_payer(&self) -> bool {
        matches!(
            self,
            Self::Unpriced { .. }
                | Self::RoundedToBlock { .. }
                | Self::DurationBelowResolution { .. }
                | Self::WithheldNotPriced { .. }
        )
    }
}

impl core::fmt::Display for RatingNote {
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per variant, and a note's sentence is the whole of \
                  what a settlement dispute is conducted with — splitting the \
                  table by group would hide which variants have a sentence and \
                  which do not"
    )]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Unpriced {
                dimension,
                at,
                periods,
                base_quantity,
            } => write!(
                f,
                "no tariff element prices {dimension:?} under the conditions of {periods} period(s) beginning {at}: {base_quantity} {} was not charged",
                dimension.base_unit()
            ),
            Self::LimitOutOfRange { kind, limit } => write!(
                f,
                "the {} price this tariff publishes is {limit}, whose own figures no decimal here can carry through a tax split [OCPI 2.3.0 §mod_tariffs_pricelimit_class]: the total is left unadjusted and neither limit was answered, because an adjustment against half a pair of bounds is a price nobody published",
                match kind {
                    AdjustmentKind::Minimum => "minimum",
                    AdjustmentKind::Maximum => "maximum",
                }
            ),
            Self::PriceOutOfRange {
                dimension,
                base_quantity,
                unit_price,
            } => write!(
                f,
                "{base_quantity} {} at a unit price of {unit_price} is a product no decimal here can hold, so {dimension:?} went unbilled: an energy is bounded at its own door and no measurement comes near that, which makes this a price nobody meant — check the tariff the partner sent rather than the session",
                dimension.base_unit()
            ),
            Self::PowerJudgedPerPeriod {
                index,
                min_kw,
                max_kw,
            } => write!(
                f,
                "element {index} restricts on average power ({}), which is a property of a period rather than of the session: unlike energy and duration a period carries no information about the power inside it, so there is nothing to cut at and this total is a function of the session at the resolution its periods carry — rate the periods the meter produced, not an average of them",
                match (min_kw, max_kw) {
                    (Some(min), Some(max)) => format!("{min}–{max} kW"),
                    (Some(min), None) => format!("from {min} kW"),
                    (None, Some(max)) => format!("below {max} kW"),
                    (None, None) => "no bound".to_owned(),
                }
            ),
            Self::UnevaluableRestriction {
                index,
                restrictions,
            } => write!(
                f,
                "element {index} carries restrictions this build cannot evaluate and was skipped: {restrictions:?}"
            ),
            Self::DurationBelowResolution {
                dimension,
                measured_seconds,
                shortest_seconds,
            } => write!(
                f,
                "{measured_seconds} s of {dimension} were not billed: the station's clock resolves no span shorter than {shortest_seconds} s, and a measured value below it is not one an invoice may use [REA 6-A §3.1]. The energy is unaffected"
            ),
            Self::WithheldNotPriced { seconds, periods } => write!(
                f,
                "{seconds} s across {periods} period(s) were priced by neither time dimension: the vehicle was asking for power and the point was not offering it, which is not the occupancy [AFIR Art. 5(4)] prices [OCPI 2.3.0 §mod_cdrs_chargingperiod_class]"
            ),
            Self::RoundedToBlock {
                dimension,
                actual,
                billed,
            } => {
                // The note carries base units because that is where the
                // difference is exact; a driver reads hours and kilowatt-hours,
                // so the division happens here and nowhere else.
                let per_unit = Line::base_units_per_unit(*dimension);
                write!(
                    f,
                    "{dimension:?} rounded up from {} to {} {}",
                    actual / per_unit,
                    billed / per_unit,
                    dimension.unit()
                )
            }
            Self::ReservationWindowReversed { from, to } => write!(
                f,
                "the reservation is recorded as running from {from} to {to}, which ends before it starts: no minutes were priced and the window was collapsed to its start"
            ),
            Self::VatRateNotUsable { dimension, rate } => write!(
                f,
                "{dimension:?} carries a VAT rate of {rate} %, at or below the −100 % that makes the gross-to-net factor zero: there is no positive gross for a positive net, so no net and tax can be computed from this amount"
            ),
            Self::BoundUnreachable { kind, target } => write!(
                f,
                "the tariff publishes a {} of {target} in the basis its prices are not quoted in, and this rating cannot solve for it: a VAT rate at or below −100 % leaves the other basis either immovable or falling as the movement deepens [OCPI 2.3.0 §mod_tariffs_pricelimit_class]. The limb in the tariff's own basis still binds",
                match kind {
                    AdjustmentKind::Minimum => "minimum",
                    AdjustmentKind::Maximum => "maximum",
                }
            ),
            Self::Adjusted(adjustment) => match adjustment.kind {
                AdjustmentKind::Minimum => write!(
                    f,
                    "the lines came to {}, raised by {} to the tariff minimum",
                    adjustment.lines_total, adjustment.amount
                ),
                AdjustmentKind::Maximum => write!(
                    f,
                    "the lines came to {}, capped by {} at the tariff maximum",
                    adjustment.lines_total, adjustment.amount
                ),
            },
            Self::LimitsContradict {
                lines_total,
                minimum_asks,
                maximum_asks,
            } => write!(
                f,
                "the tariff's own minimum and maximum both bind on a total of {lines_total}: the minimum asks for {minimum_asks} and the maximum for {maximum_asks} — the maximum was applied, because a published ceiling may not be raised"
            ),
            Self::AdjustmentClampedAtZero { lines_total, asked } => write!(
                f,
                "the tariff maximum asked for {asked} against lines of {lines_total}, which is a total below zero: the adjustment was held at -{lines_total}"
            ),
            Self::AdjustmentSpread {
                vat,
                in_category,
                amount,
                categories,
            } => write!(
                f,
                "the bound of {amount} is deeper than the {in_category} charged at {}, so it is drawn from {categories} VAT categories in the order the largest is drawn from first: one EN 16931 allowance per category (BG-20 is repeatable), rather than one category stating a negative taxable amount",
                match vat {
                    Some(rate) => format!("{rate} % VAT"),
                    None => "no stated VAT rate".to_owned(),
                }
            ),
        }
    }
}

/// One VAT category of a rated session. EN 16931 needs a taxable and a tax amount per rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TaxLine {
    /// The rate, as a percentage. Zero for anything untaxed.
    pub rate: Decimal,
    /// The taxable amount, rounded to the minor unit.
    pub net: Decimal,
    /// The tax on it, rounded to the minor unit.
    pub tax: Decimal,
    /// Net plus tax.
    pub gross: Decimal,
}

/// A rated session.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Rated {
    /// One line per dimension-and-price that applied, in the order
    /// `[AFIR Art. 5(4)]` prescribes.
    pub lines: Vec<Line>,
    /// The currency.
    pub currency: Currency,
    /// Whether the line amounts are gross or net.
    pub tax_included: TaxIncluded,
    /// The minimum or maximum that moved the total, if one did.
    pub adjustment: Option<Adjustment>,
    /// Anything the rating had to assume, or refused to.
    pub notes: Vec<RatingNote>,
}

impl Rated {
    /// The sum of the lines, exact and unrounded, before any bound.
    #[must_use]
    pub fn lines_total(&self) -> Decimal {
        self.lines.iter().map(|l| l.amount).sum()
    }

    /// The exact total, before rounding to the minor unit.
    #[must_use]
    pub fn exact_total(&self) -> Money {
        let adjustment = self.adjustment.map_or(Decimal::ZERO, |a| a.amount);
        Money::new(self.lines_total() + adjustment, self.currency)
    }

    /// The total, rounded once to the currency's minor unit: gross for [`TaxIncluded::Yes`], net
    /// for [`TaxIncluded::No`].
    ///
    /// An invoice uses [`Self::gross`], which rounds each VAT category and sums. With several rates
    /// the two can differ by a minor unit.
    #[must_use]
    pub fn total(&self) -> Money {
        self.exact_total().round_to_minor_unit()
    }

    /// Whether the lines sum to the total. False exactly when a minimum or maximum moved it; then
    /// [`Self::adjustment`] says by how much.
    #[must_use]
    pub fn lines_sum_to_total(&self) -> bool {
        self.adjustment.is_none()
    }

    /// The amount charged for one dimension, across every price it was charged
    /// at.
    #[must_use]
    pub fn amount_for(&self, dimension: Dimension) -> Option<Decimal> {
        let matching: Vec<Decimal> = self
            .lines
            .iter()
            .filter(|l| l.dimension == dimension)
            .map(|l| l.amount)
            .collect();
        if matching.is_empty() {
            None
        } else {
            Some(matching.into_iter().sum())
        }
    }

    /// The quantity charged for one dimension, across every price, in the unit
    /// the prices are quoted in.
    #[must_use]
    pub fn quantity_for(&self, dimension: Dimension) -> Decimal {
        self.lines
            .iter()
            .filter(|l| l.dimension == dimension)
            .map(|l| l.quantity)
            .sum()
    }

    /// The same in the dimension's base unit (kWh, whole seconds, one), which is exact. Sum this
    /// over several lines, not [`Self::quantity_for`].
    #[must_use]
    pub fn base_quantity_for(&self, dimension: Dimension) -> Decimal {
        self.lines
            .iter()
            .filter(|l| l.dimension == dimension)
            .map(|l| l.base_quantity)
            .sum()
    }

    /// What this rating says was delivered in one dimension, in its base unit:
    /// `base_quantity − block surplus + unpriced`.
    ///
    /// This is the figure to compare with a record. A `step_size` bills up to one block more than
    /// was delivered `[OCPI 2.3.0 §mod_cdrs_step_size]` ([`RatingNote::RoundedToBlock`]), and a
    /// dimension nothing matched is free `[OCPI 2.3.0 §Tariff]` ([`RatingNote::Unpriced`]). Any
    /// difference left means the price was computed for another session, which `emob_cdr::validate`
    /// blocks.
    #[must_use]
    pub fn accounted_quantity_for(&self, dimension: Dimension) -> Decimal {
        self.base_quantity_for(dimension) - self.block_surplus_for(dimension)
            + self.unpriced_for(dimension)
    }

    /// How much a `step_size` added to one dimension's billed quantity, in its base unit. Zero
    /// where no block applied.
    ///
    /// Read off [`RatingNote::RoundedToBlock`], because a reader of the record need not have the
    /// tariff.
    #[must_use]
    pub fn block_surplus_for(&self, dimension: Dimension) -> Decimal {
        self.notes
            .iter()
            .filter_map(|note| match note {
                RatingNote::RoundedToBlock {
                    dimension: rounded,
                    actual,
                    billed,
                } if *rounded == dimension => Some(billed - actual),
                _ => None,
            })
            .sum()
    }

    /// How much of one dimension no element priced, in the dimension's base
    /// unit. Zero where everything was priced.
    #[must_use]
    pub fn unpriced_for(&self, dimension: Dimension) -> Decimal {
        self.notes
            .iter()
            .filter_map(|note| match note {
                RatingNote::Unpriced {
                    dimension: unpriced,
                    base_quantity,
                    ..
                } if *unpriced == dimension => Some(*base_quantity),
                _ => None,
            })
            .sum()
    }

    /// Whether every line reproduces its own amount. Always true for a rating made here; a
    /// [`Rated`] inside a partner's CDR has to be checked.
    #[must_use]
    pub fn lines_reconcile(&self) -> bool {
        self.lines.iter().all(Line::reconciles)
    }

    /// The VAT breakdown, one entry per rate, rounded to the minor unit.
    ///
    /// A line with no VAT percentage, and every line under
    /// [`TaxIncluded::NotApplicable`], falls into the zero-rate entry.
    #[must_use]
    pub fn tax_summary(&self) -> Vec<TaxLine> {
        self.grouped_by_rate(
            self.lines.iter().map(|line| (line.vat, line.amount)).chain(
                self.adjustment_parts()
                    .into_iter()
                    .map(|part| (part.vat, part.amount)),
            ),
        )
    }

    /// The same breakdown for one dimension's lines, for a wire that states a cost per dimension
    /// (OCPI's `total_energy_cost`).
    ///
    /// One dimension can be charged at two VAT rates, so it is a breakdown and not one rate. The
    /// adjustment is not included: it belongs to the total, and [`Adjustment::vat`] records its
    /// category.
    #[must_use]
    pub fn tax_summary_for(&self, dimension: Dimension) -> Vec<TaxLine> {
        self.grouped_by_rate(
            self.lines
                .iter()
                .filter(|line| line.dimension == dimension)
                .map(|line| (line.vat, line.amount)),
        )
    }

    /// Where the [`Adjustment`] lands, category by category.
    ///
    /// An EN 16931 allowance has one tax category (BT-95, BT-96) and may be repeated (BG-20). A
    /// maximum deeper than its category is therefore split: a cap of € 3.00 on € 5.00 of energy at
    /// 19 % and a € 20.00 fee at 7 % takes € 22.00, more than the fee's category holds.
    ///
    /// The category of [`Adjustment::vat`] takes as much as it holds, then the others, largest
    /// first. That is the order the rating computed the bound in. A minimum is always one part.
    ///
    /// ```
    /// # use emob_tariff::{Chargeable, Dimension, Period, PriceComponent, PriceLimit};
    /// # use emob_tariff::{Tariff, TariffElement, TariffKind, TaxIncluded, rate};
    /// # use emob_core::{Currency, Energy, TimeZone};
    /// # use rust_decimal::Decimal;
    /// # use std::str::FromStr;
    /// # use time::macros::datetime;
    /// # let dec = |s: &str| Decimal::from_str(s).unwrap();
    /// # let tariff = Tariff {
    /// #     id: "capped".parse()?,
    /// #     currency: Currency::EUR,
    /// #     kind: TariffKind::Contract,
    /// #     time_zone: TimeZone::new("Europe/Berlin")?,
    /// #     tax_included: TaxIncluded::No,
    /// #     elements: vec![TariffElement::unrestricted(vec![
    /// #         PriceComponent::new(Dimension::Energy, dec("0.50")).with_vat(dec("19")),
    /// #         PriceComponent::new(Dimension::Flat, dec("20.00")).with_vat(dec("7")),
    /// #     ])],
    /// #     min_price: None,
    /// #     max_price: Some(PriceLimit { before_taxes: Some(dec("3.00")), after_taxes: None }),
    /// #     valid_from: None,
    /// #     valid_until: None, feed_back: None,
    /// # };
    /// # let session = Chargeable::new(vec![Period::charging(
    /// #     datetime!(2026-06-01 10:00 +2),
    /// #     datetime!(2026-06-01 11:00 +2),
    /// #     Energy::from_kwh(dec("10"))?,
    /// # )])?;
    /// let rated = rate(&tariff, &session);
    /// // € 22.00 off a € 20.00 fee at 7 % and € 5.00 of energy at 19 %.
    /// let parts = rated.adjustment_parts();
    /// assert_eq!(parts.len(), 2);
    /// assert_eq!((parts[0].vat, parts[0].amount), (Some(dec("7")), dec("-20.00")));
    /// assert_eq!((parts[1].vat, parts[1].amount), (Some(dec("19")), dec("-2.00")));
    /// // …and no category is left owing a negative taxable amount.
    /// assert!(rated.tax_summary().iter().all(|t| !t.net.is_sign_negative()));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn adjustment_parts(&self) -> Vec<AdjustmentPart> {
        let Some(adjustment) = self.adjustment else {
            return Vec::new();
        };
        // A minimum only adds, so no category gets negative. It can also arrive without any lines.
        if !adjustment.amount.is_sign_negative() {
            return vec![AdjustmentPart {
                vat: adjustment.vat,
                amount: adjustment.amount,
            }];
        }

        let mut remaining = -adjustment.amount;
        let mut parts: Vec<AdjustmentPart> = Vec::new();
        for (vat, available) in categories_for_bound(&self.lines, adjustment.vat) {
            if remaining <= Decimal::ZERO {
                break;
            }
            let take = remaining.min(available.max(Decimal::ZERO));
            if take.is_zero() {
                continue;
            }
            parts.push(AdjustmentPart { vat, amount: -take });
            remaining -= take;
        }
        // Never the case for a rating made here, because `bound` stops a cut at the lines' total. A
        // partner's `Rated` may say otherwise: the rest stays with the named category, and
        // `emob-billing` refuses it.
        if remaining > Decimal::ZERO {
            match parts.first_mut() {
                Some(first) => first.amount -= remaining,
                None => parts.push(AdjustmentPart {
                    vat: adjustment.vat,
                    amount: -remaining,
                }),
            }
        }
        parts
    }

    /// Group amounts by VAT rate and split each group, in ascending rate order.
    fn grouped_by_rate(
        &self,
        amounts: impl Iterator<Item = (Option<Decimal>, Decimal)>,
    ) -> Vec<TaxLine> {
        let mut groups: Vec<(Decimal, Decimal)> = Vec::new();
        for (rate, amount) in amounts {
            // A party outside a tax regime never reads the rate at all, so
            // every line falls into one zero-rated group.
            let rate = match self.tax_included {
                TaxIncluded::NotApplicable => Decimal::ZERO,
                TaxIncluded::Yes | TaxIncluded::No => rate.unwrap_or(Decimal::ZERO),
            };
            match groups.iter_mut().find(|(r, _)| *r == rate) {
                Some((_, total)) => *total += amount,
                None => groups.push((rate, amount)),
            }
        }

        groups.sort_by_key(|group| group.0);
        groups
            .into_iter()
            .map(|(rate, amount)| self.split_tax(rate, amount))
            .collect()
    }

    /// Split one group's amount into net, tax and gross.
    ///
    /// At a rate of exactly −100 % the factor `1 + rate/100` is zero and the division would panic.
    /// The amount is then reported unsplit, beside the [`RatingNote::VatRateNotUsable`] that
    /// [`rate`] raised.
    fn split_tax(&self, rate: Decimal, amount: Decimal) -> TaxLine {
        let round = |d: Decimal| Money::new(d, self.currency).round_to_minor_unit().amount();
        let factor = Decimal::ONE + rate / HUNDRED;
        let (net, gross) = match self.tax_included {
            // The amounts are gross: strip the tax out of them.
            TaxIncluded::Yes if !factor.is_zero() => (round(amount / factor), round(amount)),
            // The amounts are net: add the tax on.
            TaxIncluded::No => (round(amount), round(amount * factor)),
            // The rate that cannot be split, reported whole.
            TaxIncluded::Yes | TaxIncluded::NotApplicable => (round(amount), round(amount)),
        };
        TaxLine {
            rate,
            net,
            tax: gross - net,
            gross,
        }
    }

    /// The net and gross totals of the lines, not rounded.
    ///
    /// [`Self::tax_summary`] rounds each category, as a document must. A bound computed from those
    /// figures could differ by a cent between two slicings of one session.
    fn exact_bases(&self) -> (Decimal, Decimal) {
        let mut net = Decimal::ZERO;
        let mut gross = Decimal::ZERO;
        for (rate, amount) in self
            .lines
            .iter()
            .map(|line| (line.vat, line.amount))
            .chain(self.adjustment.map(|a| (a.vat, a.amount)))
        {
            let rate = match self.tax_included {
                TaxIncluded::NotApplicable => Decimal::ZERO,
                TaxIncluded::Yes | TaxIncluded::No => rate.unwrap_or(Decimal::ZERO),
            };
            let factor = Decimal::ONE + rate / HUNDRED;
            match self.tax_included {
                // Gross amounts: strip the tax out. At −100 % there is no split, and `split_tax`
                // reports the amount whole.
                TaxIncluded::Yes if !factor.is_zero() => {
                    net += amount / factor;
                    gross += amount;
                }
                TaxIncluded::No => {
                    net += amount;
                    gross += amount * factor;
                }
                TaxIncluded::Yes | TaxIncluded::NotApplicable => {
                    net += amount;
                    gross += amount;
                }
            }
        }
        (net, gross)
    }

    /// The taxable amount across every category. The rounding here only sets the scale, so a
    /// session without lines reads `0.00 EUR`.
    #[must_use]
    pub fn net(&self) -> Money {
        Money::new(
            self.tax_summary().iter().map(|t| t.net).sum(),
            self.currency,
        )
        .round_to_minor_unit()
    }

    /// The tax across every category.
    #[must_use]
    pub fn tax(&self) -> Money {
        Money::new(
            self.tax_summary().iter().map(|t| t.tax).sum(),
            self.currency,
        )
        .round_to_minor_unit()
    }

    /// What the driver pays.
    #[must_use]
    pub fn gross(&self) -> Money {
        Money::new(
            self.tax_summary().iter().map(|t| t.gross).sum(),
            self.currency,
        )
        .round_to_minor_unit()
    }

    /// One line per note, for an operator queue.
    pub fn reasons(&self) -> impl Iterator<Item = String> + '_ {
        self.notes.iter().map(ToString::to_string)
    }
}

/// Rate a session against a tariff.
///
/// ```
/// use emob_tariff::{Chargeable, Dimension, PriceComponent, Tariff, TariffKind, rate};
/// use emob_core::{Currency, Energy, TimeZone};
/// use rust_decimal::Decimal;
/// use std::str::FromStr;
/// use time::macros::datetime;
///
/// # let dec = |s: &str| Decimal::from_str(s).unwrap();
/// let tariff = Tariff::simple(
///     "ad-hoc".parse()?,
///     Currency::EUR,
///     TariffKind::AdHoc,
///     TimeZone::new("Europe/Berlin")?,
///     vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
/// );
///
/// let session = Chargeable::energy_only(
///     Energy::from_kwh(dec("29.500"))?,
///     datetime!(2026-01-02 10:00 +1),
///     datetime!(2026-01-02 10:30 +1),
/// )?;
///
/// let rated = rate(&tariff, &session);
/// assert_eq!(rated.total().to_string(), "14.46 EUR");
/// assert!(rated.lines_sum_to_total());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn rate(tariff: &Tariff, session: &Chargeable) -> Rated {
    rate_with(tariff, session, None)
}

/// Rate a reservation against a tariff.
///
/// Separate from [`rate`] because a reservation ends before the session begins, and its `TIME`
/// would compete with the session's for one dimension `[OCPI 2.3.0 §Tariff]`. Only `FLAT` and
/// `TIME` may price it `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`.
///
/// A reservation the driver used is priced by the `RESERVATION` elements. One that expired is
/// priced by both kinds in list order, and by nothing else: there is no session, so no session
/// fee. `min_price` and `max_price` bound a charging session and do not apply.
///
/// ```
/// use emob_tariff::{Dimension, PriceComponent, Reservation, Restrictions};
/// use emob_tariff::{ReservationRestriction, Tariff, TariffElement, TariffKind};
/// use emob_tariff::{TaxIncluded, rate_reservation};
/// use emob_core::{Currency, TimeZone};
/// use rust_decimal::Decimal;
/// use std::str::FromStr;
/// use time::macros::datetime;
///
/// # let dec = |s: &str| Decimal::from_str(s).unwrap();
/// let tariff = Tariff {
///     id: "with-reservation".parse()?,
///     currency: Currency::EUR,
///     kind: TariffKind::AdHoc,
///     time_zone: TimeZone::new("Europe/Berlin")?,
///     tax_included: TaxIncluded::No,
///     elements: vec![TariffElement {
///         components: vec![PriceComponent::new(Dimension::Time, dec("5.00"))],
///         restrictions: Restrictions {
///             reservation: Some(ReservationRestriction::Reservation),
///             ..Restrictions::default()
///         },
///     }],
///     min_price: None,
///     max_price: None,
///     valid_from: None,
///     valid_until: None, feed_back: None,
/// };
///
/// // Reserved at 10:00, plugged in at 10:15.
/// let held = Reservation::honoured(
///     datetime!(2026-01-02 10:00 +1),
///     datetime!(2026-01-02 10:15 +1),
/// );
/// assert_eq!(rate_reservation(&tariff, &held).total().to_string(), "1.25 EUR");
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn rate_reservation(tariff: &Tariff, reservation: &Reservation) -> Rated {
    // A window that ends before it starts is rated as empty, with a note: no minutes, but a `FLAT`
    // fee is still owed.
    let mut reversed = None;
    let window = if reservation.to < reservation.from {
        reversed = Some(RatingNote::ReservationWindowReversed {
            from: reservation.from,
            to: reservation.to,
        });
        reservation.from
    } else {
        reservation.to
    };

    // One interval without energy, as `Activity::Charging`, so that it feeds the `TIME` dimension.
    let Ok(window) = Chargeable::new(vec![Period::charging(
        reservation.from,
        window,
        Energy::ZERO,
    )]) else {
        // Unreachable: the only refusals are an empty list and a reversed
        // window, and both are ruled out above.
        return Rated {
            lines: Vec::new(),
            currency: tariff.currency,
            tax_included: tariff.tax_included,
            adjustment: None,
            notes: reversed.into_iter().collect(),
        };
    };
    let mut rated = rate_with(tariff, &window, Some(reservation.outcome));
    rated.notes.extend(reversed);
    rated
}

/// One [`Line`] per accumulator that priced anything, and a note for each that could not.
fn lines_of(accumulators: Vec<Accumulator>, notes: &mut Vec<RatingNote>) -> Vec<Line> {
    accumulators
        .into_iter()
        .filter(|acc| !acc.quantity.is_zero())
        .filter_map(|acc| {
            // Multiply, then divide: `price × seconds / 3600` is exact wherever it can be,
            // `price × (seconds / 3600)` is not.
            let per_display_unit = Line::base_units_per_unit(acc.dimension);
            let billed = acc.quantity;
            // `Decimal` panics on overflow, and a partner's price has no natural bound.
            // `usable_amount` leaves room for the VAT factor and for the lines of the other three
            // dimensions, so no later sum overflows.
            let Some(amount) = usable_amount(billed, acc.price, acc.vat) else {
                notes.push(RatingNote::PriceOutOfRange {
                    dimension: acc.dimension,
                    base_quantity: billed,
                    unit_price: acc.price,
                });
                return None;
            };
            Some(Line {
                dimension: acc.dimension,
                quantity: billed / per_display_unit,
                base_quantity: billed,
                unit_price: acc.price,
                amount: amount / per_display_unit,
                vat: acc.vat,
            })
        })
        .collect()
}

/// The rating, over a session or over a reservation.
fn rate_with(
    tariff: &Tariff,
    session: &Chargeable,
    reserving: Option<ReservationOutcome>,
) -> Rated {
    let mut notes = preflight(tariff);

    // One accumulator per (dimension, price, vat): a tiered session charges the
    // same dimension at two prices and the invoice has to show both.
    let mut accumulators: Vec<Accumulator> = Vec::new();
    // What nothing priced, one entry per dimension rather than per period.
    let mut unpriced: Vec<UnpricedTally> = Vec::new();
    let mut cumulative_energy = Decimal::ZERO;
    let mut elapsed_seconds: u64 = 0;
    let mut flat_charged = false;

    // Asked once: the dimensions this tariff prices anywhere, in the order
    // `[AFIR Art. 5(4)]` prescribes. A dimension no element carries is not a
    // dimension this session can be short of.
    let dimensions = tariff.dimensions();

    let periods = subdivide_at_thresholds(tariff, session.periods());
    for (index, period) in periods.iter().enumerate() {
        let mut state = SessionState::new(&tariff.time_zone, period.start)
            .after(cumulative_energy, elapsed_seconds)
            .at_power(period.average_power_kw());
        state.reserving = reserving;
        let seconds = Decimal::from(period.seconds());

        for &dimension in &dimensions {
            // In the dimension's base unit. Time is summed in seconds and divided by 3600 once,
            // after the price is applied: 35 minutes at 6.00/h are 3.50 exactly.
            let quantity = match dimension {
                Dimension::Energy => period.energy.kwh(),
                // Which time dimension a period feeds. Neither when the operator withheld the
                // power; see `Activity`.
                Dimension::Time | Dimension::ParkingTime => {
                    if Dimension::pricing(period.activity) == Some(dimension) {
                        seconds
                    } else {
                        Decimal::ZERO
                    }
                }
                Dimension::Flat if flat_charged => Decimal::ZERO,
                Dimension::Flat => Decimal::ONE,
            };
            if quantity.is_zero() {
                continue;
            }

            // Per dimension, not per element `[OCPI 2.3.0 §Tariff]`; see the module documentation.
            if let Some((_, component)) = matching_component(tariff, dimension, &state) {
                if dimension == Dimension::Flat {
                    flat_charged = true;
                }
                accumulate(&mut accumulators, component, quantity, index);
            } else {
                tally_unpriced(&mut unpriced, dimension, period.start, quantity);
            }
        }

        cumulative_energy += period.energy.kwh();
        elapsed_seconds += period.seconds();
    }

    // A flat fee that matched only in a later period was charged, so it is not reported as
    // unpriced.
    if flat_charged {
        unpriced.retain(|tally| tally.dimension != Dimension::Flat);
    }
    notes.extend(unpriced.into_iter().map(|tally| RatingNote::Unpriced {
        dimension: tally.dimension,
        at: tally.at,
        periods: tally.periods,
        base_quantity: tally.base_quantity,
    }));

    // The minutes the operator withheld, counted over the session's own periods: a threshold cut
    // does not change how many there were.
    let withheld_periods = session
        .periods()
        .iter()
        .filter(|p| p.activity == Activity::Withheld && p.seconds() > 0)
        .count();
    if withheld_periods > 0 {
        notes.push(RatingNote::WithheldNotPriced {
            seconds: Decimal::from(session.withheld_seconds()),
            periods: withheld_periods,
        });
    }

    // `[REA 6-A §3.1]` bounds what the station's clock measures. A reservation is timed by the
    // operator's own record, so the floor does not apply to it.
    if reserving.is_none() {
        drop_durations_below_resolution(&mut accumulators, session.clock, &mut notes);
    }

    // `step_size` applies once per session and family, not per price or period
    // `[OCPI 2.3.0 §mod_cdrs_step_size]`.
    apply_step_sizes(&mut accumulators, &mut notes);

    let mut lines = lines_of(accumulators, &mut notes);
    // Stable, so a tier keeps the order it was first charged in, inside the order of
    // `[AFIR Art. 5(4)]`.
    lines.sort_by_key(|l| l.dimension);

    // Built unadjusted first: the bounds before and after taxes both bind
    // `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`, and answering them needs the tax breakdown of
    // the lines.
    let mut rated = Rated {
        lines,
        currency: tariff.currency,
        tax_included: tariff.tax_included,
        adjustment: None,
        notes,
    };
    // `min_price` and `max_price` bound "a Charging Session with this tariff"
    // `[OCPI 2.3.0 §mod_tariffs_tariff_object]`, and a reservation is not one.
    if reserving.is_none() {
        let mut extra = Vec::new();
        let adjustment = bound(tariff, &rated, &mut extra);
        rated.notes.append(&mut extra);
        if let Some(adjustment) = adjustment {
            rated.notes.push(RatingNote::Adjusted(adjustment));
            rated.adjustment = Some(adjustment);
        }
    }
    rated
}

/// Drop a time dimension the station's own clock cannot resolve `[REA 6-A §3.1]`.
///
/// Judged per dimension on everything charged for, not per period: a session sampled every
/// second still measured its minutes.
fn drop_durations_below_resolution(
    accumulators: &mut Vec<Accumulator>,
    clock: ClockResolution,
    notes: &mut Vec<RatingNote>,
) {
    let shortest = Decimal::from(clock.shortest_billable_span().whole_seconds());
    for dimension in [Dimension::Time, Dimension::ParkingTime] {
        let measured: Decimal = accumulators
            .iter()
            .filter(|acc| acc.dimension == dimension)
            .map(|acc| acc.quantity)
            .sum();
        if !measured.is_zero() && measured < shortest {
            accumulators.retain(|acc| acc.dimension != dimension);
            notes.push(RatingNote::DurationBelowResolution {
                dimension,
                measured_seconds: measured,
                shortest_seconds: shortest,
            });
        }
    }
}

/// What is worth saying about a tariff before a session is touched — facts
/// about the document rather than about the arithmetic.
fn preflight(tariff: &Tariff) -> Vec<RatingNote> {
    let mut notes = Vec::new();

    for (index, element) in tariff.elements.iter().enumerate() {
        if !element.restrictions.is_evaluable() {
            notes.push(RatingNote::UnevaluableRestriction {
                index,
                restrictions: element.restrictions.unevaluable.clone(),
            });
        }
        // The answer to this restriction depends on the slicing. See
        // `RatingNote::PowerJudgedPerPeriod`.
        if element.restrictions.min_power_kw.is_some()
            || element.restrictions.max_power_kw.is_some()
        {
            notes.push(RatingNote::PowerJudgedPerPeriod {
                index,
                min_kw: element.restrictions.min_power_kw,
                max_kw: element.restrictions.max_power_kw,
            });
        }
        // A rate at or below −100 % has no net-and-tax split, on net and on gross prices alike. A
        // party outside a tax regime never reads the rate.
        if tariff.tax_included != TaxIncluded::NotApplicable {
            for component in &element.components {
                if let Some(rate) = component.vat
                    && !is_usable_vat(rate)
                {
                    notes.push(RatingNote::VatRateNotUsable {
                        dimension: component.dimension,
                        rate,
                    });
                }
            }
        }
    }

    notes
}

/// Every value in a tariff at which the answer to "which element applies" can
/// change.
struct Thresholds {
    energy: Vec<Decimal>,
    duration: Vec<u64>,
    clock: Vec<time::Time>,
    date: Vec<time::Date>,
}

impl Thresholds {
    /// Whether the tariff restricts on nothing a period can be cut at.
    fn is_empty(&self) -> bool {
        self.energy.is_empty()
            && self.duration.is_empty()
            && self.clock.is_empty()
            && self.date.is_empty()
    }

    /// Gather them once, across every element.
    fn of(tariff: &Tariff) -> Self {
        let mut out = Self {
            energy: Vec::new(),
            duration: Vec::new(),
            clock: Vec::new(),
            date: Vec::new(),
        };
        for element in &tariff.elements {
            let r = &element.restrictions;
            out.energy.extend(r.min_kwh.into_iter().chain(r.max_kwh));
            out.duration
                .extend(r.min_duration_s.into_iter().chain(r.max_duration_s));
            out.clock.extend(r.start_time.into_iter().chain(r.end_time));
            out.date.extend(r.start_date.into_iter().chain(r.end_date));
            // A weekday restriction changes at local midnight and names no date to cut at, so
            // midnight is added as a clock threshold: `clock_cut_offsets` then cuts every day the
            // period touches.
            if !r.days_of_week.is_empty() {
                out.clock.push(time::Time::MIDNIGHT);
            }
        }
        out
    }
}

/// Cut every period wherever a tariff threshold falls inside it, so that the price does not
/// depend on how the session was sliced.
///
/// Thresholds are energy, duration, [`Restrictions::start_time`], [`Restrictions::end_time`],
/// the midnights of [`Restrictions::start_date`] and [`Restrictions::end_date`], and every
/// local midnight where [`Restrictions::days_of_week`] is set.
///
/// Energy is exact at an energy threshold, time is exact at a clock threshold, and the other
/// quantity is apportioned assuming constant power. The pieces are differences of cumulative
/// values and add up to the original exactly.
///
/// A period can be too short to hold a threshold in whole seconds. The cut is made all the
/// same: one piece then has no duration and the exact energy.
fn subdivide_at_thresholds(tariff: &Tariff, periods: &[Period]) -> Vec<Period> {
    let thresholds = Thresholds::of(tariff);
    if thresholds.is_empty() {
        return periods.to_vec();
    }

    let mut out = Vec::with_capacity(periods.len());
    let mut cumulative_energy = Decimal::ZERO;
    let mut elapsed_seconds: u64 = 0;

    for period in periods {
        let seconds = period.seconds();
        let ceiling = cumulative_energy + period.energy.kwh();
        let cuts = usable_cuts(
            &cuts_inside(
                tariff,
                &thresholds,
                period,
                cumulative_energy,
                elapsed_seconds,
            ),
            seconds,
            cumulative_energy,
            ceiling,
        );
        divide(period, &cuts, cumulative_energy, ceiling, &mut out);
        cumulative_energy = ceiling;
        elapsed_seconds += seconds;
    }

    // Cutting a session divides it and does not change it.
    //
    // Compared at `APPORTIONED_SCALE`: a caller may pass an energy that already uses all
    // ninety-six bits of `Decimal`, and two such values cannot be added exactly.
    debug_assert_eq!(
        out.iter()
            .map(|p| p.energy)
            .sum::<Energy>()
            .kwh()
            .round_dp(APPORTIONED_SCALE),
        periods
            .iter()
            .map(|p| p.energy)
            .sum::<Energy>()
            .kwh()
            .round_dp(APPORTIONED_SCALE),
        "subdividing at thresholds must conserve the session's energy"
    );
    out
}

/// Every threshold inside one period, as an offset in whole seconds from its start and the
/// cumulative register value there. Unsorted and unfiltered; see [`usable_cuts`].
fn cuts_inside(
    tariff: &Tariff,
    thresholds: &Thresholds,
    period: &Period,
    cumulative_energy: Decimal,
    elapsed_seconds: u64,
) -> Vec<(u64, Decimal)> {
    let seconds = period.seconds();
    let energy = period.energy.kwh();
    let mut cuts: Vec<(u64, Decimal)> = Vec::new();

    // A period with no duration cannot be cut in time, and one that delivered
    // nothing has no energy boundary inside it.
    if seconds == 0 {
        return cuts;
    }

    // A duration threshold and a wall-clock threshold are both offsets into the period, and the
    // energy at either is apportioned the same way.
    let by_offset = |offset: u64, cuts: &mut Vec<(u64, Decimal)>| {
        if offset > 0 && offset < seconds {
            cuts.push((
                offset,
                apportion(cumulative_energy, energy, offset, seconds),
            ));
        }
    };
    for &threshold in &thresholds.duration {
        if let Some(offset) = threshold.checked_sub(elapsed_seconds) {
            by_offset(offset, &mut cuts);
        }
    }
    for offset in clock_cut_offsets(
        &tariff.time_zone,
        &thresholds.clock,
        &thresholds.date,
        period,
    ) {
        by_offset(offset, &mut cuts);
    }

    // An energy threshold is exact: the cut puts the threshold itself either
    // side, whatever the arithmetic of the surrounding period.
    if energy > Decimal::ZERO {
        for &threshold in &thresholds.energy {
            let delta = threshold - cumulative_energy;
            if delta > Decimal::ZERO && delta < energy {
                cuts.push((seconds_for(delta, energy, seconds), threshold));
            }
        }
    }
    cuts
}

/// The cuts that leave both the clock and the register running forwards, in order, each
/// dividing something.
///
/// An energy and a duration threshold can land in the same second and disagree about the energy
/// delivered by then; the first of the two is kept. A cut that divides the energy is kept even
/// where it divides no whole second.
///
/// A piece without a duration has no average power, so an element that restricts on power
/// cannot price it. Its energy is reported as [`RatingNote::Unpriced`].
fn usable_cuts(
    cuts: &[(u64, Decimal)],
    seconds: u64,
    cumulative_energy: Decimal,
    ceiling: Decimal,
) -> Vec<(u64, Decimal)> {
    let mut sorted = cuts.to_vec();
    sorted.sort_unstable();

    let mut boundary = (0_u64, cumulative_energy);
    sorted.retain(|&(offset, at_cut)| {
        let forwards =
            offset >= boundary.0 && offset <= seconds && at_cut >= boundary.1 && at_cut <= ceiling;
        // A cut closing neither a second nor a watt-hour opens an empty slice,
        // and one landing on the period's own end with nothing left over is the
        // final piece, which is emitted anyway.
        let divides = offset > boundary.0 || at_cut > boundary.1;
        let interior = offset < seconds || at_cut < ceiling;
        let usable = forwards && divides && interior;
        if usable {
            boundary = (offset, at_cut);
        }
        usable
    });
    sorted
}

/// One period as the slices its cuts divide it into.
///
/// The energies are differences of cumulative values and add up exactly. The last piece ends at
/// the period's own end, and an uncut period is passed through, because whole seconds would
/// lose a sub-second remainder.
fn divide(
    period: &Period,
    cuts: &[(u64, Decimal)],
    cumulative_energy: Decimal,
    ceiling: Decimal,
    out: &mut Vec<Period>,
) {
    if cuts.is_empty() {
        out.push(period.clone());
        return;
    }

    // Non-negative by the sweep; the clamp is unreachable and is here so this
    // cannot become a panic if that ever changes.
    let slice = |from: Decimal, to: Decimal| {
        Energy::from_kwh((to - from).max(Decimal::ZERO)).unwrap_or(Energy::ZERO)
    };

    let mut previous = (0_u64, cumulative_energy);
    for &(offset, at_cut) in cuts {
        out.push(Period {
            start: period.start + time::Duration::seconds(i64_of(previous.0)),
            end: period.start + time::Duration::seconds(i64_of(offset)),
            energy: slice(previous.1, at_cut),
            activity: period.activity,
        });
        previous = (offset, at_cut);
    }
    out.push(Period {
        start: period.start + time::Duration::seconds(i64_of(previous.0)),
        end: period.end,
        energy: slice(previous.1, ceiling),
        activity: period.activity,
    });
}

/// The offsets, in whole seconds from the period's start, at which a wall-clock restriction
/// changes which element applies.
///
/// Computed in the tariff's zone for every local day the period spans. When the clocks go back,
/// `02:30` occurs twice and both are cut; when they go forward, the cut is at the transition.
/// See [`TimeZone::instants_at`].
fn clock_cut_offsets(
    zone: &TimeZone,
    times: &[time::Time],
    dates: &[time::Date],
    period: &Period,
) -> Vec<u64> {
    // A corruption guard rather than a rule — a period spanning more than a year
    // is a clock fault, and the same bound the session split refuses one at.
    const MAX_DAYS: u16 = 366;

    if times.is_empty() && dates.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut push_if_inside = |candidate: time::OffsetDateTime| {
        if candidate > period.start && candidate < period.end {
            // Up to the next whole second: a cut before the boundary leaves the
            // piece after it starting in the old price, and that is what is matched.
            let into = candidate - period.start;
            let up = i64::from(into.subsec_nanoseconds() > 0);
            out.extend(u64::try_from(into.whole_seconds() + up));
        }
    };

    // A date restriction turns on at local midnight of the date it names. The
    // `push_if_inside` filter does the rest, so a date outside the period costs
    // one lookup and contributes nothing.
    for &date in dates {
        for candidate in zone.instants_at(date, time::Time::MIDNIGHT) {
            push_if_inside(candidate);
        }
    }

    // Every day the period touches, in the tariff zone's own calendar.
    let last = zone.local(period.end).date;
    let mut date = zone.local(period.start).date;
    for _ in 0..MAX_DAYS {
        for &clock in times {
            for candidate in zone.instants_at(date, clock) {
                push_if_inside(candidate);
            }
        }
        if date >= last {
            break;
        }
        let Some(next) = date.next_day() else { break };
        date = next;
    }

    out
}

/// How many whole seconds into a period `delta` kWh of its `energy` lands.
///
/// Kept strictly between the period's ends where it has a whole second between them, so both
/// pieces keep a duration and an average power. Otherwise the answer is 0 or `seconds`.
fn seconds_for(delta: Decimal, energy: Decimal, seconds: u64) -> u64 {
    use rust_decimal::prelude::ToPrimitive as _;
    let offset = (Decimal::from(seconds) * delta / energy)
        .round()
        .to_u64()
        .unwrap_or(0)
        .clamp(0, seconds);
    if seconds >= 2 {
        offset.clamp(1, seconds - 1)
    } else {
        offset
    }
}

/// Seconds as the signed count `time::Duration` takes. A period longer than
/// `i64::MAX` seconds cannot exist — `SplitError::ImplausiblyLong` refuses one
/// at a year — so the saturation is unreachable rather than lossy.
fn i64_of(seconds: u64) -> i64 {
    i64::try_from(seconds).unwrap_or(i64::MAX)
}

/// A dimension charged at one price, accumulating across periods.
///
/// `quantity` is in the dimension's base unit: kWh, seconds or one. That is also the unit
/// `step_size` has for time.
struct Accumulator {
    dimension: Dimension,
    price: Decimal,
    vat: Option<Decimal>,
    step_size: u32,
    quantity: Decimal,
    /// The index of the last period that fed this accumulator.
    ///
    /// A session's total is rounded with the step size of "the last relevant Price Component"
    /// `[OCPI 2.3.0 §mod_cdrs_step_size]`. On a tariff that switches back (day, night, day) that is
    /// not the last accumulator in the list.
    last_period: usize,
}

/// One dimension's unpriced quantity, accumulating across periods.
struct UnpricedTally {
    dimension: Dimension,
    at: time::OffsetDateTime,
    periods: usize,
    base_quantity: Decimal,
}

/// Record that a period's quantity in one dimension found no price.
fn tally_unpriced(
    into: &mut Vec<UnpricedTally>,
    dimension: Dimension,
    at: time::OffsetDateTime,
    quantity: Decimal,
) {
    if let Some(existing) = into.iter_mut().find(|t| t.dimension == dimension) {
        existing.periods += 1;
        // A flat fee is one fee however many periods failed to match it.
        // Everything else accumulates, because that is the quantity a dispute
        // is about.
        if dimension != Dimension::Flat {
            existing.base_quantity += quantity;
        }
    } else {
        into.push(UnpricedTally {
            dimension,
            at,
            periods: 1,
            base_quantity: quantity,
        });
    }
}

fn accumulate(
    into: &mut Vec<Accumulator>,
    component: &PriceComponent,
    quantity: Decimal,
    period: usize,
) {
    if let Some(existing) = into.iter_mut().find(|a| {
        a.dimension == component.dimension && a.price == component.price && a.vat == component.vat
    }) {
        existing.quantity += quantity;
        // A tariff that prices the same dimension twice at one price with two
        // block sizes is a tariff whose author meant the larger one.
        existing.step_size = existing.step_size.max(component.step_size);
        existing.last_period = period;
    } else {
        into.push(Accumulator {
            dimension: component.dimension,
            price: component.price,
            vat: component.vat,
            step_size: component.step_size,
            quantity,
            last_period: period,
        });
    }
}

/// The VAT rate a minimum or maximum inherits: that of the largest line by amount.
///
/// Without lines, as when a driver plugs in and draws nothing, it is the one rate all of the
/// tariff's components agree on ([`Tariff::vat_basis`]). Where they state none or disagree,
/// there is no rate and the answer is `None`.
fn adjustment_vat(tariff: &Tariff, lines: &[Line]) -> Option<Decimal> {
    if let Some(largest) = lines.iter().max_by_key(|l| l.amount.abs()) {
        return largest.vat;
    }
    tariff.vat_basis().stated()
}

/// The categories a bound is drawn from: the one [`adjustment_vat`] chose, then the others,
/// largest first.
///
/// Shared by [`bound`], which solves how far a limit moves the total, and
/// [`Rated::adjustment_parts`], which says where the movement lands.
fn categories_for_bound(
    lines: &[Line],
    chosen: Option<Decimal>,
) -> Vec<(Option<Decimal>, Decimal)> {
    let mut held: Vec<(Option<Decimal>, Decimal)> = Vec::new();
    for line in lines {
        match held.iter_mut().find(|(vat, _)| *vat == line.vat) {
            Some((_, total)) => *total += line.amount,
            None => held.push((line.vat, line.amount)),
        }
    }
    // Descending by what each holds, then the chosen one to the front. A
    // category holding nothing is left in: it contributes no room and taking
    // it out would make the order depend on the amounts twice.
    held.sort_by(|(_, left), (_, right)| right.cmp(left));
    if let Some(index) = held.iter().position(|(vat, _)| *vat == chosen) {
        let front = held.remove(index);
        held.insert(0, front);
    }
    held
}

/// The largest figure this module lets any total reach.
///
/// `Decimal` panics on overflow, and quantities, prices and limits can come from a partner. A
/// [`Rated`] has at most one line per [`Dimension`], of which there are four, so figures under
/// `Decimal::MAX / 4` can always be summed.
fn headroom() -> Decimal {
    const DIMENSIONS: u64 = 4;
    Decimal::MAX / Decimal::from(DIMENSIONS)
}

/// A line's amount, where every figure derived from it can be represented. With [`None`] the
/// dimension is not billed and [`RatingNote::PriceOutOfRange`] says why.
fn usable_amount(base_quantity: Decimal, price: Decimal, vat: Option<Decimal>) -> Option<Decimal> {
    let amount = base_quantity.checked_mul(price)?;
    (fits(amount, vat)).then_some(amount)
}

/// Whether a figure and everything derived from it stay inside [`headroom`].
fn fits(amount: Decimal, vat: Option<Decimal>) -> bool {
    let factor = Decimal::ONE + vat.unwrap_or(Decimal::ZERO) / HUNDRED;
    amount
        .checked_mul(factor)
        .is_some_and(|gross| gross.abs() <= headroom() && amount.abs() <= headroom())
}

/// Whether either published bound is one this crate cannot answer, noting it.
///
/// Both limits are then left unapplied: half a pair of bounds is a price nobody published.
fn refuses_its_own_limits(
    tariff: &Tariff,
    vat: Option<Decimal>,
    notes: &mut Vec<RatingNote>,
) -> bool {
    let mut refused = false;
    for (kind, limit) in [
        (AdjustmentKind::Minimum, tariff.min_price),
        (AdjustmentKind::Maximum, tariff.max_price),
    ] {
        if let Some(limit) = limit
            && !is_carryable_limit(limit, vat)
        {
            notes.push(RatingNote::LimitOutOfRange { kind, limit });
            refused = true;
        }
    }
    refused
}

/// Whether a published bound is one this crate can answer. OCPI sets no ceiling on it
/// `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`, and one near `Decimal::MAX` would overflow in
/// `split_tax`.
fn is_carryable_limit(limit: crate::tariff::PriceLimit, vat: Option<Decimal>) -> bool {
    [limit.before_taxes, limit.after_taxes]
        .into_iter()
        .flatten()
        .all(|figure| fits(figure, vat))
}

fn is_usable_vat(rate: Decimal) -> bool {
    Decimal::ONE + rate / HUNDRED > Decimal::ZERO
}

/// How far one unit in the basis the lines are quoted in moves the other basis.
fn per_unit_in_other_basis(basis: TaxIncluded, vat: Option<Decimal>) -> Decimal {
    let factor = Decimal::ONE + vat.unwrap_or(Decimal::ZERO) / HUNDRED;
    match basis {
        // Net lines: one net unit moves the gross by the factor — for any
        // factor, including zero, because a multiplication has no hole in it.
        TaxIncluded::No => factor,
        // Gross lines: one gross unit moves the net by its reciprocal.
        TaxIncluded::Yes if !factor.is_zero() => Decimal::ONE / factor,
        // At exactly −100 % the amount is its own net, as in [`Rated::split_tax`], so one unit
        // moves the other basis by one.
        TaxIncluded::Yes | TaxIncluded::NotApplicable => Decimal::ONE,
    }
}

/// How far the total has to move, in the lines' own basis, to move the other basis by `wanted`.
/// A lift is positive, a cut negative.
///
/// A lift lands in one category ([`adjustment_vat`]), so it is a division by that category's
/// factor. Where that factor is not positive there is no answer.
///
/// A cut deeper than its category continues into the next, which has another rate. The walk
/// along [`categories_for_bound`] spends each category until the rest fits, as
/// [`Rated::adjustment_parts`] does. A category at exactly −100 % on net prices is spent
/// without effect. One below −100 % would move the other basis the wrong way, and then there is
/// no answer.
fn movement_reaching(
    wanted: Decimal,
    basis: TaxIncluded,
    categories: &[(Option<Decimal>, Decimal)],
    chosen: Option<Decimal>,
) -> Option<Decimal> {
    if !wanted.is_sign_negative() {
        let per = per_unit_in_other_basis(basis, chosen);
        return (per > Decimal::ZERO).then(|| wanted / per);
    }
    // A descending segment makes the inversion ambiguous. Asked of every
    // category rather than of the one a solve happens to stop in, because which
    // it stops in is what the solve is for.
    if categories
        .iter()
        .any(|(vat, _)| per_unit_in_other_basis(basis, *vat).is_sign_negative())
    {
        return None;
    }

    let mut remaining = -wanted;
    let mut movement = Decimal::ZERO;
    for (vat, available) in categories {
        let available = (*available).max(Decimal::ZERO);
        if available.is_zero() {
            continue;
        }
        let per = per_unit_in_other_basis(basis, *vat);
        let segment = available * per;
        if remaining <= segment {
            // `per` is strictly positive here: a flat segment has `segment == 0`
            // and `remaining` is strictly positive, so this arm is unreachable
            // for it and the walk moves on to the next category.
            return Some(-(movement + remaining / per));
        }
        movement += available;
        remaining -= segment;
    }
    // Cutting everything does not reach the target, so this is the deepest cut there is.
    Some(-movement)
}

/// One limit, and everything solving its two limbs needs.
struct LimbContext<'a> {
    /// The limit being solved.
    limit: crate::tariff::PriceLimit,
    /// Which of the two it is — a floor or a ceiling.
    kind: AdjustmentKind,
    /// Whether the lines are quoted net.
    own_is_net: bool,
    /// The lines' own total, in their own basis.
    lines_total: Decimal,
    /// The same session in the basis the lines are not quoted in.
    other_total: Decimal,
    /// Which basis that is.
    basis: TaxIncluded,
    /// The order a cut is drawn in, and what each category holds.
    categories: &'a [(Option<Decimal>, Decimal)],
    /// The category the bound is attributed to.
    vat: Option<Decimal>,
}

/// What one limit's limbs ask for, in the lines' own basis. The caller takes the extreme of
/// them.
///
/// A limb that asks for a movement and has no answer is reported as
/// [`RatingNote::BoundUnreachable`].
fn limb_movements(context: &LimbContext<'_>, notes: &mut Vec<RatingNote>) -> Vec<Decimal> {
    let &LimbContext {
        limit,
        kind,
        own_is_net,
        lines_total,
        other_total,
        basis,
        categories,
        vat,
    } = context;

    let (own_target, other_target) = if own_is_net {
        (limit.before_taxes, limit.after_taxes)
    } else {
        (limit.after_taxes, limit.before_taxes)
    };

    let mut out = Vec::new();
    if let Some(target) = own_target {
        out.push(target - lines_total);
    }
    if let Some(target) = other_target {
        let wanted = target - other_total;
        match movement_reaching(wanted, basis, categories, vat) {
            Some(movement) => out.push(movement),
            None if binds(kind, wanted) => {
                notes.push(RatingNote::BoundUnreachable { kind, target });
            }
            None => {}
        }
    }
    out
}

/// Whether a limit's limb asks for a movement at all: a maximum binds by cutting, a minimum by
/// lifting.
const fn binds(kind: AdjustmentKind, wanted: Decimal) -> bool {
    match kind {
        AdjustmentKind::Maximum => wanted.is_sign_negative() && !wanted.is_zero(),
        AdjustmentKind::Minimum => !wanted.is_sign_negative() && !wanted.is_zero(),
    }
}

/// Apply the tariff's minimum and maximum, before and after taxes.
///
/// Both figures of a limit bind `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`. With two VAT
/// rates they are not proportional, and applying one alone can exceed the published maximum of
/// the other.
///
/// Each limb becomes a movement in the basis the lines are quoted in. The one in the tariff's
/// own basis is a subtraction; the other is solved by [`movement_reaching`].
fn bound(tariff: &Tariff, rated: &Rated, notes: &mut Vec<RatingNote>) -> Option<Adjustment> {
    let lines_total = rated.lines_total();
    let vat = adjustment_vat(tariff, &rated.lines);

    if refuses_its_own_limits(tariff, vat, notes) {
        return None;
    }

    // The totals before any adjustment, and not rounded: a cent of category rounding here would be
    // a cent on the price. See `Rated::exact_bases`.
    let (net, gross) = rated.exact_bases();

    // Which limb the lines are already quoted in — that one is exact, because
    // reaching it is a subtraction.
    let (own_is_net, other_total) = match tariff.tax_included {
        TaxIncluded::No => (true, gross),
        TaxIncluded::Yes => (false, net),
        // Outside a tax regime the two totals are one figure.
        TaxIncluded::NotApplicable => (true, lines_total),
    };

    // The order a cut is drawn in, and what each category holds. Computed once:
    // it is a fact about the lines, and both limbs of both limits read it.
    let categories = categories_for_bound(&rated.lines, vat);

    let mut movements = |limit: crate::tariff::PriceLimit, kind: AdjustmentKind| -> Vec<Decimal> {
        limb_movements(
            &LimbContext {
                limit,
                kind,
                own_is_net,
                lines_total,
                other_total,
                basis: tariff.tax_included,
                categories: &categories,
                vat,
            },
            notes,
        )
    };

    // Each limb bounds one number, the movement of the total. The minimum's limbs give a floor,
    // the maximum's a ceiling, and the answer is the movement closest to zero between them. They
    // are solved together, so that a lift cannot exceed the maximum nor a cut fall below the
    // minimum.
    let floor = tariff
        .min_price
        .and_then(|limit| movements(limit, AdjustmentKind::Minimum).into_iter().max());
    let ceiling = tariff
        .max_price
        .and_then(|limit| movements(limit, AdjustmentKind::Maximum).into_iter().min());

    // A tariff whose limits contradict each other: the published ceiling stands, in the customer's
    // favour.
    if let (Some(floor), Some(ceiling)) = (floor, ceiling)
        && floor > ceiling
    {
        notes.push(RatingNote::LimitsContradict {
            lines_total,
            minimum_asks: floor,
            maximum_asks: ceiling,
        });
    }
    let amount = match (floor, ceiling) {
        // Below the floor: lift to it. The ceiling, where there is one, has
        // already been found to be no lower.
        (Some(floor), _) if floor > Decimal::ZERO && ceiling.is_none_or(|c| floor <= c) => floor,
        // Above the ceiling: cut to it. This is also the contradiction's answer.
        (_, Some(ceiling)) if ceiling < Decimal::ZERO || floor.is_some_and(|f| f > ceiling) => {
            ceiling
        }
        // Inside the interval, so the lines already state a lawful price.
        _ => return None,
    };

    // A session cannot cost less than nothing: a negative total would be a payment to the driver.
    let amount = if lines_total + amount < Decimal::ZERO {
        notes.push(RatingNote::AdjustmentClampedAtZero {
            lines_total,
            asked: amount,
        });
        -lines_total
    } else {
        amount
    };
    if amount.is_zero() {
        return None;
    }

    // Where one category cannot hold the whole bound, the rest is drawn from the next one. The
    // note says so, because it decides how much tax is due.
    let in_category: Decimal = rated
        .lines
        .iter()
        .filter(|line| line.vat == vat)
        .map(|line| line.amount)
        .sum();
    if (in_category + amount).is_sign_negative() {
        // Counted with `adjustment_parts`, so the note and the split agree.
        let spread = Rated {
            adjustment: Some(Adjustment {
                kind: AdjustmentKind::Maximum,
                lines_total,
                amount,
                vat,
            }),
            lines: rated.lines.clone(),
            currency: rated.currency,
            tax_included: rated.tax_included,
            notes: Vec::new(),
        };
        notes.push(RatingNote::AdjustmentSpread {
            vat,
            in_category,
            amount,
            categories: spread.adjustment_parts().len(),
        });
    }

    Some(Adjustment {
        kind: if amount.is_sign_negative() {
            AdjustmentKind::Maximum
        } else {
            AdjustmentKind::Minimum
        },
        lines_total,
        amount,
        vat,
    })
}

/// Apply `step_size` once per session for `ENERGY` and once for `TIME` and `PARKING_TIME`
/// combined `[OCPI 2.3.0 §mod_cdrs_step_size]`.
///
/// The family's total is rounded with the block of "the last relevant Price Component", and the
/// surplus is billed at that component's price. Where both time dimensions occur, only the one
/// the session ended on is rounded.
fn apply_step_sizes(accumulators: &mut [Accumulator], notes: &mut Vec<RatingNote>) {
    round_family(accumulators, &[Dimension::Energy], notes);
    round_family(
        accumulators,
        &[Dimension::Time, Dimension::ParkingTime],
        notes,
    );
}

/// Round one family's total up to the block of the price component it ended on.
///
/// `FLAT` is in no family: `[OCPI 2.3.0 §mod_tariffs_tariffdimensiontype_enum]`
/// gives it no `step_size` unit to multiply.
fn round_family(
    accumulators: &mut [Accumulator],
    family: &[Dimension],
    notes: &mut Vec<RatingNote>,
) {
    // The dimension of the family this session ended on — the only one the
    // block applies to when the family has two.
    let Some(last) = accumulators
        .iter()
        .enumerate()
        .filter(|(_, a)| family.contains(&a.dimension) && !a.quantity.is_zero())
        .max_by_key(|(_, a)| a.last_period)
        .map(|(index, _)| index)
    else {
        return;
    };
    let dimension = accumulators[last].dimension;
    let step_size = accumulators[last].step_size;
    if step_size <= 1 {
        return;
    }

    let per_base_unit = match dimension {
        Dimension::Energy => WH_PER_KWH,
        Dimension::Time | Dimension::ParkingTime => Decimal::ONE,
        Dimension::Flat => return,
    };
    let exact: Decimal = accumulators
        .iter()
        .filter(|a| a.dimension == dimension)
        .map(|a| a.quantity)
        .sum();

    // Rounded to `APPORTIONED_SCALE`, a nanowatt-hour, before the ceiling. Two slicings of one
    // session can differ by 10⁻²⁷ kWh, and the ceiling would turn that into a whole block.
    let measured = exact.round_dp(APPORTIONED_SCALE);
    let step = Decimal::from(step_size);
    let billed = (measured * per_base_unit / step).ceil() * step / per_base_unit;
    if billed == measured {
        return;
    }

    // The surplus is billed at the last price. It is measured from `exact`, so the billed total is
    // a whole number of blocks.
    accumulators[last].quantity += billed - exact;

    // In the base unit, because a reader subtracts the two figures and 2100 seconds have no exact
    // decimal in hours.
    notes.push(RatingNote::RoundedToBlock {
        dimension,
        actual: measured,
        billed,
    });
}

/// The price component that prices one dimension in a given session state, and the index of its
/// element: the first element with the dimension whose restrictions match
/// `[OCPI 2.3.0 §Tariff]`.
///
/// Public so that [`crate::display`] and the OCPP tariff select by the same rule.
#[must_use]
pub fn matching_component<'a>(
    tariff: &'a Tariff,
    dimension: Dimension,
    state: &SessionState,
) -> Option<(usize, &'a PriceComponent)> {
    tariff.elements.iter().enumerate().find_map(|(index, e)| {
        // The dimension first, the restrictions second: an element that does
        // not price this dimension is not a candidate at all, so whether its
        // restrictions match is not a question worth asking.
        let component = e.component(dimension)?;
        element_matches(e, state).then_some((index, component))
    })
}

/// Whether an element's restrictions admit a session state. Public so that [`crate::display`]
/// selects by the same rule.
#[must_use]
pub fn element_matches(element: &TariffElement, state: &SessionState) -> bool {
    matches_restrictions(&element.restrictions, state)
}

fn matches_restrictions(r: &Restrictions, state: &SessionState) -> bool {
    // An element whose conditions cannot be checked is one whose prices must
    // not be applied. Treating it as unrestricted would apply a night rate at
    // noon on the strength of a field this build did not understand.
    if !r.is_evaluable() {
        return false;
    }

    // First, because it decides what is being priced: "When this field is present, the Tariff
    // Element describes reservation costs" `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`.
    #[allow(
        clippy::match_same_arms,
        reason = "one arm per rule of the specification; collapsing them by \
                  return value would make the table unreadable"
    )]
    match (r.reservation, state.reserving) {
        // An ordinary session, priced by ordinary elements.
        (None, None) => {}
        // A reservation element never prices a session, nor a session element a reservation.
        (Some(_), None) | (None, Some(_)) => return false,
        // A reservation the driver used is priced by `RESERVATION` only.
        (
            Some(crate::tariff::ReservationRestriction::ReservationExpires),
            Some(ReservationOutcome::Honoured),
        ) => return false,
        // An expired reservation is priced by both kinds, in list order.
        (Some(_), Some(_)) => {}
    }

    if r.is_unrestricted() {
        return true;
    }

    if r.min_kwh.is_some_and(|min| state.energy_kwh < min)
        || r.max_kwh.is_some_and(|max| state.energy_kwh >= max)
    {
        return false;
    }

    if r.min_duration_s
        .is_some_and(|min| state.elapsed_seconds < min)
        || r.max_duration_s
            .is_some_and(|max| state.elapsed_seconds >= max)
    {
        return false;
    }

    if r.min_power_kw.is_some() || r.max_power_kw.is_some() {
        // A period with no duration has no power, and a power restriction
        // cannot be judged against it.
        let Some(power) = state.power_kw else {
            return false;
        };
        if r.min_power_kw.is_some_and(|min| power < min)
            || r.max_power_kw.is_some_and(|max| power >= max)
        {
            return false;
        }
    }

    // All of these read the wall clock of the tariff's zone, never the timestamp's offset.
    let date = state.local.date;
    if r.start_date.is_some_and(|from| date < from) || r.end_date.is_some_and(|to| date >= to) {
        return false;
    }

    if !r.days_of_week.is_empty() && !r.days_of_week.contains(&state.local.weekday) {
        return false;
    }

    // `end_time` is exclusive, but `00:00` means the end of the day: "to stop at end of the day
    // use: 00:00" `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`.
    let ends_at_midnight = r.end_time == Some(time::Time::MIDNIGHT);
    let clock = state.local.time;
    match (r.start_time, r.end_time) {
        // "Until the end of the day", however it was written.
        (Some(from), Some(_)) if ends_at_midnight => {
            if clock < from {
                return false;
            }
        }
        (None, Some(_)) if ends_at_midnight => {}
        (Some(from), Some(to)) if from <= to => {
            // An ordinary window inside one day.
            if clock < from || clock >= to {
                return false;
            }
        }
        (Some(from), Some(to)) => {
            // A window that wraps midnight, such as 22:00 to 06:00.
            if clock < from && clock >= to {
                return false;
            }
        }
        (Some(from), None) if clock < from => return false,
        (None, Some(to)) if clock >= to => return false,
        _ => {}
    }

    true
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_reversed_reservation_window_still_owes_its_flat_fee_and_says_so() {
        // A partner's record with `to` before `from`: the flat fee is owed and the fault is noted.
        let tariff = Tariff {
            id: "r".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::No,
            elements: vec![TariffElement {
                components: vec![
                    PriceComponent::new(Dimension::Flat, dec("2.00")),
                    PriceComponent::new(Dimension::Time, dec("6.00")),
                ],
                restrictions: Restrictions {
                    reservation: Some(crate::tariff::ReservationRestriction::Reservation),
                    ..Restrictions::default()
                },
            }],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };

        let reversed = Reservation::honoured(
            time::macros::datetime!(2026-01-02 10:30 +1),
            time::macros::datetime!(2026-01-02 10:00 +1),
        );
        let rated = rate_reservation(&tariff, &reversed);

        assert_eq!(
            rated.total().to_string(),
            "2.00 EUR",
            "the fee is still owed"
        );
        assert_eq!(
            rated.quantity_for(Dimension::Time),
            Decimal::ZERO,
            "and no minutes are invented"
        );
        assert!(
            rated
                .notes
                .iter()
                .any(|n| matches!(n, RatingNote::ReservationWindowReversed { .. })),
            "{:?}",
            rated.notes
        );
    }
    use super::*;
    use crate::tariff::PriceLimit;
    use crate::tariff::{TariffKind, TaxIncluded};
    use rust_decimal::prelude::FromStr;
    use time::macros::datetime;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn kwh(s: &str) -> Energy {
        Energy::from_kwh(dec(s)).unwrap()
    }

    fn at(minute: i64) -> time::OffsetDateTime {
        datetime!(2026-01-02 10:00 +1) + time::Duration::minutes(minute)
    }

    fn ad_hoc(components: Vec<PriceComponent>) -> Tariff {
        Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            components,
        )
    }

    fn tiered(elements: Vec<TariffElement>) -> Tariff {
        Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements,
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        }
    }

    fn session(energy: &str) -> Chargeable {
        Chargeable::energy_only(kwh(energy), at(0), at(30)).unwrap()
    }

    #[test]
    fn energy_is_rated_exactly() {
        let t = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        let r = rate(&t, &session("29.500"));

        assert_eq!(r.lines.len(), 1);
        assert_eq!(r.lines[0].amount, dec("14.45500"));
        assert_eq!(r.exact_total().amount(), dec("14.45500"));
        assert_eq!(r.total().to_string(), "14.46 EUR");
        assert!(r.lines_sum_to_total());
    }

    #[test]
    fn a_span_the_clock_cannot_resolve_is_not_billed_and_the_energy_is() {
        // Thirty seconds of occupancy are below the sixty-second cap `[REA 6-A §3.1]`: that line
        // goes, the kilowatt-hours stay.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
        ]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(30), kwh("15")),
            Period::parked(at(30), at(30) + time::Duration::seconds(30)),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.amount_for(Dimension::ParkingTime), None);
        assert_eq!(r.amount_for(Dimension::Energy), Some(dec("7.35")));
        assert!(
            r.notes.iter().any(|n| matches!(
                n,
                RatingNote::DurationBelowResolution {
                    dimension: Dimension::ParkingTime,
                    ..
                }
            )),
            "{:?}",
            r.notes
        );
        assert!(r.reasons().any(|n| n.contains("REA 6-A")));

        // A station whose type approval states a better figure bills it.
        let precise = ClockResolution::stated(time::Duration::seconds(10)).unwrap();
        let r = rate(&t, &s.clone().with_clock(precise));
        assert_eq!(r.amount_for(Dimension::ParkingTime), Some(dec("0.05")));
        assert!(r.notes.is_empty(), "{:?}", r.notes);

        // The floor applies to the measurement as a whole: two half-minutes are a minute.
        let sampled = Chargeable::new(vec![
            Period::charging(at(0), at(30), kwh("15")),
            Period::parked(at(30), at(30) + time::Duration::seconds(30)),
            Period::parked(at(30) + time::Duration::seconds(30), at(31)),
        ])
        .unwrap();
        assert_eq!(
            rate(&t, &sampled).amount_for(Dimension::ParkingTime),
            Some(dec("0.10"))
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn a_session_arrives_through_the_constructor_that_refuses_an_overlap() {
        // Two periods covering one minute would charge it twice, so `Deserialize` goes through
        // `Chargeable::new`.
        let overlapping = r#"{"periods":[
            {"start":"2026-01-02T10:00:00+01:00","end":"2026-01-02T10:30:00+01:00",
             "energy":"10.000","activity":"charging"},
            {"start":"2026-01-02T10:15:00+01:00","end":"2026-01-02T10:45:00+01:00",
             "energy":"10.000","activity":"charging"}]}"#;
        assert!(serde_json::from_str::<Chargeable>(overlapping).is_err());
        assert!(serde_json::from_str::<Chargeable>(r#"{"periods":[]}"#).is_err());

        // An ordinary session still reads, with the clock its record states.
        let ordinary = r#"{"periods":[
            {"start":"2026-01-02T10:00:00+01:00","end":"2026-01-02T10:30:00+01:00",
             "energy":"10.000","activity":"charging"}],"clock":10}"#;
        let session: Chargeable = serde_json::from_str(ordinary).unwrap();
        assert_eq!(session.periods().len(), 1);
        assert_eq!(
            session.clock().shortest_billable_span(),
            time::Duration::seconds(10)
        );
    }

    #[test]
    fn a_reservation_is_not_judged_against_the_stations_metering_clock() {
        // `[REA 6-A §3.1]` bounds what the station's clock measures, and no meter observes a
        // reservation. Forty-five seconds of one are billed.
        let t = Tariff {
            id: "with-reservation".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::No,
            elements: vec![TariffElement {
                components: vec![PriceComponent::new(Dimension::Time, dec("5.00"))],
                restrictions: Restrictions {
                    reservation: Some(crate::tariff::ReservationRestriction::Reservation),
                    ..Restrictions::default()
                },
            }],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };

        let brief = Reservation::honoured(at(0), at(0) + time::Duration::seconds(45));
        let rated = rate_reservation(&t, &brief);
        assert_eq!(
            rated.total().to_string(),
            "0.06 EUR",
            "45 s at 5.00/h, charged"
        );
        assert!(
            !rated
                .notes
                .iter()
                .any(|n| matches!(n, RatingNote::DurationBelowResolution { .. })),
            "{:?}",
            rated.notes
        );

        // The floor still governs the session beside it, on the same tariff.
        let session = Chargeable::new(vec![
            Period::charging(at(0), at(30), kwh("15")),
            Period::parked(at(30), at(30) + time::Duration::seconds(45)),
        ])
        .unwrap();
        let occupancy = Tariff::simple(
            "occupancy".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::ParkingTime, dec("5.00"))],
        );
        assert!(
            rate(&occupancy, &session)
                .notes
                .iter()
                .any(|n| matches!(n, RatingNote::DurationBelowResolution { .. })),
        );
    }

    #[test]
    fn a_block_rounding_states_its_figures_in_the_unit_a_difference_is_exact_in() {
        // `emob_cdr::validate` subtracts the block from what was billed, so the figures are in the
        // base unit: 2100 s have no exact decimal in hours.
        let t = Tariff::simple(
            "blocks".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::ParkingTime, dec("6.00")).with_step_size(3600)],
        );
        let s = Chargeable::new(vec![Period::parked(at(0), at(35))]).unwrap();
        let rated = rate(&t, &s);

        let note = rated
            .notes
            .iter()
            .find_map(|n| match n {
                RatingNote::RoundedToBlock { actual, billed, .. } => Some((*actual, *billed)),
                _ => None,
            })
            .expect("the block rounded");
        assert_eq!(note, (dec("2100"), dec("3600")), "whole seconds, exactly");
        assert_eq!(
            rated.block_surplus_for(Dimension::ParkingTime),
            dec("1500"),
            "and the difference is exact, which it is not in hours"
        );
        // The sentence a driver reads is still in hours.
        assert!(
            rated.reasons().any(|r| r.ends_with(" h")),
            "{:?}",
            rated.reasons().collect::<Vec<_>>()
        );

        // What was billed, less the block, plus what nothing priced, is what was delivered.
        assert_eq!(
            rated.accounted_quantity_for(Dimension::ParkingTime),
            dec("2100")
        );
    }

    #[test]
    fn what_a_rating_says_was_delivered_is_what_it_charged_plus_what_it_gave_away() {
        // "The first 10 kWh are free, then 0.49", written without an energy element for the first
        // ten. The rating charges twenty of thirty and reports ten; together they are the session.
        let t = Tariff {
            id: "promo".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
                restrictions: Restrictions {
                    min_kwh: Some(dec("10")),
                    ..Restrictions::default()
                },
            }],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        let s = Chargeable::energy_only(kwh("30.000"), at(0), at(60)).unwrap();
        let rated = rate(&t, &s);

        assert_eq!(rated.base_quantity_for(Dimension::Energy), dec("20.000"));
        assert_eq!(rated.unpriced_for(Dimension::Energy), dec("10.000"));
        assert_eq!(rated.block_surplus_for(Dimension::Energy), Decimal::ZERO);
        assert_eq!(
            rated.accounted_quantity_for(Dimension::Energy),
            dec("30.000"),
            "the whole session is accounted for: charged, or named as unpriced"
        );
        assert_eq!(rated.total().to_string(), "9.80 EUR");
    }

    #[test]
    fn a_tiered_tariff_charges_each_tier_at_its_own_price() {
        // "The first 10 kWh at 0.39, the rest at 0.59": a 30 kWh session pays 0.39 for ten and 0.59
        // for twenty.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("10")),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.59"))]),
        ]);

        // Three ten-kilowatt-hour periods: the first crosses into the second
        // tier, the rest sit in it.
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(15), kwh("10")),
            Period::charging(at(15), at(30), kwh("10")),
            Period::charging(at(30), at(45), kwh("10")),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.lines.len(), 2, "two prices, two lines: {:?}", r.lines);
        assert_eq!(r.lines[0].unit_price, dec("0.39"));
        assert_eq!(r.lines[0].quantity, dec("10"));
        assert_eq!(r.lines[1].unit_price, dec("0.59"));
        assert_eq!(r.lines[1].quantity, dec("20"));
        assert_eq!(r.exact_total().amount(), dec("15.70")); // 3.90 + 11.80
        assert_eq!(
            r.quantity_for(Dimension::Energy),
            dec("30"),
            "and the energy still conserves across the tiers"
        );
    }

    #[test]
    fn a_tier_boundary_inside_a_period_is_cut_at_the_threshold() {
        // One period of thirty kilowatt-hours still pays 0.39 for the first ten.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("10")),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.59"))]),
        ]);

        let one_period = Chargeable::new(vec![Period::charging(at(0), at(45), kwh("30"))]).unwrap();
        let r = rate(&t, &one_period);

        assert_eq!(r.lines.len(), 2, "{:?}", r.lines);
        assert_eq!(r.lines[0].quantity, dec("10"), "exactly at the threshold");
        assert_eq!(r.lines[0].unit_price, dec("0.39"));
        assert_eq!(r.lines[1].quantity, dec("20"));
        assert_eq!(r.lines[1].unit_price, dec("0.59"));
        assert_eq!(r.exact_total().amount(), dec("15.70"));
    }

    #[test]
    fn the_same_session_costs_the_same_however_it_is_sliced() {
        // The property that makes the cut worth making: one period, three
        // periods, or ninety-six quarter hours all come to the same money, and
        // the energy still conserves across the tiers.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("10")),
                    ..Restrictions::default()
                },
            },
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("25")),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.59"))]),
        ]);

        let expected = rate(
            &t,
            &Chargeable::new(vec![Period::charging(at(0), at(48), kwh("36"))]).unwrap(),
        )
        .exact_total()
        .amount();
        // 10 × 0.39 + 15 × 0.49 + 11 × 0.59 = 3.90 + 7.35 + 6.49
        assert_eq!(expected, dec("17.74"));

        for slices in [2_i64, 3, 4, 6, 12, 16, 48] {
            let step = 48 / slices;
            let periods: Vec<Period> = (0..slices)
                .map(|i| {
                    Period::charging(
                        at(i * step),
                        at((i + 1) * step),
                        kwh(&(dec("36") / Decimal::from(slices)).to_string()),
                    )
                })
                .collect();
            let r = rate(&t, &Chargeable::new(periods).unwrap());
            assert_eq!(
                r.exact_total().amount(),
                expected,
                "{slices} slices priced differently"
            );
            assert_eq!(
                r.quantity_for(Dimension::Energy),
                dec("36"),
                "{slices} slices lost energy across the tiers"
            );
        }
    }

    #[test]
    fn a_time_of_day_boundary_inside_a_period_is_cut_too() {
        // A night rate begins at 22:00 also inside one period from 21:00 to 23:00.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.30"))],
                restrictions: Restrictions {
                    start_time: Some(time::macros::time!(22:00)),
                    end_time: Some(time::macros::time!(06:00)),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.50"))]),
        ]);

        let evening =
            |minute: i64| datetime!(2026-01-02 21:00 +1) + time::Duration::minutes(minute);

        // 21:00 → 23:00, 20 kWh, as one period and as two. 10 × 0.50 + 10 × 0.30.
        let coarse =
            Chargeable::new(vec![Period::charging(evening(0), evening(120), kwh("20"))]).unwrap();
        let fine = Chargeable::new(vec![
            Period::charging(evening(0), evening(60), kwh("10")),
            Period::charging(evening(60), evening(120), kwh("10")),
        ])
        .unwrap();

        assert_eq!(rate(&t, &coarse).exact_total().amount(), dec("8.00"));
        assert_eq!(
            rate(&t, &coarse).exact_total(),
            rate(&t, &fine).exact_total(),
            "a price that depends on the granularity of the input is not a price"
        );
        // Two prices applied, so a tiered invoice has two lines to show.
        assert_eq!(rate(&t, &coarse).lines.len(), 2);
        assert_eq!(
            rate(&t, &coarse).quantity_for(Dimension::Energy),
            dec("20"),
            "the cut divides the session, it does not change it"
        );
    }

    #[test]
    fn a_clock_boundary_is_met_by_a_session_that_starts_within_a_second() {
        // Cut a fraction early, the piece after 22:00 would start at 21:59:59.4 and take the day
        // rate.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.30"))],
                restrictions: Restrictions {
                    start_time: Some(time::macros::time!(22:00)),
                    end_time: Some(time::macros::time!(06:00)),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.50"))]),
        ]);
        let session = Chargeable::new(vec![Period::charging(
            datetime!(2026-01-02 21:00:00.4 +1),
            datetime!(2026-01-02 23:00:00.4 +1),
            kwh("20"),
        )])
        .unwrap();
        assert_eq!(rate(&t, &session).exact_total().amount(), dec("8.00"));
    }

    #[test]
    fn a_clock_boundary_is_cut_on_every_day_a_period_spans() {
        // A 22:00 threshold is a threshold on every day there is. An overnight
        // session crosses 22:00 once and 06:00 once, on different dates, and
        // walking only the first day would leave the morning boundary uncut.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.30"))],
                restrictions: Restrictions {
                    start_time: Some(time::macros::time!(22:00)),
                    end_time: Some(time::macros::time!(06:00)),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.50"))]),
        ]);

        // 21:00 Friday → 07:00 Saturday: one hour day, eight hours night, one
        // hour day. 1 kWh an hour, so 2 × 0.50 + 8 × 0.30 = 3.40.
        let start = datetime!(2026-01-02 21:00 +1);
        let s = Chargeable::new(vec![Period::charging(
            start,
            start + time::Duration::hours(10),
            kwh("10"),
        )])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.exact_total().amount(), dec("3.40"));
        assert_eq!(r.quantity_for(Dimension::Energy), dec("10"));
    }

    #[test]
    fn a_date_restriction_is_cut_at_its_own_midnight() {
        // A price that starts on the third does not reach back into the second.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.60"))],
                restrictions: Restrictions {
                    start_date: Some(time::macros::date!(2026 - 01 - 03)),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.40"))]),
        ]);

        // 23:00 → 01:00 across midnight, 2 kWh. One at 0.40, one at 0.60.
        let start = datetime!(2026-01-02 23:00 +1);
        let s = Chargeable::new(vec![Period::charging(
            start,
            start + time::Duration::hours(2),
            kwh("2"),
        )])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.exact_total().amount(), dec("1.00"));
        assert_eq!(r.quantity_for(Dimension::Energy), dec("2"));
    }

    #[test]
    fn a_duration_threshold_inside_a_period_is_cut_too() {
        // "The first thirty minutes are free" needs a cut inside the period, like an energy tier.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Time, dec("0.00"))],
                restrictions: Restrictions {
                    max_duration_s: Some(1800),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Time, dec("6.00"))]),
        ]);

        // One hour as a single period: thirty free minutes, then thirty at
        // 6.00 an hour.
        let s = Chargeable::new(vec![Period::charging(at(0), at(60), kwh("20"))]).unwrap();
        let r = rate(&t, &s);
        assert_eq!(r.amount_for(Dimension::Time), Some(dec("3.00")));
        // Two lines, because the free half hour is a term of the price the
        // driver is entitled to see rather than a gap in it.
        assert_eq!(r.lines.len(), 2, "{:?}", r.lines);
        assert_eq!(r.lines[0].unit_price, dec("0.00"));
        assert_eq!(r.lines[0].quantity, dec("0.5"));
        assert_eq!(r.lines[1].unit_price, dec("6.00"));
        assert_eq!(r.lines[1].quantity, dec("0.5"));
        assert_eq!(
            r.quantity_for(Dimension::Time),
            dec("1.0"),
            "one whole hour"
        );
    }

    #[test]
    fn thresholds_landing_in_the_same_second_do_not_produce_negative_energy() {
        // An energy and a duration threshold in the same second can disagree about the energy
        // delivered. The first is kept, so no piece has a negative quantity.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("5.001")),
                    max_duration_s: Some(450),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.59"))]),
        ]);
        let s = Chargeable::new(vec![Period::charging(at(0), at(15), kwh("10"))]).unwrap();
        let r = rate(&t, &s);

        assert_eq!(r.quantity_for(Dimension::Energy), dec("10"));
        assert!(
            r.lines.iter().all(|l| l.quantity >= Decimal::ZERO),
            "{:?}",
            r.lines
        );
    }

    #[test]
    fn a_period_no_threshold_touches_is_passed_through_untouched() {
        // Sub-second remainders survive, because rebuilding a whole period out
        // of whole seconds would drop them.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("100")),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.59"))]),
        ]);
        let odd_end = at(15) + time::Duration::milliseconds(500);
        let s = Chargeable::new(vec![Period::charging(at(0), odd_end, kwh("10"))]).unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.lines.len(), 1);
        assert_eq!(r.lines[0].unit_price, dec("0.39"));
        assert_eq!(r.quantity_for(Dimension::Energy), dec("10"));
    }

    #[test]
    fn cutting_a_period_conserves_its_energy_and_its_duration() {
        // Thresholds that do not land on a whole second, and a total that does not divide.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("3.7")),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![
                PriceComponent::new(Dimension::Energy, dec("0.59")),
                PriceComponent::new(Dimension::Time, dec("1.20")),
            ]),
        ]);
        let s = Chargeable::new(vec![Period::charging(at(0), at(21), kwh("13.37"))]).unwrap();
        let r = rate(&t, &s);

        assert_eq!(
            r.quantity_for(Dimension::Energy),
            dec("13.37"),
            "every kilowatt-hour is priced exactly once"
        );
        assert_eq!(
            r.lines
                .iter()
                .find(|l| l.dimension == Dimension::Energy && l.unit_price == dec("0.39"))
                .map(|l| l.quantity),
            Some(dec("3.7")),
            "the cut lands on the threshold, not near it"
        );
    }

    #[test]
    fn a_flat_fee_is_charged_once_however_many_periods_there_are() {
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Flat, dec("0.50")),
        ]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(15), kwh("5")),
            Period::charging(at(15), at(30), kwh("5")),
            Period::charging(at(30), at(45), kwh("5")),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.amount_for(Dimension::Flat), Some(dec("0.50")));
        assert_eq!(r.quantity_for(Dimension::Flat), Decimal::ONE);
    }

    #[test]
    fn charging_time_and_occupancy_are_different_minutes() {
        // The distinction AFIR Art. 5(4) turns on: an occupancy fee is a price
        // for *not* charging, and folding them together charges twice for one
        // minute.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Time, dec("3.60")),
            PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
        ]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(60), kwh("20")),
            Period::parked(at(60), at(90)),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.amount_for(Dimension::Time), Some(dec("3.60")), "one hour");
        assert_eq!(
            r.amount_for(Dimension::ParkingTime),
            Some(dec("3.00")),
            "half an hour"
        );
        assert_eq!(s.charging_seconds(), 3600);
        assert_eq!(s.parking_seconds(), 1800);
    }

    #[test]
    fn every_term_of_the_total_is_a_line() {
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Flat, dec("0.50")),
            PriceComponent::new(Dimension::Time, dec("0.06")),
        ]);
        let r = rate(&t, &session("10"));
        assert_eq!(r.lines.len(), 3);
        assert!(r.lines_sum_to_total());
        assert_eq!(r.lines_total(), r.exact_total().amount());
    }

    #[test]
    fn lines_come_out_in_the_order_afir_prescribes() {
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Flat, dec("0.50")),
            PriceComponent::new(Dimension::ParkingTime, dec("0.10")),
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Time, dec("0.06")),
        ]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(30), kwh("10")),
            Period::parked(at(30), at(40)),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(
            r.lines.iter().map(|l| l.dimension).collect::<Vec<_>>(),
            vec![
                Dimension::Energy,
                Dimension::Time,
                Dimension::ParkingTime,
                Dimension::Flat
            ],
            "an invoice and a price display must list the same things the same way round"
        );
    }

    #[test]
    fn a_zero_quantity_produces_no_line_except_a_flat_fee() {
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::ParkingTime, dec("0.10")),
            PriceComponent::new(Dimension::Flat, dec("0.50")),
        ]);
        let r = rate(&t, &session("10"));
        assert_eq!(r.amount_for(Dimension::ParkingTime), None);
        assert_eq!(r.amount_for(Dimension::Flat), Some(dec("0.50")));
    }

    #[test]
    fn block_rounding_applies_once_to_the_session_not_once_per_period() {
        // Rounding every quarter hour up to a block would bill an eight-slot
        // session eight blocks it never used.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.50")).with_step_size(1000),
        ]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(15), kwh("3.4")),
            Period::charging(at(15), at(30), kwh("3.5")),
            Period::charging(at(30), at(45), kwh("3.5")),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.lines[0].quantity, dec("11"), "10.4 kWh billed as 11");
        assert_eq!(r.exact_total().amount(), dec("5.50"));
        assert!(
            r.notes
                .iter()
                .any(|n| matches!(n, RatingNote::RoundedToBlock { .. })),
            "rounding up is always against the customer, so it is said out loud"
        );
    }

    #[test]
    fn a_step_size_of_one_rounds_nothing() {
        let t = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.50"))]);
        let r = rate(&t, &session("10.4"));
        assert_eq!(r.lines[0].quantity, dec("10.4"));
        assert!(r.notes.is_empty());
    }

    #[test]
    fn a_minimum_moves_the_total_and_shows_its_own_term() {
        let mut t = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        t.min_price = Some(PriceLimit::gross(dec("5.00")));
        let r = rate(&t, &session("1"));

        assert_eq!(r.total().amount(), dec("5.00"));
        assert!(!r.lines_sum_to_total(), "and the report admits it");
        let adjustment = r.adjustment.expect("a minimum was applied");
        assert_eq!(adjustment.kind, AdjustmentKind::Minimum);
        assert_eq!(adjustment.amount, dec("4.51"));
        assert_eq!(adjustment.lines_total, dec("0.49"));
    }

    #[test]
    fn a_minimum_on_a_session_with_no_lines_still_carries_its_tax() {
        // A driver plugged in, drew nothing and left. There is no line to inherit a rate from, so
        // the minimum takes the tariff's own 19 %.
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
        ]);
        t.min_price = Some(PriceLimit::gross(dec("0.50")));
        let r = rate(&t, &session("0"));

        assert!(r.lines.is_empty(), "nothing was delivered to charge for");
        assert_eq!(
            r.adjustment.expect("a minimum was applied").vat,
            Some(dec("19"))
        );

        let summary = r.tax_summary();
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].rate, dec("19"));
        assert_eq!(summary[0].gross, dec("0.50"), "the driver still pays 0.50");
        assert_eq!(summary[0].net, dec("0.42"));
        assert_eq!(summary[0].tax, dec("0.08"));
        assert_eq!(r.gross().amount(), dec("0.50"));
    }

    #[test]
    fn a_minimum_under_rates_that_disagree_inherits_none_rather_than_guessing() {
        // Two components at two rates and no line to choose between them: no rate is assumed.
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
            PriceComponent::new(Dimension::ParkingTime, dec("6.00")).with_vat(dec("7")),
        ]);
        t.min_price = Some(PriceLimit::gross(dec("5.00")));
        // A charging period that delivered nothing: no energy to charge for and
        // no occupancy either, so neither component produces a line.
        let r = rate(&t, &session("0"));

        assert!(r.lines.is_empty(), "{:?}", r.lines);
        assert_eq!(r.adjustment.expect("a minimum was applied").vat, None);
    }

    #[test]
    fn a_vat_rate_with_no_split_is_reported_rather_than_a_panic() {
        // At exactly −100 % the factor `1 + rate/100` is zero, and `Decimal` panics on a division
        // by it.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("-100")),
        ]);
        let r = rate(&t, &session("10"));

        assert!(
            r.reasons().any(|note| note.contains("no net and tax")),
            "{:?}",
            r.reasons().collect::<Vec<_>>()
        );
        // The price is still the price — only the split is unavailable.
        assert_eq!(r.total().amount(), dec("4.90"));
        let summary = r.tax_summary();
        assert_eq!(summary[0].gross, dec("4.90"));
        assert_eq!(summary[0].net, dec("4.90"), "reported whole");
        assert_eq!(summary[0].tax, Decimal::ZERO);
    }

    #[test]
    fn the_unsplittable_rate_is_reported_on_every_basis_that_reads_one() {
        // On net prices too, −100 % gives a taxable amount of €4.90 with a tax of −€4.90, which
        // nobody can file.
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("-100")),
        ]);
        t.tax_included = TaxIncluded::No;
        let r = rate(&t, &session("10"));

        assert!(
            r.reasons().any(|note| note.contains("no net and tax")),
            "{:?}",
            r.reasons().collect::<Vec<_>>()
        );
        // The price is still the price, and the arithmetic still says what it
        // says — the note is what stops a reader taking it for a justified one.
        let summary = r.tax_summary();
        assert_eq!(summary[0].net, dec("4.90"));
        assert_eq!(summary[0].gross, Decimal::ZERO);

        // Below −100 % the gross falls as the net rises, which is the same fault.
        let mut steeper = t.clone();
        steeper.elements[0].components[0].vat = Some(dec("-150"));
        assert!(
            rate(&steeper, &session("10"))
                .reasons()
                .any(|note| note.contains("no net and tax"))
        );

        // A party outside a tax regime never reads the rate at all.
        t.tax_included = TaxIncluded::NotApplicable;
        assert!(
            !rate(&t, &session("10"))
                .reasons()
                .any(|note| note.contains("no net and tax"))
        );
    }

    #[test]
    fn a_published_gross_maximum_binds_on_net_lines_at_a_dead_rate() {
        // Net prices, one component at −100 % and a gross ceiling: the ceiling still applies.
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.50")).with_vat(dec("-100")),
            PriceComponent::new(Dimension::Flat, dec("2.00")).with_vat(dec("19")),
        ]);
        t.tax_included = TaxIncluded::No;
        t.max_price = Some(PriceLimit::gross(dec("1.00")));

        let r = rate(&t, &session("10"));
        assert!(
            r.gross().amount() <= dec("1.00"),
            "a published ceiling of 1.00 was not applied: gross {}",
            r.gross()
        );
        assert_eq!(
            r.adjustment.expect("the ceiling bound").kind,
            AdjustmentKind::Maximum
        );
    }

    #[test]
    fn a_bound_the_rating_cannot_solve_for_is_named_rather_than_dropped() {
        // The only category carries −100 %, so no net lift moves the gross and the gross minimum
        // cannot be reached. The note says so.
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.50")).with_vat(dec("-100")),
        ]);
        t.tax_included = TaxIncluded::No;
        t.min_price = Some(PriceLimit::gross(dec("5.00")));

        let r = rate(&t, &session("10"));
        assert!(
            r.notes.iter().any(|note| matches!(
                note,
                RatingNote::BoundUnreachable {
                    kind: AdjustmentKind::Minimum,
                    ..
                }
            )),
            "{:?}",
            r.reasons().collect::<Vec<_>>()
        );
        // The figure in the tariff's own basis still binds.
        t.min_price = Some(PriceLimit::net_and_gross(dec("9.00"), dec("5.00")));
        assert_eq!(rate(&t, &session("10")).net().amount(), dec("9.00"));
    }

    #[test]
    fn a_maximum_caps_the_total_and_shows_its_own_term() {
        let mut t = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        t.max_price = Some(PriceLimit::gross(dec("10.00")));
        let r = rate(&t, &session("100"));

        assert_eq!(r.total().amount(), dec("10.00"));
        let adjustment = r.adjustment.expect("a maximum was applied");
        assert_eq!(adjustment.kind, AdjustmentKind::Maximum);
        assert_eq!(adjustment.amount, dec("-39.00"));
    }

    #[test]
    fn gross_prices_have_their_tax_stripped_out() {
        // The German case: 19 % included, and the invoice has to show the
        // taxable amount separately [UStG §14].
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
        ]);
        let r = rate(&t, &session("29.500"));

        let summary = r.tax_summary();
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].rate, dec("19"));
        assert_eq!(summary[0].gross, dec("14.46"));
        assert_eq!(summary[0].net, dec("12.15"));
        assert_eq!(summary[0].tax, dec("2.31"));
        assert_eq!(r.gross().to_string(), "14.46 EUR");
        assert_eq!((r.net().amount() + r.tax().amount()), r.gross().amount());
    }

    #[test]
    fn net_prices_have_the_tax_added_on() {
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("1.00")).with_vat(dec("19")),
        ]);
        t.tax_included = TaxIncluded::No;
        let r = rate(&t, &session("100"));

        assert_eq!(
            r.total().to_string(),
            "100.00 EUR",
            "the stated basis is net"
        );
        assert_eq!(r.net().amount(), dec("100.00"));
        assert_eq!(r.tax().amount(), dec("19.00"));
        assert_eq!(r.gross().amount(), dec("119.00"));
    }

    #[test]
    fn two_vat_rates_produce_two_taxable_amounts() {
        // Lawful and not rare: delivered electricity and a service fee can sit
        // in different categories, and EN 16931 wants both.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.50")).with_vat(dec("19")),
            PriceComponent::new(Dimension::Flat, dec("1.07")).with_vat(dec("7")),
        ]);
        let r = rate(&t, &session("100"));

        let summary = r.tax_summary();
        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].rate, dec("7"));
        assert_eq!(summary[0].gross, dec("1.07"));
        assert_eq!(summary[0].net, dec("1.00"));
        assert_eq!(summary[1].rate, dec("19"));
        assert_eq!(summary[1].gross, dec("50.00"));
        assert_eq!(r.gross().amount(), dec("51.07"));
    }

    #[test]
    fn an_untaxed_component_lands_in_the_zero_rate_category() {
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.50")).with_vat(dec("19")),
            PriceComponent::new(Dimension::Flat, dec("2.00")),
        ]);
        let r = rate(&t, &session("10"));
        let summary = r.tax_summary();
        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].rate, Decimal::ZERO);
        assert_eq!(summary[0].tax, Decimal::ZERO);
        assert_eq!(summary[0].net, dec("2.00"));
    }

    #[test]
    fn an_adjustment_is_taxed_at_the_rate_of_the_largest_line() {
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
        ]);
        t.min_price = Some(PriceLimit::gross(dec("5.00")));
        let r = rate(&t, &session("1"));

        let summary = r.tax_summary();
        assert_eq!(summary.len(), 1, "the minimum joins the line it tops up");
        assert_eq!(summary[0].rate, dec("19"));
        assert_eq!(summary[0].gross, dec("5.00"));
        assert_eq!(r.adjustment.unwrap().vat, Some(dec("19")));
    }

    #[test]
    fn a_night_tariff_that_wraps_midnight_works() {
        // 22:00–06:00 wraps midnight and is not an empty range.
        let night = TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.29"))],
            restrictions: Restrictions {
                start_time: Some(time::macros::time!(22:00)),
                end_time: Some(time::macros::time!(06:00)),
                ..Restrictions::default()
            },
        };
        let day =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        let t = tiered(vec![night, day]);

        let at_23 = Chargeable::energy_only(
            kwh("10"),
            datetime!(2026-01-02 23:00 +1),
            datetime!(2026-01-02 23:30 +1),
        )
        .unwrap();
        assert_eq!(rate(&t, &at_23).lines[0].unit_price, dec("0.29"));

        let at_03 = Chargeable::energy_only(
            kwh("10"),
            datetime!(2026-01-02 03:00 +1),
            datetime!(2026-01-02 03:30 +1),
        )
        .unwrap();
        assert_eq!(rate(&t, &at_03).lines[0].unit_price, dec("0.29"));

        let at_noon = Chargeable::energy_only(
            kwh("10"),
            datetime!(2026-01-02 12:00 +1),
            datetime!(2026-01-02 12:30 +1),
        )
        .unwrap();
        assert_eq!(rate(&t, &at_noon).lines[0].unit_price, dec("0.49"));
    }

    #[test]
    fn a_session_that_crosses_into_the_night_rate_is_priced_on_both_sides() {
        // Which the whole-session reading cannot express at all.
        let night = TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.29"))],
            restrictions: Restrictions {
                start_time: Some(time::macros::time!(22:00)),
                end_time: Some(time::macros::time!(06:00)),
                ..Restrictions::default()
            },
        };
        let day =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        let t = tiered(vec![night, day]);

        let s = Chargeable::new(vec![
            Period::charging(
                datetime!(2026-01-02 21:30 +1),
                datetime!(2026-01-02 22:00 +1),
                kwh("10"),
            ),
            Period::charging(
                datetime!(2026-01-02 22:00 +1),
                datetime!(2026-01-02 22:30 +1),
                kwh("10"),
            ),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.lines.len(), 2);
        assert_eq!(r.amount_for(Dimension::Energy), Some(dec("7.80"))); // 4.90 + 2.90
    }

    #[test]
    fn a_power_restriction_selects_the_element() {
        let fast = TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.79"))],
            restrictions: Restrictions {
                min_power_kw: Some(dec("50")),
                ..Restrictions::default()
            },
        };
        let slow =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        let t = tiered(vec![fast, slow]);

        // 30 kWh in a quarter hour is 120 kW.
        let quick = Chargeable::new(vec![Period::charging(at(0), at(15), kwh("30"))]).unwrap();
        assert_eq!(rate(&t, &quick).lines[0].unit_price, dec("0.79"));

        // 3 kWh in a quarter hour is 12 kW.
        let gentle = Chargeable::new(vec![Period::charging(at(0), at(15), kwh("3"))]).unwrap();
        assert_eq!(rate(&t, &gentle).lines[0].unit_price, dec("0.49"));
    }

    #[test]
    fn a_date_window_selects_the_element() {
        let winter = TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.59"))],
            restrictions: Restrictions {
                start_date: Some(time::macros::date!(2026 - 01 - 01)),
                end_date: Some(time::macros::date!(2026 - 03 - 01)),
                ..Restrictions::default()
            },
        };
        let rest =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        let t = tiered(vec![winter, rest]);

        assert_eq!(rate(&t, &session("10")).lines[0].unit_price, dec("0.59"));

        let in_march = Chargeable::energy_only(
            kwh("10"),
            datetime!(2026-03-02 10:00 +1),
            datetime!(2026-03-02 10:30 +1),
        )
        .unwrap();
        assert_eq!(rate(&t, &in_march).lines[0].unit_price, dec("0.49"));
    }

    #[test]
    fn an_element_with_an_unevaluable_restriction_is_skipped_not_assumed_open() {
        // An unknown restriction from a partner: ignoring it would apply the price too widely.
        let unknown = TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.19"))],
            restrictions: Restrictions {
                unevaluable: vec!["reservation=RESERVATION_EXPIRES".to_owned()],
                ..Restrictions::default()
            },
        };
        let ordinary =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        let t = tiered(vec![unknown, ordinary]);

        let r = rate(&t, &session("10"));
        assert_eq!(r.lines[0].unit_price, dec("0.49"));
        assert!(
            r.notes
                .iter()
                .any(|n| matches!(n, RatingNote::UnevaluableRestriction { .. })),
            "{:?}",
            r.notes
        );
        assert!(r.reasons().any(|s| s.contains("reservation")));
    }

    #[test]
    fn a_weekday_restriction_is_honoured() {
        let weekend = TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.29"))],
            restrictions: Restrictions {
                days_of_week: vec![time::Weekday::Saturday, time::Weekday::Sunday],
                ..Restrictions::default()
            },
        };
        let t = tiered(vec![
            weekend,
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]),
        ]);

        // 2026-01-02 is a Friday; 2026-01-03 a Saturday.
        assert_eq!(rate(&t, &session("10")).lines[0].unit_price, dec("0.49"));
        let saturday = Chargeable::energy_only(
            kwh("10"),
            datetime!(2026-01-03 10:00 +1),
            datetime!(2026-01-03 10:30 +1),
        )
        .unwrap();
        assert_eq!(rate(&t, &saturday).lines[0].unit_price, dec("0.29"));
    }

    #[test]
    fn a_session_crossing_midnight_is_cut_at_the_weekday_boundary() {
        // Friday 23:00 to Saturday 01:00 is one hour of each day, also in one period.
        let weekend = TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.29"))],
            restrictions: Restrictions {
                days_of_week: vec![time::Weekday::Saturday, time::Weekday::Sunday],
                ..Restrictions::default()
            },
        };
        let t = tiered(vec![
            weekend,
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]),
        ]);

        // 2026-01-02 is a Friday. One period, two hours, twenty kilowatt-hours.
        let overnight = Chargeable::energy_only(
            kwh("20"),
            datetime!(2026-01-02 23:00 +1),
            datetime!(2026-01-03 01:00 +1),
        )
        .unwrap();

        let r = rate(&t, &overnight);
        assert_eq!(
            r.lines.len(),
            2,
            "one line per side of midnight: {:?}",
            r.lines
        );
        assert_eq!(r.lines[0].unit_price, dec("0.49"), "the Friday hour");
        assert_eq!(r.lines[0].quantity, dec("10"));
        assert_eq!(r.lines[1].unit_price, dec("0.29"), "the Saturday hour");
        assert_eq!(r.lines[1].quantity, dec("10"));
        // 10 × 0.49 + 10 × 0.29
        assert_eq!(r.exact_total().amount(), dec("7.80"));
        assert_eq!(
            r.quantity_for(Dimension::Energy),
            dec("20"),
            "and the cut conserves, like every other one"
        );

        // The answer does not depend on how the caller sliced it.
        let sliced = Chargeable::new(
            (0..8)
                .map(|i| {
                    Period::charging(
                        datetime!(2026-01-02 23:00 +1) + time::Duration::minutes(15 * i),
                        datetime!(2026-01-02 23:00 +1) + time::Duration::minutes(15 * (i + 1)),
                        kwh("2.5"),
                    )
                })
                .collect(),
        )
        .unwrap();
        assert_eq!(rate(&t, &sliced).exact_total().amount(), dec("7.80"));
    }

    #[test]
    fn a_period_nothing_matches_is_named_rather_than_swallowed() {
        let t = tiered(vec![TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
            restrictions: Restrictions {
                min_kwh: Some(dec("100")),
                ..Restrictions::default()
            },
        }]);
        let r = rate(&t, &session("10"));
        assert!(r.lines.is_empty());
        assert_eq!(r.total().amount(), Decimal::ZERO);
        // The quantity, not just the fact: a session that delivered ten
        // kilowatt-hours and priced none of them is a dispute, and this is the
        // number it is about.
        assert_eq!(
            r.notes,
            vec![RatingNote::Unpriced {
                dimension: Dimension::Energy,
                at: at(0),
                periods: 1,
                base_quantity: dec("10"),
            }]
        );
        assert!(r.reasons().any(|s| s.contains("10 kWh was not charged")));
    }

    #[test]
    fn one_dimension_charged_at_two_vat_rates_is_two_taxable_amounts() {
        // Two tiers at two VAT rates: each is taxed at its own.
        let t = tiered(vec![
            TariffElement {
                components: vec![
                    PriceComponent::new(Dimension::Energy, dec("1.19")).with_vat(dec("19")),
                ],
                restrictions: Restrictions {
                    max_kwh: Some(dec("10")),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![
                PriceComponent::new(Dimension::Energy, dec("1.07")).with_vat(dec("7")),
            ]),
        ]);

        let r = rate(&t, &session("20"));
        let energy = r.tax_summary_for(Dimension::Energy);
        assert_eq!(energy.len(), 2, "two categories: {energy:?}");
        assert_eq!(energy[0].rate, dec("7"));
        assert_eq!(energy[0].net, dec("10.00")); // 10 × 1.07 gross
        assert_eq!(energy[0].tax, dec("0.70"));
        assert_eq!(energy[1].rate, dec("19"));
        assert_eq!(energy[1].net, dec("10.00")); // 10 × 1.19 gross
        assert_eq!(energy[1].tax, dec("1.90"));

        // It agrees with the whole-record summary, which has no other dimension to add.
        assert_eq!(energy, r.tax_summary());
    }

    #[test]
    fn a_dimensions_breakdown_leaves_the_adjustment_to_the_total() {
        // A minimum charge is a term of the total, not of any one heading.
        // Attributing it to one would make the headings sum to more than the
        // record's own lines.
        let mut t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
        ]);
        t.min_price = Some(PriceLimit::gross(dec("10.00")));

        let r = rate(&t, &session("1"));
        assert!(r.adjustment.is_some());
        assert_eq!(
            r.tax_summary_for(Dimension::Energy)
                .iter()
                .map(|l| l.gross)
                .sum::<Decimal>(),
            dec("0.49"),
            "the heading is the line, not the topped-up total"
        );
        assert_eq!(r.gross().amount(), dec("10.00"));
    }

    #[test]
    fn one_note_per_dimension_however_many_periods_went_unpriced() {
        // One note per dimension, not one per period.
        let t = tiered(vec![TariffElement {
            components: vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
            restrictions: Restrictions {
                min_kwh: Some(dec("100")),
                ..Restrictions::default()
            },
        }]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(15), kwh("4")),
            Period::charging(at(15), at(30), kwh("3")),
            Period::charging(at(30), at(45), kwh("2.5")),
        ])
        .unwrap();

        assert_eq!(
            rate(&t, &s).notes,
            vec![RatingNote::Unpriced {
                dimension: Dimension::Energy,
                at: at(0),
                periods: 3,
                base_quantity: dec("9.5"),
            }]
        );
    }

    #[test]
    fn a_price_component_is_chosen_per_dimension_not_per_element() {
        // One unrestricted element per dimension, as `[OCPI 2.3.0 §Tariff]` recommends. Both apply.
        let t = tiered(vec![
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Flat, dec("0.50"))]),
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]),
        ]);

        let r = rate(&t, &session("10"));
        assert_eq!(r.lines.len(), 2, "{:?}", r.lines);
        assert_eq!(r.amount_for(Dimension::Energy), Some(dec("4.90")));
        assert_eq!(r.amount_for(Dimension::Flat), Some(dec("0.50")));
        assert_eq!(r.exact_total().amount(), dec("5.40"));
        assert!(r.notes.is_empty(), "nothing was assumed: {:?}", r.notes);
    }

    #[test]
    fn a_restricted_element_shadows_only_the_dimension_it_prices() {
        // A night rate on energy, a session fee that applies always, and a day
        // rate behind both. The flat element sits *between* the two energy
        // elements, which under a per-element reading would end the search.
        let t = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.29"))],
                restrictions: Restrictions {
                    start_time: Some(time::macros::time!(22:00)),
                    end_time: Some(time::macros::time!(6:00)),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Flat, dec("0.50"))]),
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]),
        ]);

        // 10:00 is the day rate, and the fee applies beside it.
        let day = rate(&t, &session("10"));
        assert_eq!(day.amount_for(Dimension::Energy), Some(dec("4.90")));
        assert_eq!(day.amount_for(Dimension::Flat), Some(dec("0.50")));

        // At 23:00 the same tariff takes the night rate, still with the fee.
        let night = Chargeable::energy_only(
            kwh("10"),
            datetime!(2026-01-02 23:00 +1),
            datetime!(2026-01-02 23:30 +1),
        )
        .unwrap();
        let night = rate(&t, &night);
        assert_eq!(night.amount_for(Dimension::Energy), Some(dec("2.90")));
        assert_eq!(night.amount_for(Dimension::Flat), Some(dec("0.50")));
    }

    #[test]
    fn one_dimension_can_go_unpriced_while_another_is_charged() {
        // `[OCPI 2.3.0 §Tariff]`: "there will be no costs for that Tariff
        // Dimension" — a price of zero rather than an error, and a fact the
        // record carries.
        let t = tiered(vec![
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]),
            TariffElement {
                components: vec![PriceComponent::new(Dimension::ParkingTime, dec("6.00"))],
                restrictions: Restrictions {
                    min_duration_s: Some(3600),
                    ..Restrictions::default()
                },
            },
        ]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(15), kwh("10")),
            Period::parked(at(15), at(30)),
        ])
        .unwrap();

        let r = rate(&t, &s);
        assert_eq!(r.amount_for(Dimension::Energy), Some(dec("4.90")));
        assert_eq!(r.amount_for(Dimension::ParkingTime), None);
        assert_eq!(
            r.notes,
            vec![RatingNote::Unpriced {
                dimension: Dimension::ParkingTime,
                at: at(15),
                periods: 1,
                base_quantity: dec("900"),
            }],
            "fifteen minutes of occupancy nothing priced, in seconds"
        );
    }

    #[test]
    fn a_flat_fee_is_one_fee_whether_it_is_charged_or_missed() {
        // Charged late: the periods that missed it were overtaken, not lost.
        let late = tiered(vec![TariffElement {
            components: vec![PriceComponent::new(Dimension::Flat, dec("0.50"))],
            restrictions: Restrictions {
                min_duration_s: Some(900),
                ..Restrictions::default()
            },
        }]);
        let s = Chargeable::new(vec![
            Period::charging(at(0), at(15), kwh("5")),
            Period::charging(at(15), at(30), kwh("5")),
        ])
        .unwrap();
        let r = rate(&late, &s);
        assert_eq!(r.amount_for(Dimension::Flat), Some(dec("0.50")));
        assert!(r.notes.is_empty(), "{:?}", r.notes);

        // Never charged: one note, one session, not one per period.
        let never = tiered(vec![TariffElement {
            components: vec![PriceComponent::new(Dimension::Flat, dec("0.50"))],
            restrictions: Restrictions {
                min_duration_s: Some(86_400),
                ..Restrictions::default()
            },
        }]);
        assert_eq!(
            rate(&never, &s).notes,
            vec![RatingNote::Unpriced {
                dimension: Dimension::Flat,
                at: at(0),
                periods: 2,
                base_quantity: Decimal::ONE,
            }]
        );
    }

    #[test]
    fn an_element_pricing_the_same_dimension_twice_charges_it_once() {
        // Only one component per dimension is active `[OCPI 2.3.0 §Tariff]`; charging both would
        // bill the energy twice.
        let t = tiered(vec![TariffElement::unrestricted(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Energy, dec("0.59")),
        ])]);
        let r = rate(&t, &session("10"));
        assert_eq!(r.lines.len(), 1);
        assert_eq!(r.lines[0].unit_price, dec("0.49"), "the first one wins");
    }

    #[test]
    fn overlapping_periods_are_refused_before_anything_is_billed_twice() {
        let err = Chargeable::new(vec![
            Period::charging(at(0), at(30), kwh("10")),
            Period::charging(at(15), at(45), kwh("10")),
        ])
        .unwrap_err();
        assert!(matches!(err, ChargeableError::Overlap { .. }));
        assert!(err.to_string().contains("charged twice"));

        assert!(matches!(
            Chargeable::new(vec![]),
            Err(ChargeableError::Empty)
        ));
        assert!(matches!(
            Chargeable::energy_only(kwh("1"), at(30), at(0)),
            Err(ChargeableError::EndsBeforeItStarts { .. })
        ));
    }

    #[test]
    fn periods_are_sorted_so_the_cumulative_state_is_the_real_one() {
        let s = Chargeable::new(vec![
            Period::charging(at(15), at(30), kwh("5")),
            Period::charging(at(0), at(15), kwh("10")),
        ])
        .unwrap();
        assert_eq!(s.started_at(), at(0));
        assert_eq!(s.ended_at(), at(30));
        assert_eq!(s.total_energy(), kwh("15"));
    }

    /// A night tariff, in the zone its wall clock is written in.
    fn night_tariff(zone: &str) -> Tariff {
        Tariff {
            id: "n".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: TimeZone::new(zone).unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![
                TariffElement {
                    components: vec![PriceComponent::new(Dimension::Energy, dec("0.30"))],
                    restrictions: Restrictions {
                        start_time: Some(time::macros::time!(22:00)),
                        end_time: Some(time::macros::time!(06:00)),
                        ..Restrictions::default()
                    },
                },
                TariffElement::unrestricted(vec![PriceComponent::new(
                    Dimension::Energy,
                    dec("0.50"),
                )]),
            ],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        }
    }

    #[test]
    fn one_instant_is_one_price_however_its_clock_was_spelled() {
        // The same two hours, 22:00 to midnight in Berlin, written with three offsets, cost the
        // same.
        let night = night_tariff("Europe/Berlin");
        let spellings = [
            (
                datetime!(2026-01-02 21:00 +0),
                datetime!(2026-01-02 23:00 +0),
            ),
            (
                datetime!(2026-01-02 22:00 +1),
                datetime!(2026-01-03 00:00 +1),
            ),
            (
                datetime!(2026-01-03 06:00 +9),
                datetime!(2026-01-03 08:00 +9),
            ),
        ];
        for (from, to) in spellings {
            let session = Chargeable::energy_only(kwh("20"), from, to).unwrap();
            let rated = rate(&night, &session);
            assert_eq!(
                rated.total().to_string(),
                "6.00 EUR",
                "20 kWh entirely inside the Berlin night window, stamped {from}"
            );
            assert_eq!(
                rated.lines.len(),
                1,
                "one price, not two: {:?}",
                rated.lines
            );
        }
    }

    #[test]
    fn the_zone_and_not_the_timestamp_decides_where_the_night_begins() {
        // One session, two zones. 21:00–23:00 UTC is 22:00–00:00 in Berlin, all night, and
        // 21:00–23:00 in Lisbon, where only the last hour is.
        let session = Chargeable::energy_only(
            kwh("20"),
            datetime!(2026-01-02 21:00 +0),
            datetime!(2026-01-02 23:00 +0),
        )
        .unwrap();
        assert_eq!(
            rate(&night_tariff("Europe/Berlin"), &session)
                .total()
                .to_string(),
            "6.00 EUR"
        );
        assert_eq!(
            rate(&night_tariff("Europe/Lisbon"), &session)
                .total()
                .to_string(),
            // Ten kWh at the day rate, ten at the night rate.
            "8.00 EUR"
        );
    }

    #[test]
    fn the_answer_does_not_depend_on_how_the_session_was_sliced_across_a_zone() {
        // The same property the threshold cuts exist for, now that the cuts are
        // placed in the zone: one session, seven granularities, one total.
        let night = night_tariff("Europe/Berlin");
        let from = datetime!(2026-01-02 21:00 +0);
        let mut totals = Vec::new();
        for slices in [1_i64, 2, 3, 4, 6, 8, 12] {
            let minutes = 120 / slices;
            let periods: Vec<Period> = (0..slices)
                .map(|i| {
                    Period::charging(
                        from + time::Duration::minutes(i * minutes),
                        from + time::Duration::minutes((i + 1) * minutes),
                        kwh(&(Decimal::from(20) / Decimal::from(slices)).to_string()),
                    )
                })
                .collect();
            totals.push(rate(&night, &Chargeable::new(periods).unwrap()).total());
        }
        assert!(
            totals.windows(2).all(|w| w[0] == w[1]),
            "one session priced seven ways: {totals:?}"
        );
    }

    #[test]
    fn a_clock_change_moves_the_boundary_rather_than_the_price() {
        // Europe/Berlin springs forward at 02:00 on 2026-03-29, so the 06:00 end of the night falls
        // at 04:00 UTC instead of 05:00: six hours split four to two, and five to one the day
        // before.
        let night = night_tariff("Europe/Berlin");
        let six_hours_from = |from: time::OffsetDateTime| {
            rate(
                &night,
                &Chargeable::energy_only(kwh("60"), from, from + time::Duration::hours(6)).unwrap(),
            )
        };

        // 40 kWh at 0.30 and 20 at 0.50.
        let across = six_hours_from(datetime!(2026-03-29 00:00 +0));
        assert_eq!(across.total().to_string(), "22.00 EUR");
        assert_eq!(across.lines.len(), 2, "{:?}", across.lines);

        // The ordinary day before: 50 kWh at 0.30 and 10 at 0.50.
        let ordinary = six_hours_from(datetime!(2026-03-28 00:00 +0));
        assert_eq!(ordinary.total().to_string(), "20.00 EUR");
    }

    #[test]
    fn the_hour_that_happens_twice_is_cut_twice() {
        // Europe/Berlin falls back at 03:00 on 2026-10-25, so a night window that ends at 02:30
        // ends twice.
        let mut tariff = night_tariff("Europe/Berlin");
        tariff.elements[0].restrictions.end_time = Some(time::macros::time!(02:30));
        // 00:00 UTC (02:00 local, summer time) to 02:00 UTC (03:00 local).
        // Night until 00:30 UTC, day from there.
        let session = Chargeable::energy_only(
            kwh("20"),
            datetime!(2026-10-25 00:00 +0),
            datetime!(2026-10-25 02:00 +0),
        )
        .unwrap();
        let rated = rate(&tariff, &session);
        let cuts: Vec<Decimal> = rated.lines.iter().map(|l| l.unit_price).collect();
        assert!(
            cuts.contains(&dec("0.30")) && cuts.contains(&dec("0.50")),
            "the repeated hour has to be cut at both crossings: {:?}",
            rated.lines
        );
        // 5 kWh night, 15 kWh day.
        assert_eq!(rated.total().to_string(), "9.00 EUR");
    }

    #[test]
    fn a_line_reproduces_its_own_amount_from_its_own_numbers() {
        // Twenty-five minutes at 6.00 an hour are 2.50 exactly, computed from the seconds: 25/60
        // has no exact decimal.
        let tariff = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::ParkingTime, dec("6.00"))],
        );
        let session = Chargeable::new(vec![Period::parked(at(0), at(25))]).unwrap();
        let rated = rate(&tariff, &session);

        let line = &rated.lines[0];
        assert_eq!(line.base_quantity, dec("1500"), "whole seconds");
        assert_eq!(line.amount, dec("2.50"));
        assert!(line.reconciles());
        assert_ne!(
            line.quantity * line.unit_price,
            line.amount,
            "the hours figure genuinely cannot reproduce it, which is why there are two"
        );
    }

    #[test]
    fn every_line_of_every_shape_of_tariff_reconciles() {
        // The invariant a receiving party checks before it disputes a total,
        // over the shapes that reach it: energy, charging time, occupancy, a
        // session fee, a block rounding and a tier.
        let tariff = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::Contract,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![
                TariffElement {
                    components: vec![
                        PriceComponent::new(Dimension::Energy, dec("0.39")),
                        PriceComponent::new(Dimension::Time, dec("2.50")),
                        PriceComponent::new(Dimension::ParkingTime, dec("6.00"))
                            .with_step_size(900),
                        PriceComponent::new(Dimension::Flat, dec("0.35")),
                    ],
                    restrictions: Restrictions {
                        max_kwh: Some(dec("10")),
                        ..Restrictions::default()
                    },
                },
                TariffElement::unrestricted(vec![PriceComponent::new(
                    Dimension::Energy,
                    dec("0.59"),
                )]),
            ],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        let session = Chargeable::new(vec![
            Period::charging(at(0), at(22), kwh("15")),
            Period::parked(at(22), at(53)),
        ])
        .unwrap();

        let rated = rate(&tariff, &session);
        assert!(rated.lines.len() >= 4, "{:?}", rated.lines);
        assert!(rated.lines_reconcile(), "{:?}", rated.lines);
        assert_eq!(
            rated.base_quantity_for(Dimension::Energy),
            dec("15"),
            "the tiers divide the energy, they do not change it"
        );
    }

    #[test]
    fn a_slice_with_no_duration_cannot_meet_a_power_restriction_and_says_which_energy_it_left() {
        // A threshold inside a period too short to hold it opens a piece without a duration. It has
        // no average power, so an element that restricts on power does not price it, and the
        // kilowatt-hour is reported as `Unpriced`.
        let tariff = tiered(vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.30"))],
                restrictions: Restrictions {
                    max_kwh: Some(dec("1")),
                    min_power_kw: Some(dec("1")),
                    ..Restrictions::default()
                },
            },
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.50"))],
                restrictions: Restrictions {
                    min_kwh: Some(dec("1")),
                    ..Restrictions::default()
                },
            },
        ]);

        // One second carrying two kilowatt-hours: the 1 kWh threshold falls
        // inside it and there is no interior second to put the cut on.
        let session = Chargeable::new(vec![Period::charging(
            at(0),
            at(0) + time::Duration::seconds(1),
            kwh("2"),
        )])
        .unwrap();
        let rated = rate(&tariff, &session);

        assert_eq!(rated.lines.len(), 1, "{:?}", rated.lines);
        assert_eq!(rated.lines[0].unit_price, dec("0.50"), "the second tier");
        assert_eq!(rated.lines[0].base_quantity, dec("1"));
        assert_eq!(rated.total().to_string(), "0.50 EUR");

        // The kilowatt-hour the first tier could not price is reported.
        assert!(
            rated.notes.iter().any(|note| matches!(
                note,
                RatingNote::Unpriced {
                    dimension: Dimension::Energy,
                    periods: 1,
                    ..
                }
            )),
            "{:?}",
            rated.notes
        );
        assert!(
            rated
                .notes
                .iter()
                .any(|note| matches!(note, RatingNote::PowerJudgedPerPeriod { index: 0, .. })),
            "{:?}",
            rated.notes
        );
    }

    #[test]
    fn a_power_restriction_makes_the_total_depend_on_the_slicing_and_says_so() {
        // One physical hour measured in one period and in two averages differently, so the two
        // totals differ and the note says why.
        let mut t = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.60"))]);
        t.elements.insert(
            0,
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.30"))],
                restrictions: Restrictions {
                    max_power_kw: Some(dec("50")),
                    ..Restrictions::default()
                },
            },
        );

        // 60 kWh in an hour: 60 kW average, so the whole hour is above the bound.
        let one = Chargeable::new(vec![Period::charging(at(0), at(60), kwh("60"))]).unwrap();
        // The same hour and the same energy, as two halves averaging 110 and 10.
        let two = Chargeable::new(vec![
            Period::charging(at(0), at(30), kwh("55")),
            Period::charging(at(30), at(60), kwh("5")),
        ])
        .unwrap();

        let coarse = rate(&t, &one);
        let fine = rate(&t, &two);
        assert_eq!(coarse.total().to_string(), "36.00 EUR");
        assert_eq!(fine.total().to_string(), "34.50 EUR");

        // Both are priced, and both say that the figure depends on the slicing.
        for rated in [&coarse, &fine] {
            assert!(
                rated.notes.iter().any(|n| matches!(
                    n,
                    RatingNote::PowerJudgedPerPeriod {
                        index: 0,
                        max_kw: Some(_),
                        ..
                    }
                )),
                "{:?}",
                rated.notes
            );
        }
        assert!(
            coarse
                .reasons()
                .any(|r| r.contains("rate the periods the meter produced"))
        );

        // A tariff with no power restriction says nothing, because there is
        // nothing to say.
        assert!(
            rate(
                &ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]),
                &one
            )
            .notes
            .is_empty()
        );
    }
}
