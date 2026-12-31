+++
title = "Operate emob: keys, backups and monitoring"
weight = 4
description = "Run emob in production: TLS, encrypted journals and their keys, backup and recovery, a standby CSMS, Prometheus metrics, traces, logs and security.txt."

[extra]
nav = "Operate"
+++

emob needs no database. Each service keeps a signed, append-only journal on disk and rebuilds its state from it at every start. To run it safely you keep the journals and their keys, watch the probes, and let a second party remember where each journal ends.

## Before you go live

1. Name your [identity provider](@/docs/sign-in.md), your TLS certificates and your public `https` addresses in the estate, and run `cargo xtask check --secrets estate.toml`.
2. Put a TLS proxy in front of `csmsd`'s HTTP port, `billd`, `roamd`, `deskd` and `portald`. Keep `Host`, `Origin` and the `Sec-Fetch-*` headers.
3. Never publish an operations port. It is the public port plus 100 on loopback, `:8180` in a container.
4. Back up the journals and, separately, the keys. Rehearse a [restore](#rehearse-a-recovery).
5. Collect the [metrics](#probes-metrics-traces-and-logs) and alarm on `/readyz`.

Every service binds to loopback until you configure otherwise, and `csmsd` refuses an open address without TLS.

## Journals and keys

A journal is the directory `<EMOB_JOURNAL_DIR>/<service>/`. It is a [factlog](https://hupe1980.github.io/factlog/): JSON lines, each chained to the one before and signed with the service's key.

- **Back up the whole directory**: `journal.jsonl`, `spool/` with the sealed personal data, and `head.note` with the signed end.
- **Back up the data keys elsewhere.** `csmsd`, `empd`, `billd` and `roamd` encrypt their records (AES-256-GCM). Without `<SERVICE>_DATA_KEY` a journal cannot be read again.
- **Do not back up `empd`'s customer keys with its journal.** They are in `EMPD_CUSTODY_DIR` (`custody/empd`, in Compose a volume of its own). Erasing a customer destroys a key there; restoring an old copy would bring the customer's access back. After a restore, mount the current directory.
- **A full disk stops the service.** A decision that cannot be written is not taken.

A service refuses to start from a journal that was changed, cut short or signed with another key, and names the position. Move `head.note` aside only when you meant to reset it.

Personal data has a retention date and is erased at the first start after it. Invoices and the charge records behind them stay until the end of the eighth year `[AO §147(3)]` `[UStG §14b(1)]`.

Anyone can check a journal without emob:

```console
cargo install factlog
factlog verify var/csmsd --head "$(curl -s -H "Authorization: Bearer $EMOB_SERVICE_TOKEN" \
  http://127.0.0.1:9001/v1/csmsd/head | sed -n 2p)"
```

### Who did it

Each record names its actor, taken from the credential and never from the request `[NIS2 Art. 21(2)]`: `station:<identity>`, `partner:<party>`, `operator:<id>`, `agent:<name>`, `service:<name>`, `subscriber:<name>`, `timer` or `estate`. `emob subject <issuer> <sub>` prints the id of a person.

### The witness

Whoever can cut a journal can replace its signed end too. A witness remembers that end elsewhere and alarms when it goes back, forks or comes under another key. The desk witnesses `csmsd`, `empd`, `billd`, `roamd`, `agentd` and each `sited` every 30 seconds and shows an alarm on Today until you move its file aside.

Run a second one on another machine, for `poid` as well:

```console
EMOB_SERVICE_TOKEN=… cargo xtask witness https://csmsd.internal https://poid.internal
```

Exit `0`: all witnessed. `1`: an alarm. `2`: a service could not be read. Keys in `[witness] keys` are checked; any other is remembered at first sight. A journal rewritten and then extended past the last witnessed position is not detected.

## A standby for the CSMS

`csmsd` can keep its journal on an object store, where a second instance takes over when the first dies. Nothing a station was told is lost.

```toml
[journal]
store = "s3://emob-journals/musterstadt"   # credentials from AWS_*; or file:///mnt/shared
lease_seconds = 15                          # how long the writer may stay silent
```

Run both instances with the same `CSMSD_DATA_KEY` and `CSMSD_SIGNING_KEY` behind one address. The standby opens no port until it takes over. An instance that lost its place exits with `75`; let the orchestrator restart it. The other services recover by restart.

## Probes, metrics, traces and logs

| On the operations port | Answers |
|---|---|
| `/livez` | `200` while the process runs |
| `/readyz` | `200` when every dependency is up, else `503` naming the missing ones |
| `/metrics` | OpenMetrics: `emob_http_server_requests_total`, `emob_http_server_request_duration_seconds`, `emob_journal_append_duration_seconds`, `emob_outbox_owed` |

A growing `emob_outbox_owed` means a receiver is not taking events.

Logs are JSON lines; `LOG_FORMAT=text` is for a terminal and `RUST_LOG` filters. Each request carries its `x-request-id`, yours or a new one. Set `OTEL_EXPORTER_OTLP_ENDPOINT` to export traces. No token, key, password or card UID is logged or becomes a metric label.

## security.txt

A `security.txt` tells researchers whom to contact `[RFC 9116]`. You write and sign it; emob drafts, checks and serves it.

```console
emob security-txt estate.toml > draft.txt
gpg --clearsign --output security.txt draft.txt
```

Fill `[security]` and name the signed file in its `file`. `csmsd`, `billd` and `portald` serve it at `/.well-known/security.txt`, and `/readyz` warns 30 days before it expires. A renewed file needs no restart.

## Security headers

The services set their own: a CSP with a nonce, `nosniff`, `Referrer-Policy`, `Permissions-Policy`, `no-store` for signed-in answers, and HSTS on an `https` address. Add only `includeSubDomains` or `preload` at the proxy. A changing request from another site gets `403`.

## Rehearse a recovery

The drill restores a synthetic estate in an isolated container. It checks the five journals of `csmsd`, `empd`, `billd`, `roamd` and `poid` against a separate witness, then a billed and a refused session, the invoice, card decisions, a roaming record and the handed-over months. A receiver that gets an event twice must book it once. You need Python 3 and a local Docker engine.

```bash
docker build -f deploy/Dockerfile --build-arg DAEMON=xtask -t emob-recovery:pilot .
drill_dir=$(mktemp -d)
drill_dir=$(cd "$drill_dir" && pwd -P)
docker run --rm --read-only --network=none --user "$(id -u):$(id -g)" \
  --mount "type=bind,src=$drill_dir,dst=/fixture" \
  emob-recovery:pilot recovery-fixture /fixture/capture
python3 deploy/recovery-drill.py --image emob-recovery:pilot \
  --copy "$drill_dir/capture/copy" --evidence "$drill_dir/capture/evidence" \
  --keys "$drill_dir/capture/keys" --report "$drill_dir/run.json"
```

Exit `0`: every check passed. `1`: a contradiction or unsafe input. `2`: evidence or isolation is missing. The report holds the measured time.

The drill proves the procedure, not your installation. Keep the copy, the witness and the keys in different places, and measure a restore with your own backup on your own hardware. Receipt and invoice link keys, partner state and TLS files are not in the drill; back them up too.

**Related:** [Run the estate](@/docs/run-the-estate.md) · [Station security](@/docs/ocpp.md#security-profiles) · [Architecture](@/docs/architecture.md) · [Threat model](https://github.com/hupe1980/emob/blob/main/THREAT_MODEL.md)
