# tariffd

The daemon that serves a charge point operator's ad-hoc EV charging tariffs as documents a seller can import, and checks that every price reaches all three audiences before it takes effect.

| Audience | Wire | Duty | Delivered by |
|---|---|---|---|
| the driver at the point, before the start | OCPP 2.1 `SetDefaultTariff` | `[AFIR Art. 5(4)]` | `csmsd` |
| roaming partners | OCPI | the roaming contract | `roamd` |
| the national access point | DATEX II | `[AFIR Art. 20(2)(f)]` | `poid` |

- Every tariff comes from the same `[[tariffs]]` that `csmsd` rates sessions with.
- One hour before a version takes effect, `tariffd` checks that it can be stated on all three wires. One that cannot, for example an hourly rate with no exact price per minute, is reported in the log by name.
- A version is known by the fingerprint of its content. The same numbers are the same version; an edit under the same id is a new one.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[parties]`, `[[tariffs]]`, `[staff]` |
| `TARIFFD_HTTP_BIND` | `127.0.0.1:9581` | HTTP |

## Endpoints

| Path | Access | Answers |
|---|---|---|
| `GET /v1/driver-tariffs/{id}` | public | the version in force: components with unit and basis, worked totals and the tariff itself ([schema](../../schemas/driver-tariff.v1.json)) |
| `GET /v1/driver-tariffs/{id}/{version}` | public | the version with that fingerprint |
| `GET /v1/tariffd` | staff | the tariffs it publishes |

## Run it

```console
source .env    # credentials from `just dev-keys`
cargo run -p tariffd
```

`just up` runs the whole estate; `tariffd` is on `localhost:8085`. More: [Pricing](https://hupe1980.github.io/emob/docs/pricing/) and the [OpenAPI document](../../schemas/openapi.json).

## License

MIT OR Apache-2.0
