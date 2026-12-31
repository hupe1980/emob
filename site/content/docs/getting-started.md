+++
title = "Verify, price and bill an EV charging session in Rust"
weight = 1
description = "Try emob with one command, then use its Rust crates: verify OCMF signed meter values, price a session under AFIR, build a CDR and write an e-invoice."

[extra]
nav = "Getting started"
+++

`just demo` shows all of emob on your machine within a minute. After that, this page takes one charging session through the Rust crates: verify the signed meter values, split the energy, price it, and write the invoice.

## Try the demo

You need Rust, [`just`](https://just.systems) and `openssl`. Without Rust, `just demo` runs the released image with Docker.

```console
git clone https://github.com/hupe1980/emob && cd emob
just doctor      # what is missing, and how to install it
just demo
```

It starts simulated stations, the services and two test partners, and prints the links: the operator desk, a driver's receipt, a partner's invoice and the customer portal. Ctrl-C ends it and removes its data.

Things to try:

- Open the receipt on a phone and tap **Selbst prüfen**: the phone checks the signed values itself.
- On the desk, open the refused session and see [why it was not billed](@/docs/desk.md#investigate-a-refused-session).
- [Cancel and reissue](@/docs/desk.md#cancel-and-reissue-a-partner-invoice) the partner invoice.
- [Enrol a driver](@/docs/desk.md#enrol-a-driver) with the card `STOCK-1004`.

<div class="shot-pair">
<figure class="shot phone">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/heute-mobile-dark.webp"><img src="../../img/heute-mobile-light.webp" width="390" height="844" loading="lazy" alt="Heute on a phone: the charging success rate, its causes and the sessions that need attention"></picture>
<figcaption>The desk's Today page.</figcaption>
</figure>
<figure class="shot phone">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/receipt-dark.webp"><img src="../../img/receipt-light.webp" width="390" height="844" loading="lazy" alt="A billed driver receipt: measured, signed, verified, with energy, duration, price and the charging site"></picture>
<figcaption>The driver's receipt.</figcaption>
</figure>
</div>

To run emob with your own stations, go to [Run the estate](@/docs/run-the-estate.md).

## Install the crates

You need Rust **1.96** or later.

```console
cargo add emob-core emob-eichrecht emob-session emob-cdr emob-tariff emob-billing
```

The [architecture page](@/docs/architecture.md#crates) lists every crate. None of these does I/O or reads the clock: you pass every key and every instant.

```mermaid
flowchart LR
    A["emob-eichrecht<br/>verify"] --> C["emob-cdr<br/>record and price"]
    B["emob-session<br/>split"] --> C
    T["emob-tariff"] --> C
    C --> I["emob-billing<br/>invoice"]
    C --> R["emob-roam<br/>partners"]
```

## Step 1: verify the meter values

The station's meter signs its readings in OCMF. You may bill only what the customer can verify `[MessEG §33]`.

```rust
use emob_eichrecht::{ComponentRef, Evidence, KeyRegistry, RegisteredKey};
use ocmf::{Curve, PublicKey, Record};

// The key comes from the meter's type approval, never from the record.
let mut registry = KeyRegistry::new();
registry.insert(
    ComponentRef::Meter { serial: "BQ27400330016".into() },
    RegisteredKey::unbounded(
        PublicKey::from_text(station_public_key, Some(Curve::Secp256r1))?,
        "type approval 2026-01",
    ),
)?;

let records = raw_records
    .iter()
    .map(|r| Record::parse(r))
    .collect::<Result<Vec<_>, _>>()?;

let evidence = Evidence::assemble(&records, &registry, session_start);

match evidence.billable_energy() {
    Some(energy) => println!("bill {energy}"),
    None => for reason in evidence.reasons() {
        eprintln!("blocked: {reason}");
    },
}
```

There is no other way to a billable quantity. Typical reasons for `None`:

```text
record 2: the signature does not match the payload
pagination jumped from 1 to 3: a record is missing or duplicated
the meter was in state Substitute at record 2, which may not be billed
no public key is registered for signing component "meter:BQ1"
```

`emob_eichrecht::transparency::to_xml(&evidence)?` writes the file that the driver checks. [Every check](@/docs/eichrecht.md#what-must-hold-before-a-session-bills)

## Step 2: split into quarter hours

The electricity market settles in quarter hours. The parts add up to the total exactly:

```rust
let split = session.split(Direction::Import)?;

assert!(split.conserves());
assert!(split.fully_measured());  // every boundary had a meter reading
```

## Step 3: price it and build the record

The tariff that rates the session also makes the text the driver sees before it `[AFIR Art. 5(4)]`:

```rust
use emob_cdr::{Acceptance, CdrBuilder, CdrLedger, EvidenceRef};
use emob_core::TimeZone;
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind, check_afir, describe};

let berlin = TimeZone::new("Europe/Berlin")?;
let tariff = Tariff::simple("ad-hoc-dc".parse()?, Currency::EUR, TariffKind::AdHoc, berlin, vec![
    PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
    PriceComponent::new(Dimension::ParkingTime, dec("6.00")).with_vat(dec("19")),
]);

assert_eq!(describe(&tariff, session.started_at).one_line(),
           "0.49 EUR / kWh · 0.10 EUR / min");
assert!(check_afir(&tariff, dec("150")).is_lawful());   // on a 150 kW point

let cdr = CdrBuilder::from_session(&session, Direction::Import)?
    .key(party, "cdr-1".parse()?)
    .evidence(EvidenceRef::from_evidence(&evidence, "OCMF"))
    .rated_with(&tariff)
    .build()?;

assert_eq!(cdr.total_cost().unwrap().to_string(), "8.82 EUR"); // 18.000 kWh × 0.49

let mut ledger = CdrLedger::new();
assert_eq!(ledger.accept(cdr.clone()), Acceptance::Stored);
assert_eq!(ledger.accept(cdr), Acceptance::Duplicate);         // a retry
```

The builder refuses a record that contradicts its signed values. [How sessions are priced](@/docs/pricing.md#how-a-session-is-priced)

## Step 4: write the invoice

```rust
use emob_billing::{InvoiceBuilder, Specification, Syntax, en16931, postings};

let crossing = InvoiceBuilder::new("R-2026-0001", issued, (from, to), zone, cpo, driver)
    .supplied_from("DE", dec("19"))  // country of supply and its VAT rate
    .ledger(&ledger)
    .due_on(due)
    .build()?;

let invoice = crossing.value;
let xml = en16931::write(&invoice, Specification::Core, Syntax::Ubl)?.value;

assert!(postings::postings_for(&invoice).balances());
```

VAT follows from the parties: an invoice to a provider in another member state is a reverse charge `[UStG §3g]`. [Billing in detail](@/docs/settlement.md)

## Check a charge point against the law

```rust
use emob_core::obligation::{assess, Verdict};
use emob_core::station::{AdHocPayment, ChargePointProfile};
use time::macros::date;

let mut point = ChargePointProfile::bare("DE*AB7*E840*6487".parse()?, date!(2026-06-01));
point.ad_hoc_payment = AdHocPayment::CardReader;

let report = assess(&point, date!(2027-01-01));
for finding in report.breaches() {
    println!("{}  {}", finding.obligation.citation, finding.obligation.remedy);
}
assert_eq!(report.verdict(), Verdict::Failing);
```

`bare` starts with every fact unmet. [The 52 duties](@/docs/compliance.md)

## Test without hardware

[`emob-sim`](https://crates.io/crates/emob-sim) runs a day of virtual stations that sign real OCMF, with faults you choose:

```rust
use emob_sim::{FaultPlan, Rate, ReferenceDay};

let outcome = ReferenceDay::builder()
    .stations(100)
    .sessions_per_station(4)
    .faults(FaultPlan::everything(Rate::one_in(9)))
    .build()
    .run();

assert!(outcome.reconciles());                 // settled + refused == metered
assert!(outcome.every_refusal_has_a_reason());
```

From Python, use [emobtest](@/docs/emobtest.md).

**Related:** [Run the estate](@/docs/run-the-estate.md) · [Eichrecht](@/docs/eichrecht.md) · [OCPP](@/docs/ocpp.md) · [Architecture](@/docs/architecture.md)
