//! What a slice of a charging session was, and therefore what may price it.

/// What the vehicle and the point were doing in a slice of a session, and so which time
/// dimension may price it.
///
/// `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]` defines `PARKING_TIME` as "time during
/// which the **vehicle is not requesting power**", so that a driver pays no loitering fee
/// while the EVSE withholds energy the vehicle is asking for. That needs a third state:
///
/// | | `TIME` | `PARKING_TIME` | energy transferred |
/// |---|---|---|---|
/// | [`Self::Charging`] | ✅ | | ✅ |
/// | [`Self::Parked`] | | ✅ | |
/// | [`Self::Withheld`] | | | |
///
/// `emob_tariff::Dimension::pricing` maps the state to a dimension. [`Self::Withheld`] is
/// priced by neither, but still counts towards `total_time` and towards a CDR's
/// `total_parking_time`, which is defined on energy transfer
/// `[OCPI 2.3.0 §mod_cdrs_cdr_object]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Activity {
    /// Energy was flowing. Priced as charging time.
    ///
    /// A period at zero energy that is still marked charging is a taper: the vehicle was
    /// asking and the point was offering.
    #[default]
    Charging,
    /// The vehicle was not requesting power: the battery is full, or the car paused its
    /// own charge. Priced as occupancy, the only state `[AFIR Art. 5(4)]` lets a fast
    /// charger price per minute.
    Parked,
    /// The operator was not offering power while the vehicle was requesting it: a
    /// charging profile at zero, a `[EnWG §14a]` dimming, a grid limit, a fault. Priced
    /// by nothing.
    Withheld,
}

impl Activity {
    /// This crate's name for the state, as [`Display`] and `serde` write it.
    ///
    /// Not an OCPP value: `[OCPP 2.1 ChargingStateEnumType]` spells its states
    /// differently. `emob_ocpp::kit::activity_from` reads a `chargingState`, and
    /// `emob_ocpp::transaction` writes one.
    ///
    /// [`Display`]: core::fmt::Display
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Charging => "charging",
            Self::Parked => "parked",
            Self::Withheld => "withheld",
        }
    }

    /// Whether energy moved across the meter.
    ///
    /// `total_parking_time` is defined on this; the priced `PARKING_TIME` dimension is
    /// defined on the vehicle's demand.
    #[must_use]
    pub const fn transfers_energy(self) -> bool {
        matches!(self, Self::Charging)
    }
}

impl core::fmt::Display for Activity {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}
