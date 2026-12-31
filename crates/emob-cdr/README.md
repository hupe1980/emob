# emob-cdr

Charge detail records (CDRs) for charge point operators and e-mobility providers: built from a session, priced from their own charging periods, tied to the signed meter values, checked on arrival and accepted exactly once.

[![crates.io](https://img.shields.io/crates/v/emob-cdr.svg)](https://crates.io/crates/emob-cdr) [![docs.rs](https://img.shields.io/docsrs/emob-cdr)](https://docs.rs/emob-cdr) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-cdr.svg)](#license)

```console
cargo add emob-cdr
```

## Example

```rust
use emob_cdr::{Acceptance, CdrBuilder, CdrLedger, validate};
use emob_core::{Currency, Direction, Energy, TimeZone};
use emob_session::{
    Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
};
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use rust_decimal::dec;
use time::macros::datetime;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (start, end) = (datetime!(2026-01-02 10:00 +1), datetime!(2026-01-02 10:30 +1));
    let mut session = Session::open(
        "s-1".parse()?,
        "DE*ABC*E00001".parse()?,
        Authorization::ad_hoc(),
        start,
    );
    session.transition_to(SessionState::Charging, start)?;
    let read = |at, kwh, context| {
        Energy::from_kwh(kwh).map(|e| MeterReading::new(at, e, Direction::Import, context))
    };
    session.attach_series(MeterSeries::new(Direction::Import, vec![
        read(start, dec!(100), ReadingContext::TransactionBegin)?,
        read(end, dec!(118), ReadingContext::TransactionEnd)?,
    ])?)?;
    session.end(end, EndReason::Local)?;

    let tariff = Tariff::simple(
        "ad-hoc".parse()?,
        Currency::EUR,
        TariffKind::AdHoc,
        TimeZone::new("Europe/Berlin")?,
        vec![PriceComponent::new(Dimension::Energy, dec!(0.49)).with_vat(dec!(19))],
    );
    let cdr = CdrBuilder::from_session(&session, Direction::Import)?
        .key("DE*ABC".parse()?, "cdr-1".parse()?)
        .rated_with(&tariff)
        .build()?;
    assert_eq!(cdr.total_cost().expect("priced").to_string(), "8.82 EUR");
    assert!(validate(&cdr).is_settleable());

    let mut ledger = CdrLedger::new();
    assert_eq!(ledger.accept(cdr.clone()), Acceptance::Stored);
    assert_eq!(ledger.accept(cdr), Acceptance::Duplicate);
    Ok(())
}
```

This record has no signed evidence, which `validate` reports as a warning. **A German invoice needs it** `[MessEG §33]`: pass `EvidenceRef::from_evidence` of a verified [`emob-eichrecht`](https://crates.io/crates/emob-eichrecht) `Evidence` to `CdrBuilder::evidence`.

## What the builder checks against the signed records

| Check | When it fails |
|---|---|
| the energy is verified `[MessEG §33]` | refused |
| the register's direction is the record's `[OCMF Tab. 25]` | refused |
| the identification is no stronger than the way the session started allows `[OCMF Tab. 11]` | refused |
| the clock vouches for a duration the tariff charges `[OCMF Tab. 19]` | refused; price the session per kWh |
| the meter marks no tariff change inside the session `[OCMF Tab. 7, TX=T]` | refused |
| a span is long enough for the clock, 60 s unless `clock` states better `[REA 6-A §3.1]` | the time charge is dropped, with a note |

- **One version prices a record**: the one in force at the start `[AFIR Art. 5(4)]`. `rated_with_history` picks it.
- **Occupancy after the last reading** is billed from the session's states, in periods without energy.
- **A period says what the car did**: `Charging`, `Parked` (priced as occupancy) or `Withheld` by the operator (not priced).
- **A reservation** is priced on its own, before the session `[OCPI 2.3.0]`; `total_cost` adds both.
- **A record never changes.** A correction is a new record that `supersedes` it.

## Energy fed back

A discharge is a record of its own, `Direction::Export`, and is never priced like a draw. `FeedBackCredit::of` is what it earns the driver: energy times the tariff's `feed_back` price. It needs verified evidence, and is `None` where the tariff pays nothing.

## Records from a partner

`validate` reports every problem in one pass and repairs nothing. Blocking are, among others, periods that do not add up, a price for more energy or minutes than the record states, and a session fee charged twice `[OCPI 2.3.0 §mod_tariffs_tariffdimensiontype_enum]`.

`CdrLedger::accept` answers for the key of party and ID:

| `Acceptance` | Meaning |
|---|---|
| `Stored` | new |
| `Duplicate` | the same record again |
| `Conflict` | another record under a known key; it names the difference |
| `Forked` | a second correction of the same record |

`live` iterates over what nothing supersedes: the records to bill. The ledger is in memory; storing it is yours.

`Cdr::rerated_with` prices a partner's record with your own tariff, through the same checks.

## API at a glance

| Item | Purpose |
|---|---|
| `CdrBuilder` | session to record: `key`, `evidence`, `rated_with`, `rated_with_history`, `reserved`, `supersedes`, `clock` |
| `Cdr`, `CdrKey`, `ChargingPeriod`, `Cost` | the record |
| `EvidenceRef` | the signed evidence, by digest |
| `FeedBackCredit` | what a discharge earns |
| `CdrLedger`, `Acceptance` | exactly-once acceptance |
| `validate`, `Report`, `Finding`, `Severity` | the check of a record |

No I/O, no clock. The feature `serde` (on by default) adds `Serialize` and `Deserialize`.

Background: [Settlement](https://hupe1980.github.io/emob/docs/settlement/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
