//! The table and the status publication, checked against each other.
//!
//! Every object in a DATEX II status message is a reference (`targetClass`, `idG`,
//! `versionG`) into a table publication that was sent separately. A consumer silently
//! drops a reference it cannot resolve: no HTTP status and no schema validation says that
//! the point has left the map.
//!
//! [`Feed`] builds both publications from one inventory. [`check`] finds the disagreement
//! when another system exports the table.

use crate::datex::status::PointUpdate;
use crate::datex::table::{InformationStatus, Published, Publisher};
use crate::datex::{StatusPublication, TablePublication, status, table};
use crate::error::{PoiError, Result};
use crate::rate::Rate;
use crate::site::{ChargingPoint, Facility, Site};

/// One operator's published infrastructure. Both publications are built from it, so a
/// status addresses facilities at the versions the table publishes.
pub struct Feed<'a> {
    /// Who publishes, and under what national identifier.
    pub publisher: Publisher,
    /// Whether this describes reality.
    pub information_status: InformationStatus,
    /// The table's own identity, which the status publication references.
    pub table: Facility,
    /// A name for the table, when the operator groups its estate.
    pub table_name: Option<String>,
    /// The infrastructure.
    pub sites: Vec<Site>,
    /// The published rate for a point, when it has one.
    ///
    /// A closure, not a field on the point, because the same point may be published under
    /// different rates to different access points.
    pub rate_for: &'a dyn Fn(&ChargingPoint) -> Option<Rate>,
}

impl Feed<'_> {
    /// Every station's power claim checked against the points it holds, and every
    /// published price checked against the clock the site runs on.
    ///
    /// # Errors
    ///
    /// Whatever [`crate::site::Station::check`] objects to,
    /// [`PoiError::RateZoneIsNotTheSites`] for a price written in another zone than the
    /// site's, and [`PoiError::AmountNotInCents`] for a price the profile cannot state.
    pub fn check(&self) -> Result<()> {
        self.sites.iter().try_for_each(Site::check)?;
        for site in &self.sites {
            for point in site.points() {
                let Some(rate) = (self.rate_for)(point) else {
                    continue;
                };
                if rate.time_zone != site.time_zone.name() {
                    return Err(PoiError::RateZoneIsNotTheSites {
                        rate: rate.id,
                        rate_zone: rate.time_zone,
                        site: site.facility.id.clone(),
                        site_zone: site.time_zone.to_string(),
                    });
                }
                rate.in_cents()?;
            }
        }
        Ok(())
    }

    /// The static publication `[AFIR Art. 20(2)(a)–(b)]`.
    ///
    /// # Errors
    ///
    /// As [`Feed::check`].
    pub fn table(&self, published_at: time::OffsetDateTime) -> Result<TablePublication> {
        self.check()?;
        Ok(table::publication(
            &self.publisher,
            self.information_status,
            &self.table,
            self.table_name.as_deref(),
            &self.sites,
            published_at,
            self.rate_for,
        ))
    }

    /// The dynamic publication `[AFIR Art. 20(2)(f)]`.
    ///
    /// `accepted` is what the national access point has: the [`Published`] manifest of
    /// the table publication it took. An update has to resolve against both inventories:
    ///
    /// * `self.sites` says whether the operator runs this point, at this version, in a
    ///   state the register `[LSV26 §5(3)]` allows it to be reported in;
    /// * `accepted` says whether the consumer has an object to attach the message to.
    ///
    /// They differ whenever the estate has changed since the last table.
    ///
    /// # Errors
    ///
    /// [`PoiError::FacilityNotPublished`] or [`PoiError::VersionNotPublished`] when this
    /// feed's own inventory does not carry what an update addresses at that version;
    /// [`PoiError::NotInAcceptedTable`] or [`PoiError::RateNotInAcceptedTable`] when the
    /// accepted table does not; and [`PoiError::AmountNotInCents`] for a new price the
    /// profile cannot state.
    pub fn status(
        &self,
        accepted: &Published,
        delivery: crate::datex::Delivery,
        updates: &[PointUpdate],
        published_at: time::OffsetDateTime,
    ) -> Result<StatusPublication> {
        check(&self.sites, updates)?;
        resolves(accepted, updates)?;
        for price in updates.iter().filter_map(|update| update.price.as_ref()) {
            for component in &price.prices {
                cents(&price.rate_id, "energyPrice", component.value)?;
            }
        }
        Ok(status::publication(
            delivery,
            &self.publisher,
            self.information_status,
            &self.table,
            updates,
            published_at,
        ))
    }
}

impl Rate {
    /// Whether the profile can state every amount on this rate.
    ///
    /// [`Feed::check`] refuses the whole table over one rate that fails this,
    /// so a publisher asks first and leaves that point's price out.
    ///
    /// # Errors
    ///
    /// [`PoiError::AmountNotInCents`] naming the first amount with a fraction
    /// of a cent.
    pub fn in_cents(&self) -> Result<()> {
        for price in &self.prices {
            cents(&self.id, "energyPrice", price.value)?;
        }
        if let Some(fee) = self.minimum_delivery_fee {
            cents(&self.id, "minimumDeliveryFee", fee)?;
        }
        if let Some(fee) = self.maximum_delivery_fee {
            cents(&self.id, "maximumDeliveryFee", fee)?;
        }
        Ok(())
    }
}

fn cents(rate: &str, field: &'static str, amount: rust_decimal::Decimal) -> Result<()> {
    if crate::datex::wire::in_cents(amount) {
        return Ok(());
    }
    Err(PoiError::AmountNotInCents {
        rate: rate.to_owned(),
        field,
        amount,
    })
}

/// Check that every status update resolves against the table the access point accepted.
/// [`check`] asks the operator's own inventory instead.
///
/// # Errors
///
/// [`PoiError::NotInAcceptedTable`] for a facility reference the accepted table cannot
/// resolve, and [`PoiError::RateNotInAcceptedTable`] for a price update addressed to a
/// rate it never named.
pub fn resolves(accepted: &Published, updates: &[PointUpdate]) -> Result<()> {
    for update in updates {
        for facility in [&update.site, &update.station, &update.point] {
            let published = accepted.version_of(&facility.id);
            if published != Some(facility.version.to_string().as_str()) {
                return Err(PoiError::NotInAcceptedTable {
                    facility: facility.id.clone(),
                    referenced: facility.version.to_string(),
                    accepted: published.map(ToOwned::to_owned),
                });
            }
        }
        // A price change is addressed to a rate the table already named, by the
        // `idG` it gave out. Nothing else in this crate checks that name, and
        // an unresolvable one is the same silence as an unresolvable version.
        if let Some(price) = &update.price
            && !accepted.carries_rate(&price.rate_id)
        {
            return Err(PoiError::RateNotInAcceptedTable {
                rate_id: price.rate_id.clone(),
            });
        }
    }
    Ok(())
}

/// Check that every status update resolves against a published inventory.
///
/// # Errors
///
/// [`PoiError::FacilityNotPublished`] when a reference names something absent, and
/// [`PoiError::VersionNotPublished`] when it names the right object at the wrong version.
pub fn check(sites: &[Site], updates: &[PointUpdate]) -> Result<()> {
    for update in updates {
        let site = sites
            .iter()
            .find(|site| site.facility.id == update.site.id)
            .ok_or_else(|| PoiError::FacilityNotPublished {
                facility: update.site.id.clone(),
            })?;
        agree(&site.facility, &update.site)?;

        let station = site
            .stations
            .iter()
            .find(|station| station.facility.id == update.station.id)
            .ok_or_else(|| PoiError::FacilityNotPublished {
                facility: update.station.id.clone(),
            })?;
        agree(&station.facility, &update.station)?;

        let point = station
            .points
            .iter()
            .find(|point| point.facility.id == update.point.id)
            .ok_or_else(|| PoiError::FacilityNotPublished {
                facility: update.point.id.clone(),
            })?;
        agree(&point.facility, &update.point)?;

        // `ChargingPoint::report` checked the status against the caller's point. Check it
        // against the published one too, which may come from another inventory.
        point.report(update.report.status())?;
    }
    Ok(())
}

/// Two references to the same object must agree about its version.
fn agree(published: &Facility, referenced: &Facility) -> Result<()> {
    if published.version == referenced.version {
        return Ok(());
    }
    Err(PoiError::VersionNotPublished {
        facility: published.id.clone(),
        referenced: referenced.version.to_string(),
        published: published.version.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site::{Address, ChargingPoint, Connector, ConnectorType, Coordinates, Station};
    use crate::status::{Lifecycle, PointStatus};
    use emob_core::{EvseId, PartyId};
    use rust_decimal::Decimal;

    fn inventory() -> Vec<Site> {
        let point = ChargingPoint::new(
            Facility::new("point"),
            EvseId::parse("DE*ABC*E00001").unwrap(),
            Connector::new(ConnectorType::Iec62196T2Combo, Decimal::from(150)),
        );
        vec![Site::new(
            Facility::new("site"),
            "Musterstadt Nord",
            Coordinates {
                latitude: Decimal::from_str_exact("50.779599").unwrap(),
                longitude: Decimal::from_str_exact("6.104507").unwrap(),
            },
            Address::default(),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![Station::new(
                Facility::new("station"),
                PartyId::new("DE", "ABC").unwrap(),
                vec![point],
            )],
        )]
    }

    fn update(point: Facility) -> PointUpdate {
        // Through the published point, which is the only constructor.
        let sites = inventory();
        let published = &sites[0].stations[0].points[0];
        PointUpdate {
            site: Facility::new("site"),
            station: Facility::new("station"),
            point,
            changed_at: time::OffsetDateTime::UNIX_EPOCH,
            report: published
                .report(PointStatus::Available)
                .expect("an operating point may report `available`"),
            price: None,
        }
    }

    #[test]
    fn a_status_for_a_version_the_table_never_published_is_an_error_and_not_a_silence() {
        // The table publishes version 1 and the status job addresses version 2, so every
        // consumer would drop the message.
        let refused = check(
            &inventory(),
            &[update(Facility::new("point").at_version(2))],
        );
        assert!(matches!(refused, Err(PoiError::VersionNotPublished { .. })));
    }

    #[test]
    fn a_status_for_a_point_the_table_does_not_carry_is_an_error() {
        let refused = check(&inventory(), &[update(Facility::new("some-other-point"))]);
        assert!(matches!(
            refused,
            Err(PoiError::FacilityNotPublished { .. })
        ));
    }

    #[test]
    fn a_matching_reference_resolves() {
        assert!(check(&inventory(), &[update(Facility::new("point"))]).is_ok());
    }

    #[test]
    fn an_update_built_against_a_stale_inventory_still_cannot_contradict_the_register() {
        // The update was built when the point was operating. By the time it is
        // published the register says the point is gone — and the feed says
        // `available`.
        let mut sites = inventory();
        sites[0].stations[0].points[0].lifecycle = Lifecycle::Decommissioned;

        let refused = check(&sites, &[update(Facility::new("point"))]);
        assert!(matches!(
            refused,
            Err(PoiError::StatusContradictsRegister { .. })
        ));
    }

    #[test]
    fn a_price_published_on_a_clock_the_site_does_not_run_on_is_refused() {
        use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};

        let lisbon = Tariff::simple(
            "t".parse().unwrap(),
            emob_core::Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Lisbon").unwrap(),
            vec![PriceComponent::new(
                Dimension::Energy,
                Decimal::from_str_exact("0.49").unwrap(),
            )],
        );
        let (rate, _) = crate::rate::publish(&lisbon, "r-1");
        let sites = inventory(); // Europe/Berlin

        let feed = Feed {
            publisher: Publisher {
                country: "de".to_owned(),
                national_identifier: "DE-NAP".to_owned(),
                language: "de".to_owned(),
            },
            information_status: InformationStatus::Real,
            table: Facility::new("table"),
            table_name: None,
            sites,
            rate_for: &|_| Some(rate.clone()),
        };

        let refused = feed.check().unwrap_err();
        assert!(
            matches!(refused, PoiError::RateZoneIsNotTheSites { .. }),
            "{refused}"
        );
        assert!(refused.to_string().contains("Europe/Lisbon"));
        assert!(refused.to_string().contains("Europe/Berlin"));
    }

    #[test]
    fn a_price_with_a_fraction_of_a_cent_is_not_published_rounded() {
        use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};

        // `0.589` a kWh is a lawful tariff. The profile's `AmountOfMoney` has
        // two places after the point, so the feed can state `0.58` or `0.59`
        // and the operator charges neither.
        let tariff = Tariff::simple(
            "t".parse().unwrap(),
            emob_core::Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(
                Dimension::Energy,
                Decimal::from_str_exact("0.589").unwrap(),
            )],
        );
        let (rate, _) = crate::rate::publish(&tariff, "r-1");
        let feed = Feed {
            publisher: Publisher {
                country: "DE".to_owned(),
                national_identifier: "DE-NAP".to_owned(),
                language: "de".to_owned(),
            },
            information_status: InformationStatus::Real,
            table: Facility::new("table"),
            table_name: None,
            sites: inventory(),
            rate_for: &|_| Some(rate.clone()),
        };

        let refused = feed
            .table(time::macros::datetime!(2026-04-14 12:00 UTC))
            .unwrap_err();
        assert!(
            matches!(
                &refused,
                PoiError::AmountNotInCents { rate, field: "energyPrice", .. } if rate == "r-1"
            ),
            "{refused}"
        );
        assert!(refused.to_string().contains("0.589"), "{refused}");
    }
}
