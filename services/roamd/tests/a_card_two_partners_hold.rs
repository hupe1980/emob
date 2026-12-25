//! Spec 064: a uid two roaming partners hold. Every holder is asked at once,
//! under one deadline, and the tap is the card of the one that allowed it;
//! nobody charges on a guess, and the collision is in the journal.
//!
//! Each partner is a small HTTP server that records what it is sent and
//! answers real-time authorisation as its test chooses.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emob_core::{PartyId, Role};
use emob_service::Actor;
use emob_service::journal::{Journal, Personal, Store};
use ocpi_kit::client::ClientConfig;
use ocpi_kit::server::{AuthenticatedPeer, RequestContext, SessionsSender, TokensReceiver};
use ocpi_kit::transport::{PageQuery, RequestIds, TokenRole};
use ocpi_kit::types::PartyRef;
use ocpi_kit::v2_3_0::tokens::Token;
use roamd::Roamd;
use roamd::cpo::{Ask, Commanded, Cpo, authorize};
use roamd::node::{Event, Node};
use roamd::peering::{Endpoint, Registration};
use roamd::reach::ReachBack;
use roamd::receive::{Params, Today};
use serde_json::{Value, json};

/// Method, path with query, body.
type Seen = Arc<Mutex<Vec<(String, String, Value)>>>;

const EVSE: &str = "DE*EMB*E0001";
const UID: &str = "04C0FFEE00AB12";
const A: &str = "DE*EMT";
const B: &str = "NL*XYZ";
const C: &str = "FR*ABC";

/// How a partner answers a real-time authorisation.
#[derive(Clone, Copy)]
enum Says {
    /// This word, at once.
    Word(&'static str),
    /// Nothing, for longer than any deadline.
    Silent,
    /// Nothing listens at its address.
    Gone,
    /// It registered no Tokens endpoint.
    NoEndpoint,
}

fn data_key() -> emob_service::vault::DataKey {
    emob_service::vault::DataKey::from_bytes(&[7; 32])
}

fn party(id: &str) -> PartyId {
    id.parse().unwrap()
}

fn card(issuer: &str, uid: &str, whitelist: &str, valid: bool) -> Value {
    let issuer = party(issuer);
    let (country, id) = (issuer.country_code(), issuer.party_id());
    json!({
        "country_code": country, "party_id": id, "uid": uid, "type": "RFID",
        "contract_id": format!("{country}-{id}-C12345678-X"), "issuer": "Partner eMSP",
        "valid": valid, "whitelist": whitelist, "last_updated": "2026-12-04T08:00:00Z",
    })
}

fn token(issuer: &str, uid: &str, whitelist: &str, valid: bool) -> Token {
    serde_json::from_value(card(issuer, uid, whitelist, valid)).unwrap()
}

async fn serve(app: axum::Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}")
}

/// A partner platform that records every request.
async fn partner(issuer: &'static str, says: Says) -> (String, Seen) {
    let seen: Seen = Arc::default();
    if matches!(says, Says::Gone) {
        // Bind, read the address, drop the socket.
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        return (format!("http://{addr}"), seen);
    }
    let recorded = Arc::clone(&seen);
    let app = axum::Router::new().fallback(
        move |method: axum::http::Method, uri: axum::http::Uri, body: axum::body::Bytes| {
            let recorded = Arc::clone(&recorded);
            async move {
                let payload: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                recorded
                    .lock()
                    .unwrap()
                    .push((method.to_string(), uri.to_string(), payload));
                let data = if uri.path().ends_with("/authorize") {
                    let word = match says {
                        Says::Word(word) => word,
                        _ => {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            "ALLOWED"
                        }
                    };
                    json!({ "allowed": word, "token": card(issuer, UID, "ALLOWED", true),
                            "authorization_reference": format!("REF-{issuer}") })
                } else {
                    Value::Null
                };
                axum::Json(json!({ "data": data, "status_code": 1000,
                                   "timestamp": "2026-12-04T10:00:00Z" }))
            }
        },
    );
    (serve(app).await, seen)
}

/// `csmsd`: one public point.
async fn csmsd() -> String {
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
    serve(axum::Router::new().route(
        "/v1/csmsd/points",
        axum::routing::get(move || {
            let point = point.clone();
            async move { axum::Json(json!({ "revision": 1, "points": [point], "next": null })) }
        }),
    ))
    .await
}

fn registration(peer: &str, base: &str, tokens: bool) -> Registration {
    let endpoint = |module: &str, role: &str| Endpoint {
        module: module.into(),
        role: role.into(),
        url: format!("{base}/{module}"),
    };
    let mut endpoints = vec![endpoint("sessions", "RECEIVER")];
    if tokens {
        endpoints.push(endpoint("tokens", "SENDER"));
    }
    Registration {
        peer_id: peer.to_owned(),
        incoming: data_key().digest(roamd::peering::INCOMING, peer.as_bytes()),
        outgoing: data_key().seal_str(roamd::peering::OUTGOING, "token-b-of-the-partner"),
        raw_token: false,
        versions_url: format!("{base}/versions"),
        version: "2.3.0".into(),
        endpoints,
        roles: vec![(party(peer), Role::Emsp)],
    }
}

fn context(peer: &str) -> RequestContext {
    let party = party(peer);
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
    seen: std::collections::BTreeMap<&'static str, Seen>,
    dir: std::path::PathBuf,
}

fn journal(dir: &std::path::Path) -> Store {
    let key = Arc::new(data_key());
    Store::options()
        .signed(emob_service::head::SigningKey::from_seed(&[3; 32], "roamd"))
        .sealed(key, "roamd/journal")
        .file(dir)
        .unwrap()
}

fn registry() -> emob_roam::PartnerRegistry {
    [A, B, C, "AT*ONE", "AT*TWO"].into_iter().fold(
        emob_roam::PartnerRegistry::new(party("DE*EMB")),
        |all, id| all.with(emob_roam::Partner::emsp(party(id))),
    )
}

/// emob as CPO `DE*EMB` with the eMSP partners `DE*EMT`, `NL*XYZ` and
/// `FR*ABC` registered, each answering as told.
async fn world(name: &str, says: [Says; 3]) -> World {
    let dir = std::env::temp_dir().join(format!("roamd-shared-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let mut node = Node::open(Roamd::new(registry()), journal(&dir), data_key()).unwrap();
    let mut seen = std::collections::BTreeMap::new();
    for (peer, says) in [A, B, C].into_iter().zip(says) {
        let (base, requests) = partner(peer, says).await;
        let tokens = !matches!(says, Says::NoEndpoint);
        node.register(&Actor::Estate, registration(peer, &base, tokens))
            .unwrap();
        seen.insert(peer, requests);
    }
    let node = Arc::new(Mutex::new(node));
    let cpo = Cpo::reaching(
        Arc::clone(&node),
        party("DE*EMB"),
        &csmsd().await,
        "service".into(),
        ClientConfig::for_testing(),
        ReachBack::allowing(["127.0.0.1"]),
    )
    .unwrap();
    let parties = emob_service::estate::Parties {
        operator: party("DE*EMB"),
        provider: party("DE*EMP"),
    };
    let spec: emob_service::estate::TariffSpec = serde_json::from_value(json!({
        "id": "ad-hoc", "currency": "EUR", "time_zone": "Europe/Berlin",
        "energy": "0.49", "vat": "19",
    }))
    .unwrap();
    cpo.refresh(&parties, &emob_service::estate::histories(&[spec]).unwrap())
        .await
        .unwrap();
    World {
        node,
        cpo,
        seen,
        dir,
    }
}

impl World {
    /// A partner pushes its card, as OCPI's Tokens receiver takes it.
    async fn push(&self, issuer: &str, uid: &str, whitelist: &str, valid: bool) {
        let owner = party(issuer);
        self.cpo
            .put_token(
                PartyRef::new(owner.country_code(), owner.party_id()).unwrap(),
                token(issuer, uid, whitelist, valid),
                context(issuer),
            )
            .await
            .unwrap();
    }

    /// `UID` held by each of `holders`, to be asked in real time.
    async fn shared(&self, holders: &[&str]) {
        for holder in holders {
            self.push(holder, UID, "ALLOWED", true).await;
        }
    }

    async fn tap(&self, within_ms: u64) -> Value {
        authorize(
            &self.cpo,
            &Ask {
                uid: UID.into(),
                evse: Some(EVSE.into()),
                within_ms,
            },
        )
        .await
    }

    /// The authorisation requests a partner got.
    fn asked(&self, peer: &str) -> Vec<(String, String, Value)> {
        self.seen[peer]
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, path, _)| path.contains("/authorize"))
            .cloned()
            .collect()
    }

    /// Every fact of one kind, as the journal holds it.
    fn facts(&self, kind: &str) -> Vec<Value> {
        self.node
            .lock()
            .unwrap()
            .journal()
            .records()
            .unwrap()
            .into_iter()
            .filter(|record| record.kind == kind)
            .map(|record| serde_json::from_str(&record.body).unwrap())
            .collect()
    }

    fn today(&self) -> Value {
        serde_json::to_value(Today::of(&self.node.lock().unwrap(), 0, &Params::default()).unwrap())
            .unwrap()
    }

    /// One holder commanded a start of `UID` at the point, just now.
    fn commanded(&self, partner: &str, reference: &str) {
        let command = Commanded {
            partner: party(partner),
            peer_id: partner.into(),
            kind: "START_SESSION".into(),
            evse: Some(EVSE.into()),
            uid: Some(UID.into()),
            reference: reference.into(),
            at: time::OffsetDateTime::now_utc(),
            outcome: Some("ACCEPTED".into()),
            held: None,
        };
        self.node
            .lock()
            .unwrap()
            .note(
                &Actor::partner(&party(partner)),
                Event::Commanded {
                    command: Personal::new(format!("{partner}/{UID}"), Box::new(command)),
                },
            )
            .unwrap();
    }
}

fn session(uid: &str, issuer: &str) -> emob_events::session::Changed {
    serde_json::from_value(json!({
        "session": "77",
        "station": "CP-1",
        "location": "site-1",
        "evse": EVSE,
        "card": { "issuer": issuer, "uid": uid, "token_type": "Rfid",
                  "contract_id": format!("{}-C12345678-X", issuer.replace('*', "-")) },
        "authorization_reference": format!("REF-{issuer}"),
        "state": "active",
        "started_at": "2026-12-04T10:00:00Z",
        "kwh": "12.5",
        "currency": "EUR",
        "at": "2026-12-04T10:05:00Z",
    }))
    .unwrap()
}

// 064-the-estate-among-others/SR-447, SR-448
#[tokio::test]
async fn sr_447_sr_448_the_one_holder_that_allows_it_is_the_card_and_nobody_else_hears_of_it() {
    let world = world(
        "one",
        [
            Says::Word("NOT_ALLOWED"),
            Says::Word("ALLOWED"),
            Says::Word("ALLOWED"),
        ],
    )
    .await;
    world.shared(&[A, B]).await;

    let answer = world.tap(2000).await;
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid; NL*XYZ allowed it"
    );
    assert_eq!(answer["token"]["issuer"], B);
    assert_eq!(answer["token"]["contract_id"], "NL-XYZ-C12345678-X");
    assert_eq!(answer["authorization_reference"], "REF-NL*XYZ");

    // Each holder got one question: the uid, its type and the location.
    for holder in [A, B] {
        let asked = world.asked(holder);
        let [(method, path, body)] = asked.as_slice() else {
            panic!("{holder} is asked once: {asked:?}");
        };
        assert_eq!(method, "POST");
        assert_eq!(path, &format!("/tokens/{UID}/authorize?type=RFID"));
        assert_eq!(
            body,
            &json!({ "location_id": "site-1", "evse_uids": [EVSE] })
        );
    }
    // A partner that does not hold the uid hears nothing.
    assert!(world.seen[C].lock().unwrap().is_empty());

    // The tap is in the journal, with who was asked and who allowed it.
    let taps = world.facts("collision_tapped");
    let [tap] = taps.as_slice() else {
        panic!("one tap: {taps:?}");
    };
    assert_eq!(tap["asked"], json!([A, B]));
    assert_eq!(tap["allowed"], json!([B]));
    assert_eq!(tap["outcome"], "accepted");
    assert_eq!(tap["party"], B);
    assert_eq!(tap["commanded"], false);

    // The session goes to that partner and no other holder, and so does the
    // record: it is routed by the issuer the answer named.
    world.cpo.session_changed(&session(UID, B)).unwrap();
    world.cpo.drain().await;
    let sessions = |peer: &str| {
        world.seen[peer]
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, path, _)| path.contains("/sessions/"))
            .cloned()
            .collect::<Vec<_>>()
    };
    let sent = sessions(B);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].2["cdr_token"]["party_id"], "XYZ");
    assert_eq!(
        sent[0].2["auth_method"], "AUTH_REQUEST",
        "a shared uid is settled by asking"
    );
    assert!(sessions(A).is_empty(), "the other holder is sent nothing");
    let listed = SessionsSender::list(&world.cpo, PageQuery::default(), context(A))
        .await
        .unwrap();
    assert!(listed.items.is_empty(), "…and reads nothing");
    let issuer: PartyId = serde_json::from_value(answer["token"]["issuer"].clone()).unwrap();
    assert_eq!(
        world.node.lock().unwrap().state().registry().reach(&issuer),
        Some(emob_roam::Reach::Direct(party(B)))
    );
}

// 064-the-estate-among-others/SR-448
#[tokio::test]
async fn sr_448_both_or_neither_allowing_it_charges_nobody() {
    let both = world("both", [Says::Word("ALLOWED"); 3]).await;
    both.shared(&[A, B]).await;
    let answer = both.tap(2000).await;
    assert_eq!(answer["status"], "Invalid", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid and both allowed it"
    );
    assert!(answer["token"].is_null(), "a refusal names nobody");
    assert!(answer["reference"].is_null());
    let taps = both.facts("collision_tapped");
    assert_eq!(taps[0]["allowed"], json!([A, B]));
    assert_eq!(taps[0]["outcome"], "refused");
    assert!(taps[0]["party"].is_null());

    let neither = world(
        "neither",
        [
            Says::Word("BLOCKED"),
            Says::Word("NOT_ALLOWED"),
            Says::Word("ALLOWED"),
        ],
    )
    .await;
    neither.shared(&[A, B]).await;
    let answer = neither.tap(2000).await;
    assert_eq!(answer["status"], "Invalid", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid and neither allowed it"
    );
    assert!(answer["token"].is_null());
}

// 064-the-estate-among-others/SR-448, SR-449
#[tokio::test]
async fn sr_448_sr_449_a_silent_holder_is_one_not_allowed_and_the_answer_that_arrived_counts() {
    // One silent, one refusing: nobody allowed it, at the deadline.
    let refused = world(
        "silent-refusing",
        [Says::Silent, Says::Word("NOT_ALLOWED"), Says::Silent],
    )
    .await;
    refused.shared(&[A, B]).await;
    let started = Instant::now();
    let answer = refused.tap(700).await;
    assert!(
        started.elapsed() < roamd::cpo::REAL_TIME,
        "the deadline is what csmsd has left, not the longest an issuer may take: {:?}",
        started.elapsed()
    );
    assert_eq!(
        answer["reason"],
        "two partners hold this uid and neither allowed it"
    );

    // One silent, one allowing, 1 300 ms left: accepted for the one that
    // allowed it, when the deadline ends the wait for the other.
    let accepted = world(
        "silent-allowing",
        [Says::Silent, Says::Word("ALLOWED"), Says::Silent],
    )
    .await;
    accepted.shared(&[A, B]).await;
    let started = Instant::now();
    let answer = accepted.tap(1300).await;
    let took = started.elapsed();
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(answer["token"]["issuer"], B);
    // 1 200 ms: the silent holder had its time, and csmsd is still waiting.
    assert!(
        took >= Duration::from_millis(1200) && took < roamd::cpo::REAL_TIME,
        "answered at the deadline, 100 ms before csmsd stops waiting: {took:?}"
    );
    let taps = accepted.facts("collision_tapped");
    let [tap] = taps.as_slice() else {
        panic!("one tap: {taps:?}");
    };
    assert_eq!(tap["asked"], json!([A, B]), "the silent holder was asked");
    assert_eq!(tap["allowed"], json!([B]));
    assert_eq!(tap["outcome"], "accepted");
    assert_eq!(tap["party"], B);
    assert_eq!(
        tap["reason"],
        "two partners hold this uid; NL*XYZ allowed it"
    );
}

// 064-the-estate-among-others/SR-448
#[tokio::test]
async fn sr_448_a_whitelist_entry_is_not_counted() {
    // Both lists say ALWAYS, which alone would charge: both are asked instead.
    let world = world("always", [Says::Word("NOT_ALLOWED"); 3]).await;
    world.push(A, UID, "ALWAYS", true).await;
    world.push(B, UID, "ALWAYS", true).await;
    let answer = world.tap(2000).await;
    assert_eq!(answer["status"], "Invalid", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid and neither allowed it"
    );
    assert_eq!(world.asked(A).len(), 1);
    assert_eq!(world.asked(B).len(), 1);

    // …and where neither can be asked, neither charges.
    let unasked = self::world(
        "always-unasked",
        [Says::NoEndpoint, Says::NoEndpoint, Says::Word("ALLOWED")],
    )
    .await;
    unasked.push(A, UID, "ALWAYS", true).await;
    unasked.push(B, UID, "ALWAYS", true).await;
    let answer = unasked.tap(2000).await;
    assert_eq!(answer["status"], "Invalid", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid and neither can be asked"
    );
    assert_eq!(unasked.facts("collision_tapped")[0]["asked"], json!([]));
}

// 064-the-estate-among-others/SR-448
#[tokio::test]
async fn sr_448_one_holders_command_settles_it_and_two_are_asked_like_any_tap() {
    let world = world(
        "commanded",
        [
            Says::Word("ALLOWED"),
            Says::Word("NOT_ALLOWED"),
            Says::Word("ALLOWED"),
        ],
    )
    .await;
    world.shared(&[A, B]).await;
    world.commanded(B, "APP-START-B");

    let answer = world.tap(2000).await;
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(
        answer["reason"],
        "the issuer started this charge by command"
    );
    assert_eq!(answer["token"]["issuer"], B);
    assert_eq!(answer["authorization_reference"], "APP-START-B");
    assert!(world.asked(A).is_empty() && world.asked(B).is_empty());
    let taps = world.facts("collision_tapped");
    assert_eq!(taps[0]["commanded"], true);
    assert_eq!(taps[0]["asked"], json!([]));
    assert_eq!(taps[0]["party"], B);

    // Both holders commanded a start: the commands settle nothing.
    world.commanded(A, "APP-START-A");
    let answer = world.tap(2000).await;
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid; DE*EMT allowed it"
    );
    assert_eq!(answer["authorization_reference"], "REF-DE*EMT");
    assert_eq!(world.asked(A).len(), 1);
    assert_eq!(world.asked(B).len(), 1);
}

// 064-the-estate-among-others/SR-448
#[tokio::test]
async fn sr_448_a_command_of_a_partner_without_a_valid_card_settles_nothing() {
    // B holds the uid blocked and commands a start: the tap is A's only on
    // A's own answer, never on B's reference.
    let blocked = world(
        "commanded-blocked",
        [
            Says::Word("NOT_ALLOWED"),
            Says::Word("ALLOWED"),
            Says::Silent,
        ],
    )
    .await;
    blocked.push(A, UID, "ALLOWED", true).await;
    blocked.push(B, UID, "ALLOWED", false).await;
    blocked.commanded(B, "APP-START-B");
    let answer = blocked.tap(2000).await;
    assert_eq!(answer["status"], "Invalid", "{answer}");
    assert_eq!(answer["reason"], "the issuer answered NOT_ALLOWED");
    assert!(answer["token"].is_null() && answer["authorization_reference"].is_null());
    assert_eq!(blocked.asked(A).len(), 1);
    assert!(blocked.asked(B).is_empty());

    // C holds no card of it at all.
    let absent = world(
        "commanded-absent",
        [Says::Word("ALLOWED"), Says::Silent, Says::Silent],
    )
    .await;
    absent.push(A, UID, "ALLOWED", true).await;
    absent.commanded(C, "APP-START-C");
    let answer = absent.tap(2000).await;
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(answer["reason"], "the issuer answered ALLOWED");
    assert_eq!(answer["token"]["issuer"], A);
    assert_eq!(answer["authorization_reference"], "REF-DE*EMT");

    // The card's own issuer still starts it by command.
    absent.commanded(A, "APP-START-A");
    let answer = absent.tap(2000).await;
    assert_eq!(
        answer["reason"],
        "the issuer started this charge by command"
    );
    assert_eq!(answer["authorization_reference"], "APP-START-A");
    assert_eq!(absent.asked(A).len(), 1, "not asked again");
}

// 064-the-estate-among-others/SR-448
#[tokio::test]
async fn sr_448_two_parties_of_one_platform_are_asked_once_and_its_answer_names_the_holder() {
    const D: &str = "AT*ONE";
    const E: &str = "AT*TWO";
    // A platform with two eMSP parties that both hold the uid, whose answer
    // names `named`.
    async fn hub(name: &str, named: &'static str) -> (World, Seen) {
        let world = world(name, [Says::Silent; 3]).await;
        let (base, seen) = partner(named, Says::Word("ALLOWED")).await;
        let mut platform = registration(D, &base, true);
        platform.peer_id = "HUB-1".into();
        platform.roles.push((party(E), Role::Emsp));
        world
            .node
            .lock()
            .unwrap()
            .register(&Actor::Estate, platform)
            .unwrap();
        for holder in [D, E] {
            let mut context = context(D);
            context.peer.peer_id = "HUB-1".into();
            context
                .peer
                .roles
                .push(ocpi_kit::v2_3_0::credentials::PartyRole::new(
                    PartyRef::new("AT", "TWO").unwrap(),
                    ocpi_kit::v2_3_0::types::Role::Emsp,
                ));
            let owner = party(holder);
            world
                .cpo
                .put_token(
                    PartyRef::new(owner.country_code(), owner.party_id()).unwrap(),
                    token(holder, UID, "ALLOWED", true),
                    context,
                )
                .await
                .unwrap();
        }
        (world, seen)
    }
    let authorisations = |seen: &Seen| {
        seen.lock()
            .unwrap()
            .iter()
            .filter(|(_, path, _)| path.contains("/authorize"))
            .count()
    };

    let (world, seen) = hub("hub", E).await;
    let answer = world.tap(2000).await;
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid; AT*TWO allowed it"
    );
    assert_eq!(answer["token"]["issuer"], E);
    assert_eq!(authorisations(&seen), 1, "one platform, one question");
    let taps = world.facts("collision_tapped");
    assert_eq!(taps[0]["asked"], json!([D, E]));
    assert_eq!(taps[0]["allowed"], json!([E]));

    // An ALLOWED for a party that does not hold the uid there counts for nobody.
    let (world, _) = hub("hub-other", C).await;
    let answer = world.tap(2000).await;
    assert_eq!(answer["status"], "Invalid", "{answer}");
    assert_eq!(
        answer["reason"],
        "two partners hold this uid and neither allowed it"
    );
    assert_eq!(world.facts("collision_tapped")[0]["allowed"], json!([]));
}

// 064-the-estate-among-others/SR-448
#[tokio::test]
async fn sr_448_the_session_keeps_the_method_of_its_tap() {
    let world = world("method", [Says::Word("ALLOWED"); 3]).await;
    world.push(A, UID, "ALWAYS", true).await;
    world.push(B, UID, "ALWAYS", true).await;
    world.cpo.session_changed(&session(UID, B)).unwrap();

    // The other holder blocks its card while it charges: B's list alone would
    // now say WHITELIST.
    world.push(A, UID, "ALWAYS", false).await;
    let mut later = session(UID, B);
    later.at += time::Duration::minutes(5);
    world.cpo.session_changed(&later).unwrap();
    world.cpo.drain().await;

    let told: Vec<Value> = world.seen[B]
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, path, _)| path.contains("/sessions/"))
        .map(|(_, _, body)| body["auth_method"].clone())
        .collect();
    assert!(!told.is_empty());
    assert!(
        told.iter().all(|method| method == "AUTH_REQUEST"),
        "one session, one method: {told:?}"
    );
    let listed = SessionsSender::list(&world.cpo, PageQuery::default(), context(B))
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_value(&listed.items[0]).unwrap()["auth_method"],
        "AUTH_REQUEST"
    );
}

// 064-the-estate-among-others/SR-450
#[tokio::test]
async fn sr_450_a_short_uid_shows_half_of_itself_at_most() {
    let world = world("short", [Says::Silent; 3]).await;
    for (uid, shown) in [("AB12", "12"), ("ABC", "C"), ("AB12CD", "2CD")] {
        world.push(A, uid, "ALLOWED", true).await;
        world.push(B, uid, "ALLOWED", true).await;
        let today = world.today();
        let rows = today["collisions"]["items"].as_array().unwrap();
        assert!(
            rows.iter().any(|row| row["last4"] == shown),
            "{uid} shows {shown}: {rows:?}"
        );
        assert!(!today.to_string().contains(&format!("\"{uid}\"")));
    }
}

// 064-the-estate-among-others/SR-448, SR-449
#[tokio::test]
async fn sr_448_sr_449_three_holders_with_one_silent_answer_inside_the_deadline() {
    let world = world(
        "three",
        [Says::Silent, Says::Word("EXPIRED"), Says::Word("ALLOWED")],
    )
    .await;
    world.shared(&[A, B, C]).await;
    let started = Instant::now();
    let answer = world.tap(900).await;
    assert!(started.elapsed() < roamd::cpo::REAL_TIME);
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(
        answer["reason"],
        "3 partners hold this uid; FR*ABC allowed it"
    );
    assert_eq!(answer["token"]["issuer"], C);
    assert_eq!(
        world.today()["collisions"]["items"][0]["holders"],
        json!([A, C, B]),
        "every holder, by party"
    );
}

// 064-the-estate-among-others/SR-449
#[tokio::test]
async fn sr_449_no_time_left_refuses_without_asking_and_a_gone_endpoint_does_not_wait() {
    let world = world(
        "budget",
        [Says::Gone, Says::Word("ALLOWED"), Says::Word("ALLOWED")],
    )
    .await;
    world.shared(&[A, B]).await;

    for within_ms in [0, 50, 100] {
        let answer = world.tap(within_ms).await;
        assert_eq!(answer["status"], "Invalid", "{answer}");
        assert_eq!(
            answer["reason"],
            "two partners hold this uid and no time was left to ask them"
        );
    }
    assert!(world.asked(B).is_empty(), "nobody was asked");

    // Nothing listens at one holder's address: that is one `not allowed`,
    // at once.
    let started = Instant::now();
    let answer = world.tap(2000).await;
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(answer["token"]["issuer"], B);

    // A card one partner holds is refused the same way when it must be asked.
    world.push(B, "04AAAA00000001", "NEVER", true).await;
    let single = authorize(
        &world.cpo,
        &Ask {
            uid: "04AAAA00000001".into(),
            evse: Some(EVSE.into()),
            within_ms: 50,
        },
    )
    .await;
    assert_eq!(single["status"], "Invalid", "{single}");
    assert_eq!(world.asked(B).len(), 1, "only the tap before it asked");
}

// 064-the-estate-among-others/SR-449
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sr_449_fifty_waiting_taps_do_not_delay_another_card() {
    let world = Arc::new(world("fifty", [Says::Silent; 3]).await);
    world.shared(&[A, B]).await;
    world.push(C, "04BBBB00000001", "ALWAYS", true).await;

    let waiting: Vec<_> = (0..50)
        .map(|_| {
            let world = Arc::clone(&world);
            tokio::spawn(async move { world.tap(1600).await })
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let started = Instant::now();
    let other = authorize(
        &world.cpo,
        &Ask {
            uid: "04BBBB00000001".into(),
            evse: Some(EVSE.into()),
            within_ms: 2000,
        },
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_millis(200),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(other["status"], "Accepted", "{other}");
    for tap in waiting {
        assert_eq!(tap.await.unwrap()["status"], "Invalid");
    }
}

// 064-the-estate-among-others/SR-450
#[tokio::test]
async fn sr_450_the_collision_is_journalled_at_the_second_push_and_ends_when_one_card_is_blocked() {
    let world = world("journal", [Says::Word("ALLOWED"); 3]).await;
    world.push(A, UID, "ALLOWED", true).await;
    assert!(world.facts("collision_raised").is_empty(), "one holder");
    assert_eq!(world.today()["collisions"]["total"], 0);

    // Lower case at the second partner: one uid.
    world.push(B, &UID.to_lowercase(), "ALLOWED", true).await;
    let raised = world.facts("collision_raised");
    let [fact] = raised.as_slice() else {
        panic!("raised once: {raised:?}");
    };
    assert_eq!(fact["holders"], json!([A, B]));
    assert_eq!(fact["card"].as_str().map(str::len), Some(64));
    // A push that changes no holder raises nothing.
    world.push(B, UID, "ALLOWED_OFFLINE", true).await;
    assert_eq!(world.facts("collision_raised").len(), 1);

    world.tap(2000).await;
    let today = world.today();
    let row = &today["collisions"]["items"][0];
    assert_eq!(today["collisions"]["total"], 1);
    assert_eq!(row["card"], fact["card"]);
    assert_eq!(row["last4"], "AB12");
    assert_eq!(row["holders"], json!([A, B]));
    assert_eq!(row["last"]["outcome"], "refused");
    assert!(row["last"]["party"].is_null());
    assert!(
        !today.to_string().contains(UID),
        "the view never shows the uid: {today}"
    );

    // The uid is a personal value: sealed in the spool, nowhere in clear.
    fn bytes_under(dir: &std::path::Path) -> Vec<u8> {
        std::fs::read_dir(dir)
            .unwrap()
            .flat_map(|entry| {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    bytes_under(&path)
                } else {
                    std::fs::read(&path).unwrap()
                }
            })
            .collect()
    }
    let disk = bytes_under(&world.dir);
    assert!(!disk.is_empty());
    for uid in [UID.to_owned(), UID.to_lowercase()] {
        assert!(
            !disk.windows(uid.len()).any(|w| w == uid.as_bytes()),
            "the uid is not in the journal in clear"
        );
    }

    // The journal alone rebuilds the collision and its last tap.
    let cut = world.node.lock().unwrap().journal().copy().unwrap();
    let replayed = Node::open(
        Roamd::new(registry()),
        Store::options()
            .sealed(Arc::new(data_key()), "roamd/journal")
            .cold_cut_with(&cut, Some(&world.dir.join("spool")))
            .unwrap(),
        data_key(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(Today::of(&replayed, 0, &Params::default()).unwrap()).unwrap()["collisions"],
        today["collisions"]
    );

    // One partner blocks its card: the uid is that of the other again.
    world.push(A, UID, "ALLOWED", false).await;
    assert_eq!(world.facts("collision_ended").len(), 1);
    assert_eq!(world.today()["collisions"]["total"], 0);
    let answer = world.tap(2000).await;
    assert_eq!(answer["status"], "Accepted", "{answer}");
    assert_eq!(answer["reason"], "the issuer answered ALLOWED");
    assert_eq!(answer["token"]["issuer"], B);
    assert_eq!(
        world.asked(A).len(),
        1,
        "the blocked card's issuer is not asked again"
    );
}

// 064-the-estate-among-others/SR-450
#[tokio::test]
async fn sr_450_a_partner_that_leaves_ends_its_collisions() {
    let world = world("leaves", [Says::Word("ALLOWED"); 3]).await;
    world.shared(&[A, B]).await;
    assert_eq!(world.today()["collisions"]["total"], 1);
    world
        .node
        .lock()
        .unwrap()
        .unregister(&Actor::Estate, A)
        .unwrap();
    assert_eq!(world.today()["collisions"]["total"], 0);
}

/// A partner that registers again without its eMSP role, by `PUT credentials`,
/// hands over no card any more.
#[tokio::test]
async fn sr_450_a_partner_that_gives_up_its_emsp_role_takes_its_cards_with_it() {
    let world = world("role", [Says::Word("ALLOWED"); 3]).await;
    world.shared(&[A, B]).await;
    let mut as_cpo = registration(A, "http://127.0.0.1:9", false);
    as_cpo.roles = vec![(party(A), Role::Cpo)];
    world
        .node
        .lock()
        .unwrap()
        .register(&Actor::Estate, as_cpo)
        .unwrap();
    assert_eq!(world.node.lock().unwrap().state().cpo().cards_of(A), 0);
    assert_eq!(world.today()["collisions"]["total"], 0);
    let answer = world.tap(2000).await;
    assert_eq!(answer["token"]["issuer"], B, "one holder is left: {answer}");
}

/// The estate no longer names a partner as an eMSP: a card it handed over
/// before starts nothing, though its registration still stands.
#[tokio::test]
async fn a_card_of_a_partner_the_estate_no_longer_grants_starts_nothing() {
    let World { node, dir, .. } = {
        let world = world("grant", [Says::Word("ALLOWED"); 3]).await;
        world.push(A, UID, "ALWAYS", true).await;
        assert_eq!(world.tap(2000).await["status"], "Accepted");
        world
    };
    drop(node);
    let mut withdrawn = emob_roam::Partner::emsp(party(A));
    withdrawn.roles = vec![Role::Cpo];
    let registry = emob_roam::PartnerRegistry::new(party("DE*EMB")).with(withdrawn);
    let node = Node::open(Roamd::new(registry), journal(&dir), data_key()).unwrap();
    assert_eq!(node.state().cpo().cards_of(A), 1, "still in the journal");
    let cpo = Cpo::reaching(
        Arc::new(Mutex::new(node)),
        party("DE*EMB"),
        "http://127.0.0.1:9",
        "service".into(),
        ClientConfig::for_testing(),
        ReachBack::strict(),
    )
    .unwrap();
    let ask = Ask {
        uid: UID.into(),
        evse: Some(EVSE.into()),
        within_ms: 2000,
    };
    assert_eq!(authorize(&cpo, &ask).await["status"], "Unknown");
}
