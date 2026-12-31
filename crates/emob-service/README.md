# emob-service

The service shell of the emob EV charging platform, for writing a Rust daemon that runs beside it: health probes, metrics, graceful shutdown, a hash-chained journal with erasable personal data, signed CloudEvents and webhooks, OpenID Connect sign-in and the shared estate file.

[![crates.io](https://img.shields.io/crates/v/emob-service.svg)](https://crates.io/crates/emob-service) [![docs.rs](https://img.shields.io/docsrs/emob-service)](https://docs.rs/emob-service) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-service.svg)](#license)

```toml
[dependencies]
emob-service = "0.20"
```

Its API follows emob's own daemons and may break in a minor version, so pin the minor version. To only receive emob's events, take [`emob-events`](https://crates.io/crates/emob-events).

## A complete service

```rust
use axum::{Router, routing::get};
use emob_service::{Readiness, Server, Shutdown, identity};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let me = identity!();
    emob_service::telemetry::init(me, "info");

    let readiness = Readiness::new().expecting("orders");
    // …load what the service needs, then:
    readiness.up("orders");

    let shutdown = Shutdown::new();
    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });

    // MYDAEMON_HTTP_BIND, else EMOB_HTTP_BIND, else this address.
    let address = emob_service::serve::bind_address("mydaemon", "127.0.0.1:9599")?;
    Server::new(me, readiness, shutdown)
        .with(Router::new().route("/v1/hello", get(|| async { "hello" })))
        .listen(address)
        .await?;
    Ok(())
}
```

`/livez`, `/readyz` and `/metrics` answer on their own port, the public one plus 100 (`MYDAEMON_OPS_BIND` moves it). The [service guide](https://hupe1980.github.io/emob/docs/service-sdk/) goes on with configuration and a journal, along the [heartbeat example](https://docs.rs/crate/emob-service/latest/source/examples/heartbeat.rs).

## State is a journal

A service appends facts and folds its state from them at start:

```rust
use emob_service::Actor;
use emob_service::journal::{Folded, Journal as _, JournalError, Kinded, Memory};

#[derive(Debug, serde::Serialize, serde::Deserialize)]
enum Fact {
    Counted(u32),
}

impl Kinded for Fact {
    fn kind(&self) -> &'static str {
        "counted"
    }
}

fn apply(total: &mut u64, fact: Fact) {
    let Fact::Counted(n) = fact;
    *total += u64::from(n);
}

fn main() -> Result<(), JournalError> {
    // `Store::open("dir")` keeps it on disk.
    let mut journal = Folded::open(0_u64, Memory::new(), apply)?;
    journal.record(&Actor::Timer, Fact::Counted(7))?; // durable before it returns
    assert_eq!(*journal.state(), 7);
    Ok(())
}
```

- The file is [factlog](https://hupe1980.github.io/factlog/)'s: JSON lines, each with the hash of the one before. An edited journal does not open.
- With a signing key every append also signs the journal's end, and a journal cut short does not open. `witness` compares those signed heads from outside.
- Every record names its `Actor`: a station, a partner, a person, an agent, a service or a timer.
- A field of type `Personal<T>` is kept encrypted beside the chain and can be erased; the chain still verifies.
- On an object store one instance writes and a standby takes over (`journal::Lease`).

## Modules

| Module | Purpose |
|---|---|
| `serve`, `health`, `shutdown`, `metrics`, `telemetry` | HTTP shell with security headers, probes, draining, OpenMetrics, JSON logs and OTLP traces |
| `config` | a TOML file, overridable from the environment |
| `estate` | the platform's one configuration file, `estate.toml`, and the secrets it names |
| `journal`, `head`, `witness`, `vault` | the journal, its signed head, the outside witness, encryption at rest |
| `cloudevent`, `webhook` | events of the [`emob-events`](https://crates.io/crates/emob-events) catalogue; Standard Webhooks signing, checking and sending |
| `recovery` | hands a subscriber an event again |
| `authority` | which OCPI party may read whose records; staff and agents by their access token |
| `oidc`, `session` | the OpenID Connect provider, and browser sessions with PKCE |
| `agent` | the signed calls of agents |
| `ui`, `page` | server-rendered pages in German and English, and bounded lists |
| `security_txt` | the deployment's `security.txt` `[RFC 9116]` |

## Environment

| Variable | Default | Purpose |
|---|---|---|
| `<DAEMON>_HTTP_BIND`, `EMOB_HTTP_BIND` | the daemon's loopback address | public listener |
| `<DAEMON>_OPS_BIND`, `EMOB_OPS_BIND` | public port + 100 | probes and metrics |
| `EMOB_ESTATE` | `./estate.toml` | the estate file |
| `EMOB_JOURNAL_DIR` | `var` | where journals live |
| `<DAEMON>_DATA_KEY` | none | 32 random bytes, base64: encrypts personal data |
| `<DAEMON>_SIGNING_KEY` | none | 32 random bytes, base64: signs the journal and its head |
| `LOG_FORMAT`, `RUST_LOG` | JSON, the daemon's filter | logs; `text` for a terminal |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | none | where traces go |

A lost data key loses what it encrypted. Keep both keys out of the journal's backup.

## Features

All are off by default.

| Feature | Adds |
|---|---|
| `agents` | reading an agent's manifest |
| `dataschema` | JSON Schema validators for emob's events |
| `meter-keys` | the estate's meter keys as an `emob_eichrecht::KeyRegistry` |
| `schema` | the estate file's JSON Schema |
| `local-idp` | an identity provider for tests; loopback only, never in a release |

Background: [Architecture](https://hupe1980.github.io/emob/docs/architecture/) and the [threat model](https://github.com/hupe1980/emob/blob/main/THREAT_MODEL.md). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
