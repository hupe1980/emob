# emobtest

Test and conformance toolkit for EV charging platforms in Python: simulated OCPP stations and cars, a meter that signs OCMF, Eichrecht and tariff checks, an inbox for signed CloudEvents, and OCPI partner rehearsals.

It speaks public contracts only (OCPP, OCPI, OCMF, DATEX II, CloudEvents with Standard Webhooks), so it tests any platform. It is built on the Rust crates of [emob](https://github.com/hupe1980/emob), so a test checks with the code that bills.

```console
pip install emobtest
```

Python 3.11 or newer, no runtime dependencies.

## Sixty seconds

```python
import emobtest as et

meter = et.Meter(seed=7)  # signs OCMF, the same every time
records = meter.charge("30", start="2026-12-01T10:00:00+01:00", minutes=12)

et.assert_verifies(records[-1], meter.public_key)  # this key signed these bytes
et.assert_bills(records, meter.public_key, kwh="30")  # and MessEG §33 lets it bill

tariff = et.Tariff(energy="0.59", session_fee="0.50")  # gross, as a driver sees it
tariff.total(kwh=30, power_kw=150)  # Decimal('18.20')
tariff.preisstand  # '59CA', the code on page, display and receipt
```

A changed digit fails:

```python
tampered = records[-1].replace('"RV":', '"RV":1', 1)
et.assert_tampered(tampered, meter.public_key)
et.assert_not_billable([*records[:-1], tampered], meter.public_key).reasons
```

Money and energy are strings or decimals: `Tariff(energy=0.59)` is a `ValueError`. An `AssertionError` means the system under test is wrong, a `ValueError` that the test is.

## Drive a CSMS

```python
with et.Station("wss://csms.example/ocpp", "CP-1", password="…", ocpp="2.0.1") as cp:
    cp.expect_display("Preisstand")
    session = cp.charge(card="04A1B2C3D4E5F6", car=et.Car.compact(soc=20), minutes=30)
    session.assert_accepted().assert_bills()  # billed what the meter signed
    cp.charge(card="04A1B2C3D4E5F6", fault="tampered")  # the CSMS must not bill this
```

OCPP 1.6, 2.0.1 and 2.1 over `ws://` or `wss://`. Register `cp.meter_key` with the CSMS first. Thirty minutes play in a second. Faults are `tampered` and `dropped`; `cp.reservations` lists what the CSMS holds the station for.

**The sessions are real to the CSMS.** On production, use your own test card.

`et.Emsp()` answers a CSMS's authorisation requests and misbehaves on cue: `.on(uid).accepts()`, `.blocks()`, `.expired()`, `.stalls(3)`, `.fails(503)`.

## Receive events

```python
def test_a_session_reaches_the_erp(inbox, platform):
    platform.subscribe(url=inbox.url, secret=inbox.secret)  # your platform's API
    platform.run_a_session()
    cdr = inbox.expect("de.emob.cdr.issued", within=10)  # signed, schema-checked
    et.assert_bills(cdr.data["signed"], METER_KEY)
```

The inbox checks each delivery's signature and schema. It answers `204`, `200` for a repeated ID and `401` for a delivery it cannot trust.

## Check a replacement service

```console
emobtest conformance receiver https://erp.example/emob --secret-env EMOB_WEBHOOK_SECRET
emobtest conformance tariff https://prices.example --tariff-id ad-hoc
emobtest conformance authorize https://emsp.example --token-env EMOB_SERVICE_TOKEN --known 04A1B2 --blocked 04FFEE
emobtest conformance mcp emob mcp
```

| Suite | For |
|---|---|
| `receiver` | an ERP, billing system or other subscriber; `--event-type de.emob.invoice.issued` for invoices |
| `tariff` | a service that publishes seller tariffs |
| `authorize` | an eMSP backend in place of `empd`, within the two seconds `csmsd` waits |
| `mcp` | a local meter verifier over stdio, in place of `emob mcp` |

```text
receiver · https://erp.example/emob
  ✓ a signed delivery is taken — 204 in 41 ms
  ✗ a delivery signed with another secret is refused — 204 in 9 ms — anyone could post a record that bills
  …
✗ 4/5 held — does not conform
```

In pytest: `et.conformance.receiver(url, secret).assert_passed()`. The contracts are in the [OpenAPI document](https://github.com/hupe1980/emob/blob/main/schemas/openapi.json).

## Rehearse an OCPI partnership

Either side of OCPI 2.2.1 or 2.3.0; each failed step names the clause.

```console
emobtest ocpi cpo http://127.0.0.1:9583/ocpi/versions --token-a "$TOKEN_A" --allowed 04A1B2 --blocked 04FFEE
emobtest ocpi emsp https://ocpi.cpo.example/versions --token-a "$THEIR_TOKEN_A" --probe
emobtest ocpi emsp https://ocpi.cpo.example/versions --token-a "$THEIR_TOKEN_A" \
  --listen 0.0.0.0:9790 --public-url https://emsp.test.example \
  --card 04A1B2C3D4E5F6 --blocked-card 04DEADBEEF0001 --wait 900
```

- `cpo` plays a CPO against emob: it registers, reads tokens, asks two authorisations and reports a session.
- `emsp` plays an eMSP against any CPO: it registers, checks locations and tariffs, pushes its cards and takes sessions and CDRs while `--wait` runs. `--start EVSE` starts a charge by command. It unregisters at the end unless you pass `--keep`.
- `--public-url` must be HTTPS off loopback: put a TLS proxy or tunnel in front of `--listen`. `--probe` only reads versions and modules.

## Recover an event

```console
emobtest recover https://billing.example.org --subscriber erp \
  --event-type de.emob.invoice.issued --id R-2026-0001 \
  --secret-env EMOB_ERP_WEBHOOK_SECRET > invoice-event.json
```

Fetches an event again from its issuer, `csmsd` for `de.emob.cdr.issued` or `billd` for `de.emob.invoice.issued`, and checks signature, IDs, source and schema before it writes the original bytes. In Python: `et.recover_event(url, subscriber, event_type, event_id, secret=secret)`.

## Other commands

```console
emobtest verify 'OCMF|{…}|{…}' 3059…       # does this key sign this record?
emobtest price --energy 0.59 --kwh 30 --power 150
emobtest feed table.json                   # does the Mobilithek take this DATEX II file?
emobtest inbox --port 9199                 # show events live, checked
```

## pytest

The plugin loads itself. Fixtures: `meter`, `inbox`, `emsp`, `tariff`, `emob_seed` and `station`, a factory for `--emob-ocpp URL` (with `--emob-ca PEM`) that is skipped without it. `--emob-seed N` sets the seed.

More: [emobtest on the emob site](https://hupe1980.github.io/emob/docs/emobtest/). In the emob repository, `just e2e` runs the whole suite against a private estate.

## License

MIT OR Apache-2.0
