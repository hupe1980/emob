# deskd

The operator desk for charge point operators and e-mobility providers: a web page, in German and English, that opens on **Heute** (*Today*) with what needs a person now, and leads through stations, sessions, drivers, billing, grid limits and roaming.

<picture><source media="(prefers-color-scheme: dark)" srcset="../../site/static/img/heute-dark.webp"><img src="../../site/static/img/heute-light.webp" alt="Heute: the charging success rate, a refused session with the paragraph that refused it, and an invoice awaiting acceptance" width="1280"></picture>

`deskd` decides nothing. It reads the services that made each decision and sends them what a person confirms, under that person's own token. The page is a React app in [`web/desk`](../../web/desk), compiled into `deskd`.

## Workspaces

| Group | Workspaces |
|---|---|
| Operations | Today, stations, grid control (§ 14a), feeding back, search |
| Customers | driver contracts, portal access (write), customer erasure (privacy) |
| Billing | month close, credits, partner invoices, handovers (all three finance), THG quota |
| Network | roaming partners, charging success rate |

A role in brackets is needed to see the workspace; `deskd` and the service behind it refuse everybody else. [The operator desk](https://hupe1980.github.io/emob/docs/desk/) describes each task step by step.

- **A service that does not answer** is named in its section and the rest is shown. "Nothing to do" appears only when every service answered.
- **Card numbers, customer IDs and agreements** are never in an address.

## The witness

Every 30 seconds `deskd` notes where the signed journals of `csmsd`, `billd`, `roamd`, `empd`, `agentd` and each [`sited`](../sited/README.md) end. A journal that went back, forked or came under another key is an alarm on Heute. **The alarm stays until you move the `witness/` directory aside.** Keep it on another volume than the journals. Keys named in `[witness] keys` are checked; any other is remembered at first sight.

`poid` is not witnessed here: use `cargo xtask witness <poid-url>`.

## Tools for an AI assistant

`POST /mcp` is an MCP server (Streamable HTTP) under the operator's own sign-in `[RFC 9728]`. Its tools `find_sessions`, `session`, `faults` and `disputes` only read, at most 50 rows, without card references or receipt links. [Connect a client](https://hupe1980.github.io/emob/docs/interfaces/).

## Configuration

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[desk]`, `[services]`, `[staff]`, `[witness]`, `[[sites]]` |
| the variable in `[staff.sign_in] client_secret_env` | **required** | the desk's secret at your [identity provider](https://hupe1980.github.io/emob/docs/sign-in/) |
| `EMOB_SERVICE_TOKEN` | **required** | the name `[services]` gives it: reads the journals' heads |
| `DESKD_HTTP_BIND` | `127.0.0.1:9587` | HTTP |
| `EMOB_JOURNAL_DIR` | `./var` | the witness in `<dir>/witness` |
| `LOG_FORMAT`, `RUST_LOG` | JSON, `info,deskd=debug` | `LOG_FORMAT=text` for a terminal |

| Estate key | Meaning |
|---|---|
| `[desk] public_url` | the address people sign in at and assistants connect to; loopback by default |
| `[desk] time_zone` | the page's "today" and its clock |
| `[desk] ocpp_url` | printed on the installer sheet of a new station |
| `[desk] poid` | the publisher's address, to show what the national access point acknowledged |

**Use HTTPS**, or HTTP on loopback only. A proxy in front must keep `Host` with its port, `Origin` and the `Sec-Fetch-*` headers; without them a change is refused with `403`.

Tokens stay in memory and the browser holds one cookie, so a restart signs everybody out. The provider can end a session at `/backchannel-logout`.

## Run it

```console
just demo                          # the whole estate; sign in with the demo's account
just desk                          # deskd alone, on http://127.0.0.1:9587/
just desk-dev                      # work on the React app against a running deskd
just desk-build                    # rebuild web/desk/dist, which is committed
```

`just up` runs the whole estate, `deskd` on `localhost:8088`.

## License

MIT OR Apache-2.0
