# emob-billing

Invoices for EV charging in Rust: turns charge detail records (CDRs) into EN 16931 and XRechnung e-invoices (UBL or CII), decides the VAT of roaming settlements, and writes cancellations and double-entry postings.

[![crates.io](https://img.shields.io/crates/v/emob-billing.svg)](https://crates.io/crates/emob-billing) [![docs.rs](https://img.shields.io/docsrs/emob-billing)](https://docs.rs/emob-billing) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-billing.svg)](#license)

```console
cargo add emob-billing
```

## Example

A German charge point operator bills a French mobility provider for a month:

```rust
use emob_billing::{Counterparty, InvoiceBuilder, TaxStatus, en16931, postings};
use rust_decimal::dec;
use time::macros::date;

fn bill(records: &emob_cdr::CdrLedger) -> Result<String, Box<dyn std::error::Error>> {
    let seller = Counterparty::new(
        "Stadtwerke Musterstadt GmbH",
        "Musterstadt",
        TaxStatus::business("DE", "DE123456789"),
    );
    // It resells the electricity, so the VAT is due in France, by the buyer [UStG §3g].
    let buyer = Counterparty::new(
        "Mobilité SAS",
        "Lyon",
        TaxStatus::reseller("FR", "FR12345678901"),
    );

    let invoice = InvoiceBuilder::new(
        "R-2026-0007",
        date!(2026-07-01),
        (date!(2026-06-01), date!(2026-06-30)),
        emob_core::TimeZone::new("Europe/Berlin")?,
        seller,
        buyer,
    )
    .supplied_from("DE", dec!(19)) // where the charge points stand, and the rate there
    .ledger(records)
    .due_on(date!(2026-07-15))
    .build()?
    .value;

    assert!(postings::postings_for(&invoice).balances());
    let xml = en16931::write(&invoice, en16931::Specification::Core, en16931::Syntax::Ubl)?;
    Ok(xml.value)
}
```

## What it does for you

- **The totals add up.** Amounts are rounded once, per line, as EN 16931 sums them. `Invoice::rounding_residual` states the difference to the exact records.
- **The document is valid.** `en16931::write` returns UBL or CII only when the chosen `Specification` (EN 16931, XRechnung for a public buyer, or Peppol BIS 3) accepts it.
- **Only what may be billed is billed.** Refused by name: a record that fails `emob_cdr::validate`, a corrected record beside its correction, energy fed back by the car, and a German price per kWh or minute without signed meter values `[MessEG §33]`.
- **An issued invoice is not changed** `[UStDV §31(5)]`. `Invoice::cancellation` writes the credit note over all of it, `InvoiceBuilder::replacing` the new invoice; both name the original.
- **One line can be credited**: `Invoice::line_credit`.
- **Days are local.** The billing time zone decides which day and month a session belongs to.

## VAT on roaming

Recharging is a supply of electricity (CJEU C‑282/22), sold by the operator to the provider and by the provider to the driver (C‑60/23). `TaxTreatment::decide` applies it:

| Buyer | VAT |
|---|---|
| a provider in another EU country | reverse charge, place of supply is the provider's country `[UStG §3g]`, `[UStG §13b]` |
| a provider where the operator is established too (`also_established_in`) | that country's standard rate |
| a driver at the point | the rate where the point stands |
| a provider outside the EU | outside the scope of EU VAT |

A periodic fee is a separate service with its own rate (`InvoiceBuilder::subscription`). A country without a known rate is refused. This is software, not tax advice.

## API at a glance

| Item | Purpose |
|---|---|
| `InvoiceBuilder`, `Invoice`, `InvoiceLine` | build an invoice; its lines, totals, cancellation and credits |
| `Counterparty`, `TaxStatus` | the parties and their VAT status |
| `TaxTreatment`, `VatRates` | the VAT decision, and standard rates by country |
| `en16931::to_en16931`, `en16931::write` | the document with its validation report; the file |
| `Specification`, `Syntax` | EN 16931, XRechnung or Peppol BIS 3; UBL or CII |
| `PaymentDetails` | direct debit or transfer, as printed; the crate collects nothing |
| `postings::postings_for` | balanced postings by role (receivable, revenue, VAT); you map roles to accounts |
| `handover` | a closed month as lines for an external account system |
| `BillingError` | every refusal |

No I/O, no clock: the same records give the same bytes. The feature `serde` (on by default) adds `Serialize` and `Deserialize`. `Debug` masks an IBAN.

Background: [Settlement and billing](https://hupe1980.github.io/emob/docs/settlement/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
