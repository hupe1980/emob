+++
title = "Bidirectional charging and MiSpeL"
weight = 11
description = "Let electric cars feed energy back (V2G): signed export records, a price for the driver, a plan over OCPP 2.1, and levy netting per month under MiSpeL."

[extra]
nav = "Feeding back"
+++

A car that can may feed energy back at a charge point. emob asks it to on a
plan, keeps a signed record of what came back, pays the driver, and nets the
site's month under **MiSpeL**, the Bundesnetzagentur's ruling 618-25-02 on levy
relief for storage and bidirectional charge points.

## Set up a site

```toml
[[feed_back]]
id = "hof"
name = "Betriebshof Nord"
stations = ["CP-3"]                       # each speaks OCPP 2.1
plan_token_env = "EMOB_FEED_BACK_HOF"     # optional: the site's own energy management

[feed_back.metering_concept]              # without it nobody is paid
reference = "MK-2026-0815"
approved_on = "2026-11-02"
formelsatz = "A2"                         # or "A11"
assigned_from = "2026-12-01"
operator_consent = true                   # needed until 30.09.2027

[[tariffs]]
# …
feed_back = "0.18"                        # per kWh, paid to the driver

[billing]
feed_back_vat = "not_subject"             # no default: ask your tax adviser
```

Stations on OCPP 1.6 or 2.0.1 are refused here: neither version can ask a car
to feed back.

## Two records per session

The draw is measured, signed and billed as in every other session. What the car
fed back becomes a **second record** with its own signed export register
(OBIS `C*`) `[OCMF Tab. 25]`. The two are never subtracted from each other. A
discharge without a valid signature is recorded as a finding and is worth
nothing `[MessEG §33]`.

## Who is paid

The driver sees the price for feeding back before the start, on the price page
and on the station's display, and the energy with what it earned on the receipt
and in the portal. A discharge is paid when all of this holds; otherwise it is
recorded and shown with the reason.

| Condition | Otherwise |
|---|---|
| the point is at a `[[feed_back]]` site | "not declared" |
| the site has an approved metering concept, on or before that day | "no metering concept" |
| the tariff shown before the start has a `feed_back` price | "no price" |
| the driver has a contract with this operator | "no agreement" |

The credit is a line of its own on the monthly bill, negative and without VAT;
the draw's line stays as it is. `feed_back_vat` has no default because whether a
private person acts as an entrepreneur is a tax question. A business that feeds
back needs a credit note under `[UStG §14(2)]`, which emob does not issue: the
record is set aside with that reason.

Roaming partners receive the draw alone. In OCPI the `ENERGY_EXPORT` dimension
exists for a session, not for a CDR.

## When cars feed back

A plan is a list of windows, each with a power per car, and a lowest state of
charge. The desk sets it, or the site's own energy management does:

```console
curl -X PUT https://csms.example.com/v1/csmsd/feed-back-plans/hof \
  -H "Authorization: Bearer $EMOB_FEED_BACK_HOF" -H "Content-Type: application/json" \
  -d '{"min_soc": 40, "windows": [
        {"from": "2026-12-01T17:00:00+01:00", "until": "2026-12-01T20:00:00+01:00", "kw": "8"}]}'
```

emob does not optimise: it carries the plan out, inside these limits.

- **The driver's needs.** A car is asked only while it can still charge what its
  driver wants before departure.
- **The state of charge.** Below the lowest state of charge, or while the car
  does not report one, nothing is taken.
- **[§ 14a](@/docs/smart-charging.md).** The grid operator's limit is a station
  limit and stays above the order.
- **Ten minutes.** Each order ends by itself and is renewed. When `csmsd` stops,
  so does the discharge.

## Netting a month

Energy fed back out of a store relieves the same amount of the site's grid draw
of levies `[MiSpeL Tenor 1]`; a bidirectional point is such a store
`[MiSpeL A1 3.2.5]`. For each closed month the desk needs one file, the grid
operator's quarter hours at the connection:

```text
quarter_hour;draw_kwh;feed_in_kwh
2026-12-01T00:00:00+01:00;3.25;0
```

The other values are the signed quarter hours of emob's own sessions. The desk
shows every numbered figure of Anlage 1, settles the month, and offers a CSV
file for the grid operator. If values change later, settling again adds a
revision and the earlier one stays. Heute reminds of months that wait.

| Formelsatz | Meters |
|---|---|
| **A2** | the grid meter Z1 and a meter Z2 behind the points, formulas (1)–(21); a charge point's efficiency is presumed to be 85 % `[MiSpeL A1 (14)]` |
| **A11** | Z1 alone, where nothing else generates behind the connection |

| Date or condition | Rule |
|---|---|
| **21.10.2026** | the ruling takes effect `[MiSpeL Tenor 8]` |
| until **30.09.2027** | only with the grid and metering operators' consent `[MiSpeL Tenor 9]` |
| a switch of an installation already assigned | only on the first of a month |
| a first assignment mid-month | allowed; the rest is a **Rumpfmonat** `[MiSpeL A1 11]` |

A month is refused, with the reason and what to do, when:

- the grid file has a gap, a repeated quarter hour or an unreadable line;
- a car fed back at a point the metering concept does not cover;
- under A2, a session has no signed record, still runs, or lacks a signed value
  on a quarter hour. Set the station to send signed values on every quarter hour
  (`Sample.Clock`).

The *Pauschaloption* of Anlage 2 is not offered: it applies only after a
state-aid approval by the European Commission `[MiSpeL Tenor 9]`. The market
premium of a supported plant and stationary batteries are not computed.

The computation is a library function, `emob_session::mispel::month`, tested
against the worked examples of Anlage 1 to the digit.

**Related:** [Sessions and settlement](@/docs/settlement.md) ·
[The obligation calendar](@/docs/compliance.md) ·
[§ 14a and the grid](@/docs/smart-charging.md) · [Glossary](@/docs/glossary.md)
