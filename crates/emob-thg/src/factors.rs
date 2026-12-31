//! The numbers `[38k §5(3)]` and `[38k §7(6)]` state themselves.
//!
//! What is announced year by year is in [`crate::announced`].

use rust_decimal::Decimal;

/// The first obligation year the counting factor is stated for.
pub const FIRST_COUNTED_YEAR: i32 = 2024;

/// Megajoules in a kilowatt-hour. Exact.
pub const MJ_PER_KWH: Decimal = Decimal::from_parts(36, 0, 0, false, 1);

/// Anlage 3's adjustment factor for a battery-electric drive: 0.4.
pub const BATTERY_ELECTRIC: Decimal = Decimal::from_parts(4, 0, 0, false, 1);

/// How many times a kilowatt-hour counts `[38k §5(3) S. 1]`; `None` before
/// [`FIRST_COUNTED_YEAR`].
#[must_use]
pub fn counting_factor(year: i32) -> Option<Decimal> {
    match year {
        y if y >= 2036 => Some(Decimal::ONE),
        2035 => Some(Decimal::TWO),
        y if y >= FIRST_COUNTED_YEAR => Some(Decimal::from(3)),
        _ => None,
    }
}

/// A vehicle's class, field J of the registration certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "lowercase"))]
pub enum VehicleClass {
    /// Passenger car.
    M1,
    /// Minibus.
    M2,
    /// Bus.
    M3,
    /// Light goods vehicle.
    N1,
    /// Medium goods vehicle.
    N2,
    /// Heavy goods vehicle.
    N3,
    /// Any other class.
    Other,
}

impl VehicleClass {
    /// Every class, in the order the form lists them.
    pub const ALL: [Self; 7] = [
        Self::M1,
        Self::M2,
        Self::M3,
        Self::N1,
        Self::N2,
        Self::N3,
        Self::Other,
    ];

    /// The word the authority's form takes (column G).
    #[must_use]
    pub const fn form_word(self) -> &'static str {
        match self {
            Self::M1 => "PKW (M1)",
            Self::M2 => "Kleinbusse (M2)",
            Self::M3 => "Bus (M3)",
            Self::N1 => "LNF (N1)",
            Self::N2 => "MNF (N2)",
            Self::N3 => "SNF (N3)",
            Self::Other => "Andere",
        }
    }

    /// How many times its kilowatt-hours count: `[38k §7(6)]`'s own schedule
    /// for M3 and N3 from 2027, `[38k §5(3)]`'s for every other class.
    #[must_use]
    pub fn factor(self, year: i32) -> Option<Decimal> {
        let tenths = |value: u32| Decimal::from_parts(value, 0, 0, false, 1);
        match (self, year) {
            (Self::M3 | Self::N3, 2027..) => Some(match year {
                ..=2034 => Decimal::from(4),
                2035 => tenths(35),
                2036 => Decimal::from(3),
                2037 => tenths(25),
                2038 => Decimal::TWO,
                2039 => tenths(15),
                _ => Decimal::ONE,
            }),
            _ => counting_factor(year),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counting_factor_steps_down_on_the_verordnungs_own_dates() {
        let factor = |year| counting_factor(year).map(|f| f.to_string());
        assert_eq!(factor(2023), None);
        assert_eq!(factor(2024).as_deref(), Some("3"));
        assert_eq!(factor(2034).as_deref(), Some("3"));
        assert_eq!(factor(2035).as_deref(), Some("2"));
        assert_eq!(factor(2036).as_deref(), Some("1"));
        assert_eq!(factor(2050).as_deref(), Some("1"));
    }

    /// `[38k §7(6)]` Nr. 1–7, and nothing before 2027.
    #[test]
    fn a_heavy_vehicle_has_its_own_schedule_from_2027() {
        for heavy in [VehicleClass::M3, VehicleClass::N3] {
            let factors: Vec<String> = [2026, 2027, 2034, 2035, 2036, 2037, 2038, 2039, 2040]
                .map(|year| heavy.factor(year).expect("counted").to_string())
                .into();
            assert_eq!(factors, ["3", "4", "4", "3.5", "3", "2.5", "2", "1.5", "1"]);
            assert_eq!(heavy.factor(2023), None);
        }
        for other in [VehicleClass::M1, VehicleClass::N2, VehicleClass::Other] {
            assert_eq!(other.factor(2027), counting_factor(2027));
        }
    }
}
