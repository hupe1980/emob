//! The infrastructure a register holds: sites, stations, points, connectors.
//!
//! The four levels are the DATEX II profile's `[DATEX-II-Profil]`: an
//! `EnergyInfrastructureSite` is the place a driver navigates to, an
//! `EnergyInfrastructureStation` has a grid connection and a `totalMaximumPower`, a
//! `RefillPoint` has an EVSE id and serves a session, and a `Connector` is what the cable
//! fits.
//!
//! This is the static data of `[AFIR Art. 20(2)(a)–(b)]`. The dynamic part is
//! [`crate::status`].

pub use emob_core::ConnectorType;

use emob_core::{AdHocPayment, CurrentType, EvseId, PartyId, TimeZone, V2gCommunication};
use rust_decimal::Decimal;

use crate::error::{PoiError, Result};
use crate::status::Lifecycle;

/// The identity of a published object, as the profile addresses it.
///
/// A status publication addresses objects by both `idG` and `versionG`
/// `[DATEX-II-Profil]`, so publish the table again after raising a version;
/// [`crate::feed`] checks that.
///
/// The profile types `versionG` as a string. It is a `u32` here because versions are
/// ordered, and `"10" < "9"` as strings.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Facility {
    /// The stable identity. The profile's examples use UUIDs; anything stable
    /// and unique within the publication is admissible.
    pub id: String,
    /// Which revision of this object the table published.
    pub version: u32,
}

impl Facility {
    /// A facility at version 1.
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            version: 1,
        }
    }

    /// The same object, one revision on.
    #[must_use]
    pub fn at_version(self, version: u32) -> Self {
        Self { version, ..self }
    }
}

/// A point on the earth, in WGS 84, as exact decimals.
///
/// The DATEX II profile types a coordinate as `Float` with about seven significant
/// digits: `50.779599` leaves the feed as `50.7796`, 0.1 m away.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Coordinates {
    /// Degrees north.
    pub latitude: Decimal,
    /// Degrees east.
    pub longitude: Decimal,
}

/// A postal address, in the parts the profile's `addressLine` list wants.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    /// The street, without the number.
    pub street: String,
    /// The house number, as written on the building.
    pub house_number: String,
    /// The postcode.
    pub postcode: String,
    /// The city.
    pub city: String,
    /// ISO 3166-1 alpha-2.
    pub country_code: String,
}

/// One socket or tethered cable, and what it can deliver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connector {
    /// Which interface.
    pub kind: ConnectorType,
    /// The most this socket can deliver, in kW. The profile's `maxPowerAtSocket` is in
    /// **watts** and converted on writing.
    pub max_power_kw: Decimal,
}

impl Connector {
    /// A connector of a kind, rated in kW.
    #[must_use]
    pub const fn new(kind: ConnectorType, max_power_kw: Decimal) -> Self {
        Self { kind, max_power_kw }
    }
}

/// One charging point: it has an EVSE id and serves one vehicle at a time, whatever the
/// number of its connectors. AFIR counts, prices and reports availability per point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChargingPoint {
    /// Operator declaration that the electricity supplied is 100% renewable.
    pub fully_renewable: Option<bool>,
    /// How the publication addresses it.
    pub facility: Facility,
    /// The EVSE id, published as an `externalIdentifier` of type `evseId`.
    pub evse_id: EvseId,
    /// AC or DC.
    pub current_type: CurrentType,
    /// The most the point can deliver, in kW.
    pub max_power_kw: Decimal,
    /// The interfaces it offers.
    pub connectors: Vec<Connector>,
    /// How a driver with no contract pays here `[AFIR Art. 5(1)]`.
    pub ad_hoc_payment: AdHocPayment,
    /// Which vehicle-communication generations it speaks.
    pub v2g: V2gCommunication,
    /// Where it is in the `[LSV26 §4]` register.
    pub lifecycle: Lifecycle,
}

impl ChargingPoint {
    /// A point with one connector, operating, taking cards: ad-hoc payment is required at
    /// every publicly accessible point `[AFIR Art. 5(1)]`.
    #[must_use]
    pub fn new(facility: Facility, evse_id: EvseId, connector: Connector) -> Self {
        Self {
            facility,
            evse_id,
            current_type: if connector.kind.is_dc() {
                CurrentType::Dc
            } else {
                CurrentType::Ac
            },
            max_power_kw: connector.max_power_kw,
            connectors: vec![connector],
            ad_hoc_payment: AdHocPayment::CardReader,
            v2g: V2gCommunication::pwm_only(),
            fully_renewable: None,
            lifecycle: Lifecycle::Operating,
        }
    }

    /// The status this point may publish, checked against its own register entry. The
    /// only way to build a [`Report`](crate::status::Report).
    ///
    /// # Errors
    ///
    /// [`PoiError::StatusContradictsRegister`] for a status the register forbids, such as
    /// `available` for a decommissioned point.
    pub fn report(&self, status: crate::status::PointStatus) -> Result<crate::status::Report> {
        crate::status::Report::checked(&self.facility.id, self.lifecycle, status)
    }

    /// The compliance profile of this point, as far as the inventory knows it: the
    /// identifier, the current, the power, the interfaces, how a driver without a
    /// contract pays, which vehicle-communication generations the point speaks, and
    /// whether the register says it is live.
    ///
    /// Everything else keeps the value of
    /// [`ChargePointProfile::bare`](emob_core::ChargePointProfile::bare) for the caller
    /// to state: the notice dates, the metering, the price indication, the ownership
    /// arrangement. `commissioned_on` is an argument because a location model does not
    /// know it and `[LSV26 §4(1) Nr. 1]`'s deadline runs from it.
    ///
    /// ```
    /// use emob_poi::{ChargingPoint, Connector, ConnectorType, Facility};
    /// use emob_core::Accessibility;
    /// use emob_core::obligation::{ObligationId, Status, assess};
    /// use rust_decimal::Decimal;
    /// use time::macros::date;
    ///
    /// let point = ChargingPoint::new(
    ///     Facility::new("DE*ABC*P1"),
    ///     "DE*ABC*E123*1".parse()?,
    ///     Connector::new(ConnectorType::Chademo, Decimal::from(50)),
    /// );
    /// let profile = point.profile(date!(2025 - 01 - 01), Accessibility::Public);
    ///
    /// // A CHAdeMO-only DC post: lawful hardware, unlawful as the only
    /// // interface `[AFIR Anh. II 1.2]` — and the finding comes off the
    /// // inventory rather than off a flag somebody set.
    /// let report = assess(&profile, date!(2026 - 06 - 01));
    /// assert_eq!(
    ///     report.status_of(ObligationId::AfirAnnexIiConnector),
    ///     Some(Status::Failing)
    /// );
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn profile(
        &self,
        commissioned_on: time::Date,
        accessibility: emob_core::Accessibility,
    ) -> emob_core::ChargePointProfile {
        let mut profile =
            emob_core::ChargePointProfile::bare(self.evse_id.clone(), commissioned_on);
        profile.accessibility = accessibility;
        profile.current_type = self.current_type;
        profile.rated_power_kw = self.max_power_kw;
        profile.connectors = self.connectors.iter().map(|c| c.kind).collect();
        // A point offering only domestic sockets is IEC 61851-1 Mode 2, which
        // `[DA-656 Anh. 2.1.3]` treats separately.
        profile.domestic_socket = !self.connectors.is_empty()
            && self
                .connectors
                .iter()
                .all(|c| c.kind == ConnectorType::DomesticF);
        profile.ad_hoc_payment = self.ad_hoc_payment;
        profile.v2g = self.v2g;
        // A decommissioned point is out of service; the register's own notice
        // dates are not the inventory's to state.
        profile.registration = emob_core::Registration {
            decommissioning: (self.lifecycle == Lifecycle::Decommissioned)
                .then(|| emob_core::Notice::unreported(commissioned_on)),
            ..emob_core::Registration::default()
        };
        profile
    }

    /// Whether `[AFIR Art. 5]` treats this point as a fast one: from 50 kW the ad-hoc
    /// price must be based on a price per kWh, and a QR code does not satisfy the payment
    /// duty.
    #[must_use]
    pub fn is_at_least_50_kw(&self) -> bool {
        self.max_power_kw >= Decimal::from(50)
    }
}

/// A station: one grid connection, one enclosure, one or more points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Station {
    /// How the publication addresses it.
    pub facility: Facility,
    /// Who operates it — the `[LSV26 §2 Nr. 3]` *Betreiber*, and the party a
    /// `[LSV26 §4]` notice comes from.
    pub operator: PartyId,
    /// The most the station can deliver across all its points at once, in kW.
    ///
    /// Stated, not derived, because of load management: two 150 kW points may share a 200
    /// kW connection. [`Station::check`] bounds it.
    pub total_max_power_kw: Decimal,
    /// The points, in the order they should be published.
    pub points: Vec<ChargingPoint>,
    /// Whether staff are on site to help. The required `serviceType` `[DATEX-II-Profil]`
    /// is `unattended` or `physicalAttendance`.
    pub staffed: bool,
}

impl Station {
    /// A station holding points, rated at their sum: right for a station with no load
    /// management.
    #[must_use]
    pub fn new(facility: Facility, operator: PartyId, points: Vec<ChargingPoint>) -> Self {
        let total_max_power_kw = points.iter().map(|point| point.max_power_kw).sum();
        Self {
            facility,
            operator,
            total_max_power_kw,
            points,
            staffed: false,
        }
    }

    /// The station total, bounded by the points it contains.
    ///
    /// # Errors
    ///
    /// [`PoiError::TotalPowerBelowPoint`] when the published total is less than one of
    /// its own outlets can deliver, and [`PoiError::TotalPowerAboveSum`] when it exceeds
    /// what they can deliver together.
    pub fn check(&self) -> Result<()> {
        let Some(largest) = self.points.iter().map(|point| point.max_power_kw).max() else {
            return Ok(());
        };
        if self.total_max_power_kw < largest {
            return Err(PoiError::TotalPowerBelowPoint {
                station: self.facility.id.clone(),
                total: self.total_max_power_kw.to_string(),
                point: largest.to_string(),
            });
        }
        let sum: Decimal = self.points.iter().map(|point| point.max_power_kw).sum();
        if self.total_max_power_kw > sum {
            return Err(PoiError::TotalPowerAboveSum {
                station: self.facility.id.clone(),
                total: self.total_max_power_kw.to_string(),
                sum: sum.to_string(),
            });
        }
        Ok(())
    }
}

/// A site: the place a map pin is, and the thing a driver drives to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// How the publication addresses it.
    pub facility: Facility,
    /// The name a driver would recognise.
    pub name: String,
    /// Where it is.
    pub coordinates: Coordinates,
    /// The postal address.
    pub address: Address,
    /// The zone the site's wall clock runs on, mandatory in a Location
    /// `[OCPI 2.3.0 §mod_locations_location_object]` and carried as
    /// `FacilityLocation.timeZone` `[DATEX-II-Profil]`.
    ///
    /// A tariff offered here has to state the same zone
    /// (`emob_tariff::Tariff::time_zone`).
    pub time_zone: TimeZone,
    /// The stations on it.
    pub stations: Vec<Station>,
}

impl Site {
    /// A site holding stations.
    #[must_use]
    pub fn new(
        facility: Facility,
        name: impl Into<String>,
        coordinates: Coordinates,
        address: Address,
        time_zone: TimeZone,
        stations: Vec<Station>,
    ) -> Self {
        Self {
            facility,
            name: name.into(),
            coordinates,
            address,
            time_zone,
            stations,
        }
    }

    /// Every point on the site, in publication order.
    pub fn points(&self) -> impl Iterator<Item = &ChargingPoint> {
        self.stations.iter().flat_map(|station| &station.points)
    }

    /// Check every station on the site.
    ///
    /// # Errors
    ///
    /// The first thing [`Station::check`] objects to.
    pub fn check(&self) -> Result<()> {
        self.stations.iter().try_for_each(Station::check)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn kw(n: i64) -> Decimal {
        Decimal::from(n)
    }

    fn point(id: &str, evse: &str, power: i64) -> ChargingPoint {
        ChargingPoint::new(
            Facility::new(id),
            EvseId::parse(evse).unwrap(),
            Connector::new(ConnectorType::Iec62196T2Combo, kw(power)),
        )
    }

    #[test]
    fn a_station_may_publish_less_than_its_points_sum_because_load_management_is_real() {
        // Two 150 kW points behind a 200 kW connection. This is not a mistake,
        // it is what a cabinet with load management does, and a model that
        // forced the sum would force operators to publish a lie.
        let mut station = Station::new(
            Facility::new("station"),
            PartyId::new("DE", "ABC").unwrap(),
            vec![
                point("p1", "DE*ABC*E00001", 150),
                point("p2", "DE*ABC*E00002", 150),
            ],
        );
        station.total_max_power_kw = kw(200);
        assert!(station.check().is_ok());
    }

    #[test]
    fn a_station_may_not_publish_less_than_one_of_its_own_outlets() {
        let mut station = Station::new(
            Facility::new("station"),
            PartyId::new("DE", "ABC").unwrap(),
            vec![point("p1", "DE*ABC*E00001", 150)],
        );
        station.total_max_power_kw = kw(50);
        assert!(matches!(
            station.check(),
            Err(PoiError::TotalPowerBelowPoint { .. })
        ));
    }

    #[test]
    fn a_station_may_not_publish_more_than_its_outlets_can_deliver() {
        // The transformer behind it may well be rated at 400 kW. The station
        // cannot deliver it, because the sockets cannot.
        let mut station = Station::new(
            Facility::new("station"),
            PartyId::new("DE", "ABC").unwrap(),
            vec![point("p1", "DE*ABC*E00001", 150)],
        );
        station.total_max_power_kw = kw(400);
        assert!(matches!(
            station.check(),
            Err(PoiError::TotalPowerAboveSum { .. })
        ));
    }

    #[test]
    fn the_current_type_follows_the_connector_rather_than_being_asserted_twice() {
        let dc = point("p", "DE*ABC*E00001", 150);
        assert_eq!(dc.current_type, CurrentType::Dc);

        let ac = ChargingPoint::new(
            Facility::new("p"),
            EvseId::parse("DE*ABC*E00002").unwrap(),
            Connector::new(ConnectorType::Iec62196T2, kw(22)),
        );
        assert_eq!(ac.current_type, CurrentType::Ac);
    }

    #[test]
    fn the_fifty_kilowatt_threshold_is_inclusive() {
        // `[AFIR Art. 5(4)]` says "equal to or more than 50 kW", and the point
        // exactly at the boundary is the one an implementation gets wrong.
        assert!(point("p", "DE*ABC*E00001", 50).is_at_least_50_kw());
        assert!(!point("p", "DE*ABC*E00001", 49).is_at_least_50_kw());
    }

    #[test]
    fn coordinates_keep_the_precision_they_arrived_with() {
        // Six decimals is about 0.1 m. This latitude is the profile's own example, and
        // the nearest binary double is 50.779598999999997488430381035.
        let latitude = Decimal::from_str_exact("50.779599").unwrap();
        assert_eq!(latitude.to_string(), "50.779599");
        assert_eq!(latitude.scale(), 6);
    }

    #[test]
    fn the_profile_the_calendar_judges_comes_off_the_inventory() {
        use emob_core::obligation::{ObligationId, Status, assess};

        // The connectors that reach the national access point are the ones
        // `[AFIR Anh. II 1.2]` is judged against.
        let mut post = point("p1", "DE*ABC*E00001", 150);
        let on = time::macros::date!(2026 - 06 - 01);
        let commissioned = time::macros::date!(2025 - 01 - 01);

        let profile = post.profile(commissioned, emob_core::Accessibility::Public);
        assert_eq!(profile.rated_power_kw, kw(150));
        assert_eq!(profile.current_type, CurrentType::Dc);
        assert_eq!(
            assess(&profile, on).status_of(ObligationId::AfirAnnexIiConnector),
            Some(Status::Satisfied)
        );

        // Swap the interface for one Annex II does not admit on its own and the
        // finding follows, with nothing else touched.
        post.connectors = vec![Connector::new(ConnectorType::Chademo, kw(150))];
        assert_eq!(
            assess(
                &post.profile(commissioned, emob_core::Accessibility::Public),
                on
            )
            .status_of(ObligationId::AfirAnnexIiConnector),
            Some(Status::Failing)
        );

        // A garage socket is Mode 2, and the bridge reads that off the
        // interfaces rather than taking it as a flag — which is what keeps
        // `[DA-656 Anh. 2.1.3]` off it.
        let schuko = ChargingPoint::new(
            Facility::new("p2"),
            EvseId::parse("DE*ABC*E00002").unwrap(),
            Connector::new(ConnectorType::DomesticF, kw(3)),
        );
        assert!(
            schuko
                .profile(commissioned, emob_core::Accessibility::Private)
                .domestic_socket
        );
        assert!(
            !post
                .profile(commissioned, emob_core::Accessibility::Public)
                .domestic_socket
        );
    }
}
