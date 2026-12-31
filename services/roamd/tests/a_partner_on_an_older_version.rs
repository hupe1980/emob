//! Partners on OCPI 2.2.1 and 2.1.1, both ways over real sockets.
//!
//! The partner is `ocpi-kit`'s client and `MockPeer`; the node is the router
//! `roamd` mounts. Every rule is checked in each version `roamd` speaks, so a
//! version is never the way around one.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use emob_core::PartyId;
use emob_service::Actor;
use emob_service::journal::{Journal as _, Memory};
use ocpi_kit::VersionNumber;
use ocpi_kit::client::{ClientConfig, OcpiClient, Peer};
use ocpi_kit::convert::wire::ObjectKind;
use ocpi_kit::server::{InMemoryTokenStore, OcpiRouter};
use ocpi_kit::testkit::{MockPeer, registered_peer, sample};
use ocpi_kit::transport::{CredentialsToken, OcpiError, Patch};
use ocpi_kit::types::{PartyRef, Url};
use ocpi_kit::v2_3_0::credentials::PartyRole;
use ocpi_kit::v2_3_0::types::Role;
use roamd::inbound::{Handoff, Handshake, LEGACY_EMSP, MintToken};
use roamd::reach::ReachBack;
use roamd::{Node, Roamd};
use serde_json::{Value, json};

const V2_1_1: VersionNumber = VersionNumber::V2_1_1;
const TOKEN_A: &str = "TOKEN-A-HANDED-OVER-BY-EMAIL";
const TOKEN_B: &str = "TOKEN-B-FROM-THE-PARTNER";
/// The eMSP partner, the CPO partner, and one the estate grants both roles.
const EMSP: &str = "DE*EMT";
const CPO: &str = "NL*TNM";
const BOTH: &str = "BE*ALT";

const BILLING: &str = r#"{ name = "P", street = "Ring 2", post_code = "80331", city = "München", country = "DE", vat_id = "DE123456789" }"#;

type Shared = Arc<Mutex<Node<Memory>>>;

fn party(text: &str) -> PartyRef {
    let (country, id) = text.split_once('*').unwrap();
    PartyRef::new(country, id).unwrap()
}

fn data_key() -> emob_service::vault::DataKey {
    emob_service::vault::DataKey::from_bytes(&[5; 32])
}

/// The partners as an operator writes them: read by the daemon's own loader,
/// so what the estate cannot say, no test here can assume.
fn state() -> Roamd {
    let estate: roamd::daemon::Estate = emob_service::estate::from_str_at(
        &format!(
            r#"
        deployment = {{ origin = "http://127.0.0.1", tenant = "t" }}
        parties = {{ operator = "DE*ABC", provider = "DE*EMP" }}
        stations = []
        partners = [
            {{ party = "{EMSP}", token_a_env = "A", billing = {BILLING} }},
            {{ party = "{CPO}", roles = ["cpo"], token_a_env = "B", billing = {BILLING} }},
            {{ party = "{BOTH}", roles = ["cpo", "emsp"], token_a_env = "C", billing = {BILLING} }},
        ]
        [services]
        billd = "http://billd"
        roamd = "http://roamd"
        empd = "http://empd"
        csmsd = "http://csmsd"
        webhook_secret_env = "WEBHOOK"
        service_token_env = "SERVICE"
        [roaming]
        public_url = "http://127.0.0.1/ocpi"
        "#
        ),
        "estate.toml",
    )
    .unwrap();
    Roamd::new(roamd::daemon::registry(&estate))
}

fn handshake(node: &Shared, base: &str) -> Handshake<Memory> {
    let parties = emob_service::estate::Parties {
        operator: "DE*ABC".parse().unwrap(),
        provider: "DE*EMP".parse().unwrap(),
    };
    let mint: MintToken = Arc::new(|peer: &str| format!("TOKEN-FOR-{peer}"));
    Handshake::new(
        roamd::daemon::credentials(&parties, base).unwrap(),
        Arc::clone(node),
        mint,
        ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
}

/// `roamd`'s router over an in-memory node that offered every partner Token A.
async fn node() -> (String, Shared) {
    let mut held = Node::open(state(), Memory::new(), data_key()).unwrap();
    for partner in [EMSP, CPO, BOTH] {
        held.offer(&Actor::Estate, partner, &format!("{TOKEN_A}-{partner}"))
            .unwrap();
    }
    let node = Arc::new(Mutex::new(held));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/ocpi", listener.local_addr().unwrap());
    let provider: PartyId = "DE*EMP".parse().unwrap();
    let app = roamd::inbound::router(
        Url::new_lenient(base.clone()),
        "/ocpi",
        Arc::clone(&node),
        handshake(&node, &base),
        roamd::emsp::Tokens::new(
            Arc::clone(&node),
            "http://127.0.0.1:9",
            "service".to_owned(),
            provider.clone(),
        ),
        roamd::cpo::Cpo::reaching(
            Arc::clone(&node),
            "DE*ABC".parse().unwrap(),
            "http://127.0.0.1:9",
            "service".to_owned(),
            ReachBack::strict().unwrap(),
        )
        .unwrap(),
        Handoff {
            emitter: emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("https://emob.example", "test").unwrap(),
                "roamd",
            ),
            provider,
            keys: Arc::new(emob_eichrecht::KeyRegistry::new()),
        },
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    (base, node)
}

/// A partner's platform in `versions`, which takes Token B from `roamd`.
async fn platform(who: &str, role: Role, versions: &[VersionNumber]) -> (MockPeer, String) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = Url::new_lenient(format!("http://{}", listener.local_addr().unwrap()));
    let peer = MockPeer::new(base.clone(), party(who), role);
    let us = vec![
        PartyRole::new(party("DE*ABC"), Role::Cpo),
        PartyRole::new(party("DE*EMP"), Role::Emsp),
    ];
    let tokens = Arc::new(InMemoryTokenStore::new());
    tokens.insert(
        CredentialsToken::new(TOKEN_B).unwrap(),
        registered_peer("roamd", us.clone()).with_version(versions[0].clone()),
    );
    tokens.insert(
        CredentialsToken::new(TOKEN_A).unwrap(),
        ocpi_kit::testkit::bootstrap_peer("roamd", us),
    );
    let router = OcpiRouter::new(base.clone(), tokens)
        .versions(versions.iter().filter(|v| **v != V2_1_1).cloned());
    let router = if versions.contains(&V2_1_1) {
        router.serve_2_1_1_as(PartyRole::new(party(who), role))
    } else {
        router
    };
    let app = peer.mount(router).build();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (peer, base.join("versions").as_str().to_owned())
}

fn client() -> OcpiClient {
    OcpiClient::with_config(ClientConfig::for_testing()).unwrap()
}

fn credentials(
    who: &str,
    role: Role,
    versions_url: &str,
) -> ocpi_kit::v2_3_0::credentials::Credentials {
    let mut theirs = sample::credentials(TOKEN_B, versions_url).unwrap();
    let held = party(who);
    theirs.roles.truncate(1);
    theirs.roles[0].role = role;
    theirs.roles[0].country_code = held.country_code;
    theirs.roles[0].party_id = held.party_id;
    theirs
}

/// The versions URL a partner in `role` is handed: a 2.1.1 CPO's is apart.
fn root(base: &str, role: Role, version: &VersionNumber) -> String {
    if *version == V2_1_1 && role == Role::Cpo {
        format!("{base}/{LEGACY_EMSP}/versions")
    } else {
        format!("{base}/versions")
    }
}

async fn register(
    base: &str,
    who: &str,
    role: Role,
    version: &VersionNumber,
    versions_url: &str,
) -> Result<Peer, OcpiError> {
    let client = client();
    ocpi_kit::client::Registration::new(
        Url::new_lenient(root(base, role, version)),
        CredentialsToken::new(format!("{TOKEN_A}-{who}")).unwrap(),
    )
    .discover(client.transport())
    .await?
    .select(client.transport(), version)
    .await?
    .register(client.transport(), &credentials(who, role, versions_url))
    .await
}

fn registered(node: &Shared, who: &str) -> Option<roamd::Registration> {
    node.lock()
        .unwrap()
        .state()
        .peers()
        .registered()
        .find(|r| r.peer_id == who)
        .cloned()
}

// 064-the-estate-among-others/SR-451
#[tokio::test]
async fn sr_451_an_emsp_registers_in_each_version_and_pushes_its_cards() {
    for version in roamd::peering::versions() {
        let (base, node) = node().await;
        let (_, theirs) = platform(EMSP, Role::Emsp, std::slice::from_ref(&version)).await;
        let roamd = register(&base, EMSP, Role::Emsp, &version, &theirs)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        let held = registered(&node, EMSP).expect("journalled");
        assert_eq!(held.version, version);
        assert_eq!(
            held.roles,
            [(EMSP.parse().unwrap(), emob_core::Role::Emsp)],
            "{version}"
        );
        assert!(held.endpoint("cdrs", "RECEIVER").is_some(), "{version}");

        // The answer names the operator, whichever shape it was written in.
        assert!(roamd.holds(&party("DE*ABC"), Role::Cpo), "{version}");

        let mut card = sample::token("04A1B2C3D4E5F6").unwrap();
        card.country_code = party(EMSP).country_code;
        card.party_id = party(EMSP).party_id;
        let client = client();
        let us = client.peer(&roamd, party(EMSP));
        us.tokens_receiver()
            .put_token(&party(EMSP), &card)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        // …and never another partner's.
        let mut foreign = card.clone();
        foreign.country_code = "NL".into();
        foreign.party_id = "XYZ".into();
        assert!(
            us.tokens_receiver()
                .put_token(&party("NL*XYZ"), &foreign)
                .await
                .is_err(),
            "{version}"
        );
        let read = us
            .tokens_receiver()
            .token(&party(EMSP), "04A1B2C3D4E5F6", None)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        assert_eq!(read.contract_id, card.contract_id, "{version}");
        for module in ["locations", "tariffs", "sessions", "cdrs"] {
            assert!(held_endpoint(&roamd, module).contains(&format!("/ocpi/{version}/")));
        }
    }
}

fn held_endpoint(roamd: &Peer, module: &str) -> String {
    roamd
        .endpoints()
        .find(|(id, _, _)| id.as_str() == module)
        .map(|(_, _, url)| url.as_str().to_owned())
        .unwrap_or_else(|| panic!("{module} is advertised"))
}

// 064-the-estate-among-others/SR-451
#[tokio::test]
async fn sr_451_a_cpo_reports_a_session_and_its_record_in_each_version() {
    for version in roamd::peering::versions() {
        let (base, node) = node().await;
        let (_, theirs) = platform(CPO, Role::Cpo, std::slice::from_ref(&version)).await;
        let roamd = register(&base, CPO, Role::Cpo, &version, &theirs)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        assert!(roamd.holds(&party("DE*EMP"), Role::Emsp), "{version}");
        let client = client();
        let us = client.peer(&roamd, party(CPO));

        let mut session = sample::session("S-1").unwrap();
        session.country_code = party(CPO).country_code;
        session.party_id = party(CPO).party_id;
        us.sessions_receiver()
            .put_session(&party(CPO), &session)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        // The field the versions write differently crosses in a patch too.
        let patch: Patch<ocpi_kit::v2_3_0::sessions::Session> = serde_json::from_value(json!({
            "total_cost": { "before_taxes": 4.2 }, "last_updated": "2026-12-18T10:30:00Z",
        }))
        .unwrap();
        us.sessions_receiver()
            .patch(&party(CPO), "S-1", &patch)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        let stored = {
            let held = node.lock().unwrap();
            let (owner, session) = held.state().sessions().next().expect("stored");
            assert_eq!(owner.to_string(), CPO);
            serde_json::to_value(session).unwrap()
        };
        assert_eq!(
            stored["total_cost"]["before_taxes"].to_string(),
            "4.2",
            "{version}: {stored}"
        );

        let mut cdr = sample::cdr("C-1").unwrap();
        cdr.country_code = party(CPO).country_code;
        cdr.party_id = party(CPO).party_id;
        let at = us
            .cdrs()
            .post(&cdr)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"))
            .expect("a Location");
        assert!(
            at.as_str().contains(&format!("/{version}/receiver/cdrs/")),
            "{at:?}"
        );
        let read: Value = reqwest::Client::new()
            .get(at.as_str())
            .header("authorization", header(&roamd))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(read["data"]["id"], "C-1", "{version}: {read}");
        let ended = if version == V2_1_1 {
            "stop_date_time"
        } else {
            "end_date_time"
        };
        assert!(read["data"].get(ended).is_some(), "{version}: {read}");
    }
}

/// Where `roamd` receives `module` from a partner.
fn receiver(roamd: &Peer, module: &str) -> String {
    roamd
        .endpoints()
        .find(|(id, role, _)| {
            id.as_str() == module
                && (*roamd.version() == V2_1_1 || *role == ocpi_kit::InterfaceRole::Receiver)
        })
        .map(|(_, _, url)| url.as_str().to_owned())
        .unwrap_or_else(|| panic!("{module} is received"))
}

/// Where `roamd` serves `module` to a partner.
fn sender(roamd: &Peer, module: &str) -> String {
    roamd
        .endpoints()
        .find(|(id, role, _)| {
            id.as_str() == module
                && (*roamd.version() == V2_1_1 || *role == ocpi_kit::InterfaceRole::Sender)
        })
        .map(|(_, _, url)| url.as_str().to_owned())
        .unwrap_or_else(|| panic!("{module} is served"))
}

/// A session and a record of `issuer`'s card at one of emob's points.
fn sent_to(node: &Shared, issuer: &str, id: &str) {
    use emob_service::journal::Personal;
    let issuer: PartyId = issuer.parse().unwrap();
    let mut session = sample::session(id).unwrap();
    session.cdr_token.country_code = party(BOTH).country_code;
    session.cdr_token.party_id = party(BOTH).party_id;
    let mut cdr = sample::cdr(id).unwrap();
    cdr.cdr_token = session.cdr_token.clone();
    let mut node = node.lock().unwrap();
    for event in [
        roamd::node::Event::SessionSent {
            issuer: issuer.clone(),
            station: "CP-1".to_owned(),
            transaction: id.to_owned(),
            session: Personal::new(id, Box::new(session)),
        },
        roamd::node::Event::Consigned {
            consignment: Box::new(roamd::Consignment {
                key: emob_cdr::CdrKey {
                    party: "DE*ABC".parse().unwrap(),
                    id: id.parse().unwrap(),
                },
                reach: emob_roam::Reach::Direct(issuer),
                wire: emob_roam::Wire::Ocpi,
                ended_at: time::OffsetDateTime::now_utc(),
                delivery: roamd::Delivery::Pending,
                supersedes: None,
            }),
            document: Some(Personal::new(id, Box::new(cdr))),
            notes: Vec::new(),
        },
    ] {
        node.note(&Actor::Timer, event).unwrap();
    }
}

fn header(peer: &Peer) -> String {
    if *peer.version() == V2_1_1 {
        peer.token().to_header_value_unencoded()
    } else {
        peer.token().to_header_value()
    }
}

/// One request with `peer`'s own token: the OCPI code and the body.
async fn ask(peer: &Peer, method: reqwest::Method, url: &str, body: Option<Value>) -> (i64, Value) {
    let mut request = reqwest::Client::new()
        .request(method, url)
        .header("authorization", header(peer));
    if let Some(body) = body {
        request = request.json(&body);
    }
    let answer: Value = request
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap_or_default();
    (answer["status_code"].as_i64().unwrap_or(0), answer)
}

/// Everything the node holds of a party's, to compare before and after.
fn held_of(node: &Shared, who: &str) -> String {
    let who: PartyId = who.parse().unwrap();
    let node = node.lock().unwrap();
    let state = node.state();
    let card = state.cpo().card_of(&who, "B-CARD").map(|c| &c.token);
    let sessions: Vec<_> = state.sessions().filter(|(o, _)| **o == who).collect();
    let record = state.document_received(&emob_cdr::CdrKey {
        party: who.clone(),
        id: "B-CDR".parse().unwrap(),
    });
    format!("{card:?}\n{sessions:?}\n{record:?}")
}

// 064-the-estate-among-others/SR-451
#[tokio::test]
async fn sr_451_no_version_is_a_way_to_another_partners_cards_sessions_or_records() {
    use reqwest::Method;
    for version in roamd::peering::versions() {
        // Two eMSPs: B's card is B's alone.
        let (base, node) = node().await;
        let mut peers = Vec::new();
        for who in [EMSP, BOTH] {
            let (_, theirs) = platform(who, Role::Emsp, std::slice::from_ref(&version)).await;
            peers.push(
                register(&base, who, Role::Emsp, &version, &theirs)
                    .await
                    .unwrap_or_else(|e| panic!("{version}: {e}")),
            );
        }
        let [a, b] = &peers[..] else { unreachable!() };
        let mut card = sample::token("B-CARD").unwrap();
        card.country_code = party(BOTH).country_code;
        card.party_id = party(BOTH).party_id;
        client()
            .peer(b, party(BOTH))
            .tokens_receiver()
            .put_token(&party(BOTH), &card)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        let written = b
            .outbound(ObjectKind::Token, serde_json::to_value(&card).unwrap())
            .unwrap()
            .value;
        let before = held_of(&node, BOTH);
        assert!(before.starts_with("Some"), "{version}: {before}");
        let url = format!("{}/BE/ALT/B-CARD", receiver(b, "tokens"));
        let patch = json!({ "valid": false, "last_updated": "2027-01-01T00:00:00Z" });
        assert_eq!(ask(b, Method::GET, &url, None).await.0, 1000, "{version}");
        for (method, body) in [
            (Method::GET, None),
            (Method::PUT, Some(written.clone())),
            (Method::PATCH, Some(patch)),
        ] {
            let (code, answer) = ask(a, method.clone(), &url, body).await;
            assert!((2000..3000).contains(&code), "{version} {method}: {answer}");
        }
        let start = format!("{}/START_SESSION", receiver(a, "commands"));
        let command = json!({ "response_url": "http://127.0.0.1:9/r", "token": written,
                              "location_id": "LOC-1", "evse_uid": "DE*ABC*E00001" });
        let (_, answer) = ask(a, Method::POST, &start, Some(command.clone())).await;
        assert_eq!(answer["data"]["result"], "REJECTED", "{version}: {answer}");
        if version != V2_1_1 {
            // 2.1.1 names no owner: there the uid is A's own by definition.
            assert!(
                answer.to_string().contains("not one this partner issues"),
                "{version}: {answer}"
            );
        }
        // B's own command gets past the card and fails at the EVSE.
        let theirs = format!("{}/START_SESSION", receiver(b, "commands"));
        let (_, answer) = ask(b, Method::POST, &theirs, Some(command)).await;
        assert_eq!(answer["data"]["result"], "REJECTED", "{version}: {answer}");
        assert!(!answer.to_string().contains("not one this partner issues"));

        // B's session and record at emob's points are read, and stopped, by B.
        sent_to(&node, BOTH, "B-AT-EMOB");
        for (module, id) in [("sessions", "B-AT-EMOB"), ("cdrs", "B-AT-EMOB")] {
            let from = "?date_from=2020-01-01T00:00:00Z";
            let mine = ask(b, Method::GET, &(sender(b, module) + from), None).await;
            assert!(mine.1.to_string().contains(id), "{version}: {}", mine.1);
            let (code, theirs) = ask(a, Method::GET, &(sender(a, module) + from), None).await;
            assert_eq!(code, 1000, "{version}: {theirs}");
            assert_eq!(theirs["data"], json!([]), "{version} {module}");
        }
        let stop = format!("{}/STOP_SESSION", receiver(a, "commands"));
        let command = json!({ "response_url": "http://127.0.0.1:9/r", "session_id": "B-AT-EMOB" });
        let (_, answer) = ask(a, Method::POST, &stop, Some(command)).await;
        assert_ne!(answer["data"]["result"], "ACCEPTED", "{version}: {answer}");
        // An eMSP is no caller of the eMSPs' own door, where 2.1.1 CPOs are.
        if version == V2_1_1 {
            let door = format!("{base}/{LEGACY_EMSP}/2.1.1/sessions/BE/ALT/B-AT-EMOB");
            let (code, answer) = ask(a, Method::GET, &door, None).await;
            assert_ne!(code, 1000, "{answer}");
        }
        assert_eq!(held_of(&node, BOTH), before, "{version}");

        // Two CPOs: B's session and record are B's alone.
        let (base, node) = self::node().await;
        let mut peers = Vec::new();
        for who in [CPO, BOTH] {
            let (_, theirs) = platform(who, Role::Cpo, std::slice::from_ref(&version)).await;
            peers.push(
                register(&base, who, Role::Cpo, &version, &theirs)
                    .await
                    .unwrap_or_else(|e| panic!("{version}: {e}")),
            );
        }
        let [a, b] = &peers[..] else { unreachable!() };
        let mut session = sample::session("B-S1").unwrap();
        session.country_code = party(BOTH).country_code;
        session.party_id = party(BOTH).party_id;
        let session = b
            .outbound(ObjectKind::Session, serde_json::to_value(&session).unwrap())
            .unwrap()
            .value;
        let url = format!("{}/BE/ALT/B-S1", receiver(b, "sessions"));
        let (code, answer) = ask(b, Method::PUT, &url, Some(session.clone())).await;
        assert_eq!(code, 1000, "{version}: {answer}");
        let mut cdr = sample::cdr("B-CDR").unwrap();
        cdr.country_code = party(BOTH).country_code;
        cdr.party_id = party(BOTH).party_id;
        let record = client()
            .peer(b, party(BOTH))
            .cdrs()
            .post(&cdr)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"))
            .expect("a Location");
        let before = held_of(&node, BOTH);
        assert!(
            before.contains("B-S1") && before.contains("B-CDR"),
            "{before}"
        );
        let ended = json!({ "status": "COMPLETED", "last_updated": "2027-01-01T00:00:00Z" });
        for (method, at, body) in [
            (Method::GET, url.as_str(), None),
            (Method::PUT, url.as_str(), Some(session)),
            (Method::PATCH, url.as_str(), Some(ended)),
            (Method::GET, record.as_str(), None),
        ] {
            let (code, answer) = ask(a, method.clone(), at, body).await;
            assert!(
                (2000..3000).contains(&code),
                "{version} {method} {at}: {answer}"
            );
        }
        // A 2.1.1 record names no owner, so A can file one only as its own.
        let filed = client().peer(a, party(CPO)).cdrs().post(&cdr).await;
        assert!(filed.is_err() || version == V2_1_1, "{version}");
        assert_eq!(held_of(&node, BOTH), before, "{version}");
    }
}

// 064-the-estate-among-others/SR-451
#[tokio::test]
async fn sr_451_a_partner_calls_only_the_version_it_registered() {
    let (base, _) = node().await;
    let (_, theirs) = platform(EMSP, Role::Emsp, &[VersionNumber::V2_2_1]).await;
    let roamd = register(&base, EMSP, Role::Emsp, &VersionNumber::V2_2_1, &theirs)
        .await
        .unwrap();
    for (other, header) in [
        ("2.3.0", roamd.token().to_header_value()),
        ("2.1.1", roamd.token().to_header_value_unencoded()),
    ] {
        let answer: Value = reqwest::Client::new()
            .get(format!("{base}/{other}/locations"))
            .header("authorization", header)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(answer["status_code"], 2001, "{answer}");
        let why = answer["status_message"].as_str().unwrap();
        assert!(why.contains("2.2.1") && why.contains(other), "{why}");
    }
}

// 064-the-estate-among-others/SR-454
#[tokio::test]
async fn sr_454_a_partner_with_no_common_version_is_refused_by_name_and_leaves_nothing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at: SocketAddr = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/versions",
        axum::routing::get(move || async move {
            axum::Json(
                json!({ "status_code": 1000, "timestamp": "2026-12-18T10:00:00Z",
                "data": [{ "version": "2.0", "url": format!("http://{at}/2.0") }] }),
            )
        }),
    );
    tokio::spawn(async move { axum::serve(listener, app).await });
    let theirs = format!("http://{at}/versions");

    let (base, node) = node().await;
    let refused = register(&base, EMSP, Role::Emsp, &VersionNumber::V2_3_0, &theirs)
        .await
        .expect_err("nothing in common");
    // The versions called and served, and not what this node read at theirs.
    let refused = refused.to_string();
    assert!(
        refused.contains("registering in 2.3.0") && !refused.contains("offers 2.0"),
        "{refused}"
    );
    let initiated = handshake(&node, &base)
        .initiate(EMSP, &theirs, TOKEN_A)
        .await
        .expect_err("nothing in common");
    assert!(initiated.contains("DE*EMT offers 2.0"), "{initiated}");
    assert!(registered(&node, EMSP).is_none());
    let kinds: Vec<String> = node
        .lock()
        .unwrap()
        .journal()
        .records()
        .unwrap()
        .iter()
        .map(|record| record.kind.clone())
        .collect();
    assert!(kinds.iter().all(|kind| kind == "offered"), "{kinds:?}");
}

/// A 2.1.1 connection is one CPO and one eMSP, so the door decides the role:
/// a CPO at the eMSPs' door is not taken for an eMSP.
#[tokio::test]
async fn a_2_1_1_cpo_at_the_wrong_door_is_refused() {
    let (base, node) = node().await;
    let (_, theirs) = platform(CPO, Role::Emsp, &[V2_1_1]).await;
    register(&base, CPO, Role::Emsp, &V2_1_1, &theirs)
        .await
        .expect_err("NL*TNM is no eMSP");
    assert!(registered(&node, CPO).is_none());
}

// 064-the-estate-among-others/SR-451
#[tokio::test]
async fn sr_451_this_node_registers_with_a_2_1_1_partner_in_the_one_role_that_fits() {
    let (base, node) = node().await;
    for (who, theirs, ours) in [(EMSP, Role::Emsp, "ABC"), (CPO, Role::Cpo, "EMP")] {
        let (_, versions) = platform(who, theirs, &[V2_1_1]).await;
        handshake(&node, &base)
            .initiate(who, &versions, TOKEN_A)
            .await
            .unwrap_or_else(|e| panic!("{who}, who meets {ours}: {e}"));
        let held = registered(&node, who).unwrap();
        assert_eq!(held.version, V2_1_1);
        assert_eq!(held.roles.len(), 1);
        assert_eq!(held.roles[0].0.to_string(), who);
    }
    let (_, versions) = platform(BOTH, Role::Emsp, &[V2_1_1]).await;
    let refused = handshake(&node, &base)
        .initiate(BOTH, &versions, TOKEN_A)
        .await
        .expect_err("two roles on one 2.1.1 connection");
    assert!(refused.contains("exactly one of the two"), "{refused}");
    assert!(registered(&node, BOTH).is_none());
}

// 064-the-estate-among-others/SR-451
#[tokio::test]
async fn sr_451_a_put_at_another_versions_endpoint_moves_the_partner_there() {
    let (base, node) = node().await;
    let both = [VersionNumber::V2_2_1, VersionNumber::V2_3_0];
    let (_, theirs) = platform(EMSP, Role::Emsp, &both).await;
    let old = register(&base, EMSP, Role::Emsp, &VersionNumber::V2_2_1, &theirs)
        .await
        .unwrap();
    assert_eq!(
        registered(&node, EMSP).unwrap().version,
        VersionNumber::V2_2_1,
        "the version whose endpoint was called, though a newer one is common"
    );
    let client = client();
    let moving = |token: CredentialsToken| {
        let (client, base) = (&client, &base);
        let theirs = credentials(EMSP, Role::Emsp, &theirs);
        async move {
            ocpi_kit::client::Registration::new(
                Url::new_lenient(format!("{base}/versions")),
                token.clone(),
            )
            .discover(client.transport())
            .await?
            .select(client.transport(), &VersionNumber::V2_3_0)
            .await?
            .update(client.transport(), &token, &theirs)
            .await
        }
    };
    moving(CredentialsToken::new("NOT-ITS-TOKEN").unwrap())
        .await
        .expect_err("a stranger moves nobody");
    assert_eq!(
        registered(&node, EMSP).unwrap().version,
        VersionNumber::V2_2_1
    );
    moving(old.token().clone()).await.unwrap();
    assert_eq!(
        registered(&node, EMSP).unwrap().version,
        VersionNumber::V2_3_0
    );
}

/// A 2.2.1 platform that compares its token as it was issued, without Base64,
/// which many do `[OCPI 2.3.0 §transport_and_format_authorization_header]`.
async fn unencoded(who: &'static str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let at = format!("http://{}", listener.local_addr().unwrap());
    let base = at.clone();
    let app = axum::Router::new().fallback(move |uri: http::Uri, headers: http::HeaderMap| {
        let base = base.clone();
        async move {
            let known = [TOKEN_A, TOKEN_B]
                .iter()
                .any(|token| headers["authorization"] == format!("Token {token}"));
            if !known {
                let refused = json!({ "status_code": 2001, "timestamp": "2026-12-18T10:00:00Z" });
                return (http::StatusCode::UNAUTHORIZED, axum::Json(refused));
            }
            let (country, id) = who.split_once('*').unwrap();
            let data = match uri.path() {
                "/versions" => json!([{ "version": "2.2.1", "url": format!("{base}/2.2.1") }]),
                "/2.2.1" => json!({ "version": "2.2.1", "endpoints": [
                        { "identifier": "credentials", "role": "RECEIVER",
                          "url": format!("{base}/2.2.1/credentials") },
                    ] }),
                _ => json!({ "token": TOKEN_B, "url": format!("{base}/versions"), "roles": [
                        { "role": "EMSP", "party_id": id, "country_code": country,
                          "business_details": { "name": who } },
                    ] }),
            };
            let body = json!({ "status_code": 1000, "timestamp": "2026-12-18T10:00:00Z",
                                   "data": data });
            (http::StatusCode::OK, axum::Json(body))
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    format!("{at}/versions")
}

/// The form of token a partner takes is kept with its registration, whoever
/// started it: every later call sends that form.
#[tokio::test]
async fn a_partner_that_takes_only_an_unencoded_token_keeps_getting_one() {
    let theirs = unencoded(EMSP).await;
    let us = party("DE*ABC");
    let form = |held: &roamd::Registration| {
        let peer = held.as_client_peer(&data_key(), &us).unwrap();
        peer.quirks().send_unencoded_token
    };

    let (base, node) = node().await;
    register(&base, EMSP, Role::Emsp, &VersionNumber::V2_2_1, &theirs)
        .await
        .unwrap();
    assert!(
        form(&registered(&node, EMSP).unwrap()),
        "it registered here"
    );

    let (base, node) = self::node().await;
    handshake(&node, &base)
        .initiate(EMSP, &theirs, TOKEN_A)
        .await
        .unwrap();
    assert!(
        form(&registered(&node, EMSP).unwrap()),
        "emob registered there"
    );

    // One that decodes it is sent Base64.
    let (_, theirs) = platform(EMSP, Role::Emsp, &[VersionNumber::V2_2_1]).await;
    let (base, node) = self::node().await;
    register(&base, EMSP, Role::Emsp, &VersionNumber::V2_2_1, &theirs)
        .await
        .unwrap();
    assert!(!form(&registered(&node, EMSP).unwrap()));
}
