+++
title = "Run emob: demo, estate file and Docker Compose"
weight = 2
description = "Try the open-source CSMS with just demo, start all ten services with just dev or Docker Compose, and configure stations, tariffs and partners in one file."

[extra]
nav = "Run the estate"
+++

One command, `just demo`, plays a morning on your machine: three simulated stations, signed meter values, a roaming partner and the month's invoice. `just dev` starts all ten services from one configuration file, the **estate**, and keeps their state.

## Try it: `just demo`

```console
git clone https://github.com/hupe1980/emob && cd emob
just doctor      # what is missing, and the command that installs it
just demo
```

You need Rust, [`just`](https://just.systems) and `openssl`. Without Rust, `just demo` runs the released `ghcr.io/hupe1980/emob-tools` image; on Docker Desktop, enable host networking first (Settings → Resources → Network).

The stations speak OCPP 1.6, 2.0.1 and 2.1 over TLS, and their simulated meters sign real OCMF. Seven sessions are billed, one with a forged value is refused, a blocked card is declined, and an agent brings a faulted station back. The demo prints these links as it goes:

| Link | What it opens |
|---|---|
| Heute | the [operator desk](@/docs/desk.md); sign in as **Ada**, or as **Ben** who only reads |
| Customer portal | a driver's agreements and receipts; sign in as **Mika** |
| Receipt | what a driver's phone opens for one session |
| Inbox | the charge records the roaming partner received over OCPI |
| Invoice | the partner's monthly invoice with its EN 16931 files |

Ctrl-C ends it. Everything binds to loopback; secrets and journals are made for the run and deleted with it.

| Flag | Meaning |
|---|---|
| `--seed N` | meters and energies (default 2026); the same seed gives the same records |
| `--clock RFC3339` | the simulated start |
| `--speed N\|max` | how fast the clock runs (default 60) |
| `--check` | play at full speed, assert every outcome, exit `1` if one differs |

## Run it from source: `just dev`

```console
just dev
```

The first run writes fresh secrets to `.env` (gitignored) and development TLS certificates to `target/dev-tls/`. It checks the estate, starts every service, waits until each is ready and prints the addresses. Journals and logs are in `var/`. Ctrl-C stops everything; the state stays.

While the estate names no identity provider of its own, a local one signs you in as Ada or Ben. The example's § 14a site gets a [simulated control box](@/docs/smart-charging.md#set-up-a-site).

## Run it in containers: `just up`

```console
just dev-keys > .env   # once; losing these keys loses the data
just up                # the released images; `just up --build` builds them here
just demo-down         # stop and DELETE every journal, those of `just dev` too
```

Images are `ghcr.io/hupe1980/emob-<service>:<version>` for `linux/amd64` and `linux/arm64`, with build provenance. Compose reads `deploy/estate.compose.toml`. Before real use, name your [identity provider](@/docs/sign-in.md), your certificates and your public addresses there, and read [Operate emob](@/docs/operate.md).

## What runs: ten services

| Service | Does | From source | Compose |
|---|---|---|---|
| `csmsd` | stations, sessions, receipts, price pages | OCPP `:9000`, HTTP `:9001` | `:9000`, `:8080` |
| `empd` | driver contracts, cards, authorisation | `:9585` | `:8083` |
| `billd` | partner invoices, customers' closed months | `:9584` | `:8082` |
| `roamd` | OCPI roaming | `:9583` | `:8081` |
| `tariffd` | published tariffs | `:9581` | `:8085` |
| `poid` | the public data feed for the Mobilithek | `:9582` | `:8084` |
| `sited` | § 14a at one site | `:9586`, EEBUS `:4712` | `:8087`, `:4712`, profile `site` |
| `agentd` | the [agents](@/docs/agents.md) | `:9580` | `:8086` |
| `deskd` | the operator desk; the journal witness | `:9587` | `:8088` |
| `portald` | the customer portal | `:9589` | `:8089` |

How they talk to each other is in [Architecture](@/docs/architecture.md).

## The estate file

Every service reads its sections of one `estate.toml`, named by `EMOB_ESTATE`. Start from the commented [example](https://github.com/hupe1980/emob/blob/main/deploy/estate.example.toml) and check yours before you start:

```console
cargo xtask check estate.toml             # each section, then each service's own checks
cargo xtask check --secrets estate.toml   # also that every secret it names is set
```

A mistake is reported with file, line, key and what would be valid. A service refuses to start on one. `#:schema ../schemas/estate.schema.json` on the first line gives completion in editors that use Taplo or Tombi ([JSON Schema](https://hupe1980.github.io/emob/schemas/estate.schema.json)).

| Section | Holds |
|---|---|
| `[deployment]`, `[parties]` | the origin and tenant that events name; your CPO and eMSP party ids |
| `[[stations]]`, `[[meter_keys]]` | the stations, which seed the registry on first start; each meter's public key and where it came from |
| `[[tariffs]]`, `[[public_plans]]` | [ad-hoc tariffs](@/docs/pricing.md) and their versions; the provider's plans per point |
| `[csms]` | TLS, [station certificates](@/docs/ocpp.md#station-certificates), connection limits, agent limits, [Plug & Charge](@/docs/plug-and-charge.md#how-does-csmsd-authorise-a-plug-charge-contract) roots |
| `[[feeders]]`, `[[sites]]` | [grid limits](@/docs/smart-charging.md): transformers and § 14a sites |
| `[[feed_back]]` | sites where cars may [feed energy back](@/docs/bidirectional.md) |
| `[[partners]]`, `[[external_points]]`, `[roaming]` | [roaming partners](@/docs/roaming.md), their points in your plans, the OCPI address |
| `[billing]`, `[account_system]` | [invoices](@/docs/settlement.md): series, time zone, seller, delivery; where closed months go |
| `[[retail_accounts]]`, `[[contracts]]`, `[[card_stock]]` | payers, seeded contracts, unissued cards |
| `[staff]`, `[portal]` | [sign-in](@/docs/sign-in.md) for staff, agents and customers; the portal's address and legal links |
| `[[agents]]`, `[agentd]` | the [agents](@/docs/agents.md) and how often they look themselves |
| `[[subscribers]]`, `[[senders]]` | [systems that receive or send events](@/docs/interfaces.md) |
| `[mobilithek]` | the [national access point](@/docs/locations.md) offers and client certificate |
| `[receipts]`, `[desk]`, `[services]` | public addresses, the desk's time zone, where the services reach each other |
| `[journal]`, `[witness]`, `[security]` | [shared store, verifier keys, security.txt](@/docs/operate.md) |
| `[quota]` | THG quota values newer than this version knows |

### Secrets

No secret is in the file. A key ending in `_env` names the environment variable that holds it, and `just dev-keys [estate]` prints a fresh value for every one.

| Variables | What |
|---|---|
| `CSMSD_DATA_KEY`, `EMPD_DATA_KEY`, `BILLD_DATA_KEY`, `ROAMD_DATA_KEY` | encrypt each journal. **Back them up: without its key a journal cannot be read** |
| `<SERVICE>_SIGNING_KEY` for `csmsd`, `empd`, `billd`, `roamd`, `poid`, `agentd`, `sited` | sign each journal |
| `STATION_RECOVERY_SIGNING_KEY`, `INVOICE_CORRECTION_SIGNING_KEY` | the [agents that act](@/docs/agents.md#how-do-i-set-them-up) sign their commands; `agentd keys` prints the public halves |
| `EMOB_WEBHOOK_SECRET`, `EMOB_SERVICE_TOKEN` | between the services |
| `EMOB_DESK_CLIENT_SECRET`, `EMOB_PORTAL_CLIENT_SECRET` | at your identity provider |
| `POID_NAP_IDENTIFIER` | the identifier the national access point issued |

## Customer portal

`portald` shows customers their agreements, receipts and a link to the account system for bills. Set `[portal] public_url`, and `imprint_url` and `privacy_url` to your own pages: every portal page links them `[DDG §5]`. `/readyz` names what is missing.

Customers sign in at [your identity provider](@/docs/sign-in.md) and see nothing until they redeem an invitation from the desk.

<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/customer-overview-dark.webp"><img src="../../img/customer-overview-light.webp" width="1280" height="800" loading="lazy" alt="The customer portal with a driver agreement, its charging receipts and the link to bills and balance"></picture>

<a id="erase-customer-portal-access"></a>To remove a customer's access for good, see [Erase customer portal access](@/docs/desk.md#erase-customer-portal-access).

**Next:** [The operator desk](@/docs/desk.md) · [Operate emob](@/docs/operate.md) · [Connect stations](@/docs/ocpp.md) · [Sign-in](@/docs/sign-in.md)
