//! `EnergyInfrastructureStatusPublication` — the dynamic half of the feed: operational
//! status, availability, and the ad-hoc price `[AFIR Art. 20(2)(f)]`.
//!
//! Every object in it is a reference (`targetClass`, `idG`, `versionG`) into the table
//! publication. A consumer silently drops a status for an object, or a version, the table
//! never published; [`crate::feed`] checks for that.

use datex2::v3::afir_energy_infrastructure::{
    self as aegi, AnyRefillPointStatus, EnergyInfrastructureSiteStatus,
    EnergyInfrastructureStationStatus, EnergyInfrastructureStatusPublication,
};
use datex2::v3::common::{Reference, VersionedReference};
use datex2::v3::message_container::MessageContainer;
use datex2::v3::{Publication, json};

use super::table::{InformationStatus, Publisher, header};
use super::wire::date_time;
use crate::rate::Price;
use crate::site::Facility;
use crate::status::Report;

/// One point's live state, and its price if that changed too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PointUpdate {
    /// Which site the point is on.
    pub site: Facility,
    /// Which station it belongs to.
    pub station: Facility,
    /// The point itself.
    pub point: Facility,
    /// What it is doing, checked against the register.
    pub report: Report,
    /// When the source last changed the reported facts.
    pub changed_at: time::OffsetDateTime,
    /// A price change, when there is one. It addresses the rate by the `idG` the table
    /// gave it, so the table need not be published again.
    pub price: Option<PriceUpdate>,
}

/// A price change, addressed to a rate the table already published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceUpdate {
    /// The `idG` of the rate in the table publication.
    pub rate_id: String,
    /// Every component of the referenced rate, including units and conditions.
    pub prices: Vec<Price>,
    /// Effective time of the price change.
    pub changed_at: time::OffsetDateTime,
}

/// A complete replacement or the changes since an acknowledged delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    /// Every registered public point.
    Snapshot,
    /// Only changed points or prices.
    Delta,
}

/// The dynamic publication: a status publication in the message container the
/// Mobilithek expects, marked as a complete snapshot (`snapshotPush`) by
/// `datex2`'s own `snapshot`.
#[derive(Debug, Clone)]
pub struct StatusPublication {
    container: MessageContainer,
}

/// A versioned reference into the table publication. `datex2` writes the
/// `targetClass` the profile asks for beside it.
fn reference(facility: &Facility) -> VersionedReference {
    VersionedReference {
        id: Some(facility.id.clone()),
        version: Some(facility.version.to_string()),
    }
}

fn id_of(reference: Option<&VersionedReference>) -> Option<&str> {
    reference.and_then(|reference| reference.id.as_deref())
}

/// Build the dynamic publication for a set of point updates.
///
/// The updates are grouped into the site → station → point nesting the profile requires,
/// in the order they arrive. `table` is the table publication the references point into;
/// [`crate::feed::check`] checks them.
#[must_use]
pub fn publication(
    delivery: Delivery,
    publisher: &Publisher,
    status: InformationStatus,
    table: &Facility,
    updates: &[PointUpdate],
    published_at: time::OffsetDateTime,
) -> StatusPublication {
    let now = date_time(published_at);

    // Group without reordering: a status feed is read in order, and a producer
    // that sorts its own points makes every diff against the previous message
    // look like a change.
    let mut sites: Vec<EnergyInfrastructureSiteStatus> = Vec::new();
    for update in updates {
        let at_site = sites
            .iter()
            .position(|existing| id_of(existing.reference.as_deref()) == Some(&update.site.id))
            .unwrap_or_else(|| {
                sites.push(EnergyInfrastructureSiteStatus {
                    reference: Some(Box::new(reference(&update.site))),
                    last_updated: Some(now),
                    ..EnergyInfrastructureSiteStatus::default()
                });
                sites.len() - 1
            });
        let stations = &mut sites[at_site].energy_infrastructure_station_status;

        let at_station = stations
            .iter()
            .position(|existing| id_of(existing.reference.as_deref()) == Some(&update.station.id))
            .unwrap_or_else(|| {
                stations.push(EnergyInfrastructureStationStatus {
                    reference: Some(Box::new(reference(&update.station))),
                    last_updated: Some(now),
                    ..EnergyInfrastructureStationStatus::default()
                });
                stations.len() - 1
            });

        stations[at_station].refill_point_status.push(
            AnyRefillPointStatus::ElectricChargingPointStatus(Box::new(
                aegi::ElectricChargingPointStatus {
                    reference: Some(Box::new(reference(&update.point))),
                    last_updated: Some(date_time(update.changed_at)),
                    status: Some(super::point_status(update.report.status())),
                    energy_rate_update: update
                        .price
                        .iter()
                        .map(|price| aegi::EnergyRateUpdate {
                            last_updated: Some(date_time(price.changed_at)),
                            energy_rate_reference: Some(Box::new(Reference {
                                id: Some(price.rate_id.clone()),
                            })),
                            energy_price: price.prices.iter().map(super::table::price_of).collect(),
                            ..aegi::EnergyRateUpdate::default()
                        })
                        .collect(),
                    ..aegi::ElectricChargingPointStatus::default()
                },
            )),
        );
    }

    let publication = EnergyInfrastructureStatusPublication {
        lang: Some(publisher.language.clone()),
        publication_time: Some(now),
        publication_creator: Some(Box::new(publisher.creator())),
        header_information: Some(Box::new(header(status))),
        table_reference: vec![reference(table)],
        energy_infrastructure_site_status: sites,
        ..EnergyInfrastructureStatusPublication::default()
    };
    let payload = Publication::AfirEnergyInfrastructureStatus(Box::new(publication));
    StatusPublication {
        container: match delivery {
            Delivery::Snapshot => json::mobilithek::snapshot(payload, now),
            Delivery::Delta => json::mobilithek::delta(payload, now),
        },
    }
}

impl StatusPublication {
    /// The publication as the JSON the national access point ingests.
    ///
    /// # Errors
    ///
    /// [`datex2::Error`], naming the member and the rule, for anything the
    /// profile's schemas would reject.
    pub fn to_json(&self) -> Result<String, datex2::Error> {
        json::mobilithek::to_string(&self.container)
    }
}
