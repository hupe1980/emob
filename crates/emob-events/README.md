# emob-events

The CloudEvents emob sends: the `de.emob.*` catalogue, the payload types, and the envelope a sender builds and a receiver opens. For an ERP, a data warehouse or another platform that receives emob's events, and for emob's own daemons, from the same code.

[![crates.io](https://img.shields.io/crates/v/emob-events.svg)](https://crates.io/crates/emob-events) [![docs.rs](https://img.shields.io/docsrs/emob-events)](https://docs.rs/emob-events) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-events.svg)](#license)

```toml
[dependencies]
emob-events = { version = "0.16", features = ["envelope"] }
```

## Open what arrives

```rust
use emob_events::{cdr, envelope::open_as};

// After verifying the Standard Webhooks signature over `body`:
let event = open_as::<serde_json::Value>(&body, &cdr::ISSUED)?;
println!("{} for {}", event.kind, event.extensions["partitionkey"]);
```

`open_as` reads the body with [`cloudevents-kit`](https://crates.io/crates/cloudevents-kit)'s strict reader first, the rules ems and the other platforms of the stack read by, and refuses:

- a body that is not one valid CloudEvent, another `specversion`, or a missing `time` or `partitionkey`: `Refusal::CloudEvent`, with the kit's stable `code()` and `attribute()`;
- another `dataschema` or another `type`;
- a classification that is missing, unknown, or below the entry's (personal data is at least `confidential` under `GDPR`). `dataregulation` is a comma-delimited list: `GDPR,ISO-27001` is personal data; an empty or spaced entry, or a `datacategory` without `GDPR`, is refused.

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

The entry decides `type`, `dataschema` and the least classification. An emitter may raise the classification and never lower it. The partition key, the cause (`correlationid`, `causationid`, `authtype`, `authid`, `traceparent`) and the instant are arguments, so none of them can be left out. A `traceparent` is written only when it is W3C Trace Context, and one that is not is dropped on reading, so it is never forwarded. Nothing reads a clock or mints an id.

## Role events

Every catalogue entry has a schema emob publishes. A fact that follows another
system's contract is a role event, declared by the daemon that sends it:

```rust
use emob_events::{Classification, EventType};

static ERASED: EventType = EventType::role(
    "de.emob.customer.erased",
    "urn:example:erasure:1",            // the contract's URN
    Classification::PERSONAL,
    "empd",
);
```

`EventType::role` is the only way to write an `EventType` outside this crate. It refuses at compile time a type outside `de.emob.`, a `dataschema` that is not a URN, and personal data below `confidential`.

## Features

| Feature | Adds |
|---|---|
| (none) | the catalogue: `EventType`, `ALL`, `find`, `matches`, classifications, `EventType::role`; `no_std`, no dependencies |
| `serde` | the payload types: `cdr::RetailAuthorization`, `session::Changed`, `point::Changed` |
| `envelope` | `envelope::{Emitter, CloudEvent, Cause, open, open_as}` and `Actor` |

The event types and their schemas are listed on the [interfaces page](https://hupe1980.github.io/emob/docs/interfaces/).

## License

MIT OR Apache-2.0
