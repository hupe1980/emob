+++
title = "AFIR data for the Mobilithek in DATEX II"
weight = 12
description = "Publish charge point locations, availability and ad-hoc prices to the Mobilithek in DATEX II, as AFIR Art. 20 requires, from the data that bills."

[extra]
nav = "AFIR data"
+++

Operators of public charge points must publish location, power, availability and ad-hoc price free of charge at the national access point, from 14 April 2026 `[AFIR Art. 20]`. In Germany that is the Mobilithek. emob's service `poid` sends the DATEX II feed for you, from the same stations and tariffs that charge and bill.

```mermaid
flowchart LR
    INV["stations"] --> NAP["DATEX II<br/>Mobilithek"]
    INV --> OCPI["OCPI Locations<br/>roaming partners"]
    TAR["tariff that bills"] --> NAP
    TAR --> OCPI
    ST["live status"] --> NAP
```

## Send the feed

1. Register two linked offers at the Mobilithek, one static and one dynamic.
2. Mark the stations that belong in the feed with `publicly_accessible = true`. `fully_renewable` states their supply.
3. Fill `[mobilithek]`: `url` (static), `dynamic_url`, and the client certificate and key.

`poid` sends the static table first, then status and price changes that refer to it. A status older than `status_max_age_secs` (default 86,400) is published as `unknown`. Attempts, answers and missed deadlines are on the desk and at `GET /v1/poid/dynamic`.

When you retire the last public point, `poid` sends an empty dynamic snapshot. Withdraw the static offer at the Mobilithek yourself: the profile needs at least one site. The format is described in the [German publication guide](https://github.com/MobilithekDE/AFIR-DATEX-II-Recharging-Profil).

## Check any feed

```console
cargo xtask check-feed feed.json
```

It reads a DATEX II AFIR file in XML or JSON, yours or another operator's, and lists where it breaks the Mobilithek profile.

## Prices the profile cannot express

The price is the [tariff](@/docs/pricing.md) that bills, to the last digit. The profile has fewer price types than real tariffs. emob publishes the closest true statement and notes the difference:

| Tariff | Published as |
|---|---|
| a price per hour | per minute, if that is a whole number of cents; else `other` with the hourly price in words |
| a fee for being connected without charging | `other` with a sentence |
| a daily window, such as 22:00 to 06:00 | the UTC offset in force when published; the profile has no time zone |
| a tier that starts at a fraction | rounded so that the published band lies inside the real one |
| €0.589 per kWh | **refused**: the profile has two decimals, and any rounding is a price you do not charge |

## What is refused

- A retired point reported as available `[LSV26 §4(1)]`.
- A status or price for an object the receiver has not been sent: it would drop it silently.
- A station power below its largest point or above the sum of its points.
- `iso15118` for a point that only speaks ISO 15118-2: in this profile the word means -20.

## In Rust: `emob-poi`

[`emob-poi`](https://crates.io/crates/emob-poi) builds the documents without I/O; [`datex2`](https://crates.io/crates/datex2) writes them and refuses what the profile's schemas would.

```rust
let (rate, notes) = emob_poi::rate::publish(&tariff, "rate-1");
// "value":0.49 in the feed; `notes` lists what the profile could not say
```

**Related:** [Tariffs](@/docs/pricing.md) · [Roaming](@/docs/roaming.md) · [Compliance](@/docs/compliance.md)
