//! Checked against the Mobilithek's own published reference instances.
//!
//! `[DATEX-II-Profil]` ships one example document per publication. `TABLE_PATHS` and
//! `STATUS_PATHS` are the complete set of JSON paths in
//! `EnergyInfrastructureTablePublication_rev2.json` and
//! `EnergyInfrastructureStatusPublication_rev2.json`, with array indices collapsed to
//! `[]`. **Every path this crate emits has to be one of them**, which finds a misspelled
//! key or a wrong nesting. The converse is not asserted: the examples carry more than
//! AFIR requires.
//!
//! The examples do not use every attribute. [`ATTESTED_BY_DICTIONARY`] lists those this
//! crate writes and only
//! `Dictionary_DATEX_II_Profil_EnergyInfrastructureTable_01-00-00.pdf` attests.
//!
//! Retrieval: <https://github.com/MobilithekDE/AFIR-DATEX-II-Recharging-Profil>,
//! `Releases/Version 01-00-00/Schema und Beispiele`, revision 2 of 10.04.2026.

use std::collections::BTreeSet;

use emob_core::{AdHocPayment, Currency, EvseId, PartyId, V2gCommunication};
use emob_poi::datex::{InformationStatus, PointUpdate, Publisher};
use emob_poi::feed::Feed;
use emob_poi::rate;
use emob_poi::site::{
    Address, ChargingPoint, Connector, ConnectorType, Coordinates, Facility, Site, Station,
};
use emob_poi::status::PointStatus;
use emob_tariff::{Dimension, PriceComponent, PriceLimit, Tariff, TariffKind, TaxIncluded};
use rust_decimal::Decimal;

include!("profile/reference_paths.rs");

/// Attributes the dictionary defines and the example instance does not use. Each is
/// `0..1` or `0..*` on a class the instance does populate.
///
/// | Attribute | Class | Multiplicity |
/// |---|---|---|
/// | `name` | `FacilityObject` | `0..1` `Common.MultilingualString` |
/// | `taxIncluded` | `EnergyPrice` | `0..1` `Common.Boolean` |
/// | `taxRate` | `EnergyPrice` | `0..1` `Common.Percentage` |
/// | `additionalInformation` | `EnergyPrice` | `0..1` `Common.MultilingualString` |
/// | `maximumDeliveryFee` | `EnergyRate` | `0..1` `AfirFacilities.AmountOfMoney` |
/// | `combinationWithParkingFee` | `EnergyRate` | `0..1` `Common.Boolean` |
/// | `timeZone` | `FacilityLocation` | `0..1` `AfirFacilities.TimeZone` |
const ATTESTED_BY_DICTIONARY: &[&str] = &[
    "/name",
    "/name/values",
    "/name/values[]/lang",
    "/name/values[]/value",
    "/energyPrice[]/taxIncluded",
    "/energyPrice[]/taxRate",
    "/energyPrice[]/additionalInformation",
    "/energyPrice[]/additionalInformation/values",
    "/energyPrice[]/additionalInformation/values[]/lang",
    "/energyPrice[]/additionalInformation/values[]/value",
    "/energyRate[]/maximumDeliveryFee",
    "/energyRate[]/minimumDeliveryFee",
    "/energyRate[]/combinationWithParkingFee",
    // A tiered tariff's bands. The instance has `timeBasedApplicability/fromMinute`; the
    // release's JSON Schema `DATEXII_3_AfirEnergyInfrastructure.json` declares the rest,
    // both applicabilities with two `NonNegativeInteger` bounds each.
    "/energyPrice[]/energyBasedApplicability",
    "/energyPrice[]/energyBasedApplicability/fromKWh",
    "/energyPrice[]/energyBasedApplicability/toKWh",
    "/energyPrice[]/timeBasedApplicability",
    "/energyPrice[]/timeBasedApplicability/fromMinute",
    "/energyPrice[]/timeBasedApplicability/toMinute",
    // The site's zone. The instance carries `timeZone` on the station's
    // `FacilityLocation`; `DATEXII_3_LocationExtension.json` declares it on the class, so
    // the site's has it too.
    "/locAreaLocation/locLocationExtensionG/FacilityLocation/timeZone",
];

/// Whether a path is one the dictionary attests where the instance is silent.
fn attested(path: &str) -> bool {
    ATTESTED_BY_DICTIONARY
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

fn dec(value: &str) -> Decimal {
    Decimal::from_str_exact(value).expect("a decimal literal")
}

/// Every JSON path in a document, with array indices collapsed to `[]`.
fn paths(value: &serde_json::Value) -> BTreeSet<String> {
    fn walk(value: &serde_json::Value, at: &str, out: &mut BTreeSet<String>) {
        match value {
            serde_json::Value::Object(map) => {
                for (key, child) in map {
                    let path = format!("{at}/{key}");
                    out.insert(path.clone());
                    walk(child, &path, out);
                }
            }
            serde_json::Value::Array(items) => {
                let path = format!("{at}[]");
                for child in items {
                    walk(child, &path, out);
                }
            }
            _ => {}
        }
    }
    let mut out = BTreeSet::new();
    walk(value, "", &mut out);
    out
}

/// A tariff exercising every price shape the crate can publish.
fn tariff() -> Tariff {
    Tariff {
        id: "ad-hoc".parse().expect("a tariff id"),
        currency: Currency::EUR,
        kind: TariffKind::AdHoc,
        time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        tax_included: TaxIncluded::Yes,
        elements: vec![emob_tariff::TariffElement::unrestricted(vec![
            PriceComponent {
                dimension: Dimension::Energy,
                price: dec("0.49"),
                vat: Some(dec("19")),
                step_size: 1,
            },
            PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
        ])],
        min_price: None,
        max_price: Some(PriceLimit::gross(dec("100.00"))),
        valid_from: Some(time::macros::datetime!(2026-01-01 00:00 UTC)),
        valid_until: None,
        feed_back: None,
    }
}

fn site() -> Site {
    let fast = ChargingPoint {
        v2g: V2gCommunication::both_generations(),
        ..ChargingPoint::new(
            Facility::new("21F02723-POINT-1"),
            EvseId::parse("DE*ABC*E00001").expect("an EVSE id"),
            Connector::new(ConnectorType::Iec62196T2Combo, dec("150")),
        )
    };
    let slow = ChargingPoint {
        ad_hoc_payment: AdHocPayment::QrCode,
        ..ChargingPoint::new(
            Facility::new("21F02723-POINT-2"),
            EvseId::parse("DE*ABC*E00002").expect("an EVSE id"),
            Connector::new(ConnectorType::Iec62196T2, dec("22")),
        )
    };

    Site::new(
        Facility::new("21F02723-SITE"),
        "Musterstadt Nord",
        Coordinates {
            latitude: dec("50.779599"),
            longitude: dec("6.104507"),
        },
        Address {
            street: "Hauptstraße".to_owned(),
            house_number: "12".to_owned(),
            postcode: "55555".to_owned(),
            city: "Musterstadt".to_owned(),
            country_code: "DE".to_owned(),
        },
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        vec![Station::new(
            Facility::new("21F02723-STATION"),
            PartyId::new("DE", "ABC").expect("a party id"),
            vec![fast, slow],
        )],
    )
}

fn feed_of(sites: Vec<Site>, rate: rate::Rate) -> (Feed<'static>, rate::Rate) {
    let published = rate.clone();
    (
        Feed {
            publisher: Publisher {
                country: "DE".to_owned(),
                national_identifier: "DE-NAP-OrganisationXY".to_owned(),
                language: "de".to_owned(),
            },
            information_status: InformationStatus::Test,
            table: Facility::new("2474A514-TABLE").at_version(2),
            table_name: Some("Region Nord".to_owned()),
            sites,
            rate_for: Box::leak(Box::new(move |_: &ChargingPoint| Some(rate.clone()))),
        },
        published,
    )
}

#[test]
fn every_path_the_table_publication_emits_is_one_the_reference_instance_contains() {
    let (published_rate, _) = rate::publish(&tariff(), "74034E3E-RATE");
    let (feed, _) = feed_of(vec![site()], published_rate);

    let json = feed
        .table(time::macros::datetime!(2026-04-14 12:00 UTC))
        .expect("a consistent feed")
        .to_json()
        .expect("serialisable");
    let emitted = paths(&serde_json::from_str(&json).expect("valid JSON"));

    let reference: BTreeSet<&str> = TABLE_PATHS.iter().copied().collect();
    let unknown: Vec<&String> = emitted
        .iter()
        .filter(|path| !reference.contains(path.as_str()) && !attested(path))
        .collect();

    assert!(
        unknown.is_empty(),
        "these paths are neither in the Mobilithek's reference instance nor \
         attested by its dictionary: {unknown:#?}"
    );
    assert!(
        emitted.len() > 40,
        "a feed this small would not be evidence of anything: {}",
        emitted.len()
    );
}

#[test]
fn a_tiered_tariff_publishes_the_band_each_price_applies_in() {
    // A price published without its condition reads as unconditional, so the bands are
    // published, narrowed to whole units.
    let tiered = Tariff {
        elements: vec![
            emob_tariff::TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                restrictions: emob_tariff::Restrictions {
                    max_kwh: Some(dec("10")),
                    ..emob_tariff::Restrictions::default()
                },
            },
            emob_tariff::TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.59"))],
                restrictions: emob_tariff::Restrictions {
                    min_kwh: Some(dec("10.5")),
                    min_duration_s: Some(1800),
                    ..emob_tariff::Restrictions::default()
                },
            },
        ],
        ..tariff()
    };

    let (published, notes) = rate::publish(&tiered, "74034E3E-RATE");
    assert_eq!(published.prices.len(), 2);
    assert_eq!(
        published.prices[0].energy_applicability,
        Some(rate::EnergyApplicability {
            from_kwh: None,
            to_kwh: Some(10),
        })
    );
    // 10.5 kWh has no integer spelling. `fromKWh: 10` would claim the 0.59
    // price applies over [10, 10.5), where it does not — so the bound moves the
    // other way and the note carries the figure that moved.
    assert_eq!(
        published.prices[1].energy_applicability,
        Some(rate::EnergyApplicability {
            from_kwh: Some(11),
            to_kwh: None,
        })
    );
    assert_eq!(
        published.prices[1].time_applicability,
        Some(rate::TimeApplicability {
            from_minute: Some(30),
            to_minute: None,
        })
    );
    assert!(
        notes.iter().any(|note| matches!(
            note,
            rate::RateNote::BoundNarrowedToWholeUnits {
                field: "fromKWh",
                published: 11,
                ..
            }
        )),
        "{notes:#?}"
    );

    // …and the paths it emits are paths the profile defines.
    let (feed, _) = feed_of(vec![site()], published);
    let json = feed
        .table(time::macros::datetime!(2026-04-14 12:00 UTC))
        .expect("a consistent feed")
        .to_json()
        .expect("serialisable");
    let emitted = paths(&serde_json::from_str(&json).expect("valid JSON"));
    let reference: BTreeSet<&str> = TABLE_PATHS.iter().copied().collect();
    let unknown: Vec<&String> = emitted
        .iter()
        .filter(|path| !reference.contains(path.as_str()) && !attested(path))
        .collect();
    assert!(unknown.is_empty(), "{unknown:#?}");
    assert!(
        emitted
            .iter()
            .any(|path| path.ends_with("/energyBasedApplicability/fromKWh")),
        "the band has to actually reach the document"
    );
}

#[test]
fn every_path_the_status_publication_emits_is_one_the_reference_instance_contains() {
    let (published_rate, _) = rate::publish(&tariff(), "74034E3E-RATE");
    let (feed, _) = feed_of(vec![site()], published_rate);

    // Every report comes off the point the feed publishes, because
    // `ChargingPoint::report` is the only constructor there is.
    let inventory = site();
    let points: Vec<_> = inventory.points().collect();

    let updates = vec![
        PointUpdate {
            site: Facility::new("21F02723-SITE"),
            station: Facility::new("21F02723-STATION"),
            point: Facility::new("21F02723-POINT-1"),
            changed_at: time::OffsetDateTime::UNIX_EPOCH,
            report: points[0]
                .report(PointStatus::Charging)
                .expect("an operating point may report `charging`"),
            price: Some(emob_poi::datex::PriceUpdate {
                rate_id: "74034E3E-RATE".to_owned(),
                changed_at: time::OffsetDateTime::UNIX_EPOCH,
                prices: vec![emob_poi::rate::Price {
                    price_type: emob_poi::rate::PriceType::PricePerKwh,
                    value: dec("0.37"),
                    tax_rate: None,
                    tax_included: None,
                    additional_information: None,
                    period: None,
                    energy_applicability: None,
                    time_applicability: None,
                }],
            }),
        },
        PointUpdate {
            site: Facility::new("21F02723-SITE"),
            station: Facility::new("21F02723-STATION"),
            point: Facility::new("21F02723-POINT-2"),
            changed_at: time::OffsetDateTime::UNIX_EPOCH,
            report: points[1]
                .report(PointStatus::Available)
                .expect("an operating point may report `available`"),
            price: None,
        },
    ];

    // The references resolve against the table this feed actually published,
    // which is the only inventory the access point has.
    let table = feed
        .table(time::macros::datetime!(2026-04-14 12:00 UTC))
        .expect("a coherent inventory publishes");
    let json = feed
        .status(
            table.published(),
            emob_poi::datex::Delivery::Delta,
            &updates,
            time::macros::datetime!(2026-04-14 12:00 UTC),
        )
        .expect("references that resolve")
        .to_json()
        .expect("serialisable");
    let emitted = paths(&serde_json::from_str(&json).expect("valid JSON"));

    let reference: BTreeSet<&str> = STATUS_PATHS.iter().copied().collect();
    let unknown: Vec<&String> = emitted
        .iter()
        .filter(|path| !reference.contains(path.as_str()) && !attested(path))
        .collect();

    assert!(
        unknown.is_empty(),
        "these paths are neither in the Mobilithek's reference instance nor \
         attested by its dictionary: {unknown:#?}"
    );
}

#[test]
fn the_price_in_the_feed_is_the_tariffs_own_decimal_and_not_a_second_computation() {
    // The price a driver is charged `[AFIR Art. 5(4)]` and the one the feed publishes
    // `[AFIR Art. 20(2)(f)]` are the same: `0.49`, exact, from `emob_tariff::Tariff`,
    // with 19 % VAT beside it.
    let (published_rate, notes) = rate::publish(&tariff(), "74034E3E-RATE");
    let (feed, _) = feed_of(vec![site()], published_rate);

    let json = feed
        .table(time::macros::datetime!(2026-04-14 12:00 UTC))
        .expect("a consistent feed")
        .to_json()
        .expect("serialisable");

    assert!(json.contains(r#""value":0.49"#), "{json}");
    assert!(json.contains(r#""taxRate":19"#), "{json}");
    assert!(json.contains(r#""taxIncluded":true"#), "{json}");
    assert!(json.contains(r#""maximumDeliveryFee":100"#), "{json}");

    // Two things the profile cannot carry are reported: a price type for an occupancy
    // fee, and a tax flag on a delivery fee.
    assert!(
        notes
            .iter()
            .any(|note| matches!(note, rate::RateNote::OccupancyFeeHasNoPriceType { .. })),
        "{notes:?}"
    );
    assert!(
        notes.iter().any(|note| matches!(
            note,
            rate::RateNote::DeliveryFeeHasNoTaxBasis { field, tax_included: true, .. }
                if *field == "maximumDeliveryFee"
        )),
        "{notes:?}"
    );
    assert_eq!(notes.len(), 2, "{notes:?}");
}

#[test]
fn kilowatts_reach_the_feed_as_the_watts_the_profile_asks_for() {
    // A 150 kW charger published as `150` is a 150-watt charger, and a route
    // planner would filter it out of every long-distance route.
    let (published_rate, _) = rate::publish(&tariff(), "r");
    let (feed, _) = feed_of(vec![site()], published_rate);

    let json = feed
        .table(time::macros::datetime!(2026-04-14 12:00 UTC))
        .expect("a consistent feed")
        .to_json()
        .expect("serialisable");

    assert!(json.contains(r#""maxPowerAtSocket":150000"#), "{json}");
    assert!(json.contains(r#""totalMaximumPower":172000"#), "{json}");
}

#[test]
fn the_evse_id_travels_as_the_extension_the_profile_reserves_for_it() {
    // `typeOfIdentifier` has no `evseId` literal, so the identifier type is `extendedG`
    // with the real answer beside it.
    let (published_rate, _) = rate::publish(&tariff(), "r");
    let (feed, _) = feed_of(vec![site()], published_rate);

    let json = feed
        .table(time::macros::datetime!(2026-04-14 12:00 UTC))
        .expect("a consistent feed")
        .to_json()
        .expect("serialisable");

    assert!(json.contains(r#""identifier":"DE*ABC*E00001""#), "{json}");
    assert!(json.contains(r#""extendedValueG":"evseId""#), "{json}");
}

#[test]
fn a_feed_whose_station_total_contradicts_its_points_is_not_published_at_all() {
    // The check runs before serialisation, not after: a document that has been
    // written has usually been sent.
    let mut sites = vec![site()];
    sites[0].stations[0].total_max_power_kw = dec("10");

    let (published_rate, _) = rate::publish(&tariff(), "r");
    let (feed, _) = feed_of(sites, published_rate);

    assert!(matches!(
        feed.table(time::macros::datetime!(2026-04-14 12:00 UTC)),
        Err(emob_poi::PoiError::TotalPowerBelowPoint { .. })
    ));
}

#[test]
fn both_publications_read_back_as_the_profile_without_a_warning() {
    // The writer refuses what the schemas would reject. A tolerant reader only warns
    // about a member the profile does not have, so read the documents back and expect no
    // warning.
    let (published_rate, _) = rate::publish(&tariff(), "74034E3E-RATE");
    let (feed, _) = feed_of(vec![site()], published_rate);
    let at = time::macros::datetime!(2026-04-14 12:00 UTC);

    let table = feed.table(at).expect("a consistent feed");
    let read = datex2::v3::read(table.to_json().expect("written").as_bytes())
        .expect("the table reads back");
    assert!(read.warnings.is_empty(), "{:#?}", read.warnings);
    assert_eq!(read.publications.len(), 1);

    let point = site().points().next().expect("a point").clone();
    let update = PointUpdate {
        site: Facility::new("21F02723-SITE"),
        station: Facility::new("21F02723-STATION"),
        point: point.facility.clone(),
        changed_at: time::OffsetDateTime::UNIX_EPOCH,
        report: point.report(PointStatus::Available).expect("operating"),
        price: None,
    };
    let status = feed
        .status(
            table.published(),
            emob_poi::datex::Delivery::Snapshot,
            &[update],
            at,
        )
        .expect("references that resolve");
    let read = datex2::v3::read(status.to_json().expect("written").as_bytes())
        .expect("the status reads back");
    assert!(read.warnings.is_empty(), "{:#?}", read.warnings);
    assert!(read.exchange_information.is_some(), "a message container");
}
