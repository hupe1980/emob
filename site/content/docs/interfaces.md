+++
title = "Interfaces: replace an integration"
description = "emob's HTTP, CloudEvents and MCP contracts for authorization, tariffs, CDRs, invoices and erasure: who serves each, and how to test a replacement."
weight = 13
+++

Each contract below is published as OpenAPI, a CloudEvents schema or an MCP tool list, and emob's own service is one implementation of it: another that passes the same checks can take its place.

Download the [OpenAPI document](../../schemas/openapi.json) to inspect the endpoints, request bodies, authentication and responses. Keep its sibling schema files beside it when resolving references offline. Each tagged release bundles the complete directory in `emob-interfaces.tar.gz`. Read `interface-checks.txt` for results from the running estate and `image-checks.txt` for results from the packaged CLI and tariff service.

| I need to… | Contract | Reference implementation |
|---|---|---|
| Answer a charging authorization | `POST /v1/authorize` with the CSMS service bearer | `empd` |
| Supply a public driver tariff | `GET /v1/driver-tariffs/{id}`, optionally followed by its version fingerprint | `tariffd` |
| Receive a settled charge detail record | Signed `de.emob.cdr.issued` at the configured callback URL | `csmsd` sends to subscribers, `billd` and `roamd` |
| Receive an issued invoice | Signed `de.emob.invoice.issued`, with the XML document in `data` | `billd` sends to subscribers |
| Bill emob's customers | `account-holder@1` at `POST /accounts/{account}/holder`; signed `bill-section@1` and `rated-charge@1` batches at `POST /events`; your `GET /feed` with delivery changes and payment outcomes ([handover](@/docs/settlement.md#the-handover-to-the-account-system)) | `billd` sends; [konto](https://github.com/hupe1980/konto) receives |
| Sign customers in | OpenID Connect with JWT access tokens ([sign-in](@/docs/sign-in.md)) | your provider |
| Let a software agent act on a station | `POST /v1/csmsd/agent/calls` with the agent's own token ([agents](@/docs/agents.md)) | `csmsd` |
| Erase a person you sent emob | Signed `erasure@1` to `POST /v1/empd/erasures`; the answer is `de.emob.erasure.answered` at your own subscription | `empd` |
| Learn that emob erased a customer | Signed `de.emob.customer.erased` (`erasure@1`) | `empd` sends to subscribers |
| Recover one missed delivery | Signed `POST /v1/subscriber-events/recover` with its original event ID | `csmsd` for charge records, `billd` for invoices |
| Verify a meter signature offline | MCP tool `verify_meter_record` (`read`), over local stdio | `emob mcp` |
| Let an operator's assistant read sessions, faults and disputes | MCP over Streamable HTTP at `/mcp`, operator bearer, every tool `read` | `deskd` |

The authorization, tariff and delivery contracts allow another implementation to serve the same clients. Browser pages use their own staff or customer credentials. Stations and roaming partners use their respective OCPP and OCPI protocol interfaces.

## How do I check a replacement?

Install `emobtest` and point the appropriate probe at your service. Use dedicated fixture credentials and known test cards. Each check reports the observed behavior and exits nonzero if the contract fails.

```sh
emobtest conformance authorize "$PROVIDER_URL" --token-env SERVICE_TOKEN --known "$ACTIVE_CARD" --blocked "$BLOCKED_CARD"
emobtest conformance tariff "$TARIFF_URL" --tariff-id ad-hoc
emobtest conformance receiver "$CDR_CALLBACK" --secret-env CDR_SECRET
emobtest conformance receiver "$INVOICE_CALLBACK" --secret-env INVOICE_SECRET --event-type de.emob.invoice.issued
emobtest conformance mcp emob mcp
```

Check the signature and timestamp over the exact request bytes before processing an event. Use the CloudEvent source and ID for deduplication, and route by `dataschema`. Refuse an event without `dataclassification`; every emob event is `confidential` under GDPR. Book a genuine delivery once. A signed sample carries the `emobtest` extension and should be acknowledged without booking. [Envelope](../../schemas/events/v1/envelope.json) · [Charge detail record](../../schemas/events/v1/de.emob.cdr.issued.json) · [Issued invoice](../../schemas/events/v1/de.emob.invoice.issued.json) · [`erasure@1`](../../schemas/contracts/erasure@1.schema.json), copied unchanged from the Open Utility Stack

## How do I recover a missed event?

Point the recovery client at the issuer and name the environment variable holding your subscriber’s signing secret. On success, stdout contains the verified CloudEvent. A failure exits nonzero and sends the reason to stderr.

```sh
emobtest recover "$BILLING_URL" --subscriber warehouse \
  --event-type de.emob.invoice.issued --id "$INVOICE_NUMBER" \
  --secret-env WAREHOUSE_SIGNING_SECRET > recovered.json
```

The request uses a fresh signature. The response carries its own signature, original event ID and business document. Receipt and invoice-page links reflect the configured public origin. Reading an event leaves delivery acknowledgements and the books untouched.

| Response | What to check |
|---|---|
| 400 | Send the four fields described by OpenAPI, including the `recover` purpose. |
| 401 | Check the subscriber name, key, signature and clock. The freshness window is five minutes. |
| 404 | Check the issuer, event type and original ID. The subscriber must have been a recipient at issue and still subscribe to this type. |
| 413 | The recovery request exceeds 4096 bytes. Send the ID in the request and read the document from the response. |

Give each subscriber a distinct secret and stable name. Rotate its key when credentials change. Assign a new name when the recipient organization changes, because the historical recipient is recorded by name.

## Connect an MCP client

emob serves two MCP servers. Every tool declares its level in `_meta["x-mcp"]`, and every tool is `read`: no tool moves money, changes a contract or card, or switches a station. An agent that acts on stations goes through [its own gate](@/docs/agents.md), not through MCP. emob runs no language model itself. Whoever puts an assistant in front of a person owes them the AI notice.

**The desk**, for an operator's assistant: Streamable HTTP at `https://<desk>/mcp`, with `Authorization: Bearer <operator token>`, the operator's own credential. The assistant sees what that operator sees on the desk, and nothing that identifies a card. Set `[desk] public_url` to the address operators use; requests for any other host are refused (DNS rebinding).

| Tool | Level | Answers |
|---|---|---|
| `find_sessions` | `read` | sessions with a station transaction id, newest first, with the position for `session` |
| `session` | `read` | one session's evidence: times, meter frames seen and missing, billed or not, and why it failed in plain words with the paragraph it breaks |
| `faults` | `read` | stations that stopped reporting, with their note and reservation, and sessions refused today with why |
| `disputes` | `read` | charge records a roaming partner has not accepted, with the partner's reason |

```json
{ "mcpServers": { "emob-desk": { "type": "http", "url": "https://desk.example.com/mcp",
  "headers": { "Authorization": "Bearer ${EMOB_OPERATOR_TOKEN}" } } } }
```

**The CLI**, offline: set the server command to `emob` and its arguments to `["mcp"]`. Its one tool, `verify_meter_record` (`read`), checks a signed OCMF record against an independently trusted meter public key. It reads its arguments over stdio and needs no estate credentials. [CLI configuration](https://github.com/hupe1980/emob/tree/main/crates/emob)

## Verify the source checkout

Run `just interfaces` with Rust, Python, uv, OpenSSL and just installed. It builds the current kit, validates the contracts, starts a throwaway estate, exercises the replacement ports and checks MCP. The release workflow also builds every Bake target and runs the MCP probe against the packaged CLI with networking disabled and checks current and versioned tariff responses from the tariff service image.
