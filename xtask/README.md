# xtask

The workspace's own tasks: tools for an estate, and the guards CI runs. Each is `cargo xtask <task>`; `cargo xtask` lists them. The `ghcr.io/hupe1980/emob-tools` image carries them for a machine without Rust.

| Task | What it does |
|---|---|
| [`demo`](#demo) | runs the seeded estate in one process |
| [`check`](#check) | checks an estate file as the daemons would |
| [`witness`](#witness) | watches the journals' signed heads from outside |
| [`subscribers test`](#subscribers-test) | sends a signed sample of each event to a subscriber |
| [`check-feed`](#check-feed) | holds a DATEX II file to the Mobilithek profile |
| [`qr`](#qr) | the QR code of a charge point's price page |
| [`account-system`](#account-system) | a receiver for closed months and partner invoices |
| [`idp`](#idp) | a local identity provider |
| `recovery-fixture`, `recovery-drill` | the recovery drill, started by [`deploy/recovery-drill.py`](../deploy/recovery-drill.py) in an isolated container |
| `check-all` | every workspace guard: `just guards` |

## demo

```console
$ just demo            # = just dev-ca (once) + cargo xtask demo
```

Seven daemons (`empd`, `billd`, `roamd`, `csmsd`, `agentd`, `deskd`, `portald`) in one process on loopback, three stations on OCPP 1.6, 2.0.1 and 2.1 over `wss://`, two OCPI partners and the account system's receiver. It prints links to the desk, a receipt, a partner's inbox and the invoice. Sign in at the desk as Ada (every role) or Ben (reads only), and at the portal as Mika.

It shows a billed, a refused and a blocked charge, a card two partners hold, an agent that resets a station, a month end with its invoice and two closed customer months. [Operator walkthroughs](https://hupe1980.github.io/emob/docs/run-the-estate/)

| Flag | What it does |
|---|---|
| `--seed` | the meters and energies; the same seed gives the same records (2026) |
| `--clock`, `--speed` | where the simulated clock starts and how fast it runs (60×) |
| `--listen` | another loopback address |
| `--links FILE` | writes the printed links for `just screenshots` and `just a11y` |
| `--check` | plays the story at full speed and exits `1` naming every outcome that differs |

Every token, key and password is made for the run and gone with it.

Without `cargo`, `just demo` runs the image. The demo binds loopback, so it needs host networking (Docker Desktop: Settings → Resources → Network):

```console
docker run --rm -it --network host --user "$(id -u):$(id -g)" \
  -v "$PWD/target/dev-tls:/tls:ro" ghcr.io/hupe1980/emob-tools demo --tls /tls
```

## check

```console
$ cargo xtask check deploy/estate.example.toml
✓ deploy/estate.example.toml: 3 stations, 2 tariffs, 1 partner, 5 agents — every daemon would start
```

Checks every section against the whole estate, then runs each daemon's own checks. A mistake is reported with its line and what would be valid. `--secrets` also requires every `*_env` variable to be set and no value to serve two purposes. `--schema` prints the estate's JSON Schema. Exit `0` passes, `1` refused, `2` unreadable.

## witness

```console
$ EMOB_SERVICE_TOKEN=… cargo xtask witness http://127.0.0.1:9001 http://127.0.0.1:9584
✓ csmsd      57  first sight — key emob/csmsd+1a2b3c4d pinned
✓ billd      12  (was 9)
```

Each daemon signs where its journal ends and refuses to start from a shorter one. Whoever can cut a journal can replace that head too, so keep a copy elsewhere: run this from cron on another machine. It reads each daemon's `/v1/<name>/head`, pins the key at first sight and records every observation in a chained file (`--file PATH`, default `./witness`).

A head that went backwards, forked or came under another key is an alarm. It stays until you move the file aside. Exit `0` every head witnessed, `1` an alarm, now or earlier, `2` a daemon could not be read, `64` usage.

## subscribers test

```console
$ cargo xtask subscribers test warehouse
✓ → https://dwh.example.com/emob/events de.emob.cdr.issued … 204 No Content (83 ms)
```

Sends one signed sample of every type the `[[subscribers]]` entry takes, marked `emobtest: true` with an id starting `test-`. Nothing is journalled. Exit `1` when an answer is not `2xx`.

## check-feed

```console
$ cargo xtask check-feed table.json
table.json: 1 publication(s), JSON in its envelope
  ✓ publication 1: the Mobilithek profile takes it
✓ table.json: the Mobilithek profile takes every publication
```

Takes any DATEX II AFIR file, XML or JSON, from emob or another operator. It lists every deviation the reader tolerated and names the rule a publication breaks. Exit `1` when the profile refuses one.

## qr

```console
$ cargo xtask qr deploy/estate.example.toml 'DE*ABC*E00001' > sticker.svg
```

The QR code of `<receipts.public_url>/p/<evse>` as SVG, with the address beneath it, for a sign at the point.

## account-system

```console
$ EMOB_KONTO_SIGNING_SECRET=whsec_… EMOB_KONTO_PRODUCER_TOKEN=… cargo xtask account-system
account system on http://127.0.0.1:9591/v1 · what arrived: GET /taken
```

A stand-in for the system `[account_system].url` names. It checks the signature and the contracts, refuses what konto refuses, keeps what it took in memory and issues no bill.

`just accounts` runs the same hand-over against konto itself (needs Docker) and compares each payer's bill with the month emob closed.

## idp

```console
$ cargo run -q -p xtask --features local-idp -- idp --listen 127.0.0.1:9592 --desk http://127.0.0.1:9587
```

The identity provider the demo, `just dev` and the tests sign in at. It prints the two estate sections and the client secrets. For tests only: anyone who opens it can sign in as anyone. It binds loopback only and is built only with the feature `local-idp`.

| Flag | What it does |
|---|---|
| `--person <sub>:<Name>:<roles>` | somebody who can sign in, with `read`, `write`, `finance`, `privacy` or no role (a customer). Without it: Mika, Ada (every role) and Ben (`read`) |
| `--agent <client id>` | an agent that may ask for a token |
| `--portal <origin>`, `--desk <origin>` | told when a session ends |
| `--tokens` | prints an access token per member of staff and agent, good for a day |

## License

MIT OR Apache-2.0. Part of [emob](../README.md).
