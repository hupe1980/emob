# emob-core

E-mobility domain types for EV charging back offices in Rust: EVSE IDs, eMAIDs and OCPI party ids, exact decimal energy and money, time zones, and the AFIR, Eichrecht, PAngV and NIS2 duties of a charge point operator as dated, cited rules.

[![crates.io](https://img.shields.io/crates/v/emob-core.svg)](https://crates.io/crates/emob-core) [![docs.rs](https://img.shields.io/docsrs/emob-core)](https://docs.rs/emob-core) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-core.svg)](#license)

```console
cargo add emob-core
```

## Is this charge point compliant on 1 January 2027?

```rust
use emob_core::obligation::{Verdict, assess};
use emob_core::station::{AdHocPayment, ChargePointProfile, V2gCommunication};
use time::macros::date;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut point = ChargePointProfile::bare("DE*AB7*E840*6487".parse()?, date!(2026-06-01));
    point.ad_hoc_payment = AdHocPayment::CardReader;
    point.v2g = V2gCommunication::both_generations();

    let report = assess(&point, date!(2027-01-01));
    for finding in report.failing() {
        println!("{} — {}", finding.obligation.citation, finding.obligation.remedy);
    }
    assert_eq!(report.verdict(), Verdict::Failing); // the data and register duties are open
    Ok(())
}
```

The calendar holds **52 duties** from AFIR and Delegated Regulation (EU) 2025/656, the German LSV, PAngV, MessEG and MessEV, the THG quota, the MiSpeL rules for bidirectional charging, and NIS2 and the CRA. Each has a citation, a date window, a test of whether it applies and a test of whether it is met.

| Subject | Function |
|---|---|
| `ChargePointProfile`: one charge point | `assess` |
| `ProviderProfile`: an e-mobility provider | `assess_provider` |
| `UndertakingProfile`: the company | `assess_undertaking` |

- A duty that does not bind a point is not reported as failing. `starting_between` lists the duties that begin in a date range.
- Some entries are entitlements (`Consequence::ForgoneEntitlement`), such as the THG quota: missing one breaks nothing and leaves money unclaimed.
- `ChargePointProfile::eichfrist()` computes the verification period of the meter `[MessEV §34(2)]`.

It is a software check, not legal advice. [Compliance](https://hupe1980.github.io/emob/docs/compliance/) lists every duty.

## Identifiers

An identifier is written back exactly as it arrived; two spellings of one charge point are equal.

```rust
use emob_core::{Emaid, EvseId};

fn main() -> Result<(), emob_core::IdError> {
    let separated: EvseId = "DE*AB7*E840*6487".parse()?;
    let packed: EvseId = "DEAB7E8406487".parse()?;
    assert_eq!(separated, packed);
    assert_eq!(packed.to_string(), "DEAB7E8406487");

    // A contract id's check digit is checked, or computed where it is missing.
    let contract: Emaid = "NL-TNM-000122045-U".parse()?;
    assert_eq!(contract, "NLTNM000122045".parse()?);
    assert!("NL-TNM-000122045-X".parse::<Emaid>().is_err());
    Ok(())
}
```

`Emaid` reads the ISO 15118-1, eMI3 and DIN SPEC 91286 forms; `to_emi3()` and `to_din()` convert between the last two. `PartyId` reads `DE*ABC`, `DE-ABC` and `DEABC` as one party. An error names the position and never repeats the id, so it is safe to log.

## Energy, money and time

```rust
use emob_core::{Energy, TimeZone};
use rust_decimal::dec;
use time::macros::{date, datetime, time};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // A meter's resolution is kept.
    let drawn = (Energy::from_kwh(dec!(2965.100))? - Energy::from_kwh(dec!(2935.600))?)?;
    assert_eq!(drawn.to_string(), "29.500 kWh");

    // A night tariff is local time at the charge point, not a UTC offset.
    let berlin = TimeZone::new("Europe/Berlin")?;
    assert_eq!(berlin.local(datetime!(2026-07-02 21:00 +0)).time, time!(23:00));
    assert_eq!(berlin.instants_at(date!(2026-10-25), time!(2:30)).len(), 2); // the clocks go back
    Ok(())
}
```

- `Energy` is never negative; `Direction` says which way it flowed, so feeding back never cancels a draw.
- `Money` carries its `Currency` and rounds to that currency's minor unit. Adding two currencies is an error.
- The tz database is compiled in: every machine gives the same answer.

## API at a glance

| Item | Purpose |
|---|---|
| `EvseId`, `Emaid`, `PartyId`, `SessionId`, `CdrId`, `TariffId` | identifiers that keep their text |
| `Energy`, `Money`, `Currency`, `Direction` | exact quantities |
| `apportion` | the share of a meter reading or a price up to a point inside a period |
| `QuarterHour`, `ClockResolution` | the settlement grid |
| `Activity` | charging, parked by the vehicle, or withheld by the station: what an idle fee may charge for |
| `IdentificationStrength` | how surely a driver was identified `[OCMF Tab. 11]` |
| `TimeZone`, `Local` | IANA zones |
| `obligation`, `station` | the calendar and the profiles it judges |
| `Crossing`, `Note` | a translated document with the list of what the target format could not carry |
| `wire` | serde helpers for RFC 3339 instants, dates and times |

No I/O, no clock, no binary floats: every instant is an argument. The feature `serde` (on by default) adds `Serialize` and `Deserialize`; a value the constructor would refuse is refused on reading too.

Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
