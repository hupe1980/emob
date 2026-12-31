# emob

**A self-hosted EV charging platform in Rust for charge point operators (CPO) and mobility providers (eMSP): an OCPP 1.6/2.0.1/2.1 CSMS, OCPI roaming, Eichrecht-verified OCMF meter values, ISO 15118 Plug & Charge, § 14a load management, AFIR price display and DATEX II feeds, CDRs and EN 16931 invoices.**

Run the ten services as they are, replace one of them with your own system, or use the crates in your own software.

[![CI](https://github.com/hupe1980/emob/actions/workflows/ci.yml/badge.svg)](https://github.com/hupe1980/emob/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#crates)
[![Docs](https://img.shields.io/badge/docs-hupe1980.github.io%2Femob-informational)](https://hupe1980.github.io/emob/)

**[Documentation](https://hupe1980.github.io/emob/docs/)** ·
[Getting started](https://hupe1980.github.io/emob/docs/getting-started/) ·
[Run the estate](https://hupe1980.github.io/emob/docs/run-the-estate/) ·
[Architecture](https://hupe1980.github.io/emob/docs/architecture/) ·
[Verify an OCMF record in your browser](https://hupe1980.github.io/emob/verify/)

> **Experimental.** emob is pre-1.0 and its APIs can change. Test with your counterparties before production use.

<picture><source media="(prefers-color-scheme: dark)" srcset="site/static/img/heute-dark.webp"><img src="site/static/img/heute-light.webp" alt="Heute, the operator desk: the charging success rate, a refused session with the paragraph that refused it, and an invoice awaiting acceptance" width="1280"></picture>

## Try it

```console
just demo
```

The demo starts seven services in one process, three simulated OCPP stations, two roaming partners and a stand-in for the account system, all on loopback. It prints links to the operator desk, a driver's receipt, the customer portal and the month's invoice; sign in as Ada at the desk and as Mika in the portal. Ctrl-C removes everything.

Without a Rust toolchain `just demo` runs the `ghcr.io/hupe1980/emob-tools` image in Docker. On Docker Desktop, enable host networking under Settings → Resources → Network.

| Command | What it does |
|---|---|
| `just doctor` | names what is missing on this machine and how to install it |
| `just dev` | runs the ten daemons from source against the example estate |
| `just up`, `just demo-down` | runs the estate in Docker Compose; stops it **and deletes its journals** |
| `cargo xtask check estate.toml` | checks your estate file before a daemon reads it |

To run your own, start from the [example estate](deploy/estate.example.toml) and [Run the estate](https://hupe1980.github.io/emob/docs/run-the-estate/): configuration, secrets, Compose, monitoring and recovery. Keep keys and journals out of version control.

## How a charge becomes an invoice

```mermaid
flowchart LR
    EV["vehicle"] --> CS["charge point"]
    CS -->|"OCPP 1.6 / 2.0.1 / 2.1"| SES["session"]
    CS -->|"signed OCMF"| EICH["Eichrecht<br/>check"]
    EICH -->|"verified, or a reason"| CDR
    SES -->|"quarter hours"| CDR["CDR<br/>energy + price"]
    TAR["tariff"] --> CDR
    CDR -->|OCPI| ROAM["roaming<br/>partner"]
    CDR --> INV["invoice"]
    TAR -->|"OCPP 2.1"| CS
    TAR -->|"DATEX II"| NAP["national<br/>access point"]
```

- **Only verified energy is billed.** A bad signature, an unknown key or a missing record stops the charge detail record (CDR) and names the paragraph.
- **The price shown is the price charged.** Station display, price page, roaming partners, national access point and invoice use the same tariff version.
- **The driver can check the receipt.** The receipt page verifies the signed values on the phone, offline once loaded; `emob verify` does the same on the command line, and the S.A.F.E. transparency file works in other software.
- **Exact and repeatable.** Money and energy are decimals, and the domain crates read no clock and open no socket.
- **Every regulatory rule cites its source**, such as `[AFIR Art. 5(4)]`.

The workspace has **1928 tests**.

## Use the crates

```console
cargo add emob-eichrecht
```

```rust
use emob_eichrecht::{Evidence, KeyRegistry};

let evidence = Evidence::assemble(&records, &registry, session_start);

match evidence.billable_energy() {
    Some(energy) => println!("bill {energy}"),   // 29.500 kWh
    None => for reason in evidence.reasons() {
        eprintln!("blocked: {reason}");          // for an operator, not an invoice
    },
}
```

[Getting started](https://hupe1980.github.io/emob/docs/getting-started/) takes the session on to a priced CDR, a roaming partner and an invoice.

## Services

Ten daemons, one image each, started from one estate file.

| Service | What it does |
|---|---|
| [`csmsd`](services/csmsd) | the CSMS: connects stations over OCPP, verifies signed readings, settles sessions, serves driver receipts, and checks every action an agent takes on a station |
| [`empd`](services/empd) | the eMSP: cards, contracts, authorisation, orders and customers' portal access |
| [`billd`](services/billd) | partner invoices, customer months and their hand-over to the [account system](https://hupe1980.github.io/emob/docs/settlement/#the-handover-to-the-account-system) |
| [`roamd`](services/roamd) | OCPI 2.3.0, 2.2.1 and 2.1.1 roaming, as CPO and as eMSP |
| [`deskd`](services/deskd) | the operator desk ([React](web/desk), compiled in) |
| [`portald`](services/portald) | the customer portal, German and English, signed in at [your OpenID Connect provider](https://hupe1980.github.io/emob/docs/sign-in/) |
| [`tariffd`](services/tariffd) | the tariffs as documents a seller can import |
| [`poid`](services/poid) | the DATEX II feed for the national access point |
| [`sited`](services/sited) | § 14a at a site: the grid operator's limit over EEBUS, shared among the stations |
| [`agentd`](services/agentd) | the [agents](https://hupe1980.github.io/emob/docs/agents/): recover stations, find causes, prepare corrections |

## Crates

Eighteen published crates (MSRV 1.96), API reference on [docs.rs](https://docs.rs/emob-core).

| Crate | What it holds |
|---|---|
| [`emob-core`](crates/emob-core) | EVSE IDs and eMAIDs, exact energy and money, time zones, and the calendar of regulatory duties |
| [`emob-eichrecht`](crates/emob-eichrecht) | German calibration law over OCMF: what may be billed, and the transparency file |
| [`emob-session`](crates/emob-session) | the charging session, authorisation, quarter-hour split, success rate, bidirectional months |
| [`emob-cdr`](crates/emob-cdr) | charge detail records: priced, validated, accepted once |
| [`emob-tariff`](crates/emob-tariff) | tariffs, rating with tiers and VAT, the driver's price display, AFIR and PAngV checks |
| [`emob-ocpp`](crates/emob-ocpp) | signed meter values from OCPP; tariffs and limits to stations |
| [`emob-poi`](crates/emob-poi) | charge point register and DATEX II AFIR documents |
| [`emob-roam`](crates/emob-roam) | OCPI and OICP documents and routing |
| [`emob-smart`](crates/emob-smart) | `[EnWG §14a]`: which points may be limited, and a fair allocation |
| [`emob-eebus`](crates/emob-eebus) | the grid operator's limit over EEBUS |
| [`emob-pnc`](crates/emob-pnc) | ISO 15118 Plug & Charge certificates |
| [`emob-thg`](crates/emob-thg) | the THG-Quote notification |
| [`emob-billing`](crates/emob-billing) | EN 16931 e-invoices, cancellation and postings |
| [`emob-sim`](crates/emob-sim) | simulated stations that sign real OCMF, with seeded faults |
| [`emob-verify`](crates/emob-verify) | one OCMF record, one key, one verdict; native and WebAssembly |
| [`emob`](crates/emob) | the command line: `emob verify` and `emob mcp` for AI assistants |
| [`emob-events`](crates/emob-events) | the `de.emob.*` CloudEvents catalogue |
| [`emob-service`](crates/emob-service) | what a daemon needs: estate file, sign-in, signed journal, webhooks ([guide](https://hupe1980.github.io/emob/docs/service-sdk/)) |

[`emobtest`](tools/emobtest) (`pip install emobtest`) tests any charging platform from Python: simulated stations, partners, signed meters and conformance suites. [`xtask`](xtask) holds the workspace's own tools.

## Integrate

Every service can be replaced by a system that speaks the same contract: see [Integration](https://hupe1980.github.io/emob/docs/interfaces/), the [OpenAPI document](https://hupe1980.github.io/emob/schemas/openapi.json) and the [platform manifest](platform.toml).

emob is the e-mobility platform of the [Open Utility Stack](https://hupe1980.github.io/open-utility-stack/), open source for energy, e-mobility and telco. Its siblings include [mako](https://hupe1980.github.io/mako/) for German energy market communication and [hems](https://hupe1980.github.io/hems/) for home energy management.

## Security

Report a vulnerability privately: [SECURITY.md](SECURITY.md). The [threat model](THREAT_MODEL.md) lists every trust boundary, what holds it and what is still open. Every release carries an SBOM, checksums and a build-provenance attestation:

```console
gh attestation verify emob-core-<version>.crate --repo hupe1980/emob
```

## Contributing

`just ci` runs every check CI runs. See [CONTRIBUTING.md](CONTRIBUTING.md) and the [changelog](CHANGELOG.md).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or [MIT](LICENSE-MIT), at your option.
