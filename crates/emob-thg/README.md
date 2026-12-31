# emob-thg

The German GHG quota (THG-Quote) for EV charging in Rust: checks which charge points and vehicles qualify under the 38. BImSchV and builds the notification for the Umweltbundesamt from signed meter values.

[![crates.io](https://img.shields.io/crates/v/emob-thg.svg)](https://crates.io/crates/emob-thg) [![docs.rs](https://img.shields.io/docsrs/emob-thg)](https://docs.rs/emob-thg) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-thg.svg)](#license)

```console
cargo add emob-thg
```

## Example

The year of a charge point operator, as the rows of the authority's form:

```rust
use emob_thg::{ClaimBuilder, EmissionValues, Operator, Point, ThgError, Withdrawals, form};

fn year_2026(
    records: &emob_cdr::CdrLedger,
    operator: Operator,
    points: &[Point],
) -> Result<String, ThgError> {
    let values = EmissionValues::for_year(2026, &[])?;
    let withdrawals = Withdrawals::of(records.live()); // by point and German year

    let mut claim = ClaimBuilder::new(operator, values)?;
    for point in points {
        claim.point(point, &withdrawals.at(&point.profile.evse_id, 2026))?;
    }
    let claim = claim.build()?.value;
    println!("{} MWh, due {}", claim.megawatt_hours(), claim.deadline());
    Ok(form::points_csv(&claim))
}
```

## What counts

- Only energy whose signature verified. The rest is kept apart in `Withdrawn::unsigned` and never filed. Energy fed back does not count `[38k §5(1)]`.
- Only points that meet every condition of `[38k §6(3)]` and carry what the form requires. `Point::gaps` lists what is missing, each with its `fix()`.
- Each point once a year `[38k §8(1) S. 3]`, and a corrected record once.
- The year is German time; a session over New Year is split by the quarter hours its meter read `[38k §6(1)]`.
- Electricity from the operator's own solar or wind plant counts at its lower emissions only with all three proofs of `[38k §5(5)]` (`DirectEvidence`); without them, at the grid's.

## Two routes

| | Public charge points `[38k §6]` | Vehicles `[38k §7]` |
|---|---|---|
| Filed by | the operator | the registered holder |
| Quantity | signed energy | an announced estimate per vehicle |
| Proof | the meter's signature | a registration certificate less than a year old |
| Deadline `[38k §8(1) S. 1]` | 28 February of the following year | 15 November of the year |
| Counted | 3 times, falling to 2 and 1 `[38k §5(3)]` | 4 times for M3 and N3 from 2027 `[38k §7(6)]` |
| Builder | `ClaimBuilder` | `VehicleClaimBuilder` |

A designated third party may file either `[38k §5(2)]`.

The emissions per kWh and the estimates per vehicle are announced in the Bundesanzeiger. `EmissionValues` holds 2026 and 2027, `Estimates` those from 2027; state a newer announcement as an argument. A year without values is refused.

The crate stops at the energy and the kg CO₂e the authority certifies `[38k §8(2)]`: it states no price. It is software, not legal advice.

## API at a glance

| Item | Purpose |
|---|---|
| `Withdrawals`, `Withdrawn` | signed, unsigned and returned energy by point and year |
| `Operator`, `Point`, `PointGap` | who files, a charge point and what it misses |
| `ClaimBuilder`, `Claim` | the notification for points |
| `Vehicle`, `Certificate`, `VehicleGap` | a vehicle and what it misses |
| `VehicleClaimBuilder`, `VehicleClaim` | the notification for vehicles |
| `EmissionValues`, `Estimates`, `RenewableSource` | the announced values |
| `counting_factor`, `VehicleClass`, `Route` | factors and deadlines |
| `form` | the authority's columns as CSV, and the cover sheet's sums |

No I/O, no clock: every date is an argument. The feature `serde` (on by default) adds `Serialize` and `Deserialize`.

Background: [Compliance](https://hupe1980.github.io/emob/docs/compliance/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
