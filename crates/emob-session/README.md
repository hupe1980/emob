# emob-session

EV charging sessions for CSMS and billing developers: who started a session, what the meter said, and its energy per quarter hour, adding up to the total exactly. Also the charging success rate and the MiSpeL month of a bidirectional site.

[![crates.io](https://img.shields.io/crates/v/emob-session.svg)](https://crates.io/crates/emob-session) [![docs.rs](https://img.shields.io/docsrs/emob-session)](https://docs.rs/emob-session) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-session.svg)](#license)

```console
cargo add emob-session
```

## Example

```rust
use emob_core::{Direction, Energy};
use emob_session::{MeterReading, MeterSeries, ReadingContext, split};
use rust_decimal::dec;
use time::macros::datetime;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let reading = |at, kwh, context| {
        Energy::from_kwh(kwh).map(|e| MeterReading::new(at, e, Direction::Import, context))
    };
    // 7 kWh from 10:01 to 10:22: two quarter hours, no reading at 10:15.
    let series = MeterSeries::new(Direction::Import, vec![
        reading(datetime!(2026-01-02 10:01 +1), dec!(0), ReadingContext::TransactionBegin)?,
        reading(datetime!(2026-01-02 10:22 +1), dec!(7), ReadingContext::TransactionEnd)?,
    ])?;

    let split = split::into_quarter_hours(&series)?;
    assert_eq!(split.slots.len(), 2);
    assert!(split.conserves()); // exactly 7 kWh
    assert!(!split.fully_measured()); // the value at 10:15 is interpolated
    Ok(())
}
```

## The quarter-hour split

The split takes the register at each boundary once and subtracts, so nothing is lost or pushed into the last slot. A slot names its quarter hour `[A6 §IV.1]` and the part of it the readings cover.

| `Provenance` | The energy of the slot is | `fully_measured()` |
|---|---|---|
| `Measured` | read at the boundary (`Sample.Clock`) | yes |
| `Held` | flat, because the session says nothing flowed | yes |
| `Interpolated` | derived, assuming constant power between two readings | no |

- `Session::split` also cuts where the session's state changes and spreads energy over charging time only.
- `market_series` labels each period by its end, as German load profiles do `[PTB-A 50.7 §3.1.7.2]`.
- A day has 92, 96 or 100 quarter hours; a clock change needs no special case.
- Draw and feed-in are separate series and are never netted.
- Two readings of one instant that differ are refused.

## The session

A `Session` keeps when each state began and refuses a change out of order or after the end. `activity_throughout` says what a period is priced as `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`:

| `SessionState` | `Activity` | Priced as |
|---|---|---|
| `Charging` | `Charging` | charging time |
| `SuspendedByVehicle` (OCPP `SuspendedEV`) | `Parked` | occupancy |
| `SuspendedByOperator` (OCPP `SuspendedEVSE`, a § 14a limit) | `Withheld` | nothing |

`AuthPath::strongest_plausible_level` is the strongest identification a way to start can support. A CDR is refused when its signed record claims more `[OCMF Tab. 11]`:

| `AuthPath` | At most |
|---|---|
| `PlugAndCharge`, `LocalList` | secure `[OCMF Tab. 13, 15]` |
| `Roaming`, `RemoteCommand` | certified `[OCMF Tab. 14]` |
| `AdHoc` | trusted; there is no contract to certify |
| `AutoCharge` | hearsay: a MAC address is not authenticated |

**No card number in a session.** `TokenRef` takes a keyed digest of 64 hexadecimal characters and refuses a card UID or a contract ID. A UID stays with its card for life, so stored with every session it is a movement profile.

## The charging success rate

`success` counts how many attempts to charge ended in a bill. A failure has a cause: `Authorisation`, `Evidence`, `StationFault` or `Cancelled`. `Rate::percent` is `None` before the first attempt. `reliability` makes the month's report; its public form withholds every count below five and every value that would reveal one.

## MiSpeL: levy relief for bidirectional charging

`mispel::month` nets what the cars of a site fed back against what the site drew from the grid, under the *Abgrenzungsoption* of the Bundesnetzagentur's MiSpeL ruling (618-25-02): A2 with a meter behind the points, or A11 with the grid meter alone. It returns every numbered figure of Anlage 1.

`mispel::governed` gives the days a month's rules cover: from 21.10.2026 `[MiSpeL Tenor 8]`, and until 30.09.2027 only with the consent of the grid and metering operators `[MiSpeL Tenor 9]`.

A month is refused, with its rule, when

- a point outside the declared metering concept fed back `[MiSpeL A1 3.2.5]`;
- a quarter hour under A2 was interpolated `[MiSpeL A1 3.2.1]`;
- the grid meter's values miss a quarter hour or hold one twice;
- consent is missing, or an installation already assigned switches within a month `[MiSpeL A1 11]`.

The *Pauschaloption*, the market premium and stationary batteries are not covered.

## API at a glance

| Item | Purpose |
|---|---|
| `MeterReading`, `MeterSeries`, `ReadingContext` | cumulative readings of one register |
| `split::into_quarter_hours`, `split::into_periods` | the split; the second also takes your own cuts |
| `SessionSplit`, `Slot`, `Provenance` | the result |
| `Session`, `SessionState`, `StateChange`, `EndReason` | the session and its history |
| `Authorization`, `AuthPath`, `Subject`, `TokenRef` | how it started, and for whom |
| `success::{Tally, Daily, Rate}`, `reliability::Report` | the success rate, per day and per month |
| `mispel::{governed, covers, month}`, `mispel::Refusal` | the MiSpeL month, or why not |

No I/O, no clock. The feature `serde` (on by default) adds `Serialize` and `Deserialize`.

Background: [Settlement](https://hupe1980.github.io/emob/docs/settlement/) and [Bidirectional charging](https://hupe1980.github.io/emob/docs/bidirectional/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
