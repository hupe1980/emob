+++
title = "Eichrecht: verify OCMF signed meter values"
weight = 14
description = "How emob checks OCMF signed meter values under German Eichrecht (MessEG §33): signature, meter key, gaps, clock, and the transparency file for drivers."

[extra]
nav = "Eichrecht"
+++

German calibration law (*Eichrecht*) lets you bill a kilowatt-hour only if the customer can verify the measured value `[MessEG §33]` `[PTB-A 50.7]`. Charging meters sign their readings in OCMF, the Open Charge Metering Format. emob checks every signature and every gap, bills only what holds, and gives the driver the means to check it alone.

To check one value yourself, use [the verifier in your browser](@/verify.md).

```mermaid
flowchart LR
    RAW["OCMF records<br/>from the station"] --> V["signature<br/>holds?"]
    KR[("your meter keys")] --> V
    V --> C["nothing missing<br/>or altered?"]
    C -->|yes| BILL["bill"]
    C -->|no| WHY["not billed,<br/>with the reason"]
    BILL --> R["driver's receipt"]
    WHY --> R
```

## Register your meter keys

The key must come from the meter's paperwork, never from the station: a key sent beside a record only proves that the sender owns one. Enter each meter under `[[meter_keys]]` in the estate. A replaced meter has two keys, each with its period.

## What must hold before a session bills

| Check | Refused when |
|---|---|
| signature | the bytes were not signed by the registered key |
| completeness | a record is missing, added or out of order; the session does not open and close |
| meter state | the meter gave a substitute value or reports an error `[OCMF Tab. 7]` |
| unit and register | begin and end differ in unit or register |
| direction | the record says export, the session says draw `[OCMF Tab. 25]` |
| identification | the station's identification failed or changed on the way `[OCMF Tab. 11]` |

A valid signature is not enough: with a record deleted from the middle, every other signature still holds. Only the page numbers show it.

**Energy and time are judged apart.** If the meter's clock was not synchronised, the price per kWh bills and a price per minute does not `[OCMF Tab. 19]`. A time span below the clock's resolution, at most 60 seconds, is not billed either `[REA 6-A §3.1]`.

A refused session is never lost. It stands on the desk with its reason and the paragraph, and the driver's receipt says *Nicht abgerechnet*.

## The driver receipt

Every session has a receipt page at `<public_url>/r/<token>`. It states the verdict, the energy and the price, without a name or card number. The driver can check it in three ways:

1. compare the **meter key** with the label on the charge point;
2. load the **transparency file** into the independent S.A.F.E. Transparenzsoftware;
3. press **Selbst prüfen**: the browser checks every signed value on the phone, offline once loaded.

<div class="shot-pair">
<figure class="shot phone">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/receipt-dark.webp"><img src="../../img/receipt-light.webp" width="390" height="844" loading="lazy" alt="A billed receipt: Gemessen, signiert, geprüft — 26.984 kWh, 22 minutes, 13.22 euros at Betriebshof Musterstadt, with the price line"></picture>
<figcaption>A billed session.</figcaption>
</figure>
<figure class="shot phone">
<img src="../../img/receipt-refused.webp" width="390" height="844" loading="lazy" alt="A refused receipt: Nicht abgerechnet — a signature does not match the meter value, with the signed begin and the altered end reading 9403.503 kWh">
<figcaption>The demo's altered session.</figcaption>
</figure>
</div>

On the command line:

```console
emob verify transparenz.xml   # 0: all verified · 1: one did not · 2: one could not be checked
```

The link cannot be guessed, but whoever has it can read the receipt. Each line of a partner invoice carries it. A station can [show it on its display](@/docs/ocpp.md#price-on-the-display).

## Rectifier losses on DC stations metered on the AC side

A DC station may meter before the rectifier, so that its loss is inside the billed value, only when all of this holds `[REA 6-A §3.2]`:

1. it was placed on the market before 2018 and has at most 50 kW;
2. the loss belongs to one session, so no rectifier is shared;
3. the customer is told that the loss is in the value.

If the meter compensates cable loss `[OCMF Tab. 7, CL]`, the invoice line states the figure. It is never subtracted.

## Your other duties

- **Verification period.** A meter of a charging station may be used for eight years from its placing on the market, until the end of that calendar year `[MessEG §37(1)]` `[MessEV §34(2)]` `[MessEV Anl. 7 Nr. 6.7]`. An application at least ten weeks before keeps it in use `[MessEG §38]`. The [compliance sweep](@/docs/compliance.md#sweep-the-estate) names each date in advance.
- **Interventions.** Record every maintenance, repair and firmware change of a meter `[MessEG §31(2) Nr. 4]`.
- **Someone else's meter.** When you bill on a partner's meter, have the partner confirm that it meets its duties `[MessEG §33(2)]`.

## In Rust: `emob-eichrecht`

[`emob-eichrecht`](https://crates.io/crates/emob-eichrecht) has one way to a billable quantity, and it answers `None` when a check failed:

```rust
let evidence = Evidence::assemble(&records, &registry, session_start);

match evidence.billable_energy() {
    Some(energy) => println!("bill {energy}"),
    None => for reason in evidence.reasons() { eprintln!("blocked: {reason}") },
}
let xml = transparency::to_xml(&evidence)?;   // the driver's file
```

[`ocmf`](https://crates.io/crates/ocmf) parses the records and keeps the signed bytes as written. It is tested against the S.A.F.E. reference corpus: 256 records from eleven manufacturers, with OpenSSL's verdict on each.

## Limits

- secp192r1, secp256r1, secp256k1 and secp384r1 are verified. The brainpool curves and secp192k1 are refused by name.
- A session that drew and fed back has [two records](@/docs/bidirectional.md), never a difference.

**Related:** [Verify a value](@/verify.md) · [OCPP](@/docs/ocpp.md) · [Tariffs](@/docs/pricing.md) · [Billing](@/docs/settlement.md)
