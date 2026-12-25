# emob

**A self-hosted EV charging platform in Rust for charge point operators (CPO) and mobility providers (eMSP): an OCPP 1.6/2.0.1/2.1 CSMS, OCPI and OICP roaming, Eichrecht-verified OCMF meter values, ISO 15118 Plug & Charge, AFIR price display and DATEX II feeds, CDRs and EN 16931 invoices.**

Run the ten services as they are, or build your own on [`emob-events`](crates/emob-events), [`emob-service`](https://hupe1980.github.io/emob/docs/service-sdk/) and the domain crates.

[![CI](https://github.com/hupe1980/emob/actions/workflows/ci.yml/badge.svg)](https://github.com/hupe1980/emob/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#crates)
[![Docs](https://img.shields.io/badge/docs-hupe1980.github.io%2Femob-informational)](https://hupe1980.github.io/emob/)

📖 **[Documentation](https://hupe1980.github.io/emob/docs/)** ·
[Getting started](https://hupe1980.github.io/emob/docs/getting-started/) ·
[Run the estate](https://hupe1980.github.io/emob/docs/run-the-estate/) ·
[The Eichrecht chain](https://hupe1980.github.io/emob/docs/eichrecht/) ·
[Architecture](https://hupe1980.github.io/emob/docs/architecture/)

> **Experimental.** These are pre-1.0 releases. APIs can change. Test with your counterparties before production use.

<picture><source media="(prefers-color-scheme: dark)" srcset="site/static/img/heute-dark.webp"><img src="site/static/img/heute-light.webp" alt="Heute: the charging success rate, a refused session with the paragraph that refused it, and an invoice awaiting acceptance" width="1280"></picture>

## Try it

```console
just doctor      # what is missing, and the command that installs it
just demo        # the estate on loopback: Heute, a receipt, the partner's inbox, the invoice
just dev         # the ten daemons from source, against the example estate
just up          # the estate in Docker Compose, one volume per journal
just demo-down   # stop what `just up` started and forget its journals
just test        # every test; just lint, just fmt, just ci for the rest
```

The demo runs six services, three simulated OCPP stations, two OCPI partners and a stand-in for the account system. Open the printed links to inspect a refusal in Heute, verify a driver's receipt or sign in to the customer portal as Mika. Ctrl-C removes the disposable estate.

No Rust toolchain? `just demo` runs the published
`ghcr.io/hupe1980/emob-tools` image with Docker instead (host networking; on Docker
Desktop enable it under Settings → Resources → Network). From source it is `cargo xtask demo`.

<picture><source media="(prefers-color-scheme: dark)" srcset="site/static/img/receipt-dark.webp"><img src="site/static/img/receipt-light.webp" alt="A driver receipt on a phone: measured, signed, verified — 26.984 kWh, 22 minutes, 13.22 euros, with the price line" width="390"></picture>
<img src="site/static/img/receipt-checked.webp" alt="The same receipt after Selbst prüfen: both signed values checked on the phone and unchanged" width="390">

With receipts enabled, the estate issues a **receipt** for a recorded session.
On a phone the driver sees the verdict first ("Gemessen, signiert, geprüft", or
"Nicht abgerechnet" with the citation), the energy, the price lines from the CDR, the
meter key in groups of four to compare with the charge-point label, the
S.A.F.E. transparency file, and **Selbst prüfen** — a WebAssembly build of the
OCMF verifier that checks every signed value on the phone, offline once loaded.
`emob verify <transparency-file>` does the same on the command line.

## Quick start

```console
cargo add emob-eichrecht emob-session emob-cdr emob-tariff
```

A signed meter value becomes a billable quantity through one door, and that door
answers `None` when anything is wrong — a bad signature, an unregistered key, a
substituted reading, a record deleted from the middle of the session:

```rust
use emob_eichrecht::{Evidence, KeyRegistry};

let evidence = Evidence::assemble(&records, &registry, session_start);

match evidence.billable_energy() {
    Some(energy) => println!("bill {energy}"),   // 29.500 kWh
    None => for reason in evidence.reasons() {
        eprintln!("blocked: {reason}");          // → an operator, not an invoice
    },
}
```

There is no second route: a caller who wants to bill anyway has to write code that
visibly ignores the answer. [Getting started](https://hupe1980.github.io/emob/docs/getting-started/)
takes the session the rest of the way — split across quarter hours, priced into a
CDR (charge detail record), sent to a roaming partner and the national access
point, and invoiced with a SEPA collection.

```mermaid
flowchart LR
    EV["vehicle"] --> CS["charge point"]
    CS -->|"OCPP 1.6 / 2.0.1 / 2.1"| SES["session"]
    CS -->|"signed OCMF"| EICH["Eichrecht<br/>chain"]
    EICH -->|"verified, or a reason"| CDR
    SES -->|"quarter-hour split"| CDR["CDR<br/>energy + price"]
    TAR["tariff"] --> CDR
    CDR -->|OCPI| ROAM["roaming<br/>partner"]
    CDR --> INV["invoice"]
    TAR -->|"OCPP 2.1"| CS
    TAR -->|"DATEX II"| NAP["national<br/>access point"]
    RULES["obligation<br/>calendar"] -.->|"dated · cited"| CS
    RULES -.-> TAR
```

## Running the estate

Ten daemons share one estate file. The workspace has **1829 tests**. Start
from the [example estate](deploy/estate.example.toml), validate it with
`cargo xtask check`, and keep keys and journals out of version control.
[Run the estate](https://hupe1980.github.io/emob/docs/run-the-estate/) covers
configuration, Docker Compose, credentials, monitoring, recovery and the
operator and payer walkthroughs: in Heute, **Stations** investigates a charge
point, **Search** finds a session or card and **Month close** hands a
billing month to the account system; in the customer portal a driver signs in at
your identity provider and opens agreements and receipts.

## The twenty-eight properties that decide quality

Each property is either true of every run or false; the tests exist to keep it
true. Each row links to the page that explains it.

| # | Property | Where |
|---|---|---|
| 1 | A value that does not verify does not bill | [Eichrecht](https://hupe1980.github.io/emob/docs/eichrecht/) |
| 2 | A chain proves four things, and OCMF says which | [Eichrecht](https://hupe1980.github.io/emob/docs/eichrecht/) |
| 3 | The signed record also says when the car stopped charging | [Eichrecht](https://hupe1980.github.io/emob/docs/eichrecht/) |
| 4 | Import and export never net, and the register says so | [Eichrecht](https://hupe1980.github.io/emob/docs/eichrecht/) |
| 5 | The customer can repeat the check, in software neither party wrote | [Eichrecht](https://hupe1980.github.io/emob/docs/eichrecht/) |
| 6 | The quarter-hour split conserves energy exactly | [Settlement](https://hupe1980.github.io/emob/docs/settlement/) |
| 7 | …and the grid that settles the energy does not price the minutes | [Settlement](https://hupe1980.github.io/emob/docs/settlement/) |
| 8 | The identification is read off the signed record, not asked for | [Settlement](https://hupe1980.github.io/emob/docs/settlement/) |
| 9 | A record says what it is, and nothing is inferred back out of it | [Settlement](https://hupe1980.github.io/emob/docs/settlement/) |
| 10 | The rounding happens once, and the document says what it cost | [Settlement](https://hupe1980.github.io/emob/docs/settlement/) |
| 11 | A roaming settlement is not taxed where the charge point stands | [Settlement](https://hupe1980.github.io/emob/docs/settlement/) |
| 12 | The price shown is the price charged, and it rides on the record | [Tariffs](https://hupe1980.github.io/emob/docs/pricing/) |
| 13 | One price, three audiences, and the screen the article regulates | [Tariffs](https://hupe1980.github.io/emob/docs/pricing/) |
| 14 | A reservation is priced, and it is not a period of the session | [Tariffs](https://hupe1980.github.io/emob/docs/pricing/) |
| 15 | A price bound is two ceilings, not one | [Tariffs](https://hupe1980.github.io/emob/docs/pricing/) |
| 16 | A price per hour of the day needs a zone, and an offset is not one | [Tariffs](https://hupe1980.github.io/emob/docs/pricing/) |
| 17 | What cannot be evaluated is not assumed open | [Tariffs](https://hupe1980.github.io/emob/docs/pricing/) |
| 18 | The wire's numbers are telemetry, and the seam says so in the types | [OCPP](https://hupe1980.github.io/emob/docs/ocpp/) |
| 19 | A record two companies hold is one they can both read | [Roaming](https://hupe1980.github.io/emob/docs/roaming/) |
| 20 | A crossing has a cost, and the record says what it was | [Roaming](https://hupe1980.github.io/emob/docs/roaming/) |
| 21 | A record that has been settled cannot be sent again | [Roaming](https://hupe1980.github.io/emob/docs/roaming/) |
| 22 | The identifier that routes the money checks itself | [Roaming](https://hupe1980.github.io/emob/docs/roaming/) |
| 23 | The price on the map is the price on the invoice | [Locations](https://hupe1980.github.io/emob/docs/locations/) |
| 24 | Compliance is a query, not a consulting engagement | [Compliance](https://hupe1980.github.io/emob/docs/compliance/) |
| 25 | Notified is not published, and the quota turns on the difference | [Compliance](https://hupe1980.github.io/emob/docs/compliance/) |
| 26 | Money is never a float, and scale is information | [Architecture](https://hupe1980.github.io/emob/docs/architecture/) |
| 27 | An agent proposes; it cannot move money, and that is a property | [Architecture](https://hupe1980.github.io/emob/docs/architecture/) |
| 28 | A policy may grant, and it may never widen a delegation | [Architecture](https://hupe1980.github.io/emob/docs/architecture/) |

## Crates

Eighteen published crates (MSRV 1.96). The fourteen domain crates read no
clock and open no socket, so a two-year-old dispute replays exactly; `just purity`
enforces it.

| Crate | What it holds |
|---|---|
| [`emob-core`](crates/emob-core) | Identifiers that round-trip verbatim (EVSE ID, eMAID), exact energy and money, time zones, the settlement grid, and the obligation calendar (51 duties and entitlements) for charge points, providers and companies |
| [`emob-eichrecht`](crates/emob-eichrecht) | Calibration law over OCMF: which quantity each failure takes away, the key registry, the evidence record, the customer's transparency file |
| [`emob-session`](crates/emob-session) | Authorisation paths, meter series, the timestamped state machine, the quarter-hour split that conserves energy exactly, the charging success rate, and the MiSpeL month for bidirectional charging |
| [`emob-cdr`](crates/emob-cdr) | Charge detail records: priced from their own periods, accepted exactly once, validated without repair |
| [`emob-tariff`](crates/emob-tariff) | Period-based rating with tiers and VAT, the driver display derived from it, AFIR and PAngV checks, versions and fingerprints |
| [`emob-ocpp`](crates/emob-ocpp) | The OCPP seam: signed meter values in (never telemetry floats), tariffs and § 14a limits out over OCPP 2.1 |
| [`emob-poi`](crates/emob-poi) | The charge point register and the DATEX II AFIR feed for the national access point |
| [`emob-roam`](crates/emob-roam) | OCPI 2.3.0 in both directions and OICP 2.3 via Hubject, each crossing with an account of what it lost; `roamd` speaks each partner's OCPI version, 2.3.0, 2.2.1 or 2.1.1 |
| [`emob-sim`](crates/emob-sim) | A deterministic fleet of virtual stations signing genuine OCMF, with seeded faults and an exact reconciliation |
| [`emob-smart`](crates/emob-smart) | `[EnWG §14a]` as executable law: which points a grid operator may curtail, what the operator keeps, an allocation that cannot exceed the setpoint |
| [`emob-eebus`](crates/emob-eebus) | The § 14a wire: EEBUS SPINE setpoints as exact decimals, and the five LPC states |
| [`emob-pnc`](crates/emob-pnc) | ISO 15118 Plug & Charge from the platform side: pool membership, ISO 15118-2 and -20 chains under named roots, revocation, the eMAID read off the certificate |
| [`emob-thg`](crates/emob-thg) | The THG-Quote: `[38k §6(3)]` eligibility per point and a notification built only from signed energy |
| [`emob-billing`](crates/emob-billing) | Rated CDRs → EN 16931 e-invoice and its validation, SEPA collection, double-entry postings |

Two check a meter value, for drivers, auditors and assistants:

| Crate | What it holds |
|---|---|
| [`emob-verify`](crates/emob-verify) | One OCMF record, one key, one verdict — natively and as the receipt page's WebAssembly module (C ABI, no `wasm-bindgen`, no npm) |
| [`emob`](crates/emob) | `cargo install emob`: `emob verify <transparency-file>` (exit 0/1/2/64/66) and `emob mcp`, the same check for an MCP host |

Two for services that run beside the daemons or receive their events; the estate tools live in [`xtask`](xtask):

| Crate | What it holds |
|---|---|
| [`emob-events`](crates/emob-events) | The `de.emob.*` CloudEvents catalogue, its payload types, and the envelope a sender builds and a receiver opens |
| [`emob-service`](crates/emob-service) | The daemon shell: the estate file, health probes, OCPI-party authority, webhook signatures, Cedar policies, data keys, the sealed hash-chained journal with actors, signed heads and the witness, JSON logs, and the server-rendered driver pages — [service guide](https://hupe1980.github.io/emob/docs/service-sdk/) |
| [`xtask`](xtask) | `cargo xtask demo`, `check`, `witness`, `subscribers test`, `check-feed`, `qr`, the recovery drill, and the workspace guards (unpublished) |

And one Python package, on PyPI:

| Package | What it holds |
|---|---|
| [`emobtest`](tools/emobtest) | The test and conformance toolkit for any charging platform, on these crates: stations and cars that charge on any CSMS over OCPP 1.6/2.0.1/2.1, an eMSP that answers it, a meter that signs OCMF, the verifier and the Eichrecht chain, the tariff rating and the Preisstand, event schemas and Standard Webhooks, a signed-event inbox, and authorization, tariff, receiver and MCP conformance probes, authenticated subscriber event recovery, and OCPI partnership rehearsals — `pip install emobtest` |

Ten daemons, one image each, all started from the one estate file.

| Service | Responsibility |
|---|---|
| [`csmsd`](services/csmsd) | Connects OCPP 1.6J, 2.0.1 and 2.1 stations, verifies signed readings, settles sessions, serves driver receipts, and holds the gate an [agent](https://hupe1980.github.io/emob/docs/agents/) acts on stations through. |
| [`empd`](services/empd) | Authorizes charging cards, records driver agreements and payer assignments, and keeps what each customer may see. |
| [`billd`](services/billd) | Invoices each partner month, closes each customer month and hands it to the [account system](https://hupe1980.github.io/emob/docs/settlement/#the-handover-to-the-account-system). |
| [`roamd`](services/roamd) | Roams over OCPI both ways: as eMSP, its drivers' cards and sessions at partner stations; as CPO, partner drivers at emob's stations (locations, tariffs, their cards, sessions, commands); and the charge detail records between them. |
| [`deskd`](services/deskd) | Serves the operator desk ([React](web/desk), compiled in): Heute, investigate sessions, manage stations and cards, invite customers and close billing months. Witnesses signed journal heads. |
| [`portald`](services/portald) | Signs customers in at [your OpenID Connect provider](https://hupe1980.github.io/emob/docs/sign-in/) and shows their agreements and receipts in German or English. |
| [`tariffd`](services/tariffd) | Publishes the estate’s versioned charging tariffs and driver price documents. |
| [`poid`](services/poid) | Publishes the public point register and static and dynamic DATEX II offers, and records receiver acknowledgements. |
| [`sited`](services/sited) | Applies § 14a site setpoints and the configured failsafe when the grid operator goes silent. |
| [`agentd`](services/agentd) | Runs read-only evidence, tariff and compliance specialists. |

## Documentation

- [Replace an integration](https://hupe1980.github.io/emob/docs/interfaces/) ·
  [Download the OpenAPI contract](https://hupe1980.github.io/emob/schemas/openapi.json) ·
  [Platform manifest](platform.toml). Run `just interfaces` to validate a checkout.

- [Getting started](https://hupe1980.github.io/emob/docs/getting-started/) ·
  [Run the estate](https://hupe1980.github.io/emob/docs/run-the-estate/) ·
  [Architecture](https://hupe1980.github.io/emob/docs/architecture/) ·
  [Glossary](https://hupe1980.github.io/emob/docs/glossary/)
- [Verify an OCMF record in your browser](https://hupe1980.github.io/emob/verify/) —
  paste a signed value and a key; nothing is uploaded
- [Eichrecht](https://hupe1980.github.io/emob/docs/eichrecht/) ·
  [Settlement](https://hupe1980.github.io/emob/docs/settlement/) ·
  [Tariffs](https://hupe1980.github.io/emob/docs/pricing/) ·
  [OCPP](https://hupe1980.github.io/emob/docs/ocpp/) ·
  [Roaming](https://hupe1980.github.io/emob/docs/roaming/) ·
  [Locations](https://hupe1980.github.io/emob/docs/locations/)
- [Compliance](https://hupe1980.github.io/emob/docs/compliance/) ·
  [Bidirectional charging and MiSpeL](https://hupe1980.github.io/emob/docs/bidirectional/) ·
  [Smart charging](https://hupe1980.github.io/emob/docs/smart-charging/) ·
  [Plug & Charge](https://hupe1980.github.io/emob/docs/plug-and-charge/)
- API reference on [docs.rs](https://docs.rs/emob-core), one page per crate.

Every regulatory claim in the code cites a document and section in a fixed form
such as `[AFIR Art. 5(4)]`; `cargo xtask check-citations` fails the build on a
citation it cannot resolve to an indexed source.

**Sibling projects:** [mako](https://hupe1980.github.io/mako/) — German energy
market communication in Rust, where NZR-EMob Modell 2 for charge points lives
— and [hems](https://hupe1980.github.io/hems/) — home energy management, § 14a
behind the meter. Both can build on emob's money crates.

## Security

Report a vulnerability through GitHub private vulnerability reporting — see
[SECURITY.md](SECURITY.md). [THREAT_MODEL.md](THREAT_MODEL.md) is the system
threat model: every trust boundary, what holds it today and the test that
proves it, and the controls still missing, ranked. A change that crosses a
trust boundary gets a feature threat model extending it, through the
[ThreatSpec](https://github.com/hupe1980/spec-kit-threatspec) extension.

Every release carries a CycloneDX SBOM (`emob-<version>.cdx.json`),
`SHA256SUMS` and a build-provenance attestation over every `.crate` and the
SBOM. Verify a downloaded crate with:

```console
gh attestation verify emob-core-<version>.crate --repo hupe1980/emob
```

## Contributing

Run `just ci` for the Rust workspace, `just a11y` for the browser checks and `just site` to preview the documentation. See the [contribution guide](CONTRIBUTING.md) and [changelog](CHANGELOG.md).

## Part of the Open Utility Stack

emob is the platform for charging: the charge point operator and the mobility provider in
the [Open Utility Stack](https://hupe1980.github.io/open-utility-stack/), open source for
energy, e-mobility and telco. It
speaks the stack's role contracts (`erasure@1`, `order@1`, `product-lifecycle@1`), so any system that
speaks them can work beside it or take its place. See the
[platforms](https://hupe1980.github.io/open-utility-stack/docs/platforms/) and the
[contracts](https://hupe1980.github.io/open-utility-stack/docs/contracts/).

## License

Licensed under either of [Apache License 2.0](LICENSE-APACHE) or
[MIT](LICENSE-MIT), at your option.
