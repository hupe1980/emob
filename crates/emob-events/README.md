# emob-events

CloudEvents for EV charging: the types, schemas and payloads emob sends (`de.emob.cdr.issued`, `de.emob.invoice.issued` and more), for an ERP, a data warehouse or any other system that receives them.

[![crates.io](https://img.shields.io/crates/v/emob-events.svg)](https://crates.io/crates/emob-events) [![docs.rs](https://img.shields.io/docsrs/emob-events)](https://docs.rs/emob-events) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-events.svg)](#license)

```toml
[dependencies]
emob-events = { version = "0.20", features = ["envelope"] }
```

## Receive an event

```rust
use emob_events::cdr;
use emob_events::envelope::{Refusal, open_as};

/// `body` is a delivery whose Standard Webhooks signature you verified.
fn take(body: &[u8]) -> Result<(), Refusal> {
    let event = open_as::<serde_json::Value>(body, &cdr::ISSUED)?;
    println!("{} {}: {}", event.id, event.kind, event.data["id"]);
    Ok(())
}
```

`open_as` refuses a body that is no valid CloudEvent, another type or schema, and a classification that is missing or lower than the catalogue's: a record with personal data is at least `confidential` and names `GDPR`. `Refusal::CloudEvent` carries the stable code of [`cloudevents-kit`](https://crates.io/crates/cloudevents-kit).

## Look up a type

This needs no feature, no dependency and no `std`:

```rust
use emob_events::{EventType, Level, matches};

fn main() {
    let issued: &EventType = "de.emob.cdr.issued".parse().expect("a type emob sends");
    assert_eq!(issued.classification.level, Level::Confidential);
    assert!(matches("de.emob.cdr.*", issued.kind));
    assert!("de.emob.cdr.invented".parse::<&EventType>().is_err());
}
```

`ALL` is the whole catalogue. The [interfaces page](https://hupe1980.github.io/emob/docs/interfaces/) lists the types with their JSON Schemas.

## Send an event

```rust
use emob_events::envelope::{Cause, CloudEvent, Emitter, Envelope};
use emob_events::{Actor, cdr};

fn issued(at: time::OffsetDateTime) -> Result<CloudEvent<&'static str>, Envelope> {
    let csmsd = Emitter::new("https://emob.example/tenants/swm/emob/csmsd");
    csmsd.event("cdr-1", &cdr::ISSUED, "session/S-1", &Cause::by(&Actor::Timer), at, "the record")
}
```

The catalogue entry sets `type`, `dataschema` and the lowest classification, which a sender may only raise. Id, partition key, cause and time are arguments: nothing reads a clock. An event that follows another system's contract is declared with `EventType::role`, which checks it at compile time.

## Features

| Feature | Adds |
|---|---|
| none | the catalogue: `EventType`, `ALL`, `find`, `matches`, the classification; `no_std`, no dependencies |
| `serde` | the payload types in `cdr`, `session` and `point` |
| `envelope` | `envelope::{Emitter, CloudEvent, Cause, open, open_as}` and `Actor` |

Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
