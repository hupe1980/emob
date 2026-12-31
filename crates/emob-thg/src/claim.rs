//! The `[38k §6]` notification: metered energy from public charge points.

use std::collections::BTreeMap;

use emob_core::crossing::{Crossing, Note};
use emob_core::station::{ChargePointProfile, FurtherIdentifiers};
use emob_core::{Energy, EvseId, PartyId};
use rust_decimal::Decimal;
use time::{Date, Month};

use crate::announced::{EmissionValues, RenewableSource};
use crate::error::{PointGap, ThgError};
use crate::factors::{BATTERY_ELECTRIC, FIRST_COUNTED_YEAR, MJ_PER_KWH, counting_factor};
use crate::withdrawn::Withdrawn;

/// The two routes and their deadlines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Route {
    /// `[38k §6]`: metered energy from public charge points.
    Points,
    /// `[38k §7]`: a published estimate per battery-electric vehicle.
    Vehicles,
}

impl Route {
    /// The last day to notify `year` `[38k §8(1) S. 1]`: 28 February of the
    /// following year for points, 15 November of the year itself for
    /// vehicles. There is no late notification.
    ///
    /// # Panics
    ///
    /// For a year [`Date`] cannot hold.
    #[must_use]
    pub fn deadline(self, year: i32) -> Date {
        match self {
            Self::Points => Date::from_calendar_date(year + 1, Month::February, 28),
            Self::Vehicles => Date::from_calendar_date(year, Month::November, 15),
        }
        .expect("a calendar day")
    }

    /// Whether a notification of `year` on `on` is in time, the deadline's own
    /// day included.
    #[must_use]
    pub fn in_time(self, year: i32, on: Date) -> bool {
        on <= self.deadline(year)
    }
}

/// What `[38k §5(5)]` asks before electricity from a plant counts at the
/// plant's own value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct DirectEvidence {
    /// The plant is behind the same grid connection point.
    pub same_connection_point: bool,
    /// The metering point operator's quarter-hourly values show simultaneous
    /// generation and consumption.
    pub quarter_hourly: bool,
    /// The declaration on the duty of care is signed.
    pub duty_of_care: bool,
}

impl DirectEvidence {
    /// Whether all of it is held.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        self.same_connection_point && self.quarter_hourly && self.duty_of_care
    }
}

/// Electricity a point took directly from a renewable plant in one year.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DirectSupply {
    /// The plant's source.
    pub source: RenewableSource,
    /// How much of the point's energy came from it.
    pub energy: Energy,
    /// The number written on the file of evidence (column Q).
    pub proof: String,
    /// What is held.
    pub evidence: DirectEvidence,
}

impl DirectSupply {
    /// Whether it counts at the plant's own value: energy, a number and every
    /// proof `[38k §5(5)]`.
    #[must_use]
    pub fn is_proved(&self) -> bool {
        !self.energy.is_zero() && self.evidence.is_complete() && !self.proof.trim().is_empty()
    }
}

/// Where a point stands, in the form's columns.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Address {
    /// Street.
    pub street: String,
    /// House number.
    pub house_number: String,
    /// Postal code.
    pub postal_code: String,
    /// City.
    pub city: String,
}

impl Address {
    fn is_complete(&self) -> bool {
        [
            &self.street,
            &self.house_number,
            &self.postal_code,
            &self.city,
        ]
        .iter()
        .all(|part| !part.trim().is_empty())
    }
}

/// Who operates the points, and who notifies for them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Operator {
    /// The party its EVSE-IDs name.
    pub party: PartyId,
    /// Its name as notified to the Bundesnetzagentur (column B).
    pub name: String,
    /// When it designated a third party in text form `[38k §5(2)]` (column R);
    /// `None` when it notifies itself.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date::option"))]
    pub designated_on: Option<Date>,
}

/// A point as the notification needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    /// Its profile: accessibility, register notice and quota posture.
    pub profile: ChargePointProfile,
    /// The register's id for it (column C).
    pub register_id: Option<String>,
    /// Where it stands.
    pub address: Address,
    /// What it took directly from a renewable plant.
    pub direct: Option<DirectSupply>,
}

impl Point {
    /// Every condition the point misses, none when it counts.
    ///
    /// The parts of [`emob_core::obligation::ObligationId::ThgEligibility`],
    /// then the form's mandatory columns `[38k §8(5)]`, then the energy stated
    /// from a plant.
    #[must_use]
    pub fn gaps(
        &self,
        operator: &Operator,
        values: Option<&EmissionValues>,
        withdrawn: &Withdrawn,
    ) -> Vec<PointGap> {
        let profile = &self.profile;
        let evse = &profile.evse_id;
        // Nothing else is worth fixing on a point the paragraph never reaches.
        if evse.country_code() != "DE" {
            return vec![PointGap::OutsideGermany];
        }
        if evse.operator_id() != operator.party.party_id()
            || evse.country_code() != operator.party.country_code()
        {
            return vec![PointGap::OtherOperator];
        }
        if !profile.is_public() {
            return vec![PointGap::NotPublic];
        }
        let quota = &profile.quota;
        let mut gaps: Vec<PointGap> = [
            (
                profile.registration.commissioning_notified_on.is_none(),
                PointGap::NotNotified,
            ),
            (!quota.publication.is_public(), PointGap::NotPublished),
            (
                !quota.conformity_declared,
                PointGap::NoConformityDeclaration,
            ),
            (!quota.operator_code_assigned, PointGap::NoOperatorCode),
            (
                quota.further_identifiers == FurtherIdentifiers::Missing,
                PointGap::NoFurtherIdentifier,
            ),
        ]
        .into_iter()
        .filter_map(|(missing, gap)| missing.then_some(gap))
        .collect();
        if self
            .register_id
            .as_ref()
            .is_none_or(|id| id.trim().is_empty())
        {
            gaps.push(PointGap::NoRegisterId);
        }
        if !self.address.is_complete() {
            gaps.push(PointGap::NoAddress);
        }
        if self
            .direct
            .as_ref()
            .is_some_and(|direct| direct.energy.kwh() > withdrawn.signed.kwh())
        {
            gaps.push(PointGap::DirectExceedsMeasured);
        }
        // Filing is final, so a proved supply waits for its value rather than
        // counting at the grid's.
        if self
            .direct
            .as_ref()
            .filter(|direct| direct.is_proved())
            .zip(values)
            .is_some_and(|(direct, values)| values.of(direct.source).is_none())
        {
            gaps.push(PointGap::NoSourceValue);
        }
        gaps
    }
}

/// One point's line `[38k §6(1) S. 2]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PointRecord {
    /// The full EVSE-ID (Nr. 1 and 2) `[BAnz AT 30.06.2026 B9]`.
    pub evse_id: EvseId,
    /// The register's id.
    pub register_id: String,
    /// The rated power, in kW.
    pub rated_power_kw: Decimal,
    /// Where it stands (Nr. 3).
    pub address: Address,
    /// The signed energy of the year (Nr. 4), whatever its source.
    pub energy: Energy,
    /// The share that came directly from a renewable plant, with its evidence.
    pub direct: Option<DirectSupply>,
    /// The first day energy was withdrawn (Nr. 5).
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub from: Date,
    /// The last day energy was withdrawn (Nr. 5).
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub to: Date,
    /// The records the energy came from.
    pub sessions: u32,
}

impl PointRecord {
    /// The energy from the grid, in `MWh`.
    #[must_use]
    pub fn grid_mwh(&self) -> Decimal {
        mwh(self.energy.kwh()) - self.direct_mwh()
    }

    /// The energy directly from a plant, in `MWh`.
    #[must_use]
    pub fn direct_mwh(&self) -> Decimal {
        self.direct
            .as_ref()
            .map_or(Decimal::ZERO, |direct| mwh(direct.energy.kwh()))
    }
}

/// Exact: a decimal point moves.
pub(crate) fn mwh(kwh: Decimal) -> Decimal {
    (kwh / Decimal::ONE_THOUSAND).normalize()
}

/// `[38k §5(3) S. 2]`: counted `MWh` × 3 600 MJ × kg `CO₂e` per GJ × 0.4, in kg.
/// One GJ is 1 000 MJ, so `MWh` × 3.6 is GJ.
pub(crate) fn emissions_kg(counted_mwh: Decimal, kg_per_gj: Decimal) -> Decimal {
    (counted_mwh * MJ_PER_KWH * kg_per_gj * BATTERY_ELECTRIC).normalize()
}

/// A `[38k §6]` notification.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Claim {
    /// The obligation year.
    pub year: i32,
    /// Whose points they are, and who notifies.
    pub operator: Operator,
    /// One line per point, by identifier.
    pub records: Vec<PointRecord>,
    /// The announced values it is calculated with.
    pub values: EmissionValues,
}

impl Claim {
    /// The last day to file it.
    #[must_use]
    pub fn deadline(&self) -> Date {
        Route::Points.deadline(self.year)
    }

    /// The energy withdrawn, in `MWh`: what the form states.
    #[must_use]
    pub fn megawatt_hours(&self) -> Decimal {
        self.records.iter().map(|r| mwh(r.energy.kwh())).sum()
    }

    /// The energy as it counts, in `MWh`: the authority multiplies, not the
    /// form.
    #[must_use]
    pub fn counted_megawatt_hours(&self) -> Decimal {
        self.megawatt_hours() * self.factor()
    }

    /// The emissions the certificate will state `[38k §8(2)]`, in kg `CO₂e`.
    ///
    /// Not a price: what the quota is worth depends on a fuel supplier's whole
    /// balance (§ 37a `BImSchG`).
    #[must_use]
    pub fn emissions_kg_co2e(&self) -> Decimal {
        self.records
            .iter()
            .map(|record| {
                let grid = emissions_kg(record.grid_mwh() * self.factor(), self.values.grid);
                let direct = record.direct.as_ref().map_or(Decimal::ZERO, |direct| {
                    emissions_kg(
                        record.direct_mwh() * self.factor(),
                        self.values.of(direct.source).unwrap_or(self.values.grid),
                    )
                });
                grid + direct
            })
            .sum()
    }

    /// Zero for a year without one, which no builder admits.
    fn factor(&self) -> Decimal {
        counting_factor(self.year).unwrap_or_default()
    }
}

/// Builds a [`Claim`] point by point.
#[derive(Debug, Clone)]
pub struct ClaimBuilder {
    year: i32,
    operator: Operator,
    values: EmissionValues,
    records: BTreeMap<String, PointRecord>,
    notes: Vec<Note>,
}

impl ClaimBuilder {
    /// A notification for the year `values` were announced for.
    ///
    /// # Errors
    ///
    /// [`ThgError::YearNotCounted`] and [`ThgError::Implausible`].
    pub fn new(operator: Operator, values: EmissionValues) -> Result<Self, ThgError> {
        if counting_factor(values.year).is_none() {
            return Err(ThgError::YearNotCounted {
                year: values.year,
                first: FIRST_COUNTED_YEAR,
            });
        }
        values.check()?;
        Ok(Self {
            year: values.year,
            operator,
            values,
            records: BTreeMap::new(),
            notes: Vec::new(),
        })
    }

    /// Add a point and what it withdrew in the year. A point that counts but
    /// withdrew nothing gets no line and a note.
    ///
    /// # Errors
    ///
    /// [`ThgError::PointRefused`] with every gap, and [`ThgError::PointTwice`].
    pub fn point(&mut self, point: &Point, withdrawn: &Withdrawn) -> Result<(), ThgError> {
        let evse_id = point.profile.evse_id.clone();
        let id = evse_id.canonical().to_string();
        let gaps = point.gaps(&self.operator, Some(&self.values), withdrawn);
        if !gaps.is_empty() {
            return Err(ThgError::PointRefused { evse_id: id, gaps });
        }
        if self.records.contains_key(&id) {
            return Err(ThgError::PointTwice { evse_id: id });
        }
        let mut note =
            |reason: String| self.notes.push(Note::new(format!("/records/{id}"), reason));
        if withdrawn.unsigned_sessions > 0 {
            note(format!(
                "{} in {} records has no verified signature and does not count `[38k §6(3) Nr. 2]`",
                withdrawn.unsigned, withdrawn.unsigned_sessions
            ));
        }
        if !withdrawn.fed_back.is_zero() {
            note(format!(
                "{} was fed back and does not count `[38k §5(1)]`",
                withdrawn.fed_back
            ));
        }
        let Some((from, to)) = withdrawn.days() else {
            note("no signed energy in this year, so no line".to_owned());
            return Ok(());
        };
        let direct = point
            .direct
            .clone()
            .filter(|direct| !direct.energy.is_zero())
            .filter(|direct| {
                let proved = direct.is_proved();
                if !proved {
                    note(format!(
                        "{} from {} lacks its evidence and counts at the grid value `[38k §5(5) S. 6]`",
                        direct.energy,
                        direct.source.form_word()
                    ));
                }
                proved
            });
        self.records.insert(
            id,
            PointRecord {
                evse_id,
                register_id: point.register_id.clone().unwrap_or_default(),
                rated_power_kw: point.profile.rated_power_kw,
                address: point.address.clone(),
                energy: withdrawn.signed,
                direct,
                from,
                to,
                sessions: withdrawn.sessions,
            },
        );
        Ok(())
    }

    /// The notification, with a note for everything that did not reach it.
    ///
    /// # Errors
    ///
    /// [`ThgError::NothingToReport`].
    pub fn build(self) -> Result<Crossing<Claim>, ThgError> {
        if self.records.is_empty() {
            return Err(ThgError::NothingToReport);
        }
        let mut crossing = Crossing::lossless(Claim {
            year: self.year,
            operator: self.operator,
            records: self.records.into_values().collect(),
            values: self.values,
        });
        crossing.absorb_notes("", self.notes);
        Ok(crossing)
    }
}
