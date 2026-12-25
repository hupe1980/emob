+++
title = "Build a service on emob-service"
weight = 13
description = "Write a service that runs beside emob's daemons with the same probes, shutdown, journal, signed events and estate file, using the published emob-service crate."

[extra]
state = "built"
nav = "Service SDK"
+++

[`emob-service`](https://crates.io/crates/emob-service) is the shell every emob
daemon is built on. Use it when a service of your own should run beside them
and look the same to an operator:

- the same `/livez`, `/readyz` and `/metrics` on an operations port;
- the same shutdown, which drains before it stops;
- the same journal, from which state is rebuilt after a restart;
- the same signed CloudEvents and estate file.

It carries emob's own estate sections and `de.emob.*` event catalogue. Its API
follows emob's daemons, so pin the minor version.

```toml
[dependencies]
emob-service = "0.19"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

## The heartbeat example

The [example](https://docs.rs/crate/emob-service/latest/source/examples/heartbeat.rs)
is the smallest service that does all of it. It reads one file, records a fact
each time it starts and serves the count. From an emob checkout:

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

Stop it with Ctrl-C and start it again: `starts` is 2. The count was never
stored as a number. It is the number of `Started` facts in the journal.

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
A variable that names no field, such as `HEARTBEAT_HTTP_BIND`, is ignored.
The process inherited it, and the bind address reads it.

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
| Who may read whose records (OCPI parties, capabilities, attenuation) | `authority`, `policy` (Cedar, feature `policy`) |
| Emit a CloudEvent from a catalogue entry, with `partitionkey`, cause and instant | `cloudevent::Emitter`, with [`emob-events`](https://crates.io/crates/emob-events) |
| Sign and verify Standard Webhooks; send with retries | `webhook`, feature `webhook-client` |
| Read emob's estate file | `estate` |
| Validate a payload against emob's event schemas, or a contract you bundle | `dataschema`, feature `dataschema` |
| A signed journal end for a witness; a standby on a shared store | `head`, `witness`, `journal` |
| Server-rendered pages in the stack's design | `ui`, `page` |
| JSON logs and OTLP traces | `telemetry` |

The [architecture page](@/docs/architecture.md#the-daemon-shell-emob-service)
explains the authority model and the event envelope in detail.
