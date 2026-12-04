//! The bounded public-data projection read by the national-access-point publisher.

use std::collections::BTreeMap;

use crate::estate::{EstateError, Location, Parties};
use emob_core::{ConnectorType, EvseId};
use emob_poi::site::{
    Address, ChargingPoint, Connector, Coordinates, Facility, Site, Station as PoiStation,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// An observed connector notification. A missing source time cannot establish latency.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorObservation {
    /// OCPP connector state.
    pub status: String,
    /// Time reported by the station.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// Public fields only. Operator notes, credentials and driver identifiers stay in the CSMS.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PublicPoint {
    /// Operator declaration that the electricity supplied is 100% renewable.
    pub fully_renewable: Option<bool>,
    /// OCPP identity serving this single point.
    pub identity: String,
    /// The EVSE identifier.
    pub evse: EvseId,
    /// Rated output.
    pub rated_power_kw: Decimal,
    /// Connector type.
    pub connector: ConnectorType,
    /// Public site details.
    pub location: Location,
    /// Tariff assigned by the registry.
    pub tariff: String,
    /// Monotone facility revision.
    pub version: u32,
    /// Revision of the containing site in the registry.
    pub site_version: u32,
    /// When this registration last changed.
    #[serde(with = "time::serde::rfc3339")]
    pub changed_at: OffsetDateTime,
    /// Time the source last changed the point's effective availability, including a transition to unknown.
    #[serde(with = "time::serde::rfc3339::option", default)]
    pub status_changed_at: Option<OffsetDateTime>,
    /// Most recent timestamped report from a connected station.
    pub observation: Option<ConnectorObservation>,
}

/// A page from one revision of the CSMS register.
#[derive(Debug, Serialize, Deserialize)]
pub struct RegistryPage {
    /// Changes whenever a feed-relevant fact changes.
    pub revision: u64,
    /// Public charge points ordered by station identity.
    pub points: Vec<PublicPoint>,
    /// Offset of the next page of this same revision.
    pub next: Option<usize>,
}

/// The sites one complete CSMS registry revision describes, one per
/// `location.id`: what the national access point feed and the OCPI Locations
/// are both built from (spec 051).
///
/// # Errors
/// Reports an invalid site zone or conflicting definitions of one site.
pub fn sites(parties: &Parties, points: &[PublicPoint]) -> Result<Vec<Site>, EstateError> {
    let mut sites: BTreeMap<String, Site> = BTreeMap::new();
    for (index, station) in points.iter().enumerate() {
        let place = &station.location;
        let mut point = ChargingPoint::new(
            Facility::new(station.evse.to_string()).at_version(station.version),
            station.evse.clone(),
            Connector::new(station.connector, station.rated_power_kw),
        );
        point.fully_renewable = station.fully_renewable;
        if !sites.contains_key(&place.id) {
            let time_zone = emob_core::TimeZone::new(&place.time_zone).map_err(|error| {
                EstateError::Invalid {
                    key: format!("stations[{index}].location.time_zone"),
                    reason: error.to_string(),
                }
            })?;
            sites.insert(
                place.id.clone(),
                Site {
                    facility: Facility::new(&place.id).at_version(station.site_version),
                    name: place.name.clone(),
                    coordinates: Coordinates {
                        latitude: place.latitude,
                        longitude: place.longitude,
                    },
                    address: Address {
                        street: place.street.clone(),
                        house_number: place.house_number.clone(),
                        postcode: place.postal_code.clone(),
                        city: place.city.clone(),
                        country_code: place.country.clone(),
                    },
                    time_zone,
                    stations: Vec::new(),
                },
            );
        }
        let site = sites
            .get_mut(&place.id)
            .unwrap_or_else(|| unreachable!("inserted above"));
        if site.facility.version != station.site_version
            || site.name != place.name
            || site.time_zone.name() != place.time_zone
            || site.coordinates.latitude != place.latitude
            || site.coordinates.longitude != place.longitude
            || site.address.street != place.street
            || site.address.house_number != place.house_number
            || site.address.postcode != place.postal_code
            || site.address.city != place.city
            || site.address.country_code != place.country
        {
            return Err(EstateError::Invalid {
                key: format!("stations[{index}].location"),
                reason: "two points disagree about a shared site".to_owned(),
            });
        }
        site.stations.push(PoiStation::new(
            Facility::new(&station.identity).at_version(station.version),
            parties.operator.clone(),
            vec![point],
        ));
    }
    Ok(sites.into_values().collect())
}
