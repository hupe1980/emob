# csmsd

The CSMS (charging station management system) for charge point operators: OCPP 1.6J, 2.0.1 and 2.1 stations connect to it, and each session's signed meter values become a priced charge record and a receipt the driver can verify.

## What it does

- **Stations.** One WebSocket endpoint for all three OCPP versions, with the security profiles 1 to 3 and station certificates. See [OCPP](https://hupe1980.github.io/emob/docs/ocpp/).
- **Who may charge.** It asks `empd`, and `roamd` for a card `empd` never issued. Without an answer in time the card is refused. A [Plug & Charge](https://hupe1980.github.io/emob/docs/plug-and-charge/) certificate is checked first, then its provider is asked. A payment at the station's own terminal needs no provider `[AFIR Art. 5(1)]`.
- **What is billed.** Only signed OCMF values that verify under a key in the estate `[MessEG §33]`, never a key or a number the station sends. A refused session keeps its reasons, each with its source.
- **The receipt** at `<public_url>/r/<token>`: verdict, energy, price, the transparency file and a check in the browser.
- **Delivery.** Each session with a provider goes to `billd`, `roamd` and your [`[[subscribers]]`](https://hupe1980.github.io/emob/docs/interfaces/) as a signed `de.emob.cdr.issued`, sent again until it is taken. A `4xx` that is final is recorded as refused.
- **Power.** It carries out the limits a site's [`sited`](../sited/README.md) sets under § 14a, admits remote starts on a shared [feeder](https://hupe1980.github.io/emob/docs/smart-charging/), and asks cars to [feed back](https://hupe1980.github.io/emob/docs/bidirectional/) on a plan.
- **Pages and reports.** The public price page of each point, the charging success rate, the month under MiSpeL and the [THG quota](https://hupe1980.github.io/emob/docs/compliance/).

Its state is a signed, encrypted journal: a restart loses nothing a station was told. With `[journal] store` on an object store a second instance [stands by](https://hupe1980.github.io/emob/docs/operate/). On `SIGTERM` it stops taking stations and gives running messages 15 seconds.

## The agents' gate

An agent in `[[agents]]` reaches a station through `POST /v1/csmsd/agent/calls` alone. emob's own agents run in [`agentd`](../agentd/README.md); an outside agent uses the same gate with a client, a key and a manifest of its own ([example](../../deploy/agents/support.yaml)). [How to sign a call](https://hupe1980.github.io/emob/docs/agents/).

A call is `{ "case", "tool", "station", "arguments" }`, at most 4 KiB, with an `Idempotency-Key` of at most 64 characters. The tools are `reset`, `unlock_connector` and `trigger_message`. The answer is `{ "call", "outcome", "reason" }`: `accepted`, `rejected`, `scheduled`, `not_supported`, `unknown` or `refused`.

| `reason` | The call is refused because |
|---|---|
| `signature_missing`, `signature_invalid`, `signature_expired` | it is not signed with this agent's key, over exactly this body, within five minutes `[RFC 9421]` |
| `not_granted`, `manifest_changed` | the manifest does not grant the command, or its file changed since `csmsd` started |
| `paused` | a person paused the agent |
| `other_party`, `unknown_station`, `offline` | the station is not the agent's to command, or not there |
| `unsettled` | an earlier agent command to the station is unanswered |
| `transaction_running` | somebody charges (reset, unlock) |
| `fault_for_a_person` | the station reported a hardware or safety fault, or an unknown one (reset, unlock) |
| `limit` | the station had `[csms] agent_actions_per_hour` commands (4) |
| `estate_limit` | all stations together had `[csms] agent_interventions_per_hour` resets and unlocks (20) |

- **Repeating a call** under its key returns the first answer and sends nothing.
- **A command without an answer** is `unknown`. No agent may command that station until it boots, reports its status, or a person releases it on the desk.
- **Text a station wrote is never returned** to an agent.
- Commands, refusals, pauses and signatures are in the signed journal. More than 120 calls an hour from one agent are answered `429` and not recorded.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | stations, meter keys, tariffs, `[csms]`, `[receipts]`, `[services]`, `[staff]`, `[[agents]]` and more ([example](../../deploy/estate.example.toml)) |
| `CSMSD_DATA_KEY` | **required** | 32 bytes, base64; encrypts the journal. Without it the journal cannot be read |
| `CSMSD_SIGNING_KEY` | **required** | 32 random bytes, base64; signs the journal's head |
| `EMOB_WEBHOOK_SECRET`, `EMOB_SERVICE_TOKEN` | **required** | the names `[services]` gives them: signs events, calls the other services |
| `CSMSD_BIND` | `127.0.0.1:9000` | OCPP. An address other than loopback needs `[csms] tls_cert`, or `tls_terminated_by_proxy = true` |
| `CSMSD_HTTP_BIND` | `127.0.0.1:9001` | HTTP |
| `EMOB_JOURNAL_DIR` | `./var` | the journal in `<dir>/csmsd`, and `receipt.key` |
| `LOG_FORMAT`, `RUST_LOG` | JSON, `info,csmsd=debug` | `LOG_FORMAT=text` for a terminal |

**Back up `receipt.key` with the journal**: receipt links are made with it.

`/readyz` answers `503` and names `key-registry` while the estate has no meter key.

`csmsd hash-password <1.6|2.0.1|2.1>` reads a station's password from stdin and prints the `password_hash` for the estate.

## Endpoints

Staff sign in at your [identity provider](https://hupe1980.github.io/emob/docs/sign-in/); "write" and "finance" are their roles. Lists return `{ total, items, older }`, 50 rows, at most 200 with `limit`.

**Public**

| Path | Purpose |
|---|---|
| OCPP WebSocket on `CSMSD_BIND` | the last segment of the path is the station's identity |
| `GET /p/{evse}`, `/p/{evse}.atom` | the point's price, and its versions as a feed |
| `GET /p/{evse}/providers/{party}/{plan}`, `/p/offers/{reference}` | a provider's plan at the point, and a published offer by its permanent reference |
| `GET /v1/csmsd/retail-offers/{point}/{provider}/{plan}` | the plan's current terms as JSON. Check the reference again before you bind an agreement to it |
| `GET /r/{token}`, `/r/{token}/transparenz.xml` | the receipt and its signed values |
| `GET /reliability`, `/reliability/{month}`, `/reliability/{month}.json` | published success rates |

Receipts and provider plans each answer 60 requests a second, then `429`.

**Staff**

| Path | Access | Purpose |
|---|---|---|
| `GET /v1/csmsd/today` | staff | success rate, refused sessions, silent stations and their networks |
| `GET /v1/csmsd/stations?q=&area=`, `GET /v1/csmsd/map?q=&area=` | staff | search the stations; the same as a map |
| `GET /v1/csmsd/stations/{identity}` | staff | one station with meters, firmware, certificate and last sessions |
| `POST /v1/csmsd/stations`, `PUT /v1/csmsd/stations/{identity}` | write | add or change a station; the password is in the first answer only |
| `POST /v1/csmsd/stations/{identity}/password`, `…/retire`, `…/certificate` | write | new password, retire, ask for a new certificate |
| `POST /v1/csmsd/stations/{identity}/notes`, `…/notes/{number}/remove` | write | notes |
| `POST /v1/csmsd/stations/{identity}/reservations`, `…/reservations/{number}/cancel` | write | hold the point for one card, 5 minutes to a day |
| `POST /v1/csmsd/stations/{identity}/agent-holds/{tool}/settle` | write | release a station from an agent's unanswered command |
| `POST /v1/csmsd/sessions/search`, `GET /v1/csmsd/sessions/{position}` | staff | find a session by the station's transaction ID; its evidence |
| `GET /v1/csmsd/reliability/{month}`, `POST …/publish` | staff, write | the month's success rate; publish it, for good |
| `GET /v1/csmsd/agents`, `POST /v1/csmsd/agents/{agent}/pause`, `…/resume` | staff, write | the agents and their last commands; pause one |
| `GET /v1/csmsd/quota/{year}`, `GET /v1/csmsd/quota/{year}/points/{digest}/file` | staff | the THG quota year and the file of the points |
| `GET /v1/csmsd/quota/{year}/vehicles/{digest}/file` | finance or write | the file of the vehicles, with personal data |
| `PUT /v1/csmsd/quota/{year}/declaration`, `…/supplies/{evse}`, `PUT` and `DELETE /v1/csmsd/quota-vehicles/{reference}` | finance or write | what the operator states |
| `POST /v1/csmsd/quota/{year}/{points\|vehicles}/make`, `…/filed` | finance or write | make the file; record that it was sent |
| `GET /v1/csmsd/feed-back`, `GET /v1/csmsd/feed-back/{site}/months/{month}`, `…/file` | staff | sites that feed back, a month's figures, the file for the grid operator |
| `PUT /v1/csmsd/feed-back/{site}/plan` | write | when cars feed back |
| `PUT /v1/csmsd/feed-back/{site}/months/{month}/grid`, `POST …/settle` | finance or write | the grid operator's values; settle the month |

**Services, sites and agents**

| Path | Access | Purpose |
|---|---|---|
| `GET /v1/csmsd/points`, `GET /v1/csmsd/public-points` | service | the public points for `roamd`, and with connector states for `poid` |
| `POST /v1/csmsd/stations/{identity}/start`, `…/stop`, `…/holds`, `…/holds/{number}/release` | service | a roaming partner's commands, from `roamd` |
| `GET /v1/csmsd/agents/{agent}/standing` | service | whether an agent is paused |
| `GET /v1/csmsd/head` | service or staff | the journal's signed head |
| `GET /v1/csmsd/sites/{site}`, `PUT /v1/csmsd/sites/{site}/stations/{identity}/limit` | the site's token | the stations of a § 14a site and their limit, for 60 to 600 seconds |
| `GET` and `PUT /v1/csmsd/feed-back-plans/{site}` | the site's plan token | the plan, for an energy management system |
| `POST /v1/csmsd/agent/calls` | agent | [the gate](#the-agents-gate) |
| `GET /v1/csmsd/agent/stations`, `…/refusals`, `…/offers` | agent, as its manifest grants | station states, refused sessions, prices |

## Run it

```console
just demo                                   # the whole estate with a driver and a receipt
eval "$(just dev-keys)" && just dev-ca      # keys and TLS certificates for this machine
EMOB_ESTATE=deploy/estate.example.toml cargo run -p csmsd
```

In the example estate `CP-1` is a security profile 2 station: address `wss://127.0.0.1:9000/ocpp/CP-1`, password `mock-station-secret` (as an OCPP 1.6 `AuthorizationKey`: `6d6f636b2d73746174696f6e2d736563726574`).

More: [Eichrecht and receipts](https://hupe1980.github.io/emob/docs/eichrecht/), [Operate emob](https://hupe1980.github.io/emob/docs/operate/) and the [OpenAPI document](../../schemas/openapi.json).

## License

MIT OR Apache-2.0
