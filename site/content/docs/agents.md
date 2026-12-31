+++
title = "Agents that do the work"
weight = 13
description = "emob's agents bring faulted charge points back, find the meter behind refused sessions and prepare corrected invoices, inside limits the services enforce."

[extra]
nav = "Agents"
+++

emob brings five agents. They reset a stuck station, find the one meter behind four hundred refused sessions and prepare the cancellation of an invoice whose record was corrected. What moves money, a person confirms.

They run in `agentd` and call no language model.

## What do the agents do?

| Agent | Does by itself | Leaves to you on Heute |
|---|---|---|
| Station recovery | asks a faulted station for its state, resets or unlocks it while nobody charges, and checks that the point is available again | hardware and safety faults, a fault that stays after two attempts or comes back within an hour |
| Evidence triage | groups refused sessions by meter and cause | the meter to exchange or the key to register |
| Tariff review | checks every point's prices, now and announced, against `[AFIR Art. 5(4)]` | the tariff to change |
| Compliance sweep | judges every point against each duty in force or coming | the duty to meet, with date and citation, and the duties your estate says nothing about |
| Invoice correction | has the cancellation prepared when a record on an invoice was corrected | the confirmation |

A station is recovered when `csmsd` sees its point available, not when it accepted the reset.

## Where do I see what they did?

On **Heute**. The queue holds what an agent could not settle: what it found, what it tried and what to do next. One finding is one entry; it goes away when its cause is gone. The panel **Agents** lists each agent, what it did last and a switch to pause it. Text an agent made says so.

## What can an agent never do?

- Reset or unlock while somebody charges, or for a hardware or safety fault.
- Send more than 4 commands an hour to one station, or 20 resets and unlocks an hour in all (`[csms] agent_actions_per_hour`, `agent_interventions_per_hour`).
- Send a station another command while one is unanswered. Nobody knows then whether it arrived, so the station waits until it boots, reports its status or a person releases it on Heute.
- Confirm its own proposal, change a price, a contract, a power limit, firmware or a configuration.

The service that owns the effect enforces this, so it holds even if `agentd` is taken over. `csmsd` and `billd` check the agent's signature, its manifest and whether you paused it. `csmsd` then holds a command to its own state of the station, and `billd` keeps a proposal that only a person with the finance and write roles can confirm.

## How do I set them up?

Register one client per agent at your staff provider (client credentials, audience `[staff] agent_audience`), then name them in the estate:

```toml
[services]
agentd = "http://127.0.0.1:9580"   # csmsd tells it of a faulted point and a refused session

[[agents]]
name = "station_recovery"
party = "DE*ABC"
client_id = "station_recovery"
client_secret_env = "STATION_RECOVERY_CLIENT_SECRET"
signing_key_env = "STATION_RECOVERY_SIGNING_KEY"
public_key = "79hINgioDMFJLkFjN5VFEOnOLlb47vLxV582AKegoTo="

[agentd]
review_minutes = 15                # how often the agents look themselves, in case an event was lost
```

Station recovery and invoice correction act, so each signs with a key of its own: put 32 random bytes in base64 (`openssl rand -base64 32`) in `<AGENT>_SIGNING_KEY`, and `agentd keys` prints the `public_key` for the estate. The other three only read and need no key.

The [example estate](https://github.com/hupe1980/emob/blob/main/deploy/estate.example.toml) has all five. Take a block out and that agent is gone. `manifest = "…"` names a file of your own that grants less. `cargo xtask check estate.toml` refuses one that grants anything an agent has no code for.

## How do I stop an agent?

Press **Pause** beside it on Heute; that takes the write role. `csmsd` keeps the pause and its journal names you. From then on `csmsd` refuses the agent's commands, `billd` its proposals, and `agentd` starts no work for it. When `csmsd` cannot be asked, `billd` and `agentd` act as if the agent were paused.

## Can I let an agent of my own in?

Yes, through the same gate. Give it a client at the provider, a key and a manifest; the [example](https://github.com/hupe1980/emob/blob/main/deploy/agents/support.yaml) grants all three commands, delete the ones it should not have. Without a `client_secret_env` emob does not run it.

```toml
[[agents]]
name      = "support"
party     = "DE*ABC"
client_id = "support"
manifest  = "agents/support.yaml"
public_key = "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo="
```

One call is one command to one station, under the case the agent is working on:

```http
POST /v1/csmsd/agent/calls
Authorization: Bearer <token>
Idempotency-Key: T-4711-1

{ "case": "T-4711", "tool": "reset", "station": "CP-1", "arguments": {} }
```

```json
{ "call": "…", "outcome": "accepted", "reason": null }
```

| Command | What the station gets |
|---|---|
| `reset` | OCPP 1.6 `Reset` *Soft*; 2.x `Reset` *OnIdle* |
| `unlock_connector` | `UnlockConnector` |
| `trigger_message` | `TriggerMessage` for `StatusNotification`, `Heartbeat`, `MeterValues` or `BootNotification` |

`outcome` is what the station said (`accepted`, `rejected`, `scheduled`, `not_supported`), `unknown` when it did not answer, or `refused` with a `reason` such as `not_granted`, `transaction_running` or `paused`. Sign and repeat a call under its `Idempotency-Key` and you get the first answer; the station gets nothing twice. Text a station wrote is never passed on, so a station cannot talk to the agent.

## How does an agent sign a call?

With its Ed25519 key, as an HTTP message signature `[RFC 9421]` over the method, the path, the body's digest and the `Idempotency-Key`. In Python, with `requests` and `cryptography`:

```python
import base64, hashlib, json, os, time
import requests
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

b64 = lambda data: base64.b64encode(data).decode()
key = Ed25519PrivateKey.from_private_bytes(base64.b64decode(os.environ["SUPPORT_SIGNING_KEY"]))

path, once = "/v1/csmsd/agent/calls", "T-4711-1"
body = json.dumps({"case": "T-4711", "tool": "reset", "station": "CP-1", "arguments": {}}).encode()

digest = f"sha-256=:{b64(hashlib.sha256(body).digest())}:"
signed = ('("@method" "@path" "content-digest" "idempotency-key")'
          f';created={int(time.time())};keyid="support";alg="ed25519"')
base = "\n".join(['"@method": POST', f'"@path": {path}', f'"content-digest": {digest}',
                  f'"idempotency-key": {once}', f'"@signature-params": {signed}'])

answer = requests.post(os.environ["CSMSD"] + path, data=body, headers={
    "Authorization": f"Bearer {os.environ['TOKEN']}", "Content-Type": "application/json",
    "Idempotency-Key": once, "Content-Digest": digest,
    "Signature-Input": f"sig={signed}", "Signature": f"sig=:{b64(key.sign(base.encode()))}:"})
print(answer.json())
```

`keyid` is the agent's name in the estate. A signature counts for five minutes around `created`. A missing, wrong or late one is refused as `signature_missing`, `signature_invalid` or `signature_expired`. Reads are not signed.

## Who did what?

Every call is in `csmsd`'s signed journal with the agent, the case, the body and signature as sent and the outcome; `billd` keeps the same of a proposal. The services hold only the agent's public key, so none of them can have made the call itself. Refusals are recorded like actions. An agent's token opens only the agents' routes; every other route refuses it.

For an assistant that only reads sessions, faults and disputes, use the desk's [MCP server](@/docs/interfaces.md#connect-an-mcp-client).

**Related:** [Interfaces](@/docs/interfaces.md) · [OCPP](@/docs/ocpp.md) · [Run the estate](@/docs/run-the-estate.md)
