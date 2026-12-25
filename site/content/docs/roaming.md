+++
title = "Roaming with OCPI and OICP"
weight = 8
description = "EV roaming with OCPI 2.3.0, 2.2.1, 2.1.1 and OICP 2.3 (Hubject) from one canonical CDR: lossy conversions reported, false ones refused, partner CDRs checked."

[extra]
state = "built"
nav = "Roaming"
+++

**Roaming** is when a driver charges at another company's charger: the charge
point operator (CPO) issues a CDR — a charge detail record — and the driver's
e-mobility service provider (eMSP) pays it. The two companies must agree on a
number neither can re-measure. `emob-roam` keeps one canonical `Cdr` and
translates it to each wire — [OCPI](https://evroaming.org/) 2.3.0, 2.2.1 and
2.1.1 in both directions (via `ocpi-kit` 0.12), OICP 2.3 to Hubject (via `oicp-kit` 0.2) —
and every translation states what it lost.

## One canonical CDR, every roaming protocol native

Most stacks pick one protocol version as the internal model and convert at the
edges; a partner on another version then silently gets a narrower record. In emob
the canonical model is emob's own, and each wire is a translation *out of* it
with its cost written down:

```mermaid
flowchart LR
    subgraph canon["canonical model"]
        CDR["Cdr<br/>exact decimals, direction,<br/>signed evidence, its own price"]
    end

    CDR --> X23["OCPI 2.3.0"]
    X23 --> X22["OCPI 2.2.1<br/>OCPI 2.1.1"]
    CDR --> SELF["self-roaming<br/>own EMP"]
    CDR --> OICP["OICP 2.3 · Hubject"]

    X23 --> ACC["Crossing&lt;T&gt;<br/>the value and the account,<br/>by JSON Pointer"]
    X22 --> ACC
    SELF --> ACC
    OICP --> ACC
    X23 -->|"a partner's record,<br/>read back unpriced"| CDR

    classDef built fill:#0a7d3322,stroke:#0a7d33
    class X23,X22,SELF,ACC,OICP built
```

A session between an operator's own CPO and
its own EMP (self-roaming) takes the same path as a stranger's, so adding a
partner changes only the transport.

## Every conversion returns a Crossing

A hand-written `From` impl makes each lossy decision silently. Instead every
translation returns a `Crossing`: the value plus notes on what reaching this
partner cost, each with a JSON Pointer into the document the partner reads.

```rust
use emob_roam::ocpi::cdr::to_ocpi;

let crossing = to_ocpi(&cdr, &partner, &context)?;   // the OCPI 2.3.0 document

for reason in crossing.reasons() {
    eprintln!("{reason}");
    // /total_time: 1200 s is 0.3333 h rounded to 4 places: an hour has 3600
    //              seconds and 3600 has two factors of three, so most durations
    //              have no exact decimal in hours. The cost beside it was
    //              computed from whole seconds, so re-deriving it from this
    //              figure will not reproduce it
}
```

- **`roamd` writes the partner's version when it sends.** The document is kept in
  2.3.0. A partner registered in 2.2.1 or 2.1.1 is sent a translation of it, and
  what that lost joins the same notes.
- **The rating's own notes cross too.** OCPI states a quantity and a cost per
  dimension with nothing between them, so `total_energy: 30` beside a cost for
  20 kWh (a free first tier, a night-only price, a `step_size`) does not multiply
  out. The notes that are terms of the price — the same ones `emob-billing` prints
  on the invoice — cross as `Crossing` notes on that dimension's total. Faults in
  the operator's own tariff stay with the operator.
- **Hours rarely terminate.** OCPI carries `total_time` and each period's `TIME`
  and `PARKING_TIME` in hours. Since `3600 = 2⁴ · 3² · 5²`, a duration has an
  exact decimal in hours only when nine divides its seconds: 21 minutes is `0.35`,
  20 and 22 minutes are not. The money was computed from whole seconds, so a
  partner re-deriving it from the rounded hours gets something else — and the
  note says so.

## Conversions that would be false are refused

A note explains a number that is approximately right. Where the number would be
**wrong** in the driver's or payer's disfavour, the conversion is refused:

| Refused | Why a note would not do |
|---|---|
| A **V2G discharge** | `ENERGY_EXPORT` is Session-only and `total_energy` has no sign, so a partner would read a discharge as a draw and settle backwards |
| An **unrated** record | `total_cost` is required and `0.00` means *free of charge* — sending zero settles the question in the partner's favour |
| A tariff element with an **unevaluable restriction** | dropping a condition *widens* the element, so the partner's re-rating disagrees with ours against the driver |
| A **gross price bound** on a tariff mixing VAT rates | `min_price`/`max_price` must state a pre-tax figure. With one rate it is converted; with no rate the figures coincide; with *different* rates no pre-tax figure exists, and inventing one is the failure |
| A restriction that **does not fit** its OCPI field | OCPI's local time/date types are narrower; dropped, the element widens; defaulted, it *moves* (a start time falling back to midnight turns a night tariff into an all-day one) |

One thing is stated rather than refused: OCPI evaluates time restrictions in the
charge point's local time and carries the zone on the **Location** (`time_zone`,
IANA, mandatory), not on the Tariff. The tariff crossing names the tariff's zone
by JSON Pointer; every Location it applies at must publish the same one.

This is the outward face of the [rating engine](@/docs/pricing.md)'s rule that a
condition it cannot judge never matches. The [OCPP seam](@/docs/ocpp.md) and the
[national access point feed](@/docs/locations.md) return the same `Crossing`
type and draw the line in the same place: **a loss in the driver's disfavour that
the document does not show is a refusal.**

## OCPI PARKING_TIME has two definitions

`[OCPI 2.3.0]` uses the words twice for two quantities:

- The `ChargingPeriod` **dimension** `PARKING_TIME` was corrected by an erratum
  to *"time during which the **vehicle is not requesting power**"*, because the
  old reading exposed drivers to loitering fees while the EVSE withheld power.
- The CDR **field** `total_parking_time` was not corrected: it is still time when
  *"no energy was transferred between EVSE and EV"*.

They differ by exactly the time the charge point withheld power, so neither can
be derived from the other. The crossing takes the dimension from
`Dimension::pricing` and the field from `Activity::transfers_energy`. A withheld
period crosses with its energy and **no time dimension**, its seconds still in
`total_time`; read back, such a period is read as withheld, which costs the driver
nothing on a re-rating.

## Reading a partner's CDR back

`emob_roam::from_ocpi` reads a partner's OCPI CDR into the canonical model. The
round trip holds — same key, window, periods and energy — but the directions are
not mirror images:

| Canonical | OCPI | Coming back |
|---|---|---|
| a period's `end` | a start and no end | the next period's start; the last from `end_date_time` |
| `activity` | the period's dimensions | `TIME` = charging, `PARKING_TIME` = vehicle not asking `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`. **Both** is reported (the fallback reads a taper as occupancy); **neither** with no energy is read as withheld |
| `provenance` | nothing | interpolated, for every period — unstated provenance is not *measured* |
| `auth_path` | three values for six paths | narrowed by the token type, noted where it cannot be |
| `cost` | totals, no unit prices | **not** rebuilt |
| `supersedes` | nothing on the replacement | `None` — pairing is the receiving ledger's job, from the Credit CDR it saw first |

The record comes back **unpriced** because rebuilding unit prices from totals
means inventing the numbers that make it add up. The partner's own figure comes
back beside it, and an eMSP re-rates with its own tariff and compares. Signed
payloads come back for the [Eichrecht chain](@/docs/eichrecht.md) to verify
against **this side's** meter registry; the verified result is passed into the
conversion.

### Re-rating a partner's CDR with your own tariff

`Cdr::rerated_with` prices a partner's record with this side's tariff and applies
every gate the issuing side applies — which `rate(&retail, &cdr.chargeable()?)`
skips: a chain that did not verify against this side's registry, a tariff not in
force when the session ran, a version the meter says was superseded mid-session,
a duration the signed records do not vouch for, and the clock resolution under a
per-minute fee. Without the first gate, a forged session would be priced at the
retail tariff and invoiced to a driver.

`crates/emob-roam/tests/the_other_hat.rs` runs the whole EMP half: a partner's
OCPI document, verified against this side's registry, re-rated, invoiced to a
driver, and the books balanced.

### Corrections: Credit CDR, then a new CDR

OCPI never amends a CDR. It reverses one with a **Credit CDR** — `credit = true`,
`credit_reference_id` naming the original, only `total_cost` negated — then sends
*"a new CDR with a new unique ID"*. `to_ocpi_credit` writes the first; `to_ocpi`
writes the second from the superseding record. Inbound, a Credit CDR is refused
by name: it repeats the original's kilowatt-hours with negated money, and read as
a session it would enter the ledger twice.

## Checking a partner's invoice against your CDRs

`[OCPI 2.3.0 §mod_invoice_reconciliation_module]` adds a small record: an invoice
identifier and the CDR ids that invoice covers. `emob_roam::ocpi::reconciliation::check`
reads it against this side's `CdrLedger`, where every record carries its own
rating, so the sum is exact. It returns four separate answers:

- an id nobody here holds — a **transport** question;
- an id this side has since corrected (superseded) — a **settlement** question,
  reported beside the replacing record;
- an id held but **unrated** — a partner's record priced by nobody;
- a **second currency** — a total that cannot be compared with one invoice amount.

## OCPI credentials: a node you can register with

> *The Credentials module is symmetric and has to be implemented by all OCPI
> implementations.* `[OCPI 2.3.0 §credentials]`

`roamd` takes a registration from a partner and starts one with a partner, and
serves `versions`, `credentials`, the CDRs receiver, the eMSP's Tokens sender
and the Sessions receiver. Its tests run both handshakes through `ocpi-kit`'s
client, reading every URL from the version-details documents. Four rules:

- **Reach back before answering.** A `POST credentials` is not answered until
  this node has read the client's versions *with the token it was just handed*,
  replying `3001` if it cannot.
- **Journal before replying.** A registration is a fact, so it is persisted
  before the peer is told; otherwise a restart answers `401` to every onboarded
  partner.
- **The principal comes from the credential**, never from the pushed document.
- **One computation** yields the served path, the advertised URL and the
  returned `Location`, so they cannot disagree.

The estate advertises its operator as CPO and its provider as eMSP. An
authenticated credentials `GET` returns the caller's own token and the estate's
versions URL; a registered peer rotates with `PUT`. A second `POST` after
registration, or `PUT`/`DELETE` before it, returns HTTP 405.

A partner's estate entry says what the party is (`roles = ["cpo"]`, `["emsp"]` or
both; `["emsp"]` when left out) and which further CPOs its platform may represent
(`cdr_owners = ["BE*ALT"]`), checked against the roles exchanged in Credentials. Two CPOs may use the same local id; the returned `Location` reopens
the original. An exact retry returns the same receipt, and a removed role loses
access on the next read. [OCPI specifications](https://evroaming.org/ocpi-downloads/)

Each partner is served and called in the version it registered in. `/ocpi/versions`
lists all three. OCPI 2.1.1 writes no role into its documents, so one connection
is one CPO and one eMSP: a 2.1.1 CPO partner gets `/ocpi/emsp/versions` instead.
A CDR is written in the partner's version when it is sent, and the journal keeps
the body's SHA-256 and what the version could not carry. OCPI 2.1.1 has no field
for signed meter values, so a 2.1.1 partner's CDR goes without them. Its
sessions and CDRs carry the published Location, cut down to the EVSE and
connector used.

Registering is what makes a partner reachable: the handshake keeps the endpoints
it reads from the peer, and the outbound client holds no separate peer list.
The `roamd` daemon mounts these endpoints at `/ocpi`, beside the CPO
modules a partner eMSP reads (see [Onboarding an eMSP partner](#onboarding-an-emsp-partner)). Partners and their
Token A come from the estate, and each CDR `csmsd` delivers is consigned to the
contract's issuer with the station's location and the verbatim OCMF records,
then pushed. During registration a partner names a URL `roamd` will call back;
a **reach-back guard** admits only `https`, and `http` or private, loopback and
link-local addresses only for hosts the estate allows, so a registering partner
cannot aim the node at an internal service. `roamd` has no OICP transport: the
Hubject translation below is a library call. See
[Run the estate](@/docs/run-the-estate.md).

## Onboarding a CPO partner

A CPO partner's platform needs three things from emob as its eMSP: a
registration, the cards it may let charge, and somewhere to report its
sessions and CDRs.

1. **A reachable test instance.** Put `roamd` behind a TLS terminator on a
   public host and set `[roaming] public_url` to it (`https://emob-test.example.com/ocpi`).
   Nothing else of the estate has to be public.
2. **The estate entry.** Either side may start the registration:

   ```toml
   [[partners]]
   party = "NL*TNM"
   roles = ["cpo"]                          # or ["emsp"], the default
   token_a_env = "PARTNER_NL_TNM_TOKEN_A"   # the Token A emob hands it
   register = { versions = "https://ocpi.partner.example/versions", token_env = "PARTNER_NL_TNM_THEIR_TOKEN_A" }
   ```

   Without `register`, hand the partner `token_a_env`'s value and the versions
   URL, and it registers with emob. With it, `roamd` registers at start and
   retries with backoff until it holds; `GET /v1/roamd/registrations` shows the
   last attempt and the clause that failed. A partner whose version details
   point outside its own origin, or at `http` off loopback, is refused before
   Token B leaves.
3. **What the partner then does.** It pulls emob's tokens
   (`GET …/tokens`, paged; blocked, suspended and ended cards are `valid: false`),
   asks `POST …/tokens/{uid}/authorize` for a card it does not know yet (20 a
   second per partner), and reports each session with `PUT` and `PATCH
   …/sessions/{cc}/{party}/{id}` — only for a CPO it declared. The operator sees
   them on the desk under **Roaming partners**, with each registration's
   last attempt, or at `GET /v1/roamd/sessions`, the card masked in both. The
   CDR follows on the CDRs receiver.

Rehearse all of it before the partner connects, with `emobtest`:

```console
emobtest ocpi cpo http://127.0.0.1:9583/ocpi/versions --token-a "$PARTNER_NL_TNM_TOKEN_A" \
  --party NL*TNM --allowed 04A1B2C3D4E5F6 --blocked 04DEADBEEF0001
emobtest ocpi emsp https://ocpi.partner.example/versions --token-a "$THEIR_TOKEN_A" \
  --public-url https://emsp.test.example --card 04A1B2C3D4E5F6 --wait 900
```

The first plays the CPO against emob: registration, token list, both
authorisations, a session PUT and PATCH. The second plays emob's side against
the partner, so the partner can test its platform before an emob test instance
exists. It registers, reads the locations and tariffs, takes the sessions and
CDRs from a charge with the given card, then unregisters. Each failed step names
the OCPI clause.

## Your drivers at a partner's station

A provider plan can be offered at a partner CPO's point. Name the point once,
with the partner's published ad-hoc tariff, and list it in the plan:

```toml
[[external_points]]
evse = "DE*PRT*E0001"
operator = "DE*PRT"
uid = "EVSE-0001"        # the partner's OCPI evse_uid, when it differs
tariff = "prt-adhoc"     # the partner's ad-hoc price, in [[tariffs]]
location = { id = "PRT-1", name = "Partner Hub", street = "Ring", house_number = "2", postal_code = "80331", city = "München", country = "DE", latitude = "48.137", longitude = "11.575", time_zone = "Europe/Berlin" }
```

The offer passes the partner's price through and adds the plan's fees, its
`roaming` fee among them; the driver sees it at `/p/offers/<reference>` and
enrols as at an own point. When the partner asks to authorise the card at that
point, emob answers with the agreement's reference (`A` and 35 hex digits),
which the partner echoes in its CDR. `roamd` checks the CDR's signed values
against `[[meter_keys]]` and hands it to `billd` as `de.emob.cdr.received`.
The retail line is rated from the accepted offer; the partner's own amount is
shown beside it on the desk. The driver finds the charge in the portal's
history with the partner's verified signed values, ready for transparency
software. A record without verifiable values, naming
another reference, or restating a measurement already billed is not billed and
does not hold the month.

## Onboarding an eMSP partner

The other direction: a partner eMSP's drivers charge at emob's stations, and
its app finds them, shows the price, starts the charge and follows it. emob is
the CPO; `roamd` serves the CPO modules beside the eMSP ones, on one versions
document.

| Module | What the partner gets | Built from |
|---|---|---|
| Locations | one Location per site, an EVSE per station, its live status; PUT when it registers, a status PATCH within seconds of a change | `csmsd`'s public points, through the same site register the national access point feed uses |
| Tariffs | the tariffs that rate the session, PUT when it registers | the estate's `[[tariffs]]` |
| Tokens (receiver) | emob holds its cards: pushed with PUT/PATCH, and pulled hourly by `date_from` | the partner's Tokens sender |
| Sessions | a PUT at start, every five minutes while energy rises, at the end | `de.emob.session.changed` |
| CDRs | the record, pushed on settlement; readable back with GET | the consignment ledger |
| Commands | `START_SESSION`, `STOP_SESSION`, `RESERVE_NOW`, `CANCEL_RESERVATION`; the station's result posted to `response_url` | `csmsd`'s remote start, stop and hold |

1. **The estate entry.** A partner eMSP is a `[[partners]]` entry under its
   party, like any partner; its invoices go to `billing`:

   ```toml
   [[partners]]
   party = "DE*EMT"
   token_a_env = "PARTNER_DE_EMT_TOKEN_A"
   [partners.billing]
   name = "EMT Mobility GmbH"
   # …street, post_code, city, country, vat_id
   ```

   Hand the partner the variable's value and emob's versions URL. A station
   is in its Locations when it is `publicly_accessible`; one whose address
   OCPI cannot carry without cutting it is left out, and the desk says why.
2. **How a tap is decided.** `csmsd` asks `empd` first. Only for a card `empd`
   never issued (`Unknown`) does it ask `roamd`, within the same
   `authorize_timeout_ms`:
   - `ALWAYS`: the held card list answers, nobody is asked;
   - `ALLOWED`, `ALLOWED_OFFLINE`: the issuer is asked in real time, and if it
     does not answer within 1.5 s the held list answers;
   - `NEVER`: only the issuer decides; no answer is `Invalid`;
   - a card two partners hold: both are asked at once, and it charges only when
     exactly one allows it;
   - a card no partner holds: `Invalid`.

   A card a `START_SESSION` named is let start at that EVSE for five minutes,
   but only once the station has said `Accepted`. The partner's result says what
   the station said: `REJECTED` with the station's reason
   (`the station answered Rejected (InvalidProfile)`), or `FAILED` if `csmsd`
   answered without the station's word. Either way the card is not let start.
   A reservation id or authorisation reference another partner's live command
   holds is `REJECTED`, because OCPI makes it unique only per eMSP. The record
   routes to the card's issuer, and `billd` invoices it.
3. **What the operator sees.** The desk's **Roaming partners** page lists each
   partner's roles, how many of its cards are held and when they were read,
   the last push to it and any failure, and what was left out of the
   Locations. A partner that unregistered can be let in again with **Re-open
   registration**: its Token A works once more, without a restart.

Rehearse it with `emobtest` playing the eMSP against emob. It registers, reads
and checks every Location and Tariff, pushes its cards, and with `--start`
starts a charge by command:

```console
emobtest ocpi emsp http://127.0.0.1:9583/ocpi/versions --token-a "$PARTNER_DE_EMT_TOKEN_A" \
  --party DE*EMT --card 04EE0000000001 --whitelist ALWAYS --start DE*ABC*E00001 --wait 120
```

The testing rule for inbound formats: a document you **receive** needs a test
that starts from a string, not from a Rust value — otherwise a serialisation
setting elsewhere in the workspace can break every inbound document while the
suite stays green.

## Routing by the card's issuer

A CDR goes to the party that issued the card, which is the one that allowed the
charge. OCPI warns that a contract id's prefix need not name that party, so emob
does not route on it. A partner that also issues under another party id says so
(`Partner::issuing`), which is useful after an acquisition.
`PartnerRegistry::reach` does the lookup.

## Pre-flighting an inbound OCPI CDR

Before conversion has a chance to repair anything, `emob_roam::preflight` asks
OCPI's own questions of the document as it **arrived**:

```rust
use emob_roam::{SignedDataPolicy, preflight};

let report = preflight(&arrived, SignedDataPolicy::Required);
if !report.is_settleable() {
    for reason in report.reasons() { eprintln!("blocked: {reason}"); }
}
```

It checks that periods sum to the stated totals, durations agree with
timestamps, cost parts add to the whole, periods are in order (OCPI periods have
no end, so out of order every derived duration is wrong) and the contract
identifier passes its check digit. Findings are **blocking** or **warning** —
settlement is a business decision — but a warning never carries a *quantity* out
of the check: `ENERGY_IMPORT` is read alongside `ENERGY`, so a partner using the
wrong dimension name cannot make its energy invisible to the sum.

The pre-flight verifies no signatures. It hands back the signed records and the
key the document **claims**; the Eichrecht chain checks them against the registry
this side holds. A matching claimed key narrows a dispute to the numbers; a
different one points to a meter swapped without the registry being told.

## The roamd ledger: who was sent what

`roamd` (library) holds what no document can: a **ledger of what was sent to
whom**.

- **An accepted CDR is sealed.** `[OCPI 2.3.0 §mod_cdrs]`: *"it cannot be changed
  or replaced once sent to the eMSP… Instead, a Credit CDR can be sent."*
  Re-consigning one is refused by name, and an acceptance is terminal — a later
  `refused` cannot reopen it.
- **A reversal is owed only where there is something to reverse.** A record the
  partner refused needs no Credit CDR before its replacement.
- **Lateness is per partner.** The same paragraph allows any agreed cadence
  (*"once a month, that is also allowed"*), so `Roamd::unsettled` judges each
  record against *that partner's* settlement window.

An inbound record is checked in order — authorisation, the document
(`preflight`), the conversion (`from_ocpi`) and the record (`emob_cdr::validate`)
— and `Roamd::receive` returns one of six verdicts:

| Verdict | Means | What the sender does |
|---|---|---|
| `Unauthorised` | this credential may not push this record (decided before the document is read) | nothing it can retry |
| `Accepted` | the document holds up and the record is new | nothing; it is settled |
| `Disputed` | the document is fine; the claim does not hold here | talks to you |
| `Duplicate` | already held, unchanged | nothing; the retry was harmless |
| `Conflicted` | already held, and this one differs | a human answers |
| `Rejected` | it fails OCPI's own checks | fixes it and re-sends |

A disputed record is deliberately kept out of the ledger: it has not been
settled.

## OICP 2.3 via Hubject: the CDR carries no money

OICP is hub-and-spoke: every partner talks only to Hubject, over mutual TLS. The
translation barely changes, except for one fact: **an OICP charge detail record
has no cost field** — no `total_cost`, no price, no breakdown. It carries the
session's four timestamps, register readings, `ConsumedEnergy`, identification,
signed meter values and a `PartnerProductID`; the amount is settled against a
pricing product agreed out of band.

```rust
use emob_roam::oicp::cdr::{check_conserves, to_oicp};

let crossing = to_oicp(&cdr, &partner, &context)?;
assert_eq!(check_conserves(&crossing.value)?, kwh("18.000"));
// the €8.82 did not cross, and the account says so on every record:
// "/PartnerProductID: this record priced at 8.82 EUR on the issuing side and
//  OICP carries no cost field of any kind…"
```

The price travels separately as a `PricingProductDataRecord`
(`emob_roam::oicp::pricing::to_oicp_product`), which has **one** base price per
reference unit, a few named extras, no tiers and no tax. An energy price beside a
charging-time price, or a kWh tier, cannot be expressed and is refused by name.

Differences from OCPI:

- **Discharge** is refused on both: `ConsumedEnergy` has no sign.
- **AutoCharge** is a note on OCPI (whose `AUTH_REQUEST` names neither it nor
  Plug & Charge) but a refusal on OICP, whose `PlugAndChargeIdentification`
  *names* ISO 15118 and would assert a contract certificate that was never
  presented.
- OICP has **four timestamps** to OCPI's two, so the minutes a car sits connected
  before charging begins are stated rather than inferred.

## What is tested end to end

- One genuinely signed session settles at the **same money** over self-roaming,
  OCPI 2.3.0 and OCPI 2.2.1, the signed records arriving verbatim and
  re-verifying against the receiver's registry.
- The same session goes out over OICP to `oicp-kit`'s `MockHubject` — an
  in-process broker that validates records like the live one — with energy and
  evidence intact.
- The tariff reads identically to the partner, the driver at the charge point and
  the national access point — see
  [Tariffs](@/docs/pricing.md#one-tariff-three-audiences-ocpp-ocpi-datex-ii).
- **A push agrees with its URL.** A session PUT whose body is another session,
  and a patch to a card or a session that renames it or moves it to another
  party, are answered `2001` and change nothing.
- **Parties stay apart.** One estate runs with two partners, each an eMSP and a
  CPO, a hub that declares only the first, two stations, two customers and an
  agent delegated over the first party. Every credential that is not the second
  party's — a partner's or hub's token, a Token A, a station's password, a
  customer session, a receipt or invoice link, an operator or service token
  used as a partner's, the agent — tries the second party's cards, sessions,
  records, commands, reservations and registration, and is refused. A record
  of another party gets the same answer as one that does not exist. Afterwards
  the second party's objects are unchanged. The test fails when a credential
  kind, a resource family or a capability is added without a row or a stated
  reason it cannot be reached (`services/csmsd/tests/parties_stay_apart.rs`).

**Related:** [Sessions and settlement](@/docs/settlement.md) ·
[Tariffs](@/docs/pricing.md) · [Eichrecht](@/docs/eichrecht.md) ·
[Glossary](@/docs/glossary.md)
