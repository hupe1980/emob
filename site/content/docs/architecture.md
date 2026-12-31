+++
title = "Architecture: services, crates and the journal"
weight = 20
description = "How emob is built: ten Rust services with one estate file, signed journals instead of a database, signed CloudEvents, and library crates without I/O."

[extra]
nav = "Architecture"
+++

emob is ten services that share one estate file and no database. The rules, such as prices, signatures and invoices, live in Rust crates that do no I/O; the services add sockets, a clock and a signed journal. They talk over HTTP and signed CloudEvents.

A charging business plays two roles, and emob has both. The **charge point operator** (CPO) runs stations. The **mobility provider** (eMSP) holds the driver's contract and card.

```mermaid
flowchart TB
    CS["Charging station"] <-->|"OCPP"| CSMS["csmsd"]
    CSMS -->|"may this card charge?"| EMP["empd"]
    CSMS -->|"charge record"| ROAM["roamd"]
    CSMS -->|"charge record"| BILL["billd"]
    CSMS -->|"points and status"| POI["poid"]
    ROAM <-->|"OCPI"| PARTNER["Roaming partner"]
    BILL -->|"invoice"| ERP["ERP or Peppol"]
    BILL <-->|"closed months, payments"| ACC["Account system"]
    POI -->|"DATEX II"| NAP["Mobilithek"]
    BOX["Control box"] -->|"EEBUS"| SITE["sited"] -->|"limits"| CSMS
    AGENT["agentd"] -->|"granted actions"| CSMS & BILL
    PORTAL["portald"] --> EMP & BILL
    DESK["deskd"] --> CSMS & EMP & BILL & ROAM
```

## Services

| Service | Does |
|---|---|
| `csmsd` | connects OCPP stations, verifies signed readings, settles sessions, serves price pages and receipts |
| `empd` | authorises cards; holds agreements, cards and what each customer may see |
| `billd` | invoices partners, closes customer months, hands them to the account system, keeps the books |
| `roamd` | roams over OCPI 2.3.0, 2.2.1 and 2.1.1, as CPO and as eMSP |
| `deskd` | the [operator desk](@/docs/desk.md); witnesses the signed journals |
| `portald` | the customer portal |
| `tariffd` | serves the tariffs as documents for shops and apps |
| `poid` | sends locations, status and prices to the [Mobilithek](@/docs/locations.md) |
| `sited` | runs at a site and [carries out § 14a limits](@/docs/smart-charging.md) |
| `agentd` | runs the [agents](@/docs/agents.md) |

## Between the services

- **Charge records** leave `csmsd` as signed CloudEvents to `billd`, `roamd` and every [subscriber](@/docs/interfaces.md#subscribe-to-events). They are journalled first and sent again until acknowledged.
- **Authorisation** is a request to `empd`. No answer in time is a refusal.
- **People and agents** [sign in at your identity provider](@/docs/sign-in.md). Each service checks the token itself: the desk and the portal pass it on and add no rights.
- **An agent's action** is checked by the service that owns the effect: `csmsd` for stations, `billd` for money.
- **A site** has a token of its own, which opens that site's stations only.
- **A partner** sees only its own records. A record of another party gets the same answer as one that does not exist.

## The journal

A service's state is its journal: signed facts in order, folded again at every start.

- **Facts, not commands.** A replay does not decide again with today's prices.
- **Tamper-evident.** Each line carries the hash of the one before, and the service signs the end. A changed or shortened journal does not open. [factlog](https://hupe1980.github.io/factlog/) verifies it without emob.
- **Every fact names who caused it.**
- **Personal data can be erased.** It is kept beside the journal, encrypted and with a retention date; the journal holds a reference and still verifies.
- **A failed write stops the service**, so nothing is answered that is not recorded.

`csmsd` can keep its journal on an object store with a standby. [Operate emob](@/docs/operate.md) covers backup, keys, the witness and recovery.

## Crates

| Crate | Holds |
|---|---|
| `emob-core` | identifiers, exact energy and money, quarter hours, the [duties](@/docs/compliance.md) |
| `emob-eichrecht` | [signed meter values](@/docs/eichrecht.md): keys, checks, transparency file |
| `emob-session` | the session's states, the split into quarter hours, MiSpeL netting |
| `emob-tariff` | [rating and price display](@/docs/pricing.md) |
| `emob-cdr` | the charge record and its checks |
| `emob-billing` | [EN 16931 invoices](@/docs/settlement.md), VAT, postings, handover |
| `emob-thg` | the THG-Quote |
| `emob-ocpp` | signed values and tariffs [from and to OCPP](@/docs/ocpp.md) |
| `emob-roam` | [OCPI and OICP](@/docs/roaming.md) |
| `emob-poi` | the DATEX II feed |
| `emob-pnc` | [Plug & Charge](@/docs/plug-and-charge.md) contracts |
| `emob-eebus`, `emob-smart` | the § 14a limit and how a site shares it |
| `emob-events` | the catalogue of events |
| `emob-sim` | a simulated fleet that signs real OCMF, with faults |
| `emob-verify` | the verifier for the browser and the command line |
| `emob-service` | what every service shares; for [a service of your own](@/docs/service-sdk.md) too |
| `emob` | the command line |

**Without I/O, clock or floats.** A customer may question a bill years later. Because every instant and key is an argument, the same check gives the same answer then. Money and energy are exact decimals.

**A conversion says what it cost.** Translating to OCPI, OICP, DATEX II or OCPP returns a `Crossing`: the document, and notes on what the format could not carry. Where a note is not enough, because the result would be wrong against the driver, the conversion is refused.

## Protocol libraries

| Library | Version | Used for |
|---|---|---|
| [`ocmf`](https://crates.io/crates/ocmf) | 0.3 | signed meter values |
| [`ocpp-kit`](https://crates.io/crates/ocpp-kit) | 0.15 | OCPP 1.6J, 2.0.1 and 2.1 |
| [`ocpi-kit`](https://crates.io/crates/ocpi-kit) | 0.13.0 | OCPI 2.1.1, 2.2.1 and 2.3.0 |
| [`oicp-kit`](https://crates.io/crates/oicp-kit) | 0.3 | Hubject OICP |
| [`datex2`](https://crates.io/crates/datex2) | 0.4 | DATEX II |
| [`iso15118`](https://crates.io/crates/iso15118) | 0.12 | Plug & Charge certificates |
| [`eebus`](https://crates.io/crates/eebus) | 0.22 | EEBUS for § 14a |
| [`en16931`](https://crates.io/crates/en16931) | 0.16 | e-invoices |
| [`doubleentry`](https://crates.io/crates/doubleentry) | 0.11 | bookkeeping |
| [`agentplane`](https://crates.io/crates/agentplane) | 0.66 | agents |

## Tests

**1928 tests** cover the workspace. One takes a session from signed meter values through roaming to the invoice, and checks that the price shown is the price charged. Others deliver altered, missing and foreign records and expect a named refusal. `just fuzz` sends [hostile stations and partners](@/docs/ocpp-conformance.md) against `csmsd` and `roamd`.

The images are built from one `deploy/Dockerfile` on a base without a shell, for amd64 and arm64: `ghcr.io/hupe1980/emob-<service>`, with an SBOM and provenance.

**Related:** [Run the estate](@/docs/run-the-estate.md) · [Interfaces](@/docs/interfaces.md) · [Build a service](@/docs/service-sdk.md) · [Threat model](https://github.com/hupe1980/emob/blob/main/THREAT_MODEL.md)
