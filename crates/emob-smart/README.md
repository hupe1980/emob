# emob-smart

Load management for EV charging sites under § 14a EnWG: which charge points a German grid operator may limit, the minimum power they keep, and an allocation that never exceeds the limit.

[![crates.io](https://img.shields.io/crates/v/emob-smart.svg)](https://crates.io/crates/emob-smart) [![docs.rs](https://img.shields.io/docsrs/emob-smart)](https://docs.rs/emob-smart) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-smart.svg)](#license)

```console
cargo add emob-smart
```

## Example

```rust
use emob_core::station::{Accessibility, ChargePointProfile};
use emob_smart::{Control, Demand, GridLimit, Site, SteuVe, allocate};
use rust_decimal::dec;
use time::macros::{date, datetime};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Two private 11 kW wall boxes on one energy management system.
    let mut devices = Vec::new();
    for id in ["DE*ABC*E00001", "DE*ABC*E00002"] {
        let mut point = ChargePointProfile::bare(id.parse()?, date!(2026-01-01));
        point.accessibility = Accessibility::Private;
        point.grid.capacity_kw = dec!(11);
        devices.push(SteuVe::of(&point, Control::Ems).expect("a private point over 4.2 kW"));
    }
    let site = Site { connection_kw: dec!(22), devices };
    assert_eq!(site.minimum().kw, dec!(7.56)); // 4.2 + (2 − 1) × 0.8 × 4.2

    // Both cars want 11 kW; the grid operator allows 8.
    let plan: Vec<Demand> = site
        .devices
        .iter()
        .map(|d| Demand { evse_id: d.evse_id().clone(), wanted_kw: dec!(11) })
        .collect();
    let limit = GridLimit::curtailed(dec!(8), datetime!(2026-06-01 18:00 +2));
    let allocation = allocate(&site, &plan, &limit);
    assert_eq!(allocation.total_kw(), dec!(8));
    Ok(())
}
```

## The rules it applies

- **Which points.** Not publicly accessible, over 4.2 kW, in low voltage `[BK6-22-300 Ziff. 2.4.1]`. `SteuVe::of` refuses any other with the condition that failed.
- **The minimum power.** 4.2 kW per directly controlled point; for points on an energy management system `4.2 kW + (n − 1) × GZF × 4.2 kW` `[BK6-22-300 Ziff. 4.5]`. A limit below the minimum is held at the minimum, with a note.
- **The grid limit wins** over any tariff or schedule `[BK6-22-300 Ziff. 4.6]`. `allocate` and `allocate_around` are the only ways to get an `Allocation`, and both take the `GridLimit`.
- **No share below 6 A.** A station cannot signal less, 4.14 kW on three phases. Points are served in the order you give; one that cannot reach its floor gets zero and is named.

Heat pumps, space cooling and storage are not covered. A site with a heat pump over 11 kW on the same system keeps more than `minimum_for` returns.

## API at a glance

| Item | Purpose |
|---|---|
| `SteuVe`, `NotSteuVe`, `Control` | a controllable point, directly controlled or on an energy management system |
| `minimum_for`, `simultaneity_factor`, `Minimum`, `THRESHOLD_KW` | the minimum power |
| `Site`, `Demand`, `GridLimit` | the connection and its points, what they want, what the grid allows |
| `allocate`, `Allocation`, `Curtailment`, `SmartNote` | the allocation and its notes |
| `allocate_around` | the same, setting aside what points that cannot be steered may draw |
| `Feeder`, `Admission`, `draw` | a rating over several stations: each start is admitted after a random delay, or refused below the 6 A floor |

No I/O, no clock. The feature `serde` (on by default) adds `Serialize` and `Deserialize`.

Limits arrive through [`emob-eebus`](https://crates.io/crates/emob-eebus) and leave as OCPP charging profiles through [`emob-ocpp`](https://crates.io/crates/emob-ocpp). Background: [Smart charging](https://hupe1980.github.io/emob/docs/smart-charging/).

Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
