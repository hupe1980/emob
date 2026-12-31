# emob-tariff

EV charging tariffs for charge point operators and e-mobility providers: one `Tariff` prices a session, gives the text the driver is shown, and is checked against AFIR and the German price rules (PAngV).

[![crates.io](https://img.shields.io/crates/v/emob-tariff.svg)](https://crates.io/crates/emob-tariff) [![docs.rs](https://img.shields.io/docsrs/emob-tariff)](https://docs.rs/emob-tariff) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-tariff.svg)](#license)

```console
cargo add emob-tariff
```

## Example

```rust
use emob_core::{Currency, Energy, TimeZone};
use emob_tariff::{
    Chargeable, Dimension, PriceComponent, Tariff, TariffKind, check_at, describe, rate,
};
use rust_decimal::dec;
use time::macros::datetime;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let tariff = Tariff::simple(
        "ad-hoc".parse()?,
        Currency::EUR,
        TariffKind::AdHoc,
        TimeZone::new("Europe/Berlin")?,
        vec![
            PriceComponent::new(Dimension::Flat, dec!(0.50)),
            PriceComponent::new(Dimension::Energy, dec!(0.49)).with_vat(dec!(19)),
        ],
    );
    let at = datetime!(2026-01-02 10:00 +1);

    // What the driver sees, in the order the law asks for.
    assert_eq!(describe(&tariff, at).one_line(), "0.49 EUR / kWh · 0.50 EUR / session");

    // What the driver pays.
    let end = at + time::Duration::minutes(30);
    let session = Chargeable::energy_only(Energy::from_kwh(dec!(29.5))?, at, end)?;
    let rated = rate(&tariff, &session);
    assert_eq!(rated.gross().to_string(), "14.96 EUR");
    assert_eq!(rated.tax().to_string(), "2.31 EUR");

    // Whether it may be offered: a session fee is allowed below 50 kW only.
    assert!(check_at(&tariff, dec!(22), "DE").is_lawful());
    assert!(!check_at(&tariff, dec!(150), "DE").is_lawful());
    Ok(())
}
```

`describe`, `rate` and the OCPP, OCPI and DATEX II output of emob's other crates read the same price components, so the price shown is the price charged `[AFIR Art. 5(4)]`.

## How a session is priced

- **Tiers and times.** A tariff is a list of elements with conditions; per dimension the first that matches applies `[OCPI 2.3.0 §Tariff]`. `rate` cuts a period where an energy, duration, clock or weekday condition changes, so "10 kWh at 0.39, then 0.59" prices the first ten at 0.39 however the session is sliced.
- **Power is the exception.** It is judged as the average of each period, so the total depends on the periods you pass. `RatingNote::PowerJudgedPerPeriod` says so.
- **Local time.** `22:00` is the wall clock of `Tariff::time_zone`, also across midnight and clock changes `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`.
- **Charging, parked, withheld.** `TIME` prices charging, `PARKING_TIME` a car that no longer asks for power. Time in which the operator withheld power costs nothing `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`.
- **Short spans.** A time charge below the clock's resolution, 60 s unless `Chargeable::with_clock` states better, is dropped `[REA 6-A §3.1]`.
- **Blocks.** `step_size` rounds up once per session, not per price `[OCPI 2.3.0 §mod_cdrs_step_size]`.
- **Minimum and maximum.** A `PriceLimit` has a net and a gross figure, and both hold `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`.
- **Reservations** are priced apart, with `rate_reservation`.
- **Energy fed back.** `Tariff::paying_feed_back` sets what a driver is paid per kWh. It is no part of the draw's price; `FeedBackCredit` in [`emob-cdr`](https://crates.io/crates/emob-cdr) applies it.

Amounts are exact decimals and rounded once, at the total or per VAT category. The result has one `Line` per price, at most one `Adjustment`, the VAT breakdown an EN 16931 invoice needs (`tax_summary`), and a `RatingNote` for whatever was dropped, rounded or not priced. A condition this crate cannot evaluate never matches, and the note names it.

## What the driver is shown

- Per kWh, per minute, per session: `Dimension` sorts in that order `[AFIR Art. 5(4)]`.
- OCPI prices an hour, the law asks for a minute. `price_per_minute` is `None` where that has no exact decimal, as for 2.50 EUR/h.
- `full_disclosure` has one line per tier, with its conditions in words.
- `describe_gross` adds the VAT of a net tariff for consumers `[PAngV §3(1)]`.
- `worked_total` is the total of an example session.

## Which tariffs are lawful

| Function | Checks |
|---|---|
| `check_afir` | ad-hoc prices at 50 kW and more: a price per kWh, and besides it only an occupancy fee per minute `[AFIR Art. 5(4)]`. At any power: a price that has no exact amount per minute, a minimum above the maximum, an element nothing can reach |
| `check_pangv` | Germany, at any power: an ad-hoc price per kWh `[PAngV §14(2)]`, and a VAT rate on each net price `[PAngV §3(1)]` |
| `check_at` | both, for a power and a country |

A `Conformance` lists breaches and warnings; `is_lawful` is false for a breach.

## Versions

`TariffHistory` holds the versions of a tariff, refuses windows that overlap or change off the quarter hour `[PTB-A 50.7 §3.1.7.2]`, and gives the one in force at an instant. `Tariff::fingerprint` is a SHA-256 over everything that can change a price, so a record names the exact version it was priced with.

## API at a glance

| Item | Purpose |
|---|---|
| `Tariff`, `TariffElement`, `PriceComponent`, `Restrictions`, `PriceLimit` | the tariff |
| `Dimension`, `TariffKind`, `TaxIncluded`, `VatBasis` | its vocabulary |
| `Chargeable`, `Period`, `Reservation` | what is priced |
| `rate`, `rate_reservation`, `matching_component` | pricing |
| `Rated`, `Line`, `Adjustment`, `TaxLine`, `RatingNote` | the result |
| `describe`, `describe_gross`, `worked_total`, `PriceDescription` | the display |
| `check_afir`, `check_pangv`, `check_at`, `Conformance`, `Objection` | the law |
| `TariffHistory`, `TariffFingerprint` | versions |
| `retail::public_retail_tariff` | a provider's plan on top of the operator's price `[AFIR Art. 5(5)]` |

No I/O, no clock. The feature `serde` (on by default) adds `Serialize` and `Deserialize`.

Background: [Pricing](https://hupe1980.github.io/emob/docs/pricing/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
