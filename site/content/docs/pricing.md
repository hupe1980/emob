+++
title = "EV charging tariffs and AFIR price transparency"
weight = 13
description = "Set EV charging tariffs in emob and show the price AFIR Art. 5 and the German PAngV require: price page, station display, tiers, VAT and price changes."

[extra]
nav = "Tariffs"
+++

In emob one tariff does everything: it shows the price before charging, rates the session, and is what roaming partners and the national access point receive. The driver pays the price that was shown `[AFIR Art. 5(4)]`.

```mermaid
flowchart LR
    T["one tariff"] --> P["price page and display"]
    T --> I["bill and receipt"]
    T -->|"OCPI"| B["roaming partners"]
    T -->|"DATEX II"| C["Mobilithek"]
```

## Set a price

```toml
[[tariffs]]
id = "ad-hoc"
currency = "EUR"
time_zone = "Europe/Berlin"
energy = "0.49"                  # per kWh, VAT included
vat = "19"
# occupancy_per_minute = "0.10"  # connected, but the car asks for no energy
# per_minute = "0.10"            # while charging; only below 50 kW
# session_fee = "0.50"           # per session; only below 50 kW
# feed_back = "0.18"             # paid to the driver per kWh fed back
```

Prices are gross, as a consumer must see them `[PAngV §3(1)]`. Tiers and night rates cannot be set here; the [Rust crate](#in-rust-emob-tariff) has them.

**Change a price** with a second `[[tariffs]]` entry: the same `id` and a `valid_from` on a quarter hour. The price page announces it, and displays switch at that minute. A session is rated with the version in force when it started.

Each version has a **Preisstand**, four characters made from its content. It stands on the price page, the display and the receipt, so a driver can see that the three agree.

## The price page

Every charge point has a public page at `/p/<evse>`: the price per kWh first, then the other components, what 10, 30 and 50 kWh cost, the Preisstand, and an announced change. `/p/<evse>.atom` is a feed of all versions. `cargo xtask qr estate.toml <evse> > sticker.svg` prints the QR code for a sign.

<figure class="shot phone">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/price-dark.webp"><img src="../../img/price-light.webp" width="390" height="844" loading="lazy" alt="The price page on a phone: 0,49 € pro kWh as the heading, what 10, 30 and 50 kWh cost at 150 kW, the Preisstand in large letters with how to check it, and an announced lower price with a session fee"></picture>
<figcaption>A charge point's price page from <code>just demo</code>.</figcaption>
</figure>

A station with a display [shows the price itself](@/docs/ocpp.md#price-on-the-display). A station's acknowledgement does not prove what the screen showed: look at each installed model once.

## Which tariffs are lawful

| Rule | Below 50 kW | From 50 kW |
|---|---|---|
| price per kWh | allowed | required `[AFIR Art. 5(4)]` |
| fee per minute of charging | allowed under AFIR | not allowed |
| fee per session | allowed | not allowed |
| fee for occupying the point | allowed | allowed, per minute |

In Germany the energy price must be per kWh at any power `[PAngV §14(4)]`. All components must be shown, in the order kWh, minute, session, other.

`csmsd` does not bill a session under a tariff that AFIR forbids at that point. A price per hour that has no exact price per minute, such as €2.50, is refused too: quote one that three divides.

Time in which the charge point withholds power, because of a grid limit or a fault, costs nothing: an occupancy fee counts only while the car asks for none `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`.

## Provider plans

The price page can also show what your provider's contracts cost at that point:

```toml
[[public_plans]]
provider = "DE*MSP"
code = "standard"
name = "MSP Standard"
uniform_public_terms = true
points = ["DE*ABC*E00001"]

[[public_plans.schedules]]
version = "v1"
from = "2020-01-01T00:00:00Z"
currency = "EUR"
vat = "19"
energy = "0.11"      # added to the point's price per kWh
session = "0"
roaming = "0.30"
monthly = "0"
```

The offer has a permanent link, `/p/offers/<reference>`, with its full terms. The driver's contract is rated by the offer it was enrolled with. A plan can also cover [a partner's point](@/docs/roaming.md#your-drivers-at-a-partner-s-station).

## Give the price to a shop or an app

`tariffd` serves the version in force at `GET /v1/driver-tariffs/{id}` and any earlier one at `/v1/driver-tariffs/{id}/{version}`, as [`driver-tariff.v1`](https://hupe1980.github.io/emob/schemas/driver-tariff.v1.json).

## How a session is priced

These rules hold for your tariffs and for a partner's OCPI tariff:

- **Per part of the session.** Each quarter hour is priced on its own, and cut again where a tier begins: 30 kWh at "10 kWh for 0.39, then 0.59" is 10 × 0.39 + 20 × 0.59. The result does not depend on how the session was sliced.
- **One price per dimension.** For energy, time and fee separately, the first matching element counts `[OCPI 2.3.0 §Tariff]`.
- **`step_size` once per session**, for energy, and for charging and parking time together `[OCPI 2.3.0 §mod_cdrs_step_size]`.
- **Minimum and maximum price** apply before and after tax, whichever is stricter.
- **Times of day** are read in the tariff's time zone, across midnight and clock changes.
- **A condition emob cannot check never matches**, and the record says so.
- **Rounding** happens once, at the total and per VAT rate. All amounts are exact decimals.

## In Rust: `emob-tariff`

[`emob-tariff`](https://crates.io/crates/emob-tariff) has tiers, night rates, power bands, reservations and price limits, without I/O:

```rust
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind, describe, rate};

let berlin = TimeZone::new("Europe/Berlin")?;
let tariff = Tariff::simple(id, Currency::EUR, TariffKind::AdHoc, berlin, vec![
    PriceComponent::new(Dimension::Flat, dec("0.50")),
    PriceComponent::new(Dimension::Energy, dec("0.49")),
]);

assert_eq!(describe(&tariff, at).one_line(), "0.49 EUR / kWh · 0.50 EUR / session");
assert_eq!(rate(&tariff, &session).gross().to_string(), "14.96 EUR");
```

`check_afir` and `check_pangv` report what makes a tariff unlawful. Its [README](https://github.com/hupe1980/emob/tree/main/crates/emob-tariff) has the rating rules in detail; the worked examples of the OCPI specification are tests.

**Related:** [Eichrecht](@/docs/eichrecht.md) · [Billing](@/docs/settlement.md) · [Roaming](@/docs/roaming.md) · [AFIR data feed](@/docs/locations.md)
