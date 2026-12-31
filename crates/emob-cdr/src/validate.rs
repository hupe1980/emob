//! Checking a CDR somebody else built.
//!
//! The builder refuses a record that does not add up; a record from a roaming partner was built
//! by other code. [`validate`] returns every problem at once, separates those that block
//! settlement from those worth knowing, and never changes the record.

use emob_core::{Activity, Energy, IdentificationStrength};
use emob_tariff::{Dimension, Rated};
use rust_decimal::Decimal;

use crate::cdr::Cdr;

/// How much a finding matters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Severity {
    /// Worth knowing; settlement may proceed.
    Warning,
    /// Settlement must not proceed on this record.
    Blocking,
}

/// Something wrong with a CDR.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Finding {
    /// The periods do not sum to the stated total.
    DoesNotConserve {
        /// What the periods add up to.
        periods: Energy,
        /// What the record claims.
        total: Energy,
    },
    /// The record has no periods at all.
    NoPeriods,
    /// The session ends before it starts.
    EndsBeforeItStarts,
    /// A period starts outside the session window.
    PeriodOutsideSession {
        /// Which period.
        start: time::OffsetDateTime,
    },
    /// The periods are not in time order.
    PeriodsOutOfOrder {
        /// The period that came after a later one.
        start: time::OffsetDateTime,
    },
    /// Two periods start at the same instant.
    DuplicatePeriod {
        /// The repeated start.
        start: time::OffsetDateTime,
    },
    /// A period begins before the previous one ended, so the same minute is in two periods.
    ///
    /// [`Self::PeriodsOutOfOrder`] does not see it: `10:00–10:30` and `10:15–10:45` have ascending
    /// starts and can still sum to the total. An occupancy fee would charge fifteen minutes twice
    /// `[AFIR Art. 5(4)]`.
    PeriodsOverlap {
        /// Where the overlap begins.
        start: time::OffsetDateTime,
        /// Where the previous period claimed to end.
        previous_end: time::OffsetDateTime,
    },
    /// No signed evidence backs the record.
    NoEvidence,
    /// The record carries evidence that says its own energy is not billable.
    ///
    /// This blocks, while [`Self::NoEvidence`] is a warning: a record without evidence can be
    /// lawful outside Germany, one whose evidence failed contradicts itself.
    EnergyNotBillable,
    /// Some periods were interpolated rather than measured.
    Interpolated {
        /// How many.
        count: usize,
    },
    /// The record has energy but no duration.
    NoDuration,
    /// A period moved energy while claiming the session was not charging.
    ///
    /// The two are priced differently `[AFIR Art. 5(4)]`: an occupancy fee is a price for *not*
    /// charging. Whichever field is right, the period is billed at the wrong rate.
    EnergyWhileNotCharging {
        /// Which period.
        start: time::OffsetDateTime,
        /// What it claims to have moved.
        energy: Energy,
    },
    /// The evidence claims a stronger identification than the authorisation
    /// path supports.
    AuthStrengthOverstated {
        /// What the path can support.
        ceiling: IdentificationStrength,
        /// What the evidence claims.
        signed: IdentificationStrength,
    },
    /// The price was computed for a different amount of energy than the record claims.
    ///
    /// Only raised when the price charges for energy; see [`Self::EnergyNotPriced`]. `accounted` is
    /// the billed quantity without any declared block rounding and with the quantity reported as
    /// unpriced. It has to equal `total`. See [`emob_tariff::Rated::accounted_quantity_for`].
    CostEnergyMismatch {
        /// The energy the price was computed for, in kWh.
        priced: Decimal,
        /// The billed figure without the block rounding and with the unpriced quantity: what the
        /// price says was delivered.
        accounted: Decimal,
        /// The energy the record claims.
        total: Energy,
    },
    /// The record moved energy and its price charges nothing per kWh.
    ///
    /// Lawful below 50 kW `[AFIR Art. 5(4)]`, so this is a warning. A dropped energy line looks the
    /// same, so the receiving party is told.
    EnergyNotPriced {
        /// The energy the record claims.
        total: Energy,
    },
    /// The record claims one direction and its evidence measured the other.
    DirectionMismatch {
        /// What the record claims.
        claimed: emob_core::Direction,
        /// What the signed register says.
        signed: emob_core::Direction,
    },
    /// The record's own signed evidence marks a tariff change inside the session it prices with one
    /// version `[OCMF Tab. 7, TX=T]`.
    ///
    /// The version in force when the session started governs it `[AFIR Art. 5(4)]`, so the meter
    /// contradicts the price. The builder refuses such a record too.
    SignedTariffChangeInsideSession {
        /// When the meter says the price changed.
        at: time::OffsetDateTime,
        /// Whether that instant is a settlement-period boundary — the only
        /// place `[PTB-A 50.7 §3.1.7.2]` permits a change to take effect.
        on_settlement_boundary: bool,
    },
    /// The record is priced for time, and its own evidence says the duration
    /// may not be billed.
    DurationNotBillable {
        /// Which time dimension the price charges for.
        dimension: Dimension,
    },
    /// The price charges for more time than the record's own periods account for.
    ///
    /// Charging for less is lawful: an occupancy fee that begins after four hours, or a dimension
    /// no element matched, costs nothing `[OCPI 2.3.0 §Tariff]`. A block rounding declared in a
    /// note is subtracted before the comparison.
    CostDurationExceedsRecord {
        /// Which time dimension.
        dimension: Dimension,
        /// The seconds the price charged for.
        priced_seconds: Decimal,
        /// The billed seconds without the declared block and with the unpriced seconds.
        accounted_seconds: Decimal,
        /// The seconds the record's own periods account for.
        record_seconds: Decimal,
    },
    /// A priced line does not reproduce its own amount: `base_quantity × unit_price /
    /// base_units_per_unit == amount`.
    ///
    /// [`Self::CostEnergyMismatch`] compares quantities only. A partner's line of 10 kWh at 0.49
    /// with an amount of 9.80 is caught here.
    LineDoesNotReconcile {
        /// Which dimension the line prices.
        dimension: Dimension,
        /// The unit price it states.
        unit_price: Decimal,
        /// The quantity it states, in the dimension's base unit.
        base_quantity: Decimal,
        /// The amount it states.
        amount: Decimal,
        /// What its own quantity and price come to.
        implied: Decimal,
    },
    /// A session fee was charged more than once on one record.
    ///
    /// `FLAT` is a "fixed amount for the whole charging session"
    /// `[OCPI 2.3.0 §mod_tariffs_tariffdimensiontype_enum]`, so its quantity is one. The energy and
    /// time checks do not see this dimension.
    FlatChargedMoreThanOnce {
        /// Which part of the record charged it.
        part: CostPart,
        /// How many times.
        quantity: Decimal,
    },
    /// The record's two ratings are quoted in different currencies, so they cannot be added. A
    /// record built here has one [`emob_tariff::Tariff`] and one currency.
    CostCurrencyMismatch {
        /// What the session was priced in.
        session: emob_core::Currency,
        /// What the reservation was priced in.
        reservation: emob_core::Currency,
    },
    /// A reservation was priced and the record does not say when it ran.
    ///
    /// The window "starts when the reservation is made, and ends when the driver starts charging"
    /// `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`. Without it the amount can be neither
    /// checked nor re-rated, and an invoice line has no dates.
    ReservationWithoutWindow,
    /// The reservation was priced for more time than its own window ran. Pricing less is lawful, as
    /// in [`Self::CostDurationExceedsRecord`].
    ReservationDurationExceedsWindow {
        /// The seconds the price charged for.
        priced_seconds: Decimal,
        /// The seconds the reservation window ran.
        window_seconds: Decimal,
    },
    /// The rating had something to report. A note is not a fault, but the receiving party has to
    /// see it.
    RatingNote {
        /// Which part of the record the rating was of.
        part: CostPart,
        /// What the rating said.
        note: String,
    },
}

/// Which of a record's two priced parts a finding is about: the session, or the reservation
/// that preceded it `[OCPI 2.3.0 §mod_cdrs_cdr_object]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum CostPart {
    /// The charging session.
    Session,
    /// The reservation that ran before it.
    Reservation,
}

impl core::fmt::Display for CostPart {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Session => "the session",
            Self::Reservation => "the reservation",
        })
    }
}

impl Finding {
    /// How much this one matters.
    #[must_use]
    pub const fn severity(&self) -> Severity {
        match self {
            // Arithmetic and structure: a record that does not add up cannot be
            // settled at all.
            Self::DoesNotConserve { .. }
            | Self::NoPeriods
            | Self::EndsBeforeItStarts
            | Self::PeriodOutsideSession { .. }
            | Self::PeriodsOutOfOrder { .. }
            | Self::DuplicatePeriod { .. }
            // The same minute in two periods is the same minute billed twice.
            | Self::PeriodsOverlap { .. }
            // The payer pays this amount, and its own line does not produce it.
            | Self::LineDoesNotReconcile { .. }
            | Self::NoDuration
            | Self::EnergyNotBillable
            | Self::EnergyWhileNotCharging { .. }
            | Self::AuthStrengthOverstated { .. }
            // The price was computed for a different quantity than the record states.
            | Self::CostEnergyMismatch { .. }
            // The signed record does not vouch for the clock behind this duration.
            | Self::DurationNotBillable { .. }
            // A price the record's own evidence contradicts is not one either
            // party can settle against.
            | Self::SignedTariffChangeInsideSession { .. }
            // As is one the record's own periods do not account for.
            | Self::CostDurationExceedsRecord { .. }
            // Import billed as export is the fault that reverses the sign of a
            // settlement, and `[A6 §IV.1]` will not accept either side of it.
            | Self::DirectionMismatch { .. }
            // One session, one session fee.
            | Self::FlatChargedMoreThanOnce { .. }
            // Two currencies on one record is a record with no total.
            | Self::CostCurrencyMismatch { .. }
            // A priced reservation nothing places in time cannot be checked,
            // re-rated, or given the dates an invoice line states.
            | Self::ReservationWithoutWindow
            | Self::ReservationDurationExceedsWindow { .. } => Severity::Blocking,

            // Missing evidence blocks a German energy invoice `[MessEG §33]` and is lawful
            // elsewhere, so it is a warning here and the billing layer decides.
            //
            // A tariff that charges nothing per kWh is lawful below 50 kW, so this is a warning
            // too.
            Self::NoEvidence
            | Self::Interpolated { .. }
            | Self::EnergyNotPriced { .. }
            | Self::RatingNote { .. } => Severity::Warning,
        }
    }
}

impl core::fmt::Display for Finding {
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per variant, and a finding's sentence is the whole of \
                  what a partner integration is debugged from — splitting the \
                  table by group would hide which variants have a sentence and \
                  which do not"
    )]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::DoesNotConserve { periods, total } => write!(
                f,
                "the periods sum to {periods} but the record claims {total}"
            ),
            Self::NoPeriods => write!(f, "the record has no charging periods"),
            Self::EndsBeforeItStarts => write!(f, "the record ends before it starts"),
            Self::PeriodOutsideSession { start } => {
                write!(f, "a period at {start} lies outside the session window")
            }
            Self::PeriodsOutOfOrder { start } => {
                write!(f, "the period at {start} is out of time order")
            }
            Self::DuplicatePeriod { start } => {
                write!(f, "two periods start at {start}")
            }
            Self::NoEvidence => write!(f, "no signed evidence backs this record"),
            Self::EnergyNotBillable => write!(
                f,
                "the evidence attached to this record says its own energy is not billable: a claim its own attachments contradict"
            ),
            Self::Interpolated { count } => write!(
                f,
                "{count} period(s) were interpolated between readings rather than measured"
            ),
            Self::NoDuration => write!(f, "the record has energy but no duration"),
            Self::EnergyWhileNotCharging { start, energy } => write!(
                f,
                "the period at {start} moved {energy} while claiming the session was not charging: an occupancy fee prices exactly the time it was not"
            ),
            Self::AuthStrengthOverstated { ceiling, signed } => write!(
                f,
                "the signed record claims {signed} identification but the authorisation path supports at most {ceiling}"
            ),
            Self::CostEnergyMismatch {
                priced,
                accounted,
                total,
            } => write!(
                f,
                "the price was computed for {priced} kWh — {accounted} kWh once its own block rounding and unpriced quantity are put back — and the record claims {total}"
            ),
            Self::EnergyNotPriced { total } => write!(
                f,
                "the record moved {total} and its price charges nothing per kWh: lawful below 50 kW [AFIR Art. 5(4)], and also what a dropped energy line looks like"
            ),
            Self::SignedTariffChangeInsideSession {
                at,
                on_settlement_boundary,
            } => write!(
                f,
                "the signed records mark a tariff change at {at} [OCMF Tab. 7, TX=T], inside a session this record prices with the one version in force when it started [AFIR Art. 5(4)]{}",
                if *on_settlement_boundary {
                    ""
                } else {
                    ", and not on a settlement-period boundary [PTB-A 50.7 §3.1.7.2]"
                }
            ),
            Self::DurationNotBillable { dimension } => write!(
                f,
                "the price charges for {dimension:?} but the signed records do not support billing a duration"
            ),
            Self::CostDurationExceedsRecord {
                dimension,
                priced_seconds,
                accounted_seconds,
                record_seconds,
            } => write!(
                f,
                "the price charges {priced_seconds} s of {dimension} — {accounted_seconds} s once its own block rounding and unpriced quantity are put back — and the record's own periods account for {record_seconds} s"
            ),
            Self::DirectionMismatch { claimed, signed } => write!(
                f,
                "the record claims {claimed} but the signed register measured {signed}: import and export never net"
            ),
            Self::PeriodsOverlap {
                start,
                previous_end,
            } => write!(
                f,
                "the period beginning {start} starts before the previous one ended at {previous_end}: the overlap is billed twice"
            ),
            Self::LineDoesNotReconcile {
                dimension,
                unit_price,
                base_quantity,
                amount,
                implied,
            } => write!(
                f,
                "the {dimension:?} line states {base_quantity} at {unit_price} and an amount of {amount}, but its own numbers come to {implied}"
            ),
            Self::FlatChargedMoreThanOnce { part, quantity } => write!(
                f,
                "{part} charges a session fee {quantity} times: `FLAT` is a fixed amount for the whole charging session [OCPI 2.3.0 §mod_tariffs_tariffdimensiontype_enum], and no step size applies to it"
            ),
            Self::CostCurrencyMismatch {
                session,
                reservation,
            } => write!(
                f,
                "the session is priced in {session} and its reservation in {reservation}: the two cannot be added, so this record states no total"
            ),
            Self::ReservationWithoutWindow => write!(
                f,
                "a reservation was priced and the record does not say when it ran: the amount cannot be checked against anything [OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]"
            ),
            Self::ReservationDurationExceedsWindow {
                priced_seconds,
                window_seconds,
            } => write!(
                f,
                "the reservation is priced for {priced_seconds} s and its own window ran {window_seconds} s"
            ),
            Self::RatingNote { part, note } => {
                write!(f, "the rating of {part} reports: {note}")
            }
        }
    }
}

/// Everything wrong with a CDR.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Report {
    /// Every finding, in the order they were checked.
    pub findings: Vec<Finding>,
}

impl Report {
    /// The findings that block settlement.
    pub fn blocking(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|f| f.severity() == Severity::Blocking)
    }

    /// The findings that are merely worth knowing.
    pub fn warnings(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|f| f.severity() == Severity::Warning)
    }

    /// Whether the record may be settled.
    #[must_use]
    pub fn is_settleable(&self) -> bool {
        self.blocking().next().is_none()
    }

    /// One line per finding, for an operator queue.
    pub fn reasons(&self) -> impl Iterator<Item = String> + '_ {
        self.findings.iter().map(ToString::to_string)
    }
}

/// Check a CDR that this workspace did not build.
///
/// ```no_run
/// use emob_cdr::validate;
/// # let cdr: emob_cdr::Cdr = unimplemented!();
///
/// let report = validate(&cdr);
/// if report.is_settleable() {
///     // …rate it
/// } else {
///     for reason in report.reasons() {
///         eprintln!("{reason}");
///     }
/// }
/// ```
#[must_use]
pub fn validate(cdr: &Cdr) -> Report {
    let mut findings = Vec::new();

    if cdr.periods.is_empty() {
        findings.push(Finding::NoPeriods);
    }

    let summed = cdr.periods.iter().map(|p| p.energy).sum::<Energy>();
    if summed != cdr.total_energy {
        findings.push(Finding::DoesNotConserve {
            periods: summed,
            total: cdr.total_energy,
        });
    }

    if cdr.ended_at < cdr.started_at {
        findings.push(Finding::EndsBeforeItStarts);
    } else if cdr.ended_at == cdr.started_at && !cdr.total_energy.is_zero() {
        findings.push(Finding::NoDuration);
    }

    check_periods(cdr, &mut findings);

    match &cdr.evidence {
        None => findings.push(Finding::NoEvidence),
        Some(evidence) => {
            if !evidence.energy_billable {
                findings.push(Finding::EnergyNotBillable);
            }
            let ceiling = cdr.auth_path.strongest_plausible_level();
            if evidence.identification_strength > ceiling {
                findings.push(Finding::AuthStrengthOverstated {
                    ceiling,
                    signed: evidence.identification_strength,
                });
            }
            if let Some(signed) = evidence.direction
                && signed != cdr.direction
            {
                findings.push(Finding::DirectionMismatch {
                    claimed: cdr.direction,
                    signed,
                });
            }
        }
    }

    if let Some(cost) = &cdr.cost {
        check_cost(cdr, cost, &mut findings);
        check_reservation_cost(cdr, cost, &mut findings);
    }

    let interpolated = cdr
        .periods
        .iter()
        .filter(|p| p.provenance == emob_session::Provenance::Interpolated)
        .count();
    if interpolated > 0 {
        findings.push(Finding::Interpolated {
            count: interpolated,
        });
    }

    Report { findings }
}

/// The money on the record, checked against the record and against itself.
fn check_cost(cdr: &Cdr, cost: &crate::cdr::Cost, findings: &mut Vec<Finding>) {
    // Only where the price charges for energy: a tariff without an energy price is lawful below 50
    // kW.
    //
    // Two things may stand between a billed and a measured quantity, and the rating states both:
    //
    // - a `step_size` bills up to one block more `[OCPI 2.3.0 §mod_cdrs_step_size]`;
    // - a dimension no element matched has "no costs for that Tariff Dimension"
    //   `[OCPI 2.3.0 §Tariff]`, as in "the first 10 kWh are free".
    //
    // `emob_tariff::Rated::accounted_quantity_for` takes both into account exactly. Any difference
    // left means that the price was computed for another session.
    match cost.rated.amount_for(Dimension::Energy) {
        Some(_) => {
            let accounted = cost.rated.accounted_quantity_for(Dimension::Energy);
            if accounted != cdr.total_energy.kwh() {
                findings.push(Finding::CostEnergyMismatch {
                    priced: cost.rated.base_quantity_for(Dimension::Energy),
                    accounted,
                    total: cdr.total_energy,
                });
            }
        }
        None if !cdr.total_energy.is_zero() => {
            findings.push(Finding::EnergyNotPriced {
                total: cdr.total_energy,
            });
        }
        None => {}
    }
    // The station's own account of where its price changed, against a record
    // priced by one version. The builder refuses to emit this; a partner's
    // exporter has no such gate.
    if let Some(evidence) = &cdr.evidence
        && let Some(&at) = evidence
            .tariff_changes
            .iter()
            .find(|&&at| at > cdr.started_at && at < cdr.ended_at)
    {
        findings.push(Finding::SignedTariffChangeInsideSession {
            at,
            on_settlement_boundary: emob_session::QuarterHour::is_boundary(at),
        });
    }

    // The same gate the builder applies, re-applied to a record somebody
    // else built. A partner that prices a duration off an unsynchronised
    // clock has produced a number this side cannot defend either.
    if let Some(evidence) = &cdr.evidence
        && !evidence.duration_billable
    {
        for dimension in [Dimension::Time, Dimension::ParkingTime] {
            if cost.rated.amount_for(dimension).is_some() {
                findings.push(Finding::DurationNotBillable { dimension });
            }
        }
    }

    // The minutes too: occupancy is priced per minute `[AFIR Art. 5(4)]`.
    //
    // Compared in whole seconds, which is exact. A duration in hours often has no exact decimal.
    for dimension in [Dimension::Time, Dimension::ParkingTime] {
        // A declared block is subtracted. The mere presence of a rounding note excuses nothing.
        let accounted_by_the_price = cost.rated.accounted_quantity_for(dimension);
        // Which activity a dimension may be charged against
        // `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`. Minutes in which the operator withheld
        // power belong to neither.
        let accounted = seconds_of(cdr, |activity| {
            Dimension::pricing(activity) == Some(dimension)
        });
        // Only an excess is a fault: charging for fewer minutes is lawful.
        if accounted_by_the_price > accounted {
            findings.push(Finding::CostDurationExceedsRecord {
                dimension,
                priced_seconds: cost.rated.base_quantity_for(dimension),
                accounted_seconds: accounted_by_the_price,
                record_seconds: accounted,
            });
        }
    }

    check_rating(&cost.rated, CostPart::Session, findings);
}

/// The reservation's price, checked like the session's: lines reproduce their amounts, a fee is
/// charged once, notes travel.
///
/// A reservation is a second [`emob_tariff::Rated`] with its own `total_reservation_cost`
/// `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`. Its energy is not checked, because it
/// has no meter series.
fn check_reservation_cost(cdr: &Cdr, cost: &crate::cdr::Cost, findings: &mut Vec<Finding>) {
    let Some(rated) = &cost.reservation else {
        return;
    };

    // Two currencies on one record is a record with no total: `Cost::gross`
    // adds them, `total_price` on the OCPI crossing adds their nets, and an
    // invoice states one currency per document.
    if !cost.currencies_agree() {
        findings.push(Finding::CostCurrencyMismatch {
            session: cost.rated.currency,
            reservation: rated.currency,
        });
    }

    // The window is the only thing the amount can be checked against, and it
    // is not derivable from anything else on the record.
    match cdr.reservation {
        None => findings.push(Finding::ReservationWithoutWindow),
        Some(held) => {
            // `rate_reservation` feeds the reservation's minutes to `TIME`, so
            // that is the dimension the window bounds. One-sided, for the same
            // reason `CostDurationExceedsRecord` is.
            let priced = rated.base_quantity_for(Dimension::Time);
            let window = Decimal::from(held.seconds());
            if priced > window {
                findings.push(Finding::ReservationDurationExceedsWindow {
                    priced_seconds: priced,
                    window_seconds: window,
                });
            }
        }
    }

    check_rating(rated, CostPart::Reservation, findings);
}

/// What is asked of any rating on a record, whichever part it prices.
fn check_rating(rated: &Rated, part: CostPart, findings: &mut Vec<Finding>) {
    // The only check that reads an amount; see `Finding::LineDoesNotReconcile`.
    for line in &rated.lines {
        if !line.reconciles() {
            let per_unit = emob_tariff::Line::base_units_per_unit(line.dimension);
            findings.push(Finding::LineDoesNotReconcile {
                dimension: line.dimension,
                unit_price: line.unit_price,
                base_quantity: line.base_quantity,
                amount: line.amount,
                implied: line.base_quantity * line.unit_price / per_unit,
            });
        }
    }

    // `FLAT` is a "fixed amount for the whole charging session"
    // `[OCPI 2.3.0 §mod_tariffs_tariffdimensiontype_enum]`. No other check reads it.
    let flat = rated.base_quantity_for(Dimension::Flat);
    if flat > Decimal::ONE {
        findings.push(Finding::FlatChargedMoreThanOnce {
            part,
            quantity: flat,
        });
    }

    for note in &rated.notes {
        findings.push(Finding::RatingNote {
            part,
            note: note.to_string(),
        });
    }
}

/// The whole seconds the record's own periods spend in activities `keep` admits. Read off the
/// periods and not through [`Cdr::chargeable`], so that malformed periods still give a number.
fn seconds_of(cdr: &Cdr, keep: impl Fn(Activity) -> bool) -> Decimal {
    let seconds: i64 = cdr
        .periods
        .iter()
        .filter(|period| keep(period.activity))
        .map(|period| period.duration().whole_seconds().max(0))
        .sum();
    Decimal::from(seconds)
}

/// The periods, checked against each other and against the session window. A period must lie
/// inside the session window exactly and must not contradict its own activity.
fn check_periods(cdr: &Cdr, findings: &mut Vec<Finding>) {
    let mut previous: Option<(time::OffsetDateTime, time::OffsetDateTime)> = None;
    for period in &cdr.periods {
        if let Some((prev_start, prev_end)) = previous {
            if period.start < prev_start {
                findings.push(Finding::PeriodsOutOfOrder {
                    start: period.start,
                });
            } else if period.start == prev_start {
                findings.push(Finding::DuplicatePeriod {
                    start: period.start,
                });
            } else if period.start < prev_end {
                // Ascending starts, inside the session, and fifteen minutes counted twice.
                findings.push(Finding::PeriodsOverlap {
                    start: period.start,
                    previous_end: prev_end,
                });
            }
        }
        if period.start < cdr.started_at || period.end > cdr.ended_at || period.end < period.start {
            findings.push(Finding::PeriodOutsideSession {
                start: period.start,
            });
        }
        if !period.activity.transfers_energy() && !period.energy.is_zero() {
            findings.push(Finding::EnergyWhileNotCharging {
                start: period.start,
                energy: period.energy,
            });
        }
        previous = Some((period.start, period.end));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdr::{CdrKey, ChargingPeriod, Cost, EvidenceRef};
    use emob_core::{Currency, Direction, IdentificationStrength, PartyId};
    use emob_session::{AuthPath, Provenance, QuarterHour};
    use emob_tariff::PriceLimit;
    use emob_tariff::RatingNote;
    use emob_tariff::{PriceComponent, Tariff, TariffKind};
    use std::str::FromStr;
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

    fn period(from: i64, to: i64, energy: &str) -> ChargingPeriod {
        ChargingPeriod {
            quarter_hour: QuarterHour::containing(at(from)),
            start: at(from),
            end: at(to),
            energy: kwh(energy),
            activity: Activity::Charging,
            provenance: Provenance::Measured,
        }
    }

    fn good_cdr() -> Cdr {
        Cdr {
            key: CdrKey {
                party: PartyId::new("DE", "ABC").unwrap(),
                id: "1".parse().unwrap(),
            },
            reservation: None,
            session_id: "s-1".parse().unwrap(),
            evse_id: "DE*AB7*E840*6487".parse().unwrap(),
            started_at: at(0),
            ended_at: at(30),
            auth_path: AuthPath::Roaming,
            authorization_reference: Some("auth-9".into()),
            periods: vec![period(0, 15, "10.000"), period(15, 30, "8.000")],
            total_energy: kwh("18.000"),
            direction: Direction::Import,
            clock: emob_core::ClockResolution::conforming(),
            evidence: Some(EvidenceRef {
                encoding_method: "OCMF".into(),
                payload_digests: vec![[1u8; 32]],
                identification_strength: IdentificationStrength::Trusted,
                energy_billable: true,
                duration_billable: true,
                direction: Some(Direction::Import),
                compensated_loss: None,
                tariff_changes: Vec::new(),
            }),
            cost: None,
            supersedes: None,
        }
    }

    fn rated(cdr: &Cdr, tariff: &Tariff) -> Cost {
        Cost {
            tariff_id: tariff.id.clone(),
            tariff_fingerprint: tariff.fingerprint(),
            // Not through `Cdr::rerated_with`: these fixtures are a partner's documents, and some
            // have shapes that function refuses.
            rated: emob_tariff::rate(tariff, &cdr.chargeable().unwrap()),
            reservation: None,
        }
    }

    fn energy_tariff(price: &str) -> Tariff {
        Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(
                emob_tariff::Dimension::Energy,
                dec(price),
            )],
        )
    }

    /// A partner's rating, assembled line by line, because `rate` never makes these shapes.
    fn partner_rating(lines: Vec<emob_tariff::Line>) -> emob_tariff::Rated {
        emob_tariff::Rated {
            lines,
            currency: Currency::EUR,
            tax_included: emob_tariff::TaxIncluded::Yes,
            adjustment: None,
            notes: Vec::new(),
        }
    }

    fn flat_line(quantity: &str, unit_price: &str) -> emob_tariff::Line {
        let quantity = dec(quantity);
        let unit_price = dec(unit_price);
        emob_tariff::Line {
            dimension: Dimension::Flat,
            quantity,
            base_quantity: quantity,
            unit_price,
            amount: quantity * unit_price,
            vat: None,
        }
    }

    #[test]
    fn a_session_fee_charged_once_per_period_is_blocked() {
        // 96 × 0.50 is 48.00, so the line reconciles, and energy and minutes match. Only the `FLAT`
        // check sees ninety-six session fees.
        let mut cdr = good_cdr();
        let tariff = energy_tariff("0.49");
        let mut cost = rated(&cdr, &tariff);
        cost.rated.lines.push(flat_line("96", "0.50"));
        cdr.cost = Some(cost);

        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report.blocking().any(|f| matches!(
                f,
                Finding::FlatChargedMoreThanOnce { part: CostPart::Session, quantity }
                    if *quantity == dec("96")
            )),
            "{:?}",
            report.findings
        );

        // One fee, charged once, is the ordinary record.
        let mut ok = good_cdr();
        let mut cost = rated(&ok, &tariff);
        cost.rated.lines.push(flat_line("1", "0.50"));
        ok.cost = Some(cost);
        assert!(validate(&ok).is_settleable());
    }

    #[test]
    fn a_reservation_cost_is_checked_the_way_the_session_cost_is() {
        // A reservation line that does not reproduce its own amount.
        let mut cdr = good_cdr();
        cdr.reservation = Some(emob_tariff::Reservation::honoured(at(-30), at(0)));
        let tariff = energy_tariff("0.49");
        let mut cost = rated(&cdr, &tariff);
        cost.reservation = Some(partner_rating(vec![emob_tariff::Line {
            dimension: Dimension::Time,
            quantity: dec("0.5"),
            base_quantity: dec("1800"),
            unit_price: dec("6.00"),
            // 1800 s at 6.00/h is 3.00, and this says otherwise.
            amount: dec("30.00"),
            vat: None,
        }]));
        cdr.cost = Some(cost);

        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report
                .blocking()
                .any(|f| matches!(f, Finding::LineDoesNotReconcile { .. })),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn a_reservation_priced_for_longer_than_it_ran_is_blocked() {
        let mut cdr = good_cdr();
        // Held for half an hour…
        cdr.reservation = Some(emob_tariff::Reservation::honoured(at(-30), at(0)));
        let tariff = energy_tariff("0.49");
        let mut cost = rated(&cdr, &tariff);
        // Billed for two.
        cost.reservation = Some(partner_rating(vec![emob_tariff::Line {
            dimension: Dimension::Time,
            quantity: dec("2"),
            base_quantity: dec("7200"),
            unit_price: dec("6.00"),
            amount: dec("12.00"),
            vat: None,
        }]));
        cdr.cost = Some(cost);

        assert!(
            validate(&cdr)
                .blocking()
                .any(|f| matches!(f, Finding::ReservationDurationExceedsWindow { .. }))
        );
    }

    #[test]
    fn a_priced_reservation_with_no_window_is_blocked() {
        // OCPI carries `total_reservation_cost` and no field for when the reservation ran.
        let mut cdr = good_cdr();
        let tariff = energy_tariff("0.49");
        let mut cost = rated(&cdr, &tariff);
        cost.reservation = Some(partner_rating(vec![flat_line("1", "2.00")]));
        cdr.cost = Some(cost);
        assert!(
            validate(&cdr)
                .blocking()
                .any(|f| matches!(f, Finding::ReservationWithoutWindow))
        );
    }

    #[test]
    fn two_currencies_on_one_record_is_a_record_with_no_total() {
        let mut cdr = good_cdr();
        cdr.reservation = Some(emob_tariff::Reservation::honoured(at(-30), at(0)));
        let tariff = energy_tariff("0.49");
        let mut cost = rated(&cdr, &tariff);
        let mut reservation = partner_rating(vec![flat_line("1", "2.00")]);
        reservation.currency = Currency::new("CHF").unwrap();
        cost.reservation = Some(reservation);
        cdr.cost = Some(cost);

        let report = validate(&cdr);
        assert!(
            report
                .blocking()
                .any(|f| matches!(f, Finding::CostCurrencyMismatch { .. }))
        );
        // The total the record states is the one that cannot be trusted.
        assert!(!report.is_settleable());
    }

    #[test]
    fn a_good_cdr_passes_clean() {
        let report = validate(&good_cdr());
        assert!(report.findings.is_empty(), "{:?}", report.findings);
        assert!(report.is_settleable());
    }

    #[test]
    fn overlapping_periods_bill_a_minute_twice_and_are_blocked() {
        // Ascending starts, inside the session, and the energy sums to the total; but fifteen
        // minutes are in two periods, and an occupancy fee charges them twice `[AFIR Art. 5(4)]`.
        let mut cdr = good_cdr();
        cdr.periods = vec![period(0, 30, "10.000"), period(15, 30, "8.000")];

        let report = validate(&cdr);
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::PeriodsOverlap { .. })),
            "{:?}",
            report.findings
        );
        assert!(!report.is_settleable());
        assert!(
            report.reasons().any(|r| r.contains("billed twice")),
            "the operator has to be told what the overlap costs"
        );

        // Touching, not overlapping, is the ordinary case and says nothing.
        let mut fine = good_cdr();
        fine.periods = vec![period(0, 15, "10.000"), period(15, 30, "8.000")];
        assert!(validate(&fine).findings.is_empty());
    }

    #[test]
    fn a_line_that_does_not_explain_its_own_amount_is_blocked() {
        // `CostEnergyMismatch` compares the priced *quantity* only, so the amount needs a check of
        // its own.
        let mut cdr = good_cdr();
        let tariff = energy_tariff("0.49");
        let mut cost = rated(&cdr, &tariff);
        cost.rated.lines[0].amount = dec("9.80"); // 18 kWh at 0.49 is 8.82
        cdr.cost = Some(cost);

        let report = validate(&cdr);
        assert!(
            report.findings.iter().any(|f| matches!(
                f,
                Finding::LineDoesNotReconcile {
                    dimension: Dimension::Energy,
                    ..
                }
            )),
            "{:?}",
            report.findings
        );
        assert!(!report.is_settleable());
        assert!(report.reasons().any(|r| r.contains("come to 8.82")));

        // A rating made here reconciles.
        let mut honest = good_cdr();
        honest.cost = Some(rated(&honest, &tariff));
        assert!(
            !validate(&honest)
                .findings
                .iter()
                .any(|f| matches!(f, Finding::LineDoesNotReconcile { .. }))
        );
    }

    #[test]
    fn a_record_that_does_not_add_up_is_blocked() {
        let mut cdr = good_cdr();
        cdr.total_energy = kwh("20.000");
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report
                .reasons()
                .any(|r| r.contains("sum to 18.000 kWh but the record claims 20.000 kWh"))
        );
    }

    #[test]
    fn nothing_is_silently_repaired() {
        let mut cdr = good_cdr();
        cdr.total_energy = kwh("20.000");
        let before = cdr.clone();
        let _ = validate(&cdr);
        assert_eq!(cdr, before, "validation never mutates");
    }

    #[test]
    fn every_problem_is_reported_not_just_the_first() {
        let mut cdr = good_cdr();
        cdr.total_energy = kwh("20.000");
        cdr.ended_at = at(-5);
        cdr.evidence = None;

        let report = validate(&cdr);
        assert!(report.findings.len() >= 3, "{:?}", report.findings);
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::DoesNotConserve { .. }))
        );
        assert!(report.findings.contains(&Finding::EndsBeforeItStarts));
        assert!(report.findings.contains(&Finding::NoEvidence));
    }

    #[test]
    fn evidence_that_contradicts_its_own_record_blocks_where_absence_warns() {
        // A record with no evidence may be lawful settlement outside Germany.
        // One whose evidence is present and *failed* is a claim its own
        // attachments contradict, and no regime accepts that.
        let mut cdr = good_cdr();
        cdr.evidence.as_mut().unwrap().energy_billable = false;
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(report.findings.contains(&Finding::EnergyNotBillable));
        assert!(
            report
                .reasons()
                .any(|r| r.contains("its own attachments contradict"))
        );
    }

    #[test]
    fn missing_evidence_is_a_warning_not_a_block() {
        // Blocking here would make this crate refuse lawful settlement outside
        // Germany; the billing layer knows which regime applies.
        let mut cdr = good_cdr();
        cdr.evidence = None;
        let report = validate(&cdr);
        assert!(report.is_settleable());
        assert_eq!(report.warnings().count(), 1);
    }

    #[test]
    fn an_overstated_authorisation_blocks() {
        let mut cdr = good_cdr();
        cdr.auth_path = AuthPath::AutoCharge; // hearsay at best
        if let Some(e) = cdr.evidence.as_mut() {
            e.identification_strength = IdentificationStrength::Secure;
        }
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report
                .reasons()
                .any(|r| r.contains("claims secure identification"))
        );
    }

    #[test]
    fn out_of_order_periods_are_caught() {
        let mut cdr = good_cdr();
        cdr.periods.swap(0, 1);
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::PeriodsOutOfOrder { .. }))
        );
    }

    #[test]
    fn duplicate_periods_are_caught() {
        let mut cdr = good_cdr();
        cdr.periods[1].start = cdr.periods[0].start;
        cdr.periods[1].end = cdr.periods[0].end;
        cdr.periods[1].energy = kwh("8.000");
        let report = validate(&cdr);
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::DuplicatePeriod { .. }))
        );
    }

    #[test]
    fn a_period_outside_the_window_is_caught() {
        let mut cdr = good_cdr();
        cdr.periods.push(period(120, 135, "0"));
        let report = validate(&cdr);
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::PeriodOutsideSession { .. }))
        );
    }

    #[test]
    fn a_session_starting_mid_slot_reports_the_slot_and_the_window_separately() {
        // The first period belongs to the quarter hour beginning 10:00 and runs from 10:07, when
        // the session began.
        let cdr = Cdr {
            started_at: at(7),
            ended_at: at(23),
            periods: vec![
                ChargingPeriod {
                    quarter_hour: QuarterHour::containing(at(0)),
                    start: at(7),
                    end: at(15),
                    energy: kwh("4.000"),
                    activity: Activity::Charging,
                    provenance: Provenance::Interpolated,
                },
                ChargingPeriod {
                    quarter_hour: QuarterHour::containing(at(15)),
                    start: at(15),
                    end: at(23),
                    energy: kwh("4.000"),
                    activity: Activity::Charging,
                    provenance: Provenance::Interpolated,
                },
            ],
            total_energy: kwh("8.000"),
            ..good_cdr()
        };

        let report = validate(&cdr);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::PeriodOutsideSession { .. })),
            "{:?}",
            report.findings
        );
        assert_eq!(cdr.periods[0].quarter_hour.start(), at(0));
        assert!(report.is_settleable());
    }

    #[test]
    fn a_price_computed_for_a_different_quantity_blocks_settlement() {
        // A price computed from another session than the one the record describes.
        let mut cdr = good_cdr();
        cdr.cost = Some(rated(&cdr, &energy_tariff("0.49")));
        assert!(validate(&cdr).is_settleable());

        // The partner restates the energy without re-rating.
        cdr.total_energy = kwh("20.000");
        cdr.periods[1].energy = kwh("10.000");
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::CostEnergyMismatch { .. })),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn a_quantity_the_rating_gave_away_is_not_a_quantity_it_got_wrong() {
        // "The first 10 kWh are free, then 0.49": nothing matches the first ten, and "there will be
        // no costs for that Tariff Dimension" `[OCPI 2.3.0 §Tariff]`. That is a price and not a
        // fault.
        let mut cdr = good_cdr();
        let mut promo = energy_tariff("0.49");
        promo.elements[0].restrictions.min_kwh = Some(dec("10"));
        cdr.cost = Some(rated(&cdr, &promo));

        let priced = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(priced.base_quantity_for(Dimension::Energy), dec("8.000"));
        assert_eq!(priced.unpriced_for(Dimension::Energy), dec("10.000"));

        let report = validate(&cdr);
        assert!(
            report.is_settleable(),
            "a promotional first tier is a price: {:?}",
            report.reasons().collect::<Vec<_>>()
        );
        // The quantity nobody was charged for is still a warning.
        assert!(report.warnings().any(|f| matches!(
            f,
            Finding::RatingNote { note, .. } if note.contains("10.000 kWh was not charged")
        )));
    }

    #[test]
    fn a_declared_block_excuses_the_block_and_not_whatever_sits_beside_it() {
        // A `step_size` may bill up to one block more than was delivered. Only the declared block
        // is excused.
        let mut cdr = good_cdr();
        let mut tariff = energy_tariff("0.49");
        tariff.elements[0]
            .components
            .push(PriceComponent::new(Dimension::ParkingTime, dec("6.00")).with_step_size(3600));
        cdr.periods.push(ChargingPeriod {
            quarter_hour: QuarterHour::containing(at(30)),
            start: at(30),
            end: at(40),
            energy: Energy::ZERO,
            activity: Activity::Parked,
            provenance: Provenance::Measured,
        });
        cdr.ended_at = at(40);
        cdr.cost = Some(rated(&cdr, &tariff));

        // Ten minutes of occupancy, rounded up to the hour: lawful, and stated.
        let priced = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(
            priced.base_quantity_for(Dimension::ParkingTime),
            dec("3600")
        );
        assert_eq!(
            priced.block_surplus_for(Dimension::ParkingTime),
            dec("3000")
        );
        assert!(validate(&cdr).is_settleable());

        // Now a partner bills four hours behind the same one-hour block.
        let mut over = cdr.cost.take().unwrap();
        let line = over
            .rated
            .lines
            .iter_mut()
            .find(|l| l.dimension == Dimension::ParkingTime)
            .unwrap();
        line.base_quantity = dec("14400");
        line.quantity = dec("4");
        line.amount = dec("24.00");
        cdr.cost = Some(over);

        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report.findings.iter().any(|f| matches!(
                f,
                Finding::CostDurationExceedsRecord {
                    dimension: Dimension::ParkingTime,
                    ..
                }
            )),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_lawful_per_minute_tariff_settles_and_says_it_priced_no_energy() {
        // A tariff per minute has no energy line. It is lawful below 50 kW `[AFIR Art. 5(4)]` and
        // must not read as "priced for 0 kWh".
        let mut cdr = good_cdr();
        let by_the_minute = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(
                emob_tariff::Dimension::Time,
                dec("6.00"),
            )],
        );
        cdr.cost = Some(rated(&cdr, &by_the_minute));

        let report = validate(&cdr);
        assert!(
            report.is_settleable(),
            "a 22 kW post priced per minute is an ordinary product: {:?}",
            report.blocking().collect::<Vec<_>>()
        );
        // Still reported, because a dropped energy line looks the same.
        assert!(
            report
                .warnings()
                .any(|f| matches!(f, Finding::EnergyNotPriced { .. })),
            "{:?}",
            report.findings
        );
        assert!(
            report
                .reasons()
                .any(|r| r.contains("charges nothing per kWh"))
        );
    }

    #[test]
    fn a_price_charging_for_more_minutes_than_the_record_spans_is_blocked() {
        // The duration counterpart of `CostEnergyMismatch`: occupancy is priced per minute
        // `[AFIR Art. 5(4)]`.
        let mut cdr = good_cdr();
        let per_hour = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(
                emob_tariff::Dimension::Time,
                dec("6.00"),
            )],
        );
        cdr.cost = Some(rated(&cdr, &per_hour));
        assert!(
            !validate(&cdr)
                .findings
                .iter()
                .any(|f| matches!(f, Finding::CostDurationExceedsRecord { .. })),
            "a rating of the record's own periods charges the record's own minutes"
        );

        // The partner shortens the session without re-rating: thirty minutes of
        // charging time billed on a record that now accounts for fifteen.
        cdr.periods.pop();
        cdr.total_energy = kwh("10.000");
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report.findings.iter().any(|f| matches!(
                f,
                Finding::CostDurationExceedsRecord {
                    dimension: emob_tariff::Dimension::Time,
                    ..
                }
            )),
            "{:?}",
            report.findings
        );
        assert!(report.reasons().any(|r| r.contains("1800 s")));
    }

    #[test]
    fn a_price_charging_for_fewer_minutes_than_the_record_spans_is_not_a_fault() {
        // An occupancy fee that begins after four hours prices nothing on a thirty-minute session,
        // and a dimension no element matched costs nothing `[OCPI 2.3.0 §Tariff]`.
        let mut cdr = good_cdr();
        let late_fee = Tariff {
            elements: vec![emob_tariff::TariffElement {
                components: vec![PriceComponent::new(
                    emob_tariff::Dimension::Time,
                    dec("6.00"),
                )],
                restrictions: emob_tariff::Restrictions {
                    min_duration_s: Some(4 * 60 * 60),
                    ..emob_tariff::Restrictions::default()
                },
            }],
            ..energy_tariff("0.49")
        };
        cdr.cost = Some(rated(&cdr, &late_fee));

        let report = validate(&cdr);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::CostDurationExceedsRecord { .. })),
            "{:?}",
            report.findings
        );
        assert!(
            report.is_settleable(),
            "{:?}",
            report.blocking().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_partner_claiming_the_wrong_direction_is_blocked() {
        let mut cdr = good_cdr();
        cdr.evidence.as_mut().unwrap().direction = Some(Direction::Export);
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(report.reasons().any(|r| r.contains("never net")));
    }

    #[test]
    fn a_partner_pricing_a_duration_off_an_undefendable_clock_is_blocked() {
        let mut cdr = good_cdr();
        cdr.evidence.as_mut().unwrap().duration_billable = false;

        let occupancy = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(emob_tariff::Dimension::Energy, dec("0.49")),
                PriceComponent::new(emob_tariff::Dimension::Time, dec("6.00")),
            ],
        );
        cdr.cost = Some(rated(&cdr, &occupancy));

        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::DurationNotBillable { .. })),
            "{:?}",
            report.findings
        );

        // A per-kWh price on the same record settles: the register is fine.
        cdr.cost = Some(rated(&cdr, &energy_tariff("0.49")));
        assert!(validate(&cdr).is_settleable());
    }

    #[test]
    fn a_rating_note_travels_as_a_warning_rather_than_a_block() {
        let mut cdr = good_cdr();
        let mut tariff = energy_tariff("0.49");
        tariff.min_price = Some(PriceLimit::gross(dec("50.00")));
        cdr.cost = Some(rated(&cdr, &tariff));

        let report = validate(&cdr);
        assert!(report.is_settleable(), "a minimum charge is lawful");
        assert!(
            report.reasons().any(|r| r.contains("minimum")),
            "{:?}",
            report.findings
        );
    }

    #[test]
    fn block_rounding_bills_more_than_was_delivered_without_being_a_mismatch() {
        let mut cdr = good_cdr();
        let mut tariff = energy_tariff("0.49");
        tariff.elements[0].components[0].step_size = 1_000_000; // whole MWh
        cdr.cost = Some(rated(&cdr, &tariff));

        let report = validate(&cdr);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::CostEnergyMismatch { .. })),
            "rounding up is lawful and says so in its own note: {:?}",
            report.findings
        );
        assert!(report.reasons().any(|r| r.contains("rounded up")));
    }

    #[test]
    fn a_block_on_the_occupancy_fee_does_not_excuse_the_kilowatt_hours() {
        // The rounding note counts per dimension: a block on the occupancy fee does not excuse a
        // mismatch of the energy.
        let mut cdr = good_cdr();
        let mut tariff = energy_tariff("0.49");
        // A time block that will round, on a dimension this record does charge.
        tariff.elements[0]
            .components
            .push(PriceComponent::new(Dimension::ParkingTime, dec("6.00")).with_step_size(3600));
        // A period the tariff will price as occupancy, so the note fires.
        cdr.periods.push(ChargingPeriod {
            quarter_hour: QuarterHour::containing(at(30)),
            start: at(30),
            end: at(40),
            energy: Energy::ZERO,
            activity: Activity::Parked,
            provenance: Provenance::Measured,
        });
        cdr.ended_at = at(40);
        cdr.cost = Some(rated(&cdr, &tariff));
        assert!(
            cdr.cost
                .as_ref()
                .unwrap()
                .rated
                .notes
                .iter()
                .any(|n| matches!(n, RatingNote::RoundedToBlock { .. })),
            "the fixture has to actually round, or it proves nothing"
        );

        // Now restate the energy the way a partner's exporter would get it
        // wrong. Nothing rounded the *energy*, so this is a mismatch.
        cdr.total_energy = kwh("18.000");
        let mut priced = cdr.cost.take().unwrap();
        priced.rated.lines[0].base_quantity = dec("40");
        priced.rated.lines[0].quantity = dec("40");
        priced.rated.lines[0].amount = dec("19.60");
        cdr.cost = Some(priced);

        let report = validate(&cdr);
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::CostEnergyMismatch { .. })),
            "a block on the occupancy fee says nothing about the energy: {:?}",
            report.findings
        );
        assert!(!report.is_settleable());
    }

    #[test]
    fn a_period_that_moved_energy_while_not_charging_contradicts_itself() {
        // A partner that marks a period as occupancy and reports energy across it bills the wrong
        // rate, whichever field is right.
        let mut cdr = good_cdr();
        cdr.periods[1].activity = Activity::Parked;

        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(
            report.reasons().any(|r| r.contains("occupancy fee prices")),
            "{:?}",
            report.findings
        );

        // Occupancy that moved nothing is the ordinary case, and passes.
        cdr.periods[1].energy = Energy::ZERO;
        cdr.total_energy = kwh("10.000");
        assert!(validate(&cdr).is_settleable());
    }

    #[test]
    fn interpolation_is_reported_as_a_warning() {
        let mut cdr = good_cdr();
        cdr.periods[0].provenance = Provenance::Interpolated;
        let report = validate(&cdr);
        assert!(report.is_settleable());
        assert!(
            report
                .findings
                .contains(&Finding::Interpolated { count: 1 })
        );
    }

    #[test]
    fn an_empty_record_is_blocked() {
        let mut cdr = good_cdr();
        cdr.periods.clear();
        cdr.total_energy = Energy::ZERO;
        let report = validate(&cdr);
        assert!(!report.is_settleable());
        assert!(report.findings.contains(&Finding::NoPeriods));
    }

    #[test]
    fn energy_without_duration_is_blocked() {
        let mut cdr = good_cdr();
        cdr.ended_at = cdr.started_at;
        let report = validate(&cdr);
        assert!(report.findings.contains(&Finding::NoDuration));
        assert!(!report.is_settleable());
    }
}
