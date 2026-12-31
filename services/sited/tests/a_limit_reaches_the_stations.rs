//! End to end: a control box writes a limit over SHIP and TLS, `sited` shares it, `csmsd`
//! sends it, and stations on OCPP 1.6 and 2.0.1 draw no more.
//!
//! The site is the example estate's: two 11 kW points under one setpoint, which are owed
//! 7.56 kW together `[BK6-22-300 Ziff. 4.5.2]`. A control box that asks for 4.2 kW is
//! acknowledged, and the site goes down to its Mindestleistung.

#[path = "../examples/control_box/guard.rs"]
mod guard;
mod support;

use guard::Grid;
use ocpp_kit::Version;
use rust_decimal::Decimal;
use sited::journal::LpcState;
use support::{Charger, GridOperator, Manners, Site, TOKEN, ask, get, kw, pass, until};

const FOUR_TWO: Grid = Grid::AtMost(4_200, None);

fn drawn(stations: &[&Charger]) -> Decimal {
    stations.iter().map(|station| station.draws()).sum()
}

fn site_state(sited: &sited::daemon::Running) -> LpcState {
    sited.controller.view().state
}

/// Every point takes this site's limits.
fn controlled(sited: &sited::daemon::Running) -> bool {
    sited.controller.view().points.iter().all(|p| p.controlled)
}

/// Both points charging at full power, the control box there.
async fn running(
    site: &Site,
) -> (
    csmsd::daemon::Running,
    sited::daemon::Running,
    GridOperator,
    Charger,
    Charger,
) {
    let csmsd = site.csmsd().await;
    let sited = site.sited().await;
    let mut grid = site.control_box(&sited, Grid::Free);
    let one = Charger::connect(site, &csmsd, "DEPOT-1", Version::V1_6).await;
    let two = Charger::connect(site, &csmsd, "DEPOT-2", Version::V2_0_1).await;
    grid.hears("accepted full power").await;
    one.plug_in().await;
    two.plug_in().await;
    until("full power at both points", || {
        controlled(&sited) && one.draws() > kw("10.9") && two.draws() > kw("10.9")
    })
    .await;
    (csmsd, sited, grid, one, two)
}

#[tokio::test]
async fn sr_507_a_limit_outlives_silence_and_a_restart_and_ends_with_a_release() {
    let site = Site::new().await;
    let (csmsd, sited, mut grid, one, two) = running(&site).await;
    assert_eq!(site_state(&sited), LpcState::Released);

    // The grid operator limits the site.
    let written = std::time::Instant::now();
    grid.says(FOUR_TWO);
    grid.hears("accepted 4200 W").await;
    until("the site within its limit", || {
        let points = sited.controller.view().points;
        points.iter().map(|p| p.allowed_kw).sum::<Decimal>() <= kw("7.56")
    })
    .await;
    let took = written.elapsed();
    println!("written, shared and confirmed by both stations in {took:?}");
    assert!(took < std::time::Duration::from_secs(2), "{took:?}");
    pass(5).await;
    let total = drawn(&[&one, &two]);
    assert!(total <= kw("7.56") && total > kw("4"), "{total} kW");
    until("both still charging", || {
        one.draws() > Decimal::ZERO && two.draws() > Decimal::ZERO
    })
    .await;
    let view = sited.controller.view();
    assert_eq!(view.state, LpcState::Limited);
    assert_eq!(view.limit_kw, Some(kw("4.2")));
    assert_eq!(view.ceiling_kw, kw("7.56"));

    // It holds for as long as the control box says nothing else.
    pass(900).await;
    assert_eq!(site_state(&sited), LpcState::Limited);
    assert!(drawn(&[&one, &two]) <= kw("7.56"));

    // sited is restarted, and the control box is not there.
    let events = sited.controller.records().unwrap().len();
    grid.silent().await;
    sited.kill().await;
    let sited = site.sited().await;
    assert!(sited.controller.records().unwrap().len() >= events);
    pass(300).await;
    let view = sited.controller.view();
    assert!(view.held, "no control box spoke: {view:?}");
    assert_eq!(view.ceiling_kw, kw("7.56"), "a restart lifts no limit");
    assert!(drawn(&[&one, &two]) <= kw("7.56"));

    // The control box is back, then silent: the failsafe.
    let mut grid = site.control_box(&sited, FOUR_TWO);
    grid.hears("accepted 4200 W").await;
    assert!(!sited.controller.view().held);
    grid.silent().await;
    pass(130).await;
    assert_eq!(site_state(&sited), LpcState::Failsafe);
    pass(600).await;
    assert!(drawn(&[&one, &two]) <= kw("7.56"));

    // Released.
    let mut grid = site.control_box(&sited, Grid::Free);
    grid.hears("accepted full power").await;
    until("full power again", || {
        site_state(&sited) == LpcState::Released && drawn(&[&one, &two]) > kw("21.8")
    })
    .await;

    // Everything is in the evidence, behind the site's token alone.
    let day = |at: time::OffsetDateTime| {
        at.to_offset(time::UtcOffset::UTC)
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap()
    };
    let now = (site.clock)();
    let path = format!(
        "/v1/sited/evidence?from={}&to={}",
        day(now - time::Duration::days(1)),
        day(now + time::Duration::minutes(1))
    );
    let staff = emob_service::idp::bearer("leitstelle", &["read", "write"]);
    for other in [staff, "service-token", ""] {
        assert_eq!(get(&sited, &path, other).await.0, 401);
        assert_eq!(get(&sited, "/v1/sited", other).await.0, 401);
        assert_eq!(get(&sited, "/v1/sited/head", other).await.0, 401);
    }
    let (status, evidence) = get(&sited, &path, TOKEN).await;
    assert_eq!(status, 200, "{evidence}");
    for said in [
        "Vorgabe der Steuerbox;;;4,2;;;angenommen;",
        "Zustand: begrenzt;;;4,2;7,56;",
        "Leistung an Ladepunkt;DEPOT-1;DE*ABC*E00101;",
        "Leistung an Ladepunkt;DEPOT-2;DE*ABC*E00102;",
        "Zustand: Rückfall, Steuerbox stumm",
        "Freigabe der Steuerbox",
        "Steuerung gestartet;;;4,2;",
    ] {
        assert!(evidence.contains(said), "{said}\n{evidence}");
    }
    csmsd.kill().await;
}

#[tokio::test]
async fn sr_509_stations_fall_to_the_failsafe_when_nobody_steers_them() {
    let site = Site::new().await;
    let (csmsd, sited, _grid, one, two) = running(&site).await;

    // sited dies at full power.
    sited.kill().await;
    pass(290).await;
    assert!(drawn(&[&one, &two]) > kw("21.8"), "until the lease is over");
    pass(80).await;
    let total = drawn(&[&one, &two]);
    assert!(total <= kw("7.56"), "{total} kW with nobody steering");
    csmsd.kill().await;
}

#[tokio::test]
async fn sr_509_a_station_that_forgot_its_limit_is_told_again_without_sited() {
    let site = Site::new().await;
    let (csmsd, sited, _grid, one, two) = running(&site).await;
    sited.kill().await;
    pass(370).await;
    // A new board in the same place: no profile, and nobody steers the site.
    two.handle.shutdown(std::time::Duration::from_secs(1)).await;
    let new = Charger::connect(&site, &csmsd, "DEPOT-2", Version::V2_0_1).await;
    pass(10).await;
    new.plug_in().await;
    until("the car charging", || new.draws() > Decimal::ZERO).await;
    pass(5).await;
    let total = drawn(&[&one, &new]);
    assert!(total <= kw("7.56"), "{total} kW with nobody steering");
}

#[tokio::test]
async fn sr_509_a_dead_csms_leaves_no_station_unlimited() {
    let site = Site::new().await;
    let (csmsd, sited, _grid, mut one, two) = running(&site).await;
    site.stop_csmsd(csmsd, &[&one, &two]).await;
    pass(370).await;
    let total = drawn(&[&one, &two]);
    assert!(total <= kw("7.56"), "{total} kW with no CSMS");
    assert!(!sited.controller.view().csms.connected);

    // It comes back with one station: that one is steered again, and the other
    // is counted with what it may be drawing.
    let csmsd = site.csmsd().await;
    one.reconnect(&csmsd).await;
    until("the station steered again", || {
        let points = sited.controller.view().points;
        points[0].controlled && !points[1].connected
    })
    .await;
    let points = sited.controller.view().points;
    assert_eq!(points[1].allowed_kw, points[1].standing_kw);
}

const LIMIT: &str = r#"{"standing_kw":"5","now_kw":"11","lease_seconds":300}"#;

#[tokio::test]
async fn sr_508_the_token_of_a_site_limits_its_own_stations_and_nothing_else_does() {
    let site = Site::new().await;
    let csmsd = site.csmsd().await;
    let _one = Charger::connect(&site, &csmsd, "DEPOT-1", Version::V1_6).await;
    let view = "/v1/csmsd/sites/betriebshof";
    let limit = |station: &str| format!("{view}/stations/{station}/limit");
    while !ask(&csmsd, "GET", view, TOKEN, "")
        .await
        .1
        .contains(r#""link":""#)
    {
        pass(1).await;
    }

    let staff = emob_service::idp::bearer("leitstelle", &["read", "write"]);
    for other in [staff, "service-token", ""] {
        assert_eq!(ask(&csmsd, "GET", view, other, "").await.0, 401);
        assert_eq!(
            ask(&csmsd, "PUT", &limit("DEPOT-1"), other, LIMIT).await.0,
            401
        );
    }
    // Another site, and a station of the estate that is not at this one.
    let elsewhere = "/v1/csmsd/sites/elsewhere";
    assert_eq!(ask(&csmsd, "GET", elsewhere, TOKEN, "").await.0, 401);
    assert_eq!(
        ask(&csmsd, "PUT", &limit("CP-0001"), TOKEN, LIMIT).await.0,
        404
    );
    // And the site's token opens nothing else of the CSMS.
    for path in ["/v1/csmsd/stations", "/v1/csmsd/head"] {
        let (status, _) = ask(&csmsd, "GET", path, TOKEN, "").await;
        assert!(matches!(status, 401 | 403), "{path}: {status}");
    }

    let (status, said) = ask(&csmsd, "PUT", &limit("DEPOT-1"), TOKEN, LIMIT).await;
    assert_eq!(status, 200, "{said}");
    assert!(said.contains(r#""confirmed":true"#), "{said}");
}

#[tokio::test]
async fn sr_512_a_limit_outside_its_bounds_is_refused_and_a_view_waits_no_longer_than_it_may() {
    let site = Site::new().await;
    let csmsd = site.csmsd().await;
    let view = "/v1/csmsd/sites/betriebshof";
    let limit = format!("{view}/stations/DEPOT-1/limit");
    for (order, field) in [
        (
            r#"{"standing_kw":"-1","now_kw":null,"lease_seconds":300}"#,
            "standing_kw",
        ),
        (
            r#"{"standing_kw":"5","now_kw":"11.1","lease_seconds":300}"#,
            "now_kw",
        ),
        (
            r#"{"standing_kw":"5","now_kw":"5","lease_seconds":59}"#,
            "lease_seconds",
        ),
        (
            r#"{"standing_kw":"5","now_kw":"5","lease_seconds":601}"#,
            "lease_seconds",
        ),
        (
            r#"{"standing_kw":"5","now_kw":"5","lease_seconds":300,"forever":true}"#,
            "forever",
        ),
    ] {
        let (status, said) = ask(&csmsd, "PUT", &limit, TOKEN, order).await;
        assert!(status == 422 && said.contains(field), "{status} {said}");
    }

    let (_, now) = ask(&csmsd, "GET", view, TOKEN, "").await;
    let now: serde_json::Value = serde_json::from_str(&now).unwrap();
    let wait = format!(
        "{view}?after={}&wait=86400",
        now["version"].as_str().unwrap()
    );
    let (waited, ()) = tokio::join!(ask(&csmsd, "GET", &wait, TOKEN, ""), pass(40));
    assert_eq!(waited.0, 200, "{}", waited.1);
}

#[tokio::test]
async fn sr_510_a_station_that_refuses_or_is_silent_is_counted_at_its_worst() {
    let site = Site::new().await;
    let (_csmsd, sited, mut grid, one, two) = running(&site).await;
    for manners in [Manners::Refuses, Manners::Silent] {
        two.behaves(manners);
        grid.says(FOUR_TWO);
        grid.hears("accepted 4200 W").await;
        // Two at eleven leave nothing for the first: it is stopped.
        until("the obedient station stopped", || {
            let points = sited.controller.view().points;
            points[0].allowed_kw == Decimal::ZERO && !points[1].controlled
        })
        .await;
        pass(5).await;
        assert_eq!(one.draws(), Decimal::ZERO);
        let disobedient = &sited.controller.view().points[1];
        assert!(disobedient.allowed_kw >= kw("11"), "{disobedient:?}");

        two.behaves(Manners::Obeys);
        // It is asked again after a quarter of a minute.
        pass(20).await;
        until("both within the limit", || {
            let points = sited.controller.view().points;
            points.iter().all(|p| p.controlled)
                && points.iter().map(|p| p.allowed_kw).sum::<Decimal>() <= kw("7.56")
        })
        .await;
        grid.says(Grid::Free);
        grid.hears("accepted full power").await;
        until("full power", || drawn(&[&one, &two]) > kw("21.8")).await;
    }
}

#[tokio::test]
async fn power_follows_the_cars() {
    let site = Site::new().await;
    let (_csmsd, sited, mut grid, one, two) = running(&site).await;
    grid.says(FOUR_TWO);
    grid.hears("accepted 4200 W").await;
    until("shared", || drawn(&[&one, &two]) <= kw("7.56")).await;
    let shared = one.draws();

    two.unplug().await;
    until("the whole limit for the one that is left", || {
        one.draws() > kw("7.4")
    })
    .await;
    assert!(shared < kw("7"));

    two.plug_in().await;
    // Not a moment above the limit while the second car starts.
    for _ in 0..50 {
        assert!(drawn(&[&one, &two]) <= kw("7.56"));
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    until("both charging", || two.draws() > Decimal::ZERO).await;
    assert_eq!(site_state(&sited), LpcState::Limited);
}

#[tokio::test]
async fn sr_504_only_the_control_box_of_the_estate_is_admitted() {
    let site = Site::new().await;
    let sited = site.sited().await;
    let stranger =
        eebus::cert::self_signed(eebus::cert::CertParams::new("another-control-box")).unwrap();
    let mut stranger = GridOperator::dial(stranger, &site, &sited, FOUR_TWO);
    let mut refused = false;
    for _ in 0..300 {
        while let Ok(said) = stranger.told.try_recv() {
            assert!(!said.starts_with("accepted"), "{said}");
            refused |= said.contains("failed") || said.contains("disconnected");
        }
        if refused {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(refused, "the stranger was told no");
    let view = sited.controller.view();
    assert!(!view.control_box.connected);
    assert_eq!(
        view.limit_kw,
        None.or(view.limit_kw).filter(|kw| *kw == view.failsafe_kw)
    );
}
