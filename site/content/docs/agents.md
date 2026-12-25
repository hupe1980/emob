+++
title = "Agents on charging stations"
weight = 13
description = "Let a software agent reset a charge point, unlock a connector or ask for a status over OCPP, through a gate that refuses everything else and signs every call."

[extra]
state = "built"
nav = "Agents"
+++

A support agent, with or without a language model, can clear many station faults itself: a reset, a stuck connector, a missing status. emob lets it do those three things and nothing else. It cannot start or stop a charge, change a price or move money, whatever it is told.

emob runs no language model. You bring the agent; `csmsd` holds the gate.

## What can an agent do?

| Tool | What the station gets | Never |
|---|---|---|
| `reset` | OCPP 1.6 `Reset` *Soft*; 2.x `Reset` *OnIdle* | while a charge is running |
| `unlock_connector` | `UnlockConnector` | while a charge is running |
| `trigger_message` | `TriggerMessage` for `StatusNotification`, `Heartbeat`, `MeterValues` or `BootNotification` | any other message |

Which of the three an agent has is granted in its [agentplane](https://crates.io/crates/agentplane) manifest. `csmsd` then checks its own state: the station is the agent's own party's, it is online, no command to it is unanswered, and the hour's limit (`[csms] agent_actions_per_hour`, 4) is not used up.

## How do I let an agent in?

Give it a key, a token and a manifest. The [example manifest](https://github.com/hupe1980/emob/blob/main/deploy/agents/support.yaml) grants all three tools; delete the ones it should not have.

```sh
openssl rand -hex 32 > support.key
printf '302e020100300506032b657004220420%s' "$(cat support.key)" | xxd -r -p |
  openssl pkey -inform DER -pubout -outform DER | tail -c 32 | xxd -p -c 32     # its public_key
```

```toml
[csms]
agent_store = "agents.redb"        # the signed record of every call, one file per csmsd

[[agents]]
name       = "support"
party      = "DE*ABC"
token_env  = "EMOB_AGENT_SUPPORT_TOKEN"
key_file   = "support.key"
public_key = "<the 64 hex characters printed above>"
manifest   = "agents/support.yaml"
```

`cargo xtask check estate.toml` refuses a manifest that grants anything else, two agents that share a key, and a key that does not match.

## How does an agent call a station?

One call is one tool on one station, under the case the agent is working on:

```sh
curl -X POST "$CSMSD/v1/csmsd/agent/calls" \
  -H "Authorization: Bearer $EMOB_AGENT_SUPPORT_TOKEN" -H 'content-type: application/json' \
  -d '{ "case": "T-4711", "tool": "reset", "station": "CP-1", "arguments": {} }'
```

```json
{ "call": "…", "outcome": "accepted", "reason": null }
```

`outcome` is what the station said (`accepted`, `rejected`, `scheduled`, `not_supported`), `unknown` when it did not answer, or `refused` with a `reason` such as `not_granted`, `transaction_running` or `limit`. Text a station wrote is never passed on, so a station cannot talk to the agent.

## What if the station does not answer?

Nobody knows then whether the command arrived, so no agent may send that station another. Heute lists it under **An agent's unanswered commands**. The hold ends when the station boots or reports its status, or when a person has checked the station and releases it.

## Who did what?

Every call is in `csmsd`'s signed journal with the agent, the case, the body as sent and the outcome, and in the agent store as a run signed with the agent's key. Refusals are recorded like actions. An agent's token opens this one route; every other route of every daemon refuses it.

For an assistant that only reads sessions, faults and disputes, use the desk's [MCP server](@/docs/interfaces.md#connect-an-mcp-client).

**Related:** [Interfaces](@/docs/interfaces.md) · [OCPP](@/docs/ocpp.md) · [Run the estate](@/docs/run-the-estate.md)
