# emob-ocpp

From OCPP to a bill, for CSMS developers: turns the transaction events of an OCPP 1.6J, 2.0.1 or 2.1 charging station into a session made of its signed OCMF meter values, and carries tariffs, § 14a limits and discharge orders back to the station.

[![crates.io](https://img.shields.io/crates/v/emob-ocpp.svg)](https://crates.io/crates/emob-ocpp) [![docs.rs](https://img.shields.io/docsrs/emob-ocpp)](https://docs.rs/emob-ocpp) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-ocpp.svg)](#license)

```console
cargo add emob-ocpp
```

## Example

```rust
use emob_core::Direction;
use emob_ocpp::{SignedMeterValue, SignedReading, Transaction, TransactionEvent, fixtures};
use emob_session::{Authorization, EndReason};
use time::macros::datetime;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The example message of the Open Charge Alliance.
    let signed = SignedReading::new(
        SignedMeterValue::new(fixtures::OCA_OCMF),
        Some("Transaction.End".to_owned()),
    );
    let transaction = Transaction::new(
        "t-96".parse()?,
        "DE*SIM*E00001".parse()?,
        Authorization::ad_hoc(),
    )
    .with(TransactionEvent::started(datetime!(2023-05-19 15:52:39 +2), vec![]))
    .with(TransactionEvent::ended(
        datetime!(2023-05-19 15:53:58 +2),
        vec![signed],
        EndReason::Local,
    ));

    let assembled = transaction.assemble(Direction::Import)?;
    let energy = assembled.session.total(Direction::Import).expect("a draw");
    assert_eq!(energy.to_string(), "0.636 kWh");
    Ok(())
}
```

`emob_ocpp::kit::event_from` makes a `TransactionEvent` from the version-neutral `DomainEvent` of [`ocpp-kit`](https://crates.io/crates/ocpp-kit), which speaks the protocol.

**This crate does not verify signatures.** Hand `Assembled::records` to `Evidence::assemble` of [`emob-eichrecht`](https://crates.io/crates/emob-eichrecht) with keys from your own registry. The key a station sends is only a claim.

## From the station to the session

- **Only signed values count.** A `TransactionEvent` has no field for a numeric meter value. In the message above `meterStop` is 108814, the meter's lifetime register in Wh; the signed difference is 0.636 kWh `[OCA SMV §5.2]`.
- **Start, end and whether the car was charging come from the OCPP events**, the register from the signed record. Where a signed `S` marker `[OCMF Tab. 7, TX]` contradicts the events, `Assembled::charging_disagreements` says so.
- **A repeated message is counted once.** `Assembled::duplicates_dropped` says how many there were. Two different records under one pagination number are both kept, for the evidence check to refuse.
- **What a car fed back** is `Transaction::discharge`: signed, unsigned or nothing. Unsigned energy may not be paid for `[MessEG §33]`.

## From you to the station

**The price on the display** `[AFIR Art. 5(4)]`. `to_ocpp` writes an `emob_tariff::Tariff` as the OCPP 2.1 tariff for `SetDefaultTariff`, and `cost_updated` the running total for `CostUpdated`. What changes nothing that is charged, such as a missing field for `step_size`, is a note in the returned `Crossing`. What would charge the driver differently is refused:

| Refused | Why |
|---|---|
| a time price without an exact price per minute | OCPP has a price per minute only; 2.50 EUR/h is 0.041666… |
| two VAT rates in one dimension | OCPP has one list of tax rates per dimension |
| a session fee that depends on energy, power or duration | OCPP can tie it to the wall clock only |
| a reservation price, a restriction emob cannot evaluate | the station would show or apply it as the price of charging |

**Charging profiles**, for 1.6, 2.0.1 and 2.1:

| Type | Profile | Purpose |
|---|---|---|
| `StationLimit::standing` | station maximum, stack level 0, no end | what the station may draw when nobody steers it |
| `StationLimit::leased` | station maximum, stack level 1, ends by itself | a grid operator's limit now `[BK6-22-300 Ziff. 4.6]`; without renewal the station falls back to the standing one |
| `StartProfile::of` | `TxProfile` with a limit and a delay | a remote start admitted by an `emob_smart::Feeder` |
| `feed_back::discharge_request` | `TxProfile` with `CentralSetpoint`, OCPP 2.1 only | asks a car to feed back a power for a limited time |

`StationLimit` rounds down to whole watts. `in_amps` is the same limit for a station that refuses watts, `on_phases` states the phases; OCPP assumes three. The other two return `None` for a power OCPP cannot carry exactly.

## API at a glance

| Item | Purpose |
|---|---|
| `Transaction`, `TransactionEvent`, `SignedReading`, `Assembled` | events in, session and records out |
| `Transaction::discharge`, `Discharge` | what a transaction fed back |
| `kit` | from `ocpp-kit`'s events to this vocabulary |
| `record_of` | the OCMF record of one signed value |
| `to_ocpp`, `cost_updated` | tariff and running cost for OCPP 2.1 |
| `StationLimit`, `StartProfile` | charging profiles per version |
| `feed_back::{car, discharge_request, release_request}` | what a car says of itself in `NotifyEVChargingNeeds`, the order to feed back, and taking it back |
| `command`, `fault` | reset, unlock and trigger per version, and which fault a reset may answer |

No I/O, no clock. The feature `serde` (on by default) adds `Serialize` and `Deserialize`.

Background: [OCPP](https://hupe1980.github.io/emob/docs/ocpp/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
