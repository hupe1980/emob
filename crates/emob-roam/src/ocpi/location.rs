//! Where the session happened, from the register that publishes it.
//!
//! # One inventory, two audiences
//!
//! A CPO states where a charge point is twice: to a roaming partner, in an
//! OCPI `CdrLocation` and the Locations module, and to the public, in the
//! national access point feed `[AFIR Art. 20(2)(f)]`. Almost every stack
//! generates the two from different systems, and the drift is invisible
//! because nobody ever compares them — a connector retyped from CCS to
//! `CHAdeMO` in one and not the other produces a partner whose app sends drivers
//! to a plug that is not there, while the Mobilithek shows the right one.
//!
//! That is the same argument [`emob_poi`] makes about the price, one field
//! over, so it gets the same answer: this module has no location model. It
//! reads [`emob_poi::site`], which is what the DATEX II publication is built
//! from.
//!
//! # The lengths are the specification's, and they are not advisory
//!
//! OCPI bounds `address` at 45 characters and `city` at 45
//! `[OCPI 2.3.0 §mod_cdrs_cdrlocation_class]`. A German street and house
//! number reach that more often than anyone expects, and the usual handling —
//! truncate and move on — produces a record naming an address that does not
//! exist. It is refused instead.

use emob_core::{CurrentType, PartyId};
use emob_poi::site::{ChargingPoint, Connector, ConnectorType, Site};
use emob_poi::status::PointStatus;
use ocpi_kit::types::{CiString, OcpiString};
use ocpi_kit::v2_3_0::cdrs::CdrLocation;
use ocpi_kit::v2_3_0::locations::{
    Capability, Connector as OcpiSocket, ConnectorFormat, ConnectorType as OcpiConnector, Evse,
    GeoLocation, Location, PowerType, Status,
};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive;

use crate::error::RoamError;

/// The OCPI spelling of a connector.
///
/// The two vocabularies were written from the same IEC standard, so every
/// variant the register carries today has one. `None` is for the variant that
/// arrives later: [`ConnectorType`] is `#[non_exhaustive]`, and a crossing
/// that fell back to the nearest plug would publish a socket that is not
/// there. A refusal is a job for an operator; a wrong plug is a driver at the
/// wrong charger.
#[must_use]
pub fn connector_type(kind: ConnectorType) -> Option<OcpiConnector> {
    Some(match kind {
        ConnectorType::Iec62196T2 => OcpiConnector::Iec62196T2,
        ConnectorType::Iec62196T2Combo => OcpiConnector::Iec62196T2Combo,
        ConnectorType::Iec62196T1 => OcpiConnector::Iec62196T1,
        ConnectorType::Iec62196T1Combo => OcpiConnector::Iec62196T1Combo,
        ConnectorType::Chademo => OcpiConnector::Chademo,
        ConnectorType::DomesticF => OcpiConnector::DomesticF,
        ConnectorType::Cee5 => OcpiConnector::Iec603092Three16,
        _ => return None,
    })
}

/// Whether the point delivers AC or DC, in OCPI's spelling.
///
/// OCPI splits AC by phase count and `emob_poi` does not carry one, so an AC
/// point crosses as three-phase — which is what a European public AC point
/// above 3.7 kW is, and the figure that matters for a driver's decision, the
/// power, is carried exactly beside it.
#[must_use]
pub fn power_type(point: &ChargingPoint) -> PowerType {
    match point.current_type {
        CurrentType::Dc => PowerType::Dc,
        CurrentType::Ac => PowerType::Ac3Phase,
    }
}

/// Whether the plug is a socket the driver brings a cable to, or a cable
/// fixed to the point.
///
/// The IEC 62196-3 combo and `CHAdeMO` interfaces are DC couplers with the
/// cable attached to the charger; every other interface the register carries
/// is a socket.
#[must_use]
pub const fn connector_format(kind: ConnectorType) -> ConnectorFormat {
    match kind {
        ConnectorType::Iec62196T2Combo
        | ConnectorType::Iec62196T1Combo
        | ConnectorType::Chademo => ConnectorFormat::Cable,
        _ => ConnectorFormat::Socket,
    }
}

/// A point's status in OCPI's words `[OCPI 2.3.0 §mod_locations_status_enum]`.
///
/// `occupied` crosses as `CHARGING` — OCPI's "in use", which the driver reads
/// the same way — and the three "no energy" literals of the profile as
/// `INOPERATIVE`, "temporarily unavailable, but not broken".
#[must_use]
pub const fn evse_status(status: PointStatus) -> Status {
    match status {
        PointStatus::Available => Status::Available,
        PointStatus::Blocked => Status::Blocked,
        PointStatus::Charging | PointStatus::Occupied => Status::Charging,
        PointStatus::Faulted | PointStatus::OutOfOrder => Status::OutOfOrder,
        PointStatus::Inoperative | PointStatus::OutOfStock | PointStatus::Unavailable => {
            Status::Inoperative
        }
        PointStatus::Planned => Status::Planned,
        PointStatus::Removed => Status::Removed,
        PointStatus::Reserved => Status::Reserved,
        _ => Status::Unknown,
    }
}

/// What a Location says about one point beside the register: its status now,
/// the tariff that rates it if one may be published, and when either last
/// changed.
#[derive(Debug, Clone)]
pub struct PointState {
    /// What it is doing.
    pub status: PointStatus,
    /// The tariff id it is rated with; `None` when that tariff is not published.
    pub tariff: Option<String>,
    /// When the point, its status or its tariff last changed — what a
    /// partner's `date_from` pull compares.
    pub last_updated: time::OffsetDateTime,
}

/// The OCPI `Location` for one site of the register, with an EVSE per point
/// and its connectors `[OCPI 2.3.0 §mod_locations_location_object]`.
///
/// The same [`Site`] the national access point publication is built from, so
/// the two cannot name different addresses or plugs. A point's EVSE `uid` is
/// its facility id, as in [`cdr_location`], so a session, its record and the
/// Location name one EVSE the same way.
///
/// `max_electric_power` carries the rated power exactly. OCPI also requires a
/// voltage and an amperage, which the register does not hold: they are the
/// nominal values — 230 V line to neutral for AC, 1000 V for DC
/// (IEC 61851-23) — with the amperage rounded up so their product is never
/// below the rated power.
///
/// # Errors
///
/// As [`cdr_location`]: a field over its bound or with a character OCPI does
/// not allow, or a plug OCPI has no name for. Nothing is truncated.
pub fn location(
    operator: &PartyId,
    site: &Site,
    state: impl Fn(&ChargingPoint) -> PointState,
) -> Result<Location, RoamError> {
    let mut latest = time::OffsetDateTime::UNIX_EPOCH;
    let coordinates = coordinates(site, "location.coordinates")?;
    let mut evses = Vec::new();
    for point in site.stations.iter().flat_map(|station| &station.points) {
        let now = state(point);
        let updated = now.last_updated;
        latest = latest.max(updated);
        let mut connectors = Vec::new();
        for (index, connector) in point.connectors.iter().enumerate() {
            let (voltage, amperage) = nominal(point.current_type, connector.max_power_kw);
            let socket = OcpiSocket::builder()
                .id(bounded::<36>("connector.id", &(index + 1).to_string())?)
                .standard(connector_type(connector.kind).ok_or_else(|| {
                    RoamError::UnmappedConnector {
                        kind: connector.kind.as_profile_str().to_owned(),
                    }
                })?)
                .format(connector_format(connector.kind))
                .power_type(power_type(point))
                .max_voltage(voltage)
                .max_amperage(amperage)
                .max_electric_power(watts(connector.max_power_kw))
                .tariff_ids(
                    now.tariff
                        .as_deref()
                        .map(|id| bounded::<36>("connector.tariff_ids", id))
                        .transpose()?
                        .into_iter()
                        .collect::<Vec<_>>(),
                )
                .last_updated(updated)
                .build();
            connectors.push(socket);
        }
        evses.push(
            Evse::builder()
                .uid(bounded::<36>("evse.uid", &point.facility.id)?)
                .evse_id(bounded::<48>("evse.evse_id", &point.evse_id.to_string())?)
                .status(evse_status(now.status))
                .capabilities(vec![
                    Capability::RfidReader,
                    Capability::RemoteStartStopCapable,
                    Capability::Reservable,
                ])
                .connectors(connectors)
                .last_updated(updated)
                .build(),
        );
    }
    let street = format!("{} {}", site.address.street, site.address.house_number);
    Ok(Location::builder()
        .country_code(bounded::<2>(
            "location.country_code",
            operator.country_code(),
        )?)
        .party_id(bounded::<3>("location.party_id", operator.party_id())?)
        .id(bounded::<36>("location.id", &site.facility.id)?)
        .publish(true)
        .name(bounded_ocpi::<255>("location.name", &site.name)?)
        .address(bounded_ocpi::<255>("location.address", &street)?)
        .city(bounded_ocpi::<45>("location.city", &site.address.city)?)
        .postal_code(bounded_ocpi::<10>(
            "location.postal_code",
            &site.address.postcode,
        )?)
        .country(bounded_ocpi::<3>(
            "location.country",
            &alpha3(&site.address.country_code),
        )?)
        .coordinates(coordinates)
        .evses(evses)
        .time_zone(bounded_ocpi::<255>(
            "location.time_zone",
            site.time_zone.name(),
        )?)
        .last_updated(latest)
        .build())
}

/// A site's coordinates as OCPI writes them: five to seven decimals
/// `[OCPI 2.3.0 §mod_locations_geolocation_class]`.
///
/// A register value with fewer decimals is padded — `52.52` and `52.52000`
/// are one number. One with more is refused rather than rounded: seven
/// decimals are a centimetre, and a register that holds more holds something
/// other than a position.
fn coordinates(site: &Site, field: &'static str) -> Result<GeoLocation, RoamError> {
    let written = |value: Decimal| -> Result<String, RoamError> {
        let value = value.normalize();
        if value.scale() > 7 {
            return Err(RoamError::TooLong {
                field,
                len: value.scale() as usize,
                max: 7,
            });
        }
        Ok(format!("{:.*}", (value.scale() as usize).max(5), value))
    };
    GeoLocation::new(
        written(site.coordinates.latitude)?,
        written(site.coordinates.longitude)?,
    )
    .map_err(|source| RoamError::InvalidString { field, source })
}

/// Watts, from kW, as OCPI's integer.
fn watts(kw: Decimal) -> i32 {
    (kw * Decimal::from(1000))
        .ceil()
        .to_i32()
        .unwrap_or(i32::MAX)
}

/// The nominal voltage and the amperage that reaches `kw` at it.
fn nominal(current: CurrentType, kw: Decimal) -> (i32, i32) {
    let (volts, lines) = match current {
        CurrentType::Ac => (230, 3),
        CurrentType::Dc => (1000, 1),
    };
    let amps = (kw * Decimal::from(1000) / Decimal::from(volts * lines))
        .ceil()
        .to_i32()
        .unwrap_or(i32::MAX)
        .max(1);
    (volts, amps)
}

/// The `CdrLocation` for one connector of one point.
///
/// # Errors
///
/// [`RoamError::TooLong`] when a field the register holds does not fit the
/// bound OCPI puts on it, [`RoamError::InvalidString`] when it carries a
/// character OCPI does not allow, and [`RoamError::UnmappedConnector`] for a
/// plug OCPI has no name for. None of the three is repaired: a truncated
/// address names a different building, and the nearest plug is the wrong one.
pub fn cdr_location(
    site: &Site,
    point: &ChargingPoint,
    connector: &Connector,
    connector_index: usize,
) -> Result<CdrLocation, RoamError> {
    let street = format!("{} {}", site.address.street, site.address.house_number);

    Ok(CdrLocation::builder()
        .id(bounded::<36>("cdr_location.id", &site.facility.id)?)
        .name(bounded_ocpi::<255>("cdr_location.name", &site.name)?)
        .address(bounded_ocpi::<45>("cdr_location.address", &street)?)
        .city(bounded_ocpi::<45>("cdr_location.city", &site.address.city)?)
        .postal_code(bounded_ocpi::<10>(
            "cdr_location.postal_code",
            &site.address.postcode,
        )?)
        .country(bounded_ocpi::<3>(
            "cdr_location.country",
            &alpha3(&site.address.country_code),
        )?)
        .coordinates(coordinates(site, "cdr_location.coordinates")?)
        // OCPI's `evse_uid` is the CPO's own handle for the EVSE and its
        // `evse_id` is the public one. `emob_poi` carries the point's facility
        // id for exactly the first purpose — it is what the DATEX publication
        // addresses the point by — so the two documents name the same thing.
        .evse_uid(bounded::<36>("cdr_location.evse_uid", &point.facility.id)?)
        .evse_id(bounded::<48>(
            "cdr_location.evse_id",
            &point.evse_id.to_string(),
        )?)
        // Numbered from 1, as OCPP numbers them and the Location publishes
        // them, so a record names the connector its Location lists.
        .connector_id(bounded::<36>(
            "cdr_location.connector_id",
            &(connector_index + 1).to_string(),
        )?)
        .connector_standard(connector_type(connector.kind).ok_or_else(|| {
            RoamError::UnmappedConnector {
                kind: connector.kind.as_profile_str().to_owned(),
            }
        })?)
        .connector_format(connector_format(connector.kind))
        .connector_power_type(power_type(point))
        .build())
}

/// ISO 3166-1 alpha-3, which OCPI asks for where the register holds alpha-2.
///
/// Only the countries a European charging network is actually operated in are
/// mapped; anything else crosses as it arrived and fails the length bound if
/// it is not three characters, which is a refusal rather than a wrong country.
fn alpha3(alpha2: &str) -> String {
    match alpha2.to_ascii_uppercase().as_str() {
        "DE" => "DEU",
        "AT" => "AUT",
        "CH" => "CHE",
        "NL" => "NLD",
        "BE" => "BEL",
        "FR" => "FRA",
        "LU" => "LUX",
        "DK" => "DNK",
        "PL" => "POL",
        "CZ" => "CZE",
        "IT" => "ITA",
        "ES" => "ESP",
        other => return other.to_owned(),
    }
    .to_owned()
}

/// A case-insensitive string that fits its bound, or a refusal that names it.
pub(crate) fn bounded<const N: usize>(
    field: &'static str,
    value: &str,
) -> Result<CiString<N>, RoamError> {
    CiString::new(value).map_err(|source| length_or_charset::<N>(field, value, source))
}

/// A printable string that fits its bound, or a refusal that names it.
pub(crate) fn bounded_ocpi<const N: usize>(
    field: &'static str,
    value: &str,
) -> Result<OcpiString<N>, RoamError> {
    OcpiString::new(value).map_err(|source| length_or_charset::<N>(field, value, source))
}

/// Tell "too long" from "not printable", because the two have different fixes.
fn length_or_charset<const N: usize>(
    field: &'static str,
    value: &str,
    source: ocpi_kit::types::InvalidString,
) -> RoamError {
    if value.chars().count() > N {
        RoamError::TooLong {
            field,
            len: value.chars().count(),
            max: N,
        }
    } else {
        RoamError::InvalidString { field, source }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_poi::site::{Address, Coordinates, Facility};
    use emob_poi::status::Lifecycle;
    use rust_decimal::Decimal;
    use rust_decimal::prelude::FromStr;

    fn site() -> Site {
        Site {
            facility: Facility::new("site-1"),
            name: "Autohof Nord".to_owned(),
            coordinates: Coordinates {
                latitude: Decimal::from_str("52.520008").unwrap(),
                longitude: Decimal::from_str("13.404954").unwrap(),
            },
            address: Address {
                street: "Kurfürstendamm".to_owned(),
                house_number: "12".to_owned(),
                postcode: "10719".to_owned(),
                city: "Berlin".to_owned(),
                country_code: "DE".to_owned(),
            },
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            stations: Vec::new(),
        }
    }

    fn point() -> ChargingPoint {
        let mut point = ChargingPoint::new(
            Facility::new("evse-1"),
            "DE*ABC*E840*6487".parse().unwrap(),
            Connector::new(ConnectorType::Iec62196T2Combo, Decimal::from(150)),
        );
        point.lifecycle = Lifecycle::Operating;
        point
    }

    #[test]
    fn the_location_a_partner_reads_is_the_one_the_feed_publishes() {
        let point = point();
        let location = cdr_location(&site(), &point, &point.connectors[0], 0).unwrap();

        assert_eq!(location.evse_id.as_str(), "DE*ABC*E840*6487");
        assert_eq!(location.evse_uid.as_str(), "evse-1");
        assert_eq!(location.city.as_str(), "Berlin");
        assert_eq!(location.country.as_str(), "DEU");
        assert_eq!(location.connector_standard, OcpiConnector::Iec62196T2Combo);
        assert_eq!(location.connector_power_type, PowerType::Dc);
        assert_eq!(location.coordinates.latitude.as_str(), "52.520008");
    }

    #[test]
    fn an_address_that_does_not_fit_is_refused_rather_than_truncated() {
        // 45 characters is not a generous bound for a German street.
        let mut long = site();
        long.address.street = "Straße des Siebzehnten Juni am Großen Stern".to_owned();
        long.address.house_number = "135a".to_owned();

        let point = point();
        let err = cdr_location(&long, &point, &point.connectors[0], 0).unwrap_err();
        assert!(
            matches!(
                err,
                RoamError::TooLong {
                    field: "cdr_location.address",
                    max: 45,
                    ..
                }
            ),
            "a truncated address names a different building: {err}"
        );
    }

    fn operator() -> PartyId {
        PartyId::new("DE", "EMB").unwrap()
    }

    /// A site with two points, one DC and one AC, as the register groups
    /// stations sharing a location id.
    fn two_point_site() -> Site {
        let mut site = site();
        let mut ac = ChargingPoint::new(
            Facility::new("DE*EMB*E0002"),
            "DE*EMB*E0002".parse().unwrap(),
            Connector::new(ConnectorType::Iec62196T2, Decimal::from(22)),
        );
        ac.current_type = CurrentType::Ac;
        let mut dc = point();
        dc.facility = Facility::new("DE*EMB*E0001");
        dc.evse_id = "DE*EMB*E0001".parse().unwrap();
        site.stations = vec![
            emob_poi::site::Station::new(Facility::new("CP-1"), operator(), vec![dc]),
            emob_poi::site::Station::new(Facility::new("CP-2"), operator(), vec![ac]),
        ];
        site
    }

    #[test]
    fn two_stations_at_one_site_are_one_location_with_two_evses() {
        let at = time::macros::datetime!(2026-12-04 10:00 UTC);
        let location = location(&operator(), &two_point_site(), |point| PointState {
            status: if point.current_type == CurrentType::Dc {
                PointStatus::Occupied
            } else {
                PointStatus::Available
            },
            tariff: Some("ad-hoc".to_owned()),
            last_updated: at,
        })
        .unwrap();
        assert_eq!(location.id.as_str(), "site-1");
        assert_eq!(location.address.as_str(), "Kurfürstendamm 12");
        assert_eq!(location.country.as_str(), "DEU");
        assert_eq!(location.time_zone.as_str(), "Europe/Berlin");
        assert_eq!(location.evses.len(), 2);
        let dc = &location.evses[0];
        assert_eq!(dc.uid.as_str(), "DE*EMB*E0001");
        assert_eq!(dc.status, Status::Charging, "occupied is OCPI's in use");
        let plug = &dc.connectors[0];
        assert_eq!(
            plug.format,
            ConnectorFormat::Cable,
            "a CCS coupler is tethered"
        );
        assert_eq!(plug.max_electric_power, Some(150_000));
        assert!(plug.max_voltage * plug.max_amperage >= 150_000);
        assert_eq!(plug.tariff_ids[0].as_str(), "ad-hoc");
        let ac = &location.evses[1];
        assert_eq!(ac.status, Status::Available);
        assert_eq!(ac.connectors[0].format, ConnectorFormat::Socket);
        assert_eq!(ac.connectors[0].power_type, PowerType::Ac3Phase);
        assert!(
            i64::from(ac.connectors[0].max_voltage) * 3 * i64::from(ac.connectors[0].max_amperage)
                >= 22_000
        );
    }

    #[test]
    fn a_location_names_no_tariff_it_may_not_publish_and_refuses_a_long_city() {
        let at = time::macros::datetime!(2026-12-04 10:00 UTC);
        let unpriced = location(&operator(), &two_point_site(), |_| PointState {
            status: PointStatus::Unknown,
            tariff: None,
            last_updated: at,
        })
        .unwrap();
        assert!(unpriced.evses[0].connectors[0].tariff_ids.is_empty());
        assert_eq!(unpriced.evses[0].status, Status::Unknown);

        let mut far = two_point_site();
        far.address.city = "Hellenthal-Udenbreth-Hollerath-Rocherath-Wahlerscheid".to_owned();
        let err = location(&operator(), &far, |_| PointState {
            status: PointStatus::Available,
            tariff: None,
            last_updated: at,
        })
        .unwrap_err();
        assert!(
            matches!(
                err,
                RoamError::TooLong {
                    field: "location.city",
                    max: 45,
                    ..
                }
            ),
            "{err}"
        );
    }

    #[test]
    fn coordinates_cross_with_five_to_seven_decimals_and_no_more() {
        let mut short = site();
        short.coordinates.latitude = Decimal::from_str("52.52").unwrap();
        short.coordinates.longitude = Decimal::from_str("13.4").unwrap();
        let point = point();
        let crossed = cdr_location(&short, &point, &point.connectors[0], 0).unwrap();
        assert_eq!(crossed.coordinates.latitude.as_str(), "52.52000");
        assert_eq!(crossed.coordinates.longitude.as_str(), "13.40000");
        let mut fine = site();
        fine.coordinates.latitude = Decimal::from_str("52.123456789").unwrap();
        assert!(matches!(
            cdr_location(&fine, &point, &point.connectors[0], 0),
            Err(RoamError::TooLong {
                field: "cdr_location.coordinates",
                max: 7,
                ..
            })
        ));
    }

    #[test]
    fn an_ac_point_crosses_as_three_phase_and_keeps_its_exact_power() {
        let mut ac = point();
        ac.current_type = CurrentType::Ac;
        ac.connectors = vec![Connector::new(ConnectorType::Iec62196T2, Decimal::from(22))];
        assert_eq!(power_type(&ac), PowerType::Ac3Phase);
    }
}
