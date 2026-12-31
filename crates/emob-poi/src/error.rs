//! What a register or a feed can be wrong about.

use thiserror::Error;

/// A publication that would misdescribe the infrastructure it publishes.
///
/// The DATEX II profile's schema would accept every one of these documents; a route
/// planner or a driver would act on them.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[non_exhaustive]
pub enum PoiError {
    /// A station claims a total power below the largest point it contains.
    ///
    /// A route planner reads the required `totalMaximumPower` `[DATEX-II-Profil Tab. 7]`
    /// to decide whether a vehicle can charge here.
    #[error("station {station} publishes a total of {total} kW but holds a point rated {point} kW")]
    TotalPowerBelowPoint {
        /// Which station.
        station: String,
        /// The published station total, in kW.
        total: String,
        /// The largest point's rating, in kW.
        point: String,
    },

    /// A station claims a total power above the sum of its points, which is the most its
    /// outlets can deliver whatever the grid connection is rated at.
    #[error("station {station} publishes a total of {total} kW but its points sum to {sum} kW")]
    TotalPowerAboveSum {
        /// Which station.
        station: String,
        /// The published station total, in kW.
        total: String,
        /// The sum of the points' ratings, in kW.
        sum: String,
    },

    /// A point publishes an operational status its register state forbids.
    ///
    /// `[LSV26 §4]` makes commissioning and decommissioning notifiable, so the register
    /// knows the state. `[DATEX-II-Profil Tab. B.45]` has `planned` and `removed` for the
    /// two non-operating ones.
    #[error("point {point} is {lifecycle} in the register but published as {status}")]
    StatusContradictsRegister {
        /// Which point.
        point: String,
        /// What the register says.
        lifecycle: &'static str,
        /// What the feed would say.
        status: &'static str,
    },

    /// A status message references a facility version the table never published.
    ///
    /// The status publication addresses everything by `idG` and `versionG`
    /// `[DATEX-II-Profil]`; a consumer silently drops a reference it cannot resolve.
    #[error(
        "status references {facility} version {referenced}, but the table published version {published}"
    )]
    VersionNotPublished {
        /// Which facility.
        facility: String,
        /// The version the status message cites.
        referenced: String,
        /// The version the table actually published.
        published: String,
    },

    /// A status message references a facility the table does not contain.
    #[error("status references {facility}, which the table does not contain")]
    FacilityNotPublished {
        /// The dangling reference.
        facility: String,
    },

    /// A status message references a facility version the accepted table does not carry.
    ///
    /// [`Self::VersionNotPublished`] compares with the operator's own inventory; this
    /// compares with the table publication the national access point took, which lags
    /// behind after every change. The consumer would drop the message in silence. Publish
    /// the table first.
    #[error(
        "status references {facility} at version {referenced}, and the table the access point \
         accepted carries {}: publish the table before the status that references it \
         [DATEX-II-Profil]",
        accepted.as_deref().unwrap_or("no version of it at all")
    )]
    NotInAcceptedTable {
        /// Which facility.
        facility: String,
        /// The version the status message cites.
        referenced: String,
        /// The version the accepted table published, where it published one.
        accepted: Option<String>,
    },

    /// A price update addresses a rate `idG` the published table never gave out, so the
    /// consumer would drop it and keep showing the old price. The ad-hoc price is dynamic
    /// data `[AFIR Art. 20(2)(f)]`.
    #[error(
        "price update addresses rate {rate_id}, which the table the access point accepted does \
         not carry: a price change is addressed to a rate the table already named \
         [DATEX-II-Profil]"
    )]
    RateNotInAcceptedTable {
        /// The dangling rate reference.
        rate_id: String,
    },

    /// A rate is published at a site whose wall clock runs on a different zone.
    ///
    /// A tariff's `22:00` is local civil time at the charge point
    /// `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`, so the published night price
    /// would start at the wrong hour.
    #[error(
        "the rate '{rate}' is read on the wall clock of {rate_zone} and the site '{site}' runs on {site_zone}: the published price applies at hours this site never sees"
    )]
    RateZoneIsNotTheSites {
        /// The rate, by its published id.
        rate: String,
        /// The zone its windows are read in.
        rate_zone: String,
        /// The site, by facility id.
        site: String,
        /// The zone the site runs on.
        site_zone: String,
    },

    /// An amount has a fraction of a cent, which `AmountOfMoney` cannot hold (two places
    /// after the point `[DATEX-II-Profil]`). Rounding `0.589` would publish a price the
    /// operator does not charge `[PAngV]`.
    #[error(
        "rate '{rate}' states {field} as {amount}, which has a fraction of a cent: the profile's \
         AmountOfMoney holds two places after the point and a rounded price is one the operator \
         does not charge [PAngV]"
    )]
    AmountNotInCents {
        /// The rate, by its published id.
        rate: String,
        /// Which figure — `energyPrice`, `minimumDeliveryFee` or
        /// `maximumDeliveryFee`.
        field: &'static str,
        /// The amount as the tariff states it.
        amount: rust_decimal::Decimal,
    },
}

/// A convenience alias.
pub type Result<T> = core::result::Result<T, PoiError>;
