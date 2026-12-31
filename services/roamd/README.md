# roamd

The EV roaming node: OCPI 2.3.0, 2.2.1 and 2.1.1 in both directions. As a CPO it gives partner eMSPs locations, tariffs, sessions and charge detail records (CDRs) and takes their commands; as an eMSP it offers cards, answers real-time authorisations and receives sessions and CDRs. Built on [`emob-roam`](../../crates/emob-roam/README.md) and [`ocpi-kit`](https://crates.io/crates/ocpi-kit) 0.13.

The daemon speaks OCPI only. For a Hubject partner `emob_roam::oicp::cdr::to_oicp` builds the OICP document; sending it is yours.

## What it does

| | As CPO | As eMSP |
|---|---|---|
| credentials | registers with a partner (`register` in its `[[partners]]` entry) or is registered with | the same |
| offers | locations, tariffs, sessions and CDRs, only to the issuer of the card that charged | cards and their real-time authorisation, from `empd` |
| takes | cards (also pulled hourly), remote start, stop and reservation | sessions and CDRs, only for the CPOs the estate lists |
| passes on | commands to `csmsd` | accepted CDRs of its own drivers to `billd` |

- **A CDR goes to the card's issuer**: directly to a partner, else through a hub, else it is refused with the reason. The protocol is a field of the partner, never guessed.
- **An accepted CDR is final** `[OCPI 2.3.0 §mod_cdrs]`. `roamd` neither changes nor replaces it and sends no Credit CDR. One the partner refused waits for a person; one that got no answer, a `5xx`, `401`, `408` or `429` is sent again.
- **Two partners hold the same UID**: all holders are asked at once, and the card charges only when exactly one allows it. `GET /v1/roamd/today` lists such cards.
- **An unreachable partner delays no other**: each is served by a task of its own.

A received CDR gets one of these verdicts:

| Verdict | Meaning | What the sender does |
|---|---|---|
| `Accepted` | valid and new | nothing |
| `Duplicate` | already held, unchanged | nothing |
| `Conflicted` | already held, different | a person decides |
| `Disputed` | valid, but the claim does not hold here, for example a signature under another key | talk to the operator |
| `Rejected` | fails OCPI's own checks | fix it and send it again |
| `Unauthorised` | this credential may not send this CPO's records | ask the operator |

## Add a partner

1. Add a `[[partners]]` entry ([example](../../deploy/estate.example.toml)) with its party ID, `roles` (`["emsp"]` by default, `["cpo"]` for a CPO) and the variable that holds its Token A.
2. List in `cdr_owners` the further CPOs its platform sends records for. The platform must declare each of them in its credentials too.
3. Give the partner `<public_url>/ocpi/versions` and Token A. An eMSP role on OCPI 2.1.1 lives under `/ocpi/emsp/versions`.
4. Watch `GET /v1/roamd/registrations`. If Token A was spent on a failed attempt, `POST /v1/roamd/partners/{party}/reopen` opens the registration again.

**Addresses a partner names** are called only over `https` at public addresses, on every connection, redirect and page. `[roaming] reach_back_allow` lists hosts exempt from that, for a test network. Keep it empty in production.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[parties]`, `[[partners]]`, `[[stations]]`, `[[tariffs]]`, `[roaming]` (`public_url`, `reach_back_allow`), `[services]`, `[staff]` |
| `ROAMD_DATA_KEY` | **required** | 32 bytes, base64; seals the journal and the partners' tokens. Without it the journal cannot be read |
| `ROAMD_SIGNING_KEY` | **required** | 32 random bytes, base64; signs the journal head |
| the variables the estate names | **required** | each partner's Token A, the secret of the deliveries |
| `ROAMD_HTTP_BIND` | `127.0.0.1:9583` | HTTP |
| `EMOB_JOURNAL_DIR` | `./var` | the journal is `<dir>/roamd` |

## Endpoints

| Path | Access | Purpose |
|---|---|---|
| `/ocpi/versions`, `/ocpi/{version}/…` | partner's token | OCPI, every module above |
| `/ocpi/emsp/versions`, `/ocpi/emsp/2.1.1/…` | partner's token | OCPI 2.1.1 for a CPO partner |
| `POST /v1/deliveries` | signed event | `de.emob.cdr.issued` from `csmsd`, at most 1 MiB and five minutes old; `503` until the journal holds it |
| `POST /v1/roamd/authorize` | service | `csmsd` asks about a card `empd` never issued |
| `GET /v1/roamd/today?limit=` | staff | partners, records no partner accepted yet, cards two partners hold |
| `GET /v1/roamd/sessions` | staff | sessions at partners' stations, the card masked to four characters |
| `GET /v1/roamd/registrations` | staff | each partner's roles, cards and last push, and why a registration failed |
| `GET /v1/roamd/published` | staff | what partners read, and what OCPI could not carry |
| `POST /v1/roamd/partners/{party}/reopen` | staff who may write | open a partner's registration again |
| `GET /v1/roamd/head` | service or staff | the journal's signed head |

A partner may ask for 20 real-time authorisations a second and send 10 commands a minute.

## Run it

```console
just demo    # the estate with a registered OCPI partner
```

`just up` runs the whole estate, `roamd` on `localhost:8081`. More: [Roaming](https://hupe1980.github.io/emob/docs/roaming/) and the [OpenAPI document](../../schemas/openapi.json).

## License

MIT OR Apache-2.0
