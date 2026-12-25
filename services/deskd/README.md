# deskd

<picture><source media="(prefers-color-scheme: dark)" srcset="../../site/static/img/heute-dark.webp"><img src="../../site/static/img/heute-light.webp" alt="Heute: the charging success rate, a refused session with the paragraph that refused it, and an invoice awaiting acceptance" width="1280"></picture>

The operator desk. **Heute** ("today") is what needs a person today, in order, headed by
the charging success rate. The desk is a React app in [`web/desk`](../../web/desk), compiled
into `deskd`; it talks to `deskd` alone, over `/api`. `deskd` reads the daemons that made
each decision and decides nothing itself. The one thing it keeps is the **witness**: its own
record of where each daemon's journal ended.

## Workspaces

| Group | Workspace | What it does |
|---|---|---|
| Operations | **Today** | the success rate for today and seven days, then what waits: refused sessions with "Why?", silent stations per network, records a partner has not taken, invoices awaiting acceptance, duties of the next 90 days, the journals. Refreshed every 15 s while visible |
| | **Stations** | search and map, a station's page, onboarding with an installer sheet, notes, reservations |
| | **Search** | a session, a printed card number, an emob lookup number or an eMAID |
| Customers | **Driver contracts** | enrol, replace a card, end, withdraw |
| | **Portal access**, **Customer erasure** | invite and revoke (writer); erase (privacy grant) |
| Billing | **Month close**, **Credits**, **Handovers** | close a payer's month, credit a billed line, follow what the account system took (finance grant for the last two) |
| Network | **Roaming partners** | registration, cards held, what partners read, sessions they report; re-open a spent registration |
| | **Charging success** | one month's rate with its causes and method; publish a closed month |

A workspace the signed-in operator has no grant for is not listed, and `deskd` refuses it as
well. `Ctrl`/`⌘ K` opens commands and search, `/` the search, `?` the shortcuts. German is
the default; the browser keeps the language and light or dark, nothing else. An
address opens the same view for a colleague; a card number, a customer ID or an agreement
is never in one.

## What it reads

| From | What |
|---|---|
| `csmsd` | `/today`, stations with their map and page, sessions with their evidence, the reliability month |
| `roamd` | `/today` with card uids several partners hold, the partner list |
| `billd` | `/today`, retail months, credits, handovers |
| `empd` | cards, agreements, portal grants |
| `poid`, optional | receiver acknowledgements of the dynamic data (`[desk] poid`) |
| `emob_core::obligation` | the duties that start within 90 days |
| `csmsd`, `billd`, `roamd`, `empd` `/head` | each journal's signed head |

Each read has a 2 s timeout and a 1 MiB cap. A daemon that does not answer is named in its
section, the rest renders, and "nothing to do" appears only when every daemon answered.
`tests/heute_at_scale.rs` reads an estate of one million settled sessions and 50 000 refusals.

## Investigate a session

In Heute, select a transaction in the refused sessions to open its evidence. Each timeline entry names the source of its time. Missing frames, a retired station or a missing card reference remain visible as gaps. Use the receipt link to inspect the evidence available to the driver. The page prints with the browser’s own print command.

**Search** takes a local transaction reference, a printed card number, an emob lookup number or an eMAID. If two stations reused the same transaction reference, select the station and time in the results. Identifiers travel in a request body, never in an address. To find an EVSE, open **Stations**.

## Block or unblock a provider card

Open **Search**, choose a card from the results, or follow a session’s linked card. Its page shows the provider’s current status and ten most recent changes. With a named writer account, select a reason and **Review**. Check the emob lookup number, reason, effect and expiry, then confirm or return to the card. A review lasts five minutes. Opening another review with the same account replaces it.

Blocking takes effect at the next online authorization. Unblocking restores the ordinary contract and credit checks. Existing charging sessions continue, and a disconnected station can still use its cached decision. If the confirmation response is lost, open **Check the card's history** and match the action reference before making another change. The same confirmation can be retried. Each recorded change identifies its operator, reason, review time and application time.

`deskd` forwards the signed-in operator’s credential to the provider for a preview or confirmation. The separate background credential reads the provider’s card status and history.

Use a current browser over HTTPS or on loopback HTTP. A lookup or action needs `Sec-Fetch-Site: same-origin`, so a reverse proxy must keep `Host` (with its port), `Origin` and the Fetch Metadata headers. A request without them receives HTTP 403. [W3C Fetch Metadata](https://www.w3.org/TR/fetch-metadata/)

## Enrol a driver card

Open **Driver contracts**. With a named writer account, choose a bill-to account, plan and charging point, enter the unissued card’s stock number, and select **Review the agreement**. In the example estate use `STOCK-1004`. The provider supplies the masked card, gross rates, separate monthly fee, exact offer reference and review expiry. **Create the agreement** issues the card and records that operator’s agreement with the displayed terms. A confirmed agreement can be reopened with its reference from the same page using a reader account. Orders another platform placed are listed above the form, under **Orders waiting for a card**. **Enrol card** carries one through the review, and confirming fulfils it.

If confirmation is interrupted, choose **Check the agreement**. Retrying the same confirmation returns the recorded result after a successful issue. Stock numbers and agreement references travel in request bodies. The receipt links to the issued card’s current status. It records fulfilment and agreed terms. Open **Month close** to review the payer’s completed UTC month. A named writer closes a reviewed month; its lines then go to the account system, which issues the bill. Readers can inspect the agreement and session references.

## Handovers and credits

**Handovers** (`/handovers`, finance) lists what `billd` handed to the account system, newest first: the holder, each closed month and each credit, with its state, the account system’s last answer as text, and for a month what was reported paid. Filter by state. A finance writer sends a refused handover again from its row. Heute lists the refused ones and those not taken for over a day.

In **Month close**, open a closed month and choose **Credit a line** with a finance writer. Select a line, enter the gross credit in EUR, choose the reason, review what is left on the line and confirm. The credit reaches the account system as a negative line on its original.

## Withdrawals, customer access and erasure

In **Driver contracts**, open **Handle a withdrawal** with a writer account. Look up the agreement, record when the request arrived, open the agreement’s lines of a closed month and review the effect on the next online charge before confirming. A writer with a finance grant credits each billed line of the withdrawn agreement, reviewed and confirmed one at a time.

In **Portal access**, a named writer invites a customer to an agreement or billing account. The page shows the invitation code once; the customer signs in to the portal and redeems it within 14 days. To take a grant away, enter the customer ID the portal shows the customer, then review and confirm the removal. It takes effect on the next customer request. [Portal setup](../../site/content/docs/run-the-estate.md#customer-portal)

Open **Customer erasure** with a named privacy grant. Enter the customer ID to review the affected portal grants and the evidence retained for billing. Confirmation removes the grants and the open invitations to them; the person can still sign in and sees nothing until they redeem a new invitation. Reopen the ID to retrieve the dated receipt. Charging cards and handed-over bill lines remain with their respective owners.

## Public charging and price evidence

Set `[desk] poid` to the publisher's operator API base URL. Heute shows the last dynamic receiver acknowledgement and complete snapshot independently. A source change and its own acknowledgement measure delivery latency even if a later refresh has already been accepted. The cumulative late count is the number of acknowledged deliveries with a new source change more than 60 seconds old. When a known change awaits acknowledgement, the page shows its original timestamp and flags it once 60 seconds have elapsed. The last receipt stays visible alongside any current problem. To establish subscriber visibility, observe the values at a subscriber and record the time and EVSE.

On a station's asset card, an OCPP 2.1 tariff installation records the station registration, boot, tariff fingerprint, attempt time and outcome. An accepted tariff still requires an on-site check of the displayed or posted energy price and any occupancy charge before charging. The create and edit forms keep public access, price delivery and the renewable-electricity declaration explicit. An undeclared electricity mix is distinct from a declaration that it is less than 100% renewable.

## An agent's unanswered commands

When a station does not answer a command an agent sent through [`csmsd`'s gate](../csmsd/README.md#the-agents-gate), no agent is sent to that station again. Heute lists such stations under **An agent's unanswered commands**, with the tool, the agent and the time. The station's card shows the same hold; a writer releases it with **Release** once the station has been looked at. The hold also ends when the station boots or reports its status.

## Journale: the witness on Heute

A daemon refuses to start from a journal shorter than the head it signed — but
whoever can cut the journal can delete that head too, and a backup restore
brings an old one back. So deskd keeps a copy no daemon's volume holds. The
**Journale** section lists each daemon with its last witnessed position, the
time, and where the key came from: *Schlüssel aus dem Estate* (named in
`[witness] keys`) or *Schlüssel beim ersten Mal gemerkt* (pinned at first
sight).

A head that went backwards, forked (same position, another hash) or came under
another key is a red row naming both positions. It **stays** — the witness file
is a chained history, not a flag the next good head clears — until somebody
moves `witness/` aside, and while it stands the "nothing to do" sentence
is not shown. `poid` signs a head too but is not witnessed here; check it with
`cargo xtask witness <poid-url>`.

## An assistant's tools (MCP)

`POST /mcp` serves MCP over Streamable HTTP to an operator's AI assistant, under that operator's bearer token. `find_sessions`, `session`, `faults` and `disputes` read the same owners the pages do, bounded to 50 rows, without card references or receipt links. Every tool declares `"x-mcp": {"level": "read"}` and is annotated read-only; there is no tool that writes. `deskd` does not start with a tool that has no declared level. Without a valid bearer the endpoint answers 401. A request for a host other than `[desk] public_url` or loopback is refused. When an owner does not answer, the tool says which one, rather than returning an empty list.

## Run it

```sh
export EMOB_ESTATE=deploy/estate.example.toml EMOB_OPERATOR_TOKEN=… EMOB_DESK_READ_TOKEN=…   # distinct secrets, plus the daemons' secrets
just desk            # or: cargo run -p deskd
open http://127.0.0.1:9587/    # any user name, $EMOB_OPERATOR_TOKEN as the password
```

The estate's `[desk]` section names `csmsd`'s shell, the token variable and the
zone the page tells time in; `billd`, `roamd` and `empd` are read at their
`[services]` addresses. The optional `[witness] keys` names a daemon's verifier
key (what its head route sends in `Emob-Verifier-Key`); a daemon not named is
pinned the first time it is seen.

| Variable | Default | Purpose |
|---|---|---|
| `EMOB_ESTATE` | `./estate.toml` | `[desk]`, `[services]`, `[witness]`, `[[operators]]` |
| `EMOB_DESK_READ_TOKEN` | **required in the example estate** | dedicated read-only token selected by `[desk] token_env` for background reads and witnessing |
| `EMOB_OPERATOR_TOKEN` | **required in the example estate** | named human writer’s password for the desk; actions are attributed to this operator |
| `DESKD_HTTP_BIND` / `EMOB_HTTP_BIND` | `127.0.0.1:9587` | the desk |
| `EMOB_JOURNAL_DIR` | `var` | where the `witness/` journal lives |
| `LOG_FORMAT`, `RUST_LOG` | JSON, `info,deskd=debug` | log format and filter |

The fastest way to see it is `just demo`, which prints a signed-in Heute link.

## Built on

`emob-service` (the shell, the operator's sign-in, the witness),
`emob-session` (the success tally), `emob-eichrecht` (typed findings) and
`emob-core` (the obligation calendar). See
[Run the estate](https://hupe1980.github.io/emob/docs/run-the-estate/) and the
[workspace README](../../README.md).

## License

MIT OR Apache-2.0
