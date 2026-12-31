//! What happens to a charge when something other than the station's own end
//! decides it: the station is retired, its credential changes, the provider
//! does not answer, a partner asks to stop it, a receiver is down.

mod support;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use csmsd::{Answer, Authorize, Csmsd, Outcome, Presented, Status};
use emob_core::PartyId;
use emob_eichrecht::KeyRegistry;
use emob_service::Actor;
use emob_service::journal::Memory;
use ocpp_kit::transport::Handle;
use ocpp_kit::types::DateTime;
use ocpp_kit::v1_6;
use support::{connect, serve, station, tariff};

/// `empd`, which can be away.
#[derive(Default)]
struct Provider {
    away: AtomicBool,
}

impl Authorize for Provider {
    fn ask<'a>(
        &'a self,
        uid: &'a str,
        _evse: Option<&'a emob_core::EvseId>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Answer> + Send + 'a>> {
        Box::pin(async move {
            if self.away.load(Ordering::SeqCst) {
                return Answer::unanswered("the provider did not answer");
            }
            Answer {
                status: Status::Accepted,
                token: Some(Presented {
                    issuer: PartyId::new("DE", "MSP").unwrap(),
                    uid: uid.to_owned(),
                    token_type: emob_roam::TokenType::Rfid,
                    contract_id: "DE-MSP-C00000001-W".parse().unwrap(),
                }),
                reference: Some("a".repeat(64)),
                ..Answer::invalid("a contract in force")
            }
        })
    }
}

fn csmsd() -> (Arc<Csmsd<Memory>>, Arc<Provider>) {
    let provider = Arc::new(Provider::default());
    let csmsd = Csmsd::open(
        PartyId::new("DE", "ABC").unwrap(),
        KeyRegistry::new(),
        Arc::clone(&provider) as Arc<dyn Authorize>,
        Memory::new(),
        emob_core::TimeZone::utc(),
        emob_service::cloudevent::Emitter::new(
            &emob_service::estate::Deployment::new("http://localhost", "test").unwrap(),
            "csmsd",
        ),
    )
    .expect("the journal folds")
    .pricing(BTreeMap::from([(
        "ad-hoc".to_owned(),
        emob_tariff::TariffHistory::single(tariff()).unwrap(),
    )]));
    csmsd.seed(&[station()]).expect("the station registers");
    (Arc::new(csmsd), provider)
}

fn operator() -> Actor {
    Actor::operator("demo").unwrap()
}

fn start() -> v1_6::StartTransactionRequest {
    v1_6::StartTransactionRequest::new(
        1,
        "HRWWBX8".to_owned(),
        0,
        DateTime::parse("2026-06-01T08:00:00Z").unwrap(),
    )
}

/// A booted station with a charge under way, and that charge's id.
async fn charging(csmsd: &Arc<Csmsd<Memory>>) -> (Handle, String) {
    let (addr, _server) = serve(Arc::clone(csmsd)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(support::boot()).await.expect("a boot");
    let _ = handle.wait_ready().await;
    let started = handle.call(start()).await.expect("a start");
    assert_eq!(
        started.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted
    );
    (handle, started.transaction_id.to_string())
}

async fn ends(handle: &Handle) {
    tokio::time::timeout(Duration::from_secs(10), handle.closed())
        .await
        .expect("the CSMS ends the connection");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retired_station_leaves_no_charge_open_and_no_connection() {
    let (csmsd, _) = csmsd();
    let (handle, transaction) = charging(&csmsd).await;

    csmsd
        .retire(&operator(), "CP-1", "sold with the building")
        .unwrap();

    ends(&handle).await;
    assert!(csmsd.with_state(|state| state.inflight.is_empty()));
    match csmsd.outcomes().last() {
        Some(Outcome::Refused {
            transaction: closed,
            reasons,
            ..
        }) => {
            assert_eq!(closed, &transaction);
            assert!(reasons[0].contains("retired"), "{reasons:?}");
        }
        other => panic!("the charge is not accounted for: {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_password_ends_the_session_the_old_one_opened_and_keeps_the_charge() {
    let (csmsd, _) = csmsd();
    let (handle, _) = charging(&csmsd).await;

    // The address changed: nothing the station was admitted on.
    let mut moved = station();
    moved.location.house_number = "2".to_owned();
    csmsd
        .update(
            &operator(),
            moved.clone(),
            "the bay was renumbered",
            false,
            None,
        )
        .unwrap();
    handle
        .call(v1_6::HeartbeatRequest::new())
        .await
        .expect("still connected");

    csmsd
        .update(&operator(), moved, "the password leaked", true, None)
        .unwrap()
        .expect("a fresh password");
    ends(&handle).await;
    assert_eq!(
        csmsd.with_state(|state| state.inflight.len()),
        1,
        "the station ends its charge when it is back"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_1_6_station_says_the_vehicle_stopped_drawing_in_its_status() {
    let (csmsd, _) = csmsd();
    let (handle, _) = charging(&csmsd).await;
    let status = |status, at: &str| {
        let mut note =
            v1_6::StatusNotificationRequest::new(1, v1_6::ChargePointErrorCode::NoError, status);
        note.timestamp = Some(DateTime::parse(at).unwrap());
        note
    };
    for note in [
        status(v1_6::ChargePointStatus::Charging, "2026-06-01T08:00:10Z"),
        status(v1_6::ChargePointStatus::SuspendedEV, "2026-06-01T09:00:00Z"),
        status(v1_6::ChargePointStatus::SuspendedEV, "2026-06-01T09:05:00Z"),
    ] {
        handle.call(note).await.expect("a status is answered");
    }
    let said: Vec<_> = csmsd.with_state(|state| {
        let open = state.inflight.values().next().expect("the charge is open");
        open.transaction
            .events
            .iter()
            .filter_map(|event| event.activity.map(|activity| (event.at, activity)))
            .collect()
    });
    assert_eq!(
        said.last().copied(),
        Some((
            time::macros::datetime!(2026-06-01 09:00 UTC),
            emob_core::Activity::Parked
        )),
        "once, when it changed: {said:?}"
    );
    handle.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_start_nobody_answered_for_is_asked_again() {
    let (csmsd, provider) = csmsd();
    let (addr, _server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(support::boot()).await.expect("a boot");
    let _ = handle.wait_ready().await;

    provider.away.store(true, Ordering::SeqCst);
    let first = handle.call(start()).await.expect("an answer");
    assert_ne!(
        first.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted
    );

    provider.away.store(false, Ordering::SeqCst);
    let again = handle.call(start()).await.expect("an answer");
    assert_eq!(
        again.id_tag_info.status,
        v1_6::AuthorizationStatus::Accepted
    );
    assert_eq!(
        again.transaction_id, first.transaction_id,
        "the same start, the same number"
    );
    assert_eq!(csmsd.with_state(|state| state.inflight.len()), 1);
    handle.shutdown(Duration::from_secs(1)).await;
}

/// A station's clock counts whole seconds: a driver who ends a charge and starts
/// the next in the same second has started a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_equal_start_after_the_end_is_a_new_charge() {
    let (csmsd, _) = csmsd();
    let (addr, _server) = serve(Arc::clone(&csmsd)).await;
    let handle = connect(&addr, "CP-1");
    handle.call(support::boot()).await.expect("a boot");
    let _ = handle.wait_ready().await;

    let first = handle.call(start()).await.expect("an answer");
    let resent = handle.call(start()).await.expect("an answer");
    assert_eq!(resent.transaction_id, first.transaction_id, "still running");
    handle
        .call(v1_6::StopTransactionRequest::new(
            0,
            start().timestamp,
            first.transaction_id,
        ))
        .await
        .expect("an answer");

    let next = handle.call(start()).await.expect("an answer");
    assert_eq!(next.id_tag_info.status, v1_6::AuthorizationStatus::Accepted);
    assert_ne!(next.transaction_id, first.transaction_id);
    handle.shutdown(Duration::from_secs(1)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partner_stops_its_own_drivers_charge_and_no_other() {
    let (csmsd, _) = csmsd();
    let (handle, transaction) = charging(&csmsd).await;
    let stranger = PartyId::new("DE", "XYZ").unwrap();
    let theirs = PartyId::new("DE", "MSP").unwrap();
    let roamd = Actor::service("roamd");

    let refused = csmsd
        .remote_stop(&roamd, "CP-1", &transaction, Some(&stranger))
        .await
        .unwrap_err();
    let unknown = csmsd
        .remote_stop(&roamd, "CP-1", "999", Some(&stranger))
        .await
        .unwrap_err();
    assert_eq!(refused.field, "transaction");
    assert_eq!(
        (refused.reason, unknown.reason),
        (
            format!("{transaction} is not running at CP-1"),
            "999 is not running at CP-1".to_owned()
        ),
        "a stranger learns nothing"
    );
    // Its own provider reaches the station, which here supports no such call.
    let reached = csmsd
        .remote_stop(&roamd, "CP-1", &transaction, Some(&theirs))
        .await
        .unwrap_err();
    assert_eq!(reached.field, "station");
    handle.shutdown(Duration::from_secs(1)).await;
}
