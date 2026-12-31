+++
title = "OCPP 1.6, 2.0.1 and 2.1: connect charging stations"
weight = 7
description = "Connect OCPP 1.6J, 2.0.1 and 2.1 stations to emob's CSMS: security profiles, station certificates, card payment, price display and signed meter values."

[extra]
nav = "OCPP"
+++

emob's CSMS, `csmsd`, accepts OCPP 1.6J, 2.0.1 and 2.1 over WebSocket. It bills only the meter values the station's meter signed, whatever version the station speaks.

To connect a station, [add it at the desk](@/docs/desk.md#add-a-station) or in the estate, register its meter's public key in `[[meter_keys]]`, and point the station at `wss://<host>:9000/ocpp/<identity>`.

## Security profiles

Each station has one OCPP security profile `[OCPP 2.0.1 Part 2 §A00]`:

| Profile | The station proves itself with | Use |
|---|---|---|
| 1 | a password (HTTP Basic), no TLS | on loopback only |
| 2 | a password over TLS | the usual choice |
| 3 | a TLS client certificate whose CN is its identity | the strongest |

Passwords are kept as Argon2id hashes. The desk mints one per station; for the estate file, print the hash yourself:

```console
printf '%s' "$PASSWORD" | cargo run -q -p csmsd -- hash-password 2.0.1
```

`csmsd` refuses to listen on an open address without TLS (`[csms] tls_cert`, `tls_key`) unless `tls_terminated_by_proxy = true`; profile 3 needs its own TLS. An unknown identity gets `404`, a wrong credential `401`, a connection over `max_connections` `503`. A station that does not offer the OCPP version it was registered with is refused.

TLS 1.3 prefers the post-quantum hybrid `X25519MLKEM768`.

## Station certificates

`csmsd` can sign the certificates of profile-3 stations `[OCPP 2.0.1 Part 2 §A02]`, on all three versions. Give it a CA of its own below `client_ca`:

```toml
[csms]
client_ca = "tls/ca.pem"

[csms.station_ca]
cert = "tls/station-ca.pem"
key = "tls/station-ca.key"
days = 365               # how long a certificate is valid; more than 30
```

A station sends `SignCertificate` and gets a certificate for the identity it signed in with, for client authentication alone. A request is refused when it is not signed by its own key, names another station, uses a curve other than P-384 or P-256, or is the eleventh within a day. The refusal is on the station's page.

**Renew.** Today lists certificates that expire within 30 days. On the station's page, **Have it request a new certificate** asks a connected station for one. The old certificate stays valid until it expires; `csmsd` revokes none. To shut a station out, retire it.

**Move to P-384.** The Open Charge Alliance recommends P-384 over P-256 (OCA-SecAdv-2026-001). Today counts the stations still on P-256. When none is left, set `[csms] p384_only = true`: handshakes and certificates then use P-384 alone. The server certificate must be on P-384 too, and a station that cannot do it no longer connects, on profile 2 as well.

## Authorisation and payment

- **Cards.** `csmsd` asks `empd`, and for an unknown card the [roaming partner](@/docs/roaming.md#drivers-of-a-partner-at-your-stations). No answer in time means `Invalid`: it fails closed.
- **Card terminals.** An OCPP 2.x station with its own terminal starts with a `DirectPayment` token. The session is billed at the ad-hoc tariff `[AFIR Art. 5(1)]`, the OCPP 2.1 `NotifySettlement` is recorded once per payment reference, and the receipt shows what the card paid.
- **Plug & Charge.** Contract certificates are [checked against your PKI roots](@/docs/plug-and-charge.md).

## Price on the display

With `show_price = true`, an OCPP 2.x station shows the price and its version code before the session `[AFIR Art. 5(4)]`, on OCPP 2.1 with the price page's QR code. OCPP 2.1 stations also get the tariff itself (`SetDefaultTariff`), so the display and the invoice use the same tiers. What OCPP cannot express exactly is refused, never rounded.

With `receipt_display_minutes = 5` (1 to 15), the station shows the link to the driver's receipt after the session. It is off by default because the next person at the screen can read it. OCPP 1.6 has neither message.

## Only signed values are billed

OCPP carries the meter twice. `meterStop` and the sampled values are telemetry; in the Open Charge Alliance's own example `meterStop` is the meter's lifetime register, 108,814 Wh, for a charge of 0.636 kWh. The signed OCMF record is what may be billed `[MessEG §33]`.

```mermaid
flowchart LR
    M["meter<br/>signs OCMF"] --> S["station"]
    S -->|"OCPP events"| C["csmsd"]
    C -->|"signed values"| E["Eichrecht checks"]
    C -->|"start, stop,<br/>charging or idle"| R["charge record"]
    E --> R
    T["tariff"] --> R
    T -->|"price"| S
```

| Fact | Taken from |
|---|---|
| the energy | the signed record |
| start and stop | the OCPP events |
| charging or only connected | the OCPP events; a contradicting signed marker is reported |
| the key that verifies | your meter registry, never the station's message |

A retried message is recognised by the digest of its signed bytes and is not counted twice. Everything is journalled before the station gets its answer, so a restart loses nothing.

## In Rust: `emob-ocpp`

[`emob-ocpp`](https://crates.io/crates/emob-ocpp) does this without the daemon: signed values and session shape out of [`ocpp-kit`](https://crates.io/crates/ocpp-kit) events, and a tariff onto OCPP 2.1. Its event type has no field for a numeric meter value.

```rust
let crossing = emob_ocpp::to_ocpp(&tariff, at)?;                      // the tariff that rates
let request = v2_1::SetDefaultTariffRequest::new(0, crossing.value);  // 0 = every EVSE

for reason in crossing.reasons() {
    eprintln!("{reason}");   // what OCPP could not carry, by JSON Pointer
}
```

## Limits

- Contract installation (`Get15118EVCertificate`) answers `Failed`, so the station keeps the contracts it has.
- OCPP 2.1 DER control is not supported. [§ 14a limits](@/docs/smart-charging.md) are charging profiles.
- emob is not OCA-certified. [OCPP conformance](@/docs/ocpp-conformance.md) lists the test cases its own tests cover.

**Related:** [§ 14a and grid limits](@/docs/smart-charging.md) · [Eichrecht](@/docs/eichrecht.md) · [Tariffs](@/docs/pricing.md) · [Test a CSMS with emobtest](@/docs/emobtest.md)
