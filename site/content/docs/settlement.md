+++
title = "EV charging billing: CDRs and EN 16931 e-invoices"
weight = 15
description = "How emob bills EV charging: a CDR per session, monthly EN 16931 or XRechnung invoices to partners, cancel and reissue, VAT, and the account system."

[extra]
nav = "Billing"
+++

emob turns each verified session into a charge detail record (CDR) and bills it on one of three ways. Roaming partners get a monthly EN 16931 e-invoice. Drivers and fleets get their month through your account system. A card payment at the station gets a receipt.

| Who pays | What emob does | Who collects |
|---|---|---|
| a roaming partner | issues one invoice per month, in EN 16931 or XRechnung | the account system |
| a driver or fleet with a contract | closes the month and hands over the rated lines | the account system, on one bill |
| a card at the station | keeps the payment beside the session | the payment terminal |

## Partner invoices

`billd` closes each partner's previous month once, by itself. The seller comes from `[billing]`, the buyer from the partner's entry. Each line carries the driver's receipt link.

A record that arrives after the close goes on a **supplement** for the month of its supply `[UStG §14(4) Nr. 6]`, with the partner's next close. Months, invoice dates and the year in an invoice number follow `[billing] time_zone`, `Europe/Berlin` by default: a session that ends at 23:30 UTC on 30 June belongs to July.

Set `specification = "xrechnung"` on a partner that needs XRechnung 3.0; the default is EN 16931 itself. An invoice that would break its rules is not issued. German businesses with more than €800,000 turnover must issue e-invoices from 1 January 2027 `[UStG §14(1)]`.

### The invoice page

Every invoice has a page at `<public_url>/i/<token>`, with every session, its receipt link and the VAT, and the two files that are the invoice in law:

| Path | Answers |
|---|---|
| `/i/{token}` | the page, in German or with `?lang=en` in English |
| `/i/{token}/ubl.xml` | the invoice as UBL 2.1 |
| `/i/{token}/cii.xml` | the invoice as UN/CEFACT CII |

The link needs no login, so treat it as confidential. It shows an IBAN by country and last four digits only. To have invoices sent on, [connect your ERP or Peppol provider](@/docs/interfaces.md#send-invoices-to-the-erp).

### Cancel and reissue

An issued invoice is never changed. A person with the finance role [opens it at the desk](@/docs/desk.md#cancel-and-reissue-a-partner-invoice), gives a reason and sees the result first. Then `billd` issues two documents: a cancellation over the same amount that names the invoice `[UStDV §31(5)]`, and a new invoice, unless there is nothing left to bill. Both follow the first one to the partner, the books and the account system. A cancellation is always in full.

## The handover to the account system

Drivers and fleet payers get one bill for charging and everything else you sell them, so emob does not issue it. `billd` hands the closed month to the account system named in `[account_system]`. [konto](https://github.com/hupe1980/konto) is one; it numbers the bill, collects, books bank payments and duns.

| What | Contract | Sent to |
|---|---|---|
| the bill's address and delivery | `account-holder@1` | `POST {url}/accounts/{account}/holder` |
| a month's heading and rated lines; credits as negative lines | `bill-section@1`, `rated-charge@1` | `POST {url}/events`, signed batches |
| a partner invoice or cancellation, to book and collect | number, digest, amounts per VAT rate | `POST {url}/receivables` |

- **In order, once.** Deliveries of an account follow each other, and a repeat is recognised.
- **A refusal holds that account only**, until a finance writer presses **Send again**.
- **Payments come back.** The desk and the portal show what was delivered and paid.

A partner's invoices are handed over when its entry names an `account_system` account. The account system takes euro and the VAT categories S, Z, E, AE and O.

`just accounts` runs the released konto image against the demo's months and compares every bill with what emob closed.

## Drivers and fleets

A finance writer [closes a month](@/docs/desk.md#close-a-driver-or-fleet-billing-month) and can [credit one line](@/docs/desk.md#credit-one-billed-line). Closing again after late usage keeps earlier credits. Energy a car [fed back](@/docs/bidirectional.md) is a credit line of its own.

## VAT

- **Roaming.** The chain CPO, provider, driver is two supplies of goods (CJEU C-60/23). The supply to the provider is taxed where the provider is established `[UStG §3g]`: a French provider of a German operator gets a reverse-charge invoice.
- **Outside the EU** the supply is out of scope; the seller's legal registration must then be stated.
- **Subscriptions** are a service, taxed at the seller's place for a private customer `[UStG §3a(1)]`, also when the energy was drawn abroad. One document can carry both.
- **The gross price stays.** Where the tariff's rate differs from the rate at the place of supply, the driver still pays the price that was shown.

A reverse charge without both VAT ids is refused.

## Quarter hours

A session is split into the quarter hours it touched, and the parts add up to the meter's total exactly. Where a clock-aligned reading is missing, the value is interpolated and marked as such. Set stations to send signed values on every quarter hour (`AlignedDataInterval = 900`) to have them measured.

Under *Durchleitung* the energy of each quarter hour goes to the balance group of the driver's supplier `[A6 §IV.1]`. German market messages label a period by its end `[PTB-A 50.7 §3.1.7.2]`; `split.market_series()` does so. A § 14a reduction is not balanced back `[BK6-22-300 Ziff. 4.8]`.

## In Rust

[`emob-session`](https://crates.io/crates/emob-session) splits, [`emob-cdr`](https://crates.io/crates/emob-cdr) builds and checks records, [`emob-billing`](https://crates.io/crates/emob-billing) writes invoices and postings.

```rust
let cdr = CdrBuilder::from_session(&session, Direction::Import)?
    .key(party, "cdr-1".parse()?)
    .evidence(evidence_ref)        // the verified signed values
    .rated_with(&tariff)
    .build()?;

let crossing = InvoiceBuilder::new("R-2026-0001", issued, period, zone, cpo, driver)
    .supplied_from("DE", dec("19"))
    .ledger(&ledger)
    .due_on(due)
    .build()?;
let xml = en16931::write(&crossing.value, Specification::XRechnung, Syntax::Ubl)?;
```

`CdrBuilder` refuses a record that contradicts its signed values. `CdrLedger` stores a repeated record once and reports a changed one under the same id as a conflict. `InvoiceBuilder` refuses unsigned German energy `[MessEG §33(3) Nr. 1]` and energy fed back. Every invoice is checked against the rules of the standard.

## Limits

- No ZUGFeRD: emob writes the CII file, not the PDF around it.
- No credit notes to businesses that feed energy back `[UStG §14(2)]`.

**Related:** [Tariffs](@/docs/pricing.md) · [Eichrecht](@/docs/eichrecht.md) · [Roaming](@/docs/roaming.md) · [The desk](@/docs/desk.md#billing)
