+++
title = "Build a service on emob-service"
weight = 22
description = "Write a Rust service that runs beside emob's own: probes, shutdown, a signed journal, CloudEvents and the estate file from the emob-service crate."

[extra]
nav = "Service SDK"
+++

[`emob-service`](https://crates.io/crates/emob-service) is the shell of every emob service. Use it for a service of your own that runs beside them: it gets the same probes, shutdown, journal, signed CloudEvents and estate file. Its API follows emob's services, so pin the minor version.

```toml
[dependencies]
emob-service = "0.20"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

## The heartbeat example

The [example](https://docs.rs/crate/emob-service/latest/source/examples/heartbeat.rs)
reads one file, records each start as a fact and serves the count. From an emob checkout:

```console
$ cargo run -p emob-service --example heartbeat -- --check-config
journal  target/heartbeat-journal
serves   http://127.0.0.1:9599/v1/heartbeat
probes   /livez /readyz /metrics on the public port + 100
$ cargo run -p emob-service --example heartbeat &
$ curl -s localhost:9599/v1/heartbeat
{"starts":1,"greeting":"still here"}
$ curl -s -o /dev/null -w '%{http_code}\n' localhost:9699/readyz
200
```

Stop it with Ctrl-C and start it again: `starts` is 2, the number of `Started` facts in the journal.

### 1. Configuration: one file, overridable from the environment

```rust
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config { journal: PathBuf, greeting: String }

let config: Config = emob_service::config::load(&path, "HEARTBEAT")?;
```

`HEARTBEAT_GREETING=hi` overrides `greeting`, and `HEARTBEAT_A__B` overrides a
nested `[a] b`. An override that would change a field's type is refused. A typo
in the file is refused with its name, because the struct denies unknown fields.
A variable that names no field is ignored.

### 2. State is the journal

```rust
#[derive(Serialize, Deserialize)]
enum Fact { Started { #[serde(with = "time::serde::rfc3339")] at: OffsetDateTime } }

let mut folded = Folded::open(Starts::default(), Store::open(&config.journal)?, apply)?;
folded.record(&Actor::Timer, Fact::Started { at: OffsetDateTime::now_utc() })?;
```

`Folded::open` replays every record through `apply` and checks the hash chain
on the way. An edited journal does not open. `record` appends before it
returns. A fact that could not be made durable was not decided, so the service
records first and answers after. Every record names its `Actor`: a station, a
service, an operator, or the timer.

For personal data, wrap the field in `journal::Personal<T>`. It is spooled
apart from the chain and can be erased without breaking it.

### 3. Serve, with probes on their own port

```rust
let readiness = Readiness::new().expecting("journal");
// …open the journal, then:
readiness.up("journal");

Server::new(me, readiness, shutdown).with(routes).listen(http).await?;
```

A service is ready only when everything it declared is up, and `/readyz` names
what is missing. The probes and metrics answer on the public port + 100
(`HEARTBEAT_OPS_BIND` to move it), never on the public port. On `SIGTERM` the
service stops reporting ready first, then drains.

## Beyond the example

| Need | Module |
|---|---|
| Who may read whose records (OCPI parties and capabilities) | `authority` |
| Emit a CloudEvent from a catalogue entry, with `partitionkey`, cause and instant | `cloudevent::Emitter`, with [`emob-events`](https://crates.io/crates/emob-events) |
| Check that an agent signed a call and is not paused; read its manifest (feature `agents`) | `agent` |
| Sign and verify Standard Webhooks; send with retries | `webhook` |
| Read emob's estate file | `estate` |
| Validate a payload against emob's event schemas, or a contract you bundle | `dataschema`, feature `dataschema` |
| A signed journal end for a witness; a standby on a shared store | `head`, `witness`, `journal` |
| Server-rendered pages in the stack's design | `ui`, `page` |
| JSON logs and OTLP traces | `telemetry` |

**Related:** [Architecture](@/docs/architecture.md) · [Interfaces](@/docs/interfaces.md) · [Operate emob](@/docs/operate.md)
