//! Which charge points `[EnWG §14a]` binds, and the minimum power their operator is owed.
//!
//! [`SteuVe::of`] derives the classification from the profile: not publicly accessible,
//! over 4.2 kW, connected in low voltage `[BK6-22-300 Ziff. 2.4.1]`.
//!
//! # Charge points are counted one by one
//!
//! `[BK6-22-300 Ziff. 2.4.2]` lets several installations behind one connection be treated
//! as one `SteuVE`, but only heat-pump and space-cooling groups. Nine wall boxes are nine
//! steuerbare Verbrauchseinrichtungen, and `n` in the Mindestleistung formula is nine.
//!
//! # Why 4.2 kW
//!
//! `DIN EN 61851-1` cannot signal less than 6 A, so a three-phase point cannot be told to
//! draw less than `3 × 230 V × 6 A = 4.14 kW`; told less, it ends the session and cannot
//! restart it by itself.
//!
//! [`SteuVe::technical_floor_kw`] is what one point can signal: 4.14 kW, or about 1.38 kW
//! if it can drop to a single phase `[BK6-22-300 Ziff. 4.6]`.

use emob_core::EvseId;
use emob_core::station::{ChargePointProfile, NotSteuVe};
use rust_decimal::Decimal;

/// The lowest current `DIN EN 61851-1` can signal over the control pilot, in amperes. A
/// point told to draw less stops.
pub(crate) const PILOT_FLOOR_AMPS: Decimal = Decimal::from_parts(6, 0, 0, false, 0);

/// The nominal phase voltage in low voltage. Every figure in `[BK6-22-300]` was computed
/// with it: 4.14 kW is `3 × 230 × 6`.
pub(crate) const PHASE_VOLTS: Decimal = Decimal::from_parts(230, 0, 0, false, 0);

/// Watts in a kilowatt.
pub(crate) const W_PER_KW: Decimal = Decimal::from_parts(1000, 0, 0, false, 0);

/// The connection capacity a point has to be over to be controllable, and also the
/// Mindestleistung a device is owed. Defined in `emob-core`, with the conditions.
pub use emob_core::station::STEUVE_THRESHOLD_KW as THRESHOLD_KW;

/// A charge point `[EnWG §14a]` binds, and what it can physically be told.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct SteuVe {
    evse_id: EvseId,
    connection_kw: Decimal,
    phases: u8,
    switches_to_single_phase: bool,
    control: Control,
}

/// Restores the fields and checks them against each other, because [`SteuVe::of`] needs a
/// profile. Refused: a connection at or below the threshold, and a phase count of zero.
#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for SteuVe {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        #[derive(serde::Deserialize)]
        struct AsStored {
            evse_id: EvseId,
            connection_kw: Decimal,
            phases: u8,
            switches_to_single_phase: bool,
            control: Control,
        }

        let stored = AsStored::deserialize(deserializer)?;
        if stored.connection_kw <= THRESHOLD_KW {
            return Err(D::Error::custom(NotSteuVe::AtOrBelowThreshold {
                evse_id: stored.evse_id.to_string(),
                capacity_kw: stored.connection_kw,
            }));
        }
        if stored.phases == 0 || stored.phases > 3 {
            return Err(D::Error::custom(format!(
                "{} states {} phases, and a charge point has one, two or three",
                stored.evse_id, stored.phases
            )));
        }
        Ok(Self {
            evse_id: stored.evse_id,
            connection_kw: stored.connection_kw,
            phases: stored.phases,
            switches_to_single_phase: stored.switches_to_single_phase,
            control: stored.control,
        })
    }
}

impl SteuVe {
    /// Classify a point, and remember how the grid operator reaches it.
    ///
    /// The three conditions come from the profile; `control` is the operator's decision
    /// per device `[BK6-22-300 Ziff. 4.4]`.
    ///
    /// # Errors
    ///
    /// [`NotSteuVe`] with the condition that failed.
    pub fn of(point: &ChargePointProfile, control: Control) -> Result<Self, NotSteuVe> {
        point.steuve()?;
        Ok(Self {
            evse_id: point.evse_id.clone(),
            connection_kw: point.grid.capacity_kw,
            phases: 3,
            switches_to_single_phase: false,
            control,
        })
    }

    /// The same point, wired on a stated number of phases. The default is three.
    #[must_use]
    pub const fn on_phases(mut self, phases: u8) -> Self {
        self.phases = phases;
        self
    }

    /// The same point, able to drop to a single phase mid-session, which lowers its floor
    /// from 4.14 kW to about 1.38 kW. State it only for hardware that can.
    #[must_use]
    pub const fn switching_to_single_phase(mut self) -> Self {
        self.switches_to_single_phase = true;
        self
    }

    /// Which point.
    #[must_use]
    pub const fn evse_id(&self) -> &EvseId {
        &self.evse_id
    }

    /// What it is connected at — the Netzanschlussleistung.
    #[must_use]
    pub const fn connection_kw(&self) -> Decimal {
        self.connection_kw
    }

    /// How the grid operator reaches it `[BK6-22-300 Ziff. 4.4]`.
    #[must_use]
    pub const fn control(&self) -> Control {
        self.control
    }

    /// The lowest power this point can be told to draw and still charge, in kW:
    /// `phases × 230 V × 6 A`, or the single-phase figure for a point that can drop to
    /// one phase. Below it the session stops, so the allocation holds the point at zero
    /// `[BK6-22-300 Ziff. 4.6]`.
    #[must_use]
    pub fn technical_floor_kw(&self) -> Decimal {
        let phases = if self.switches_to_single_phase {
            Decimal::ONE
        } else {
            Decimal::from(self.phases)
        };
        phases * PHASE_VOLTS * PILOT_FLOOR_AMPS / W_PER_KW
    }
}

/// How the grid operator's setpoint reaches a device `[BK6-22-300 Ziff. 4.4]`.
///
/// Decided per device: *"Für jede steuerbare Verbrauchseinrichtung hinter einem
/// Netzanschluss hat der Betreiber … die Entscheidung zu treffen"*. It changes the
/// minimum: `n` in `[BK6-22-300 Ziff. 4.5.2]` counts only the devices on the
/// energy-management system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Control {
    /// `4.4.a` — a setpoint bound to this one device.
    Direct,
    /// `4.4.b` — one setpoint for everything on the energy-management system,
    /// which the operator then spends as it sees fit.
    Ems,
}

/// The Gleichzeitigkeitsfaktor `[BK6-22-300 Ziff. 4.5.2]` tabulates.
///
/// | n | 2 | 3 | 4 | 5 | 6 | 7 | 8 | ≥ 9 |
/// |---|---|---|---|---|---|---|---|---|
/// | GZF | 0.8 | 0.75 | 0.7 | 0.65 | 0.6 | 0.55 | 0.5 | 0.45 |
///
/// `None` below two, where the formula does not use it.
///
/// Ziffer 4.5.2 holds *"bis zum Inkrafttreten einer anderweitigen Empfehlung"*. VDE FNN's
/// recommendation of January 2025 keeps the figures.
#[must_use]
pub fn simultaneity_factor(devices: usize) -> Option<Decimal> {
    let tenths = |value: u32| Decimal::from_parts(value, 0, 0, false, 2);
    match devices {
        0 | 1 => None,
        2 => Some(tenths(80)),
        3 => Some(tenths(75)),
        4 => Some(tenths(70)),
        5 => Some(tenths(65)),
        6 => Some(tenths(60)),
        7 => Some(tenths(55)),
        8 => Some(tenths(50)),
        _ => Some(tenths(45)),
    }
}

/// The minimum a site is owed, and the rule that produced it, so that the figure can be
/// checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Minimum {
    /// The Mindestleistung, in kW.
    pub kw: Decimal,
    /// Which sentence of `[BK6-22-300 Ziff. 4.5]` produced it.
    pub rule: MinimumRule,
}

/// Which limb of `[BK6-22-300 Ziff. 4.5]` a minimum came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum MinimumRule {
    /// `4.5.1` — one directly controlled device, owed 4.2 kW on its own.
    ///
    /// The factor 0.4 for a device over 11 kW is for heat pumps and space cooling
    /// (`2.4.1.b`, `2.4.1.c`), so a 22 kW box is owed 4.2 kW, not 8.8.
    PerDevice,
    /// `4.5.2` — one figure for everything on the energy-management system.
    EmsGroup {
        /// How many devices are on it — `n` in the formula, counting only the
        /// ones controlled that way.
        devices: usize,
        /// The Gleichzeitigkeitsfaktor that applied, or `None` for a group of
        /// one where the term is zero.
        factor: Option<Decimal>,
    },
    /// Nothing at this site is controllable, so nothing is owed and nothing may
    /// be curtailed under this Festlegung either.
    NotControllable,
}

/// The Mindestleistung a set of devices is owed `[BK6-22-300 Ziff. 4.5]`.
///
/// A directly controlled device is owed 4.2 kW on its own; the devices on the
/// energy-management system share one figure. A site with both is owed the sum. `n`
/// counts only the devices on the system: two direct boxes and six on the system are owed
/// `8.4 + 16.8 = 25.2` kW, not the 18.9 kW of one group of eight.
#[must_use]
pub fn minimum_for(devices: &[SteuVe]) -> Minimum {
    let direct = devices
        .iter()
        .filter(|device| device.control == Control::Direct)
        .count();
    let on_ems = devices
        .iter()
        .filter(|device| device.control == Control::Ems)
        .count();

    if direct == 0 && on_ems == 0 {
        return Minimum {
            kw: Decimal::ZERO,
            rule: MinimumRule::NotControllable,
        };
    }

    // 4.5.1 — each directly controlled device, on its own.
    let per_device = Decimal::from(u64::try_from(direct).unwrap_or(u64::MAX)) * THRESHOLD_KW;

    // 4.5.2 — `Pmin = 4.2 kW + (n − 1) × GZF × 4.2 kW`. The limb for a heat pump or a
    // cooling installation over 11 kW in the same group is not modelled, so the figure is
    // too low for such a site.
    let factor = simultaneity_factor(on_ems);
    let ems = if on_ems == 0 {
        Decimal::ZERO
    } else {
        let others = Decimal::from(u64::try_from(on_ems - 1).unwrap_or(u64::MAX));
        THRESHOLD_KW + others * factor.unwrap_or(Decimal::ZERO) * THRESHOLD_KW
    };

    Minimum {
        kw: per_device + ems,
        rule: if on_ems == 0 {
            MinimumRule::PerDevice
        } else {
            MinimumRule::EmsGroup {
                devices: on_ems,
                factor,
            }
        },
    }
}
