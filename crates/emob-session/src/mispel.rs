//! The `MiSpeL` month: how much of a bidirectional charging site's grid draw is
//! relieved of levies under the Bundesnetzagentur's Festlegung 618-25-02 of
//! 01.10.2026.
//!
//! Energy fed back out of a store, and a bidirectional point is one
//! `[MiSpeL A1 3.2.5]`, relieves the same amount of grid draw
//! `[MiSpeL Tenor 1]`. [`month`] nets a calendar month or Rumpfmonat under the
//! Abgrenzungsoption (Anlage 1), Basisfall A2 (Z1 and Z2, formulas (1)–(21)) or
//! Sonderfall A11 (Z1 only).
//!
//! Not computed: the Pauschaloption, which awaits a state-aid approval
//! `[MiSpeL Tenor 9]` b); the market premium, formulas (23)–(33)
//! `[MiSpeL A1 10.1.2]`; stationary stores (A1, A3, A4).
//!
//! Citations: `[MiSpeL A1 (n)]` is formula n of Anlage 1, `[MiSpeL A1 3.2.5]` a
//! section, `[MiSpeL Tenor n]` a Tenorziffer (Amtsblatt 19/2026, Vfg. Nr.
//! 73/2026).
//!
//! # Inputs
//!
//! - Z1, the grid meter: `Z1NB¼` drawn and `Z1NE¼` fed in, as the
//!   Messstellenbetreiber states them. Every quarter hour of the governed
//!   window must be there once, or the month is refused.
//! - Z2, the meter behind the bidirectional points: `Z2V¼` and `Z2E¼` are the
//!   sums of the covered points' [`SessionSplit`] slots by [`Direction`]
//!   `[MiSpeL A1 3.2.6]`.
//!
//! A unidirectional point is sonstiger Verbrauch and stays out of Z2
//! `[MiSpeL A1 3.2.5]`. A discharge at a point the Messkonzept does not cover
//! is refused.
//!
//! # When the rules govern
//!
//! From 21.10.2026 `[MiSpeL Tenor 8]`; until 30.09.2027 only with the grid and
//! metering operators' consent `[MiSpeL Tenor 9]` a). An installation already
//! assigned switches on the first of a month. A first assignment may start
//! mid-month, and the rest of that month is a Rumpfmonat `[MiSpeL A1 11]`.
//!
//! The calendar is Europe/Berlin, so days of a clock change have 92 or 100
//! quarter hours.

use std::collections::{BTreeMap, BTreeSet};

use emob_core::{Direction, EvseId, Formelsatz, QuarterHour, TimeZone};
use rust_decimal::Decimal;
use time::macros::date;
use time::{Date, Month as CalendarMonth};

use crate::split::{Provenance, SessionSplit};

/// The day the Festlegung takes effect: its Bekanntgabe, two weeks after the
/// Amtsblatt 19/2026 of 07.10.2026 `[MiSpeL Tenor 8]`.
pub const IN_EFFECT: Date = date!(2026 - 10 - 21);

/// The last day on which the rules apply only with the consent of the grid
/// and metering operators `[MiSpeL Tenor 9]` a).
pub const CONSENT_REQUIRED_UNTIL: Date = date!(2027 - 09 - 30);

/// The storage efficiency presumed for a charge point: 85 % `[MiSpeL A1 (14)]`.
pub const CHARGE_POINT_EFFICIENCY: Decimal = Decimal::from_parts(85, 0, 0, false, 2);

/// What the operator declares rather than measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Conditions {
    /// The first day the installation is assigned on the option's basis
    /// `[MiSpeL Tenor 5]`.
    pub assigned_from: Date,
    /// Whether this is the first assignment of a newly commissioned
    /// installation, the only one that may start mid-month `[MiSpeL A1 11]`.
    pub first_assignment: bool,
    /// Whether the grid and metering operators consented `[MiSpeL Tenor 9]` a).
    pub operator_consent: bool,
}

/// The part of a period the rules govern, inclusive at both ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Governed {
    /// The first governed day.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub first: Date,
    /// The last governed day.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub last: Date,
    /// Whether the window starts inside the period — a Rumpfmonat
    /// `[MiSpeL A1 11]`.
    pub rumpf: bool,
}

/// Why a period is not netted. Each names the rule it rests on.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Refusal {
    /// The period ends before the Festlegung took effect.
    #[error("the period ends before the Festlegung took effect on {IN_EFFECT} (Tenorziffer 8)")]
    BeforeTheRules,
    /// The period ends before the installation was assigned.
    #[error("the period ends before the installation was assigned on {assigned_from}")]
    BeforeTheAssignment {
        /// The assignment date.
        assigned_from: Date,
    },
    /// A switch of an installation already assigned, not on the first of a month.
    #[error(
        "an installation already assigned to a Veräußerungsform switches only on the first day of \
         a month (Anlage 1 § 11, § 21b Abs. 1 S. 2 EEG), not on {assigned_from}"
    )]
    MidMonthSwitch {
        /// The assignment date.
        assigned_from: Date,
    },
    /// Before 01.10.2027 without the operators' consent.
    #[error(
        "until {CONSENT_REQUIRED_UNTIL} the Festlegung applies only with the consent of the grid \
         and metering operators (Tenorziffer 9 a), and none is declared"
    )]
    NoConsent,
    /// A discharge at a point the declared Messkonzept does not cover.
    #[error(
        "{point} fed back in the quarter hour {quarter}, and the declared Messkonzept does not \
         cover it (Anlage 1 § 3.2.5): a discharge no approved Formelsatz sees is not netted"
    )]
    UncoveredDischarge {
        /// The point.
        point: EvseId,
        /// The quarter hour.
        quarter: QuarterHour,
    },
    /// A covered slot whose energy was interpolated, not measured.
    #[error(
        "{point}'s energy in the quarter hour {quarter} was interpolated, and the Festlegung nets \
         quarter-hour measurements (Anlage 1 § 3.2.1)"
    )]
    NotMeasured {
        /// The point.
        point: EvseId,
        /// The quarter hour.
        quarter: QuarterHour,
    },
    /// The grid series holds a quarter hour twice.
    #[error("the grid meter series holds the quarter hour {0} twice")]
    GridDuplicate(QuarterHour),
    /// The grid series does not cover the governed window.
    #[error(
        "the grid meter series holds {received} of the {expected} quarter hours from {first} to \
         {last}; a missing quarter hour of draw is levied draw that vanishes"
    )]
    GridIncomplete {
        /// Quarter hours the window has.
        expected: usize,
        /// Quarter hours the series supplied for it.
        received: usize,
        /// The window's first day.
        first: Date,
        /// The window's last day.
        last: Date,
    },
}

/// The part of `[first, last]` the rules govern for one installation.
///
/// # Errors
///
/// The [`Refusal`] naming the condition that leaves nothing of the period
/// governed, or the switch the text does not permit.
pub fn governed(conditions: &Conditions, first: Date, last: Date) -> Result<Governed, Refusal> {
    if IN_EFFECT > last {
        return Err(Refusal::BeforeTheRules);
    }
    let assigned_from = conditions.assigned_from;
    if !conditions.first_assignment && assigned_from.day() != 1 {
        return Err(Refusal::MidMonthSwitch { assigned_from });
    }
    if assigned_from > last {
        return Err(Refusal::BeforeTheAssignment { assigned_from });
    }
    let mut start = first.max(IN_EFFECT).max(assigned_from);

    if !conditions.operator_consent {
        if CONSENT_REQUIRED_UNTIL >= last {
            return Err(Refusal::NoConsent);
        }
        start = start.max(CONSENT_REQUIRED_UNTIL.next_day().unwrap_or(last));
    }

    Ok(Governed {
        first: start,
        last,
        rumpf: start > first,
    })
}

/// One quarter hour of the grid meter Z1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GridQuarter {
    /// The quarter hour, named by its start.
    pub quarter: QuarterHour,
    /// `Z1NB¼` — drawn from the grid, kWh, non-negative.
    pub draw: emob_core::Energy,
    /// `Z1NE¼` — fed into the grid, kWh, non-negative.
    pub feed_in: emob_core::Energy,
}

/// Check that `grid` holds every quarter hour of `governed` exactly once, so
/// that a bad file is refused when it arrives.
///
/// # Errors
///
/// [`Refusal::GridDuplicate`] and [`Refusal::GridIncomplete`].
pub fn covers(governed: &Governed, grid: &[GridQuarter]) -> Result<(), Refusal> {
    Window::of(governed).grid(grid).map(drop)
}

/// The site as its Messkonzept declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The Formelsatz with its Messkonzept.
    pub formelsatz: Formelsatz,
    /// The bidirectional points the Messkonzept covers — behind Z2 under A2,
    /// behind Z1 under A11.
    pub covered: BTreeSet<EvseId>,
}

/// The figures Basisfall A2 adds to a month, numbered as in Anlage 1.
///
/// (17)–(19) are absent: storage losses are not privileged with a charge point,
/// so (19)A2 = 0 `[MiSpeL A1 (19)]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct A2Figures {
    /// `(5)` consumption at the points, kWh.
    pub device_consumption: Decimal,
    /// `(6)` generation at the points, kWh.
    pub device_generation: Decimal,
    /// `(9)` grid electricity the points took in the same quarter hour.
    pub grid_charged: Decimal,
    /// `(10)` electricity from behind the connection the points took.
    pub plant_charged: Decimal,
    /// `(11)` feed-in out of the points, quarter hour by quarter hour.
    pub device_feed_in_base: Decimal,
    /// `(12)` Fremdtankstrom: energy a car brought from elsewhere.
    pub foreign_charge: Decimal,
    /// `(13)` feed-in out of the points that may be considered.
    pub device_feed_in_considered: Decimal,
    /// `(14)` the presumed efficiency, 0,85.
    pub efficiency: Decimal,
    /// `(15)` the part of the points' output that came from behind the
    /// connection rather than from the grid.
    pub renewable_storage_output: Decimal,
}

/// One month or Rumpfmonat under the Abgrenzungsoption, with every figure
/// numbered as in the Festlegung so that a reader can derive it again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Month {
    /// The window netted.
    pub governed: Governed,
    /// The Formelsatz it was netted under.
    pub formelsatz: Formelsatz,
    /// `(3)` total grid draw, kWh.
    pub grid_draw: Decimal,
    /// `(4)` total grid feed-in, kWh.
    pub grid_feed_in: Decimal,
    /// The A2 intermediates; `None` under A11, which has no Z2.
    pub a2: Option<A2Figures>,
    /// `(16)` / `(16)A11`: saldierungsfähige Netzeinspeisung.
    pub settleable_feed_in: Decimal,
    /// `(20)` / `(20)A11` — the quantity whose levies fall to zero.
    pub levy_reducing: Decimal,
    /// `(21)` / `(21)A11`: umlagebelasteter Netzbezug, still levied.
    pub levied_grid_draw: Decimal,
}

/// Net one calendar month of a site under the Abgrenzungsoption.
///
/// `grid` must hold every quarter hour of the governed window exactly once;
/// quarter hours outside it are ignored, so a Rumpfmonat can be handed the
/// whole month. `points` are the sessions of the site's points, each with the
/// point it ran at: covered points make Z2, uncovered ones may only draw.
///
/// # Errors
///
/// A [`Refusal`] from [`governed`], or for an uncovered discharge, an
/// interpolated covered slot (A2), or a grid series that is not complete.
#[allow(
    clippy::similar_names,
    reason = "z1nb, z1ne, z2v, z2e are the Festlegung's own meter names"
)]
pub fn month(
    year: i32,
    month: CalendarMonth,
    site: &Site,
    conditions: &Conditions,
    grid: &[GridQuarter],
    points: &[(EvseId, SessionSplit)],
) -> Result<Month, Refusal> {
    let first = Date::from_calendar_date(year, month, 1).map_err(|_| Refusal::BeforeTheRules)?;
    let last = first_of_next_month(first).previous_day().unwrap_or(first);
    let governed = governed(conditions, first, last)?;
    let window = Window::of(&governed);
    let z1 = window.grid(grid)?;

    // Z2 by quarter hour and direction, not netted before the formula.
    let mut z2: BTreeMap<QuarterHour, (Decimal, Decimal)> = BTreeMap::new();
    for (point, split) in points {
        let covered = site.covered.contains(point);
        for slot in &split.slots {
            if slot.energy.is_zero() || !window.contains(slot.quarter_hour) {
                continue;
            }
            if !covered {
                if slot.direction == Direction::Export {
                    return Err(Refusal::UncoveredDischarge {
                        point: point.clone(),
                        quarter: slot.quarter_hour,
                    });
                }
                // A unidirectional point's draw is sonstiger Verbrauch, already in Z1.
                continue;
            }
            if site.formelsatz == Formelsatz::A11 {
                continue;
            }
            if slot.provenance == Provenance::Interpolated {
                return Err(Refusal::NotMeasured {
                    point: point.clone(),
                    quarter: slot.quarter_hour,
                });
            }
            let entry = z2.entry(slot.quarter_hour).or_default();
            match slot.direction {
                Direction::Import => entry.0 += slot.energy.kwh(),
                Direction::Export => entry.1 += slot.energy.kwh(),
            }
        }
    }

    // (3), (4) `[MiSpeL A1 (3)]`, `[MiSpeL A1 (4)]`.
    let grid_draw: Decimal = z1.values().map(|q| q.draw.kwh()).sum();
    let grid_feed_in: Decimal = z1.values().map(|q| q.feed_in.kwh()).sum();

    let (a2, settleable_feed_in) = match site.formelsatz {
        // `[MiSpeL A1 (16)]` A11: with no other generation behind the
        // connection, all feed-in came out of the points.
        Formelsatz::A11 => (None, grid_feed_in),
        Formelsatz::A2 => {
            let (mut f5, mut f6, mut f9, mut f11) =
                (Decimal::ZERO, Decimal::ZERO, Decimal::ZERO, Decimal::ZERO);
            for (quarter, &(z2v, z2e)) in &z2 {
                // The caller checked the grid series, so the value exists.
                let (z1nb, z1ne) = z1.get(quarter).map_or((Decimal::ZERO, Decimal::ZERO), |q| {
                    (q.draw.kwh(), q.feed_in.kwh())
                });
                f5 += z2v; // (5)
                f6 += z2e; // (6)
                // `[MiSpeL A1 (1)]`: grid draw goes to the points first.
                f9 += z1nb.min(z2v);
                // `[MiSpeL A1 (2)]`: feed-in comes out of the points first.
                f11 += z1ne.min(z2e);
            }
            let f10 = f5 - f9; // `[MiSpeL A1 (10)]`
            let f12 = (f6 - f5).max(Decimal::ZERO); // `[MiSpeL A1 (12)]` Fremdtankstrom
            let f13 = (f11 - f12).max(Decimal::ZERO); // `[MiSpeL A1 (13)]`
            let f14 = CHARGE_POINT_EFFICIENCY; // `[MiSpeL A1 (14)]` A2
            let f15 = f14 * f10; // `[MiSpeL A1 (15)]`
            let f16 = (f13 - f15).max(Decimal::ZERO); // `[MiSpeL A1 (16)]`
            (
                Some(A2Figures {
                    device_consumption: f5,
                    device_generation: f6,
                    grid_charged: f9,
                    plant_charged: f10,
                    device_feed_in_base: f11,
                    foreign_charge: f12,
                    device_feed_in_considered: f13,
                    efficiency: f14,
                    renewable_storage_output: f15,
                }),
                f16,
            )
        }
    };

    // `[MiSpeL A1 (20)]` with (19)A2 = 0, and `[MiSpeL A1 (21)]`.
    let levy_reducing = settleable_feed_in.min(grid_draw);
    Ok(Month {
        governed,
        formelsatz: site.formelsatz,
        grid_draw,
        grid_feed_in,
        a2,
        settleable_feed_in,
        levy_reducing,
        levied_grid_draw: grid_draw - levy_reducing,
    })
}

/// A governed window as instants: Europe/Berlin midnight to midnight.
struct Window {
    governed: Governed,
    from: time::OffsetDateTime,
    to: time::OffsetDateTime,
}

impl Window {
    fn of(governed: &Governed) -> Self {
        let zone = berlin();
        let midnight = |day: Date| {
            zone.instant_at(day, time::Time::MIDNIGHT)
                .unwrap_or_else(|| day.midnight().assume_utc())
        };
        Self {
            governed: *governed,
            from: midnight(governed.first),
            to: midnight(governed.last.next_day().unwrap_or(governed.last)),
        }
    }

    fn contains(&self, quarter: QuarterHour) -> bool {
        self.from <= quarter.start() && quarter.start() < self.to
    }

    /// The grid series inside the window by quarter hour, refused unless every
    /// quarter hour is there exactly once.
    fn grid<'a>(
        &self,
        grid: &'a [GridQuarter],
    ) -> Result<BTreeMap<QuarterHour, &'a GridQuarter>, Refusal> {
        let mut inside = BTreeMap::new();
        for q in grid.iter().filter(|q| self.contains(q.quarter)) {
            if inside.insert(q.quarter, q).is_some() {
                return Err(Refusal::GridDuplicate(q.quarter));
            }
        }
        let expected =
            usize::try_from((self.to - self.from).whole_seconds() / QuarterHour::SECONDS)
                .unwrap_or(0);
        if inside.len() != expected {
            return Err(Refusal::GridIncomplete {
                expected,
                received: inside.len(),
                first: self.governed.first,
                last: self.governed.last,
            });
        }
        Ok(inside)
    }
}

/// The zone the Festlegung's calendar months are in.
fn berlin() -> TimeZone {
    // The database is compiled in (`tzdb-bundle-always`), so the name always
    // resolves.
    TimeZone::new("Europe/Berlin").unwrap_or_else(|_| TimeZone::utc())
}

fn first_of_next_month(day: Date) -> Date {
    let (year, month) = match day.month() {
        CalendarMonth::December => (day.year() + 1, CalendarMonth::January),
        m => (day.year(), m.next()),
    };
    Date::from_calendar_date(year, month, 1).unwrap_or(day)
}
