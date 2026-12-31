# emob-eebus

EEBUS power limits for EV charging sites under § 14a EnWG: reads a grid operator's Limitation of Power Consumption (LPC) from SPINE as an exact decimal and turns the LPC state into the ceiling a site's charge points are held to.

[![crates.io](https://img.shields.io/crates/v/emob-eebus.svg)](https://crates.io/crates/emob-eebus) [![docs.rs](https://img.shields.io/docsrs/emob-eebus)](https://docs.rs/emob-eebus) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-eebus.svg)](#license)

```console
cargo add emob-eebus
```

A German grid operator limits controllable devices through a control box that speaks EEBUS `[EnWG §14a]`. The [`eebus`](https://crates.io/crates/eebus) crate implements the protocol and the LPC state machine. This crate connects it to [`emob-smart`](https://crates.io/crates/emob-smart), which shares the limit among the stations.

## Example

```rust
use core::time::Duration;
use eebus::usecases::limitation::{ControllableSystem, CsConfig, LimitWrite, LocalDecision};
use emob_eebus::limit_of;
use rust_decimal::dec;
use time::macros::datetime;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // Failsafe 7.56 kW, held for two hours.
    let config = CsConfig::new(7_560, Duration::from_secs(7_200)).on_cem();
    let mut system = ControllableSystem::new(config, Duration::ZERO)?;

    // The control box is heard, then limits the site to 4.2 kW.
    system.on_heartbeat(Duration::from_secs(1));
    let write = LimitWrite::active(4_200);
    system.on_limit_write(&write, LocalDecision::Apply, Duration::from_secs(2));

    let limit = limit_of(&system, datetime!(2026-06-01 18:00 +2)).expect("a decimal");
    assert_eq!(limit.lpc_state(), Some("limited"));
    assert_eq!(limit.stated_kw(), Some(dec!(4.2)));
    Ok(())
}
```

| Function | Returns |
|---|---|
| `watts_of`, `kilowatts_of` | a SPINE `ScaledNumber` as an exact `Decimal`, or `None` when it has none |
| `limit_of` | the state as an `emob_smart::GridLimit` |

## States and ceilings

| When | LPC state | Ceiling |
|---|---|---|
| start | `init` | the failsafe power |
| an active limit after a heartbeat | `limited` | the limit |
| the limit ends or is released | `unlimited/controlled` | the connection |
| no heartbeat for 120 seconds | `failsafe state` | the failsafe power |
| 2 to 24 hours in failsafe, as configured `[LPC-022]` | `unlimited/autonomous` | the connection |
| nothing heard for 120 seconds after the start `[LPC-906]` | `unlimited/autonomous` | the connection |

`emob-smart` never allocates less than the minimum power the operator keeps `[BK6-22-300 Ziff. 4.5]`.

No I/O and no clock. `eebus` is used without its `runtime` feature: sockets, TLS and mDNS belong to the caller. [`sited`](https://github.com/hupe1980/emob/tree/main/services/sited) is a complete site controller built on this crate. Background: [Smart charging](https://hupe1980.github.io/emob/docs/smart-charging/).

Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
