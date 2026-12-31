+++
title = "EV charging compliance: AFIR, LSV, NIS2, THG-Quote"
weight = 17
description = "52 dated duties for EV charging operators from AFIR, ISO 15118, LSV, PAngV, MessEG, NIS2, CRA and § 14a, checked in code, and the THG-Quote filing."

[extra]
nav = "Compliance"
+++

emob knows 52 duties of charge point operators and mobility providers, each with its legal source and the day it starts. It judges every point, provider and company of your estate against them, and names what to fix. It is a tool, not legal advice.

## Sweep the estate

`agentd` checks every station against every duty once a day. Today on the desk shows what is breached, grouped by duty, and what will be breached when a duty starts. It also names each meter whose verification period ends, and the day to apply for a new one `[MessEG §38]`. Duties that depend on something your estate does not state are listed once, as a question to you, and never counted as met.

A station's page shows, under **AFIR 2027 in operation**, how often it settled a card payment and verified a Plug & Charge contract. That is evidence, not a verdict.

## Every duty in the calendar

**52 duties** over three subjects: the charge point, the mobility provider and the company.

| Duty | Source | From | Applies to |
|---|---|---|---|
| Ad-hoc charging without a contract | `[AFIR Art. 5(1)]` | 13.04.2024 | public; **a free point satisfies it outright** |
| A payment instrument widely used in the Union | `[AFIR Art. 5(1)]` | 13.04.2024 | public ∧ paid ∧ **deployed** ≥ 13.04.2024 |
| …retrofit at ≥ 50 kW on TEN-T **or a safe and secure parking area** | `[AFIR Art. 5(1)]` | 01.01.2027 | reaches points deployed before 13.04.2024 |
| The right *not* to use automatic authentication | `[AFIR Art. 5(2)]` | 13.04.2024 | public ∧ offers it |
| **Prices must not discriminate** between end users and providers, or between providers | `[AFIR Art. 5(3)]` | 13.04.2024 | public; differentiation only if proportionate and objectively justified |
| At ≥ 50 kW the ad-hoc price is **based on a price per kWh** | `[AFIR Art. 5(4)]` | 13.04.2024 | deployed ≥ 13.04.2024 |
| At ≥ 50 kW the €/kWh and any occupancy fee shown at the station | `[AFIR Art. 5(4)]` | 13.04.2024 | deployed ≥ 13.04.2024 |
| Below 50 kW every component available, **in the prescribed order** | `[AFIR Art. 5(4)]` | 13.04.2024 | **no deployment-date limit** |
| The **Arbeitspreis** (price per kWh) at or beside the point, by one of three named media | `[PAngV §14(2)]` | **28.05.2022** | public ∧ paid ∧ an ad-hoc payment method is in use — **at any power** |
| …and, where a **web-based** system is used, through it before the session starts | `[PAngV §14(2)]` | 28.05.2022 | a second duty, not a fourth medium |
| …and every further price completely, **in immediate vicinity** | `[PAngV §14(3)]` | 28.05.2022 | arises only where such a price is charged |
| **The interface Annex II names** — AC ⇒ Type 2, DC ⇒ CCS Combo 2, *"at least"* | `[AFIR Art. 21(1)]` | 13.04.2024 | public — read off the connector list; `[DA-656]` replaced points 1.1–1.4 and excepts two bands at 3.7 kW |
| Provider: disclose every component, e-roaming costs included | `[AFIR Art. 5(5)]` | 13.04.2024 | the provider's own statement (`ProviderProfile`) |
| Provider: **no** extra charge for cross-border e-roaming | `[AFIR Art. 5(5)]` | 13.04.2024 | the provider's own statement |
| Every public point is a **digitally-connected** recharging point | `[AFIR Art. 5(7)]` | 14.10.2024 | public |
| **Smart-recharging capable** | `[AFIR Art. 5(8)]` | 13.04.2024 | built after 13.04.2024 ∨ renovated after 14.10.2024 |
| **Fixed cable** on every public DC point | `[AFIR Art. 5(10)]` | 14.04.2025 | public ∧ DC |
| A **third-party owner** must supply a point whose characteristics let the operator meet 5(2), (7), (8), (10) | `[AFIR Art. 5(11)]` | 13.04.2024 | public ∧ the operator does not own it |
| Static data, including the 100%-renewable electricity indicator | `[AFIR Art. 20(2)(a)–(b)]` | 14.04.2025 | public |
| Dynamic status, availability and ad-hoc price | `[AFIR Art. 20(2)(f)]` | 14.04.2025 | all public points, including free charging |
| A free, unrestricted **API registered with the NAP** | `[AFIR Art. 20(3)]` | 14.04.2025 | public |
| …the German feed in the **DATEX II Recharging profile** | `[DATEX-II-Profil]` | 14.04.2026 | public |
| EN ISO 15118-1…-5 | `[DA-656 Anh. 2.1.1]` | 08.01.2026 | public ∧ **installed or renovated** ≥ 08.01.2026 |
| EN ISO 15118-20, public | `[DA-656 Anh. 2.1.2]` | 01.01.2027 | public ∧ installed or renovated ≥ 01.01.2027 |
| EN ISO 15118-20, **private Mode 3/4** | `[DA-656 Anh. 2.1.3]` | 01.01.2027 | private ∧ not Mode 2 ∧ installed or renovated ≥ 01.01.2027 |
| EN IEC 61851-1, **private Mode 2** | `[DA-656 Anh. 2.1.3]` | 01.01.2027 | private ∧ Mode 2 ∧ installed or renovated ≥ 01.01.2027 |
| Automatic authentication ⇒ **both** -2 and -20 | `[DA-656 Anh. 2.1.2]` | 01.01.2027 | AutoCharge counts, not only Plug & Charge |
| Every point meets the **technical requirements** (§ 49(1) EnWG) | `[LSV26 §3]` | 01.01.2026 | public — the duty § 5(1)–(3) are exercised over |
| …and the operator can **prove** it on request | `[LSV26 §4]` | 01.01.2026 | § 4(2) |
| Commissioning notified **within two weeks** | `[LSV26 §4]` | 01.01.2026 | § 4(3) runs it from the day a point *became* public |
| Decommissioning notified **unverzüglich** (without undue delay) | `[LSV26 §4]` | 01.01.2026 | § 4(1) Nr. 2 |
| An operator change notified by **both** operators | `[LSV26 §4]` | 01.01.2026 | § 4(1) S. 2 — one notice is not enough |
| Conformity-assessed meter for energy billing | `[MessEG §33]` | 01.04.2019 | bills by energy |
| …on a meter whose **verification period has not expired** | `[MessEG §37(1)]` | 01.04.2019 | bills by energy — eight years `[MessEV Anl. 7 Nr. 6.7]` from the placing on the market, ending with the calendar year `[MessEV §34(2)]` |
| …and every intervention on it recorded, firmware pushes included | `[MessEG §31(2)]` | 01.04.2019 | bills by energy |
| A **provider** billing on somebody else's meter owes a confirmation from its operator | `[MessEG §33(2)]` | 01.04.2019 | the provider's own statement; no daemon derives it |
| Verifiable measured values | `[PTB-A 50.7]` | 01.04.2019 | bills by energy |
| AC metering before the rectifier only in DC stations placed on the market before 2018 and **at most** 50 kW | `[REA 6-A]` | 16.03.2017 | the same number as AFIR's threshold, pointing the other way |
| …and only where the rectification belongs to **one** session | `[REA 6-A]` | 16.03.2017 | a shared rectifier fails it |
| …and the customer must be told the rectification loss is inside the value | `[REA 6-A]` | 16.03.2017 | see [the Eichrecht chain](@/docs/eichrecht.md#rectifier-losses-on-dc-stations-metered-on-the-ac-side) |
| THG-Quote: publishable register entry, lawful metering, issued operator code | `[38k §6(3)]` | standing | public |
| The undertaking gives the authority its details | `[NIS2 Art. 3(4)]` | 06.03.2026 | an Annex I type of at least medium size; three months from coming into scope |
| …and takes **all ten** risk-management measures | `[NIS2 Art. 21(2)]` | 06.12.2025 | a conjunction, not a score |
| …and can warn the CSIRT **within 24 h** | `[NIS2 Art. 23(4)]` | 06.12.2025 | then 72 h, then a report within a month |
| The **management body** approves and oversees the measures | `[NIS2 Art. 20(1)]` | 06.12.2025 | its members are liable |
| …and its members attend cybersecurity training | `[NIS2 Art. 20(2)]` | 06.12.2025 | required for the body, encouraged for all staff |
| A **manufacturer** reports an exploited vulnerability within 24 h | `[CRA Art. 14]` | 11.09.2026 | only where products with digital elements are placed on the market |
| …and places only conformity-assessed products on the market | `[CRA Art. 13]` | 11.12.2027 | Annex I Part I ∧ Part II vulnerability handling |
| A § 14a device is **always controllable** | `[BK6-22-300 Ziff. 4.6]` | 01.01.2024 | a non-public point over 4.2 kW, commissioned from that date |
| The grid operator's reduction **outranks** market-driven load control | `[BK6-22-300 Ziff. 4.6]` | 01.01.2024 | a non-public point over 4.2 kW, commissioned from that date |
| MiSpeL: fed-back energy is relieved of levies only under a Formelsatz with its metering concept | `[MiSpeL A1 3.2.5]` | 21.10.2026 | bidirectional; **an entitlement**, not a duty |
| MiSpeL: until 30.09.2027 only with the grid and metering operators' consent | `[MiSpeL Tenor 9]` | 21.10.2026 | bidirectional; ends 30.09.2027; **an entitlement** |

The THG-Quote and the two MiSpeL entries are entitlements: whoever misses them breaks no law, but forgoes money. The report keeps them apart from breaches.

## Dates and exemptions that are easy to miss

- **Deployed, built or renovated.** AFIR uses three wordings. The card-payment duty binds points *deployed* from 13.04.2024; smart recharging also binds points *renovated* after 14.10.2024; ISO 15118 binds points *installed or renovated* from its date `[DA-656 Anh. 2.1]`.
- **A QR code** meets the payment duty only below 50 kW `[AFIR Art. 5(1)]`.
- **The 2027 card-payment retrofit** also reaches safe and secure parking areas, and points deployed before 13.04.2024 `[AFIR Art. 5(1)]`.
- **Free public charging** needs no payment instrument, but still owes the data feed.
- **ISO 15118-20 binds from 01.01.2027.** The calendar follows published law. An industry position paper asks for 2028; no amending act was published by 18.11.2026.
- **A depot charger opened to the public** owes its LSV notice from that day `[LSV26 §4]`.
- **An operator change** is notified by both operators `[LSV26 §4]`.

The Bundesnetzagentur may inspect a public point, demand a retrofit and forbid its operation `[LSV26 §5]`.

## NIS2 and the Cyber Resilience Act

These bind the company, not the charge point. NIS2 covers charge point operators of at least medium size `[NIS2 Anh. I]`: 250 staff, or more than €50 million turnover **and** more than €43 million balance sheet, make an essential entity. In Germany the duties apply since 06.12.2025, without transition. All ten risk-management measures are required `[NIS2 Art. 21(2)]`.

The CRA binds whoever places products with digital elements on the market. For emob itself, the repository has a [disclosure route](https://github.com/hupe1980/emob/blob/main/SECURITY.md), and each release an SBOM and build provenance.

## THG-Quote: the greenhouse-gas quota

Electricity charged at public points can be sold to fuel suppliers as a greenhouse-gas quota. The desk's **GHG quota** page collects a year, says what each point misses and makes the file for the Umweltbundesamt.

A public point counts when all of this holds `[38k §6(3)]`:

1. the regulator published it, or you consented to publication;
2. the energy was measured under calibration law; only verified signed values count;
3. you hold an identification code of a registration organisation `[AFIR Art. 20(1)]`.

### File a year

1. In January, open **GHG quota**. **Enter the declaration** and fix what the points miss.
2. **Make the file.** Paste its rows as values into the authority's form, from row 5. Check postal codes that begin with zero. The sums for the cover sheet stand beside it.
3. Send the form with the signed declarations to the Umweltbundesamt.
4. **Mark as filed**, with the day and the file reference. This is final: a point is notified once per year `[38k §8(1) S. 3]`.

| | Public points `[38k §6]` | Vehicles `[38k §7]` |
|---|---|---|
| who files | the operator | the registered holder |
| quantity | signed energy | an announced estimate per vehicle |
| evidence | the meter's signature | the registration certificate, at most a year old |
| deadline `[38k §8(1)]` | 28 February of the following year | 15 November of the year itself |

Name vehicles by an internal number; a number plate is refused. Energy fed back never counts.

emob knows the announced emission values of 2026 and 2027 `[38k §5(4)]`. State any other year under `[quota]` with its reference; without one there is no file. Electricity from your own photovoltaics or wind counts at the plant's value only with the proofs of `[38k §5(5)]`. The page shows energy and kg CO₂e, not a price.

## E-invoices, § 14a, MiSpeL, AI Act

- **E-invoices.** German businesses with more than €800,000 turnover must issue them from 01.01.2027 `[UStG §14(1)]`; [`billd` does](@/docs/settlement.md#partner-invoices).
- **§ 14a EnWG** covers non-public points above 4.2 kW. [`sited` carries the limits out](@/docs/smart-charging.md).
- **MiSpeL** relieves energy fed back of levies. [The desk nets each month](@/docs/bidirectional.md).
- **AI Act Art. 50.** No emob page, letter or event is written by a language model. If you put an AI assistant in front of emob's MCP tools, telling people so is your duty.

## In Rust: `emob-core`

```rust
use emob_core::obligation::assess;
use time::macros::date;

let report = assess(&point, date!(2027-01-01));

for finding in report.breaches() {
    println!("{}  {}", finding.obligation.citation, finding.obligation.remedy);
}
```

`assess_provider` and `assess_undertaking` judge the other two subjects, and `starting_between` lists what is coming. The date is an argument, so a past answer can be repeated. Six answers are possible: satisfied, failing, not applicable, not yet in force, no longer in force, and a duty of another subject.

## Limits

- You state the facts about a point, such as its type of access, its owner or whether it lies on the TEN-T network. emob does not look them up.
- NIS2 supervision differs for essential and important entities; the calendar names the class and judges both alike.

**Related:** [Eichrecht](@/docs/eichrecht.md) · [Tariffs](@/docs/pricing.md) · [AFIR data feed](@/docs/locations.md) · [Plug & Charge](@/docs/plug-and-charge.md)
