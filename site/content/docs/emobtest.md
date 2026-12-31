+++
title = "Test a CSMS from Python with emobtest"
description = "emobtest is a Python toolkit for EV charging tests: OCPP stations and cars, signed OCMF meter values, tariffs, OCPI partners, webhooks and conformance."
weight = 23

[extra]
nav = "emobtest"
+++

`emobtest` tests a charging platform from Python, emob or any other. It plays stations, cars, roaming partners and webhook receivers, and it uses emob's own Rust crates to check signatures and prices.

```console
pip install emobtest
```

It needs Python 3.11 or later and nothing else. An `AssertionError` means that the system under test is wrong, a `ValueError` that the test is.

## Charge a car at a station

```python
import emobtest as et

with et.Station("wss://csms.example/ocpp", "CP-1", password="…", ocpp="2.0.1") as cp:
    cp.expect_display("Preisstand")
    session = cp.charge(card="04A1B2C3D4E5F6", car=et.Car.compact(soc=20), minutes=30)
    session.assert_accepted().assert_bills()
    cp.charge(card="04A1B2C3D4E5F6", fault="tampered")   # a CSMS must refuse it
```

The station speaks OCPP 1.6, 2.0.1 or 2.1 and signs every reading. Half an hour plays in a second. Register `cp.meter_key` with the CSMS first. `fault="dropped"` leaves a signed reading out, and `started_at` places the session in time.

The CSMS sees a real station: its sessions are billed. On a production system, use a test card of your own.

## Sign and check meter values

```python
meter = et.Meter(seed=7)
records = meter.charge("30", start="2026-12-01T10:00:00+01:00", minutes=12)

et.assert_verifies(records[-1], meter.public_key)
et.assert_bills(records, meter.public_key, kwh="30")
```

`assert_tampered` and `assert_not_billable` check the opposite.

## Check prices

```python
tariff = et.Tariff(energy="0.59", session_fee="0.50")
tariff.total(kwh=30, power_kw=150)   # Decimal('18.20')
tariff.lines()                       # ['0.59 EUR / kWh', '0.50 EUR / session']
et.assert_price(charged, tariff, kwh=30, power_kw=150)
```

Give amounts as strings: a float is refused.

## Receive events

In pytest, the `inbox` fixture is a receiver on loopback. Point a subscriber at `inbox.url` with `inbox.secret`. `inbox.expect("de.emob.cdr.issued")` returns the event with its signature and schema checked, or fails and says what arrived.

## Conformance checks

Use these when your own system takes the place of an emob service. [The contracts](@/docs/interfaces.md#replace-a-service)

```console
emobtest conformance receiver https://erp.example/emob --secret-env EMOB_WEBHOOK_SECRET
emobtest conformance tariff https://prices.example --tariff-id ad-hoc
emobtest conformance authorize https://emsp.example --token-env EMOB_SERVICE_TOKEN --known 04A1B2 --blocked 04FFEE
```

- `receiver`: takes a signed delivery, takes it again without booking twice, and refuses a wrong, old or missing signature.
- `tariff`: the price document is valid, and its version link returns the same one.
- `authorize`: knows, blocks and rejects the right cards, within the two seconds `csmsd` waits.

## Roaming partners

`emobtest ocpi cpo` plays a charge point operator, `emobtest ocpi emsp` a mobility provider, on OCPI 2.3.0 and 2.2.1. Each failed step names the OCPI clause.

```console
emobtest ocpi cpo http://127.0.0.1:9583/ocpi/versions --token-a "$TOKEN_A" --allowed 04A1B2 --blocked 04FFEE
emobtest ocpi emsp https://ocpi.cpo.example/versions --token-a "$THEIR_TOKEN_A" \
  --listen 0.0.0.0:9790 --public-url https://emsp.test.example --card 04A1B2 --wait 900
```

`--start EVSE` starts a charge by command, and `--probe` only looks and registers nothing. [Onboard a CPO](@/docs/roaming.md#onboarding-a-cpo-partner) · [Onboard an eMSP](@/docs/roaming.md#onboarding-an-emsp-partner)

## Other commands

```console
emobtest verify 'OCMF|…' 3059…          does this key sign this record?
emobtest price --energy 0.59 --kwh 30   what does a session cost?
emobtest feed table.json                does the Mobilithek take it?
emobtest inbox --port 9199              show events as they arrive
```

**Related:** [Interfaces](@/docs/interfaces.md) · [OCPP](@/docs/ocpp.md) · [Eichrecht](@/docs/eichrecht.md)
