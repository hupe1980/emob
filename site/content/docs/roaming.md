+++
title = "EV roaming with OCPI 2.3.0, 2.2.1 and 2.1.1"
weight = 16
description = "Connect roaming partners to emob over OCPI 2.3.0, 2.2.1 or 2.1.1, as CPO and as eMSP: registration, cards, live status, remote start, CDRs, disputes."

[extra]
nav = "Roaming"
+++

emob roams over OCPI in both roles: partners' drivers charge at your stations, and your drivers charge at theirs. `roamd` speaks OCPI 2.3.0, 2.2.1 and 2.1.1, each partner in the version it registered in, and says what a conversion cost.

| You are | The partner is | Start here |
|---|---|---|
| the charge point operator (CPO) | an eMSP whose drivers use your stations | [Onboard an eMSP](#onboarding-an-emsp-partner) |
| the mobility provider (eMSP) | a CPO whose stations your drivers use | [Onboard a CPO](#onboarding-a-cpo-partner) |

## Before the first partner

Put `roamd` behind a TLS proxy on a public host and set the address partners use:

```toml
[roaming]
public_url = "https://emob.example.com/ocpi"
```

`roamd` calls only `https` addresses on the public internet, so a partner cannot point it at an internal service. `reach_back_allow` opens named hosts, for development.

Either side may start the registration. Hand the partner your versions URL (`…/ocpi/versions`; for a CPO on 2.1.1, `…/ocpi/emsp/versions`) and its Token A, or add `register` and let `roamd` start. The desk's **Roaming partners** page shows the last attempt and the clause that failed. A partner that unregistered can be let in again with **Reopen the registration**.

## Onboarding an eMSP partner

```toml
[[partners]]
party = "DE*EMT"
token_a_env = "PARTNER_DE_EMT_TOKEN_A"
[partners.billing]
name = "EMT Mobility GmbH"
# …street, post_code, city, country, vat_id
```

| OCPI module | What the partner gets |
|---|---|
| Locations | every station marked `publicly_accessible`, with live status |
| Tariffs | the tariffs that price its sessions |
| Tokens | emob takes its cards by push, and pulls them hourly |
| Sessions | at the start, every five minutes while energy rises, at the end |
| CDRs | each settled record with its signed meter values |
| Commands | remote start, stop, reservation and its cancellation |

Rehearse it with [`emobtest`](@/docs/emobtest.md) as the eMSP. It checks locations and tariffs, pushes a card and starts a charge:

```console
emobtest ocpi emsp http://127.0.0.1:9583/ocpi/versions --token-a "$PARTNER_DE_EMT_TOKEN_A" \
  --party DE*EMT --card 04EE0000000001 --whitelist ALWAYS --start DE*ABC*E00001 --wait 120
```

### Drivers of a partner at your stations

`csmsd` asks `empd` first, and `roamd` only for a card `empd` never issued. The card's whitelist setting decides:

| Whitelist | Decision |
|---|---|
| `ALWAYS` | the held card list; nobody is asked |
| `ALLOWED`, `ALLOWED_OFFLINE` | the issuer in real time; without an answer in 1.5 seconds, the held list |
| `NEVER` | the issuer only; no answer is a refusal |

A card that two partners hold charges only when exactly one of them allows it. The record goes to the partner that allowed the charge, never to whoever a contract number suggests. [`billd` invoices it](@/docs/settlement.md#partner-invoices) at the month's end.

## Onboarding a CPO partner

```toml
[[partners]]
party = "NL*TNM"
roles = ["cpo"]
token_a_env = "PARTNER_NL_TNM_TOKEN_A"
register = { versions = "https://ocpi.partner.example/versions", token_env = "PARTNER_NL_TNM_THEIR_TOKEN_A" }
# cdr_owners = ["BE*ALT"]   # further CPOs its platform sends for
```

The partner then reads your cards, asks for authorisation in real time, and reports sessions and CDRs. Test your side with `emobtest` as the CPO, or let the partner test its platform before emob runs:

```console
emobtest ocpi cpo http://127.0.0.1:9583/ocpi/versions --token-a "$PARTNER_NL_TNM_TOKEN_A" \
  --party NL*TNM --allowed 04A1B2C3D4E5F6 --blocked 04DEADBEEF0001
emobtest ocpi emsp https://ocpi.partner.example/versions --token-a "$THEIR_TOKEN_A" \
  --public-url https://emsp.test.example --card 04A1B2C3D4E5F6 --wait 900
```

### Your drivers at a partner's station

Name the partner's point and its published ad-hoc tariff, and list the point in a [provider plan](@/docs/pricing.md#provider-plans):

```toml
[[external_points]]
evse = "DE*PRT*E0001"
operator = "DE*PRT"
uid = "EVSE-0001"        # the partner's OCPI evse_uid, when it differs
tariff = "prt-adhoc"     # the partner's price, in [[tariffs]]
location = { id = "PRT-1", name = "Partner Hub", street = "Ring", house_number = "2", postal_code = "80331", city = "München", country = "DE", latitude = "48.137", longitude = "11.575", time_zone = "Europe/Berlin" }
```

Register the partner's meter in `[[meter_keys]]`. `roamd` checks the signed values of each CDR against it. The driver pays the price of the accepted offer, not the partner's amount, and sees the charge in the portal. A record without verifiable values is not billed.

## What happens to a partner's CDR

| Answer | Means |
|---|---|
| accepted | new, and it holds |
| duplicate | already held, unchanged |
| conflicted | already held, and this one differs: a person decides |
| disputed | well formed, but the claim does not hold here; not booked |
| rejected | it fails OCPI's own checks |
| unauthorised | this partner may not send this record |

emob checks that the periods add up, times agree and the contract id is valid. It repairs nothing.

**Your own CDRs** are sent again until the partner answers about the record. An accepted CDR is final `[OCPI 2.3.0 §mod_cdrs]`. `roamd` sends no Credit CDR, so it refuses to replace one; correct the money by [cancelling the invoice](@/docs/settlement.md#cancel-and-reissue). `settles_within_days` says when an unanswered record is late.

## What a conversion costs

Every conversion returns the document and notes on what it could not carry. Examples:

- OCPI counts time in hours, and 20 minutes is 0.3333 h. The amount comes from seconds, so the partner's recalculation can differ.
- OCPI 2.1.1 has no field for signed meter values; its CDRs go without them.

A conversion that would be false is refused: a record without a price, because `0.00` means free of charge; energy fed back, because a CDR has no sign for it; a tariff condition that the other side would drop.

## Hubject and OICP

[`emob-roam`](https://crates.io/crates/emob-roam) builds OICP 2.3 documents for Hubject as a library. `roamd` does not send them. An OICP record carries no money: the price travels as a separate pricing product, which has no tiers.

## In Rust: `emob-roam`

```rust
use emob_roam::ocpi::cdr::to_ocpi;

let crossing = to_ocpi(&cdr, &partner, &context)?;   // the OCPI 2.3.0 document
for reason in crossing.reasons() {
    eprintln!("{reason}");   // by JSON Pointer into the partner's document
}
```

`emob_roam::preflight` checks an arriving CDR, and `emob_roam::from_ocpi` reads it without inventing unit prices. OCPI itself comes from [`ocpi-kit`](https://crates.io/crates/ocpi-kit).

**Related:** [Billing](@/docs/settlement.md) · [Tariffs](@/docs/pricing.md) · [AFIR data feed](@/docs/locations.md) · [emobtest](@/docs/emobtest.md)
