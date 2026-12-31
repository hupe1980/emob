//! A station connects, and the kilowatt-hour it signed reaches a CDR.
//!
//! `ocpp-kit`'s `Station` speaks to its `Csms` over a TCP WebSocket, with `csmsd` as the
//! handler. The record is the Open Charge Alliance's own example message, from a DZG
//! GSH01.1K2L.
//!
//! The OCPP `meterStop` in it is 108814, the meter's lifetime register in watt-hours. The CDR
//! bills 0.636 kWh, the signed difference: `emob_ocpp::TransactionEvent` has no field for the
//! other number.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use csmsd::{Answer, Authorize, Csmsd, Outcome, Presented, Status};
use emob_core::PartyId;
use emob_eichrecht::registry::{ComponentRef, KeyRegistry, RegisteredKey};
use emob_ocpp::fixtures::{OCA_1_6_SAMPLED_VALUE, OCA_KEY_HEX};
use emob_service::Actor;
use emob_service::head::SigningKey;
use emob_service::journal::{Journal, Memory, Store};
use ocmf::PublicKey;
use ocpp_kit::transport::Handle;
use ocpp_kit::types::DateTime;
use ocpp_kit::v1_6;
use rust_decimal::Decimal;
use support::{boot, connect, seeded, serve};

/// What the OCPP message says the lifetime register read — the number a CSMS
/// billing the protocol would have used.
const OCPP_METER_STOP_WH: i32 = 108_814;

/// `empd`, as these tests need it: every card is a contract of `DE*MSP`.
struct Provider;

impl Authorize for Provider {
    fn ask<'a>(
        &'a self,
        uid: &'a str,
        _evse: Option<&'a emob_core::EvseId>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Answer> + Send + 'a>> {
        Box::pin(async move {
            Answer {
                status: Status::Accepted,
                reason: "a contract in force".to_owned(),
                token: Some(Presented {
                    issuer: PartyId::new("DE", "MSP").unwrap(),
                    uid: uid.to_owned(),
                    token_type: emob_roam::TokenType::Rfid,
                    contract_id: "DE-MSP-C00000001-W".parse().unwrap(),
                }),
                retail: None,
                reference: Some("a".repeat(64)),
                authorization_reference: None,
                contract: None,
                paid_at_station: false,
                unanswered: false,
            }
        })
    }
}

/// A CSMS over an in-memory journal.
fn csmsd(registry: KeyRegistry, journal: Memory) -> Arc<Csmsd<Memory>> {
    csmsd_over(registry, journal)
}

/// A CSMS over any journal.
fn csmsd_over<J: Journal>(registry: KeyRegistry, journal: J) -> Arc<Csmsd<J>> {
    csmsd_on(emob_service::system_clock(), registry, journal)
}

/// A CSMS that dates and judges by `clock`.
fn csmsd_on<J: Journal>(
    clock: emob_service::Clock,
    registry: KeyRegistry,
    journal: J,
) -> Arc<Csmsd<J>> {
    seeded(
        Csmsd::open(
            PartyId::new("DE", "ABC").unwrap(),
            registry,
            Arc::new(Provider),
            journal,
            emob_core::TimeZone::utc(),
            emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("http://localhost", "test").unwrap(),
                "csmsd",
            ),
        )
        .expect("the journal folds")
        .with_clock(clock),
    )
}

/// The key out of band — a type approval, never the socket.
fn registry() -> KeyRegistry {
    registry_holding(OCA_KEY_HEX, "type approval — DZG GSH01.1K2L")
}

fn registry_holding(key_hex: &str, provenance: &str) -> KeyRegistry {
    let mut registry = KeyRegistry::new();
    registry
        .insert(
            ComponentRef::Meter {
                serial: "1DZG0028225179".into(),
            },
            RegisteredKey::unbounded(
                PublicKey::from_text(key_hex, Some(ocmf::Curve::Secp256k1)).unwrap(),
                provenance,
            ),
        )
        .unwrap();
    registry
}

/// The `StopTransaction.req` the OCA publishes, as a station sends it.
///
/// The signed data is in a sampled value with context `Transaction.End`, inside
/// `transactionData` `[OCA SMV §3.1]`. `meterStop` is the lifetime register and is not billed.
fn stop_transaction(transaction_id: i32) -> v1_6::StopTransactionRequest {
    v1_6::StopTransactionRequest::new(
        OCPP_METER_STOP_WH,
        DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
        transaction_id,
    )
    .with_reason(v1_6::Reason::Local)
    .with_transaction_data(vec![v1_6::MeterValue::new(
        DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
        vec![
            v1_6::SampledValue::new(OCA_1_6_SAMPLED_VALUE.to_owned())
                .with_format(v1_6::ValueFormat::SignedData)
                .with_context(v1_6::ReadingContext::TransactionEnd)
                .with_measurand(v1_6::Measurand::EnergyActiveImportRegister),
        ],
    )])
}

/// Boot, open a transaction, close it with the OCA's signed data.
async fn run_one_session(handle: &Handle) {
    handle.call(boot()).await.expect("the CSMS answers a boot");
    let _ = handle.wait_ready().await;

    // 1.6 has the CSMS assign the transaction id, in the *response*.
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            "HRWWBX8".to_owned(),
            0,
            DateTime::parse("2023-05-19T13:52:39Z").unwrap(),
        ))
        .await
        .expect("the CSMS answers a start");
    assert_eq!(
        started.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted
    );

    handle
        .call(stop_transaction(started.transaction_id))
        .await
        .expect("the CSMS answers a stop");
    handle.shutdown(Duration::from_secs(2)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_station_connects_and_its_signed_kilowatt_hours_reach_a_cdr() {
    let csmsd = csmsd(registry(), Memory::new());
    let (addr, server) = serve(Arc::clone(&csmsd)).await;
    run_one_session(&connect(&addr, "CP-1")).await;
    server.abort();

    let outcomes = csmsd.outcomes();
    assert_eq!(
        outcomes.len(),
        1,
        "one transaction, one outcome: {outcomes:?}"
    );
    match &outcomes[0] {
        Outcome::Settled {
            energy,
            key,
            retries,
            gap,
        } => {
            assert_eq!(
                energy, "0.636 kWh",
                "the signed transaction difference, not the protocol's register"
            );
            assert!(key.contains("CP-1"), "{key}");
            assert_eq!(*retries, 0, "a quiet link retries nothing");
            assert!(gap.is_empty(), "…and drops nothing: {gap:?}");
        }
        other => panic!("the session did not settle: {other:?}"),
    }
    assert_eq!(csmsd.settled(), 1);

    // The number the wire carried is three orders of magnitude away, and never
    // reached the record.
    let billed_wh = csmsd.with_cdrs(|ledger| {
        ledger
            .iter()
            .next()
            .map(|cdr| cdr.total_energy.wh())
            .expect("a record")
    });
    assert_eq!(billed_wh, Decimal::from_str_exact("636.000").unwrap());
    assert!(billed_wh < Decimal::from(OCPP_METER_STOP_WH));

    // …and the record is priced, taxed and settleable.
    let priced = csmsd.with_cdrs(|ledger| {
        let cdr = ledger.iter().next().expect("a record");
        (
            cdr.total_cost().map(|m| m.to_string()),
            emob_cdr::validate(cdr).is_settleable(),
        )
    });
    assert_eq!(priced.0.as_deref(), Some("0.31 EUR"));
    assert!(priced.1, "a genuine session settles");

    // Every fact the session caused is journalled under the identity the socket authenticated as,
    // not under anything the messages said.
    let actors: Vec<Actor> = csmsd.with_journal(|journal| {
        journal
            .records()
            .expect("the chain holds")
            .into_iter()
            .filter(|record| record.kind != "station_registered")
            .map(|record| record.actor)
            .collect()
    });
    assert!(!actors.is_empty());
    assert!(
        actors
            .iter()
            .all(|actor| *actor == Actor::station("CP-1").unwrap()),
        "{actors:?}"
    );
    assert_eq!(actors[0].to_string(), "station:CP-1");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_station_signing_with_an_unprovisioned_key_is_named_before_the_audit() {
    // The chain refuses this session against the registry. The mismatch is reported separately,
    // because its fix is another: a meter was swapped and the registry was not told.
    let stale = registry_holding(
        // A different, perfectly valid secp256k1 key — the one the OCA's §5.3
        // example composes.
        concat!(
            "3056301006072a8648ce3d020106052b8104000a03420004460a02ba2766d9c44f023ecc",
            "0e4e58644a87add1aadd6317e5fe4dccdb29b163a01d8a6297c84bc530f86431e92f8d46",
            "ab37830247c05cbd92fac252929e7f61",
        ),
        "a stale provisioning record",
    );
    let csmsd = csmsd(stale, Memory::new());
    let (addr, server) = serve(Arc::clone(&csmsd)).await;
    run_one_session(&connect(&addr, "CP-1")).await;
    server.abort();

    let outcomes = csmsd.outcomes();
    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, Outcome::KeyMismatch { .. })),
        "the swapped meter has to be named: {outcomes:?}"
    );
    // The session still does not settle: the registry's key is the one that verifies.
    assert_eq!(csmsd.settled(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_station_whose_claimed_key_does_not_decode_is_named_rather_than_skipped() {
    // A station sends its own public key beside each signed value `[OCA SMV §3.2.2]`, and
    // comparing it with the registry names a swapped meter. A key that does not decode prevents
    // the comparison, so it is a finding of its own.
    //
    // Only the `publicKey` envelope is corrupted here, so the session still settles.
    let (prefix, _) = OCA_1_6_SAMPLED_VALUE
        .split_once(r#""publicKey":""#)
        .expect("the OCA fixture carries a claimed key");
    let corrupt = format!("{prefix}\"publicKey\":\"////not-a-key////\"}}");

    let csmsd = csmsd(registry(), Memory::new());
    let (addr, server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(boot()).await.expect("the CSMS answers a boot");
    let _ = handle.wait_ready().await;
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            "HRWWBX8".to_owned(),
            0,
            DateTime::parse("2023-05-19T13:52:39Z").unwrap(),
        ))
        .await
        .expect("the CSMS answers a start");
    handle
        .call(
            v1_6::StopTransactionRequest::new(
                OCPP_METER_STOP_WH,
                DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
                started.transaction_id,
            )
            .with_reason(v1_6::Reason::Local)
            .with_transaction_data(vec![v1_6::MeterValue::new(
                DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
                vec![
                    v1_6::SampledValue::new(corrupt)
                        .with_format(v1_6::ValueFormat::SignedData)
                        .with_context(v1_6::ReadingContext::TransactionEnd)
                        .with_measurand(v1_6::Measurand::EnergyActiveImportRegister),
                ],
            )]),
        )
        .await
        .expect("the CSMS answers a stop");
    handle.shutdown(Duration::from_secs(2)).await;
    server.abort();

    let outcomes = csmsd.outcomes();
    assert!(
        outcomes
            .iter()
            .any(|o| matches!(o, Outcome::UnreadableClaimedKey { .. })),
        "a claimed key nobody can read has to be named: {outcomes:?}"
    );
    // The session settles: the deciding key comes from the registry.
    assert_eq!(csmsd.settled(), 1, "{outcomes:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_station_nobody_provisioned_is_answered_unknown_rather_than_admitted() {
    // 404 and not 401 `[OCPP 2.0.1 Part 4 §3.1.1]`, so an operator can tell a typo from a bad
    // password. A station nobody provisioned has no EVSE id either.
    let csmsd = csmsd(registry(), Memory::new());
    let (addr, server) = serve(csmsd).await;
    let handle = connect(&addr, "CP-NOBODY");

    // The handshake is refused, so nothing this station sends is ever answered.
    let result = tokio::time::timeout(Duration::from_secs(3), handle.call(boot())).await;
    assert!(
        matches!(result, Ok(Err(_)) | Err(_)),
        "an unprovisioned station must not get a boot acceptance"
    );

    handle.shutdown(Duration::from_secs(1)).await;
    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_station_claiming_signed_data_and_sending_none_is_named_not_ignored() {
    // A station that sets `format: SignedData` and sends something unreadable looks like one that
    // sends no signed data. `ocpp-kit` reports a `WarningKind::UnreadableSignedData`, and `csmsd`
    // turns it into a refusal with a reason.
    let csmsd = csmsd(registry(), Memory::new());
    let (addr, server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");

    handle.call(boot()).await.expect("the CSMS answers a boot");
    let _ = handle.wait_ready().await;
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            "HRWWBX8".to_owned(),
            0,
            DateTime::parse("2023-05-19T13:52:39Z").unwrap(),
        ))
        .await
        .expect("the CSMS answers a start");

    let stop = v1_6::StopTransactionRequest::new(
        OCPP_METER_STOP_WH,
        DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
        started.transaction_id,
    )
    .with_reason(v1_6::Reason::Local)
    .with_transaction_data(vec![v1_6::MeterValue::new(
        DateTime::parse("2023-05-19T13:55:48Z").unwrap(),
        vec![
            v1_6::SampledValue::new("not a signed meter value document".to_owned())
                .with_format(v1_6::ValueFormat::SignedData)
                .with_context(v1_6::ReadingContext::TransactionEnd),
        ],
    )]);

    // The message is still answered — refusing the RPC would only make the
    // station retry the same broken payload.
    handle.call(stop).await.expect("the CSMS answers a stop");
    handle.shutdown(Duration::from_secs(2)).await;
    server.abort();

    let outcomes = csmsd.outcomes();
    assert!(
        outcomes.iter().any(|o| matches!(
            o,
            Outcome::Refused { reasons, .. }
                if reasons.iter().any(|r| r.contains("unreadable signed data"))
        )),
        "the claim has to be named: {outcomes:?}"
    );
    assert_eq!(csmsd.settled(), 0, "nothing signed it");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retransmitted_stop_does_not_settle_a_second_time_or_refuse_the_first() {
    // OCPP guarantees delivery by retrying, so a station that loses an answer sends its
    // `StopTransaction` again. The record has settled, and the retry must neither open a new
    // transaction nor be refused.
    let csmsd = csmsd(registry(), Memory::new());
    let (addr, server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(boot()).await.expect("the CSMS answers a boot");
    let _ = handle.wait_ready().await;
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            "HRWWBX8".to_owned(),
            0,
            DateTime::parse("2023-05-19T13:52:39Z").unwrap(),
        ))
        .await
        .expect("the CSMS answers a start");
    for _ in 0..3 {
        handle
            .call(stop_transaction(started.transaction_id))
            .await
            .expect("the CSMS answers every stop, retried or not");
    }
    handle.shutdown(Duration::from_secs(2)).await;
    server.abort();

    let outcomes = csmsd.outcomes();
    assert_eq!(
        outcomes.len(),
        1,
        "one transaction, one outcome, however many times it was sent: {outcomes:?}"
    );
    assert!(
        matches!(&outcomes[0], Outcome::Settled { energy, .. } if energy == "0.636 kWh"),
        "{outcomes:?}"
    );
    assert!(
        !outcomes
            .iter()
            .any(|outcome| matches!(outcome, Outcome::Refused { .. })),
        "a retry is not a refusal: {outcomes:?}"
    );
    assert_eq!(csmsd.settled(), 1, "and it is billed once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_value_arriving_after_the_stop_is_named_rather_than_billed_as_a_session() {
    // A *new* message after the station's own `Ended`. It must not open a second transaction, and
    // it is reported, because its signed value is not on the record that settled.
    let csmsd = csmsd(registry(), Memory::new());
    let (addr, server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(boot()).await.expect("the CSMS answers a boot");
    let _ = handle.wait_ready().await;
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            "HRWWBX8".to_owned(),
            0,
            DateTime::parse("2023-05-19T13:52:39Z").unwrap(),
        ))
        .await
        .expect("the CSMS answers a start");
    handle
        .call(stop_transaction(started.transaction_id))
        .await
        .expect("the CSMS answers a stop");

    // A minute after the transaction ended, the station sends one more.
    handle
        .call(
            v1_6::MeterValuesRequest::new(
                1,
                vec![v1_6::MeterValue::new(
                    DateTime::parse("2023-05-19T13:56:48Z").unwrap(),
                    vec![
                        v1_6::SampledValue::new(OCA_1_6_SAMPLED_VALUE.to_owned())
                            .with_format(v1_6::ValueFormat::SignedData)
                            .with_context(v1_6::ReadingContext::SamplePeriodic)
                            .with_measurand(v1_6::Measurand::EnergyActiveImportRegister),
                    ],
                )],
            )
            .with_transaction_id(started.transaction_id),
        )
        .await
        .expect("the CSMS answers it");
    handle.shutdown(Duration::from_secs(2)).await;
    server.abort();

    let outcomes = csmsd.outcomes();
    assert!(
        matches!(&outcomes[0], Outcome::Settled { energy, .. } if energy == "0.636 kWh"),
        "{outcomes:?}"
    );
    assert!(
        outcomes.iter().any(|outcome| matches!(
            outcome,
            Outcome::AfterTheEnd { transaction, .. } if transaction == &started.transaction_id.to_string()
        )),
        "a straggler after the end is named: {outcomes:?}"
    );
    assert_eq!(csmsd.settled(), 1, "and it opens no second record");
}

/// What a restart is: the facts, folded into a process that never saw them.
fn replay(from: &Csmsd<Memory>) -> Memory {
    let replay = Memory::new();
    from.with_journal(|journal| {
        for record in journal.records().expect("the chain holds") {
            replay
                .append(&record.kind, &record.actor, &record.body)
                .expect("the same facts");
        }
    });
    replay
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restart_keeps_the_ledger_the_outcomes_and_the_1_6_counter() {
    // Before the journal these were `Mutex`es: a restart emptied the CDR
    // ledger, and the next 1.6 station got transaction id 1 again.
    let first = csmsd(registry(), Memory::new());
    let (addr, server) = serve(Arc::clone(&first)).await;
    run_one_session(&connect(&addr, "CP-1")).await;
    server.abort();
    assert_eq!(first.settled(), 1);

    let restarted = csmsd(registry(), replay(&first));
    assert_eq!(restarted.settled(), 1, "the record survives");
    assert_eq!(
        restarted.outcomes(),
        first.outcomes(),
        "and so does what it meant"
    );
    assert_eq!(
        restarted.with_state(|state| state.next_1_6),
        2,
        "the counter continues rather than handing out an id already spent"
    );
    assert_eq!(
        restarted.with_state(|state| state
            .pending()
            .filter(|delivery| delivery.kind == "de.emob.cdr.issued")
            .count()),
        2,
        "the deliveries the record owes to billd and roamd are still owed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transaction_open_across_a_restart_settles_after_it() {
    let first = csmsd(registry(), Memory::new());
    let (addr, server) = serve(Arc::clone(&first)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(boot()).await.expect("a boot");
    let _ = handle.wait_ready().await;
    let started = handle
        .call(v1_6::StartTransactionRequest::new(
            1,
            "HRWWBX8".to_owned(),
            0,
            DateTime::parse("2023-05-19T13:52:39Z").unwrap(),
        ))
        .await
        .expect("a start");
    handle.shutdown(Duration::from_secs(1)).await;
    server.abort();

    // The process dies with the transaction open; the station reconnects to
    // the one that replaced it and closes it there.
    let restarted = csmsd(registry(), replay(&first));
    let (addr, server) = serve(Arc::clone(&restarted)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(boot()).await.expect("a boot");
    let _ = handle.wait_ready().await;
    handle
        .call(stop_transaction(started.transaction_id))
        .await
        .expect("a stop");
    handle.shutdown(Duration::from_secs(1)).await;
    server.abort();

    assert_eq!(restarted.settled(), 1, "{:?}", restarted.outcomes());
}

/// A journal cut at its end does not start. The chain alone cannot see the cut; the signed head
/// can.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_096_a_journal_cut_by_one_record_does_not_start() {
    const SEED: [u8; 32] = [7; 32];
    let dir = std::env::temp_dir().join(format!(
        "emob-096-{}-{}",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let path = dir.join("csmsd");
    let open = || {
        Store::options()
            .signed(SigningKey::from_seed(&SEED, "csmsd"))
            .spooled(Arc::new(emob_service::vault::DataKey::from_bytes(&[6; 32])))
            .file(&path)
    };

    let first = csmsd_over(registry(), open().expect("a fresh journal opens"));
    let (addr, server) = serve(Arc::clone(&first)).await;
    run_one_session(&connect(&addr, "CP-1")).await;
    server.abort();
    assert_eq!(first.settled(), 1);
    let held = first.with_journal(|journal| journal.head().expect("the chain holds").position);
    drop(first);
    assert!(open().is_ok(), "the journal as written opens");

    // The last fact and its signature removed: what is left still chains.
    let file = path.join("journal.jsonl");
    let text = std::fs::read_to_string(&file).expect("the journal");
    let lines: Vec<&str> = text.lines().collect();
    std::fs::write(&file, lines[..lines.len() - 2].join("\n") + "\n").expect("the journal, cut");

    let refused = open().expect_err("a journal one record short of its head does not open");
    let message = refused.to_string();
    assert!(
        message.contains(&format!("ends at {}", held - 2)),
        "{message}"
    );
    assert!(
        message.contains(&format!("signed a head at {held}")),
        "{message}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A station sets its own clock from the `currentTime` it is answered, and
/// every timestamp on a transaction follows from it.
// OCA TC_001_CSMS
#[tokio::test]
async fn a_station_is_told_the_time_and_not_the_epoch() {
    let csmsd = csmsd(registry(), Memory::new());
    let (addr, _server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");

    let before = time::OffsetDateTime::now_utc().unix_timestamp();
    let booted = handle.call(boot()).await.expect("the CSMS answers a boot");
    let after = time::OffsetDateTime::now_utc().unix_timestamp();
    assert_eq!(booted.status, v1_6::RegistrationStatus::Accepted);
    assert!(booted.interval > 0, "a heartbeat interval");
    let told = emob_ocpp::kit::instant(booted.current_time).unix_timestamp();
    assert!(
        (before - 1..=after + 1).contains(&told),
        "the boot answered {told}, which is not now ({before}..={after})"
    );

    let _ = handle.wait_ready().await;
    let beat = handle
        .call(v1_6::HeartbeatRequest::new())
        .await
        .expect("the CSMS answers a heartbeat");
    let told = emob_ocpp::kit::instant(beat.current_time).unix_timestamp();
    assert!(
        (before - 1..=time::OffsetDateTime::now_utc().unix_timestamp() + 1).contains(&told),
        "the heartbeat answered {told}, which is not now"
    );
}

/// A station is known — online once, what it said at boot, a firmware
/// change as one fact naming both versions, its reports, and offline once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_136_sr_138_sr_140_a_station_is_known_by_its_transitions_and_its_word() {
    let minutes = Arc::new(AtomicI64::new(0));
    let clock = Arc::clone(&minutes);
    let csmsd = csmsd_on(
        Arc::new(move || {
            time::macros::datetime!(2026-06-01 08:00 UTC)
                + time::Duration::minutes(clock.load(Ordering::SeqCst))
        }),
        registry(),
        Memory::new(),
    );
    let (addr, _server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");

    let mut first = boot();
    first.firmware_version = Some("1.2.0".to_owned());
    first.charge_point_serial_number = Some("SN-0001\u{0007}".to_owned());
    handle.call(first).await.expect("the CSMS answers a boot");
    let _ = handle.wait_ready().await;
    for _ in 0..10 {
        handle
            .call(v1_6::HeartbeatRequest::new())
            .await
            .expect("a heartbeat is answered");
    }
    let mut second = boot();
    second.firmware_version = Some("1.3.1".to_owned());
    second.charge_point_serial_number = Some("SN-0001\u{0007}".to_owned());
    handle
        .call(second)
        .await
        .expect("the CSMS answers a second boot");
    handle
        .call(v1_6::SecurityEventNotificationRequest::new(
            "TamperDetectionActivated".to_owned(),
            DateTime::parse("2026-11-20T08:00:00Z").unwrap(),
        ))
        .await
        .expect("a security event is acknowledged, not refused");
    handle
        .call(v1_6::FirmwareStatusNotificationRequest::new(
            v1_6::FirmwareStatus::Installed,
        ))
        .await
        .expect("a firmware status is acknowledged, not refused");

    let known = csmsd.known("CP-1").expect("the station is known");
    let (identity, _) = known.identity.clone().expect("it said what it is");
    assert_eq!(identity.firmware.as_deref(), Some("1.3.1"));
    assert_eq!(
        identity.serial.as_deref(),
        Some("SN-0001"),
        "control characters removed"
    );
    assert_eq!(known.boots.len(), 2);
    assert_eq!(known.firmware.len(), 1, "{:?}", known.firmware);
    assert_eq!(known.firmware[0].from.as_deref(), Some("1.2.0"));
    assert_eq!(known.firmware[0].to, "1.3.1");
    assert_eq!(known.reports.len(), 2, "{:?}", known.reports);

    // Ten heartbeats and two boots wrote exactly one `online`.
    let onlines = csmsd.with_journal(|journal| {
        journal
            .records()
            .unwrap()
            .iter()
            .filter(|record| record.kind == "online")
            .count()
    });
    assert_eq!(onlines, 1);

    // Silent past the heartbeat: offline once, however often the sweep runs.
    // Both sides of the comparison are on the CSMS's own clock, months from the
    // machine's here.
    assert_eq!(csmsd.sweep().unwrap(), 0);
    minutes.store(10, Ordering::SeqCst);
    assert_eq!(
        csmsd.sweep().unwrap(),
        0,
        "two heartbeats, not one second more"
    );
    minutes.store(11, Ordering::SeqCst);
    assert_eq!(csmsd.sweep().unwrap(), 1);
    minutes.store(12, Ordering::SeqCst);
    assert_eq!(csmsd.sweep().unwrap(), 0);
    assert!(matches!(
        csmsd.known("CP-1").unwrap().presence,
        Some(csmsd::journal::Presence::Offline { .. })
    ));
    handle.shutdown(Duration::from_secs(2)).await;
}

/// The meter's identity comes from the signed records of a session that billed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_136_a_billed_session_names_the_meter_that_signed_it() {
    let csmsd = csmsd(registry(), Memory::new());
    let (addr, _server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");
    run_one_session(&handle).await;
    let known = csmsd.known("CP-1").expect("the station is known");
    let (_, (meter, _)) = known.meters.iter().next().expect("one point's meter");
    assert!(meter.serial.is_some(), "{meter:?}");
}

/// A record that does not verify, here against an empty registry, bills nothing and names no
/// meter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_136_an_unverified_record_names_no_meter() {
    let csmsd = csmsd(KeyRegistry::new(), Memory::new());
    let (addr, _server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");
    run_one_session(&handle).await;
    let known = csmsd.known("CP-1").expect("the station is known");
    assert!(known.meters.is_empty(), "{:?}", known.meters);
}
