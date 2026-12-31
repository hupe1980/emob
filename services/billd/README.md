# billd

The billing service for charge point operators and e-mobility providers: it writes monthly EN 16931 or XRechnung e-invoices to roaming partners, and hands the closed months of drivers and fleets to the account system that bills them. It collects no money.

## What it does

- **Partner invoices.** Every hour it closes each ended month that has unbilled records: one invoice per partner and month, as UBL and CII. A record that arrives later goes on a supplement for its month `[UStG §14(4) Nr. 6]`. An invoice that breaks the rules of its standard is not issued and uses no number.
- **Numbers** are given once, in a series per year `[UStG §14(4) Nr. 4]`. A number stays used when the recipient rejects the invoice.
- **Cancel and reissue.** An issued invoice is never changed. A finance writer cancels it in full and issues a new one in one step `[UStDV §31(5)]`.
- **Drivers and fleets.** Staff review and close a month; its lines go to the account system, which issues the bill. Late usage makes a new revision.
- **Bookkeeping.** An accepted invoice is posted to a double-entry ledger. Accounts are chosen by role, so you map them to your chart of accounts.
- **The invoice page** at `<public_url>/i/<token>`. Who has the link can read it: treat it as confidential.

[Billing](https://hupe1980.github.io/emob/docs/settlement/) explains the rules, [the desk](https://hupe1980.github.io/emob/docs/desk/) the steps for your staff.

## Cancel and reissue an invoice

1. `POST /v1/billd/invoices/{number}/cancellation/preview` with `{ "reason", "reissue" }` returns both documents, the changed sessions and a `review`. It issues nothing.
2. `POST …/confirm` with the same fields and the `review` issues them. If anything changed since the preview, the answer is `409 changed`. Repeating a confirmation returns what it issued.

Without `reissue` the sessions are not billed again. The new invoice can be cancelled in turn, a cancellation cannot.

A corrected record opens a **proposal**. An agent whose manifest grants `billd/propose_cancellation` can prepare one with a [signed call](https://hupe1980.github.io/emob/docs/agents/); it cannot confirm. `billd` asks `csmsd` whether the agent is paused, and refuses without an answer within two seconds.

## Handover to the account system

With `[account_system]` set, `billd` sends to its API:

| What | Where |
|---|---|
| the account holder (`account-holder@1`) | `POST {url}/accounts/{account}/holder` |
| a closed month or a credit, as signed CloudEvents, at most 1,000 a batch | `POST {url}/events` |
| a partner invoice or cancellation: number, digest, dates, amounts per VAT rate | `POST {url}/receivables` |

Deliveries of one account go in order, and a repeat carries the same `webhook-id`. A partner invoice is handed over when its partner names an `account_system` account, after the ERP accepted it where `[billing.delivery]` is set.

| Answer | State | Then |
|---|---|---|
| `2xx` | `accepted` | the next one goes |
| none, `401`, `403`, `408`, `425`, `429`, `5xx`, `409` with `Retry-After` | `waiting` | sent again, at least every five minutes |
| any other, and `403 foreign_contract` | `refused` | the account, or that invoice, waits until a finance writer sends it again |

`billd` reads the account system's feed for the holder's delivery choice and for payments.

**Energy a car fed back** is a negative line of its own. `[billing] feed_back_vat = "not_subject"` states that a private person's feed-back is outside VAT. There is no default: without it a month with such a credit is held. A business needs a credit note `[UStG §14(2)]`, which `billd` does not issue; its record is set aside.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | the keys below ([example](../../deploy/estate.example.toml)) |
| `BILLD_DATA_KEY` | **required** | 32 bytes, base64; encrypts the journal. Without it the journal cannot be read |
| `BILLD_SIGNING_KEY` | **required** | 32 random bytes, base64; signs the journal's head |
| `EMOB_WEBHOOK_SECRET`, `EMOB_SERVICE_TOKEN` | **required** | the names `[services]` gives them: checks deliveries, calls the other services |
| the variable in `[billing.delivery] secret_env` | with that section | signs invoices sent to your ERP |
| the variables in `[account_system]` | with `[[retail_accounts]]` | `signing_secret_env` signs the batches, `producer_token_env` is the token for the other calls |
| `BILLD_HTTP_BIND` | `127.0.0.1:9584` | HTTP |
| `EMOB_JOURNAL_DIR` | `./var` | the journal in `<dir>/billd`, and `invoice.key` |
| `LOG_FORMAT`, `RUST_LOG` | JSON, `info,billd=debug` | `LOG_FORMAT=text` for a terminal |

**Back up `invoice.key` with the journal**: invoice links are made with it. Received records and closed months are erased after eight years `[AO §147(3)]` `[UStG §14b(1)]`.

| Estate key | Meaning |
|---|---|
| `[billing] seller`, `retail_seller`, `series`, `vat_rate` | who issues, and the number series |
| `[billing] time_zone` | where months, invoice dates and the year of a number are cut; `Europe/Berlin` |
| `[billing] iban`, `creditor_id` | your account for transfers (BT-84); your SEPA creditor identifier, for mandates (BT-90) |
| `[billing] contact` | `{ name, phone, email }` (BG-6), required by XRechnung |
| `[billing] public_url` | the origin of invoice links |
| `[billing] feed_back_vat` | `not_subject`; needed once a tariff states `feed_back` |
| `[billing.delivery]` | `url`, `secret_env`, `syntax` (`ubl` or `cii`): [send invoices to your ERP](https://hupe1980.github.io/emob/docs/interfaces/) |
| `[account_system]` | `url`, `signing_secret_env`, `producer_token_env`, `portal_url` |
| `[[partners]] specification` | `en16931` (default) or `xrechnung` |
| `[[partners]] buyer_reference` | the partner's reference; the Leitweg-ID of a public buyer (BT-10) |
| `[[partners]] mandate` | `{ reference, iban }` for a SEPA direct debit; without it the partner pays by transfer |
| `[[partners]] account_system` | `{ account, contract }`: where its invoices are owed |
| `electronic_address` | of the seller and of each partner's `billing` (BT-34, BT-49), required by XRechnung |

## Endpoints

| Path | Access | Purpose |
|---|---|---|
| `POST /v1/deliveries` | signed event | `de.emob.cdr.issued` from `csmsd`, `de.emob.cdr.received` from `roamd`; at most 1 MiB and five minutes old. An `emobtest` sample is answered `202` and never booked |
| `GET /i/{token}`, `/i/{token}/ubl.xml`, `/i/{token}/cii.xml` | the link | the invoice page and its two files; 60 requests a second, then `429` |
| `GET /v1/billd/today` | staff | refused deliveries, rejected invoices, stuck handovers, proposals |
| `GET /v1/billd/invoices`, `/v1/billd/invoices/{number}` | finance | partner invoices and cancellations |
| `POST /v1/billd/invoices/{number}/cancellation/preview` | finance | see [above](#cancel-and-reissue-an-invoice) |
| `POST /v1/billd/invoices/{number}/cancellation/confirm`, `…/dismiss` | finance and write | issue; or set a proposal aside |
| `GET`, `POST /v1/billd/invoices/{number}/cancellation/proposals`, `GET /v1/billd/cancellations` | agent, as its manifest grants | prepare a cancellation; what is proposed |
| `POST /v1/billd/retail/lookup`, `…/review`, `…/close` | staff; closing needs write | a driver's or fleet's month |
| `POST /v1/billd/adjustment/lookup`, `…/review`, `…/confirm` | finance and write | credit one billed line, never below zero |
| `POST /v1/billd/withdrawal/evidence`, `…/review`, `…/confirm` | write; crediting needs finance | credit the lines of a withdrawn agreement |
| `GET /v1/billd/handovers`, `POST /v1/billd/handovers/{reference}/resend` | finance; resending needs write | the handover to the account system |
| `POST /v1/billd/customer/history` | the customer's token | charging history, for the portal |
| `GET /v1/billd/head` | service or staff | the journal's signed head |

## Run it

```console
just demo                                   # the whole estate with an invoice
EMOB_ESTATE=deploy/estate.example.toml cargo run -p billd   # with the keys of `just dev-keys`
```

`just up` runs the whole estate in containers, `billd` on `localhost:8082`.

The rules of a document are in [`emob-billing`](../../crates/emob-billing/README.md), the ledger is [`doubleentry`](https://crates.io/crates/doubleentry). More: the [OpenAPI document](../../schemas/openapi.json).

## License

MIT OR Apache-2.0
