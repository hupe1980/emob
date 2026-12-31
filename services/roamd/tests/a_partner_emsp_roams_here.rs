//! A partner eMSP's driver at an emob station: its cards held, the tap answered, the
//! session sent to it alone, and its commands gated.
//!
//! The partner is a small HTTP server that records what it is sent and answers real-time
//! authorisation after a delay a test chooses; `csmsd` is another, answering its public
//! points and a remote start.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emob_core::{PartyId, Role};
use emob_service::Actor;
use emob_service::journal::Store;
use ocpi_kit::server::{
    AuthenticatedPeer, CommandsReceiver, LocationsSender, RequestContext, SessionsSender,
    TokensReceiver,
};
use ocpi_kit::transport::{PageQuery, RequestIds, TokenRole};
use ocpi_kit::types::PartyRef;
use ocpi_kit::v2_3_0::commands::{Command, CommandResponseType};
use ocpi_kit::v2_3_0::tokens::Token;
use roamd::Roamd;
use roamd::cpo::{Ask, Cpo, SessionError, authorize};
use roamd::node::{Event, Node};
use roamd::peering::{Endpoint, Registration};
use roamd::reach::ReachBack;
use serde_json::{Value, json};

type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

fn data_key() -> emob_service::vault::DataKey {
    emob_service::vault::DataKey::from_bytes(&[7; 32])
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("roamd-cpo-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Every byte under `dir`: the journal, its head and its spool.
fn bytes_under(dir: &std::path::Path) -> Vec<u8> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(bytes_under(&path));
        } else {
            all.extend(std::fs::read(&path).unwrap());
        }
    }
    all
}

fn registry() -> emob_roam::PartnerRegistry {
    emob_roam::PartnerRegistry::new("DE*EMB".parse().unwrap())
        .with(emob_roam::Partner::emsp("DE*EMT".parse().unwrap()))
        .with(emob_roam::Partner::emsp("NL*XYZ".parse().unwrap()))
}

const EVSE: &str = "DE*EMB*E0001";

/// A partner platform: records every request, answers authorisation after
/// `delay` with `allowed`.
async fn partner(delay: Duration, allowed: &'static str) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let recorded = Arc::clone(&seen);
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, uri: axum::http::Uri, body: axum::body::Bytes| {
            let recorded = Arc::clone(&recorded);
            async move {
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let path = uri.path().to_owned();
                recorded
                    .lock()
                    .unwrap()
                    .push((method.to_string(), path.clone(), payload));
                let data = if path.ends_with("/authorize") {
                    tokio::time::sleep(delay).await;
                    json!({ "allowed": allowed, "token": card("DE", "EMT", "04C0FFEE000002", "ALLOWED", true),
                            "authorization_reference": "PARTNER-REF-1" })
                } else if method == axum::http::Method::GET && path.ends_with("/tokens") {
                    json!([])
                } else {
                    Value::Null
                };
                axum::Json(json!({ "data": data, "status_code": 1000,
                                   "timestamp": "2026-12-04T10:00:00Z" }))
            }
        },
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{addr}"), seen)
}

/// `csmsd`: one public point, and a station that answers a remote start with
/// `answer`.
async fn csmsd(answer: Value) -> (String, Seen) {
    let seen: Seen = Arc::default();
    let recorded = Arc::clone(&seen);
    let point = json!({
        "fully_renewable": true,
        "identity": "CP-1",
        "evse": EVSE,
        "rated_power_kw": "150",
        "connector": "iec62196_t2_combo",
        "location": { "id": "site-1", "name": "Autohof Nord", "street": "Hauptstraße",
                      "house_number": "1", "postal_code": "10115", "city": "Berlin",
                      "country": "DE", "latitude": "52.52", "longitude": "13.40",
                      "time_zone": "Europe/Berlin" },
        "tariff": "ad-hoc",
        "version": 1,
        "site_version": 1,
        "changed_at": "2026-12-01T10:00:00Z",
        "status_changed_at": "2026-12-04T09:00:00Z",
        "observation": { "status": "Available", "at": "2026-12-04T09:00:00Z" },
    });
    let app = axum::Router::new()
        .route(
            "/v1/csmsd/points",
            axum::routing::get(move || {
                let point = point.clone();
                async move { axum::Json(json!({ "revision": 1, "points": [point], "next": null })) }
            }),
        )
        .fallback(move |uri: axum::http::Uri, body: axum::body::Bytes| {
            let recorded = Arc::clone(&recorded);
            let answer = answer.clone();
            async move {
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                recorded
                    .lock()
                    .unwrap()
                    .push(("POST".into(), uri.path().to_owned(), payload));
                axum::Json(answer)
            }
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{addr}"), seen)
}

fn card(country: &str, party: &str, uid: &str, whitelist: &str, valid: bool) -> Value {
    json!({
        "country_code": country, "party_id": party, "uid": uid, "type": "RFID",
        "contract_id": format!("{country}-{party}-C12345678-X"), "issuer": "Partner eMSP",
        "valid": valid, "whitelist": whitelist, "last_updated": "2026-12-04T08:00:00Z",
    })
}

fn token(country: &str, party: &str, uid: &str, whitelist: &str, valid: bool) -> Token {
    serde_json::from_value(card(country, party, uid, whitelist, valid)).unwrap()
}

fn registration(peer: &str, role: Role, base: &str) -> Registration {
    let endpoint = |module: &str, role: &str, path: &str| Endpoint {
        module: module.into(),
        role: role.into(),
        url: format!("{base}/{path}"),
    };
    Registration {
        peer_id: peer.to_owned(),
        incoming: data_key().digest(roamd::peering::INCOMING, peer.as_bytes()),
        outgoing: data_key().seal_str(roamd::peering::OUTGOING, "token-b-of-the-partner"),
        raw_token: false,
        versions_url: format!("{base}/versions"),
        version: "2.3.0".into(),
        endpoints: vec![
            endpoint("tokens", "SENDER", "tokens"),
            endpoint("sessions", "RECEIVER", "sessions"),
            endpoint("locations", "RECEIVER", "locations"),
            endpoint("tariffs", "RECEIVER", "tariffs"),
            endpoint("commands", "SENDER", "commands"),
        ],
        roles: vec![(peer.parse().unwrap(), role)],
    }
}

fn context(peer: &str) -> RequestContext {
    let party: PartyId = peer.parse().unwrap();
    RequestContext {
        peer: AuthenticatedPeer {
            peer_id: peer.to_owned(),
            role: TokenRole::C,
            roles: vec![ocpi_kit::v2_3_0::credentials::PartyRole::new(
                PartyRef::new(party.country_code(), party.party_id()).unwrap(),
                ocpi_kit::v2_3_0::types::Role::Emsp,
            )],
            version: ocpi_kit::VersionNumber::V2_3_0,
        },
        ids: RequestIds::generate(),
        routing: None,
        endpoint: "https://cpo.example/ocpi/2.3.0/receiver/tokens"
            .parse()
            .unwrap(),
        lossy: ocpi_kit::convert::Lossy::none(),
    }
}

struct World {
    node: Arc<Mutex<Node<Store>>>,
    cpo: Cpo<Store>,
    partner: Seen,
    csmsd: Seen,
    dir: std::path::PathBuf,
}

/// Who emob is, and its one tariff.
fn estate() -> (
    emob_service::estate::Parties,
    std::collections::BTreeMap<String, emob_tariff::TariffHistory>,
) {
    let parties = emob_service::estate::Parties {
        operator: "DE*EMB".parse().unwrap(),
        provider: "DE*EMP".parse().unwrap(),
    };
    let spec: emob_service::estate::TariffSpec = serde_json::from_value(json!({
        "id": "ad-hoc", "currency": "EUR", "time_zone": "Europe/Berlin",
        "energy": "0.49", "vat": "19",
    }))
    .unwrap();
    (parties, emob_service::estate::histories(&[spec]).unwrap())
}

/// `world` after its process ended and another opened the same journal.
fn restarted(world: World) -> World {
    let World {
        node,
        cpo,
        partner,
        csmsd,
        dir,
    } = world;
    drop(cpo);
    drop(node);
    let key = Arc::new(data_key());
    let journal = Store::options()
        .signed(emob_service::head::SigningKey::from_seed(&[3; 32], "roamd"))
        .sealed(Arc::clone(&key), "roamd/journal")
        .file(&dir)
        .unwrap();
    let node = Node::open(Roamd::new(registry()), journal, key).unwrap();
    let node = Arc::new(Mutex::new(node));
    let cpo = Cpo::reaching(
        Arc::clone(&node),
        "DE*EMB".parse().unwrap(),
        "http://127.0.0.1:9",
        "service".into(),
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .unwrap();
    World {
        node,
        cpo,
        partner,
        csmsd,
        dir,
    }
}

/// emob as CPO `DE*EMB`, with an eMSP partner `DE*EMT` at `partner_base`, an
/// eMSP `NL*XYZ` and a CPO-only `BE*CPO` registered.
async fn world(name: &str, delay: Duration, allowed: &'static str, reach: ReachBack) -> World {
    world_where_the_station_says(name, delay, allowed, reach, json!({ "status": "Accepted" })).await
}

async fn world_where_the_station_says(
    name: &str,
    delay: Duration,
    allowed: &'static str,
    reach: ReachBack,
    answer: Value,
) -> World {
    let (partner_base, partner_seen) = partner(delay, allowed).await;
    let (other_base, _) = partner(Duration::ZERO, "ALLOWED").await;
    let (csmsd_base, csmsd_seen) = csmsd(answer).await;
    let dir = scratch(name);
    let key = Arc::new(data_key());
    let journal = Store::options()
        .signed(emob_service::head::SigningKey::from_seed(&[3; 32], "roamd"))
        .sealed(Arc::clone(&key), "roamd/journal")
        .file(&dir)
        .unwrap();
    let mut node = Node::open(Roamd::new(registry()), journal, key).unwrap();
    node.register(
        &Actor::Estate,
        registration("DE*EMT", Role::Emsp, &partner_base),
    )
    .unwrap();
    node.register(
        &Actor::Estate,
        registration("NL*XYZ", Role::Emsp, &other_base),
    )
    .unwrap();
    node.register(
        &Actor::Estate,
        registration("BE*CPO", Role::Cpo, &other_base),
    )
    .unwrap();
    let node = Arc::new(Mutex::new(node));
    let cpo = Cpo::reaching(
        Arc::clone(&node),
        "DE*EMB".parse().unwrap(),
        &csmsd_base,
        "service".into(),
        reach,
    )
    .unwrap();
    let (parties, tariffs) = estate();
    cpo.refresh(&parties, &tariffs).await.unwrap();
    World {
        node,
        cpo,
        partner: partner_seen,
        csmsd: csmsd_seen,
        dir,
    }
}

fn hold(world: &World, peer: &str, token: Token) {
    let issuer = format!(
        "{}*{}",
        token.country_code.as_str(),
        token.party_id.as_str()
    );
    world
        .node
        .lock()
        .unwrap()
        .note(
            &Actor::Estate,
            Event::CardHeld {
                peer_id: peer.into(),
                card: emob_service::journal::Personal::new(
                    format!("{issuer}/{}", token.uid.as_str()),
                    Box::new(token),
                ),
            },
        )
        .unwrap();
}

fn asked_issuer(world: &World) -> usize {
    world
        .partner
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, path, _)| path.ends_with("/authorize"))
        .count()
}

// 051-ocpi-cpo-side/SR-390
#[tokio::test]
async fn sr_390_a_partner_holds_only_cards_it_issues() {
    let world = world(
        "w0",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    let own = PartyRef::new("DE", "EMT").unwrap();
    let other = PartyRef::new("NL", "XYZ").unwrap();
    let refused = world
        .cpo
        .put_token(
            other.clone(),
            token("NL", "XYZ", "04BAD0000001", "ALWAYS", true),
            context("DE*EMT"),
        )
        .await;
    assert!(refused.is_err(), "a card of a party DE*EMT did not declare");
    let smuggled = world
        .cpo
        .put_token(
            own.clone(),
            token("NL", "XYZ", "04BAD0000002", "ALWAYS", true),
            context("DE*EMT"),
        )
        .await;
    assert!(
        smuggled.is_err(),
        "the card's own party has to be the one in the URL"
    );
    let by_a_cpo = world
        .cpo
        .put_token(
            own.clone(),
            token("DE", "EMT", "04C0FFEE000001", "ALWAYS", true),
            context("BE*CPO"),
        )
        .await;
    assert!(by_a_cpo.is_err(), "a CPO-only partner pushes no cards here");
    world
        .cpo
        .put_token(
            own.clone(),
            token("DE", "EMT", "04C0FFEE000001", "ALWAYS", true),
            context("DE*EMT"),
        )
        .await
        .expect("its own card is held");
    // A patch is applied by emob, after the kit has held the URL to the body:
    // one that renames the card, or moves it to another party, is refused.
    for (field, value) in [("uid", "04BAD0000003"), ("party_id", "XYZ")] {
        let renamed = world
            .cpo
            .patch_token(
                own.clone(),
                "04C0FFEE000001".into(),
                None,
                ocpi_kit::transport::Patch::from_value(
                    json!({ field: value, "last_updated": "2026-12-18T10:00:00Z" }),
                ),
                context("DE*EMT"),
            )
            .await;
        let refused = format!("{:?}", renamed.expect_err("a patch renaming the card"));
        assert!(refused.contains("2001"), "{field}: {refused}");
    }

    for uid in ["04BAD0000001", "04BAD0000002", "04BAD0000003"] {
        let answer = authorize(
            &world.cpo,
            &Ask {
                uid: uid.into(),
                evse: Some(EVSE.into()),
                within_ms: 2000,
            },
        )
        .await;
        assert_eq!(answer["status"], "Unknown", "{uid} was never held");
    }
    let answer = authorize(
        &world.cpo,
        &Ask {
            uid: "04c0ffee000001".into(),
            evse: Some(EVSE.into()),
            within_ms: 2000,
        },
    )
    .await;
    assert_eq!(
        answer["status"], "Accepted",
        "case does not matter: {answer}"
    );
    assert_eq!(answer["token"]["issuer"], "DE*EMT");
    assert_eq!(answer["token"]["contract_id"], "DE-EMT-C12345678-X");
    assert_eq!(answer["reference"].as_str().map(str::len), Some(64));
}

// 051-ocpi-cpo-side/SR-391 051-ocpi-cpo-side/SR-392
#[tokio::test]
async fn sr_391_sr_392_the_whitelist_decides_who_is_asked_and_a_slow_issuer_does_not_stall_a_tap() {
    let slow = world(
        "w1",
        Duration::from_secs(5),
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    hold(
        &slow,
        "DE*EMT",
        token("DE", "EMT", "04A0000000001", "ALWAYS", true),
    );
    hold(
        &slow,
        "DE*EMT",
        token("DE", "EMT", "04A0000000002", "ALLOWED", true),
    );
    hold(
        &slow,
        "DE*EMT",
        token("DE", "EMT", "04A0000000003", "NEVER", true),
    );
    hold(
        &slow,
        "DE*EMT",
        token("DE", "EMT", "04A0000000004", "ALWAYS", false),
    );

    let always = authorize(
        &slow.cpo,
        &Ask {
            uid: "04A0000000001".into(),
            evse: Some(EVSE.into()),
            within_ms: 2000,
        },
    )
    .await;
    assert_eq!(always["status"], "Accepted");
    assert_eq!(
        asked_issuer(&slow),
        0,
        "ALWAYS is answered from the held list"
    );
    let invalid = authorize(
        &slow.cpo,
        &Ask {
            uid: "04A0000000004".into(),
            evse: None,
            within_ms: 2000,
        },
    )
    .await;
    assert_eq!(invalid["status"], "Blocked", "a held card marked invalid");

    let started = Instant::now();
    let allowed = authorize(
        &slow.cpo,
        &Ask {
            uid: "04A0000000002".into(),
            evse: Some(EVSE.into()),
            within_ms: 2000,
        },
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the budget held: {:?}",
        started.elapsed()
    );
    assert_eq!(
        allowed["status"], "Accepted",
        "ALLOWED falls back to the held list: {allowed}"
    );

    let started = Instant::now();
    let never = authorize(
        &slow.cpo,
        &Ask {
            uid: "04A0000000003".into(),
            evse: Some(EVSE.into()),
            within_ms: 2000,
        },
    )
    .await;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert_eq!(
        never["status"], "Invalid",
        "NEVER without the issuer: {never}"
    );
    assert!(never["token"].is_null(), "a refusal names nobody");

    let unknown = authorize(
        &slow.cpo,
        &Ask {
            uid: "04FFFFFFFFFFF".into(),
            evse: None,
            within_ms: 2000,
        },
    )
    .await;
    assert_eq!(unknown["status"], "Unknown");

    // A prompt issuer decides, and its reference is carried.
    let prompt = world(
        "w2",
        Duration::ZERO,
        "BLOCKED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    hold(
        &prompt,
        "DE*EMT",
        token("DE", "EMT", "04A0000000002", "ALLOWED", true),
    );
    let blocked = authorize(
        &prompt.cpo,
        &Ask {
            uid: "04A0000000002".into(),
            evse: Some(EVSE.into()),
            within_ms: 2000,
        },
    )
    .await;
    assert_eq!(blocked["status"], "Blocked", "{blocked}");
    assert_eq!(asked_issuer(&prompt), 1);
}

fn changed(uid: &str, issuer: &str, state: &str) -> emob_events::session::Changed {
    serde_json::from_value(json!({
        "session": "77",
        "station": "CP-1",
        "location": "site-1",
        "evse": EVSE,
        "card": { "issuer": issuer, "uid": uid, "token_type": "Rfid",
                  "contract_id": format!("{}-C12345678-X", issuer.replace('*', "-")) },
        "authorization_reference": "PARTNER-REF-1",
        "state": state,
        "started_at": "2026-12-04T10:00:00Z",
        "kwh": "12.5",
        "currency": "EUR",
        "at": "2026-12-04T10:05:00Z",
    }))
    .unwrap()
}

// 051-ocpi-cpo-side/SR-395 051-ocpi-cpo-side/SR-396
#[tokio::test]
async fn sr_395_sr_396_a_session_goes_to_its_cards_issuer_alone_and_its_card_stays_in_the_spool() {
    let world = world(
        "w3",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    hold(
        &world,
        "DE*EMT",
        token("DE", "EMT", "04C0FFEE000001", "ALWAYS", true),
    );
    world
        .cpo
        .session_changed(&changed("04C0FFEE000001", "DE*EMT", "active"))
        .unwrap();

    let own = SessionsSender::list(&world.cpo, PageQuery::default(), context("DE*EMT"))
        .await
        .unwrap();
    assert_eq!(own.items.len(), 1);
    let session = &own.items[0];
    assert_eq!(
        session.id.as_str(),
        "77",
        "the transaction id, as the record's session_id"
    );
    assert_eq!(session.location_id.as_str(), "site-1");
    assert_eq!(
        session.connector_id.as_str(),
        "1",
        "numbered as the Location numbers it"
    );
    let other = SessionsSender::list(&world.cpo, PageQuery::default(), context("NL*XYZ"))
        .await
        .unwrap();
    assert!(
        other.items.is_empty(),
        "another eMSP reads none of DE*EMT's sessions"
    );

    world.cpo.drain_to("DE*EMT").await;
    let pushed: Vec<_> = world
        .partner
        .lock()
        .unwrap()
        .iter()
        .filter(|(method, path, _)| method == "PUT" && path.contains("/sessions/"))
        .cloned()
        .collect();
    assert_eq!(pushed.len(), 1, "PUT once to the issuer");
    assert_eq!(pushed[0].1, "/sessions/DE/EMB/77");
    assert_eq!(pushed[0].2["status"], "ACTIVE");
    assert_eq!(pushed[0].2["kwh"], 12.5);

    // A card nobody here issues: nothing is sent, and nobody is told.
    assert!(
        world
            .cpo
            .session_changed(&changed("04FFFF", "FR*NOB", "active"))
            .is_err()
    );

    // Neither the held card nor the session's card is anywhere on disk in
    // clear: both are personal values, sealed in the spool.
    let disk = bytes_under(&world.dir);
    assert!(!disk.is_empty());
    let found = disk.windows(14).any(|w| w == b"04C0FFEE000001");
    assert!(
        !found,
        "a partner card's uid is not in the journal in clear"
    );
}

/// OCPI 2.1.1 embeds the Location where later versions name it: a partner on
/// it reads the published address and the connector used
/// `[OCPI 2.1.1 §mod_sessions]`.
#[tokio::test]
async fn a_2_1_1_partner_reads_where_the_session_takes_place() {
    let world = world(
        "w3-legacy",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    hold(
        &world,
        "DE*EMT",
        token("DE", "EMT", "04C0FFEE000001", "ALWAYS", true),
    );
    {
        let mut node = world.node.lock().unwrap();
        let mut legacy = node
            .state()
            .peers()
            .registered()
            .find(|peer| peer.peer_id == "DE*EMT")
            .cloned()
            .unwrap();
        legacy.version = ocpi_kit::VersionNumber::V2_1_1;
        node.register(&Actor::Estate, legacy).unwrap();
    }
    world
        .cpo
        .session_changed(&changed("04C0FFEE000001", "DE*EMT", "active"))
        .unwrap();
    world.cpo.drain_to("DE*EMT").await;

    let published = world.cpo.place("site-1").expect("published");
    let pushed = world.partner.lock().unwrap();
    let (_, _, session) = pushed
        .iter()
        .find(|(method, path, _)| method == "PUT" && path.contains("/sessions/"))
        .expect("the session is pushed");
    let place = &session["location"];
    assert_eq!(place["id"], "site-1", "{session}");
    assert_eq!(place["address"], published.address.as_str());
    assert_eq!(place["city"], published.city.as_str());
    let evses = place["evses"].as_array().unwrap();
    assert_eq!(evses.len(), 1, "only the EVSE used");
    let connectors = evses[0]["connectors"].as_array().unwrap();
    assert_eq!(connectors.len(), 1, "only the connector used");
    assert_eq!(connectors[0]["id"], "1");
    assert_ne!(connectors[0]["voltage"], 1, "the published rating");
}

fn start(
    uid_party: (&str, &str),
    uid: &str,
    location: &str,
    evse: &str,
    response: &str,
) -> Command {
    serde_json::from_value(json!({
        "response_url": response,
        "token": card(uid_party.0, uid_party.1, uid, "NEVER", true),
        "location_id": location,
        "evse_uid": evse,
        "authorization_reference": "APP-START-1",
    }))
    .map(|start| Command::StartSession(Box::new(start)))
    .unwrap()
}

// 051-ocpi-cpo-side/SR-393 051-ocpi-cpo-side/SR-394 051-ocpi-cpo-side/SR-399
#[tokio::test]
async fn sr_393_sr_394_sr_399_commands_are_gated_counted_journalled_and_answered_only_where_reachable()
 {
    let strict = world(
        "w4",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::strict().unwrap(),
    )
    .await;
    let results = format!("{}/commands/START_SESSION/1", "http://127.0.0.1:9");
    let by_a_cpo = strict
        .cpo
        .command(
            start(("DE", "EMT"), "04C0FFEE000001", "site-1", EVSE, &results),
            context("BE*CPO"),
        )
        .await;
    assert!(
        by_a_cpo.is_err(),
        "a CPO-only partner sends no command here"
    );
    let not_its_card = strict
        .cpo
        .command(
            start(("NL", "XYZ"), "04C0FFEE000001", "site-1", EVSE, &results),
            context("DE*EMT"),
        )
        .await
        .unwrap();
    assert_eq!(not_its_card.result, CommandResponseType::Rejected);
    let nowhere = strict
        .cpo
        .command(
            start(
                ("DE", "EMT"),
                "04C0FFEE000001",
                "site-1",
                "DE*EMB*E9999",
                &results,
            ),
            context("DE*EMT"),
        )
        .await
        .unwrap();
    assert_eq!(nowhere.result, CommandResponseType::Rejected);
    assert!(
        strict.csmsd.lock().unwrap().is_empty(),
        "nothing reached csmsd"
    );

    // Accepted: the station is asked, the card pre-authorised, the command
    // journalled — and the result not posted to a loopback URL the strict
    // guard refuses.
    let partner_results = {
        let base = strict
            .node
            .lock()
            .unwrap()
            .state()
            .peers()
            .registered()
            .find(|r| r.peer_id == "DE*EMT")
            .unwrap()
            .versions_url
            .replace("/versions", "");
        format!("{base}/commands/START_SESSION/1")
    };
    let accepted = strict
        .cpo
        .command(
            start(
                ("DE", "EMT"),
                "04C0FFEE000001",
                "site-1",
                EVSE,
                &partner_results,
            ),
            context("DE*EMT"),
        )
        .await
        .unwrap();
    assert_eq!(accepted.result, CommandResponseType::Accepted);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let asked = strict.csmsd.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1, "/v1/csmsd/stations/CP-1/start");
    assert_eq!(asked[0].2["partner"], "DE*EMT");
    assert!(
        !strict
            .partner
            .lock()
            .unwrap()
            .iter()
            .any(|(_, path, _)| path.starts_with("/commands/")),
        "the reach-back guard kept the result from a loopback URL"
    );
    let journalled = strict
        .node
        .lock()
        .unwrap()
        .state()
        .cpo()
        .command_of("APP-START-1")
        .cloned()
        .unwrap();
    assert_eq!(journalled.partner.to_string(), "DE*EMT");
    assert_eq!(journalled.evse.as_deref(), Some(EVSE));
    assert_eq!(journalled.outcome.as_deref(), Some("ACCEPTED"));
    // The pre-authorisation lets that card start at that EVSE.
    hold(
        &strict,
        "DE*EMT",
        token("DE", "EMT", "04C0FFEE000001", "NEVER", true),
    );
    let tap = authorize(
        &strict.cpo,
        &Ask {
            uid: "04C0FFEE000001".into(),
            evse: Some(EVSE.into()),
            within_ms: 2000,
        },
    )
    .await;
    assert_eq!(tap["status"], "Accepted");
    assert_eq!(tap["authorization_reference"], "APP-START-1");

    // Ten a minute per partner; another partner is not affected.
    for _ in 0..8 {
        let _ = strict
            .cpo
            .command(
                start(
                    ("DE", "EMT"),
                    "04C0FFEE000001",
                    "site-1",
                    "DE*EMB*E9999",
                    &results,
                ),
                context("DE*EMT"),
            )
            .await;
    }
    let eleventh = strict
        .cpo
        .command(
            start(("DE", "EMT"), "04C0FFEE000001", "site-1", EVSE, &results),
            context("DE*EMT"),
        )
        .await
        .unwrap();
    assert_eq!(
        eleventh.result,
        CommandResponseType::Rejected,
        "the 11th in a minute"
    );
    let neighbour = strict
        .cpo
        .command(
            start(
                ("NL", "XYZ"),
                "04C0FFEE000009",
                "site-1",
                "DE*EMB*E9999",
                &results,
            ),
            context("NL*XYZ"),
        )
        .await
        .unwrap();
    assert!(
        neighbour
            .message
            .iter()
            .all(|m| !m.text.as_str().contains("too many")),
        "NL*XYZ keeps its own budget"
    );

    // Where the guard admits the URL, the partner gets the result.
    let open = world(
        "w5",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    let base = open
        .node
        .lock()
        .unwrap()
        .state()
        .peers()
        .registered()
        .find(|r| r.peer_id == "DE*EMT")
        .unwrap()
        .versions_url
        .replace("/versions", "");
    open.cpo
        .command(
            start(
                ("DE", "EMT"),
                "04C0FFEE000001",
                "site-1",
                EVSE,
                &format!("{base}/commands/START_SESSION/2"),
            ),
            context("DE*EMT"),
        )
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let posted: Vec<_> = open
        .partner
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, path, _)| path == "/commands/START_SESSION/2")
        .cloned()
        .collect();
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].2["result"], "ACCEPTED");
}

#[tokio::test]
async fn a_partner_reads_one_location_per_site_with_the_live_status_and_the_tariff_that_rates() {
    let world = world(
        "w6",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    let page = LocationsSender::list(&world.cpo, PageQuery::default(), context("DE*EMT"))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    let location = &page.items[0];
    assert_eq!(location.id.as_str(), "site-1");
    assert_eq!(location.evses[0].uid.as_str(), EVSE);
    assert_eq!(
        location.evses[0].status,
        ocpi_kit::v2_3_0::locations::Status::Available
    );
    assert_eq!(
        location.evses[0].connectors[0].tariff_ids[0].as_str(),
        "ad-hoc"
    );
    assert!(
        LocationsSender::list(&world.cpo, PageQuery::default(), context("BE*CPO"))
            .await
            .is_err()
    );

    // A status change reaches the partner as an EVSE patch.
    world.cpo.welcome("DE*EMT");
    world.cpo.point_changed(
        &serde_json::from_value(json!({
            "station": "CP-1", "evse": EVSE, "status": "charging", "at": "2026-12-04T10:00:00Z",
        }))
        .unwrap(),
    );
    world.cpo.drain_to("DE*EMT").await;
    let seen = world.partner.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|(m, p, _)| m == "PUT" && p == "/locations/DE/EMB/site-1")
    );
    assert!(seen.iter().any(|(m, p, b)| m == "PATCH"
        && p == "/locations/DE/EMB/site-1/DE*EMB*E0001"
        && b["status"] == "CHARGING"));
    assert!(
        seen.iter()
            .any(|(m, p, _)| m == "PUT" && p == "/tariffs/DE/EMB/ad-hoc")
    );
    let pushed = world.cpo.pushes();
    assert!(pushed["DE*EMT"].failed.is_none(), "{:?}", pushed["DE*EMT"]);
    assert_eq!(pushed["DE*EMT"].waiting, 0);
}

// 051-ocpi-cpo-side/SR-394 051-ocpi-cpo-side/SR-395
#[tokio::test]
async fn sr_394_sr_395_only_the_cards_issuer_stops_its_session_and_the_station_is_asked_by_transaction()
 {
    let world = world(
        "stop",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    world
        .cpo
        .session_changed(&changed("04C0FFEE000001", "DE*EMT", "active"))
        .unwrap();
    let stop = |session: &str| -> Command {
        serde_json::from_value(json!({
            "response_url": "http://127.0.0.1:9/commands/STOP_SESSION/1",
            "session_id": session,
        }))
        .map(Command::StopSession)
        .unwrap()
    };
    let foreign = world
        .cpo
        .command(stop("77"), context("NL*XYZ"))
        .await
        .unwrap();
    assert_eq!(
        foreign.result,
        CommandResponseType::UnknownSession,
        "NL*XYZ does not own it"
    );
    let unknown = world
        .cpo
        .command(stop("78"), context("DE*EMT"))
        .await
        .unwrap();
    assert_eq!(unknown.result, CommandResponseType::UnknownSession);
    let own = world
        .cpo
        .command(stop("77"), context("DE*EMT"))
        .await
        .unwrap();
    assert_eq!(own.result, CommandResponseType::Accepted);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let asked = world.csmsd.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].1, "/v1/csmsd/stations/CP-1/stop");
    assert_eq!(asked[0].2["transaction"], "77");
}

/// Only the station's own `Accepted` is an accepted start. A profile the station cannot
/// accept is `Rejected` `[OCPP 2.0.1 F01.FR.26]`, and that, an answer without the
/// station's word, or a start the CSMS could not make pre-authorises nothing.
#[tokio::test]
async fn a_start_the_station_did_not_accept_is_never_accepted_and_pre_authorises_nothing() {
    for (name, answer, outcome, said) in [
        (
            "w60a",
            json!({ "status": "Rejected", "reason_code": "InvalidProfile" }),
            "REJECTED",
            "the station answered Rejected (InvalidProfile)",
        ),
        (
            "w60b",
            json!({}),
            "FAILED",
            "the CSMS answered without the station's word",
        ),
        (
            "w60c",
            json!({ "status": "Rejected" }),
            "REJECTED",
            "the station answered Rejected",
        ),
    ] {
        let world = world_where_the_station_says(
            name,
            Duration::ZERO,
            "ALLOWED",
            ReachBack::strict().unwrap(),
            answer,
        )
        .await;
        let results = "http://127.0.0.1:9/commands/START_SESSION/1".to_owned();
        let asked = world
            .cpo
            .command(
                start(("DE", "EMT"), "04C0FFEE000001", "site-1", EVSE, &results),
                context("DE*EMT"),
            )
            .await
            .unwrap();
        // The command itself was taken: its result is what the station said.
        assert_eq!(asked.result, CommandResponseType::Accepted, "{name}");
        let deadline = Instant::now() + Duration::from_secs(5);
        let journalled = loop {
            let command = world
                .node
                .lock()
                .unwrap()
                .state()
                .cpo()
                .command_of("APP-START-1")
                .cloned()
                .unwrap();
            if command.outcome.is_some() || Instant::now() > deadline {
                break command;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(
            journalled.outcome.as_deref(),
            Some(outcome),
            "{name}: {said}"
        );
        hold(
            &world,
            "DE*EMT",
            token("DE", "EMT", "04C0FFEE000001", "NEVER", true),
        );
        let tap = authorize(
            &world.cpo,
            &Ask {
                uid: "04C0FFEE000001".into(),
                evse: Some(EVSE.into()),
                within_ms: 2000,
            },
        )
        .await;
        assert_ne!(tap["status"], "Accepted", "{name}: {tap}");
        assert!(
            tap.get("authorization_reference")
                .is_none_or(Value::is_null),
            "{name}: {tap}"
        );
    }
}

/// Every PUT of a session the partner was given: its status.
fn sessions_put(world: &World) -> Vec<String> {
    let seen = world.partner.lock().unwrap();
    seen.iter()
        .filter(|(method, path, _)| method == "PUT" && path.contains("/sessions/"))
        .map(|(_, _, body)| body["status"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// Deliveries arrive in any order: `csmsd` retries one while the next goes
/// through.
// 068-audit-fixes/FR-023
#[tokio::test]
async fn a_session_never_moves_backwards() {
    let world = world(
        "backwards",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    let say = |state: &str, at: &str, kwh: &str| {
        let mut event = serde_json::to_value(changed("04C0FFEE000001", "DE*EMT", state)).unwrap();
        event["at"] = at.into();
        event["kwh"] = kwh.into();
        if state != "active" {
            event["ended_at"] = at.into();
        }
        world
            .cpo
            .session_changed(&serde_json::from_value(event).unwrap())
    };
    let older = |said| assert!(matches!(said, Err(SessionError::Older)), "{said:?}");
    let held = async || {
        let page = SessionsSender::list(&world.cpo, PageQuery::default(), context("DE*EMT"))
            .await
            .unwrap();
        let session = &page.items[0];
        (session.status.as_str().to_owned(), session.kwh.to_string())
    };
    say("active", "2026-12-04T10:05:00.500Z", "2").unwrap();
    older(say("active", "2026-12-04T10:05:00.200Z", "1"));
    assert_eq!(held().await, ("ACTIVE".to_owned(), "2".to_owned()));
    say("completed", "2026-12-04T10:30:00Z", "20").unwrap();
    older(say("active", "2026-12-04T10:20:00Z", "12"));
    older(say("active", "2026-12-04T10:30:00Z", "19"));
    assert_eq!(held().await, ("COMPLETED".to_owned(), "20".to_owned()));
    world.cpo.drain_to("DE*EMT").await;
    assert_eq!(sessions_put(&world), ["COMPLETED"]);
}

// 068-audit-fixes/FR-023
#[tokio::test]
async fn a_points_older_status_does_not_replace_a_newer_one() {
    let world = world(
        "older-status",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    let soon = time::OffsetDateTime::now_utc() + time::Duration::minutes(1);
    let say = |status: &str, seconds: i64| {
        let at = (soon + time::Duration::seconds(seconds))
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap();
        world.cpo.point_changed(
            &serde_json::from_value(
                json!({ "station": "CP-1", "evse": EVSE, "status": status, "at": at }),
            )
            .unwrap(),
        );
    };
    // Older than the list this node starts from.
    let listed = world.cpo.published().locations["site-1"].evses[0].clone();
    say("charging", -30 * 86_400 * 12);
    assert_eq!(world.cpo.published().locations["site-1"].evses[0], listed);
    let status = || {
        world.cpo.published().locations["site-1"].evses[0]
            .status
            .clone()
    };
    use ocpi_kit::v2_3_0::locations::Status;
    say("charging", 0);
    say("available", -60);
    assert_eq!(status(), Status::Charging);
    // `csmsd`'s points as they stood before the change was announced.
    let (parties, tariffs) = estate();
    world.cpo.refresh(&parties, &tariffs).await.unwrap();
    assert_eq!(status(), Status::Charging, "a list read before the change");
    say("available", 60);
    assert_eq!(status(), Status::Available);
}

/// `csmsd` got its 200 and will not send the session again.
// 068-audit-fixes/FR-024
#[tokio::test]
async fn a_session_owed_to_a_partner_survives_a_restart_and_one_it_took_is_not_sent_again() {
    let mut world = world(
        "restart",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    world
        .cpo
        .session_changed(&changed("04C0FFEE000001", "DE*EMT", "active"))
        .unwrap();
    assert_eq!(sessions_put(&world), Vec::<String>::new());

    world = restarted(world);
    assert_eq!(world.cpo.pushes()["DE*EMT"].waiting, 1);
    world.cpo.drain_to("DE*EMT").await;
    assert_eq!(sessions_put(&world), ["ACTIVE"]);

    world = restarted(world);
    world.cpo.drain_to("DE*EMT").await;
    assert_eq!(sessions_put(&world), ["ACTIVE"], "it was taken");
}

/// The estate's allowlist opens the hosts it names, for the partner's next
/// page as for its first.
// 068-audit-fixes/FR-022
#[tokio::test]
async fn a_next_page_on_a_host_the_estate_does_not_list_is_not_fetched() {
    let world = world(
        "next-page",
        Duration::ZERO,
        "ALLOWED",
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    let inside = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let next = format!(
        "<http://localhost:{}/tokens>; rel=\"next\"",
        inside.local_addr().unwrap().port()
    );
    let app = axum::Router::new().fallback(move || {
        let next = next.clone();
        async move {
            (
                [("link", next)],
                axum::Json(json!({ "data": [], "status_code": 1000,
                                   "timestamp": "2026-12-04T10:00:00Z" })),
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    world
        .node
        .lock()
        .unwrap()
        .register(&Actor::Estate, registration("DE*EMT", Role::Emsp, &base))
        .unwrap();

    tokio::select! {
        _ = inside.accept() => panic!("the next page was fetched"),
        () = world.cpo.pull_cards_of("DE*EMT") => {}
    }
    let failed = world.cpo.pushes()["DE*EMT"].failed.clone();
    assert!(failed.is_some_and(|why| why.starts_with("card list:")));
}
