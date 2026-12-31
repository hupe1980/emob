# emob-sim

An EV charging simulator for tests: virtual stations that sign genuine OCMF meter records, seeded faults, hostile OCPP traffic, and a day of sessions in which every kilowatt-hour is billed or refused with a reason. The same seed gives the same day on every machine.

[![crates.io](https://img.shields.io/crates/v/emob-sim.svg)](https://crates.io/crates/emob-sim) [![docs.rs](https://img.shields.io/docsrs/emob-sim)](https://docs.rs/emob-sim) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-sim.svg)](#license)

```console
cargo add --dev emob-sim
```

## Example

```rust
use emob_sim::{FaultPlan, Rate, ReferenceDay};

fn main() {
    let day = ReferenceDay::builder()
        .seed(7)
        .stations(10)
        .sessions_per_station(4)
        .faults(FaultPlan::everything(Rate::one_in(9)))
        .build()
        .run();

    println!("{}", day.summary());
    assert!(day.reconciles()); // settled + refused = metered
    assert!(day.every_session_is_accounted_for());
    assert!(day.every_refusal_has_a_reason());
}
```

## What runs in a day

Each session goes through emob's production code: OCPP events to a session, the evidence check, the quarter-hour split, the tariff, the CDR and the ledger. Signatures are real ECDSA over the real bytes.

- A transaction opens with `EVConnected` and charges from 5 seconds to 3 minutes later, so waits above and below the clock's resolution occur `[REA 6-A §3.1]`.
- A station's register runs on from session to session `[OCMF Tab. 7]`.
- Half the stations have 22 kW, half 150 kW.

## The faults

| `Fault` | What happens |
|---|---|
| `SubstituteReading` | the meter reports a value it could not measure `[OCMF Tab. 10]` |
| `DroppedRecord` | a gap in the pagination; every remaining signature is valid |
| `TamperedValue` | a byte changes after signing |
| `UnsynchronisedClock` | the duration may not be billed, the energy may `[OCMF Tab. 19]` |
| `WrongDirectionRegister` | an export register in a session that claims a draw `[OCMF Tab. 25]` |
| `ExceptionDuringCharging` | `TX=X`: time and energy are unusable from there on |
| `UnregisteredStation` | the station's key is not in the registry |
| `UnlawfulTariff` | a tariff the station may not offer at its power `[AFIR Art. 5(4)]` |

`Fault::blocks_energy` is false for `UnsynchronisedClock` alone. `FaultPlan::everything` includes each fault.

## API at a glance

| Item | Purpose |
|---|---|
| `ReferenceDay`, `ReferenceDayBuilder`, `DayOutcome` | configure a day, run it, ask what became of it |
| `Fault`, `FaultPlan`, `Rate` | which faults, how often |
| `VirtualStation`, `SessionPlan`, `ChargedSession`, `Identification` | one station and its signed sessions |
| `TwoWay` | an OCPP 2.1 point with a car that feeds back: obeys charging profiles and signs both registers every quarter hour |
| `hostile` | sessions, field breaks and wrong orders for OCPP 1.6, 2.0.1 and 2.1, to test a CSMS against |
| `Rng` | the seeded random stream |

No I/O, no clock: `TwoWay` and `hostile` return the messages, your test sends them. For a check of a running estate from outside, see [emobtest](https://hupe1980.github.io/emob/docs/emobtest/).

Background: [Eichrecht](https://hupe1980.github.io/emob/docs/eichrecht/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
