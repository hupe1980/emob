+++
title = "§ 14a EnWG: steer charge points with EEBUS and OCPP"
weight = 10
description = "Carry out a grid operator's § 14a EnWG limit at an EV charging site: the control box over EEBUS, limits to each station over OCPP, and evidence as CSV."

[extra]
nav = "§ 14a"
+++

emob carries out a grid operator's power limit at your charging site. Its site controller, `sited`, takes the limit from the control box over EEBUS, shares it among the charge points, has `csmsd` send each station its limit over OCPP, and keeps the evidence.

```mermaid
flowchart LR
    B["control box"] -->|"EEBUS LPC"| S["sited<br/>at the site"]
    S -->|"limit per station"| C["csmsd"]
    C -->|"OCPP charging profile"| P["stations"]
    P -->|"confirmed or refused"| C --> S
    S --> E["evidence<br/>signed journal, CSV"]
```

## Does § 14a apply to your charge points?

A charge point is a controllable device under § 14a when it is **not publicly accessible**, draws more than 4.2 kW and is on the low-voltage grid `[EnWG §14a]` `[BK6-22-300 Ziff. 2.4.1]`. Depots, workplaces and fleet yards are covered. A public fast charger is not, and emob refuses to put one in a steered site.

In return for the reduced grid fee, the site accepts limits but keeps a minimum power: 4.2 kW for one device `[BK6-22-300 Ziff. 4.5]`. `sited` acknowledges a lower limit and holds the site at the minimum.

## Set up a site

1. Add the site to the estate. Stations are served in the order you list them.

   ```toml
   [[sites]]
   id = "betriebshof"
   name = "Betriebshof"
   connection_kw = "22"
   stations = [{ identity = "DEPOT-1" }, { identity = "DEPOT-2", switches_to_one_phase = true }]
   url = "http://127.0.0.1:9586"
   token_env = "SITED_BETRIEBSHOF_TOKEN"

   [sites.eebus]
   listen = "0.0.0.0:4712"
   certificate = "sited.pem"
   key = "sited.key"
   control_box_ski = "…"   # printed on the control box
   ```

2. Run `sited identity`. It creates the certificate and prints the SKI that the installer enters at the control box.
3. Start `sited` on the control box's network, with the site's token and `SITED_SIGNING_KEY`.

Only the named control box is admitted. The site's token opens this site's stations and nothing else, so a stolen box gives no access to another site. The [`sited` README](https://github.com/hupe1980/emob/blob/main/services/sited/README.md) lists every variable.

To try it, run `just dev`: the example site has a simulated control box. `echo 4.2 > target/control-box` limits the site, `free` releases it, `silent` cuts the line.

## What the desk shows

**Grid control** shows each site's limit and why it holds, what each point may draw, whether the station confirmed it, and the history. Today names a site that is limited, whose control box is silent, or where a station does not obey.

| State | Meaning | What to do |
|---|---|---|
| `init` | waiting for the control box; the failsafe power holds | check the pairing |
| `limited` | a limit is in force | nothing |
| `unlimited/controlled` | the grid operator allows full power | nothing |
| `failsafe state` | the control box has been silent for 120 seconds `[LPC-911/912]` | check the box and the network |
| `unlimited/autonomous` | the silence outlasted the failsafe time, 2 to 24 hours `[LPC-022]` | tell the grid operator that it cannot limit the site |

## What happens when something fails

- **A station counts only when it confirms.** One that refuses, does not answer or is offline is counted at the most it can draw, and the others get less.
- **Every station holds two profiles**: a standing limit that never ends, and a leased one that ends after 300 seconds unless `sited` renews it. If `sited`, `csmsd` or the link dies, the station falls back to the standing limit. The standing limits of a site add up to its failsafe power.
- **`sited` reaches the stations through `csmsd`.** With the WAN down, a new limit does not arrive; the standing limits hold.

The limit is sent as `ChargingStationMaxProfile` (`ChargePointMaxProfile` on 1.6), which no transaction profile can exceed `[OCPP 2.1 Part 2 §K, 3.4]`.

## The evidence

You must show that a command was carried out and keep the records for at least two years `[BK6-22-300 Anlage 1 Ziff. 7.2, 7.3]`. `sited` journals each instruction with its answer, each state, and each limit with the station's reply. **Download the evidence** on the desk gives a period of up to 366 days as CSV. It states what was allowed and answered, not the power that was measured.

## A feeder that does not herd

A price signal starts every car in the same second. Under spot prices, 42 % of transformers in one study overload, against 6.9 % under a power tariff ([arXiv 2611.35944](https://arxiv.org/abs/2611.35944)). A feeder in the estate spreads remote starts below a rating:

```toml
[[feeders]]
id = "F1"
rating_kw = "380"        # the transformer's or the cable's
margin_percent = 10      # kept free; at most 50
delay_seconds = 600      # each start waits a random 0–600 s; at most 1800
stations = ["CP-1", "CP-2"]
```

A start gets the power that is free. If that is below 6 A (4.14 kW on three phases), it is refused with `409`: `feeder F1 is full: 2 kW free, 4.14 kW needed`. The delay goes to the station in the start's charging profile, so list only stations that accept one `[OCPP 2.0.1 F01.FR.12]`. Default and maximum delay follow the UK rules `[SI 2021/1467 reg. 11]`; German law prescribes none.

In the [simulation](https://github.com/hupe1980/emob/blob/main/crates/emob-smart/tests/a_feeder_does_not_herd.rs), 100 cars at 11 kW start by price alone and peak at 1,100 kW. On the feeder they stay below its 400 kVA, and every car is charged before it leaves.

## In Rust

[`emob-smart`](https://crates.io/crates/emob-smart) decides who is covered and shares the power. An allocation can only come from a function that takes the grid limit, so no price plan goes above it `[BK6-22-300 Ziff. 4.6]`:

```rust
let allocation = emob_smart::allocate(&site, &market_plan, &grid_limit);
assert!(allocation.total_kw() <= allocation.ceiling_kw());
```

A point gets at least 6 A or nothing: below that, `DIN EN 61851-1` has no signal. [`emob-eebus`](https://crates.io/crates/emob-eebus) reads the EEBUS limit as an exact decimal, and [`emob-ocpp`](https://crates.io/crates/emob-ocpp) turns a share into a charging profile.

**Related:** [Feed-back charging](@/docs/bidirectional.md) · [OCPP](@/docs/ocpp.md) · [Compliance](@/docs/compliance.md) · [The desk](@/docs/desk.md#grid)
