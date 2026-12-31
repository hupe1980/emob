# Changelog

All notable changes to this workspace. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) — before 1.0 the minor version is the
breaking one. Every publishable crate carries the one workspace version.

## [Unreleased]

## [0.20.1] - 2026-12-31

### Changed

- ocpp-kit 0.16. `emob_sim::TwoWay` signs through the kit's own wallbox.

### Fixed

- `csmsd` reads which connection a station is on from the connection table, not from events it could miss under load. A § 14a limit is put back on the right connection.

## [0.20.0] - 2026-12-31

**Before you update:** start on empty journals; they are not migrated. Then change the estate file: name your identity provider in `[staff]`, remove `[[operators]]`, and give each `[[agents]]` entry a client. `cargo xtask check estate.toml` names every key that is wrong.

### Added

- **Agents do the work.** `agentd` runs five: they recover faulted stations, group refused sessions by cause, check tariffs and duties, and prepare the cancellation of a corrected invoice. Heute shows what they did and what they leave to a person, and a writer can pause one. [Agents](https://hupe1980.github.io/emob/docs/agents/)
- **`sited` steers a site under § 14a EnWG.** It takes the limit from the control box over EEBUS, shares it among the stations on OCPP 1.6, 2.0.1 and 2.1, and keeps the evidence, which the desk exports as CSV `[BK6-22-300 Ziff. 7]`. New: `[[sites]]`, `sited identity` and **Netzsteuerung** in the desk. [Smart charging](https://hupe1980.github.io/emob/docs/smart-charging/)
- **Staff and agents sign in at your identity provider**, as customers do: PKCE `[RFC 7636]`, Back-Channel Logout, and short-lived access tokens `[RFC 9068]` that every daemon checks itself. [Sign-in](https://hupe1980.github.io/emob/docs/sign-in/)
- **The THG quota.** The desk shows an obligation year per charge point and vehicle, records the declaration, makes the file for the Umweltbundesamt's form, keeps what was filed `[38k §6, §7]` and reminds before each deadline. `register` on a station names its entry at the Bundesnetzagentur; `[quota]` takes newer emission values.
- **Cars feed energy back** at a `[[feed_back]]` site on OCPP 2.1, on a plan from the desk or the site's own system. The discharge is a signed record of its own, and the driver is paid per kWh where the site has an approved metering concept and `[billing] feed_back_vat` is stated. The desk nets each month under MiSpeL `[MiSpeL A1]`. [Bidirectional charging](https://hupe1980.github.io/emob/docs/bidirectional/)
- **Cancel a partner invoice** at the desk, with or without a new one: reason, preview, confirm `[UStDV §31(5)]`. A record that corrects an invoiced one appears in Heute as a proposal.
- **Station certificates.** `csmsd` signs what a station asks for with `SignCertificate` `[OCPP 2.0.1 Part 2 §A02]`, with the CA in `[csms.station_ca]`. Heute lists certificates that expire within 30 days or use P-256; `[csms] p384_only` refuses P-256.
- `billd` closes every ended partner month that is still open, and bills late records on one supplementary invoice per calendar month.
- `billd` hands partner invoices and cancellations to the account system; `[[partners]] account_system` names the account and contract.
- `emob_tariff::check_at` checks a tariff for the country it is offered in: `[PAngV §14(2)]` applies in Germany alone.
- The obligation calendar has EN IEC 61851-1 for private Mode 2 points from 2027 `[DA-656 Anh. 2.1.3]`.
- The event `de.emob.session.refused`, and the fault code in `de.emob.point.changed`.
- `cargo xtask idp` runs a local identity provider; `just dev` starts it for the example estate. `emob subject <issuer> <sub>` prints the name a person has in the journals.
- The desk's `/mcp` says where a client gets its token `[RFC 9728]`, and its single-key shortcuts can be switched off `[WCAG 2.2 SC 2.1.4]`.

### Changed

Breaking, for operators:

- **Staff:** `[[operators]]`, `EMOB_OPERATOR_TOKEN`, `EMOB_DESK_READ_TOKEN` and HTTP Basic at the desk are gone. Fill in `[staff]`, `[staff.sign_in]`, `[staff.roles]` and `[desk] public_url`, and set `EMOB_DESK_CLIENT_SECRET`. Journals and events name a person by a digest of `iss` and `sub`.
- **Agents:** in `[[agents]]`, `client_id` replaces `token_env` and `signing_key_env` replaces `key_file`; `public_key` is base64, not hex. Every command and proposal needs an `Idempotency-Key` and the agent's own signature `[RFC 9421]`; `agentd keys` prints the public keys. Remove `[csms] agent_store`; `[csms] agent_interventions_per_hour` (20) is new.
- **`agentd`:** it calls the services, so set `[services] agentd` and a `client_secret_env` for each agent it runs. `[agentd] review_minutes` is new.
- **`sited`:** it needs a `[[sites]]` entry, that site's token and `SITED_SIGNING_KEY`. Remove `SITED_FAILSAFE_KW`; the entry's `failsafe_kw` replaces it. In Compose it starts with `--profile site`.
- **Time zone:** billing months, invoice dates and number years follow `[billing] time_zone` (default Europe/Berlin), not UTC.
- **Tariffs:** `csmsd` refuses an ad-hoc tariff a point may not offer: a session or minute fee at 50 kW and above `[AFIR Art. 5(4)]`, or no price per kWh `[PAngV §14(2)]`.
- **Payments:** `billd` collects nothing. The account system does.
- **Cards:** `empd` refuses `resume` on an agreement that is not suspended, and any change to an ended one. The credit limit, the price quote and monthly fees per contract are gone.
- **Closing again:** a retail month closed again keeps its credits. A credit without its line holds the close with `credit_not_carried`.
- **Roaming:** `roamd` refuses a replacement of a CDR the partner accepted, and `reach_back_allow` opens only the hosts it names.
- **Witness:** `cargo xtask witness` reads with `EMOB_SERVICE_TOKEN`.

Breaking, for users of the crates:

- `emob-billing`: functions that date something take the time zone; `payment::instruct`, `Collection`, `Creditor` and `Mandate` are gone.
- `emob-eebus`, `emob-ocpp`: use `StationLimit` for `Watchdog`, `Setpoint` and `to_charging_profiles`. `emob-eebus` has no feature `serde`.
- `emob-ocpp`: `kit::activity_from` takes ocpp-kit's `ChargingState` and answers an `Option`, as `TransactionEvent::activity` does.
- `emob-roam`: `ocpi::reconciliation` and `NoInvoicedRecords` are gone.
- `emob-session`: `mispel` has no Pauschaloption: `pauschal_year`, `Choice` and `Refusal::NoStateAid` are gone, and `governed` takes no option.
- `emob-service`: the features `serde`, `oidc` and `webhook-client` are always on; Cedar policies with the feature `policy` and `ui::operator_page` are gone. `Journal` has `append_all`.
- `emob-thg`: new API around `Point`, `Withdrawals`, `EmissionValues` and `VehicleClaimBuilder`, in place of `estimate` and `factors`' emission bases. `RenewableSource` tells onshore from offshore wind.

Other changes:

- A § 14a limit goes to the station as `ChargingStationMaxProfile`; a CSMS may not send `ChargingStationExternalConstraints` `[OCPP 2.1 Part 2 K01.FR.22]`.
- A station counts as offline after two missed heartbeats, not one.
- An OCPP 2.x session that starts with the cable only plugged in counts as parked from its first event.
- Ten thousand stations are seeded in one second, not ninety.
- `just dev-ca` mints P-384 certificates and a station CA.
- Dependencies: ocpp-kit 0.15, ocmf 0.3, oicp-kit 0.3, datex2 0.4, eebus 0.22, en16931 0.16, metering 0.42, factlog 0.9.

### Fixed

- **An OCPP 2.x message without `chargingState` was read as charging**, so a meter value during a pause billed the rest of the pause by the minute. The session goes on doing what it did.
- **A CDR a partner answered with `5xx`, `408`, `429` or an OCPI `3xxx` was taken for refused.** It stays owed and is sent again.
- **An invoice the recipient accepted stayed out of the books after a crash.** It is booked at the next start or delivery round.
- Metering: energy no longer moves into idle time when a station reports two states within a second, a tariff boundary within the first second is met, and milliseconds in OCMF times are kept.
- Metering: a reading in another unit in the middle of a session is refused.
- Stations: an OCPP 1.6 charge that starts in the second the last one ended is a new transaction, and a message repeated after a restart is counted once.
- Stations: an OCPP 1.6 status without a timestamp counts, once the station was asked on a quiet connection.
- Stations: changing one cannot take another's EVSE. Retiring one ends its connection and closes its open charge, and a new password ends the old connection.
- Stations: a point that a grid limit holds at zero is told so.
- Roaming: one partner that hangs no longer delays the others, no status goes back to an older state, and a session still owed survives a restart.
- Roaming: `roamd` answers `503` when its journal does not take a delivery, so `csmsd` sends it again.
- National access point: coordinates keep six decimals, and a price with a fraction of a cent leaves out that price alone.
- `emob-thg` counted the obligation year in UTC. It is German time.
- The success rate never rounds a failure up to 100 %.
- Portal: sign-out no longer clears the cookies of every site under the operator's domain.
- Desk: the erasure review could show the wrong person, and an old confirmation could be sent again.
- Desk: Escape no longer discards a one-time password or a filled form, a colleague's note no longer empties the one being written, and links to a section and the station search follow the address.
- Compose: `poid` is read on its own port, and the desk accepts changes from its published address.

### Removed

- `billd`: `Books::rebill`, `trial_balance` and `balance_of`. `roamd`: `Roamd::receive`, `prepare_for_broker`, `settle`, `credit` and `requiring_signed_data`. `csmsd`: the `Provisioning` type. `tariffd`: the confirmation of a published version.

### Security

- Every address a partner names passes the reach-back guard, not only at registration. The partner is told which step failed, never what was fetched.
- The estate file holds no staff or agent token. Staff, agents and customers have different audiences, and a token for one opens nothing of another.
- The driver behind a received record is personal data in `billd` and is erased when its retention ends.
- A station gets no certificate in another station's name, and at most ten a day.

## [0.19.1] - 2026-12-25

### Changed

- **A number in a partner's OCPI message is at most 10^14**; anything larger is refused with `2001`, naming the field. `roamd`'s own check for numbers no decimal holds is gone.
- Dependencies: ocpi-kit 0.13.0.

### Fixed

- **A card refused after the car was plugged in left the OCPP 2.x transaction open for good**, and the station busy for remote starts and agents. The refusal now closes the transaction, also for one already stuck: the journal is replayed at start.

## [0.19.0] - 2026-12-25

### Added

- **A new operator desk**, in React: workspaces in one rail, commands and search on `Ctrl`/`⌘ K`, keyboard lists, light and dark, German and English in place, and every review in a dialogue that names its effect. `deskd` serves it from one binary, over a typed `/api`.
- **An account system takes the money side.** `billd` hands every closed retail month to the system named in `[account_system]`: the payer as `account-holder@1`, then one `rated-charge@1` line per charge and fee, each at its agreed gross. A credit is a negative line that names the original. The account system writes the bill, takes the payment and keeps the balance; its delivery changes and paid states come back over its feed. Heute's **Handovers** shows what is owed, taken or refused, and a finance clerk sends one again. `emob accounts import` writes the opening balances and refuses a file that does not balance.
- **Customers sign in at your identity provider** (`[portal.sign_in]`): authorization code with PKCE `[RFC 7636]`, tokens kept on the server, sign-out at the provider and Back-Channel Logout `[OIDC BCL 1.0 §2.8]`. `empd` and `billd` check the provider's access token themselves `[RFC 9068 §4]`. A first grant comes from a one-time invitation code. [Customer sign-in](https://hupe1980.github.io/emob/docs/sign-in/)
- **OCPI 2.2.1 and 2.1.1 in both directions**, beside 2.3.0. A partner is served and called in the version it registered. A CDR is written in that version when it is sent, and the journal holds the body's digest and what the version could not carry before the bytes leave. A 2.1.1 partner reads sessions and CDRs with the published Location.
- **A card uid two partners hold** is settled by asking each of them in real time: exactly one `ALLOWED` charges, anything else is refused. The session names the partner that allowed it, and Heute lists the collision.
- **Agents on stations** (`[[agents]]`): `reset`, `unlock_connector` and `trigger_message` through a gate in `csmsd`, never while a transaction runs, each call signed and journalled with agent, case and outcome. [Agents](https://hupe1980.github.io/emob/docs/agents/)
- Partner `roles` in the estate file: a partner can be a CPO only. OCPI 2.1.1 needs it, because one 2.1.1 connection carries one role each way.
- Hostile partners push in all three OCPI versions; `emobtest ocpi cpo` and `emsp` take `--version`.
- `cargo xtask` guards: `check-tree` (what a release may not link), `check-edge` (only `roamd` names an OCPI version), `check-words` (what is gone stays gone).

### Changed

- **Breaking**: journals are not migrated. Start 0.19 on empty journals.
- **Breaking** (`roamd`): OCPI modules live under `/ocpi/<version>/`, for example `/ocpi/2.3.0/`; `/ocpi/versions` lists them. A CPO partner on 2.1.1 reads `/ocpi/emsp/versions`. Every partner registers again.
- **Breaking** (`roamd`): `POST /v1/roamd/authorize` needs `within_ms`, the time left for an answer.
- **Breaking** (`de.emob.cdr.received`): `stated_net` is required, and `stated_gross` is there only when the partner's record states a tax. An OCPI 2.1.1 total was read as gross before.
- **Breaking** (`billd`): the credit bodies of `/v1/billd/adjustment/*` and `/v1/billd/withdrawal/*` name account, period and line.
- **Breaking** (`portald`): the customer cookie is `SameSite=Lax`, so the return from the identity provider arrives signed in.
- **Breaking** (`emob-roam`): `Outbound`, `for_partner`, `OcpiVersion` and `Partner::version` are gone; `to_ocpi` writes 2.3.0 and `roamd` translates. `Inbound::stated_total` is `stated_net` and `stated_gross`.
- **Breaking** (`deskd`): the desk needs JavaScript, and its forms are JSON under `/api`.
- **Breaking** (`emob-service`): `ui::page_with` takes no navigation, `ui::page_with_navigation` and `ui::script` are gone, and pages allow no Trusted Types policy.
- `[[retail_accounts]]` takes `language`, `delivery` and `consented_on` `[UStG §14(1)]`.
- Dependencies: ocpi-kit 0.12.2, jsonwebtoken 12.

### Removed

- **Breaking**: the daemon that kept receivables, bank import, allocations and offsets, with its routes and pages. Ad-hoc payments and roaming settlement stay in emob.
- **Breaking**: the retail invoice `billd` rendered, with `GET /v1/billd/receivables`, `POST /v1/billd/customer/balance-basis`, `/customer/document` and `/retail/document`.
- **Breaking**: `[[portal_users]]`, the customer access key, and `POST /v1/empd/customer/login` and `/logout`. `[portal.sign_in]` replaces them.

### Fixed

- A CDR refused because the partner had just rotated its token, or registered anew, was closed as refused. It stays owed.
- A partner that takes its token only without Base64 kept working through registration and failed on every call after it.
- A partner that gave up its eMSP role kept the cards it had handed over.
- A whole number larger than a decimal holds, in a partner's patch or a push in an older OCPI version, broke the request without an answer. `roamd` refuses it with status 2001.

## [0.18.0] - 2026-12-19

### Added

- Every answer carries the stack's baseline headers (all-platforms requirements 62–65) from one layer in `emob_service::serve`: `nosniff`, `Referrer-Policy`, `Cross-Origin-Opener-Policy`, a deny-all `Permissions-Policy`, HSTS on an https public URL `[RFC 6797]`, `no-store` on credentialed requests, `Retry-After` on 429 and 503.
- Pages run scripts only with a per-answer nonce, `'strict-dynamic'` and Trusted Types.
- A cross-site write (`Sec-Fetch-Site`, `Origin`) is refused with 403 problem+json before its handler runs.
- `portald` ends every page in a legal footer (`[portal] imprint_url`, `privacy_url`) `[DDG § 5]` and serves `/accessibility` `[BFSG § 14]`.
- Every daemon answers `/.well-known/api-catalog` (RFC 9727), linking its README and OpenAPI document at the release it runs.
- A station's `GET` answers a strong `ETag`; Heute's form sends it, and a save after a colleague's is `409` with the form as typed.
- Hostile stations come from `ocpp-kit`'s generator (umbrella requirement 12): every non-session call is generated, every field break is the kit's, and `csmsd` must refuse a broken frame with exactly the kit's error code. Every station action of 1.6, 2.0.1 and 2.1 is also sent alone, valid and broken.

### Changed

- **Breaking** (`csmsd`): `PUT /v1/csmsd/stations/{identity}` needs `If-Match` with the station's `ETag`: `428` without it, `412` when stale, nothing recorded `[RFC 6585 § 3]`. `Csmsd::update` takes the expected version.
- **Breaking** (`csmsd`): a settled record's `gap` is a list of inclusive `seqNo` ranges (`[[3, 5]]`), in the outcome and the journal.
- **Breaking** (`portald`): the session cookie is `__Host-emob_customer`; signing out answers `Clear-Site-Data`.
- **Breaking** (`emob-service`): `Server::disclosing` takes the `[security]` section alone; `Server::public` names the public URL.
- Dependencies: ocpp-kit 0.13, ocpi-kit 0.11, cloudevents-kit 0.3. `roamd` drops its Commands path rewrite; hostile partners also push generated OCPI objects.
- `just ui-check` fails on any CSP or Trusted Types violation.
- Heute's station form is English on the English page.

### Fixed

- **Security** (`csmsd`): a `TransactionEvent` with `seqNo` near `i32::MAX` held a handler for minutes and could allocate gigabytes. Found by the generated hostile stations; fixed in ocpp-kit 0.13.
- `csmsd` counted a lost `seqNo` again with every later event, and kept a gap a retry had filled.
- `POST …/password` no longer writes back a station record changed meanwhile (`409`).
- The site underlines links in running text (WCAG 1.4.1).
- A map's legend icons were stretched to the width of the legend, so Heute's station map scrolled sideways at 320 px.
- `cargo xtask` tests could share a scratch directory and fail with "File exists".

## [0.17.0] - 2026-12-18

### Added

- `csmsd` feeders: a `[[feeders]]` entry is a grid rating over a set of stations. Every remote start on one is admitted at what is free, up to the EVSE's rating, after a random delay drawn from the feeder, the station and the start (`emob_smart::Feeder`; 600 s by default, at most 1800 s). The start's `TxProfile` carries both: a leading 0 W period on OCPP 1.6 and 2.0.1, `randomizedDelay` on 2.1 (`emob_ocpp::StartProfile`). A start below the 6 A floor is refused with `409`, naming the feeder and what is free. A simulation of 100 cars on a 400 kVA feeder keeps the night under the rating, at most two starts in any second.
- A station's `Rejected` to a start carries its `reasonCode` back to the partner, for example `InvalidProfile` `[OCPP 2.0.1 F01.FR.26]`; [OCPP conformance](https://hupe1980.github.io/emob/docs/ocpp-conformance/) lists the OCPP 2.0.1 CSMS test cases (OCA Part 6, Edition 4) beside 1.6's.
- `security.txt` as RFC 9116 means it (all-platforms requirement 61). `emob security-txt` drafts the file from the estate's new `[security]` section, with a `Canonical` per public URL, for the operator to sign with `gpg --clearsign`. `csmsd`, `billd` and `portald`, the daemons the internet reaches, serve the signed file named by `[security] file` as written, and redirect `/security.txt` to it; `deskd`, the internal desk, serves none. They read the file on every request, so a renewed file is served without a restart. They check it at start and in `/readyz`: it needs a `Contact`, an `Expires` under a year ahead and a `Canonical` naming the daemon. `/readyz` warns 30 days before `Expires`, and after it the file is still served, since a stale contact beats none. A file that fails, or is missing, is answered 404, and `/readyz` says why. None of it makes a daemon unready.
- `services/csmsd/tests/parties_stay_apart.rs`: every credential kind against every resource family of another party, in one estate.
- `CLA.md`: contributions are licensed under the Platform Contributor License Agreement.
- Hostile stations and partners: `emob-sim::hostile` writes seeded OCPP 1.6, 2.0.1 and 2.1 sequences and OCPI pushes, then mutates their fields and their order. `csmsd` and `roamd` run them and are checked after each one: nothing panics, every call is answered, an ended transaction never reopens, no signed reading is billed twice, and a session only moves forward. `just fuzz 60` runs it locally; CI runs a fixed seed and a fresh one for a minute each, four minutes in all. A failing sequence is committed under `tests/hostile/` and replayed by every `cargo test`.
- The stack design: every page loads the umbrella's `stack.css` and `icons.svg`, copied unchanged and served ahead of `ui.css`, which keeps only emob's own rules on stack tokens. A status shows as word, icon and tint, through one helper. `/ui/gallery` shows every shared part in light and dark. `cargo xtask lint-ui` refuses a raw colour, duration or font size, an inline `style=` and a literal `aria-label`. `just ui-check` runs axe-core over every page and the galleries in CI.

### Changed

- **Breaking** (`csmsd`): `POST /v1/csmsd/stations/{identity}/start` answers `{"status", "reason_code"}`, what the station said. The journal gains `admitted` and `released`.
- **Breaking** (`xtask`): `check-conformance` keeps one table per OCA list: the markers are `<!-- oca-1.6:begin -->` and `<!-- oca-2.0.1:begin -->`.
- The Hubject open Plug & Charge test asserts what Hubject's published provisioning certificate is: its chain is genuine, and provisioning is refused because it carries `keyEncipherment` where ISO 15118-2 Annex F requires `keyAgreement`. The fixture PKI's ISO 15118-2 leaves now carry `keyAgreement`.
- Dependencies: ocpp-kit 0.11, ocpi-kit 0.10, iso15118 0.12, eebus 0.19, en16931 and en16931-formats 0.14, factlog 0.7, agentplane 0.66, standardwebhooks 1.4.2, rustls 0.23.49. Station TLS runs on `aws-lc-rs` and prefers the post-quantum hybrid `X25519MLKEM768`. A non-conforming WebSocket upgrade is refused before OCPP.

### Fixed

- `roamd` answered a partner's `START_SESSION` `ACCEPTED` when `csmsd`'s answer carried no status, and kept a card pre-authorised after a start that failed or was rejected. Only a station's `Accepted` now does either.
- `roamd` let one partner reuse another's reservation id or authorisation reference and take over its hold. It is now `REJECTED`.
- `roamd` accepted a token or session patch that renamed the record or moved it to another party, overwriting another record. It is now answered `2001`.
- `csmsd` answered a 2.0.1 or 2.1 `MeterValues` sent outside a transaction with `NotSupported`; it now answers it, as 1.6 does.
- `roamd` stored a partner's session going backwards, from `COMPLETED` to `ACTIVE`, so a finished charge showed as running. A `COMPLETED` or `INVALID` session is final, and a started one does not return to `PENDING` or `RESERVATION`: such a push is answered `2001`.
- `roamd` answered 404 at the Commands Receiver URL its own version details advertise (`/ocpi/receiver/commands/…`; ocpi-kit mounts it at `/ocpi/commands/…`). A partner following the document could not start, stop or reserve. Both paths now answer.
- [Architecture](https://hupe1980.github.io/emob/docs/architecture/) named seven libraries at versions emob no longer requires (eebus 0.16 where it requires 0.19). `cargo xtask check-docs` now holds every library version a page states to `Cargo.toml`.

## [0.16.0] - 2026-12-12

### Added

- [OCPP conformance](https://hupe1980.github.io/emob/docs/ocpp-conformance/): the Open Charge Alliance OCPP 1.6 Central System test cases emob's own tests exercise, each linked to its test. `cargo xtask check-conformance` keeps the table equal to the `// OCA TC_…_CSMS` markers and refuses an ID the OCA's list does not hold.
- `emobtest`'s fake CPO authorizes in real time and pushes a CDR whose signed values come from a partner meter in `[[meter_keys]]`. The estate run closes the month with the roamed line billed at the retail price beside the partner's claim.

### Changed

- **Breaking** (`billd`): `Books::receive_roamed` takes the partner's signed values. `de.emob.cdr.received` carries `signed_values`: the partner's signed values that verified against `[[meter_keys]]`. `billd` keeps them as personal data, and the portal history shows a charge at a partner's point with them to the driver whose contract and agreement it was billed under.

### Fixed

- The desk's AFIR card reflows at 320 px: it lists its three duties instead of a table that scrolled sideways.

## [0.15.0] - 2026-12-12

### Added

- The desk's station page shows AFIR 2027 in operation: settled card payments `[AFIR Art. 5(1)]` and Plug & Charge contracts per ISO 15118 generation `[DA-656 Anh. 2.1.2]`, with count, first and last, or "never shown". The station JSON carries it as `afir`.
- `csmsd` journals an accepted contract's generation outside the driver's answer, so erasure keeps the point's evidence.
- `empd` reads `lifts` on an `order@1` resume item: it lifts the suspension that order and item placed, and refuses any other with `order.refused`.

### Changed

- **Breaking:** `emob-events` reads every event with `cloudevents-kit` 0.2 before its typed view. `Refusal::Version` and `Refusal::Missing` become `Refusal::CloudEvent`, with the kit's stable `code()`. `envelope::trace` is removed: a non-W3C `traceparent` is dropped on reading, and a later version is accepted.
- **Breaking:** role-contract `dataschema`s carry no fragment (Open Utility Stack D-025): the erasure answer is `urn:open-utility-stack:erasure:1:confirmation`, an order request `urn:open-utility-stack:order:1:request`. A `[[senders]]` entry names the new URN. The contracts are re-vendored at open-utility-stack `3c0fcb3`.
- Dependencies: metering 0.36, cloudevents-kit 0.2, p521 0.14.1 and ecdsa 0.17.1 (RUSTSEC-2026-0662), serde 1.0.230 (1.0.229 was yanked).

## [0.14.0] - 2026-12-08

### Added

- `agentd`'s compliance sweep names the day each meter's Eichfrist lapses inside the horizon, and the `[MessEG §38]` deadline before it for meters with no timely application.
- `ChargePointProfile::eichfrist()` returns the span and why it starts and ends where it does; `verification_expires_on`, `verification_application_due_on` and `verification_lapses_on` read it.

### Changed

- **Breaking:** emob-core takes the Eichfrist from `metering` 0.34 (Anlage 7 Nr. 6.7) and keeps no copy. `MeteringPosture::last_verified_on` and `verification_period_years` are replaced by `reverification` (a late one starts at the previous end, `[MessEV §34(1) S. 3]`), `approval_period_years`, `extended_until` (`[MessEV §35]`), `ended_early_on` (`[MessEG §37(2)]`) and `application` (`[MessEG §38]`). Facts the rule refuses fail `eichrecht-verification-period`.

### Fixed

- `emob-events` reads `dataregulation` as a comma-delimited list, as the CloudEvents data classification extension defines it: `GDPR,ISO-27001` is personal data instead of a refusal.

## [0.13.0] - 2026-12-06

### Changed

- **Breaking:** the `emob-events` catalogue lists only types whose schema emob publishes. The four Open Utility Stack role events (`de.emob.customer.erased`, `de.emob.erasure.answered`, `de.emob.order.changed`, `de.emob.agreement.changed`) are declared by `empd` in `empd::roles`, through the new `EventType::role`, which rejects at compile time a type outside `de.emob.`, a non-URN `dataschema`, or personal data below `confidential`. Their modules, the role-contract URN constants and their `ALL` entries are removed. The wire is unchanged.
- **Breaking:** `emob-service` names no role contract. Feature and module `contracts` are now `dataschema` (emob's own schemas, plus `validator_among` for bundled contracts). `estate::senders`, `Sending` and `RECEIVED` moved to `empd::roles`; `estate::plain_personal` takes every type the estate sends.
- **Breaking:** an id refusal says what and where, and never repeats the id. `IdError::BadSeparators { raw }` is now `BadSeparator { kind, position }`; new `SeparatorLayout` and `EmptyOutlet`; `NotConvertibleToDin` carries no instance.
- Every daemon refuses a `[[subscribers]]` pattern that can be known to admit nothing. `empd`, `cargo xtask check` and `cargo xtask subscribers test` also refuse a misspelt role event (`estate::check_types`).
- Dependencies: ocpi-kit 0.9, oicp-kit 0.2.

### Fixed

- `EvseId::parse` follows the ISO 15118-2 pattern as written: `N*LTNM*E1`, `NLTNM**E1` and `DEAB7E***` no longer parse, and the outlet's 30 characters count the `*`.
- `Emaid::parse` refuses a contract id that mixes `-` and `*`, and reports a stray separator where it stands rather than as a wrong length.
- emob-core, ocpi-kit and oicp-kit give one verdict on every EVSE id, tested in `emob-roam` (`the_same_id.rs`).

## [0.12.1] - 2026-12-06

### Fixed

- The desk's links to the month report, to a point in the month's table and to refused sessions meet the 24 px target size (WCAG 2.2 2.5.8), and the public month pages have a banner landmark. The accessibility gate now covers the month report and the published-months index.

## [0.12.0] - 2026-12-06

### Added

- A monthly charging success report. `emob_session::reliability` computes one local month from the daily tally, with UTC bounds that survive a clock change and a disclosure-safe public projection (cells below five withheld with whatever reveals them). The desk shows it at `/reliability`; an operator with write access publishes a closed month once, and `csmsd` serves the recorded JSON and HTML at `/reliability`.
- `csmsd` answers OCPP 2.x `GetCertificateStatus` with the OCSP response, relayed only to the responders a `[[csms.plug_and_charge]]` pool names under `ocsp`. It follows no redirect, and returns only a `successful` response that fits `ocspResult`; anything else is `Failed` with a reason code.

### Changed

- `[[csms.plug_and_charge]]` takes an optional `ocsp` list of responder URLs.
- Dependencies: iso15118 0.10, ocpi-kit 0.8.

## [0.11.0] - 2026-12-06

### Added

- `csmsd` takes card payment at the station `[AFIR Art. 5(1)]`: an OCPP 2.x start with a `DirectPayment` or `NoAuthorization` token is ad hoc and asks no provider. OCPP 2.1 `NotifySettlement` is journalled once per PSP reference and answered with the receipt link, and the receipt shows what the card paid beside the total.
- `csmsd` verifies ISO 15118-20 and -2 Plug & Charge contracts in `Authorize` against `[[csms.plug_and_charge]]` pools `[DA-656 Anh. 2.1.2]`; the eMAID must be the token, and a refusal names its `certificateStatus` without asking a provider. An accepted contract makes the session Plug & Charge and journals its pool, generation, root and expiry.
- New crate `emob-events`: the `de.emob.*` catalogue, payload types and envelope, for receivers as well as the daemons. No dependencies and no `std` by default; `serde` adds the payloads, `envelope` the emitter and `open_as`.
- `emob-service` is published again on the workspace version, with a [service guide](https://hupe1980.github.io/emob/docs/service-sdk/) and a `heartbeat` example of a service with the daemons' probes, journal and shutdown. Its 0.3.0–0.8.0 releases were an earlier, smaller cut.

### Changed

- **Breaking:** the catalogue (`emob_service::events`), the envelope (`CloudEvent`, `Cause`, `Refusal`, `open`, `open_as`) and `Actor` moved to `emob-events` (`emob_events::…`, `emob_events::envelope::…`). `emob_service::cloudevent` keeps the deployment's `Emitter`, `trace::current` and `open_cdr`, and `emob_service::Actor` remains.
- **Breaking:** `Emitter::event` takes the event's instant, written as `time` in UTC, and `CloudEvent::at` is gone. Every event now carries `time`, including `de.emob.invoice.issued` (the invoice's issue date).
- **Breaking:** `EventType` is `#[non_exhaustive]`, so only the catalogue defines one, and `dataschema` is a `&'static str` field instead of a method.
- **Breaking:** `open_as` refuses an event of another `type` under the same schema, and one without `time` or `partitionkey`.
- **Breaking:** `Emaid::parse` refuses a separated contract id whose separators are not at the section boundaries (`IdError::BadSeparators`); a provider's own scheme such as `loyalty-9931` is not an eMAID.
- `emob-roam` routes a contract by `emob_core::Emaid` alone, so an id with a wrong check digit or misplaced separators is not routed by its prefix.
- `config::load` ignores an environment variable that names no field even when the settings deny unknown fields, so `<DAEMON>_HTTP_BIND` no longer stops a strict daemon from starting. A typo in the file is still refused.
- Dependencies: doubleentry 0.11, en16931 and en16931-formats 0.13, agentplane 0.62, factlog 0.4.1.

### Fixed

- `csmsd` no longer refuses a start whose token is a payment reference (`DirectPayment`, `NoAuthorization`) by asking the provider about it.
- `csmsd` no longer answers `NotifySettlement`, `Get15118EVCertificate` and `GetCertificateStatus` with a `CALLERROR`: the first is handled, the other two answer `Failed` with a reason.

### Upgrading

- Event receivers: depend on `emob-events` (feature `envelope`) and import `emob_events::…` and `emob_events::envelope::…` where `emob_service::events` and `emob_service::cloudevent` were. Pass the instant to `Emitter::event`.
- Plug & Charge: name each ecosystem's roots in `[[csms.plug_and_charge]]`; without a pool, a forwarded contract certificate is refused.
- An eMSP whose own contract ids contain a hyphen inside a section (`loyalty-9931`) routes by `Partner::issuing`, not by prefix.

## [0.10.0] - 2026-12-04

### Added

- **Hot standby for `csmsd`.** With `[journal] store = "s3://…"` (or `file://…`) the writer holds a lease, renewed every `lease_seconds / 3`. A standby binds no port until the lease lapses, then takes over; a deposed writer exits with status 75.
- **Personal data kept apart in journals.** A field that names a person is sealed in the journal's spool with its subject and retention date. Erasure or the retention sweep deletes the value and journals the deletion; the fact chain stays verifiable. Retail invoices and credits are kept for eight years.
- **Probes, metrics and traces.** Every daemon serves `/livez`, `/readyz` and `/metrics` (Prometheus, prefix `emob_`, labelled by route template) on its operations port: `<DAEMON>_OPS_BIND`, else `EMOB_OPS_BIND`, else the public port + 100 (8180 in the image). With `OTEL_EXPORTER_OTLP_ENDPOINT` set, traces go out over OTLP/HTTP; an incoming `traceparent` is continued.
- **Orders.** A `[[senders]]` entry may post `order@1` to `POST /v1/empd/orders`. Each `client_reference` is accepted once with the same body; an order fulfils, suspends or ends an agreement, and its outcome goes back as `de.emob.order.changed`. Agreement and card changes are announced as `de.emob.agreement.changed` (`product-lifecycle@1`) and `de.emob.card.changed`. The desk lists orders waiting for a card; enrolling a card fulfils the order.
- **OCPI as eMSP.** `roamd` serves a CPO partner the provider's tokens and real-time authorisation (from `empd`, 20 a second per partner) and takes its sessions (`GET /v1/roamd/sessions`). A partner with `register = { versions, token_env }` is registered at start, with backoff; `GET /v1/roamd/registrations` shows the last attempt. Version details that leave the partner's origin or use `http` are refused before Token B is sent.
- **Charging at a partner CPO under an emob agreement.** `[[external_points]]` names the point and the partner's ad-hoc tariff; the plan's fees are added. The partner's authorisation gets a 36-character reference to echo. `roamd` verifies the CDR's signed values against `[[meter_keys]]` and hands it to `billd` as `de.emob.cdr.received`; the month close bills the retail price with the partner's claim beside it. Unverifiable or restated partner records are listed, not billed, and do not hold the month.
- **OCPI as CPO.** A partner eMSP's drivers charge at emob's stations. `roamd` serves Locations (one per site, from the same register as the national access point feed, EVSE status patched within seconds) and Tariffs, holds the partner's cards (Tokens receiver plus an hourly `date_from` pull), sends each session to its card's issuer, lets the partner read back its CDRs, and takes `START_SESSION`, `STOP_SESSION`, `RESERVE_NOW` and `CANCEL_RESERVATION` (at most 10 a minute per partner; results posted only where the reach-back guard allows).
- **Foreign cards at emob's stations.** A card `empd` never issued is asked of `roamd` within `csmsd`'s authorisation timeout: `ALWAYS` from the held list, `ALLOWED` and `ALLOWED_OFFLINE` from the issuer in real time with the list as fallback, `NEVER` from the issuer only.
- `csmsd` emits `de.emob.session.changed` (confidential) and `de.emob.point.changed` (internal), and starts, stops and holds a charge for `roamd` (OCPP `RemoteStartTransaction`, `RequestStartTransaction` and their stops) behind the service token.
- Desk page **More → Roaming partners**: each partner's roles, registration, cards held and last push; re-opens a spent registration without a restart (`POST /v1/roamd/partners/{party}/reopen`).
- `emobtest ocpi cpo` plays a CPO against emob. `emobtest ocpi emsp` plays an eMSP against any CPO, emob or not: registers, checks every location and tariff, pushes cards, starts a charge with `--start`, takes sessions, CDRs and status pushes, and unregisters. `--probe` only reads.
- Release images for `linux/amd64` and `linux/arm64`, each with an SBOM and provenance attestation.
- `AGENTS.md`: how a coding agent works in this repository.

### Changed

- **Breaking:** journals are [factlog](https://crates.io/crates/factlog) v1: each fact is signed and the head is a C2SP signed note. Old journals do not open. `emob_service::journal::Store` replaces `File`, `Memory`, `Sealing` and `Signing`.
- **Breaking:** `/health/live` and `/health/ready` are `/livez` and `/readyz`, on the operations port only. `EMOB_LOG_FORMAT` is `LOG_FORMAT`.
- **Breaking:** every event carries `partitionkey` and `correlationid`, plus `causationid`, `authtype`, `authid` and `traceparent` when it has them (`schemas/events/v1/envelope.json`). `Emitter::event` takes the partition key and a `Cause`.
- **Breaking:** `tarifd` is renamed `tariffd`: binary, image, environment prefix `TARIFFD_`, routes `/v1/tariffd/…`.
- **Breaking:** `Dockerfile`, `compose.yaml` and `docker-bake.hcl` moved to `deploy/`; `emobtest` moved to `tools/emobtest`. `just run` is `just dev`, `just down` is `just demo-down`, and `just up` pulls the released images unless given `--build`.
- **Breaking:** `csmsd`'s address moved from `[desk] csmsd` to `[services] csmsd`; `empd`, `poid`, `deskd` and `roamd` read it there.
- **Breaking:** the authorise answer has a fifth status, `Unknown`, for a card the provider never issued (`schemas/openapi/authorize-answer.json`); a station still hears `Invalid`. `emobtest conformance authorize` expects it.
- **Breaking:** an OCPI CDR location numbers connectors from 1, as OCPP and Locations do, and writes coordinates with five to seven decimals; a register position with more is refused, not rounded.
- `tariffd` checks that each version reaches all three audiences and names the daemon that delivers it, instead of logging "would publish" and reporting every version late.
- ocpi-kit 0.7: command results go out through the kit's typed `post_result` under its URL policy and egress guard; a partner over 20 real-time authorisations a second gets HTTP `429` with `Retry-After`; a registration emob starts grants only the roles the partner declared; redirects to anything but `http`/`https` are refused (RUSTSEC-2026-0592).
- factlog 0.2: the recovery drill learns a copied journal's keys from factlog's `signers()`.
- `order@1`, `product-lifecycle@1` and the common reference schemas are vendored from the Open Utility Stack (`schemas/contracts/SOURCE`).
- `empd` accepts unknown fields in an erasure reference.

### Fixed

- A partner that rejected emob's credentials `POST` and echoed the request had Token A and Token B shown on the desk and written to the log. `roamd` repeats no partner text in a registration or push failure, only the HTTP or OCPI status.
- An OCPI Session's id is the station's transaction id, the `session_id` its CDR carries, so a partner can match the two.
- A record from an OCPP 2.x station with a UUID transaction id could not be sent to a roaming partner (`<station>-<transaction>` exceeds OCPI's 36 characters). Such a record's id is `R` plus 35 hex digits of its SHA-256; shorter ids are unchanged.
- `roamd` kept a consignment whose document could not be built in its queue until a restart. It takes the routing back and refuses the delivery with the reason.
- A daemon on a public port above 65435 took 65535 as its operations port, so two such daemons collided. It now refuses and names `<DAEMON>_OPS_BIND`.
- `just e2e` could not start: the clock-pinned `empd` and `billd` bound their probes to a random port, and the runner looked for tests in the old `emobtest/` directory. A daemon that does not become ready shows its probe answer and log; `EMOB_E2E_ONLY=<pytest -k>` runs one estate test.

### Upgrading

- Start every daemon from an empty journal directory (`var/`): earlier journals do not open.
- Point probes at the operations port (`/livez`, `/readyz`); rename `EMOB_LOG_FORMAT` to `LOG_FORMAT`.
- Rename `tarifd` to `tariffd` in images, routes and environment (`TARIFFD_`).
- Move `csmsd = "…"` from `[desk]` to `[services]`.
- Build images with `-f deploy/Dockerfile` or `just images`; use `just dev` and `just demo-down` in scripts.
- Event consumers: partition by `partitionkey` and follow `correlationid`.
- An eMSP backend that answers `csmsd`'s authorisation returns `Unknown` for a card it never issued.

## [0.9.1] - 2026-11-30

### Added

- `emob` and `emob-verify` are on crates.io: `cargo install emob` gives `emob verify <transparency-file>` and `emob mcp`.
- The `ghcr.io/hupe1980/emob-tools` image runs the estate tools without Rust.

### Changed

- **Breaking:** the estate tools are `cargo xtask demo`, `check`, `witness`, `subscribers test`, `check-feed`, `qr`, `recovery-drill` and `recovery-fixture`. `emob` keeps only `verify` and `mcp`; the `emob` image is that CLI, and `just demo` without Rust runs `emob-tools`.

## [0.9.0] - 2026-11-30

### Added

- Every event carries its `dataschema` and classification from one catalogue; an event of an undeclared type cannot be built. emob's events are `confidential`, `GDPR`, `standard`; an emitter may raise that, never lower it. `billd` and `roamd` refuse a record without it and name the attribute.
- Other platforms can report an erasure. A `[[senders]]` entry posts a signed `erasure@1` to `POST /v1/empd/erasures`; `empd` answers `none-held`, `retained` (invoices and charge records, eight years) or `pending`, due in one month. Pending requests wait on the desk's customer-erasure page, overdue first, and the final answer leaves once a privacy operator confirms. Answers go only to the sender's own subscription, never to `confirm_to`.
- A confirmed portal erasure is announced as `de.emob.customer.erased` (`erasure@1`), naming accounts, agreements and eMAIDs, never the sign-in subject. `empd`'s journalled outbox delivers answers and announcements across restarts.
- Schemas: `schemas/events/v1/` (the envelope and each type's `data`) and `schemas/contracts/erasure@1.schema.json`, vendored from the Open Utility Stack. `emob subscribers test` and `emobtest` cover all four types.
- The desk serves MCP at `/mcp` under the operator's bearer: `find_sessions`, `session`, `faults` and `disputes`, each `"x-mcp": {"level": "read"}`; none writes. Hosts other than `[desk] public_url` and loopback are refused.
- `emob mcp`'s `verify_meter_record` declares level `read`. `emob check` refuses a sender without its own subscription or key, and warns when personal data leaves a public estate over plain `http`.

### Changed

- **Breaking:** the estate requires `[deployment]` (`origin`, `tenant`). Event `source` is `<origin>/tenants/<tenant>/emob/<daemon>` instead of `urn:emob:<daemon>`. Event ids are at most 256 characters.
- **Breaking:** event schemas moved to `schemas/events/v1/` and describe `data`; the envelope has its own schema. The 0.8 schemas are removed.
- `emob-service` is no longer published to crates.io; 0.8.0 stays available.
- The CLI crate is `emob` (`crates/emob`, `cargo run -p emob`), like its binary; the image build takes `DAEMON=emob`.
- Dependencies: `eebus` 0.16, `ocpp-kit` 0.9, `doubleentry` 0.10 (refuses a 0.9 ledger), `en16931` 0.11 (findings quote the authority's assert text).
- Every library crate forbids `unsafe`; `emob-verify` denies it outside its wasm export module.

### Upgrading

- Add `[deployment]` to the estate and provision a fresh accounting ledger.
- Consumers: route by `dataschema`, deduplicate on the new `source` and `id`, and read the classification attributes.

## [0.8.0] - 2026-11-28

### Added

- Customers can sign in to a German or English portal to check charging receipts, download retail invoices and inspect balances. Staff can grant, revoke or erase access and review a private driver’s withdrawal.
- Billing staff can close a driver or fleet month, issue UBL, correct a single line or replace an invoice after a late charge. Finance staff can import payment statements, allocate cash and transfer available credit between a payer’s invoices.
- The operator desk has role-aware workspace navigation, a shortcut to waiting tasks and keyboard-accessible fleet map areas. Station investigations and payer balances preserve the originating search or history page.
- The release includes OpenAPI contracts, event schemas and interface probe results. Subscribers can recover authorized events by ID. The CLI exposes a local MCP meter verifier.

### Changed

- The minimum Rust version is 1.96. Site control uses EEBUS 0.14, distinguishes a zero-watt limit from a release, expires timed limits and detects heartbeat loss at 120 seconds.
- OCPI registrations record both estate roles. Roaming CDR receipt URLs include the owner and require a current CPO grant. Out-of-order credential registration returns HTTP 405.
- Signed invoice deliveries retain the original XML syntax on retry and recovery. Each event subscriber requires a distinct signing secret.

### Fixed

- Invoices use the actual supply dates across month boundaries. A different stop credential cannot change the charging identity used for billing.
- Late observations respect daily tally retention. An unknown payer is distinguishable from an account with a zero balance.

### Upgrading

- Provision a fresh estate for the changed billing, provider custody and roaming registration formats. Preserve the previous estate and its keys for historical records.
- Set `EMPD_CUSTODY_DIR`, configure accounting signing and data keys, and use recovery cut format 2. Configure `[billing.retail_seller]`, `[[retail_accounts]]` and inbound `partners[].cdr_owners`. Native enrolment requires a payer. Staff downloading retail XML need a finance grant.

## [0.7.0] - 2026-11-25

### Changed

- Operator accounts need an explicit `write = true` grant to change cards. The example uses a separate reader for the desk.
- Public registry publication requires `publicly_accessible`. Configure separate Mobilithek static and dynamic offer URLs. Public-data assessments cover free and paid public charging.
- Embedded services now require `kill().await` to complete shutdown before rebinding the listener.

### Added

- Heute can issue a stocked driver card against a published offer, reopen the agreement, block or restore a card, and investigate refusals. Charging and reservations enforce the enrolled point and price.
- Drivers can compare gross provider prices and reopen archived offers. Station price messages include applicable occupancy charges.
- The Mobilithek publisher preserves source timestamps, reports delivery outcomes and supports the operator's optional renewable-electricity declaration.
- An isolated recovery drill checks five journals, replayed business outcomes and a lost delivery acknowledgement.

### Fixed

- Reused station transaction IDs preserve the original receipt. The test station issues distinct IDs across rapid reconnects, and end-to-end runs use isolated ports and journals.

## [0.6.1] - 2026-11-21

A point is held for a driver.

### Added

- **A point is held for a driver.** The operator reserves a station for one
  card from its asset card, 5 minutes to a day: the provider must accept the
  card and the station `ReserveNow` (1.6, 2.0.1, 2.1). While held, `csmsd`
  answers every other card `Invalid` itself; the price page says "Reserviert
  bis 14:30" and Heute's silent row shows it. It ends honoured, cancelled,
  expired or removed, each journalled under the card's provider reference.
  The asset card counts down the time left and keeps what was typed when the
  station or the provider says no, in the operator's words; Stationen marks a
  held point. `POST /v1/csmsd/stations/{id}/reservations`, `…/{n}/cancel`.
- emobtest's station keeps reservations: `cp.reservations`, each with its
  card and `until`.
- The example estate has a second driver's card, `04C0FFEE000002`.

## [0.6.0] - 2026-11-21

The price before the plug, and a kit that proves the platform from outside.

### Changed

- `ocmf` 0.2 and the 0.14 RustCrypto generation (`sha2` 0.11, `p256`/`p521`
  0.14, `hmac` 0.13). RUSTSEC-2026-0387 no longer applies and `deny.toml` no
  longer ignores it. The verified curves are named one by one — `curves-pure`
  would bring brainpool on unaudited arithmetic — and the curve crates are
  optimised in debug builds, so the signing tests run in seconds again.
- `ocpi-kit` 0.5 with `exact-json`: OCPI numbers are exact, and the client
  refuses an internal address on every connection and redirect hop, which
  closes the DNS-rebinding window `roamd` documented.
- `ocpp-kit` 0.8: `csmsd` pins each station to its provisioned version and
  logs a refused connection with the kit's typed reason.
- `eebus` 0.13.1: the kit holds LPC/LPP limits, the failsafe value and MGCP
  curtailment exactly. `emob-eebus` keeps its own watchdog for the query by
  instant and the `Uncontrolled` site.

### Added

- **emobtest** — the Python test and conformance toolkit for any charging
  platform, on emob's own crates (`pip install emobtest`):
  - `Station` and `Car` charge on any CSMS over OCPP 1.6, 2.0.1 and 2.1, every
    reading signed by an emob-sim meter, with `tampered` and `dropped` faults;
    `Emsp` answers authorisations as `empd` does, or stalls and fails on cue;
  - a signing meter, the receipt's verifier, the Eichrecht chain, the tariff
    rating and the Preisstand, event schemas and a Standard Webhooks inbox;
  - the `receiver` and `authorize` conformance suites a replacement for
    `billd` or `empd` runs — emob's own pass both;
  - a pytest plugin and a CLI. `just e2e` drives the estate with it on all
    three OCPP versions, in CI too.
- `billd` and `roamd` take a signed delivery marked `emobtest` with `202` and
  never book it, as the event schemas say a receiver must.
- **The price, before the plug** (`[PAngG §3]` from 01.01.2027). A public page
  per charge point, `/p/{evse}`: the price per kWh first, every component in
  `[AFIR Art. 5(4)]`'s order, what 10, 30 and 50 kWh cost (rated by the
  function that bills), and the **Preisstand** — the version's code, also on
  the receipt and, with `show_price`, on the station's display (OCPP 2.1 with
  the page's QR code). Announced versions are shown ahead and listed in
  `/p/{evse}.atom`. `emob qr <estate> <evse>` writes the code as SVG for print.
- **Verify anything** — a page on the public site, `/verify/`: paste an OCMF
  record and a key, and the receipt's own WebAssembly module answers in the
  browser, offline, with a worked example and its tampered twin; the page's
  policy allows no request but the module, and it shows the module's SHA-256
  as computed from the bytes it loaded. Every receipt names it.
- **The table reaches the Mobilithek.** `poid` prices each point with the
  tariff version in force at publication and, with `[mobilithek]` (push
  address, client certificate), posts the table at start and hourly over
  mutual TLS; only an accepted push is journalled, and each documented refusal
  is named (document, certificate, publication, outage). The dynamic delta is
  not sent yet.
- **`driver-tariff.v1`** — a seller imports a tariff instead of typing it:
  `GET /v1/driver-tariffs/{id}` (in force) and `…/{id}/{version}` (for ever)
  on `tarifd`; schema `schemas/driver-tariff.v1.json`.
- **`emob check-feed <file>`** holds any DATEX II AFIR file to the Mobilithek
  profile.
- **Tariff versions.** A `[[tariffs]]` id may repeat with `valid_from` (and
  `per_minute`, `session_fee`); a session is rated with the version in force
  when it started, and `csmsd` and `tarifd` read one history.
- **Notes on a station.** What the next person needs — access, keys, quirks —
  as a journalled note under the operator's name on the asset card, removable
  as a fact; the newest shows on Heute's row when the station goes silent, and
  the search finds stations by their notes.
  `POST /v1/csmsd/stations/{id}/notes`, `…/notes/{n}/remove`.

### Fixed

- A station registered on an OCPP version no estate station used could not
  connect: `csmsd` offered only the estate's versions. It offers all three
  and pins each station to its own. Found by emobtest's station.

## [0.5.0] - 2026-11-20

The way in is short, and the fleet has a registry, a map and a network.

### Added

- **Station onboarding at fleet scale.** `csmsd` owns a journalled **station
  registry** (`station_registered`, `station_updated`, `station_retired`); the
  estate's `[[stations]]` seed it, after which it rules. Admission reads it on
  every connection, so a station connects the moment it is registered and is
  refused the moment it is retired — no restart. Heute gains **Stationen**
  (search by identity, EVSE, vendor, model, serial, firmware, in pages),
  **Station hinzufügen** (one form; an installer sheet with the password minted
  and shown once) and, on a station's page, a change, a new password or
  retirement, each with a reason; a refusal is marked at the field it names. API: `GET|POST /v1/csmsd/stations`, `PUT /v1/csmsd/stations/{id}`,
  `POST …/{id}/password`, `POST …/{id}/retire`. A search over 10 000 stations
  is one pass under one lock (a test holds it under 50 ms).
- **Where the fleet is.** Stationen draws the search as a map — a dot per
  station by state, or above 300 a grid whose circles open the search narrowed
  to their area (`GET /v1/csmsd/map`, `area=` on the search). Server-rendered
  SVG over a bundled Natural Earth outline: no tiles, no script, no third
  party. A station's location card draws its own locator and warns when the
  coordinates lie outside its country or look swapped. `csmsd` keeps the
  mobile network a station reports at boot (MCC-MNC, never the IMSI); the
  search finds stations by network or carrier, and Heute groups silent
  stations by network — "Telekom Deutschland 12 von 40 still".
- **`emob check estate.toml`** — every section against the whole estate (a
  section no daemon reads is refused), then each daemon's own checks; mistakes
  reported like `rustc` reports them, with the line and `= help: did you mean …`.
  `--secrets` requires every `*_env` variable (named, never printed); `--schema`
  prints the estate's JSON Schema, published as `schemas/estate.schema.json` and
  referenced by `#:schema` in the example so editors complete and check it.
- **The station page.** `csmsd` journals presence as transitions (`online`,
  `offline`, `booted`), what a station says at boot, what its meter signs
  about itself in a billed session, and its firmware and security reports; a
  firmware change is the intervention record `[MessEG §31(2) Nr. 4]` asks for.
  `GET /v1/csmsd/stations/{identity}` and `deskd`'s `/station/{identity}` show
  one station as an asset card; every station on Heute links to it.
- **Three commands to a running estate:** `just dev-keys > .env` (every secret
  the estate names), `just dev-ca`, `just run` (checks the estate, starts the
  nine daemons, waits until each is ready).
- JSON Schemas for `de.emob.cdr.issued` and `de.emob.invoice.issued`
  (`schemas/events/`), held to what the daemons send; `emob subscribers test
  <name>` sends a subscriber one signed, marked sample of each type it takes.
- `cargo xtask check-docs`: every documented `/v1/…` route is served and every
  emob release a document names is tagged. `CONTRIBUTING.md` and issue and pull
  request templates.
- Pages crossfade between each other where the browser supports view
  transitions.

### Changed

- `datex2` 0.3: the status publication is wrapped by its own
  `json::mobilithek::snapshot` and written by the same `to_string` as the
  table; a refused amount names its type (`… of type AmountOfMoney`).
- `sepa` 0.10: every pain.008 states the creation time `emob-billing` passes
  (the crate no longer reads a clock), and `sepa::Iban` masks itself in
  `Debug`, so `Creditor` derives it.
- `de.emob.cdr.issued` carries `data.point` (EVSE, connector, power, location);
  `roamd` builds the CDR location from it, so a station registered after
  `roamd` started still roams. `[desk]` gains `ocpp_url` for the installer
  sheet.
- `csmsd::edge::Gate` takes a `Registry`; `csmsd::read::router` takes whether
  profile 3 can be admitted instead of the estate's stations.
- `poid` refuses to start without `POID_NAP_IDENTIFIER` (was `DE-NAP-0000`).
- `csmsd` acknowledges and journals `FirmwareStatusNotification`,
  `SecurityEventNotification`, `LogStatusNotification` and (1.6)
  `DiagnosticsStatusNotification` (was `NotSupported`).
- `tarifd` logs a version's state once when it starts, not every minute.
- `just dev-keys` writes `.env` lines (with `export`) and includes every
  `*_env` the estate names; `eval "$(just dev-keys)"` still works.
- `ocpp-kit` 0.6: the kit enforces `messages_per_minute` and
  `idle_timeout_secs` and serves profiles 2 and 3 on one listener;
  `csmsd`'s own token bucket, idle sweeper and `rustls` server config are gone
  (`edge::Guarded` removed, `Edge::new` returns a `Result`).
- `location.country` must be ISO 3166-1 alpha-2 (`DE`), as OCPI's
  `country_code` is; a registration with anything else is refused.

### Fixed

- `deskd` answered `503` on `/health/ready` forever (it declared no probe).
- `billd` built on its own (as its image is) had no TLS in its HTTP client, so
  an `https://` operator system or subscriber could not be reached.
- Heute's "weakest points" linked to anchors that existed only for silent
  stations; they open the station page.

## [0.4.0] - 2026-11-20

Events leave the estate, and the Mobilithek feed is written by `datex2`.

### Added

- **CloudEvents everywhere.** Every event emob sends is one structured-mode
  CloudEvent 1.0 (`emob_service::cloudevent`, `source` `urn:emob:<daemon>`),
  signed per Standard Webhooks over the whole envelope.
- **Subscribers.** `[[subscribers]]` (name, `https` URL, `secret_env`, `types`)
  in `csmsd` and `billd` sends `de.emob.cdr.issued` and
  `de.emob.invoice.issued` to systems outside the estate. Checked at start (a
  pattern that admits no emitted type refuses the start), owed at emission,
  retried until a `2xx`, every answer journalled as `subscriber:<name>`; an
  answer accepts or books nothing.
- `emob-poi`: `Station::staffed`, published as the profile's required
  `serviceType`; `PoiError::AmountNotInCents`.

### Changed

- `csmsd` delivers each record to `billd` and `roamd` as a
  `de.emob.cdr.issued` CloudEvent; both refuse any other body (`422`).
- **The invoice to the ERP is a `de.emob.invoice.issued` CloudEvent**: the
  UBL or CII file is `data` (`application/xml`), the subject
  `invoice/<number>`, the page link the `invoiceurl` attribute (was the
  `emob-invoice-url` header). Receivers read the file from `data`.
- `emob-poi` builds both publications from `datex2` 0.2 and writes them with
  its Mobilithek writer, which refuses what the profile's schemas reject.
  Output is compact JSON; `to_json` returns `datex2::Error`;
  `PriceUpdate::price_type` is `rate::PriceType`; `authentication_methods`
  returns `datex2` values; `v2g_literal` is `v2g_type`.
- `emob-poi` publishes amounts in whole cents only: a per-minute price only
  where sixty divides the hourly one into cents (otherwise the hourly figure as
  `other`), and any other amount with a fraction of a cent, such as `0.589`
  per kWh, refuses the feed instead of being rounded.
- Coordinates in the DATEX II feed carry the profile's `Float` precision,
  about seven significant digits (`50.779599` → `50.7796`).

### Removed

- The 30 event types nothing emitted; `emob_service::events` holds the two a
  daemon emits, and a test holds every constant to an emitter.
- `agentd`'s subscription table (`agentd::subscriptions`).
- `PriceType::as_profile_str`, `RatePolicy::as_profile_str` and
  `emob_poi::datex::wire::{Exact, Enumerated, Extended, Multilingual}`;
  `serde_json`'s `raw_value` feature.

### Fixed

- `csmsd` answers `BootNotification` and `Heartbeat` with its own clock, not
  the Unix epoch, so a real station no longer sets its clock to 1970.
- Every DATEX II station carries the `serviceType` the profile requires; the
  Mobilithek's schema rejected the table without it.

### Upgrading

- Let `csmsd`'s outbox drain before upgrading: a delivery still pending from
  0.3 is sent in the old shape and refused by the new `billd` and `roamd`.
- Journals from 0.3 replay.

## [0.3.1] - 2026-11-18

The first release published through crates.io trusted publishing. The crates'
code is unchanged from 0.3.0; this release completes what 0.3.0's release run
could not.

### Fixed

- The release workflow packages only the published crates, so the GitHub
  release carries its SBOM, checksums and build provenance.
- Container images build in parallel without two builds unpacking the same
  crate into the shared cargo cache.
- The receipt verifier (WebAssembly) is built in the pinned Rust container, so
  every machine produces the same bytes and CI can hold the committed module
  to its source.
- `just a11y` starts headless Chrome reliably on CI runners.

## [0.3.0] - 2026-11-18

### Added

- **The journal you can trust.** Every journal record carries `actor` beside
  `kind`, inside the digest: `station:<identity>`, `partner:<party>`,
  `operator:<name>`, `service:<daemon>`, `timer` or `estate`, set from the
  authenticated caller (`emob_service::Actor`).
- **Signed journal heads.** `csmsd`, `billd`, `roamd`, `empd` and `poid` sign
  their head (position and hash) after every append with Ed25519, as a C2SP
  signed note in `<journal>.head` (`emob_service::head`), and serve it at
  `GET /v1/<name>/head` (operator token; verifier key in `Emob-Verifier-Key`).
  A daemon refuses to start from a journal shorter than its signed head,
  diverging at its position, more than one record past it, or longer than one
  record with no head — naming both positions.
- **The witness.** `emob witness [--file PATH] <url>...` records every head in a
  chained `witness.ndjson`, pins each key at first sight and exits `1` on a
  regression, fork or rekey, now or on record. Heute gains a **Journale**
  section: `deskd` witnesses `csmsd`, `billd`, `roamd` and `empd` every 30
  seconds, and an alarm stays red until the witness file is moved aside. New
  optional `[witness] keys` estate section (`emob_service::witness`).
- **JSON logs with request ids.** Daemons log JSON by default
  (`EMOB_LOG_FORMAT=text` for a terminal). Every HTTP request has a span with
  its id (inbound `x-request-id`, or minted, echoed in the response), method,
  matched route and actor; `csmsd` puts `station:<identity>` on each OCPP call.
  `emob demo --check` fails on a log line holding a token, secret, key,
  password or card UID.
- **The MiSpeL month** (`emob_session::mispel`): the Bundesnetzagentur's
  Abgrenzungsoption per calendar month or Rumpfmonat on quarter-hour values
  (Anlage 1 A2 and A11, levy side), the Pauschaloption per year (Anlage 2 P2,
  factor 0,2) refused until the state-aid approval, the Tenor window (in effect
  21.10.2026, operator consent until 30.09.2027), and refusals by name for an
  uncovered or interpolated discharge, an incomplete grid series and a
  mid-month switch. Beispielrechnungen 1–2 reproduce to the digit.
- Two calendar entitlements, `mispel-metering-concept` and
  `mispel-operator-consent` (51 entries now), and
  `ChargePointProfile::mispel` (`MispelPosture`, `Formelsatz`).
- **ISO 15118-20 contract validation under named roots.**
  `emob_pnc::Generation::{Iso2, Iso20}`, chosen per call; -20 chains on
  secp521r1; Ed448 refused by name (`PncError::UnsupportedAlgorithm`);
  `fixtures::iso20` with three test roots named for the European ecosystems;
  `scripts/make-test-pki.sh [all|iso2|iso20]`.
- **The invoice reaches its recipient.** Every issued invoice has a page at
  `/i/{token}` on `billd` with its UBL and CII files (XRechnung or EN 16931),
  under a capability token keyed by `invoice.key`. With `[billing.delivery]`,
  `billd` posts each issued invoice to the operator's ERP or Peppol provider as
  a signed Standard Webhooks delivery and books it once accepted. New estate
  keys: `[billing] iban`, `creditor_id`, `contact`, `public_url`, `delivery`;
  `[[partners]] specification`, `buyer_reference`, `mandate`;
  `electronic_address` on both parties. `emob demo` prints the `Invoice` link,
  and `--check` validates both files.
- **Accessibility checked on every page.** `just a11y` checks Heute, the receipt
  (billed, refused, checked) and the invoice page in light and dark at 320 and
  1280 px through Chrome's accessibility tree — one h1, ordered headings, named
  controls, alt text, landmarks, visible focus, contrast, 24×24 targets, no
  overflow — and runs in CI with zero violations.
- **The receipt on the station's display.** `[[stations]]
  receipt_display_minutes` (1–15, off when absent): `csmsd` sends
  `SetDisplayMessage` "Beleg: <link>" to an OCPP 2.0.1 / 2.1 station once per
  receipt.
- **The `emob` image.** `ghcr.io/hupe1980/emob` is built and pushed with the
  daemon images; without `cargo`, `just demo` runs it with Docker (from the
  first release that publishes it).
- **The estate runs.** Every daemon starts from one `estate.toml`
  (`EMOB_ESTATE`; `deploy/estate.example.toml` for loopback,
  `deploy/estate.compose.toml` for compose). Secrets are environment variables
  the file names (`*_env`); a daemon refuses to start naming the bad key or the
  unset variable.
- `csmsd` folds its CDR ledger, outcomes, in-flight transactions, authorisation
  answers and outbox from its journal; asks `empd` (`POST /v1/authorize`) on
  `Authorize` and at every transaction start, failing closed; and delivers each
  settled session to `billd` and `roamd` as a signed webhook, retried until
  acknowledged.
- `billd` receives CDRs (`POST /v1/deliveries`) and closes one EN 16931 invoice
  per partner and calendar month, once.
- `roamd` mounts the inbound OCPI router (`/ocpi`: versions, credentials, CDRs)
  behind a reach-back guard, registers the estate's partners with their
  Token A, and consigns delivered CDRs with the verbatim OCMF records.
- An operator read model on every daemon (`GET /v1/<daemon>`, operator bearer
  token).
- **Try it in one command.** `emob demo` / `just demo`: the estate on loopback
  with three simulated stations (OCPP 1.6, 2.0.1, 2.1 over `wss://`, security
  profile 2), an OCPI partner and a seeded morning; prints Heute, a receipt and
  the partner's inbox. `--check` is CI's end-to-end test.
- `just doctor` (the tools this workspace needs, and how to install them),
  `just screenshots` (the README's and site's screenshots, from the demo at a
  fixed clock and seed), `just dev-ca`, `just dev-keys`, `just wasm`.
- **A receipt the driver can check.** Every settled or refused session has a
  page at `<public_url>/r/<token>`: the verdict with its citation, the energy,
  the price lines, the meter key, the S.A.F.E. transparency file and *Selbst
  prüfen* — a WebAssembly verifier that checks every signed value on the phone.
  New `[receipts]` estate section. Invoice lines carry the receipt link.
- `emob-verify` (one OCMF record, one key, one verdict; native and C-ABI wasm)
  and `emob-cli` (`emob verify <transparency-file>`, `emob demo`).
- **Heute**, the operator's page (`deskd`, ninth daemon and image): the
  charging success rate and its causes, refused sessions with "Warum?" — the
  evidence findings, worded and cited — silent stations, records a partner has
  not taken, invoices awaiting acceptance, and the next 90 days' duties. New
  `[desk]` estate section; `just desk`.
- `emob_session::success` (the charging success rate from the ledger that
  bills) and `emob_eichrecht::findings` (typed, cited evidence findings).
- **Safe to expose.** OCPP security profiles 1–3 per station: Basic against an
  Argon2id `password_hash`, TLS, client certificates chained to `client_ca`;
  connection cap, per-connection message budget and idle timeout (`[csms]`
  estate section); `csmsd hash-password`. A non-loopback OCPP bind without TLS
  refuses to start.
- `emob_service::vault`: one data key per daemon (`CSMSD_DATA_KEY`,
  `ROAMD_DATA_KEY`, `EMPD_DATA_KEY`, `BILLD_DATA_KEY`); journals sealed with
  AES-256-GCM while the hash chain stays verifiable without the key; tokens a
  daemon only recognises are journalled as keyed digests.
- `SECURITY.md`: GitHub private vulnerability reporting as the disclosure route,
  supported versions, response times; `/.well-known/security.txt` (RFC 9116) on
  the site points to the same route.
- `THREAT_MODEL.md`: the public summary of the system threat model — assets,
  trust boundaries, threats with their status and evidence, and the open risks.
- Release evidence: one CycloneDX SBOM of the workspace (`just sbom`),
  `SHA256SUMS`, and a build-provenance attestation over every `.crate` and the
  SBOM, attached to each GitHub release.
- The nine daemon images are built from `docker-bake.hcl` and pushed to
  `ghcr.io/hupe1980/emob-<daemon>` on every release tag, with BuildKit
  provenance.
- `cargo xtask check-actions` (in `check-all`): every `uses:` is pinned by commit
  SHA, every `FROM` by digest, and every workflow declares its token
  `permissions:`. `just pins` lists what to move by hand.
- `CHANGELOG.md` (this file).

### Changed

- **Journals written before 0.3 do not replay**: every record now needs an
  actor. Start from empty journals; no migration.
- Every journalled daemon requires its signing key — `CSMSD_SIGNING_KEY`,
  `ROAMD_SIGNING_KEY`, `EMPD_SIGNING_KEY`, `BILLD_SIGNING_KEY`,
  `POID_SIGNING_KEY` (32 random bytes, base64). `just dev-keys` prints them;
  `just up` and compose refuse without them.
- `[[operators]] name` is the actor: 1–64 of `[A-Za-z0-9*._:=+|@ -]`, refused at
  start otherwise.
- `emob_service::journal::Folded::record` takes the actor;
  `emob_service::telemetry::init` takes no format argument (the format comes
  from `EMOB_LOG_FORMAT`).
- `emob_pnc::PoolRegistry::validate_in`, `verify_contract` and
  `verify_provisioning` take a `Generation`; `VerifiedContract` and
  `VerifiedProvisioning` carry it.
- `agentd` starts specialists by capability (`skills::*::CAPABILITY`), and
  `agentd::runtime` takes the advisory principal and acts as its delegation
  chain; a run outside it is refused at admission.
- `billd` refuses to close a month whose document the partner's specification
  rejects.
- `deskd` keeps `witness.ndjson` and needs a volume (`deskd:/var/lib/emob` in
  compose).
- The receipt verdict is the page's `h1`; larger touch targets on Heute and the
  receipt. Screenshots retaken.
- Releases publish with crates.io **trusted publishing** (OIDC); the
  `CARGO_REGISTRY_TOKEN` secret is no longer read and should be deleted. Each
  crate needs its trusted publisher configured once on crates.io (repository
  `emob`, workflow `release.yml`, environment `crates-io`).
- Every GitHub Action is pinned by commit SHA with its release as a comment, and
  both base images by digest. Actions moved to their current majors
  (`actions/checkout` v7, `upload-pages-artifact` v5, `deploy-pages` v5, …).
- Workflow tokens are least-privilege: read-only by default, write scopes only
  on the job that writes.
- Images are built for `linux/amd64` only.
- Dependencies upgraded as hard cuts, with no compatibility shims: `jiff` 1,
  `ocpp-kit` 0.5, `iso15118` 0.9, `eebus` 0.11, `en16931`/`en16931-formats`
  0.10, `sepa` 0.9, `doubleentry` 0.9, `agentplane` 0.61.
- `billd`'s ledger runs on `doubleentry` 0.9.
- `[[stations]] password_env` is replaced by `security_profile` (required) and
  `password_hash`; `EMPD_TOKEN_KEY` by `EMPD_DATA_KEY`. Journals written by 0.1
  are not readable by 0.2: start from empty journals.
- `roamd::Node::open` takes the data key; `Dispatcher::deliver` takes
  `(registration, key, document)`. `empd::Empd::new` takes a `DataKey`.
- `Debug` of `Mandate`, `Creditor` and `PaymentDetails` masks IBANs and names.
- `deskd::Options` takes its clock (`deskd::system_clock()` in `main`).
- Feature specifications are written with Spec Kit, each with a threat model.

### Security

- `cargo deny` is green again: RUSTSEC-2026-0387 (`crypto-bigint` 0.5, timing
  variability, via the RustCrypto 0.13 generation `ocmf` pins) and
  RUSTSEC-2026-0543 (`chrono` unmaintained, via `cedar-policy`) are ignored in
  `deny.toml` with the exposure analysis, the upstream and a review date
  (2027-03-01). emob verifies signatures over public data; only `emob-sim` and
  test fixtures sign.

## [0.1.0] - 2026-09-01

First release: fifteen crates from the signed meter value to the ledger posting,
and eight daemons.

[Unreleased]: https://github.com/hupe1980/emob/compare/v0.20.1...HEAD
[0.20.1]: https://github.com/hupe1980/emob/compare/v0.20.0...v0.20.1
[0.20.0]: https://github.com/hupe1980/emob/compare/v0.19.1...v0.20.0
[0.19.1]: https://github.com/hupe1980/emob/compare/v0.19.0...v0.19.1
[0.19.0]: https://github.com/hupe1980/emob/compare/v0.18.0...v0.19.0
[0.18.0]: https://github.com/hupe1980/emob/compare/v0.17.0...v0.18.0
[0.17.0]: https://github.com/hupe1980/emob/compare/v0.16.0...v0.17.0
[0.16.0]: https://github.com/hupe1980/emob/compare/v0.15.0...v0.16.0
[0.15.0]: https://github.com/hupe1980/emob/compare/v0.14.0...v0.15.0
[0.14.0]: https://github.com/hupe1980/emob/compare/v0.13.0...v0.14.0
[0.13.0]: https://github.com/hupe1980/emob/compare/v0.12.1...v0.13.0
[0.12.1]: https://github.com/hupe1980/emob/compare/v0.12.0...v0.12.1
[0.12.0]: https://github.com/hupe1980/emob/compare/v0.11.0...v0.12.0
[0.11.0]: https://github.com/hupe1980/emob/compare/v0.10.0...v0.11.0
[0.10.0]: https://github.com/hupe1980/emob/compare/v0.9.1...v0.10.0
[0.9.1]: https://github.com/hupe1980/emob/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/hupe1980/emob/compare/v0.8.0...v0.9.0
[0.8.0]: https://github.com/hupe1980/emob/compare/v0.7.0...v0.8.0
[0.7.0]: https://github.com/hupe1980/emob/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/hupe1980/emob/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/hupe1980/emob/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/hupe1980/emob/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/hupe1980/emob/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/hupe1980/emob/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/hupe1980/emob/compare/v0.1.0...v0.3.0
[0.1.0]: https://github.com/hupe1980/emob/releases/tag/v0.1.0
