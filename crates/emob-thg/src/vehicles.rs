//! The `[38k §7]` notification: a published estimate per vehicle.
//!
//! For electricity charged away from public points. The filer is the person the vehicle
//! is registered to, such as a depot operator filing its own buses.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use time::{Date, Duration};

use crate::announced::{EmissionValues, Estimates};
use crate::claim::{Route, emissions_kg, mwh};
use crate::error::{ThgError, VehicleGap};
use crate::factors::{FIRST_COUNTED_YEAR, VehicleClass, counting_factor};

/// What a designated third party's notification must have held before it may
/// file another in the same year `[38k §8(1) S. 5]`, in `MWh`.
pub const FURTHER_FILING_MWH: Decimal = Decimal::from_parts(500, 0, 0, false, 0);

/// What the registration certificate (Zulassungsbescheinigung Teil I) names a
/// person by.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct Certificate {
    /// Field C.1.1: the holder.
    pub holder: String,
    /// Field E: the vehicle identification number.
    pub vin: String,
    /// Field 3: its check digit.
    pub check_digit: String,
}

impl std::fmt::Debug for Certificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Certificate(…)")
    }
}

impl Certificate {
    /// The fields as the form takes them: trimmed, upper case, no spaces in
    /// the number.
    ///
    /// # Errors
    ///
    /// [`ThgError::NotAVin`], [`ThgError::NotACheckDigit`], and
    /// [`ThgError::Implausible`] for an empty holder.
    pub fn checked(self) -> Result<Self, ThgError> {
        let vin: String = self.vin.split_whitespace().collect::<String>();
        let vin = vin.to_ascii_uppercase();
        let letter = |c: char| c.is_ascii_alphanumeric() && !matches!(c, 'I' | 'O' | 'Q');
        if vin.len() != 17 || !vin.chars().all(letter) {
            return Err(ThgError::NotAVin);
        }
        let check_digit = self.check_digit.trim().to_ascii_uppercase();
        if check_digit.len() != 1
            || !check_digit
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, 'X' | '-'))
        {
            return Err(ThgError::NotACheckDigit);
        }
        let holder = self.holder.trim().to_owned();
        if holder.is_empty() {
            return Err(ThgError::Implausible {
                what: "holder",
                value: "empty".to_owned(),
            });
        }
        Ok(Self {
            holder,
            vin,
            check_digit,
        })
    }
}

/// A battery-electric vehicle and the certificate copy on file.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Vehicle {
    /// The filer's own reference: never a number plate.
    pub reference: String,
    /// Field J.
    pub class: VehicleClass,
    /// Field I: the date of this registration, not of the first.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub registered_on: Date,
    /// When the copy was filed. After a year a current one is needed
    /// `[38k §7(2) S. 3]`.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub copy_on: Date,
    /// When the holder designated the filer in text form; `None` for the
    /// filer's own vehicle.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date::option"))]
    pub designated_on: Option<Date>,
    /// The fields that name a person; `None` once erased.
    pub certificate: Option<Certificate>,
}

impl Vehicle {
    /// Every condition the vehicle misses for a notification of `year` on
    /// `on`.
    #[must_use]
    pub fn gaps(&self, year: i32, on: Date) -> Vec<VehicleGap> {
        // The same day a year later is still in time; 29 February ends on the
        // 28th.
        let renew_by = self
            .copy_on
            .replace_year(self.copy_on.year() + 1)
            .unwrap_or(self.copy_on + Duration::days(365));
        [
            (
                self.registered_on.year() > year || self.registered_on > on,
                VehicleGap::RegisteredLater,
            ),
            (on > renew_by, VehicleGap::CopyOutdated),
            (self.certificate.is_none(), VehicleGap::Erased),
        ]
        .into_iter()
        .filter_map(|(missing, gap)| missing.then_some(gap))
        .collect()
    }
}

/// A `[38k §7]` notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleClaim {
    /// The obligation year.
    pub year: i32,
    /// One line per vehicle, by reference.
    pub vehicles: Vec<Vehicle>,
    /// The announced emissions: always the grid's, `[38k §5(5)]` is for
    /// public points.
    pub values: EmissionValues,
    /// The announced estimates.
    pub estimates: Estimates,
}

impl VehicleClaim {
    /// The last day to file it, inside the year itself.
    #[must_use]
    pub fn deadline(&self) -> Date {
        Route::Vehicles.deadline(self.year)
    }

    /// The estimated energy, in `MWh`.
    #[must_use]
    pub fn megawatt_hours(&self) -> Decimal {
        self.vehicles.iter().map(|v| self.estimate_mwh(v)).sum()
    }

    /// The energy as it counts, in `MWh`: buses and heavy goods vehicles have
    /// their own factor from 2027.
    #[must_use]
    pub fn counted_megawatt_hours(&self) -> Decimal {
        self.vehicles
            .iter()
            .map(|v| self.estimate_mwh(v) * v.class.factor(self.year).unwrap_or_default())
            .sum()
    }

    /// The emissions the certificate will state, in kg `CO₂e`.
    #[must_use]
    pub fn emissions_kg_co2e(&self) -> Decimal {
        emissions_kg(self.counted_megawatt_hours(), self.values.grid)
    }

    fn estimate_mwh(&self, vehicle: &Vehicle) -> Decimal {
        mwh(self.estimates.of(vehicle.class))
    }
}

/// Builds a [`VehicleClaim`] vehicle by vehicle.
#[derive(Debug, Clone)]
pub struct VehicleClaimBuilder {
    values: EmissionValues,
    estimates: Estimates,
    on: Date,
    vehicles: BTreeMap<String, Vehicle>,
}

impl VehicleClaimBuilder {
    /// A notification for the year `values` were announced for, filed on `on`.
    ///
    /// # Errors
    ///
    /// [`ThgError::YearNotCounted`], [`ThgError::NotAnnounced`] for estimates
    /// that begin later, and [`ThgError::Implausible`].
    pub fn new(values: EmissionValues, estimates: Estimates, on: Date) -> Result<Self, ThgError> {
        if counting_factor(values.year).is_none() {
            return Err(ThgError::YearNotCounted {
                year: values.year,
                first: FIRST_COUNTED_YEAR,
            });
        }
        if estimates.from_year > values.year {
            return Err(ThgError::NotAnnounced {
                what: "estimate per vehicle `[38k §7(3)]`",
                year: values.year,
            });
        }
        values.check()?;
        estimates.check()?;
        Ok(Self {
            values,
            estimates,
            on,
            vehicles: BTreeMap::new(),
        })
    }

    /// Add a vehicle.
    ///
    /// # Errors
    ///
    /// [`ThgError::VehicleRefused`] with every gap, and
    /// [`ThgError::VehicleTwice`] for a reference or a number already there.
    pub fn vehicle(&mut self, vehicle: Vehicle) -> Result<(), ThgError> {
        let gaps = vehicle.gaps(self.values.year, self.on);
        if !gaps.is_empty() {
            return Err(ThgError::VehicleRefused {
                reference: vehicle.reference,
                gaps,
            });
        }
        let vin = |v: &Vehicle| v.certificate.as_ref().map(|c| c.vin.clone());
        if self.vehicles.contains_key(&vehicle.reference)
            || self.vehicles.values().any(|v| vin(v) == vin(&vehicle))
        {
            return Err(ThgError::VehicleTwice {
                reference: vehicle.reference,
            });
        }
        self.vehicles.insert(vehicle.reference.clone(), vehicle);
        Ok(())
    }

    /// The notification.
    ///
    /// # Errors
    ///
    /// [`ThgError::NothingToReport`].
    pub fn build(self) -> Result<VehicleClaim, ThgError> {
        if self.vehicles.is_empty() {
            return Err(ThgError::NothingToReport);
        }
        Ok(VehicleClaim {
            year: self.values.year,
            vehicles: self.vehicles.into_values().collect(),
            values: self.values,
            estimates: self.estimates,
        })
    }
}
