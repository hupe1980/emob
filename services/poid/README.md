# poid

The daemon that publishes a charge point operator's static and dynamic data to the national access point (in Germany the Mobilithek) as DATEX II, as AFIR requires `[AFIR Art. 20(2)]`.

## What it does

- Reads the public points from `csmsd`'s registry and the prices from the estate's tariffs. Each location becomes one site; each point's price is the tariff version in force at that moment, under the stable rate ID `<EVSE>-ADHOC`.
- Sends the static table at start and every hour over mutual TLS. Only a direct `2xx` counts as accepted. `400` names the document, `401` and `403` the certificate, `404` the publication; everything else is tried again next round.
- Sends the dynamic status as timestamped changes, and as a complete snapshot after the table changes, after six hours or after 3,500 changes.
- Sends no status before a table was accepted: a status names a point at the version the access point holds.
- Checks every document before it is sent, for example a price in one time zone at a site in another.

A price the profile cannot state, such as `0.589` per kWh, leaves only its own points without a price; the log and the desk name the tariff. When the last public point retires, `poid` sends an empty dynamic snapshot and the static offer has to be withdrawn by hand: the German profile needs at least one site.

An accepted push proves that the access point took the data, not that a map shows it.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[parties]`, `[[stations]]`, `[[tariffs]]`, `[mobilithek]`, `[services]`, `[desk]`, `[staff]` |
| `POID_NAP_IDENTIFIER` | **required** | the identifier the national access point issued to the operator |
| `POID_SIGNING_KEY` | **required** | 32 random bytes, base64; signs the journal head |
| `POID_HTTP_BIND` | `127.0.0.1:9582` | HTTP |
| `EMOB_JOURNAL_DIR` | `./var` | the journal is `<dir>/poid` |

`[mobilithek]` holds `url`, `dynamic_url`, `client_cert` and `client_key`. Without it nothing is sent.

## Endpoints

| Path | Access | Answers |
|---|---|---|
| `GET /v1/poid` | staff | the points and the last accepted snapshot |
| `GET /v1/poid/dynamic` | staff | last attempt and acceptance, age of what is outstanding, missed deadlines |
| `GET /v1/poid/head` | service or staff | the journal's signed head |

## Run it

```console
source .env    # credentials from `just dev-keys`
cargo run -p poid
```

`just up` runs the whole estate; `poid` is on `localhost:8084`. More: [Locations and the national access point](https://hupe1980.github.io/emob/docs/locations/). The documents are built by [`emob-poi`](../../crates/emob-poi/README.md).

## License

MIT OR Apache-2.0
