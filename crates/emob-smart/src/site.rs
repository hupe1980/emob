//! A site, its devices, and its power shared out under the grid operator's ceiling.
//!
//! `[BK6-22-300 Ziff. 4.6]`:
//!
//! > Der Betreiber hat technisch sicherzustellen, dass im Fall konkurrierender
//! > Anforderungen mit anderweitigen Steuerungsmaßnahmen, insbesondere
//! > **marktlicher Laststeuerung**, der Reduzierung nach dieser Festlegung stets
//! > insoweit Vorrang eingeräumt wird, als die Anforderung des Netzbetreibers
//! > über die konkurrierende Anforderung hinausgeht oder dieser widerspricht.
//!
//! So [`allocate`] is the only function that returns an [`Allocation`], it takes the
//! [`GridLimit`], and a tariff, a departure schedule or a driver's wish is a [`Demand`],
//! an input.
//!
//! # A point is at zero or at its floor, never between
//!
//! `DIN EN 61851-1` cannot signal less than 6 A over the pilot, so a three-phase point
//! told to draw 1 kW stops. A proportional share could give every point a figure below
//! its floor. Instead the allocation seats points in the order the caller hands them,
//! each at its own floor first, and shares what is left over the seated ones; a point
//! that does not fit is held at zero, with a note. The order is the operator's choice
//! `[BK6-22-300 Ziff. 4.5.2]`: *"Der Betreiber ist berechtigt, den insgesamt gewährten
//! Sollwert … nach eigener Maßgabe einzusetzen."*

use emob_core::{APPORTIONED_SCALE, EvseId};
use rust_decimal::{Decimal, RoundingStrategy};

use crate::steuve::{Control, Minimum, SteuVe, minimum_for};

/// What a grid operator has told a site to draw, and when `[BK6-22-300 Ziff. 4.1]`. The
/// instant lets an operator answer later which setpoint was in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Curtailment {
    /// The maximum netzwirksamer Leistungsbezug, in kW.
    pub setpoint_kw: Decimal,
    /// When the grid operator issued it.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub at: time::OffsetDateTime,
}

/// A site: what it is connected at, and the devices § 14a reaches.
///
/// Points that are not steuerbare Verbrauchseinrichtungen cannot be in it, because
/// [`SteuVe::of`] refuses them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Site {
    /// What the whole site is connected at, in kW. A physical bound, and the
    /// one that holds when no grid operator has said anything.
    pub connection_kw: Decimal,
    /// The controllable devices behind it, in the order the operator wants them
    /// served.
    pub devices: Vec<SteuVe>,
}

impl Site {
    /// The Mindestleistung this site is owed `[BK6-22-300 Ziff. 4.5]`.
    #[must_use]
    pub fn minimum(&self) -> Minimum {
        minimum_for(&self.devices)
    }
}

/// The fallback that applies while the grid operator's controller is silent `[LPC-021]`.
/// The Energy Guard writes the value; the site does not choose it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Failsafe {
    /// `failsafeConsumptionActivePowerLimit` `[LPC-021]`, in kW.
    pub limit_kw: Decimal,
    /// When the Energy Guard was last heard from.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub silent_since: time::OffsetDateTime,
}

/// The ceiling in force, and which of the five states of `[LPC §2.3.2]` it came from.
///
/// Three states allow full power and stay apart, because an operator has to act on one of
/// them: the grid operator allows it, the grid operator has been silent for hours
/// `[LPC-922]`, or no Energy Guard is commissioned.
///
/// The timers are not here. The `eebus` crate counts the 120 seconds without a heartbeat
/// `[LPC-912]` and the two to 24 hours in failsafe `[LPC-022]`; what arrives here is the
/// state it reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GridLimit {
    /// No Energy Guard is commissioned for this site. Not a fault: its own connection is
    /// the only bound.
    Uncontrolled,

    /// A commissioned controller awaiting its first heartbeat and limit.
    Initializing {
        /// Configured initialization power in kW (LPC-901).
        limit_kw: Decimal,
    },

    /// `limited`: a setpoint from the grid operator is in force.
    Curtailed(Curtailment),

    /// `unlimited/controlled`: the Energy Guard is speaking and is allowing
    /// full power `[LPC-905]`.
    InContact {
        /// When it was last heard from.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        heard_at: time::OffsetDateTime,
    },

    /// `failsafe state`: the Energy Guard is not speaking, and the
    /// failsafe value applies `[LPC-901/1]`, `[LPC-912]`.
    UnderFailsafe(Failsafe),

    /// `unlimited/autonomous`: the Energy Guard has been absent longer than the Failsafe
    /// Duration Minimum, two to 24 hours `[LPC-022]`, and the site runs on its own
    /// `[LPC-922]`.
    Autonomous {
        /// When the Energy Guard was last heard from.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        silent_since: time::OffsetDateTime,
    },
}

impl GridLimit {
    /// A setpoint from the grid operator.
    #[must_use]
    pub const fn curtailed(setpoint_kw: Decimal, at: time::OffsetDateTime) -> Self {
        Self::Curtailed(Curtailment { setpoint_kw, at })
    }

    /// The failsafe value, because the Energy Guard has gone quiet.
    #[must_use]
    pub const fn failsafe(limit_kw: Decimal, silent_since: time::OffsetDateTime) -> Self {
        Self::UnderFailsafe(Failsafe {
            limit_kw,
            silent_since,
        })
    }

    /// The ceiling this state sets, in kW. [`None`] in the three unlimited states, where
    /// only the site's own connection bounds it.
    #[must_use]
    pub const fn stated_kw(&self) -> Option<Decimal> {
        match self {
            Self::Uncontrolled | Self::InContact { .. } | Self::Autonomous { .. } => None,
            Self::Initializing { limit_kw } => Some(*limit_kw),
            Self::Curtailed(curtailment) => Some(curtailment.setpoint_kw),
            Self::UnderFailsafe(failsafe) => Some(failsafe.limit_kw),
        }
    }

    /// The state's name as `[LPC §2.3.2]` spells it. `Uncontrolled` has none, because LPC
    /// has no state for a site without an Energy Guard.
    #[must_use]
    pub const fn lpc_state(&self) -> Option<&'static str> {
        match self {
            Self::Uncontrolled => None,
            Self::Initializing { .. } => Some("init"),
            Self::Curtailed(_) => Some("limited"),
            Self::InContact { .. } => Some("unlimited/controlled"),
            Self::UnderFailsafe(_) => Some("failsafe state"),
            Self::Autonomous { .. } => Some("unlimited/autonomous"),
        }
    }
}

/// What a market plan, a departure schedule or a driver wants. An input: the grid
/// operator's limit takes precedence `[BK6-22-300 Ziff. 4.6]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Demand {
    /// Which point.
    pub evse_id: EvseId,
    /// What it is asking for, in kW.
    pub wanted_kw: Decimal,
}

/// Something the allocation had to say about itself.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum SmartNote {
    /// The grid operator asked for less than the site is owed, and the site holds at the
    /// minimum: *"hat der Betreiber … weiterhin einen Anspruch auf einen mindestens zu
    /// gewährenden netzwirksamen Leistungsbezug"* `[BK6-22-300 Ziff. 4.5]`.
    SetpointBelowMinimum {
        /// What the grid operator asked for.
        setpoint_kw: Decimal,
        /// What the site is owed.
        minimum_kw: Decimal,
    },

    /// A demand named a point this site does not control.
    ///
    /// The energy-management system and the site controller disagree about what is behind
    /// the connection. The point may draw power that [`Allocation::within_ceiling`]
    /// cannot see, so check the site's configuration.
    NotOnThisSite {
        /// Which point was asked for.
        evse_id: String,
    },

    /// A point could not be seated and is held at zero: its floor does not fit, and
    /// `DIN EN 61851-1` cannot signal less than 6 A. The site is full; the point is not
    /// broken.
    HeldAtZero {
        /// Which point.
        evse_id: String,
        /// The lowest power it could have carried out.
        floor_kw: Decimal,
    },

    /// A point was given less than it asked for.
    Curtailed {
        /// Which point.
        evse_id: String,
        /// What it asked for.
        wanted_kw: Decimal,
        /// What it got.
        allocated_kw: Decimal,
    },

    /// The grid operator's controller is silent, and the site is held at the failsafe
    /// value `[LPC-021]`. The control box needs attention.
    UnderFailsafe {
        /// What the failsafe allows, in kW.
        limit_kw: Decimal,
        /// When the Energy Guard was last heard from.
        silent_since: time::OffsetDateTime,
    },

    /// The controller has been absent past the Failsafe Duration Minimum `[LPC-022]`, and
    /// the site runs unlimited on its own `[LPC-922]`.
    ///
    /// Correct behaviour, but the grid operator cannot curtail this site.
    RunningAutonomously {
        /// When the Energy Guard was last heard from.
        silent_since: time::OffsetDateTime,
    },

    /// Power is set aside for a point the site cannot steer at this moment: its
    /// station is offline, refused the limit or did not answer.
    ///
    /// It may be drawing up to `reserved_kw`, so the others share what is left.
    OutOfReach {
        /// Which point.
        evse_id: String,
        /// The most it may be drawing, in kW.
        reserved_kw: Decimal,
    },

    /// The site draws less than the grid operator allowed, because its own devices cannot
    /// use the rest.
    Headroom {
        /// How much of the ceiling went unused, in kW.
        kw: Decimal,
    },
}

impl core::fmt::Display for SmartNote {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::SetpointBelowMinimum {
                setpoint_kw,
                minimum_kw,
            } => write!(
                f,
                "the grid operator asked for {setpoint_kw} kW and this site is owed {minimum_kw} kW [BK6-22-300 Ziff. 4.5]: it is held at the minimum, because obeying a setpoint below the Anspruch is giving up a claim nobody would ever find out had been given up"
            ),
            Self::NotOnThisSite { evse_id } => write!(
                f,
                "{evse_id} was asked for and is not a steuerbare Verbrauchseinrichtung of this site: the energy-management system and the site controller disagree about what is behind the connection, and a point this allocation cannot see is one the [BK6-22-300 Ziff. 4.6] ceiling is not being judged against"
            ),
            Self::HeldAtZero { evse_id, floor_kw } => write!(
                f,
                "{evse_id} is held at zero: the budget left cannot carry its {floor_kw} kW floor, and DIN EN 61851-1 has no duty cycle below 6 A that means charge slowly [BK6-22-300 Ziff. 4.6]"
            ),
            Self::Curtailed {
                evse_id,
                wanted_kw,
                allocated_kw,
            } => write!(
                f,
                "{evse_id} asked for {wanted_kw} kW and was given {allocated_kw} kW"
            ),
            Self::UnderFailsafe {
                limit_kw,
                silent_since,
            } => write!(
                f,
                "control was lost after the heartbeat at {silent_since}. The site is holding its configured failsafe limit of {limit_kw} kW [LPC-021]"
            ),
            Self::RunningAutonomously { silent_since } => write!(
                f,
                "control was lost after the heartbeat at {silent_since}. The failsafe residence has elapsed and the site is using its own connection capacity [LPC-922]"
            ),
            Self::OutOfReach {
                evse_id,
                reserved_kw,
            } => write!(
                f,
                "{evse_id} cannot be steered now and may draw up to {reserved_kw} kW, which the other points give up"
            ),
            Self::Headroom { kw } => write!(
                f,
                "{kw} kW of the ceiling went unused: this site is not being held down by it"
            ),
        }
    }
}

/// What every point may draw, under the ceiling. No constructor and no public fields:
/// only [`allocate`] makes one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Allocation {
    seats: Vec<(EvseId, Decimal)>,
    ceiling_kw: Decimal,
    reserved_kw: Decimal,
    notes: Vec<SmartNote>,
}

impl Allocation {
    /// The ceiling that was in force.
    #[must_use]
    pub const fn ceiling_kw(&self) -> Decimal {
        self.ceiling_kw
    }

    /// What one point may draw, in kW. Zero for a point that could not be
    /// seated.
    #[must_use]
    pub fn for_point(&self, evse_id: &EvseId) -> Decimal {
        self.seats
            .iter()
            .find(|(id, _)| id == evse_id)
            .map_or(Decimal::ZERO, |(_, kw)| *kw)
    }

    /// Every seated point and its share, in the order they were seated.
    #[must_use]
    pub fn seats(&self) -> &[(EvseId, Decimal)] {
        &self.seats
    }

    /// What the seated points may draw together, in kW.
    #[must_use]
    pub fn total_kw(&self) -> Decimal {
        self.seats.iter().map(|(_, kw)| *kw).sum()
    }

    /// What is set aside for points out of reach, in kW ([`allocate_around`]).
    #[must_use]
    pub const fn reserved_kw(&self) -> Decimal {
        self.reserved_kw
    }

    /// How much of the ceiling is unused.
    #[must_use]
    pub fn headroom_kw(&self) -> Decimal {
        (self.ceiling_kw - self.total_kw() - self.reserved_kw).max(Decimal::ZERO)
    }

    /// Whether the allocation is inside its ceiling.
    ///
    /// The seated points always are. `false` means that points out of reach may draw more
    /// than the ceiling between them. Every other point is then at zero, and the station
    /// has to be visited.
    #[must_use]
    pub fn within_ceiling(&self) -> bool {
        self.total_kw() + self.reserved_kw <= self.ceiling_kw
    }

    /// Everything the allocation had to say.
    #[must_use]
    pub fn notes(&self) -> &[SmartNote] {
        &self.notes
    }

    /// One line per note, for an operator queue.
    pub fn reasons(&self) -> impl Iterator<Item = String> + '_ {
        self.notes.iter().map(ToString::to_string)
    }
}

/// The ceiling in force, and every note its state owes a reader: from `[LPC §2.3.2]`'s
/// state, `[BK6-22-300 Ziff. 4.5]`'s minimum and the site's own connection, in that
/// order.
fn ceiling_for(
    site: &Site,
    limit: &GridLimit,
    notes: &mut Vec<SmartNote>,
    minimum: Minimum,
) -> Decimal {
    // Two of the three unlimited states mean that the grid operator is silent, so they
    // put a note on the allocation.
    match limit {
        GridLimit::UnderFailsafe(failsafe) => notes.push(SmartNote::UnderFailsafe {
            limit_kw: failsafe.limit_kw,
            silent_since: failsafe.silent_since,
        }),
        GridLimit::Autonomous { silent_since } => notes.push(SmartNote::RunningAutonomously {
            silent_since: *silent_since,
        }),
        GridLimit::Initializing { .. }
        | GridLimit::Uncontrolled
        | GridLimit::Curtailed(_)
        | GridLimit::InContact { .. } => {}
    }
    // The minimum of `[BK6-22-300 Ziff. 4.5]` holds against a failsafe value as it does
    // against a setpoint.
    let allowed = limit.stated_kw().map_or(site.connection_kw, |stated_kw| {
        if stated_kw < minimum.kw && !site.devices.is_empty() {
            notes.push(SmartNote::SetpointBelowMinimum {
                setpoint_kw: stated_kw,
                minimum_kw: minimum.kw,
            });
            minimum.kw
        } else {
            stated_kw
        }
    });
    // …and never above what the site is physically connected at, which no
    // instruction can raise either.
    allowed.min(site.connection_kw)
}

/// Share a site's power out.
///
/// The ceiling is the smaller of the site's connection and the grid operator's figure,
/// which is first raised to the Mindestleistung where it is lower
/// `[BK6-22-300 Ziff. 4.5]`. The demand is then seated under it `[BK6-22-300 Ziff. 4.6]`.
///
/// ```
/// # use emob_smart::{Control, Demand, GridLimit, Site, SteuVe, allocate};
/// # use emob_core::station::{Accessibility, ChargePointProfile};
/// # use rust_decimal::Decimal;
/// # use time::macros::datetime;
/// # let mut depot = ChargePointProfile::bare("DE*ABC*E00001".parse()?, datetime!(2026-01-01 0:00 UTC).date());
/// # depot.accessibility = Accessibility::Private;
/// let box_one = SteuVe::of(&depot, Control::Ems)?;
/// let site = Site { connection_kw: Decimal::from(22), devices: vec![box_one.clone()] };
///
/// // A market plan wants everything the box can take.
/// let plan = [Demand { evse_id: box_one.evse_id().clone(), wanted_kw: Decimal::from(11) }];
///
/// // …and the grid operator has said 5 kW.
/// let limit = GridLimit::curtailed(Decimal::from(5), datetime!(2026-06-01 18:00 +2));
/// let allocation = allocate(&site, &plan, &limit);
///
/// assert!(allocation.total_kw() <= allocation.ceiling_kw());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn allocate(site: &Site, demand: &[Demand], limit: &GridLimit) -> Allocation {
    allocate_around(site, demand, limit, &[])
}

/// [`allocate`], with power set aside for points the site cannot steer now.
///
/// `out_of_reach` names each such point and the most it may be drawing. That comes off
/// the ceiling first, and the point itself is not seated.
#[must_use]
pub fn allocate_around(
    site: &Site,
    demand: &[Demand],
    limit: &GridLimit,
    out_of_reach: &[(EvseId, Decimal)],
) -> Allocation {
    let mut notes = Vec::new();
    let minimum = site.minimum();

    // The grid operator's figure, raised to what the site is owed
    // `[BK6-22-300 Ziff. 4.5]`.
    let ceiling_kw = ceiling_for(site, limit, &mut notes, minimum);

    // Seat each point at its own floor, in the caller's order `[BK6-22-300 Ziff. 4.5.2]`;
    // one whose floor does not fit is held at zero.
    //
    // First note the demands for points this site does not control: the loop below skips
    // them.
    for want in demand {
        if !site
            .devices
            .iter()
            .any(|device| device.evse_id() == &want.evse_id)
        {
            notes.push(SmartNote::NotOnThisSite {
                evse_id: want.evse_id.to_string(),
            });
        }
    }

    let mut reserved_kw = Decimal::ZERO;
    for (evse_id, kw) in out_of_reach {
        if *kw > Decimal::ZERO {
            reserved_kw += *kw;
            notes.push(SmartNote::OutOfReach {
                evse_id: evse_id.to_string(),
                reserved_kw: *kw,
            });
        }
    }

    let mut budget = (ceiling_kw - reserved_kw).max(Decimal::ZERO);
    let mut seats: Vec<(EvseId, Decimal)> = Vec::new();
    for device in &site.devices {
        if out_of_reach.iter().any(|(id, _)| id == device.evse_id()) {
            continue;
        }
        let Some(wanted) = demand
            .iter()
            .find(|want| &want.evse_id == device.evse_id())
            .map(|want| want.wanted_kw)
        else {
            continue;
        };
        if wanted <= Decimal::ZERO {
            continue;
        }
        let floor = device.technical_floor_kw();
        if floor > budget {
            notes.push(SmartNote::HeldAtZero {
                evse_id: device.evse_id().to_string(),
                floor_kw: floor,
            });
            continue;
        }
        budget -= floor;
        seats.push((device.evse_id().clone(), floor));
    }

    fill(site, demand, &mut seats, budget);

    for (id, allocated) in &seats {
        if let Some(wanted) = demand
            .iter()
            .find(|want| &want.evse_id == id)
            .map(|want| want.wanted_kw)
            && *allocated < wanted
        {
            notes.push(SmartNote::Curtailed {
                evse_id: id.to_string(),
                wanted_kw: wanted,
                allocated_kw: *allocated,
            });
        }
    }
    let total: Decimal = seats.iter().map(|(_, kw)| *kw).sum();
    let unused = ceiling_kw - total - reserved_kw;
    if unused > Decimal::ZERO {
        notes.push(SmartNote::Headroom { kw: unused });
    }

    Allocation {
        seats,
        ceiling_kw,
        reserved_kw,
        notes,
    }
}

/// Share `budget` over the seated points, each up to what it asked for and up to
/// what it is connected at.
fn fill(site: &Site, demand: &[Demand], seats: &mut [(EvseId, Decimal)], mut budget: Decimal) {
    // Each point in turn takes at most an equal share of what is still left. Do not
    // compute the shares once: `n` rounded shares of `budget / n` can sum to more than
    // `budget`, and a point at its own limit would leave power unclaimed.
    let headroom_for = |device: &SteuVe, seated: Decimal, wanted: Decimal| {
        wanted.min(device.connection_kw()) - seated
    };
    loop {
        let hungry: Vec<usize> = (0..seats.len())
            .filter(|index| hunger(site, demand, &seats[*index], headroom_for) > Decimal::ZERO)
            .collect();
        if hungry.is_empty() || budget <= Decimal::ZERO {
            break;
        }
        let mut left = hungry.len();
        let before = budget;
        for index in hungry {
            if budget <= Decimal::ZERO {
                break;
            }
            // Rounded toward zero at a scale whose sums are exact. An unrounded repeating
            // fraction fills all of `Decimal`'s digits, and the sum could exceed the
            // ceiling by its last digit.
            let share = (budget / Decimal::from(u64::try_from(left).unwrap_or(1)))
                .round_dp_with_strategy(APPORTIONED_SCALE, RoundingStrategy::ToZero)
                .min(budget);
            let take = share.min(hunger(site, demand, &seats[index], headroom_for));
            seats[index].1 += take;
            budget -= take;
            left = left.saturating_sub(1).max(1);
        }
        // A pass that moved nothing will not move anything on the next one
        // either, and a loop that cannot make progress is one that does not
        // terminate.
        if budget >= before {
            break;
        }
    }
}

/// How much more one seated point could take — bounded by what it asked for and
/// by what it is connected at.
fn hunger(
    site: &Site,
    demand: &[Demand],
    seat: &(EvseId, Decimal),
    headroom_for: impl Fn(&SteuVe, Decimal, Decimal) -> Decimal,
) -> Decimal {
    let (Some(device), Some(wanted)) = (
        site.devices
            .iter()
            .find(|device| device.evse_id() == &seat.0),
        demand
            .iter()
            .find(|want| want.evse_id == seat.0)
            .map(|want| want.wanted_kw),
    ) else {
        return Decimal::ZERO;
    };
    headroom_for(device, seat.1, wanted)
}

/// Whether a set of devices is controlled with one setpoint for the whole group
/// `[BK6-22-300 Ziff. 4.4.b]`. A device on `4.4.a` gets its own setpoint, which the
/// energy-management system may not spend.
#[must_use]
pub fn is_one_ems_group(devices: &[SteuVe]) -> bool {
    !devices.is_empty()
        && devices
            .iter()
            .all(|device| device.control() == Control::Ems)
}
