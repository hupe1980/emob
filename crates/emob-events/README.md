# emob-events

The CloudEvents emob sends: the `de.emob.*` catalogue, the payload types, and the envelope a sender builds and a receiver opens. For an ERP, a data warehouse or another platform that receives emob's events, and for emob's own daemons, from the same code.

[![crates.io](https://img.shields.io/crates/v/emob-events.svg)](https://crates.io/crates/emob-events) [![docs.rs](https://img.shields.io/docsrs/emob-events)](https://docs.rs/emob-events) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-events.svg)](#license)

```toml
[dependencies]
emob-events = { version = "0.11", features = ["envelope"] }
```

## Open what arrives

```rust
use emob_events::{cdr, envelope::open_as};

// After verifying the Standard Webhooks signature over `body`:
let event = open_as::<serde_json::Value>(&body, &cdr::ISSUED)?;
println!("{} for {}", event.kind, event.extensions["partitionkey"]);
```

`open_as` refuses, each with its own `Refusal`:

- a body that is not a CloudEvent;
- a `specversion` other than 1.0;
- another `dataschema` or another `type`;
- a missing `time` or `partitionkey`;
- a classification that is missing, unknown, or below the entry's (personal data is at least `confidential` under `GDPR`).

## Filter without parsing

With default features the crate has no dependencies and no `std`:

```rust
use emob_events::{EventType, matches};

let kind: &EventType = "de.emob.invoice.issued".parse()?;
assert!(matches("de.emob.invoice.*", kind.kind));
assert!(kind.classification.personal.is_some());   // confidential, GDPR
```

## Send

```rust
use emob_events::{Actor, cdr, envelope::{Cause, Emitter}};

let csmsd = Emitter::new("https://emob.example/tenants/swm/emob/csmsd");
let event = csmsd.event(id, &cdr::ISSUED, "session/S-1", &Cause::by(&Actor::Timer), at, data)?;
```

The entry decides `type`, `dataschema` and the least classification. An emitter may raise the classification and never lower it. Outside this crate an `EventType` cannot be written, so a type that is not in the catalogue cannot be sent. The partition key, the cause (`correlationid`, `causationid`, `authtype`, `authid`, `traceparent`) and the instant are arguments, so none of them can be left out. Nothing reads a clock or mints an id.

## Features

| Feature | Adds |
|---|---|
| (none) | the catalogue: `EventType`, `ALL`, `find`, `matches`, classifications, the role-contract URNs; `no_std`, no dependencies |
| `serde` | the payload types: `cdr::RetailAuthorization`, `session::Changed`, `point::Changed` |
| `envelope` | `envelope::{Emitter, CloudEvent, Cause, open, open_as}` and `Actor` |

The event types and their schemas are listed on the [interfaces page](https://hupe1980.github.io/emob/docs/interfaces/).

## License

MIT OR Apache-2.0
