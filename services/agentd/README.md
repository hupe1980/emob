# agentd

emob's agents at work: they bring faulted charge points back, find the meter behind refused sessions, check tariffs and duties, and prepare corrected invoices. What they did and what they leave to a person stands on the desk's Heute page. No language model is called.

## The five agents

| Agent | Woken by | Does | Leaves to a person |
|---|---|---|---|
| `station_recovery` | a point reported faulted | asks the station for its state, resets or unlocks it while nobody charges, and checks that the point is available again | a fault no reset may clear, one that stays after two attempts, one that comes back within an hour |
| `evidence_triage` | a session refused for its evidence | groups refused sessions by meter and cause | the meter to exchange, the key to register |
| `tariff_review` | the interval | names the points whose tariff `[AFIR Art. 5(4)]` forbids, now or from a later version | the tariff to change |
| `compliance_sweep` | the interval, once a day | judges every point against each duty in force or coming | the duty to meet, with date and citation, and one question about what the estate does not state |
| `invoice_correction` | the interval | has `billd` prepare the cancellation of an invoice whose record was corrected | the confirmation, with the finance and write roles |

The interval is `[agentd] review_minutes` (15). Every agent also looks for itself then, so a lost event only costs time. One finding is one entry on Heute: updated while it stands, closed when it is gone.

## What an agent may do

Its manifest in [`agents/`](agents) names what wakes it, its tools and its limits. A manifest that grants a tool the agent has no code for stops the start.

The service that owns an effect checks each command again, so `agentd` cannot do more than a manifest grants even if it is taken over:

- **`csmsd`** sends commands to stations, within [the agents' gate](../csmsd/README.md#the-agents-gate).
- **`billd`** keeps a proposal. No agent's token can confirm it.

Each agent signs its commands with its own key, of which the services know the public half only, and has its own client at the staff provider, so every journal names the agent that acted. No tool changes a price, a contract, a power limit, firmware or a configuration.

**To stop an agent**, pause it on Heute (write role). `csmsd` keeps the pause and refuses its commands, `billd` its proposals. When `csmsd` cannot say whether an agent is paused, `billd` refuses and `agentd` starts nothing.

**After a crash** an interrupted run goes on where it stood. A repeated command returns the first answer and sends nothing. A command without an answer is not repeated: the station waits for a person, its next status or its next boot.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[[agents]]`, `[agentd]`, `[services]`, `[staff]` ([example](../../deploy/estate.example.toml)) |
| `AGENTD_SIGNING_KEY` | **required** | 32 random bytes, base64; signs the journal's head |
| `EMOB_WEBHOOK_SECRET`, `EMOB_SERVICE_TOKEN` | **required** | the names `[services]` gives them: checks `csmsd`'s events, calls the other services |
| `<AGENT>_CLIENT_SECRET` | **required** | one per agent; the name is its `client_secret_env` |
| `<AGENT>_SIGNING_KEY` | **required** for `station_recovery` and `invoice_correction` | 32 random bytes, base64; the name is its `signing_key_env`. `agentd keys` prints the `public_key` for the estate |
| `AGENTD_HTTP_BIND` | `127.0.0.1:9580` | HTTP |
| `EMOB_JOURNAL_DIR` | `./var` | the signed journal in `<dir>/agentd`, the runs in `<dir>/agentd.runs` |

Take an `[[agents]]` block out and that agent is gone. One without a `client_secret_env` is an outside agent: `agentd` does not run it, `csmsd` lets it in.

## Endpoints

| Path | Access | Purpose |
|---|---|---|
| `POST /webhook` | signed event | `csmsd`'s events, answered once the work is recorded. A repeated event opens nothing |
| `GET /v1/agentd/today` | staff | the agents, their findings and what they did last |
| `GET /v1/agentd/head` | service or staff | the journal's signed head |

## Run it

```console
just demo    # CP-1 reports a fault, station_recovery resets it, Heute shows it
```

`just up` runs the whole estate, `agentd` on `localhost:8086`. More: [Agents that do the work](https://hupe1980.github.io/emob/docs/agents/).

## License

MIT OR Apache-2.0
