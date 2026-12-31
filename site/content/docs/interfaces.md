+++
title = "Interfaces: HTTP API, CloudEvents and MCP"
description = "Connect emob to your ERP, data warehouse, sales or account platform: the OpenAPI document, signed CloudEvents over webhooks, orders, erasure and MCP."
weight = 21

[extra]
nav = "Interfaces"
+++

Other systems talk to emob over HTTP, signed CloudEvents and MCP. Every contract is published as a schema, so you can also replace one of emob's services with your own.

Download the [OpenAPI document](../../schemas/openapi.json). Each release also carries all schemas as `emob-interfaces.tar.gz`.

| I need to… | Contract | Served by |
|---|---|---|
| answer a charging authorisation | `POST /v1/authorize` with the service bearer | `empd` |
| supply a driver tariff | `GET /v1/driver-tariffs/{id}`, optionally with its version | `tariffd` |
| receive charge records and invoices | [events](#subscribe-to-events) | `csmsd`, `billd` |
| hand over an order | [`order@1`](#take-orders) to `POST /v1/empd/orders` | `empd` |
| have a person erased | [`erasure@1`](#answer-an-erasure) to `POST /v1/empd/erasures` | `empd` |
| bill emob's customers in my account system | [the handover](@/docs/settlement.md#the-handover-to-the-account-system); [konto](https://github.com/hupe1980/konto) receives it | `billd` |
| let an agent act on a station | `POST /v1/csmsd/agent/calls` ([agents](@/docs/agents.md)) | `csmsd` |
| ask about sessions, faults and disputes | [MCP](#connect-an-mcp-client) at `/mcp` | `deskd` |
| verify a meter signature offline | MCP tool `verify_meter_record` | `emob mcp` |

## Subscribe to events

Name each receiver in the estate, with its own secret and the types it takes:

```toml
[[subscribers]]
name = "warehouse"
url = "https://dwh.example.com/emob/events"  # https, or http on loopback only
secret_env = "WAREHOUSE_WEBHOOK_SECRET"      # whsec_…
types = ["de.emob.cdr.issued", "de.emob.invoice.*"]
```

| Type | From | Says | Schema |
|---|---|---|---|
| `de.emob.cdr.issued` | `csmsd` | a session was billed: record, card, signed values, station, receipt link | [JSON](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.issued.json) |
| `de.emob.cdr.received` | `roamd` | a partner's record of your driver's charge | [JSON](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.cdr.received.json) |
| `de.emob.invoice.issued` | `billd` | a partner invoice or cancellation, as XML | [JSON](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.invoice.issued.json) |
| `de.emob.session.changed` | `csmsd` | a partner's card started, charged or ended a session here | [JSON](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.changed.json) |
| `de.emob.session.refused` | `csmsd` | a session cannot be billed | [JSON](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.session.refused.json) |
| `de.emob.point.changed` | `csmsd` | a point's status changed | [JSON](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.point.changed.json) |
| `de.emob.card.changed` | `empd` | a card was activated, blocked, unblocked or ended | [JSON](https://hupe1980.github.io/emob/schemas/events/v1/de.emob.card.changed.json) |
| `de.emob.agreement.changed` | `empd` | a charging agreement became active, was suspended, resumed or ended | `urn:open-utility-stack:product-lifecycle:1` |
| `de.emob.order.changed` | `empd` | the state of an order you handed over | `urn:open-utility-stack:order:1` |
| `de.emob.customer.erased` | `empd` | a customer was erased, and what emob keeps | [`urn:open-utility-stack:erasure:1`](https://hupe1980.github.io/emob/schemas/contracts/erasure@1.schema.json) |
| `de.emob.erasure.answered` | `empd` | the answer to an erasure you sent | `urn:open-utility-stack:erasure:1:confirmation` |

`de.emob.cdr.issued` holds a card UID and a place: whoever subscribes receives personal data. A type emob does not send refuses the start.

Each event is a CloudEvent 1.0 in structured mode, signed per [Standard Webhooks](https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md). A receiver should:

1. check the signature and its timestamp over the exact bytes;
2. route by `dataschema`, and refuse an event without `dataclassification`;
3. deduplicate on `source` and `id`, and keep the order within one `partitionkey`;
4. acknowledge an event with `emobtest: true` without booking it;
5. answer `2xx` once it is stored.

`401`, `408`, `429`, a `5xx`, a redirect or no answer leaves the event pending until the next `retry_secs`. Any other `4xx` is a final refusal and is journalled. The [envelope](https://hupe1980.github.io/emob/schemas/events/v1/envelope.json) has its own schema; the crate [`emob-events`](https://crates.io/crates/emob-events) holds the catalogue.

`cargo xtask subscribers test warehouse` sends one signed sample per type.

### Fetch a missed event

```sh
emobtest recover "$BILLING_URL" --subscriber warehouse \
  --event-type de.emob.invoice.issued --id "$INVOICE_NUMBER" \
  --secret-env WAREHOUSE_SIGNING_SECRET > recovered.json
```

`csmsd` returns charge records and `billd` invoices, signed, with the original event id. `404` means that this subscriber was not a recipient at issue, or no longer takes the type. The signed timestamp may be five minutes old. When another organisation takes over a receiver, give it a new name: the recipient is recorded by name.

## Take orders

A sales or account platform hands contracts over as `order@1`. Give it a sender entry with its own key, and a subscriber entry **of the same name** for the outcomes:

```toml
[[senders]]
name = "esales"
secret_env = "ESALES_ORDER_SECRET"
dataschemas = ["urn:open-utility-stack:order:1:request"]

[[subscribers]]
name = "esales"
url = "https://esales.example.com/events"
secret_env = "ESALES_EVENTS_SECRET"
types = ["de.emob.order.changed", "de.emob.agreement.changed", "de.emob.card.changed"]
```

It posts to `POST /v1/empd/orders`, with `webhook-id` and `Idempotency-Key` set to the order's `client_reference`.

| Item | emob does |
|---|---|
| `add` | checks the account and the plan in `extensions["de.emob"]` (`point`, `plan`); the order waits under **Driver contracts** until an operator issues the card |
| `suspend` | refuses every card of the agreement at once |
| `resume` | lifts the suspension |
| `delete` | ends the agreement and its card |
| `modify`, `noChange` | nothing; the item fails with `order.invalid` |

The same reference and body get the same answer; another body under the reference gets `409`. `extensions["de.emob"].probe = true` checks an order and leaves nothing behind.

## Answer an erasure

A platform that gave emob personal data can ask for its erasure with `erasure@1`. Add `urn:open-utility-stack:erasure:1` to its `[[senders]]` entry, and `de.emob.erasure.answered` to its subscriber entry; the answer goes there and nowhere else. `empd` also answers in the request:

| emob holds | Answer |
|---|---|
| nothing | `none-held` |
| agreements or accounts, no portal access | `retained`: invoices and charge records, eight years |
| portal access | `pending`, due in a month (Art. 12(3) GDPR); a person confirms it on the desk's [Customer erasure](@/docs/desk.md#erase-customer-portal-access) page |

## Send invoices to the ERP

`billd` neither mails invoices nor speaks Peppol. It posts each partner invoice as `de.emob.invoice.issued` to your ERP or access point, with the invoice number as `webhook-id`:

```toml
[billing.delivery]
url = "https://erp.example.com/inbound/invoices"
secret_env = "BILLD_DELIVERY_SECRET"
syntax = "ubl"    # or "cii"
```

`2xx` marks the invoice delivered. A final `4xx` marks it rejected with the reason; the number stays used.

## Connect an MCP client

emob serves two MCP servers. Every tool is `read`; agents that act go through [their own gates](@/docs/agents.md). emob runs no language model.

**The desk**, for an operator's assistant: Streamable HTTP at `https://<desk>/mcp`, under the operator's own sign-in `[RFC 9728]`. The assistant sees what the operator sees, without card numbers. Set `[desk] public_url`: requests for another host are refused.

| Tool | Level | Answers |
|---|---|---|
| `find_sessions` | `read` | sessions with a station transaction id |
| `session` | `read` | one session's evidence, and why it was not billed |
| `faults` | `read` | silent stations and sessions refused today |
| `disputes` | `read` | charge records a roaming partner has not accepted |

```json
{ "mcpServers": { "emob-desk": { "type": "http", "url": "https://desk.example.com/mcp" } } }
```

**The CLI**, offline: command `emob`, arguments `["mcp"]`. Its tool `verify_meter_record` checks a signed OCMF record against a meter key you trust.

## Replace a service

[`emobtest`](@/docs/emobtest.md) checks your implementation against the contract and exits nonzero when it fails. Use test cards and test credentials.

```sh
emobtest conformance authorize "$PROVIDER_URL" --token-env SERVICE_TOKEN --known "$ACTIVE_CARD" --blocked "$BLOCKED_CARD"
emobtest conformance tariff "$TARIFF_URL" --tariff-id ad-hoc
emobtest conformance receiver "$CDR_CALLBACK" --secret-env CDR_SECRET
emobtest conformance mcp emob mcp
```

**Related:** [Settlement and the handover](@/docs/settlement.md) · [Agents](@/docs/agents.md) · [Architecture](@/docs/architecture.md)
