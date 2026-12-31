# sited

The § 14a EnWG site controller for EV charging sites. It takes the grid operator's power limit from the control box over EEBUS, shares it among the site's charge points and has `csmsd` send each station its limit. It runs at the site, one per site.

## How a limit reaches a station

1. The control box writes a limit. `sited` acknowledges it, or refuses one it cannot read, and journals both. Only the control box whose SKI the estate names is admitted.
2. The limit is shared among the points in the order the estate gives. A limit below the site's Mindestleistung is acknowledged, and the site is held at the Mindestleistung `[BK6-22-300 Anlage 1 Ziff. 4.5]`.
3. Power is taken from stations first. It is given to others once the first have confirmed.
4. `csmsd` sends the limit to each station (OCPP 1.6, 2.0.1 or 2.1) and returns its answer. A station that refuses, does not answer or is offline is counted at the most it can draw, and the others get less.

## What happens on a failure

| What fails | What the site does |
|---|---|
| the control box is silent for 120 s | falls to the failsafe power `[LPC-911, LPC-912]` for the configured hours, then runs on its own `[LPC-922]` |
| `sited` restarts | a limit in force goes on until the control box speaks, the limit ends, or the failsafe hours are over |
| `sited`, `csmsd` or the link between them dies | each station falls to its standing limit within five minutes |
| a station loses its limits | `csmsd` puts the standing limit back at the next connection or boot |

Each station holds a standing profile that never ends and a leased one that ends after 300 seconds unless `sited` renews it. The standing limits together are the failsafe power.

**Limits.** With `csmsd` elsewhere and the WAN down, a new limit does not reach the stations: they fall to their standing limits. Heat pumps, storage and other devices behind the same connection are not steered.

## Set up a site

1. Add a `[[sites]]` entry to the estate ([example](../../deploy/estate.example.toml)).
2. Create the certificate and enter the SKI it prints at the control box:

   ```console
   $ sited identity
   site         betriebshof
   certificate  /etc/emob/sited.pem (new)
   key          /etc/emob/sited.key
   SKI          E0F9 F81B DABE 1173 ADBF 139F DE16 0F8B FFE4 3CEA
   ```

3. Start `sited`. The desk shows the site under **Netzsteuerung**.

An unknown station, a station at two sites, a public fast charger or a failsafe below the Mindestleistung stops the start by name. `cargo xtask check` finds the same before.

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[[sites]]`, `[[stations]]`, `[services] csmsd` |
| `SITED_SITE` | the only site | which site this process steers |
| the variable `token_env` names | **required** | the site's own token: `sited` presents it to `csmsd`, the desk to `sited`. The estate's service token and staff sign-ins never reach a site |
| `SITED_SIGNING_KEY` | **required** | 32 random bytes, base64; signs the journal head |
| `EMOB_JOURNAL_DIR` | `./var` | the journal is `<dir>/sited` |
| `SITED_HTTP_BIND` | `127.0.0.1:9586` | HTTP |
| `SITED_OPS_BIND` | the HTTP port + 100 | probes and metrics |

## Endpoints

| Path | Answers |
|---|---|
| `GET /v1/sited` | the state, the limit, each point and the latest history |
| `GET /v1/sited/evidence?from=&to=` | every record of the period (RFC 3339, at most 366 days) as CSV |
| `GET /v1/sited/head` | the journal's signed head |

All three take the site's token. The journal records what was allowed and what each station answered, not measured power, and names no person. It is never pruned: the evidence has to be kept for at least two years `[BK6-22-300 Anlage 1 Ziff. 7.3]`.

## Try it

`just dev` runs the example site with a simulated control box ([`examples/control_box`](examples/control_box), loopback only):

```console
echo 4.2 > target/control-box      # limit the site to 4.2 kW
echo free > target/control-box     # release it
echo silent > target/control-box   # cut the line
```

More: [Smart charging](https://hupe1980.github.io/emob/docs/smart-charging/).

## License

MIT OR Apache-2.0
