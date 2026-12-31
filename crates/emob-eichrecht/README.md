# emob-eichrecht

Eichrecht for EV charging in Rust: verifies OCMF signed meter values against registered meter keys and says which part of a charging session, energy or time, may be billed under German calibration law.

[![crates.io](https://img.shields.io/crates/v/emob-eichrecht.svg)](https://crates.io/crates/emob-eichrecht) [![docs.rs](https://img.shields.io/docsrs/emob-eichrecht)](https://docs.rs/emob-eichrecht) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-eichrecht.svg)](#license)

```console
cargo add emob-eichrecht emob-core ocmf
```

## Example

```rust
use emob_core::Energy;
use emob_eichrecht::{Evidence, KeyRegistry};

/// The energy that may be billed, or the reasons it may not.
fn billable(
    texts: &[String],
    keys: &KeyRegistry,
    started: time::OffsetDateTime,
) -> Result<Energy, String> {
    let records = texts
        .iter()
        .map(|text| ocmf::Record::parse(text))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;

    let evidence = Evidence::assemble(&records, keys, started);
    evidence
        .billable_energy()
        .ok_or_else(|| evidence.reasons().collect::<Vec<_>>().join("; "))
}
```

`Evidence` is built only by running the whole check, and `billable_energy()` is `None` whenever anything about the energy is wrong. A customer may be billed for a measured value only if they can check it `[MessEG §33]`, `[PTB-A 50.7]`, `[REA 6-A]`.

## What is checked

| Question | Answered by |
|---|---|
| Did this key sign these bytes? | [`ocmf`](https://crates.io/crates/ocmf) |
| Is a record missing from the session? | `ocmf::session` |
| Is it the key of this meter at that time? | `KeyRegistry` |
| May the energy be billed? | `Evidence::billable_energy` |
| May the time be billed? | `Evidence::billable_duration` |

Energy and time are judged apart: an unsynchronised meter clock takes away the price per minute, not the price per kWh `[OCMF Tab. 19]`. Beyond the signature, a session does not bill when:

- its first and last reading are in different units, or not in an energy unit;
- both import and export moved in one session, unless you ask for one direction (`Evidence::assemble_for`);
- the identification level changes on the way `[OCMF Tab. 11]`;
- the cable loss is reported inconsistently `[OCMF Tab. 7, CL]`;
- the meter reports an error flag this build does not know.

`Evidence::findings` gives every problem typed: its kind, what it takes away and its citation, for a page that words them itself. `reasons` gives them as English sentences.

## Meter keys over time

A key arrives with its meter's paperwork, never from the station: a key sent beside a record proves only that the sender owns one. A replaced meter has two keys, each with its window `[from, until)`:

```rust
use emob_eichrecht::{ComponentRef, KeyRegistry, PublicKey, RegisteredKey, RegistryError};

fn replace(
    registry: &mut KeyRegistry,
    meter: ComponentRef,
    key: PublicKey,
    from: time::OffsetDateTime,
) -> Result<(), RegistryError> {
    let key = RegisteredKey {
        valid_from: Some(from),
        ..RegisteredKey::unbounded(key, "type approval DE-M-17-XYZ")
    };
    registry.insert(meter, key) // refuses an empty or overlapping window
}
```

## The customer's copy

`transparency::to_xml` writes the S.A.F.E. transparency file with the records that verified, and `from_xml` reads one. A driver checks it with the S.A.F.E. Transparenzsoftware, with [`emob verify`](https://crates.io/crates/emob) or on the receipt page.

## Limits

secp192r1, secp256r1, secp384r1 and secp256k1 are verified in pure Rust. The brainpool curves and secp192k1 are refused by name, never passed.

No I/O, no clock: the keys and every instant are arguments, so an old dispute replays exactly. The feature `serde` (on by default) serialises the parsed payload types.

Background: [the Eichrecht chain](https://hupe1980.github.io/emob/docs/eichrecht/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
