# empd

The e-mobility service provider (eMSP) daemon: driver contracts and charging cards, the real-time answer to "may this card charge here?", orders from other systems, and what a customer may see in the portal.

## What it does

- **Cards by reference.** A card's UID is sealed under `EMPD_DATA_KEY`; everything else uses a keyed digest of it. The read model and the logs show the reference, never the UID. The check digit of the contract ID is verified when a card is issued.
- **Real-time authorisation** `[OCPI 2.3.0 §mod_tokens]`: a blocked card, a contract out of force and an unknown card are refused with a reason. `empd` keeps no credit limit and never answers `NO_CREDIT`.
- **Agreements.** An operator issues a stocked card against one point and one plan. The agreement keeps the full tariff, fee schedule, VAT and payer it was made on; `billd` invoices from it.
- **Orders.** Another system can order, suspend, resume and delete cards with `order@1`; an operator issues each ordered card.
- **Portal access.** A customer is the hash of issuer and `sub` from the operator's identity provider; the name is never stored. A one-time code binds a person to an agreement or an account.
- **Erasure.** A privacy operator destroys the key of one person's portal grants. Requests from other systems arrive as `erasure@1` and are answered as events.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[parties]`, `[[contracts]]`, `[[card_stock]]`, `[[retail_accounts]]`, `[[public_plans]]`, `[portal]`, `[services]`, `[staff]`, `[[subscribers]]`, `[[senders]]` |
| `EMPD_DATA_KEY` | **required** | 32 bytes, base64; card references, sealed UIDs, withdrawal evidence, customer keys |
| `EMPD_SIGNING_KEY` | **required** | 32 random bytes, base64; signs the journal head |
| `EMOB_SERVICE_TOKEN` | **required** | what `csmsd` and `roamd` present |
| `EMPD_CUSTODY_DIR` | `custody/empd` | the customers' keys and erasure receipts, a persistent volume **outside** the journal backup |
| `EMPD_HTTP_BIND` | `127.0.0.1:9585` | HTTP |
| `EMOB_JOURNAL_DIR` | `./var` | the journal is `<dir>/empd` |

`[[contracts]]` seed the store once, on the first start.

**Backup and restore.** A journal is unreadable without its original `EMPD_DATA_KEY`, and `empd` does not start without the current custody directory it was bound to. Stop `empd` before you replace its journal and `.head`, and never restore an older custody directory: it holds keys of people who have been erased. Old copies, snapshots and exports of that directory belong in your erasure procedure.

## Endpoints

Request and response of the integration routes are in the [OpenAPI document](../../schemas/openapi.json).

### For services and other systems

| Path | Access | Purpose |
|---|---|---|
| `POST /v1/authorize` | service | may this card charge at this point now |
| `GET /v1/empd/tokens?offset=&limit=` | service | the cards `roamd` offers partners, at most 100 a page |
| `POST /v1/empd/orders` | signed sender | `order@1`, at most 64 KiB and 16 items; `202`, or `200` for a repeat; `409` for another body under the same reference; `429` at 1,000 orders waiting for a card |
| `POST /v1/empd/erasures` | signed sender | `erasure@1`, at most 64 KiB and 64 references; `202` with the first answer (`none-held`, `retained` or `pending`); `429` at 1,000 open requests |
| `GET /v1/empd/head` | service or staff | the journal's signed head |

A signed sender is a `[[senders]]` entry with its own Standard Webhooks key; the `webhook-id` of an order is its `Idempotency-Key`.

### For the desk

`GET` routes and lookups take any staff sign-in, changes one that may write, erasure the privacy role. A change is previewed first; the preview returns an `operation` that the same person confirms within five minutes. A repeated confirmation returns the original receipt, also after a restart. A preview changes nothing and does not survive a restart.

| Path | Purpose |
|---|---|
| `GET /v1/empd` | contracts and cards by reference, and the events not yet taken by a subscriber |
| `GET /v1/empd/orders` | orders waiting for a card |
| `POST /v1/empd/cards/lookup` | find cards by `visual` number, `emaid` or `reference`, 20 a page, with the last ten changes |
| `POST /v1/empd/cards/{preview,confirm}` | block a card (`lost`, `stolen`, `suspected_misuse`, `correction`) or unblock it (`recovered`, `cleared`, `correction`) |
| `GET /v1/empd/contracts/options` | the points, plans, payers and stocked cards on offer |
| `POST /v1/empd/contracts/{preview,confirm}` | issue a card with its agreement |
| `POST /v1/empd/contracts/lookup`, `/billing-agreements` | the accepted terms of an agreement; the agreements to invoice |
| `POST /v1/empd/contracts/change/{preview,confirm}` | replace a card or end an agreement |
| `POST /v1/empd/contracts/withdrawal/{intake,lookup,review,confirm}` | record a consumer's withdrawal and decide it (`hold`, `approve`, `decline`) |
| `POST /v1/empd/customer/{invitations,access,grants}` | for staff who may write: invite a customer, see what a customer holds, remove one grant |
| `POST /v1/empd/customer/erasure/{requests,status,review,confirm}` | open requests, and the erasure of one customer's portal access |

A blocked or replaced card is refused at the next online authorisation. A running session goes on, and a charger may still accept the card from its own offline cache.

An erasure ends portal access only: contracts, charging records and invoices follow their own retention, and the account at the identity provider is removed there. An approved withdrawal ends the agreement and its card; invoices already issued are reviewed in billing.

### For the portal

| Path | Access | Purpose |
|---|---|---|
| `POST /v1/empd/customer/me` | customer's access token | the accounts and agreements this person may see |
| `POST /v1/empd/customer/invitations/redeem` | customer's access token | redeem a code: 128 random bits, valid 14 days; `429` after five failed tries a minute |

## Run it

```console
eval "$(just dev-keys)"
EMOB_ESTATE=deploy/estate.example.toml cargo run -p empd
```

`just demo` runs it with data; `just up` runs the whole estate, `empd` on `localhost:8083`. More: [Sign-in](https://hupe1980.github.io/emob/docs/sign-in/), [Pricing](https://hupe1980.github.io/emob/docs/pricing/), [Integration](https://hupe1980.github.io/emob/docs/interfaces/).

## License

MIT OR Apache-2.0
