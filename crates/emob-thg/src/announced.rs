//! What is announced in the Bundesanzeiger, keyed by obligation year.
//!
//! An announcement is data, not a rule: the known ones ship here with their
//! notice, a newer one is stated by the caller with its own, and a year
//! without one is refused by name.

use rust_decimal::Decimal;

use crate::error::ThgError;
use crate::factors::VehicleClass;

/// A renewable source `[38k §5(5)]` counts at its own value today.
///
/// Biomass, landfill, sewage and biogas join from 2028; no value has been
/// announced for them and the form has no word for them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum RenewableSource {
    /// Photovoltaics.
    Photovoltaics,
    /// Wind on land.
    WindOnshore,
    /// Wind at sea.
    WindOffshore,
}

impl RenewableSource {
    /// Every source, in the order the form lists them.
    pub const ALL: [Self; 3] = [Self::Photovoltaics, Self::WindOnshore, Self::WindOffshore];

    /// The word the authority's form takes (column O).
    #[must_use]
    pub const fn form_word(self) -> &'static str {
        match self {
            Self::Photovoltaics => "Photovoltaik",
            Self::WindOnshore => "Wind an Land",
            Self::WindOffshore => "Wind auf See",
        }
    }
}

/// The emissions of electricity announced for one obligation year
/// `[38k §5(4), §5(5) S. 3]`, in kg `CO₂e` per GJ.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct EmissionValues {
    /// The obligation year.
    pub year: i32,
    /// The German average.
    pub grid: Decimal,
    /// Photovoltaics, where the notice is known to state it.
    pub photovoltaics: Option<Decimal>,
    /// Wind on land.
    pub wind_onshore: Option<Decimal>,
    /// Wind at sea.
    pub wind_offshore: Option<Decimal>,
    /// The notice they were announced in.
    pub notice: String,
}

impl EmissionValues {
    /// The announcements this version knows.
    ///
    /// 2026 has no value for photovoltaics: the sources at hand disagree (15.6
    /// in the authority's form, 15.7 elsewhere), so the estate states it.
    #[must_use]
    pub fn known() -> Vec<Self> {
        let tenths = |value| Decimal::from_parts(value, 0, 0, false, 1);
        [
            (2026, 119, None, "BAnz AT 05.11.2025 B7"),
            (2027, 113, Some(157), "BAnz AT 02.11.2026 B6"),
        ]
        .map(
            |(year, grid, photovoltaics, notice): (i32, u32, Option<u32>, &str)| Self {
                year,
                grid: Decimal::from(grid),
                photovoltaics: photovoltaics.map(tenths),
                wind_onshore: Some(tenths(49)),
                wind_offshore: Some(tenths(27)),
                notice: notice.to_owned(),
            },
        )
        .into()
    }

    /// The values for `year`: a stated one first, then a known one.
    ///
    /// # Errors
    ///
    /// [`ThgError::NotAnnounced`] when neither has the year, and whatever
    /// [`Self::check`] refuses.
    pub fn for_year(year: i32, stated: &[Self]) -> Result<Self, ThgError> {
        let values = stated
            .iter()
            .find(|values| values.year == year)
            .cloned()
            .or_else(|| Self::known().into_iter().find(|v| v.year == year))
            .ok_or(ThgError::NotAnnounced {
                what: "emissions value `[38k §5(4)]`",
                year,
            })?;
        values.check()?;
        Ok(values)
    }

    /// Refuse a value nobody can have announced.
    ///
    /// # Errors
    ///
    /// [`ThgError::Implausible`] for a value of zero or below, or no notice.
    pub fn check(&self) -> Result<(), ThgError> {
        for (what, value) in [
            ("grid", Some(self.grid)),
            ("photovoltaics", self.photovoltaics),
            ("wind_onshore", self.wind_onshore),
            ("wind_offshore", self.wind_offshore),
        ] {
            value.map_or(Ok(()), |value| positive(what, value))?;
        }
        cited(&self.notice)
    }

    /// The value of one renewable source, if one is known for the year.
    #[must_use]
    pub const fn of(&self, source: RenewableSource) -> Option<Decimal> {
        match source {
            RenewableSource::Photovoltaics => self.photovoltaics,
            RenewableSource::WindOnshore => self.wind_onshore,
            RenewableSource::WindOffshore => self.wind_offshore,
        }
    }
}

/// The yearly estimates per vehicle `[38k §7(3)]`, in kWh, from one obligation
/// year on until the next announcement.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(deny_unknown_fields))]
pub struct Estimates {
    /// The first obligation year they apply to.
    pub from_year: i32,
    /// Passenger cars.
    pub m1: Decimal,
    /// Minibuses.
    pub m2: Decimal,
    /// Buses.
    pub m3: Decimal,
    /// Light goods vehicles.
    pub n1: Decimal,
    /// Medium goods vehicles.
    pub n2: Decimal,
    /// Heavy goods vehicles.
    pub n3: Decimal,
    /// Every other class.
    pub other: Decimal,
    /// The notice they were announced in.
    pub notice: String,
}

impl Estimates {
    /// The announcement this version knows, in force from 2027.
    #[must_use]
    pub fn known() -> Self {
        let kwh = |value: u32| Decimal::from(value);
        Self {
            from_year: 2027,
            m1: kwh(2_000),
            m2: kwh(5_700),
            m3: kwh(72_000),
            n1: kwh(4_300),
            n2: kwh(20_600),
            n3: kwh(54_800),
            other: kwh(500),
            notice: "BAnz AT 28.10.2026 B4".to_owned(),
        }
    }

    /// The estimates in force for `year`: the latest that had begun.
    ///
    /// # Errors
    ///
    /// [`ThgError::NotAnnounced`] for a year before the first, and whatever
    /// [`Self::check`] refuses.
    pub fn for_year(year: i32, stated: &[Self]) -> Result<Self, ThgError> {
        // A stated set wins over the known one of the same year: it is last.
        let estimates = std::iter::once(Self::known())
            .chain(stated.iter().cloned())
            .filter(|estimates| estimates.from_year <= year)
            .max_by_key(|estimates| estimates.from_year)
            .ok_or(ThgError::NotAnnounced {
                what: "estimate per vehicle `[38k §7(3)]`",
                year,
            })?;
        estimates.check()?;
        Ok(estimates)
    }

    /// Refuse an estimate nobody can have announced.
    ///
    /// # Errors
    ///
    /// [`ThgError::Implausible`] for a value of zero or below, or no notice.
    pub fn check(&self) -> Result<(), ThgError> {
        for class in VehicleClass::ALL {
            positive(class.form_word(), self.of(class))?;
        }
        cited(&self.notice)
    }

    /// The estimate for one class.
    #[must_use]
    pub const fn of(&self, class: VehicleClass) -> Decimal {
        match class {
            VehicleClass::M1 => self.m1,
            VehicleClass::M2 => self.m2,
            VehicleClass::M3 => self.m3,
            VehicleClass::N1 => self.n1,
            VehicleClass::N2 => self.n2,
            VehicleClass::N3 => self.n3,
            VehicleClass::Other => self.other,
        }
    }
}

fn positive(what: &'static str, value: Decimal) -> Result<(), ThgError> {
    if value > Decimal::ZERO {
        return Ok(());
    }
    Err(ThgError::Implausible {
        what,
        value: value.to_string(),
    })
}

fn cited(notice: &str) -> Result<(), ThgError> {
    if notice.trim().is_empty() {
        return Err(ThgError::Implausible {
            what: "notice",
            value: "empty".to_owned(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_year_nobody_announced_is_refused_by_name() {
        let error = EmissionValues::for_year(2028, &[]).unwrap_err();
        assert!(error.to_string().contains("2028"), "{error}");
        let error = Estimates::for_year(2026, &[]).unwrap_err();
        assert!(error.to_string().contains("2026"), "{error}");
    }

    #[test]
    fn a_stated_announcement_serves_its_year() {
        let newer = EmissionValues {
            year: 2028,
            grid: Decimal::from(105),
            notice: "BAnz AT 31.10.2027 B1".to_owned(),
            ..EmissionValues::known().remove(1)
        };
        let used = EmissionValues::for_year(2028, std::slice::from_ref(&newer)).unwrap();
        assert_eq!(used, newer);
        assert_eq!(
            EmissionValues::for_year(2027, &[newer]).unwrap().grid,
            Decimal::from(113)
        );

        let revised = Estimates {
            from_year: 2029,
            m1: Decimal::from(1_900),
            ..Estimates::known()
        };
        let stated = [revised];
        let m1 = |year| Estimates::for_year(year, &stated).unwrap().m1;
        assert_eq!(m1(2028), Decimal::from(2_000));
        assert_eq!(m1(2030), Decimal::from(1_900));
    }

    #[test]
    fn a_value_without_a_notice_or_above_zero_is_refused() {
        let known = || EmissionValues::known().remove(0);
        let unsigned = EmissionValues {
            notice: " ".to_owned(),
            ..known()
        };
        assert!(EmissionValues::for_year(2026, &[unsigned]).is_err());
        let negative = EmissionValues {
            wind_onshore: Some(Decimal::from(-1)),
            ..known()
        };
        assert!(EmissionValues::for_year(2026, &[negative]).is_err());
    }
}
