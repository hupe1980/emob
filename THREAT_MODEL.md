# Threat model

What crosses each trust boundary of emob, what can go wrong there, and the mechanism and test that stop it. For operators, security reviewers and contributors. How the services fit together is on the [architecture page](site/content/docs/architecture.md); report a vulnerability through [SECURITY.md](SECURITY.md).

| | |
|---|---|
| **Scope** | the ten daemons configured from one `estate.toml`, their journals and the deliveries between them; the receipt, price, invoice and customer pages; the domain crates whose decisions they use; the stations, partners and vehicles they face; the build and release |
| **Out of scope** | a Peppol access point and a Hubject (OICP) client: emob has neither. Invoices leave through a signed webhook to the operator's system |
| **Method** | STRIDE per element and the OWASP Top 10 for LLM and for agentic applications, with [ThreatSpec](https://github.com/hupe1980/spec-kit-threatspec). emob itself runs no language model |
| **Severity** | before the controls: likelihood × impact on a 3×3 matrix |
| **Status** | **Control**: a mechanism exists and a test proves it. **Partial**: a control exists and a residual risk is accepted |

## Open risks, ranked

1. **Plain HTTP between daemons.** Accepted while the estate runs on one host. Across hosts, put TLS between them.
2. **Whoever holds a daemon's signing key** can rewrite its history and extend it past the position a witness last saw. The journal is a chain without consistency proofs.
3. **Restoring an old journal together with an old custody directory** brings back portal access that was erased. The signed erasure record detects an old custody directory only beside a current journal.
4. **Ed448 contract certificate chains** are refused: this build has no Ed448 verifier.
5. **A replaced station certificate** stays valid until it expires: `csmsd` publishes no revocation.
6. **An erased or expired value** stays in a daemon's memory until its next start.
7. **A sealed erasure request** stays in `empd`'s journal as evidence of the answer. It holds the sender's own reference to the person.
8. **A receipt link or file** that a person saved can be passed on, also after their portal access is erased.
9. **A receipt link on a public station's display** can be read by the next person. It is opt-in per station, shown for 1 to 15 minutes, and the receipt holds no personal data.

`cargo deny` ignores two advisories, both for unmaintained crates without a known vulnerability (`chrono` and `humantime`, through `object_store`). [`deny.toml`](deny.toml) states the exposure and the review date.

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
    subgraph Host["One host: the estate"]
        CSMS["csmsd<br/>OCPP · Eichrecht · CDR · receipts"]
        EMP["empd<br/>cards · contracts"]
        BILL["billd<br/>invoices · months"]
        ROAM["roamd<br/>OCPI node"]
        DESK["deskd<br/>operator desk"]
        J[("Sealed journals<br/>one per daemon")]
    end
    OP["Operator's browser"]

    ST -- "profile 1–3<br/>password or certificate" --> CSMS
    IMP -. refused .-> CSMS
    CSMS -- "authorise<br/>service token" --> EMP
    CSMS -- "signed deliveries" --> BILL
    CSMS -- "signed deliveries" --> ROAM
    CSMS & BILL -- "signed CloudEvents" --> SUBS["Subscribers<br/>(named in the estate)"]
    ROAM -- "HTTPS · Token C" --> PEER
    PEER -- "handshake · CDRs" --> ROAM
    DRV -- "/r/{token}" --> CSMS
    OP -- "session cookie<br/>sign-in at the provider" --> DESK
    DESK -- "read models" --> CSMS
    CSMS --> J
    BILL --> J
    EMP --> J
    ROAM --> J
```

| Boundary | What crosses it | What holds it |
|---|---|---|
| Station → `csmsd` | boot, authorisation, transactions, signed meter values | a security profile per station: a password checked against an Argon2id hash (1–2), or a client certificate that chains to the configured CA and names the identity (3); TLS on any non-loopback bind; limits on connections, message rate and idle time; every billable value verified against a key the station did not supply |
| `csmsd` → `empd` | may this card charge now? | a service token compared in constant time; no answer means no charge |
| Daemon → daemon | closed sessions to `billd` and `roamd` | a journalled outbox; Standard Webhooks signatures with a freshness window; a body cap before the signature is checked; the record's ID as idempotency key |
| Daemon → subscriber | CloudEvents, some with personal data | only systems the estate names; `https`, or `http` on loopback; a secret per subscriber; a classification on every event that no emitter can lower |
| Other system → `empd` | orders (`order@1`) and erasure requests (`erasure@1`) | a key per sender over the exact body; limits on body, items and open requests; a sender changes only what it ordered; a person confirms every erasure |
| Partner ↔ `roamd` | registration, cards, sessions, records, commands | tokens held as digests or sealed; every record checked against the partner's declared role and the CPOs the estate approved; every address a partner names checked before it is called |
| `billd` ↔ account system | closed months, holders, balances | a signing key only the account system holds, and a separate bearer token; the holder's name and address go over REST only; what does not add up is refused |
| Driver → receipt | `/r/{token}`, the transparency file, the verifier | a 128-bit token stored only as its hash; the same `404` for every unknown path; no name, card or contract on the page; a strict content security policy; the check runs on the phone |
| Customer → `portald` | agreements and receipts | sign-in at the operator's OpenID Connect provider; `empd` checks the access token itself; nothing is visible before a one-time invitation is redeemed |
| Staff → `deskd` | the estate's work and its changes | sign-in at the operator's provider; every daemon checks token and role itself; writes need the desk's own origin; no card UID on a page |
| Agent → `csmsd`, `billd` | actions on stations, prepared corrections | a short-lived token that opens the agents' routes only; the service that owns the effect checks every call; money needs a person |
| Control box → `sited` | the grid operator's limit | mutual TLS with the one SKI the estate names |
| Site energy management → `csmsd` | when cars feed back | a token that opens that site's plan alone; the driver's needs and any § 14a limit stand above an order; an order ends by itself after ten minutes |
| Daemon → journal volume | every decision | sealed under the daemon's data key (AES-256-GCM), hash-chained and signed; a foreign key, an edited record or a journal shorter than its signed head stops the daemon |
| Supply chain → release | crates, images, Actions | Actions pinned by commit and base images by digest; `cargo deny`; trusted publishing without a stored token; SBOM, checksums and provenance on every release |

## Threats and controls

Test paths are relative to the crate or service named in the row.

### Stations

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| An impostor who knows a station identity connects as that station | critical | **Control** | `csmsd` `tests/a_station_proves_who_it_is.rs` |
| OCPP without TLS exposes passwords and card UIDs | high | **Control** | a non-loopback bind without TLS refuses to start; same file |
| A card is accepted without asking `empd` | high | **Control** | `empd` `tests/a_token_is_asked_about.rs`; `csmsd` `tests/the_estate_runs.rs` |
| A flood of connections or messages exhausts `csmsd` | medium | **Control** | connection cap, message rate, idle timeout; `csmsd` `tests/a_station_proves_who_it_is.rs` |
| A station gets a certificate in another station's name | critical | **Control** | the certificate names the identity the connection proved; `csmsd` `tests/a_station_gets_a_certificate.rs` |
| The station CA's key leaks, or it signs what the listener does not admit | high | **Control** | the key is read from a file and never printed; `csmsd` does not start with a CA outside `client_ca`; same file |
| A station floods the CA | low | **Control** | ten certificates a day per station; same file |
| A station's P-256 certificate is used after the curve is no longer trusted | medium | **Control** | the desk lists them, a renewal moves one to P-384, `p384_only` refuses the rest `[OCA-SecAdv-2026-001]`; same file |

### Meter values, receipts and prices

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| A forged or altered OCMF record is billed | high | **Control** | `emob-eichrecht` `src/evidence.rs`; the tampered session of `just demo` |
| A meter key has no provenance | medium | **Control** | keys come from the estate with their source; without a key `csmsd` is not ready |
| The driver cannot check what the bill rests on | high | **Control** | the receipt's verdict matches `emob-eichrecht` on the S.A.F.E. reference records; `csmsd` `tests/a_receipt_is_checked.rs` |
| A receipt is guessed, leaks through a log or shows personal data | medium | **Control** | same file |
| The displayed price differs from the billed one | high | **Control** | `emob-tariff` `src/display.rs` |
| A month of bidirectional charging overstates the relieved share | high | **Control** | the formulas' equalities and bounds hold over 500 seeded months; `emob-session` |

### Roaming

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| A partner sends a record, card or command of another party | high | **Control** | `roamd` `tests/a_record_reaches_its_partner.rs`, `tests/a_partner_emsp_roams_here.rs` |
| A replayed delivery settles twice | critical | **Control** | `csmsd` `tests/the_estate_runs.rs`, which restarts every daemon |
| A partner's record bills a driver without proof | high | **Control** | it bills only when its signed values verify under a key emob holds, it echoes emob's reference for the agreement and the values were not billed before; else it is listed; `billd` `tests/retail/invoice.rs` |
| A partner points the node at an internal address | medium | **Control** | `https` and public addresses only, checked again on every connection, redirect and page. `reach_back_allow` opens only the hosts it names |
| Two partners hold the same card UID and the wrong one pays | medium | **Control** | every holder is asked, and the card charges only when exactly one allows it; `roamd` `tests/a_card_two_partners_hold.rs` |
| A partner floods authorisations or commands | medium | **Control** | 20 authorisations a second, 10 commands a minute per partner |
| A copy of the journal is a working partner credential | high | **Control** | the end-to-end test searches the journals on disk for tokens and UIDs |

### Money

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| An invoice number is issued twice or a correction booked out of order | high | **Control** | `billd` `tests/a_month_is_closed_once.rs` |
| A cancellation is issued twice, from a stale preview or by an agent; a corrected session is billed twice | high | **Control** | `billd` `tests/partner/cancellation.rs` |
| A month reaches the account system twice, or a credit exceeds its line | high | **Control** | `billd` `tests/retail/a_month_reaches_the_account_system.rs`, `tests/retail/a_clerk_resends.rs` |
| The account system's balances are wrong or forged | medium | **Control** | entries are bounded and checked before they are journalled; `billd` `tests/retail/the_feed_is_read.rs` |
| A delivered invoice is forged or altered | high | **Control** | a signature per attempt; only a `2xx` counts as delivered; `billd` tests |
| An invoice link is guessed, leaks or shows other drivers' sessions | medium | **Control** | the receipt's token rules, a masked IBAN, `noindex` and `no-store`; a receipt never links to a monthly invoice |
| A quota file counts energy that is unsigned, exported or of another year, or is filed twice | high | **Control** | `csmsd` `tests/a_year_of_quota_is_filed.rs` |
| A cell of the quota file runs as a formula, or shows a vehicle's holder to the wrong person | medium | **Control** | cells are escaped; the list needs a finance or writing role; same file |

### Sign-in and personal data

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| A customer reads another customer's agreements or receipts | high | **Control** | `empd` `tests/customer/an_invitation_binds_once.rs`; `csmsd` `tests/parties_stay_apart.rs` |
| An invitation code is guessed | high | **Control** | 128 random bits, valid 14 days, five failed tries a minute; same file |
| A session outlives sign-out or the account | high | **Control** | it ends at sign-out, on a logout token, on a refused refresh and at its time limits; at most five per person; tokens stay in memory; `portald` `tests/the_session_follows_the_provider.rs` |
| A token for another audience, or an expired or forged one, is accepted | critical | **Control** | every daemon checks signature, issuer, audience, expiry and role against real time; `empd` `tests/customer/a_token_is_the_proof.rs`, `deskd` `tests/staff_sign_in_at_the_desk.rs` |
| A token, card UID or name reaches a page, log or metric | high | **Control** | `deskd` `tests/heute_reads_the_estate.rs`, `portald` `tests/nothing_secret_is_logged.rs`; metric labels are route templates |
| Personal data in a journal cannot be erased | medium | **Control** | it is on disk only sealed; erasure and the retention sweep delete it and record how much, and the chain still verifies; `emob-service` `src/journal/tests.rs` |
| Another system erases a customer or learns who they are | high | **Control** | a privacy operator confirms; answers go to the sender's own subscription; announcements name accounts and agreements, never the person; `empd` `tests/customer/requested_erasure.rs` |
| The demo's identity provider runs in production | high | **Control** | it binds loopback only and no daemon's release contains it; `portald` `tests/the_local_idp_stays_local.rs`, `cargo xtask check-tree` |

### Agents and assistants

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| A taken-over or faulty agent does more than it may | high | **Control** | its manifest can grant a reset, an unlock, a status request and a proposed cancellation, nothing else. `csmsd` and `billd` check signature, manifest and pause on every call, and an unknown pause counts as paused. `csmsd` refuses another party's station, a reset or unlock during a charge or for a hardware fault, and calls past the hourly limits; `csmsd` `tests/an_agent_acts_through_the_gate.rs`, `tests/a_manifest_is_limited.rs` |
| An old status, queued while the station was offline, passes as proof that it works | medium | **Control** | an undated status counts only after the station was asked on a quiet connection; `csmsd` `tests/an_agent_acts_through_the_gate.rs` |
| An agent moves money | high | **Control** | it prepares a cancellation; a person confirms it; `billd` `tests/partner/an_agent_prepares.rs` |
| A station's text instructs an agent | medium | **Control** | nothing a station wrote reaches the agent |
| Two agents' actions are confused | medium | **Control** | an agent signs its commands with its own key, of which the services hold the public half; every call is recorded, refused ones too |
| An assistant at the desk's MCP endpoint is manipulated | medium | **Control** | every tool is read-only and sees what its operator sees; rows and body are bounded; a foreign `Host` is refused; `deskd` `tests/heute_reads_the_estate.rs` |
| `emob mcp` is fed hostile input | low | **Control** | local stdio, bounded input, no credentials, files or network; the release tests it in a container without network |

### Pages

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| Text from a station or partner runs as script | high | **Control** | server pages escape every value, the desk is React without raw HTML, and a strict content security policy with Trusted Types applies |
| The desk reads "nothing to do" while a daemon is down | high | **Control** | the daemon is named; `deskd` `tests/heute_reads_the_estate.rs` |
| A long history or a huge `limit` exhausts a page | medium | **Control** | bounded lists and bodies; `deskd` `tests/heute_at_scale.rs`, at one million sessions |

### Journals and failover

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| A journal is cut short and the service forgets | medium | **Control** | every append signs the head; `cargo xtask witness` and the desk keep heads outside the daemon and raise a lasting alarm on a step back, a fork or a new key |
| A decision has no author | medium | **Control** | every fact carries its actor; people are named by a digest of `iss` and `sub` |
| Someone with the signing key rewrites history | medium | **Partial** | open risk 2 |
| Two `csmsd` writers decide at once | high | **Control** | a standby waits for the lease to lapse; a deposed writer stops answering and exits; `csmsd` `tests/the_estate_runs.rs` |
| A subscriber's recovery request returns another's events | high | **Control** | the current subscription and the original recipient must both match. Never give a used subscriber name to another organisation: it would inherit that name's events |

### § 14a and Plug & Charge

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| A device other than the control box limits a site | high | **Control** | mutual TLS with one SKI; `sited` `tests/a_limit_reaches_the_stations.rs` |
| A stolen site controller reaches more than its site | high | **Control** | its token opens its own stations alone, up to each point's connection power. **Replace token and key after a theft** |
| A dead controller leaves stations without a limit | high | **Control** | each station holds a standing limit that never ends; same file |
| Money is paid for energy no car fed back | high | **Control** | only signed export counts, and only with an approved metering concept, an agreement and a stated tax treatment; `csmsd` `tests/a_car_feeds_back.rs` |
| A stolen site token drains the cars | high | **Control** | the plan stays under the driver's needs, the lowest state of charge and § 14a; staff see and replace it. **Replace the token after a theft** |
| An ISO 15118-20 chain is judged under the wrong rules or root | high | **Control** | the generation is named per call; `emob-pnc` tests |

### Supply chain

| Threat | Severity | Status | Control and evidence |
|---|---|---|---|
| A moved Action or image tag puts code into a release | medium | **Control** | `cargo xtask check-actions` |
| A stored registry token leaks | medium | **Control** | trusted publishing; no token in the workflows |
| A release cannot be told from one built elsewhere | medium | **Control** | `gh attestation verify emob-core-<version>.crate --repo hupe1980/emob` |

## Changing the model

A change that crosses a trust boundary gets a feature threat model with ThreatSpec before code, and a row here with the test that proves the control.
