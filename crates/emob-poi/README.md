# emob-poi

AFIR open data for EV charge points in Rust: the DATEX II feed for the national access point (Mobilithek in Germany), with static data, live status and the ad-hoc price taken from the tariff that bills the session.

[![crates.io](https://img.shields.io/crates/v/emob-poi.svg)](https://crates.io/crates/emob-poi) [![docs.rs](https://img.shields.io/docsrs/emob-poi)](https://docs.rs/emob-poi) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-poi.svg)](#license)

```console
cargo add emob-poi
```

`[AFIR Art. 20(2)]` has operators publish location, status and ad-hoc price free of charge, in Germany in the DATEX II Recharging profile `[DATEX-II-Profil]`.

## Example

```rust
use emob_core::{Currency, EvseId, PartyId, TimeZone};
use emob_poi::datex::{InformationStatus, Publisher};
use emob_poi::feed::Feed;
use emob_poi::rate;
use emob_poi::site::*;
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use rust_decimal::Decimal;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tariff = Tariff::simple(
        "ad-hoc".parse()?,
        Currency::EUR,
        TariffKind::AdHoc,
        TimeZone::new("Europe/Berlin")?,
        vec![PriceComponent::new(Dimension::Energy, Decimal::from_str_exact("0.49")?)],
    );
    let (published_rate, notes) = rate::publish(&tariff, "rate-1");
    assert!(notes.is_empty());

    let point = ChargingPoint::new(
        Facility::new("point-1"),
        EvseId::parse("DE*ABC*E00001")?,
        Connector::new(ConnectorType::Iec62196T2Combo, Decimal::from(150)),
    );
    let site = Site::new(
        Facility::new("site-1"),
        "Musterstadt Nord",
        Coordinates {
            latitude: Decimal::from_str_exact("50.779599")?,
            longitude: Decimal::from_str_exact("6.104507")?,
        },
        Address::default(),
        TimeZone::new("Europe/Berlin")?,
        vec![Station::new(Facility::new("station-1"), PartyId::new("DE", "ABC")?, vec![point])],
    );

    let feed = Feed {
        publisher: Publisher {
            country: "DE".to_owned(),
            national_identifier: "DE-NAP-Example".to_owned(),
            language: "de".to_owned(),
        },
        information_status: InformationStatus::Test,
        table: Facility::new("table-1"),
        table_name: Some("Region Nord".to_owned()),
        sites: vec![site],
        rate_for: &|_| Some(published_rate.clone()),
    };

    let json = feed.table(time::macros::datetime!(2026-04-14 00:00 UTC))?.to_json()?;
    assert!(json.contains(r#""value":0.49"#));              // the tariff's own decimal
    assert!(json.contains(r#""maxPowerAtSocket":150000"#)); // watts, as the profile asks
    Ok(())
}
```

## What it does for you

- **One price.** The feed carries `emob_tariff::Tariff`, the value the session is rated with, as an exact decimal.
- **The Mobilithek takes it.** [`datex2`](https://crates.io/crates/datex2) writes the documents and refuses what the profile refuses, naming the member and the rule.
- **A status that resolves.** `Feed::status` checks each update against the table the access point accepted; an update to a version it never received would be dropped there without an error.
- **No contradiction.** `ChargingPoint::report` refuses `Available` for a decommissioned point.
- **Compliance from the same data.** `ChargingPoint::profile` gives the profile `emob_core::obligation` checks, connectors included `[AFIR Anh. II 1.1]`.

## What the profile cannot say

`rate::publish` returns a `RateNote` for each:

| In the tariff | In the feed | `RateNote` |
|---|---|---|
| a price per hour with no whole-cent price per minute | the hourly price as `other`, with its unit | `HourlyPriceHasNoExactMinute` |
| an occupancy fee | `other`, with a sentence | `OccupancyFeeHasNoPriceType` |
| a minimum or maximum price | the amount, without saying whether it includes VAT | `DeliveryFeeHasNoTaxBasis` |
| a time-of-day price | the UTC offset at publication | `DailyWindowHasOnlyAnOffset` |
| a reservation price | nothing | `ReservationPriceNotPublished` |
| a condition on power or weekday | the price without it | `RestrictionNotPublished` |
| a band that is not in whole kWh or minutes | the band narrowed to them, or left out | `BoundNarrowedToWholeUnits`, `BandTooNarrowToPublish` |

A price with a fraction of a cent, such as `0.589` per kWh, cannot be published: `PoiError::AmountNotInCents`. Ask `Rate::in_cents` first and publish that point without a price.

`iso15118` in this profile means ISO 15118-20 `[DATEX-II-Profil Tab. A.130]`; a point with ISO 15118-2 or DIN SPEC 70121 alone is published as `other`.

## API at a glance

| Item | Purpose |
|---|---|
| `Site`, `Station`, `ChargingPoint`, `Connector`, `Facility` | the register |
| `Lifecycle`, `PointStatus`, `Report` | the state of a point |
| `rate::publish`, `Rate`, `RateNote` | a tariff as a DATEX II rate |
| `Feed::table`, `Feed::status` | the static and the dynamic publication |
| `feed::check` | status updates against sites whose table another system sends |
| `datex` | the publications and their JSON |

No I/O, no clock: the publication time is an argument. [`poid`](https://github.com/hupe1980/emob/tree/main/services/poid) is the service that sends the feed.

Background: [Locations and the national access point](https://hupe1980.github.io/emob/docs/locations/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
