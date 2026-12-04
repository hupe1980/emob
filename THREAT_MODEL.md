# Threat model

The system-level threat model of emob: what crosses which trust boundary, what
is worth attacking, what goes wrong, and which mechanism in the code stops it —
or that nothing does yet. How the services fit together is the
[architecture page](site/content/docs/architecture.md); how to report a
vulnerability is [SECURITY.md](SECURITY.md).

## Scope and method

| | |
|---|---|
| **Scope** | The daemons — `csmsd`, `roamd`, `empd`, `billd`, `accountingd`, `poid`, `tariffd`, `sited`, `agentd`, `deskd` (the operator page) and `portald` (the customer portal) — configured from one `estate.toml`, their sealed journals and the deliveries between them; the public driver receipt; the domain crates whose decisions they inherit (OCMF verification, the key registry, CDRs, tariffs, invoices, Plug & Charge); the stations, roaming partners and vehicles they face; and the build and release supply chain |
| **Not yet in scope** | Surfaces that do not exist in code: `sited`'s EEBUS/SHIP socket, a Peppol access point (invoices leave through a signed webhook to the operator's system), the OICP mutual-TLS client, and Plug & Charge inside a service. Each is modelled when it is wired |
| **Method** | STRIDE per element, plus the OWASP Top 10 for LLM Applications and for Agentic Applications, through the [ThreatSpec](https://github.com/hupe1980/spec-kit-threatspec) Spec Kit extension (profiles `stride`, `llm`, `agent`). emob runs no language model: every LLM technique carries a recorded not-applicable disposition |
| **Machine-readable model** | An Open Threat Model 0.2.0 baseline plus one model per feature that extends it. This file is their public summary and follows them |
| **Severity** | Inherent, before the listed controls: likelihood × impact on ThreatSpec's 3×3 matrix (high × high is critical) |
| **Status** | **Control** — a mechanism exists and a test proves it. **Partial** — a control exists and a required one is missing. **Open** — no control in the code |

The historical baseline counts 25 system threats, all controlled, and 28 security
requirements. The eleven features of releases 0.2 and 0.3 add 107 threats with
their own requirements (SR-029 to SR-135): 105 are controlled and verified by
tests or review, one is accepted with an expiry (plain HTTP between daemons on
one host, until the daemons leave one host) and one is verified only on the
first tagged release (release provenance). Newer features have separate verification records; journals, failover, operations, orders and the OCPI eMSP side add SR-120 to SR-155, and the OCPI CPO side adds SR-390 to SR-399.

## Native agreements and retail invoices

| Boundary | Control |
|---|---|
| Station → billing | The charging authorization fixes the native agreement and offer. A later stop credential cannot reassign a charge. Only the signed delivery to the billing receiver carries that attribution. |
| Staff → provider | Named writers review and confirm replacement or termination. The provider retains the retired card, effective time and original agreement across replay. |
| Staff → billing | The issuer checks the operator grant, account, UTC month and review digest. Unresolved price or fee evidence holds issuance. The archived invoice and any credit and replacement have separate numbers. |
| Document retrieval | Readers supply both account and month. A number alone grants no access. Billing seals the retained documents and the desk uses private POST bodies and non-cacheable responses. |

## Retail receivables

A named finance grant is required at the operator desk, the receivables owner and billing’s document feed. The shared desk reader cannot import statements. Accounting validates the issuer and append position before using an invoice or credit. Statement references are unique within the issuer and source across all payer accounts.

Withdrawal case evidence is available to named writers. Customers see a status under an existing agreement grant. The issuer checks the approved case, the dual finance/write grant and document attribution before issuing a withdrawal credit. Mixed invoices retain their original balances. [Standalone verification](tools/emobtest/tests/test_withdrawal.py)

Private same-origin forms carry account and payment references. The owner binds confirmation to the named actor, cash available and invoice balance, and journals each financial effect once. An independently witnessed signed head and a separate data key protect the cash journal. Recovery compares a replayed state digest without printing statement contents. The trusted single-host estate contains the finance services and their configured credential verifiers. [Owner](services/accountingd) · [External acceptance](tools/emobtest/tests/test_receivables.py)

## Customer sessions and documents

`empd` keeps customer sessions in memory and journals access changes under the named operator. Agreement access exposes its receipts and archived terms. Account access exposes its invoices, credits and replacements. Billing resolves the live scope before each page or download. Deprovisioning an identity, revoking a grant or restarting the provider closes the corresponding access path. A previously downloaded file or bearer receipt can still be shared.

`portald` holds no ledger or service credential. Its forms check their configured origin, and authenticated pages disable caching. Deploy on a dedicated HTTPS host because browser cookies have no port boundary. Customer and staff origins on loopback are for a trusted local estate. [Portal boundary tests](services/portald/tests/customer_views.rs) · [Standalone isolation and replay](tools/emobtest/tests/test_customer_portal.py)

## Classified events and erasure across platforms

Every event leaves from one catalogue with its `dataschema` and a classification no emitter can lower. `source` names the deployment, so two estates never collide in a shared consumer. emob's receivers refuse an unclassified or downgraded record by attribute name (SR-108, SR-115). [Envelope tests](crates/emob-service/src/cloudevent.rs) · [billd refusal](services/billd/tests/retail/invoice.rs)

A peer's `erasure@1` is accepted only from a configured sender whose own key verifies the body. A named privacy operator still confirms every erasure of portal access, so a sender cannot lock a driver out on its word alone. Answers go only to the sender's own subscription and never to `confirm_to`. A repeat is answered from the journal. Requests are bounded per body, per reference and per sender. The journal holds a request sealed with its subjects blinded. The announcement names accounts and agreements, never the sign-in subject. Request, erasure and owed deliveries are each one journal record, so a crash loses none (SR-106 to SR-114). [End-to-end test](services/empd/tests/customer/requested_erasure.rs)

Open: the sealed request (the sender's reference to the person) stays in `empd`'s journal as evidence of the answer. Destroying it would need per-request keys in custody, and the reference is the sender's own pseudonym.

## Journals, failover and operations

Every journal fact is signed by the daemon's key. A daemon refuses to start from a journal with a foreign signature, a broken chain or a head other than the one it last published (SR-122). A value that names a person reaches disk only sealed in the spool, under a blinded subject tag. Erasure and the retention sweep delete the value and journal how many values they deleted and why, and the chain still verifies (SR-123 to SR-125). The sweep runs at open and before each day's first append. [Journal tests](crates/emob-service/src/journal/tests.rs)

On a shared store a `csmsd` standby binds no port until the writer's lease has gone unrenewed for `lease_seconds`. A writer whose append is refused as deposed stops answering, drops readiness and exits, so two writers never decide at once (SR-120, SR-121, SR-126). [Takeover test](services/csmsd/tests/the_estate_runs.rs)

Probes and metrics are served only on the operations listener, never the public one. Metric labels are route templates, or `unmatched` for an unknown path, so no card, contract or account appears in a label. An inbound `traceparent` is kept only in W3C form, and `tracestate` only up to 512 bytes (SR-130 to SR-133). Each receiver's deduplication key includes the authenticated sender, and a conflicting copy is answered `409` (SR-134). Every workflow action is pinned to a commit, and each image ships per architecture with an SBOM and provenance (SR-135). The envelope builder requires the partition key and the cause (SR-136).

Open: a daemon's folded state keeps an erased or expired value in memory until its next start.

## Orders and the OCPI eMSP side

`empd` takes `order@1` only from a configured sender whose own key verifies the exact body. A sender can suspend, resume or end only an agreement it ordered. A repeated `client_reference` returns the first answer, and the same reference with another body is answered `409`. Bodies are capped at 64 KiB and 16 items, with at most 1000 open orders per sender. The journalled request is sealed as personal data (SR-140 to SR-145). [Order test](services/empd/tests/order/fulfilled.rs)

`roamd` answers tokens and real-time authorisation only to a registered partner holding the CPO role. Authorisation is limited to 20 a second per partner (HTTP 429 with `Retry-After` past it), and each answer is logged. Sessions are taken only for a CPO the partner declared, and the token is held as personal data and shown masked. Before Token B leaves, a registration emob starts refuses version details outside the partner's origin or over `http` off loopback. Tokens A and B appear in no log, read model or error (SR-150 to SR-155). [Partner tests](services/roamd/tests/a_record_reaches_its_partner.rs)

## A driver at a partner's point

A partner's record bills a driver only when its signed values verify against a meter key emob provisioned, it echoes the reference emob gave for that agreement, and the same signed values have not been billed under another record; otherwise it is listed, not billed (roaming-retail-close/SR-030). The desk shows the partner's amount only to finance and writing operators. [Retail test](services/billd/tests/retail/invoice.rs)

## The OCPI CPO side

A partner eMSP's cards are held only for a party it declared in the eMSP role and the estate names; a card of any other party is refused (SR-390). `csmsd` asks `roamd` only about a card `empd` answers `Unknown`. A card nobody holds, two partners hold, or a `NEVER` card whose issuer does not answer is `Invalid`, and the whole answer stays inside `csmsd`'s one authorisation timeout (SR-391, SR-392). A command's result is posted only to a `response_url` the reach-back guard admits (SR-393). Commands come only from a registered eMSP partner, for its own cards, on an EVSE emob publishes, at most ten a minute per partner (SR-394). A session goes only to its card's issuer, and the Sessions sender lists only the caller's cards (SR-395). Held cards are personal data in the spool and appear on the desk only as a count (SR-396). `roamd`'s authorise route and `csmsd`'s start, stop and hold routes take only the estate's service token (SR-397). Re-opening a registration needs a writing operator and a partner that is not registered (SR-398). Every command and its outcome is journalled with partner and EVSE, and every partner authorisation is logged (SR-399). [CPO-side tests](services/roamd/tests/a_partner_emsp_roams_here.rs)

## Operator investigations, public pricing, publication and recovery

| Boundary | Control and evidence |
|---|---|
| Browser to operator desk and provider | Authenticated body-only search keeps the card UID, printed lookup value and eMAID out of links and shared caches. The provider resolves the card with a keyed index. The standalone test follows the browser form and audits the desk and provider logs. |
| Stock enrolment and online charging | The provider resolves the sleeve code from local inventory, checks the writer and current offer, then journals the exact terms and card assignment together. The CSMS checks the native scope against the registered point and current price on charging and reservation. An agreement reference requires operator authentication to reopen. |
| Named operator to provider card controls | Both browser POSTs check the origin. The provider checks the writer grant and binds each five-minute review to its actor, card and revision. Durable confirmation records the reason and survives provider restart. A read-only token handles background queries. The daemons that validate estate credentials remain trusted. |
| Fleet invoice line and cash | A finance writer confirms a credit bound to the original line, VAT budget and reviewed state. Retries return the original document. Each payer balance read rechecks the current grant and discloses only totals. |
| Portal grants and recovery | Each subject’s random key lives in current custody outside the operational journals. A named privacy reviewer can destroy it and invalidate sessions. The signed erasure witness detects a custody rollback against a current journal. Restoring both an old journal and old custody can resurrect access. Staff retail XML retrieval requires finance authority. |
| Station-local transaction ID to public receipt | The decision position identifies the investigation. Reuse preserves an already-issued receipt and its recorded verdict. The desk accepts only an owner receipt path with the expected capability format. |
| Operator declarations to compliance sweep | A dated public-point finding identifies its source and declaration basis. Free public charging retains its data duties. Treating that finding as proof of network delivery would require independent receiver evidence. |
| CSMS registry to national access point | Public visibility is explicit. The CSMS exposes a bounded projection with a revision, source times and connector facts. The publisher commits only direct receiver acknowledgements, separately for each offer. A missing report leaves availability unknown. See the subscriber integration test in `services/poid/tests/the_table_reaches_the_access_point.rs`. |
| Provider schedule to the driver's price page | The public route selects a configured point and plan. Gross components are calculated with exact decimals. An unavailable price and a zero-price offer have distinct outcomes. |
| Isolated recovery copy to the billing recipient | The drill compares copied journals against independently supplied witness evidence and uses an isolated receiver to count business effects after redelivery. An operator's live backup and restore time require a separate supervised exercise. |

## Trust boundaries

```mermaid
flowchart LR
    subgraph Field["Station network"]
        ST["Charging station<br/>OCPP-J over TLS"]
        IMP["Impostor with a<br/>station identity"]
    end
    subgraph Public["Internet"]
        DRV["Driver's phone<br/>receipt + self-check"]
        PEER["Partner OCPI platform"]
    end
    subgraph Host["One host — the estate"]
        CSMS["csmsd<br/>OCPP · Eichrecht · CDR · receipts"]
        EMP["empd<br/>tokens · contracts"]
        BILL["billd<br/>invoices · books"]
        ROAM["roamd<br/>OCPI node"]
        DESK["deskd<br/>operator page"]
        J[("Sealed journals<br/>one per daemon")]
    end
    OP["Operator's browser"]

    ST -- "profile 1–3<br/>password or certificate" --> CSMS
    IMP -. refused .-> CSMS
    CSMS -- "authorise<br/>service token" --> EMP
    CSMS -- "signed deliveries<br/>(outbox)" --> BILL
    CSMS -- "signed deliveries<br/>(outbox)" --> ROAM
    CSMS & BILL -- "signed CloudEvents" --> SUBS["Subscribers<br/>(estate-named)"]
    ROAM -- "HTTPS · Token C" --> PEER
    PEER -- "handshake · CDRs" --> ROAM
    DRV -- "/r/{token}" --> CSMS
    OP -- "Basic · operator token" --> DESK
    DESK -- "read models" --> CSMS
    CSMS --> J
    BILL --> J
    EMP --> J
    ROAM --> J
```

| Boundary | What crosses it | What holds it |
|---|---|---|
| Station → `csmsd` | Boot, authorisation, transactions, OCMF signed meter values | Security profile per station: a password checked against an Argon2id hash (1–2) or a client certificate that chains to the configured CA and names the identity (3); TLS on any non-loopback bind; connection, message-rate and idle limits; every billable value verified against a key the station did not supply |
| `csmsd` → `empd` | Is this token allowed to charge now? | A service token compared in constant time; `csmsd` fails closed when `empd` does not answer |
| Daemon → daemon | Closed sessions to `billd` and `roamd` | A journalled outbox; Standard Webhooks signatures with a freshness window; a body cap before the signature is checked; the CDR id as idempotency key, so a replay or retry settles once. Plain HTTP on one host is an accepted risk |
| `csmsd`, `billd` → subscribers | `de.emob.cdr.issued` (card UID, station) and `de.emob.invoice.issued` | Named only in the estate file; `https`, or `http` on loopback; a `whsec_` secret per subscriber; type patterns checked against the catalogue at start; every answer journalled and none of them accepts, books or consigns |
| Partner ↔ `roamd` | Credentials handshake, CDR push and receipt; as CPO, Locations, Tariffs, Sessions, Tokens and Commands | Tokens held as keyed digests or sealed; each original and receipt checked against the platform’s current CPO role and the estate’s approved owners; CPO modules answered only to a registered eMSP partner for its own cards; every call to a partner (handshake, pushes, real-time authorisation, command results) reach-back guarded to `https` hosts outside private ranges |
| Driver → receipt | `/r/{token}`, the transparency file, the verifier | A 128-bit token stored only as its hash; the same 404 for any unknown path; no name, card or contract on the page; a strict content security policy; verification runs on the driver's device |
| Operator → `deskd` | The estate's refused sessions, stations, invoices, consignments | Operator token over HTTP Basic, loopback by default; named grants permit reads or explicitly authorize mutations; no card UID or contract id on the page; bounded lists; a daemon that is down is named rather than shown as calm |
| Daemon → journal volume | Every fact a service decided | Each journal sealed under the daemon's data key (AES-256-GCM) and hash-chained over the sealed bytes; a foreign key refuses to start (or, for `empd`, erases the UIDs); an edited record stops the daemon. A truncated tail is invisible without an outside witness |
| Supply chain → release | Crates, images, Actions | Actions pinned by commit and base images by digest under a guard; `cargo deny`; crates.io trusted publishing without a stored token; an SBOM, checksums and build provenance on every release |

## Threats and their status

### The station edge

| Threat | Severity | Status | Evidence |
|---|---|---|---|
| An impostor who knows a station identity connects as that station | critical | **Control** | `services/csmsd/tests/a_station_proves_who_it_is.rs` |
| OCPP without TLS exposes passwords and card UIDs | high | **Control** | non-loopback bind without TLS refuses to start (same file) |
| Every card is accepted and `empd` is never asked | high | **Control** | `services/empd/tests/a_token_is_asked_about.rs`; `services/csmsd/tests/the_estate_runs.rs` (blocked card, `empd` down) |
| A connection or message flood exhausts `csmsd` | medium | **Control** | connection cap, message rate and idle timeout (enforced by `ocpp-kit`, counted by `csmsd`) — `a_station_proves_who_it_is.rs` |

### The Eichrecht chain and the driver

| Threat | Severity | Status | Evidence |
|---|---|---|---|
| A forged or altered OCMF record is billed | high | **Control** | `crates/emob-eichrecht/src/evidence.rs::a_tampered_value_rates_nothing_and_says_why`; the demo's tampered session |
| The key registry is empty or has no provenance | medium | **Control** | keys come from the estate with provenance; an empty registry is not ready |
| The driver never receives the evidence the bill rests on | high | **Control** | `services/csmsd/tests/a_receipt_is_checked.rs`; the in-browser verdict matches `emob-eichrecht` on the S.A.F.E. reference records |
| A receipt is guessed, leaks through logs or shows personal data | medium | **Control** | token hygiene, identical 404s, no-PII and escaping tests in `a_receipt_is_checked.rs` |

### Roaming, money and personal data

| Threat | Severity | Status | Evidence |
|---|---|---|---|
| A partner pushes a record naming another party | high | **Control** | `services/roamd/tests/a_record_reaches_its_partner.rs` |
| A retransmission or replayed delivery settles twice | critical | **Control** | `the_estate_runs.rs` (restarts of every daemon, replayed deliveries) |
| A journal copy is a working partner credential | high | **Control** | the end-to-end test searches the journals on disk for tokens and UIDs |
| Card UIDs and bank data at rest cannot be erased | medium | **Control** | sealed journals; `empd` crypto-erasure; redacted `Debug` for mandates |
| The handshake is pointed at an internal address | medium | **Control** | https and resolved-address checks before the handshake; `ocpi-kit`'s resolver refuses an internal address on every connection and redirect hop, so a name that rebinds is refused too. `reach_back_allow` is for development estates |
| Two clerks apply the same available credit or a payer reads another invoice’s offset | high | **Control** | A keyed review binds both document revisions, the amount and the named finance writer. One durable event affects both balances. Each payer read checks its current document grant. [Accounting tests](services/accountingd/src/tests.rs) · [Portal tests](services/portald/tests/customer_views.rs) |
| An invoice number is issued twice or a correction booked out of order | high | **Control** | `services/billd/tests/a_month_is_closed_once.rs` |
| The displayed price differs from the billed one | high | **Control** | `crates/emob-tariff/src/display.rs::the_displayed_price_is_the_price_that_rates` |

### Pages

| Threat | Severity | Status | Evidence |
|---|---|---|---|
| Station- or partner-controlled text runs as script on a page | high | **Control** | every value passes `emob_service::ui::escape`; strict CSP; tests in `deskd` and `csmsd` |
| The operator page reads "nothing to do" while a daemon is down | high | **Control** | `services/deskd/tests/heute_reads_the_estate.rs` |
| The operator token leaks onto the page or into logs | high | **Control** | same file |
| A long history or a huge `limit` makes a read model or the page unbounded | medium | **Control** | bounded `/today` views (limit 1–200, strict query, integer cursors), 1 MiB cap in `deskd`; `services/deskd/tests/heute_at_scale.rs` at one million sessions |

### Journals, audit and the advisory plane

| Threat | Severity | Status | Evidence |
|---|---|---|---|
| A journal is truncated and the service folds a shorter history | medium | **Control** | every append signs the head (Ed25519, C2SP signed note); a restart refuses a journal shorter than its signed head; `cargo xtask witness` and Heute keep heads somebody else saw and raise a lasting alarm on a regression, fork or key change |
| No record names the principal behind a decision | medium | **Control** | every fact carries its actor (station, partner, operator by name, service, timer, estate) under the chain digest; JSON logs carry the same actor and a request id, and a test proves they hold no token or card UID |
| `agentd`'s read-only principal is built but not handed to its runtime | low | **Control** | specialists run under the advisory delegation chain; the runtime refuses a capability outside it |
| Someone holding a daemon's signing key rewrites history and extends it past the witnessed position | medium | **Partial** | accepted residual: the journal is a chain, not a Merkle tree, so a forward head is accepted without a consistency proof |

### Invoices, Plug & Charge and the station display

| Threat | Severity | Status | Evidence |
|---|---|---|---|
| An invoice page token is guessed, leaks, or shows more than the invoice | medium | **Control** | the receipt's token rules; masked IBAN; `noindex`, `no-store`, `no-referrer`; tests in `services/billd` |
| A delivered invoice is forged, altered or its answer misread | high | **Control** | Standard Webhooks signature per attempt; only a 2xx books; tests in `services/billd` |
| An event reaches a system nobody meant, or is read or forged on the way | medium | **Control** | `crates/emob-service/src/estate.rs::a_subscriber_is_checked_before_anything_is_sent_to_it`; `the_estate_runs.rs::a_subscriber_outside_the_estate_receives_the_issued_record_as_a_cloudevent`; `a_month_is_closed_once.rs::a_subscriber_receives_each_invoice_event_once_and_decides_nothing` (SR-029) |
| A receipt reveals other drivers' sessions through the invoice | medium | **Control** | a receipt never links to the monthly invoice; the invoice links each receipt |
| An ISO 15118-20 chain is judged under the wrong rules or root | high | **Control** | the generation is named per call, never inferred; Ed448 refused by name; tests in `crates/emob-pnc` |
| A MiSpeL month overstates the relieved share | high | **Control** | the formulas' equalities and bounds hold over 500 seeded months; the published worked examples reproduce |
| The receipt link on a public station display is read by the next person | low | **Partial** | opt-in per station, shown 1–15 minutes, and the receipt carries no personal data — accepted residual |

### Supply chain

| Threat | Severity | Status | Evidence |
|---|---|---|---|
| A moved Action tag or base-image tag puts code into a release | medium | **Control** | `cargo xtask check-actions` |
| A stored registry token leaks | medium | **Control** | trusted publishing; no token in the workflows |
| A release cannot be told from one built elsewhere | medium | **Partial** | SBOM, checksums and provenance are produced by `release.yml`; verified on the first tag |
| A reporter has no private route | high | **Control** | [SECURITY.md](SECURITY.md) |

`cargo deny` ignores two upstream advisories, each with a written exposure
analysis and a review date: `chrono` (unmaintained, through `cedar-policy`) and
`humantime` (unmaintained, through `object_store`).

## Open risks, ranked

1. **Plain HTTP between daemons** — accepted while the estate runs on one host;
   TLS between daemons when it does not.
2. **A rewrite past the witnessed head by a signing-key holder** — a Merkle
   log with consistency proofs would close it.
3. **Release provenance** — verified on the first tagged release.
4. **Ed448 contract chains** — refused until a stable Rust implementation on
   the workspace's cryptography generation exists.

## Extending the model

Each change is specified with Spec Kit, and a change that crosses a trust
boundary gets a feature threat model that extends the baseline:
`/speckit-threatspec-model` after specify and plan, `/speckit-threatspec-check`
after tasks and before implement, `/speckit-threatspec-converge` after
implement. Its `SR-###` requirements carry evidence in tests that name them.


## Subscriber recovery and local verification

A recovery request crosses from a subscriber into the issuing daemon. Both the subscription in the current estate and the recipient on the original event must authorize it. The daemon authenticates the exact bounded request and issues a fresh signature on a private, non-cacheable response. Subscriber identities have distinct keys. Reusing a name for a different organization would transfer that name’s historical access.

The CLI’s MCP verifier runs over local stdio and accepts inline evidence and an independently trusted public key. Input limits apply to both the transport frame and tool arguments. The tool has no estate credentials, filesystem lookup, network call or state-changing operation. The release exercises it in a network-disabled container.

The desk's MCP endpoint answers only under an operator's bearer and sees what that operator sees. Every tool is `read`; none writes, so a manipulated assistant cannot move money or change a card. Answers carry no card reference or receipt link, rows are bounded, and the body is capped at 64 KiB. A Host outside `[desk] public_url` and loopback is refused, which defeats DNS rebinding from a browser (SR-116 to SR-119). [Desk MCP tests](services/deskd/tests/heute_reads_the_estate.rs)
