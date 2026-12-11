+++
title = "OCPP conformance: the OCA test cases emob's tests exercise"
weight = 5
description = "Which Open Charge Alliance OCPP 1.6 Central System test cases (TC_xxx_CSMS) emob's own CSMS tests exercise, each linked to the test."

[extra]
state = "built"
nav = "OCPP conformance"
+++

The Open Charge Alliance publishes the test cases its Compliance Test Tool (OCTT)
runs against a Central System. Each row below names one, and the emob test that
drives `csmsd` through the same exchange over a real OCPP 1.6 WebSocket. This is
emob's own evidence, not an OCTT result or a certification.

The table is generated: a test carries `// OCA TC_…_CSMS` above it, and
`cargo xtask check-conformance` fails CI when a marker names no OCA test case or
the table differs from the markers.

<!-- oca:begin -->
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
<!-- oca:end -->

Test case IDs and titles: Open Charge Alliance, *Test case document OCTT for
OCPP 1.6*, edition 2026-02, licensed
[CC BY-ND 4.0](https://creativecommons.org/licenses/by-nd/4.0/), copied unchanged
([PDF](https://openchargealliance.org/wp-content/uploads/2026/03/CompliancyTestTool-TestCaseDocument.pdf)).
