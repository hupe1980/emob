+++
title = "OCPP conformance: OCA test cases covered"
weight = 8
description = "Which Open Charge Alliance test cases for OCPP 1.6 and 2.0.1 emob's CSMS covers with its own tests, and how hostile stations are tested against it."

[extra]
nav = "OCPP conformance"
+++

emob's own tests cover the Open Charge Alliance test cases listed here. The alliance publishes them for a Central System; each row links to the emob test that drives `csmsd` through the same exchange over a real WebSocket. This is not an OCA certification and not a result of its test tool (OCTT).

## OCPP 1.6

<!-- oca-1.6:begin -->
10 of the 77 OCPP 1.6 Central System test cases.

| OCA test case | Title | emob test |
|---|---|---|
| `TC_001_CSMS` | Cold Boot Charge Point | [`a_station_is_told_the_time_and_not_the_epoch`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/a_station_connects.rs) |
| `TC_004_1_CSMS` | Regular Charging Session – Identification First | [`a_session_becomes_an_invoice_line_and_a_consignment_with_the_same_energy`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/the_estate_runs.rs) |
| `TC_023_3_CSMS` | Start Charging Session – Authorize blocked | [`a_token_the_provider_blocked_is_answered_blocked_and_opens_no_transaction`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/the_estate_runs.rs) |
| `TC_046_CSMS` | Reservation of a Connector - Transaction | [`sr_178_a_held_point_charges_only_its_card_and_ends_honoured`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/the_estate_runs.rs) |
| `TC_047_CSMS` | Reservation of a Connector - Expire | [`a_held_point_is_cancelled_on_the_station_and_expires_on_time`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/the_estate_runs.rs) |
| `TC_051_CSMS` | Cancel Reservation | [`a_held_point_is_cancelled_on_the_station_and_expires_on_time`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/the_estate_runs.rs) |
| `TC_085_CSMS` | Basic Authentication - Valid username/password combination | [`sr_040_a_profile_2_station_with_its_password_is_admitted_over_tls_and_a_wrong_one_is_refused`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/a_station_proves_who_it_is.rs) |
| `TC_086_CSMS` | TLS - server-side certificate - Valid certificate | [`sr_040_a_profile_2_station_with_its_password_is_admitted_over_tls_and_a_wrong_one_is_refused`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/a_station_proves_who_it_is.rs) |
| `TC_087_CSMS` | TLS - Client-side certificate - valid certificate | [`sr_041_a_profile_3_station_is_admitted_by_its_own_certificate`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/a_station_proves_who_it_is.rs) |
| `TC_088_CSMS` | WebSocket Subprotocol negotiation | [`a_station_offering_several_versions_speaks_its_own`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/a_station_proves_who_it_is.rs) |
<!-- oca-1.6:end -->

Test case IDs and titles: Open Charge Alliance, *Test case document OCTT for
OCPP 1.6*, edition 2026-02, licensed
[CC BY-ND 4.0](https://creativecommons.org/licenses/by-nd/4.0/), copied unchanged
([PDF](https://openchargealliance.org/wp-content/uploads/2026/03/CompliancyTestTool-TestCaseDocument.pdf)).

## OCPP 2.0.1

<!-- oca-2.0.1:begin -->
1 of the 251 OCPP 2.0.1 CSMS test cases.

| OCA test case | Title | emob test |
|---|---|---|
| `TC_K_37_CSMS` | Remote start transaction with charging profile - Success | [`a_feeder_holds_its_admissions_across_a_restart`](https://github.com/hupe1980/emob/blob/main/services/csmsd/tests/the_estate_runs.rs) |
<!-- oca-2.0.1:end -->

Test case IDs and titles: Open Charge Alliance, *OCPP 2.0.1 Part 6 – Test Cases*,
Edition 4, 2025-12-03, chapter 3, licensed
[CC BY-ND 4.0](https://creativecommons.org/licenses/by-nd/4.0/), copied unchanged
(part of the OCPP 2.0.1 package, [announcement](https://openchargealliance.org/new-editions-of-the-ocpp-2-1-and-2-0-1-now-available/)).

No OCA test case covers a station refusing a remote start's charging profile
(`F01.FR.26`): `TC_K_37_CSMS` checks the profile emob sends, and emob's own test
checks that a `Rejected` start stays rejected.

## Hostile stations and partners

`just fuzz` sends broken and out-of-order messages to the running `csmsd` and `roamd`, over OCPP 1.6, 2.0.1 and 2.1 and OCPI 2.3.0, 2.2.1 and 2.1.1: a stop before its start, a register that runs backwards, a replayed reading, a changed field, another partner's token.

After every sequence the tests check that:

- nothing crashed, every call was answered or the connection closed, and a new station still boots;
- an ended transaction stays closed, a refused start is never billed, and no signed reading is billed twice;
- a stored record never changes, and nothing is stored for a party the partner did not declare.

```console
just fuzz 60                                   # 60 seconds each, from the fixed seed
EMOB_FUZZ_SEED=random just fuzz 60             # from a fresh seed, printed
EMOB_FUZZ_SEED=0x83b6150c9c626c77 just fuzz 60 # replay a seed
```

A failure prints its seed and writes the sequence to `target/hostile/`. CI runs a minute from the fixed seed and a minute from a fresh one.

**Related:** [OCPP](@/docs/ocpp.md) · [Roaming](@/docs/roaming.md) · [Test your own CSMS with emobtest](@/docs/emobtest.md)
