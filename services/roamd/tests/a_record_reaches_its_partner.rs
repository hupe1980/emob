//! A record leaves for the party that will pay it, and one that arrives is answered:
//!
//! 1. **who is owed it**: the card's issuer, the partner that allowed the charge;
//! 2. **whether it may be sent**: `[OCPI 2.3.0 §mod_cdrs]` seals a CDR once the eMSP has
//!    taken it;
//! 3. **which records are late**, against the window *that partner* agreed to;
//! 4. **what to do with one that arrives**: accept, dispute, or refuse, with a retry told
//!    apart from a restatement.

use emob_cdr::{CdrBuilder, CdrKey, EvidenceRef};
use emob_core::{Currency, Direction, Energy, PartyId};
use emob_eichrecht::registry::{ComponentRef, RegisteredKey};
use emob_eichrecht::{Evidence, KeyRegistry};
use emob_roam::ocpi::cdr::{Context, SignedPayload};
use emob_roam::{Partner, PartnerRegistry, Reach, RoamingToken, TokenType, Wire};
use emob_session::{
    Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
};
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use ocmf::{Curve, PublicKey};
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{DerSignature, SigningKey};
use roamd::{Delivery, DispatchError, Roamd, Verdict};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::str::FromStr;
use time::macros::datetime;

const METER_SERIAL: &str = "BQ27400330016";

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).expect("a decimal literal")
}

fn kwh(s: &str) -> Energy {
    Energy::from_kwh(dec(s)).expect("a non-negative energy")
}

fn at(minute: i64) -> time::OffsetDateTime {
    datetime!(2026-06-02 10:00 +2) + time::Duration::minutes(minute)
}

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x42u8; 32].into()).expect("a valid scalar")
}

/// A genuinely signed record, so the far end verifies rather than trusts.
fn signed_record(pagination: u64, marker: &str, register: &str, minute: i64) -> String {
    let payload = format!(
        r#"{{"FV":"1.4","GI":"ACME CS-1","GS":"GW-1","PG":"T{pagination}","MV":"Phoenix Contact","MM":"EEM-350-D-MCB","MS":"{METER_SERIAL}","IS":true,"IL":"TRUSTED","IF":["OCPP_AUTH_TLS"],"IT":"CENTRAL","RD":[{{"TM":"2026-06-02T{:02}:{:02}:00,000+0200 S","TX":"{marker}","RV":{register},"RI":"01-00:B2.08.00*FF","RU":"kWh","RT":"AC","EF":"","ST":"G"}}]}}"#,
        10 + (minute / 60),
        minute % 60,
    );
    let digest = Sha256::digest(payload.as_bytes());
    let signature: DerSignature = signing_key().sign_prehash(&digest).expect("a signature");
    format!(
        "OCMF|{payload}|{{\"SD\":\"{}\"}}",
        hex::encode(signature.as_bytes())
    )
}

fn raw_records() -> Vec<String> {
    vec![
        signed_record(1, "B", "100.000", 0),
        signed_record(2, "E", "129.500", 30),
    ]
}

fn key_registry() -> KeyRegistry {
    let mut registry = KeyRegistry::new();
    registry
        .insert(
            ComponentRef::GatewayAndMeter {
                gateway: "GW-1".into(),
                meter: METER_SERIAL.into(),
            },
            RegisteredKey::unbounded(
                PublicKey::from_sec1(
                    Curve::Secp256r1,
                    signing_key()
                        .verifying_key()
                        .to_sec1_point(false)
                        .as_bytes(),
                )
                .expect("a well-formed SEC1 point"),
                "type approval 2026-01",
            ),
        )
        .expect("one key per component");
    registry
}

fn session() -> Session {
    let mut session = Session::open(
        "s-roam".parse().expect("a valid session id"),
        "DE*AB7*E840*6487".parse().expect("a valid EVSE id"),
        Authorization {
            path: emob_session::AuthPath::Roaming,
            subject: emob_session::Subject::Contract {
                id: "c-1".parse().expect("a valid contract id"),
                emaid: Some("NL-TNM-C00122045-K".parse().expect("a valid eMAID")),
            },
            token_ref: Some(emob_session::TokenRef::new("a".repeat(64)).expect("a digest")),
            authorization_reference: Some("auth-77".into()),
        },
        at(0),
    );
    session
        .transition_to(SessionState::Charging, at(0))
        .expect("a session charges");
    session
        .attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    )
                    .signed(),
                    MeterReading::new(
                        at(30),
                        kwh("129.500"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    )
                    .signed(),
                ],
            )
            .expect("an ascending series"),
        )
        .expect("one series per direction");
    session.end(at(30), EndReason::Local).expect("it ends");
    session
}

/// What the CPO charges the provider.
fn wholesale() -> Tariff {
    Tariff::simple(
        "cpo-ad-hoc".parse().expect("a valid tariff id"),
        Currency::EUR,
        TariffKind::AdHoc,
        emob_core::TimeZone::new("Europe/Berlin").expect("a bundled zone"),
        vec![PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
    )
}

fn token() -> RoamingToken {
    RoamingToken::new(
        PartyId::new("NL", "TNM").expect("a valid party"),
        "045F2C9A",
        TokenType::Rfid,
        "NL-TNM-C00122045-K".parse().expect("a valid contract id"),
    )
    .expect("a routable token")
}

fn payloads() -> Vec<SignedPayload> {
    raw_records()
        .iter()
        .zip(["Start", "End"])
        .map(|(record, nature)| SignedPayload {
            nature: (*nature).to_owned(),
            plain_data: record.clone(),
            signed_data: record.clone(),
        })
        .collect()
}

fn evidence() -> Evidence {
    let texts = raw_records();
    let records: Vec<_> = texts
        .iter()
        .map(|r| ocmf::Record::parse(r).expect("well-formed OCMF"))
        .collect();
    Evidence::assemble(&records, &key_registry(), at(0))
}

fn issued(id: &str, supersedes: Option<CdrKey>) -> emob_cdr::Cdr {
    let binding = wholesale();
    let mut builder = CdrBuilder::from_session(&session(), Direction::Import)
        .expect("an ended session")
        .key(
            PartyId::new("DE", "ABC").expect("a valid party"),
            id.parse().expect("a valid CDR id"),
        )
        .evidence(EvidenceRef::from_evidence(&evidence(), "OCMF"))
        .rated_with(&binding);
    if let Some(previous) = supersedes {
        builder = builder.supersedes(previous);
    }
    builder.build().expect("a genuine session builds a record")
}

fn location() -> ocpi_kit::v2_3_0::cdrs::CdrLocation {
    use emob_poi::site::{
        Address, ChargingPoint, Connector, ConnectorType, Coordinates, Facility, Site,
    };
    let site = Site {
        facility: Facility::new("site-1"),
        name: "Autohof Nord".to_owned(),
        coordinates: Coordinates {
            latitude: dec("52.520008"),
            longitude: dec("13.404954"),
        },
        address: Address {
            street: "Hauptstraße".to_owned(),
            house_number: "12".to_owned(),
            postcode: "10719".to_owned(),
            city: "Berlin".to_owned(),
            country_code: "DE".to_owned(),
        },
        time_zone: emob_core::TimeZone::new("Europe/Berlin").expect("a bundled zone"),
        stations: Vec::new(),
    };
    let point = ChargingPoint::new(
        Facility::new("evse-1"),
        "DE*AB7*E840*6487".parse().expect("a valid EVSE id"),
        Connector::new(ConnectorType::Iec62196T2Combo, dec("150")),
    );
    emob_roam::ocpi::location::cdr_location(&site, &point, &point.connectors[0], 0)
        .expect("a publishable location")
}

/// The document this node would send, arriving at the other end, and the
/// evidence **this** node's own registry makes of the payloads inside it.
fn crossing() -> (ocpi_kit::v2_3_0::Cdr, EvidenceRef) {
    let node = node();
    let cdr = issued("cdr-77", None);
    let token = token();
    let context = Context {
        token: &token,
        location: location(),
        signed: payloads(),
        public_key: None,
        last_updated: at(31),
    };
    let document = emob_roam::ocpi::cdr::to_ocpi(
        &cdr,
        node.registry()
            .get(&PartyId::new("NL", "TNM").expect("a valid party"))
            .expect("a peered partner"),
        &context,
    )
    .expect("a rated import record crosses")
    .into_value_discarding_notes();

    let payloads = emob_roam::ocpi::cdr::inbound_payloads(&document);
    let records: Vec<_> = payloads
        .iter()
        .map(|payload| ocmf::Record::parse(&payload.signed_data).expect("verbatim OCMF"))
        .collect();
    let verified = Evidence::assemble(&records, &key_registry(), at(0));
    (document, EvidenceRef::from_evidence(&verified, "OCMF"))
}

/// The credential the partner pushes with: its own party, its own role, and
/// reaching only its own records.
fn peer() -> emob_service::Principal {
    emob_service::Principal::peer(
        PartyId::new("DE", "ABC").expect("a valid party"),
        emob_core::Role::Cpo,
        emob_service::Capabilities::root(),
    )
}

/// A node with a ledger to write to.
fn opened() -> Node<Memory> {
    Node::open(node(), Memory::new(), data_key()).expect("an empty journal folds")
}

/// `document`, pushed by the partner it names.
fn pushed(
    node: &mut Node<Memory>,
    document: &ocpi_kit::v2_3_0::Cdr,
    evidence: Option<EvidenceRef>,
) -> Verdict {
    node.receive(
        &Actor::partner(&PartyId::new("DE", "ABC").unwrap()),
        &peer(),
        &emob_roam::Crossing::lossless(document.clone()),
        evidence,
        |_| None,
    )
    .expect("the journal takes it")
}

fn node() -> Roamd {
    let mut partner = Partner::emsp(PartyId::new("NL", "TNM").unwrap())
        .on_signed_data()
        .settling_within(time::Duration::days(30));
    partner.cdr_owners = vec!["NL*TNM".parse().unwrap(), "BE*ALT".parse().unwrap()];
    Roamd::new(PartnerRegistry::new(PartyId::new("DE", "ABC").unwrap()).with(partner))
}

#[test]
fn a_record_is_routed_by_the_contract_and_sent_on_the_wire_the_registry_records() {
    let mut node = node();
    let cdr = issued("cdr-77", None);
    let token = token();

    // ── Routed by what the contract itself says ─────────────────────────────
    let consignment = node
        .consign(&cdr, &token)
        .expect("the contract's own issuer is a partner")
        .clone();
    assert_eq!(
        consignment.reach,
        Reach::Direct(PartyId::new("NL", "TNM").unwrap()),
        "a direct peer claiming the contract's namespace wins over a hub"
    );
    assert_eq!(consignment.wire, Wire::Ocpi);
    assert_eq!(consignment.delivery, Delivery::Pending);

    // ── The document is the crossing's, in OCPI 2.3.0 ─
    let signed = payloads();
    let context = Context {
        token: &token,
        location: location(),
        signed,
        public_key: None,
        last_updated: at(31),
    };
    let crossing = node
        .prepare(&cdr.key, &cdr, &context)
        .expect("a rated import record crosses");
    let document = &crossing.value;
    assert_eq!(document.total_energy.get().to_string(), "29.500");

    // ── …and a delivery is recorded after the answer, never before ──────────
    assert!(
        node.unsettled(at(31)).is_empty(),
        "nothing is late inside the window this partner agreed to"
    );
    node.accepted(
        &cdr.key,
        at(32),
        Some("https://emsp.example/ocpi/2.3.0/cdrs/9".to_owned()),
    )
    .expect("a consigned record can be acknowledged");

    let held = node.consignment(&cdr.key).expect("it is held");
    assert!(matches!(
        &held.delivery,
        Delivery::Accepted { location: Some(url), .. } if url.ends_with("/cdrs/9")
    ));
    assert_eq!(node.pending().count(), 0);
}

#[test]
fn a_record_the_partner_took_is_sealed_and_no_replacement_goes_beside_it() {
    // `[OCPI 2.3.0 §mod_cdrs]`: "Because a CDR is for billing purposes, it cannot be
    // changed or replaced once sent to the eMSP. Changes are simply not allowed. Instead,
    // a Credit CDR can be sent."
    let mut node = node();
    let original = issued("cdr-77", None);
    let token = token();
    node.consign(&original, &token).expect("it routes");
    node.accepted(&original.key, at(32), None)
        .expect("the partner took it");

    let error = node
        .consign(&original, &token)
        .expect_err("a sealed record is not sent again");
    assert!(
        matches!(error, DispatchError::AlreadyAccepted { .. }),
        "{error}"
    );
    assert!(error.to_string().contains("Credit CDR"), "{error}");

    // …and nor is a replacement: the partner would hold two records for one
    // session and settle both.
    let replacement = issued("cdr-78", Some(original.key.clone()));
    let error = node
        .consign(&replacement, &token)
        .expect_err("the original stands until it is reversed");
    assert!(
        matches!(error, DispatchError::NotReversed { .. }),
        "{error}"
    );
}

#[test]
fn a_record_past_the_window_its_partner_agreed_to_is_named() {
    // `[OCPI 2.3.0 §mod_cdrs]` makes the cadence an agreement between the two parties:
    // "if there is an agreement between parties to send them, for example, once a month,
    // that is also allowed by OCPI."
    let monthly = PartyId::new("NL", "TNM").unwrap();
    let daily = PartyId::new("FR", "GIR").unwrap();
    let mut node = Roamd::new(
        PartnerRegistry::new(PartyId::new("DE", "ABC").unwrap())
            .with(Partner::emsp(monthly.clone()).settling_within(time::Duration::days(30)))
            .with(
                Partner::emsp(daily.clone())
                    .issuing(daily.clone())
                    .settling_within(time::Duration::days(1)),
            ),
    );

    let cdr = issued("cdr-77", None);
    node.consign(&cdr, &token()).expect("it routes to NL*TNM");

    // A week later: inside one partner's window and well past the other's.
    let week = at(30) + time::Duration::days(7);
    assert!(
        node.unsettled(week).is_empty(),
        "a monthly settler is not late after a week"
    );

    let month = at(30) + time::Duration::days(31);
    let late = node.unsettled(month);
    assert_eq!(late.len(), 1);
    assert_eq!(late[0].recipient, monthly);
    assert_eq!(late[0].agreed, time::Duration::days(30));
    assert!(late[0].refused.is_none());
    let sentence = late[0].to_string();
    assert!(sentence.contains("NL*TNM"), "{sentence}");
    assert!(sentence.contains("[OCPI 2.3.0 §mod_cdrs]"), "{sentence}");

    // …and a refusal is late with its reason, because a refused record can be
    // corrected and sent again while an accepted one cannot.
    node.refused(&cdr.key, month, "total_cost does not match the periods")
        .expect("a consigned record can be refused");
    let late = node.unsettled(month);
    assert_eq!(
        late[0].refused.as_deref(),
        Some("total_cost does not match the periods")
    );
    assert!(late[0].to_string().contains("corrected and sent again"));
}

#[test]
fn a_partners_record_is_accepted_unpriced_and_never_taken_twice() {
    // The inbound half, which is the question `from_ocpi` deliberately does not
    // answer: it lands a record unpriced, and what to *do* with it is a
    // service's.
    let mut node = opened();
    // The same document this node would send, with its payloads verified against **this**
    // node's registry, never the key the document carries.
    let (document, ours) = crossing();

    let Verdict::Accepted(inbound) = pushed(&mut node, &document, Some(ours.clone())) else {
        panic!("a coherent document from a known partner is accepted");
    };
    assert!(
        inbound.cdr.cost.is_none(),
        "a partner's record arrives unpriced"
    );

    // A partner that re-sends after a timeout has not created a second session.
    assert!(matches!(
        pushed(&mut node, &document, Some(ours.clone())),
        Verdict::Duplicate { .. }
    ));
    assert_eq!(node.state().received().len(), 1);

    let mut alternate_case = document.clone();
    alternate_case.id = document.id.as_str().to_ascii_uppercase().into();
    assert!(matches!(
        pushed(&mut node, &alternate_case, Some(ours.clone())),
        Verdict::Duplicate { .. }
    ));
    for invalid_id in ["non-ASCII-ä".to_owned(), "x".repeat(40)] {
        let mut invalid = document.clone();
        invalid.id = invalid_id.into();
        assert!(matches!(
            pushed(&mut node, &invalid, None),
            Verdict::Rejected { .. }
        ));
    }
    assert_eq!(node.state().received().len(), 1);

    // A restatement under a held id is a **conflict**, never an upsert. The document
    // below is coherent: it says the car sat there a quarter of an hour longer.
    let mut restated = document.clone();
    restated.end_date_time = at(45).into();
    restated.total_time = ocpi_kit::types::Number::new(dec("0.75"));
    let verdict = pushed(&mut node, &restated, Some(ours));
    assert!(matches!(verdict, Verdict::Conflicted { .. }), "{verdict:?}");
    assert_eq!(node.state().received().len(), 1, "the held record stands");
}

#[test]
fn a_document_that_is_wrong_and_a_claim_that_does_not_hold_are_different_answers() {
    let mut node = opened();
    let cdr = issued("cdr-77", None);
    let token = token();
    let context = Context {
        token: &token,
        location: location(),
        signed: payloads(),
        public_key: None,
        last_updated: at(31),
    };
    let document = emob_roam::ocpi::cdr::to_ocpi(
        &cdr,
        node.state()
            .registry()
            .get(&PartyId::new("NL", "TNM").unwrap())
            .unwrap(),
        &context,
    )
    .expect("it crosses")
    .into_value_discarding_notes();

    // ── The document is wrong: the sender can fix it and send it again ──────
    let mut broken = document.clone();
    broken.total_energy = ocpi_kit::types::Number::new(dec("999.000"));
    let Verdict::Rejected { reasons } = pushed(&mut node, &broken, None) else {
        panic!("a document whose periods do not sum to its total is refused");
    };
    assert!(reasons.iter().any(|r| r.contains("periods")), "{reasons:?}");
    assert_eq!(node.state().received().len(), 0, "nothing was taken");

    // ── The document is fine and the claim does not hold on this side ───────
    // The partner's signed records do not verify against **our** key registry.
    let unverifiable = EvidenceRef {
        encoding_method: "OCMF".into(),
        payload_digests: vec![[0u8; 32]],
        identification_strength: emob_core::IdentificationStrength::None,
        energy_billable: false,
        duration_billable: false,
        direction: Some(Direction::Import),
        compensated_loss: None,
        tariff_changes: Vec::new(),
    };
    let Verdict::Disputed { key, reasons } = pushed(&mut node, &document, Some(unverifiable))
    else {
        panic!("a record this side cannot settle is disputed rather than refused");
    };
    assert_eq!(key.id.as_str(), "cdr-77");
    assert!(
        reasons.iter().any(|r| r.contains("not billable")),
        "{reasons:?}"
    );
    assert_eq!(
        node.state().received().len(),
        0,
        "a disputed record is not in the ledger: it has not been settled"
    );
}

#[test]
fn the_wire_a_partner_is_reached_on_is_a_field_rather_than_an_inference() {
    // Hubject is a hub **and** speaks OICP; GIREVE is a hub and speaks OCPI, so the wire
    // is not read off `Role::Hub`.
    let broker = PartyId::new("DE", "HUB").unwrap();
    let mut node = Roamd::new(
        PartnerRegistry::new(PartyId::new("DE", "ABC").unwrap())
            .with(Partner::hub(broker.clone()).over(Wire::Oicp)),
    );

    let cdr = issued("cdr-77", None);
    let consignment = node
        .consign(&cdr, &token())
        .expect("no direct peer claims the namespace, so the hub takes it")
        .clone();
    assert_eq!(
        consignment.reach,
        Reach::Hub {
            hub: broker.clone(),
            issuer: PartyId::new("NL", "TNM").unwrap(),
        },
        "the CPO still knows which provider the contract names"
    );
    assert_eq!(consignment.wire, Wire::Oicp);

    // …and reaching for the wrong builder is refused rather than sent.
    let token = token();
    let context = Context {
        token: &token,
        location: location(),
        signed: payloads(),
        public_key: None,
        last_updated: at(31),
    };
    let error = node
        .prepare(&cdr.key, &cdr, &context)
        .expect_err("this partner is not on OCPI");
    assert!(matches!(error, DispatchError::WrongWire { .. }), "{error}");
    assert!(error.to_string().contains("OICP"), "{error}");
}

// 064-the-estate-among-others/SR-448
#[test]
fn sr_448_a_record_is_routed_by_the_cards_issuer_not_by_its_contract_id() {
    let cdr = issued("cdr-77", None);

    // Nobody peers as the issuer: a partner is missing, and the refusal names it.
    let mut empty = Roamd::new(PartnerRegistry::new(PartyId::new("DE", "ABC").unwrap()));
    let error = empty
        .consign(&cdr, &token())
        .expect_err("nobody claims NL*TNM");
    assert!(error.to_string().contains("issued by NL*TNM"), "{error}");

    // The contract id names another provider's namespace, and one in an
    // eMSP's own scheme names none: the record goes to the card's issuer.
    for contract in ["DE-XYZ-C00122045-0", "loyalty-9931"] {
        let mut node = Roamd::new(
            PartnerRegistry::new(PartyId::new("DE", "ABC").unwrap())
                .with(Partner::emsp(PartyId::new("DE", "XYZ").unwrap()))
                .with(Partner::emsp(PartyId::new("NL", "TNM").unwrap())),
        );
        let token = RoamingToken {
            issuer: PartyId::new("NL", "TNM").unwrap(),
            uid: "045F2C9A".into(),
            token_type: TokenType::Rfid,
            contract_id: contract.parse().unwrap(),
        };
        let consignment = node.consign(&cdr, &token).expect("NL*TNM is a partner");
        assert_eq!(
            consignment.reach,
            Reach::Direct(PartyId::new("NL", "TNM").unwrap()),
            "{contract}"
        );
    }
}

/// A record nothing signed is read and judged on its evidence, not refused as
/// malformed: not every jurisdiction a partner is in asks for signed values.
#[test]
fn a_record_with_no_signed_data_is_read() {
    let token = token();
    let bare = Context {
        token: &token,
        location: location(),
        signed: Vec::new(),
        public_key: None,
        last_updated: at(31),
    };
    let relaxed = Partner::emsp(PartyId::new("NL", "TNM").unwrap());
    let document = emob_roam::ocpi::cdr::to_ocpi(&issued("cdr-77", None), &relaxed, &bare)
        .expect("not every partner asks for signed data")
        .into_value_discarding_notes();
    assert!(matches!(
        pushed(&mut opened(), &document, None),
        Verdict::Accepted(_)
    ));
}

/// **An acceptance is terminal, and a reversal is owed only where one happened.**
///
/// `[OCPI 2.3.0 §mod_cdrs]` seals a record the moment the eMSP has it, so a later
/// `refused` may not reopen it. A Credit CDR reverses a record the eMSP **has**, so the
/// replacement of one it refused needs none.
#[test]
fn an_acceptance_cannot_be_taken_back_and_a_refusal_does_not_need_reversing() {
    let mut node = node();
    let token = token();

    // ── The seal holds against a later refusal ─────────────────────────────
    let taken = issued("cdr-90", None);
    node.consign(&taken, &token).expect("it routes");
    node.accepted(&taken.key, at(32), None)
        .expect("the partner took it");
    let error = node
        .refused(&taken.key, at(33), "on reflection, no")
        .expect_err("a record the eMSP has cannot become one it refused");
    assert!(
        matches!(error, DispatchError::AlreadyAccepted { .. }),
        "{error}"
    );
    assert!(
        node.consign(&taken, &token).is_err(),
        "and the seal is still a seal"
    );
    // …while re-recording the same outcome is idempotent, because a location
    // that arrives late is a fact about one delivery rather than a second.
    node.accepted(
        &taken.key,
        at(32),
        Some("https://emsp.example/cdrs/9".to_owned()),
    )
    .expect("the same acceptance, with the URL the receiver returned");

    // ── …and a refused record is corrected without one ─────────────────────
    let refused = issued("cdr-91", None);
    node.consign(&refused, &token).expect("it routes");
    node.refused(
        &refused.key,
        at(33),
        "total_cost does not match the periods",
    )
    .expect("the partner said no");

    let replacement = issued("cdr-92", Some(refused.key.clone()));
    let consigned = node
        .consign(&replacement, &token)
        .expect("nothing was settled, so nothing is sealed and nothing is owed back");
    assert_eq!(consigned.supersedes.as_ref(), Some(&refused.key));
}

/// A credential reaches its own party's records and no other's.
#[test]
fn a_peer_cannot_push_another_partys_record() {
    let (document, ours) = crossing();
    let party = PartyId::new("NL", "TNM").unwrap();
    let stranger = emob_service::Principal::peer(
        party.clone(),
        emob_core::Role::Emsp,
        emob_service::Capabilities::root(),
    );
    let mut node = opened();
    let verdict = node
        .receive(
            &Actor::partner(&party),
            &stranger,
            &emob_roam::Crossing::lossless(document),
            Some(ours),
            |_| None,
        )
        .unwrap();
    let Verdict::Unauthorised { reasons } = verdict else {
        panic!("another party's record is not a document fault: {verdict:?}");
    };
    assert!(reasons[0].contains("does not reach"), "{reasons:?}");
    assert!(node.state().received().is_empty());
}

// ── …and over a real socket ─────────────────────────────────────────────
//
// A peer is an HTTP server. One runs here, on a real port, and answers the way
// `[OCPI 2.3.0 §mod_cdrs]` says a receiver answers.

use emob_service::Actor;
use emob_service::journal::{Journal as _, Memory};
use ocpi_kit::VersionNumber;
use roamd::{Answer, Dispatcher, Node};

/// The node's data key: the same bytes on every open, which is what a restart
/// under one `ROAMD_DATA_KEY` is.
fn data_key() -> emob_service::vault::DataKey {
    emob_service::vault::DataKey::from_bytes(&[5; 32])
}
use std::sync::{Arc, Mutex as StdMutex};

/// A receiver that records what it was given and answers as the specification
/// prescribes.
async fn receiver(
    status: u16,
    body: serde_json::Value,
    location: Option<&'static str>,
) -> (std::net::SocketAddr, Arc<StdMutex<Vec<serde_json::Value>>>) {
    let seen: Arc<StdMutex<Vec<serde_json::Value>>> = Arc::new(StdMutex::new(Vec::new()));
    let recorded = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/ocpi/cdrs",
        axum::routing::post(move |axum::Json(payload): axum::Json<serde_json::Value>| {
            let recorded = Arc::clone(&recorded);
            let body = body.clone();
            async move {
                recorded.lock().expect("not poisoned").push(payload);
                let mut response = axum::response::Response::builder()
                    .status(status)
                    .header("content-type", "application/json");
                if let Some(location) = location {
                    response = response.header("location", location);
                }
                response
                    .body(axum::body::Body::from(body.to_string()))
                    .expect("a well-formed response")
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let addr = listener.local_addr().expect("a bound address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, seen)
}

fn ok_envelope() -> serde_json::Value {
    serde_json::json!({ "status_code": 1000, "timestamp": "2026-06-01T10:31:00Z" })
}

fn dispatcher() -> Dispatcher {
    Dispatcher::new(
        &PartyId::new("DE", "ABC").expect("a valid party"),
        // Localhost and plain HTTP, which only an estate's allowlist opens.
        roamd::reach::ReachBack::allowing(["127.0.0.1"]).expect("a client"),
    )
    .expect("a valid party")
}

async fn deliver(to: &roamd::Registration, record: &roamd::dispatch::Rendered) -> Answer {
    let dispatcher = dispatcher();
    let route = dispatcher
        .route(to, &data_key())
        .await
        .expect("a CDRs Receiver");
    dispatcher.deliver(&route, record).await
}

/// What a completed handshake leaves behind, which is the only description of a
/// partner this node keeps.
fn registered_at(addr: std::net::SocketAddr) -> roamd::Registration {
    roamd::Registration {
        peer_id: "NL*TNM".to_owned(),
        incoming: data_key().digest(roamd::peering::INCOMING, b"TOKEN-C-THIS-NODE-ISSUED"),
        outgoing: data_key().seal_str(roamd::peering::OUTGOING, "a-test-credentials-token"),
        raw_token: false,
        versions_url: format!("http://{addr}/ocpi/versions"),
        version: VersionNumber::V2_3_0,
        endpoints: vec![roamd::peering::Endpoint {
            module: "cdrs".to_owned(),
            role: "RECEIVER".to_owned(),
            url: format!("http://{addr}/ocpi/cdrs"),
        }],
        roles: vec![("NL*TNM".parse().unwrap(), emob_core::Role::Emsp)],
    }
}

/// The consigned record, its rendered document, and the node holding both.
fn queued() -> (
    Node<Memory>,
    CdrKey,
    emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>,
) {
    let mut node = Node::open(node(), Memory::new(), data_key()).expect("an empty journal folds");
    let cdr = issued("cdr-77", None);
    let token = token();
    let context = Context {
        token: &token,
        location: location(),
        signed: payloads(),
        public_key: None,
        last_updated: at(31),
    };
    let key = node
        .consign(&Actor::service("csmsd"), &cdr, &token, Some(&context))
        .expect("a routable record");
    let document = node
        .state()
        .document(&key)
        .expect("the outbox holds the document the account describes")
        .clone();
    (node, key, document)
}

#[tokio::test]
async fn a_record_reaches_a_partner_over_a_real_socket_and_is_sealed_after_the_answer() {
    let (addr, seen) = receiver(
        200,
        ok_envelope(),
        Some("https://emsp.example/ocpi/cdrs/77"),
    )
    .await;
    let (mut node, key, document) = queued();

    // Before the send, nothing is sealed.
    assert!(
        !node
            .state()
            .consignment(&key)
            .expect("queued")
            .delivery
            .is_accepted()
    );

    let to = registered_at(addr);
    let record = dispatcher()
        .render(&document, &to, None)
        .expect("2.3.0 holds it");
    let answer = deliver(&to, &record).await;
    assert_eq!(
        answer,
        Answer::Accepted {
            location: Some("https://emsp.example/ocpi/cdrs/77".to_owned())
        },
        "the receiver's `Location` is the URL the paragraph makes it return so the sender can read \
         back what it sent"
    );

    node.answered(&Actor::Timer, &key, &answer, at(40), &record.sent.digest)
        .expect("recorded");
    assert!(
        node.state()
            .consignment(&key)
            .expect("held")
            .delivery
            .is_accepted()
    );

    // The bytes that arrived are the bytes this workspace rendered, not a second
    // conversion by the kit at the wire.
    let arrived = seen.lock().expect("not poisoned");
    assert_eq!(arrived.len(), 1, "one record, one POST");
    assert_eq!(
        arrived[0],
        serde_json::to_value(&document.value).expect("the document serialises"),
        "the wire must carry the document the account describes, byte for byte"
    );
}

#[tokio::test]
async fn a_receiver_that_refuses_is_a_verdict_and_is_recorded_as_one() {
    // The specification's own shape for a refusal: HTTP 200 with an OCPI status
    // code that is not 1000 is *also* a refusal, and so is a 4xx. This is the
    // second, which is what a peer sends for a malformed push.
    let (addr, _) = receiver(
        422,
        serde_json::json!({
            "status_code": 2001,
            "status_message": "the charging periods do not sum to the total",
            "timestamp": "2026-06-01T10:31:00Z"
        }),
        None,
    )
    .await;
    let (mut node, key, document) = queued();

    let to = registered_at(addr);
    let record = dispatcher()
        .render(&document, &to, None)
        .expect("2.3.0 holds it");
    let answer = deliver(&to, &record).await;
    let Answer::Refused { reason } = &answer else {
        panic!("a receiver that answered has seen the record: {answer:?}");
    };
    assert!(
        reason.contains("2001") || reason.contains("periods"),
        "the reason a person has to read must survive the wire: {reason}"
    );

    node.answered(&Actor::Timer, &key, &answer, at(40), &record.sent.digest)
        .expect("recorded");
    let held = node.state().consignment(&key).expect("held");
    assert!(!held.delivery.is_accepted());
    assert!(
        matches!(held.delivery, roamd::Delivery::Refused { .. }),
        "a refusal is a verdict, and a refused record is not waiting for a socket"
    );
}

#[tokio::test]
async fn nobody_answering_is_not_a_refusal_and_leaves_the_record_owed() {
    // A platform that registered and published no CDRs Receiver: this node still owes it
    // the record.
    let (mut node, key, document) = queued();
    let mut silent = registered_at("127.0.0.1:1".parse().expect("an address"));
    silent.endpoints.clear();

    let why = dispatcher()
        .route(&silent, &data_key())
        .await
        .expect_err("nowhere to push it");
    assert!(why.contains("no Receiver interface"), "{why}");
    let record = dispatcher()
        .render(&document, &silent, None)
        .expect("2.3.0 holds it");
    let answer = Answer::Unreached { why };

    node.answered(&Actor::Timer, &key, &answer, at(40), &record.sent.digest)
        .expect("an unreachable partner records nothing");
    assert!(
        node.state()
            .pending()
            .any(|consignment| consignment.key == key),
        "a record nobody answered for is still owed, and the next drain sends it again"
    );
    assert_eq!(
        node.journal().records().expect("the chain holds").len(),
        1,
        "only the consignment is on the record: a timeout is not a fact about the partner"
    );
}

// ── …and the half a partner registers with ──────────────────────────────
//
// `[OCPI 2.3.0 §credentials]`: *"The Credentials module is symmetric and has to be
// implemented by all OCPI implementations: all implementations need to be able to call
// this module on any other platform and handle receiving requests from another party."*
//
// These run the handshake against this node over a real socket, from the other side, and
// then push a record through it.

use ocpi_kit::ModuleId;
use ocpi_kit::client::{ClientConfig as KitConfig, OcpiClient, OcpiRequest};
use ocpi_kit::server::InMemoryTokenStore;
use ocpi_kit::transport::CredentialsToken;
use ocpi_kit::types::Url as KitUrl;
use ocpi_kit::v2_3_0::credentials::Credentials;
use roamd::inbound::{Handshake, router};

/// The peer's own side: a versions endpoint this node can read back during the
/// `POST`, which `[OCPI 2.3.0 §credentials]` makes a precondition of the
/// registration rather than a courtesy.
async fn peer_platform() -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let addr = listener.local_addr().expect("bound");
    let base = format!("http://{addr}/ocpi");
    // `[OCPI 2.3.0 §credentials]` makes the receiver read the client's versions **with
    // the token it was handed**, so the peer has to accept it.
    let tokens = Arc::new(InMemoryTokenStore::new());
    tokens.insert(
        CredentialsToken::new("TOKEN-B-FROM-THE-PEER").expect("a token"),
        ocpi_kit::testkit::registered_peer(
            "NL*TNM",
            vec![ocpi_kit::v2_3_0::credentials::PartyRole::new(
                ocpi_kit::testkit::test_cpo(),
                ocpi_kit::v2_3_0::types::Role::Cpo,
            )],
        ),
    );
    let inner = ocpi_kit::server::OcpiRouter::new(KitUrl::new_lenient(base), tokens).build();
    let app = axum::Router::new().nest("/ocpi", inner);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

/// This node, listening, with the loopback allowlist the tests' peer needs.
async fn this_node() -> (std::net::SocketAddr, Arc<StdMutex<Node<Memory>>>) {
    this_node_reaching(roamd::reach::ReachBack::allowing(["127.0.0.1"]).unwrap()).await
}

/// This node, listening, behind `reach`.
async fn this_node_reaching(
    reach: roamd::reach::ReachBack,
) -> (std::net::SocketAddr, Arc<StdMutex<Node<Memory>>>) {
    serve_node(node(), reach).await
}

async fn serve_node(
    state: Roamd,
    reach: roamd::reach::ReachBack,
) -> (std::net::SocketAddr, Arc<StdMutex<Node<Memory>>>) {
    let node = Arc::new(StdMutex::new(
        Node::open(state, Memory::new(), data_key()).expect("an empty journal folds"),
    ));
    // The bootstrap token, handed to the platform out of band — which is what
    // `[OCPI 2.3.0 §credentials]` says happens before any of this.
    node.lock()
        .expect("not poisoned")
        .offer(&Actor::Estate, "NL*TNM", "TOKEN-A-HANDED-OVER-BY-EMAIL")
        .expect("recorded");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let addr = listener.local_addr().expect("bound");
    let base = KitUrl::new_lenient(format!("http://{addr}/ocpi"));

    let parties = emob_service::estate::Parties {
        operator: "DE*ABC".parse().unwrap(),
        provider: "DE*EMP".parse().unwrap(),
    };
    let me = roamd::daemon::credentials(&parties, base.as_str()).unwrap();

    // Deterministic on purpose: a handshake replayed in a test has to produce
    // the same bytes, and a token reached through ambient randomness is the one
    // thing in it that cannot be replayed.
    let mint: roamd::inbound::MintToken = Arc::new(|peer: &str| format!("TOKEN-C-FOR-{peer}"));
    let handshake = Handshake::new(me, Arc::clone(&node), mint, reach);
    let app = router(
        base,
        "/ocpi",
        Arc::clone(&node),
        handshake,
        roamd::emsp::Tokens::new(
            Arc::clone(&node),
            &card_authority().await,
            "service".to_owned(),
            "DE*EMP".parse().unwrap(),
        ),
        roamd::cpo::Cpo::reaching(
            Arc::clone(&node),
            "DE*ABC".parse().unwrap(),
            "http://127.0.0.1:9",
            "service".to_owned(),
            roamd::reach::ReachBack::strict().unwrap(),
        )
        .expect("the CPO side"),
        roamd::inbound::Handoff {
            emitter: emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("https://emob.example", "test").unwrap(),
                "roamd",
            ),
            provider: "DE*EMP".parse().unwrap(),
            keys: Arc::new(emob_eichrecht::KeyRegistry::new()),
        },
    );
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, node)
}

#[tokio::test]
async fn a_peer_discovers_this_node_registers_with_it_and_then_pushes_a_record() {
    let peer = peer_platform().await;
    let (mine, node) = this_node().await;

    let client = OcpiClient::with_config(KitConfig::for_testing()).expect("a client");
    let token_a = CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").expect("a token");

    // 1. The peer discovers this node with the bootstrap token.
    let discovered = ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        token_a.clone(),
    )
    .discover(client.transport())
    .await
    .expect("this node publishes its versions");
    assert!(
        discovered
            .versions()
            .iter()
            .any(|v| v.version == VersionNumber::V2_3_0),
        "a node that advertises no version cannot be registered with: {:?}",
        discovered.versions()
    );

    // 2. …and registers, through the kit's own client: it selects a version, reads the
    //    version details, and POSTs to the credentials URL **that document advertises**.
    let selected = ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        token_a.clone(),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("this node publishes details for a version it speaks");

    // The check `[OCPI 2.3.0 §credentials]` says a party makes before it
    // registers: *"a CPO could want to connect only when the CDRs endpoint is
    // available at an eMSP"*.
    selected
        .require(&[
            // Credentials is symmetric, so the kit advertises it as `Sender`
            // on both sides — there is no second role for a module every
            // implementation both calls and answers.
            (ModuleId::Credentials, ocpi_kit::InterfaceRole::Sender),
            (ModuleId::Cdrs, ocpi_kit::InterfaceRole::Receiver),
        ])
        .expect("this node advertises the modules it mounts");

    let theirs = ocpi_kit::testkit::sample::credentials(
        "TOKEN-B-FROM-THE-PEER",
        &format!("http://{peer}/ocpi/versions"),
    )
    .expect("a credentials object");

    let credentials_url = KitUrl::new_lenient(format!("http://{mine}/ocpi/2.3.0/credentials"));
    for method in [http::Method::PUT, http::Method::DELETE] {
        let mut early = OcpiRequest::new(
            method.clone(),
            credentials_url.clone(),
            ModuleId::Credentials,
        );
        if method == http::Method::PUT {
            early = early.with_body(&theirs).unwrap();
        }
        assert!(matches!(
            client
                .transport()
                .send_with_headers::<serde_json::Value>(&early, &token_a, &Default::default())
                .await,
            Err(ocpi_kit::transport::OcpiError::MethodNotAllowed(_))
        ));
    }

    let registered_peer = selected
        .register(client.transport(), &theirs)
        .await
        .expect("the handshake completes");
    let read = OcpiRequest::new(
        http::Method::GET,
        credentials_url.clone(),
        ModuleId::Credentials,
    );
    let credentials = client
        .transport()
        .send::<Credentials>(&read, registered_peer.token(), &Default::default())
        .await
        .unwrap();
    assert_eq!(
        credentials.token.as_str(),
        registered_peer.token().expose_secret()
    );
    assert_eq!(
        credentials.url.as_str(),
        format!("http://{mine}/ocpi/versions")
    );
    use ocpi_kit::v2_3_0::types::Role;
    let roles: Vec<_> = credentials
        .roles
        .iter()
        .map(|r| (r.role, r.country_code.as_str(), r.party_id.as_str()))
        .collect();
    assert_eq!(roles, [(Role::Cpo, "DE", "ABC"), (Role::Emsp, "DE", "EMP")]);

    // 3. …and it is on the record, not only in memory.
    {
        let held = node.lock().expect("not poisoned");
        let registered: Vec<_> = held.state().peers().registered().collect();
        assert_eq!(registered.len(), 1);
        // Held as a digest and a box, never as the tokens themselves.
        let key = held.key();
        assert!(key.matches(
            &registered[0].incoming,
            roamd::peering::INCOMING,
            b"TOKEN-C-FOR-NL*TNM"
        ));
        assert_eq!(
            key.open_str(roamd::peering::OUTGOING, &registered[0].outgoing)
                .unwrap(),
            "TOKEN-B-FROM-THE-PEER"
        );
        let on_disk = serde_json::to_string(&held.journal().records().unwrap()).unwrap();
        for token in [
            "TOKEN-A-HANDED-OVER-BY-EMAIL",
            "TOKEN-B-FROM-THE-PEER",
            "TOKEN-C-FOR-NL*TNM",
        ] {
            assert!(
                !on_disk.contains(token),
                "SR-044: {token} is in the journal"
            );
        }
        assert!(
            held.journal()
                .records()
                .expect("the chain holds")
                .iter()
                .any(|r| r.kind == "registered"),
            "a registration is a fact about the past: a node that forgot it answers 401 to every \
             partner it has onboarded"
        );
    }

    // 4. The bootstrap token is spent. `[OCPI 2.3.0 §credentials]` makes
    //    `Token A` valid only until the exchange is finished.
    let repeat = OcpiRequest::new(
        http::Method::POST,
        KitUrl::new_lenient(format!("http://{mine}/ocpi/2.3.0/credentials")),
        ModuleId::Credentials,
    )
    .with_body(&theirs)
    .expect("encodes");
    assert!(matches!(
        client
            .transport()
            .send_with_headers::<Credentials>(&repeat, registered_peer.token(), &Default::default())
            .await,
        Err(ocpi_kit::transport::OcpiError::MethodNotAllowed(_))
    ));
    let again = client
        .transport()
        .send_with_headers::<Credentials>(&repeat, &token_a, &Default::default())
        .await;
    assert!(
        again.is_err(),
        "a spent bootstrap token must not open a second registration"
    );
}

#[tokio::test]
async fn a_registration_survives_a_restart_because_the_token_is_a_fact() {
    let peer = peer_platform().await;
    let (mine, running) = this_node().await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).expect("a client");
    let token_a = CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").expect("a token");
    let theirs = ocpi_kit::testkit::sample::credentials(
        "TOKEN-B-FROM-THE-PEER",
        &format!("http://{peer}/ocpi/versions"),
    )
    .expect("a credentials object");
    ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        token_a.clone(),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details")
    .register(client.transport(), &theirs)
    .await
    .expect("the handshake completes");

    // The journal is the node's; fold it into a fresh one, which is what a
    // restart is.
    let records = running
        .lock()
        .expect("not poisoned")
        .journal()
        .records()
        .expect("the chain holds");
    let replay = Memory::new();
    for record in &records {
        replay
            .append(&record.kind, &record.actor, &record.body)
            .expect("the same facts");
    }
    let restarted = Node::open(node(), replay, data_key()).expect("the journal folds");

    let registered: Vec<_> = restarted.state().peers().registered().collect();
    assert_eq!(
        registered.len(),
        1,
        "a node that forgot its registrations answers 401 to every partner it has onboarded"
    );
    assert!(
        restarted.key().matches(
            &registered[0].incoming,
            roamd::peering::INCOMING,
            b"TOKEN-C-FOR-NL*TNM"
        ),
        "SR-044: after a restart Token C still authenticates"
    );
    assert!(
        restarted
            .state()
            .peers()
            .for_party(&PartyId::new("NL", "TNM").expect("a valid party"))
            .is_some(),
        "and it still knows which platform speaks for which party"
    );
}

/// **Registering is what makes a partner reachable**: the client reads the endpoints the
/// handshake recorded.
#[tokio::test]
async fn a_partner_that_registers_is_reachable_from_that_moment() {
    let seen: Arc<StdMutex<Vec<serde_json::Value>>> = Arc::new(StdMutex::new(Vec::new()));

    // The peer's platform: a versions endpoint this node reads during the
    // handshake, and a CDRs receiver it advertises there.
    let recorded = Arc::clone(&seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let peer_addr = listener.local_addr().expect("bound");
    let tokens = Arc::new(InMemoryTokenStore::new());
    tokens.insert(
        CredentialsToken::new("TOKEN-B-FROM-THE-PEER").expect("a token"),
        ocpi_kit::testkit::registered_peer(
            "NL*TNM",
            vec![ocpi_kit::v2_3_0::credentials::PartyRole::new(
                ocpi_kit::testkit::test_cpo(),
                ocpi_kit::v2_3_0::types::Role::Cpo,
            )],
        ),
    );
    let inner = ocpi_kit::server::OcpiRouter::new(
        KitUrl::new_lenient(format!("http://{peer_addr}/ocpi")),
        tokens,
    )
    .cdrs_receiver(Collecting(recorded))
    .build();
    tokio::spawn(async move {
        let _ = axum::serve(listener, axum::Router::new().nest("/ocpi", inner)).await;
    });

    // This node, and the handshake.
    let (mine, node) = this_node().await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).expect("a client");
    let mut theirs = ocpi_kit::testkit::sample::credentials(
        "TOKEN-B-FROM-THE-PEER",
        &format!("http://{peer_addr}/ocpi/versions"),
    )
    .expect("a credentials object");
    theirs.roles[0].role = ocpi_kit::v2_3_0::types::Role::Emsp;
    ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").expect("a token"),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details")
    .register(client.transport(), &theirs)
    .await
    .expect("the handshake completes");

    // The endpoints the handshake read are on the record, which is the half
    // that was being thrown away.
    let to = {
        let held = node.lock().expect("not poisoned");
        let registration = held
            .state()
            .peers()
            .for_party(&PartyId::new("NL", "TNM").expect("a valid party"))
            .expect("the platform that just registered speaks for this party")
            .clone();
        assert!(
            registration.endpoint("cdrs", "RECEIVER").is_some(),
            "a node that kept the versions URL and dropped the endpoints knows where a peer's \
             directory is and not where to push a record to it: {:?}",
            registration.endpoints
        );
        registration
    };

    // …and a record reaches it, with no peer configured anywhere.
    let (_, _, document) = queued();
    let record = dispatcher()
        .render(&document, &to, None)
        .expect("2.3.0 holds it");
    let answer = deliver(&to, &record).await;
    assert!(
        matches!(answer, Answer::Accepted { .. }),
        "registering is what makes a partner reachable: {answer:?}"
    );
    assert_eq!(
        seen.lock().expect("not poisoned").len(),
        1,
        "one record, at the endpoint the peer published when it registered"
    );
}

/// A CDRs receiver that keeps what it was given.
struct Collecting(Arc<StdMutex<Vec<serde_json::Value>>>);

impl ocpi_kit::server::CdrsReceiver for Collecting {
    async fn cdr(
        &self,
        cdr_id: String,
        _context: ocpi_kit::server::RequestContext,
    ) -> ocpi_kit::server::Handled<ocpi_kit::v2_3_0::cdrs::Cdr> {
        Err(ocpi_kit::transport::OcpiError::NotFound(cdr_id))
    }

    async fn post_cdr(
        &self,
        cdr: ocpi_kit::v2_3_0::cdrs::Cdr,
        _context: ocpi_kit::server::RequestContext,
    ) -> ocpi_kit::server::Handled<KitUrl> {
        let id = cdr.id.as_str().to_owned();
        self.0
            .lock()
            .expect("not poisoned")
            .push(serde_json::to_value(&cdr).expect("serialises"));
        Ok(KitUrl::new_lenient(format!(
            "https://emsp.example/cdrs/{id}"
        )))
    }
}

/// A partner's record arrives as bytes, so this one is parsed rather than built in Rust:
/// a workspace-wide `serde_json` feature could make every numeric field of an OCPI
/// document undeserialisable.
#[test]
fn a_partners_document_parses_from_the_bytes_it_arrives_as() {
    // Fractional, because an integer would pass under such a defect.
    let wire = r#"{
        "country_code": "NL", "party_id": "TNM", "id": "cdr-parse-1",
        "start_date_time": "2026-06-01T10:00:00Z", "end_date_time": "2026-06-01T10:31:00Z",
        "cdr_token": {"country_code":"NL","party_id":"TNM","uid":"045F2C9A","type":"RFID","contract_id":"NL-TNM-C00122045-K"},
        "auth_method": "AUTH_REQUEST",
        "cdr_location": {"id":"LOC1","address":"Hauptstraße 12","city":"Berlin","country":"DEU",
            "coordinates":{"latitude":"52.520008","longitude":"13.404954"},
            "evse_uid":"EVSE1","evse_id":"DE*AB7*E840*6487","connector_id":"1",
            "connector_standard":"IEC_62196_T2_COMBO","connector_format":"CABLE","connector_power_type":"DC"},
        "currency": "EUR",
        "charging_periods": [
            {"start_date_time":"2026-06-01T10:00:00Z",
             "dimensions":[{"type":"ENERGY","volume":18.512},{"type":"TIME","volume":0.5166}]}
        ],
        "total_cost": {"before_taxes": 8.82},
        "total_energy": 18.512,
        "total_time": 0.5166,
        "last_updated": "2026-06-01T10:31:00Z"
    }"#;

    let parsed: ocpi_kit::v2_3_0::cdrs::Cdr =
        serde_json::from_str(wire).expect("a partner's record has to parse from its own bytes");
    assert_eq!(parsed.id.as_str(), "cdr-parse-1");
    // Every figure at the scale an OCPI document carries — a meter's three
    // decimals, an hour's four, a currency's two — survives the parse exactly.
    assert_eq!(parsed.total_energy.to_string(), "18.512");
    assert_eq!(parsed.total_time.to_string(), "0.5166");
    assert_eq!(
        parsed.total_cost.before_taxes.to_string(),
        "8.82",
        "money above all: a cent read through a binary float is a cent two companies argue about"
    );
}

/// `[OCPI 2.3.0 §mod_cdrs]` makes a Receiver return a `Location` so the sender can read
/// back **what it sent**: its own document.
#[tokio::test]
async fn a_pushed_record_can_be_read_back_as_the_document_that_arrived() {
    let (mine, node) = this_node().await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).expect("a client");

    // Registered, so the push is authenticated the way a real one is.
    let peer = peer_platform().await;
    let theirs = ocpi_kit::testkit::sample::credentials(
        "TOKEN-B-FROM-THE-PEER",
        &format!("http://{peer}/ocpi/versions"),
    )
    .expect("a credentials object");
    ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").expect("a token"),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details")
    .register(client.transport(), &theirs)
    .await
    .expect("the handshake completes");

    let token_c = CredentialsToken::new("TOKEN-C-FOR-NL*TNM").expect("a token");

    // A document owned by the platform that is pushing it. Anything else is
    // refused a step earlier — see the test below.
    let document: ocpi_kit::v2_3_0::cdrs::Cdr = {
        let (_, _, rendered) = queued();
        let mut cdr = rendered.value;
        cdr.country_code = ocpi_kit::types::CiString::new("NL").expect("a country");
        cdr.party_id = ocpi_kit::types::CiString::new("TNM").expect("a party");
        cdr
    };
    let cdrs = advertised(
        &client,
        mine,
        &token_c,
        ModuleId::Cdrs,
        ocpi_kit::InterfaceRole::Receiver,
    )
    .await;
    let push = OcpiRequest::new(
        http::Method::POST,
        KitUrl::new_lenient(cdrs),
        ModuleId::Cdrs,
    )
    .with_body(&document)
    .expect("encodes");
    let (pushed, headers) = client
        .transport()
        .send_with_headers::<serde_json::Value>(&push, &token_c, &Default::default())
        .await
        .expect("the push reaches this node");
    assert!(pushed.is_success(), "{pushed:?}");
    let location =
        ocpi_kit::transport::header_str(&headers, &ocpi_kit::transport::headers::LOCATION)
            .expect("the paragraph makes the Location mandatory on the response")
            .to_owned();

    // …and reading that URL back gives the sender its own document.
    let back = OcpiRequest::new(
        http::Method::GET,
        KitUrl::new_lenient(location),
        ModuleId::Cdrs,
    );
    let read: ocpi_kit::v2_3_0::cdrs::Cdr = client
        .transport()
        .send(&back, &token_c, &Default::default())
        .await
        .expect("the URL the Location named answers");
    assert_eq!(
        serde_json::to_value(&read).expect("serialises"),
        serde_json::to_value(&document).expect("serialises"),
        "a sender reading back what it sent must get what it sent, not a rebuild of it"
    );

    // …and it is a fact on the record, so a restart answers the same.
    assert!(
        node.lock()
            .expect("not poisoned")
            .journal()
            .records()
            .expect("the chain holds")
            .iter()
            .any(|r| r.kind == "received")
    );
}

/// A platform speaks for the parties its credentials listed. A record naming a different
/// one is refused with a **404**, because `[OCPI 2.3.0 §transport_and_format]` lets a
/// receiver block access this way rather than reveal whether the object exists.
///
/// `Inbox::post_cdr` builds its principal from the **credential**, never from the
/// document: built from the document, every push would authorise itself.
#[tokio::test]
async fn a_platform_cannot_push_a_record_that_names_another_party() {
    let (mine, _node) = this_node().await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).expect("a client");
    let peer = peer_platform().await;
    let theirs = ocpi_kit::testkit::sample::credentials(
        "TOKEN-B-FROM-THE-PEER",
        &format!("http://{peer}/ocpi/versions"),
    )
    .expect("a credentials object");
    ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").expect("a token"),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details")
    .register(client.transport(), &theirs)
    .await
    .expect("the handshake completes");

    // The platform registered for NL*TNM. This record says DE*ABC.
    let (_, _, rendered) = queued();
    let document = Box::new(rendered.value);
    assert_eq!(document.country_code.as_str(), "DE");

    let token_c = CredentialsToken::new("TOKEN-C-FOR-NL*TNM").expect("a token");
    let cdrs = advertised(
        &client,
        mine,
        &token_c,
        ModuleId::Cdrs,
        ocpi_kit::InterfaceRole::Receiver,
    )
    .await;
    let push = OcpiRequest::new(
        http::Method::POST,
        KitUrl::new_lenient(cdrs),
        ModuleId::Cdrs,
    )
    .with_body(document.as_ref())
    .expect("encodes");
    let refused = client
        .transport()
        .send_with_headers::<serde_json::Value>(&push, &token_c, &Default::default())
        .await
        .expect_err("a platform may not write another party's records");
    // The **authority model** answers, not the transport: the grant is judged against the
    // credential and the record's owner.
    let said = refused.to_string();
    assert!(
        said.contains("emob.cdr.write") && said.contains("DE*ABC"),
        "the refusal has to name the grant and the owner it does not reach: {said}"
    );
}

/// The URL this node **advertises** for a module, read out of its own version-details
/// document as a peer would, never a hand-written path.
async fn advertised(
    client: &OcpiClient,
    mine: std::net::SocketAddr,
    token: &CredentialsToken,
    module: ModuleId,
    role: ocpi_kit::InterfaceRole,
) -> String {
    let selected = ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        token.clone(),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details");
    selected
        .details()
        .endpoints
        .iter()
        .find(|endpoint| endpoint.identifier == module && endpoint.role == role)
        .unwrap_or_else(|| panic!("this node advertises no {module}/{role}"))
        .url
        .as_str()
        .to_owned()
}

/// SR-045: a registrant who names an internal address gets a refusal, and the address
/// gets no request.
#[tokio::test]
async fn sr_045_a_handshake_pointed_inward_is_refused_before_any_request() {
    // A listener that counts connections: the "internal service".
    let inside = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("a free port");
    let inside_addr = inside.local_addr().expect("bound");
    let reached = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&reached);
    tokio::spawn(async move {
        while inside.accept().await.is_ok() {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });

    let (mine, node) = this_node_reaching(roamd::reach::ReachBack::strict().unwrap()).await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).expect("a client");
    let token_a = CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").expect("a token");

    for url in [
        "http://169.254.169.254/latest/meta-data".to_owned(),
        format!("https://{inside_addr}/ocpi/versions"),
        format!("http://{inside_addr}/ocpi/versions"),
    ] {
        let theirs = ocpi_kit::testkit::sample::credentials("TOKEN-B-FROM-THE-PEER", &url)
            .expect("a credentials object");
        let selected = ocpi_kit::client::Registration::new(
            KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
            token_a.clone(),
        )
        .discover(client.transport())
        .await
        .expect("versions")
        .select_best(client.transport())
        .await
        .expect("details");
        let refused = selected.register(client.transport(), &theirs).await;
        assert!(refused.is_err(), "SR-045: {url} was registered");
    }
    assert_eq!(
        reached.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "SR-045: no request reached the internal address"
    );
    assert_eq!(
        node.lock()
            .expect("not poisoned")
            .state()
            .peers()
            .registered()
            .count(),
        0,
        "and nothing was registered"
    );
}

/// SR-096: the cut the chain cannot see, the **last** record removed, is refused at
/// start, because the head signed beside the journal still names it.
#[tokio::test]
async fn sr_096_a_journal_cut_by_one_record_does_not_start() {
    let dir = std::env::temp_dir().join(format!("emob-roamd-{}-sr096", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let journal = dir.join("roamd");
    let estate: roamd::daemon::Estate = emob_service::estate::from_str(
        r#"
        stations = []

        [deployment]
        origin = "http://localhost"
        tenant = "test"

        [parties]
        operator = "DE*ABC"
        provider = "DE*EMP"

        [services]
        billd = "http://billd"
        roamd = "http://roamd"
        empd = "http://empd"
        csmsd = "http://csmsd"
        webhook_secret_env = "WEBHOOK_SECRET"
        service_token_env = "SERVICE_TOKEN"

        [roaming]
        public_url = "http://roamd/ocpi"
        "#,
    )
    .expect("an estate");
    let data = emob_service::vault::DataKey::generate();
    let signing = emob_service::head::SigningKey::generate();
    let env: emob_service::estate::Env = Arc::new(move |name: &str| match name {
        roamd::daemon::DATA_KEY => Some(data.clone()),
        "ROAMD_SIGNING_KEY" => Some(signing.clone()),
        _ => None,
    });

    {
        let mut node = roamd::daemon::open(&estate, &journal, &env)
            .await
            .expect("an empty journal");
        node.offer(&Actor::Estate, "NL*TNM", "TOKEN-A-ONE")
            .expect("recorded");
        node.offer(&Actor::Estate, "BE*XYZ", "TOKEN-A-TWO")
            .expect("recorded");
        let partner = Actor::partner(&PartyId::new("NL", "TNM").expect("a party"));
        node.unregister(&partner, "NL*TNM").expect("recorded");
    }
    // The node restarts over its own history.
    drop(
        roamd::daemon::open(&estate, &journal, &env)
            .await
            .expect("the journal it signed"),
    );

    let file = journal.join("journal.jsonl");
    let text = std::fs::read_to_string(&file).expect("read");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 6, "three facts, each signed");
    std::fs::write(&file, format!("{}\n", lines[..4].join("\n"))).expect("written");

    let refused = roamd::daemon::open(&estate, &journal, &env)
        .await
        .expect_err("SR-096: a journal one record short of its signed head does not start");
    let said = format!("{refused:#}");
    assert!(
        said.contains("ends at 4") && said.contains("signed a head at 6"),
        "the refusal names both positions: {said}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn receipt_estate() -> Roamd {
    let registry = node().registry().clone();
    let mut independent = Partner::emsp("BE*ALT".parse().unwrap());
    independent.cdr_owners.push(independent.party.clone());
    Roamd::new(registry.with(independent))
}

#[tokio::test]
async fn scoped_receipts_survive_restart_and_follow_the_current_roles() {
    // roaming-record-access/SR-030 and roaming-record-access/SR-031
    let (mine, running) = serve_node(
        receipt_estate(),
        roamd::reach::ReachBack::allowing(["127.0.0.1"]).unwrap(),
    )
    .await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).unwrap();
    let token = CredentialsToken::new("TOKEN-C-THIS-NODE-ISSUED").unwrap();
    let mut registration = registered_at(mine);
    let nl: PartyId = "NL*TNM".parse().unwrap();
    let be: PartyId = "BE*ALT".parse().unwrap();
    registration.roles = vec![
        (be.clone(), emob_core::Role::Cpo),
        (nl.clone(), emob_core::Role::Cpo),
    ];
    running
        .lock()
        .unwrap()
        .register(&Actor::Estate, registration.clone())
        .unwrap();
    let mut second = registered_at(mine);
    second.peer_id = be.to_string();
    second.roles = vec![(be.clone(), emob_core::Role::Cpo)];
    second.incoming = data_key().digest(roamd::peering::INCOMING, b"SECOND-PLATFORM-TOKEN");
    let other_token = CredentialsToken::new("SECOND-PLATFORM-TOKEN").unwrap();
    running
        .lock()
        .unwrap()
        .register(&Actor::Estate, second)
        .unwrap();
    let endpoint = advertised(
        &client,
        mine,
        &token,
        ModuleId::Cdrs,
        ocpi_kit::InterfaceRole::Receiver,
    )
    .await;
    let (_, _, template) = queued();
    let mut receipts = Vec::new();
    for owner in [&nl, &be] {
        let mut document = template.value.clone();
        document.country_code = owner.country_code().into();
        document.party_id = owner.party_id().into();
        let push = OcpiRequest::new(
            http::Method::POST,
            KitUrl::new_lenient(&endpoint),
            ModuleId::Cdrs,
        )
        .with_body(&document)
        .unwrap();
        let mut locations = Vec::new();
        for _ in 0..2 {
            let (response, headers) = client
                .transport()
                .send_with_headers::<serde_json::Value>(&push, &token, &Default::default())
                .await
                .unwrap();
            assert!(response.is_success());
            locations.push(
                ocpi_kit::transport::header_str(&headers, &ocpi_kit::transport::headers::LOCATION)
                    .unwrap()
                    .to_owned(),
            );
        }
        assert_eq!(locations[0], locations[1]);
        let mut changed = document.clone();
        changed.remark = Some("additional remark".into());
        let conflict = OcpiRequest::new(
            http::Method::POST,
            KitUrl::new_lenient(&endpoint),
            ModuleId::Cdrs,
        )
        .with_body(&changed)
        .unwrap();
        let result = client
            .transport()
            .send::<serde_json::Value>(&conflict, &token, &Default::default())
            .await;
        assert!(result.is_err());
        receipts.push((locations.remove(0), document));
    }
    assert_ne!(receipts[0].0, receipts[1].0);
    let read =
        |url: String| OcpiRequest::new(http::Method::GET, KitUrl::new_lenient(url), ModuleId::Cdrs);
    {
        let mut held = running.lock().unwrap();
        let replay = Memory::new();
        for record in held.journal().records().unwrap() {
            replay
                .append(&record.kind, &record.actor, &record.body)
                .unwrap();
        }
        *held = Node::open(receipt_estate(), replay, data_key()).unwrap();
        assert_eq!(held.state().received().len(), 2);
        registration.roles.reverse();
        held.register(&Actor::Estate, registration.clone()).unwrap();
    }
    for (url, expected) in &receipts {
        let original: ocpi_kit::v2_3_0::Cdr = client
            .transport()
            .send(&read(url.clone()), &token, &Default::default())
            .await
            .unwrap();
        assert_eq!(&original, expected);
    }
    for (i, (url, document)) in receipts.iter().enumerate() {
        let result = client
            .transport()
            .send::<ocpi_kit::v2_3_0::Cdr>(&read(url.clone()), &other_token, &Default::default())
            .await;
        if i == 1 {
            assert_eq!(&result.unwrap(), document);
        } else {
            assert!(matches!(
                result,
                Err(ocpi_kit::transport::OcpiError::NotFound(_))
            ));
        }
    }
    registration.roles = vec![(nl, emob_core::Role::Emsp), (be, emob_core::Role::Cpo)];
    running
        .lock()
        .unwrap()
        .register(&Actor::Estate, registration)
        .unwrap();
    for url in [
        receipts[0].0.clone(),
        format!("{endpoint}/unknown"),
        format!("{endpoint}/{}", template.value.id.as_str()),
    ] {
        let unavailable = client
            .transport()
            .send::<serde_json::Value>(&read(url), &token, &Default::default())
            .await
            .unwrap_err();
        assert!(
            matches!(unavailable, ocpi_kit::transport::OcpiError::NotFound(_)),
            "{unavailable}"
        );
    }
    let still_authorized: ocpi_kit::v2_3_0::Cdr = client
        .transport()
        .send(&read(receipts[1].0.clone()), &token, &Default::default())
        .await
        .unwrap();
    assert_eq!(still_authorized, receipts[1].1);
}

#[test]
fn a_failed_journal_append_never_exposes_a_receipt_or_ledger_entry() {
    use emob_service::journal::{Journal, JournalError, Record};
    struct Unavailable;
    impl Journal for Unavailable {
        fn append(&self, _: &str, _: &Actor, _: &str) -> Result<Record, JournalError> {
            Err(JournalError::Io {
                path: "journal".into(),
                doing: "appended",
                source: std::io::Error::other("unavailable"),
            })
        }
        fn records(&self) -> Result<Vec<Record>, JournalError> {
            Ok(Vec::new())
        }
    }
    let mut held = Node::open(node(), Unavailable, data_key()).unwrap();
    let (_, _, document) = queued();
    let document = document.value;
    let owner = PartyId::new(document.country_code.as_str(), document.party_id.as_str()).unwrap();
    let principal = emob_service::Principal::peer(
        owner.clone(),
        emob_core::Role::Cpo,
        emob_service::Capabilities::of([emob_service::caps::CDR_WRITE]),
    );
    assert!(
        held.receive(
            &Actor::partner(&owner),
            &principal,
            &emob_roam::Crossing::lossless(document),
            None,
            |_| None,
        )
        .is_err()
    );
    assert!(held.is_halted());
    assert!(held.state().received().is_empty());
}

#[tokio::test]
async fn registration_and_rotation_require_an_estate_grant_for_every_claim() {
    let (mine, running) = this_node().await;
    let peer = peer_platform().await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).unwrap();
    let bootstrap = CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").unwrap();
    let endpoint = advertised(
        &client,
        mine,
        &bootstrap,
        ModuleId::Credentials,
        ocpi_kit::InterfaceRole::Sender,
    )
    .await;
    let requested = ocpi_kit::testkit::sample::credentials(
        "TOKEN-B-FROM-THE-PEER",
        &format!("http://{peer}/ocpi/versions"),
    )
    .unwrap();
    let mut outside_grant = requested.clone();
    let mut other = requested.roles[0].clone();
    other.party_id = "XYZ".into();
    outside_grant.roles.push(other);
    for (method, credential, body, allowed) in [
        (http::Method::POST, &bootstrap, &outside_grant, false),
        (http::Method::POST, &bootstrap, &requested, true),
        (
            http::Method::PUT,
            &CredentialsToken::new("TOKEN-C-FOR-NL*TNM").unwrap(),
            &outside_grant,
            false,
        ),
    ] {
        let request = OcpiRequest::new(
            method,
            KitUrl::new_lenient(&endpoint),
            ModuleId::Credentials,
        )
        .with_body(body)
        .unwrap();
        let result = client
            .transport()
            .send::<Credentials>(&request, credential, &Default::default())
            .await;
        assert_eq!(result.is_ok(), allowed, "{result:?}");
    }
    let held = running.lock().unwrap();
    assert_eq!(
        held.state().peers().registered().next().unwrap().roles,
        vec![("NL*TNM".parse().unwrap(), emob_core::Role::Cpo)]
    );
}

/// A stand-in for `empd`: two cards, one of them blocked.
async fn card_authority() -> String {
    use axum::routing::{get, post};
    let app = axum::Router::new()
        .route(
            "/v1/empd/tokens",
            get(|| async {
                axum::Json(serde_json::json!({ "total": 2, "tokens": [
                    { "uid": "04A1B2C3D4E5F6", "token_type": "RFID", "contract_id": "DE-EMP-C00000001-7",
                      "valid": true, "whitelist": "ALLOWED", "last_updated": "2026-01-01T00:00:00Z" },
                    { "uid": "04DEADBEEF0001", "token_type": "RFID", "contract_id": "DE-EMP-C00000002-5",
                      "valid": false, "whitelist": "ALLOWED", "last_updated": "2026-01-01T00:00:00Z" }
                ]}))
            }),
        )
        .route(
            "/v1/authorize",
            post(|axum::Json(body): axum::Json<serde_json::Value>| async move {
                let status = if body["uid"] == "04A1B2C3D4E5F6" { "Accepted" } else { "Blocked" };
                axum::Json(serde_json::json!({
                    "status": status,
                    "token": { "contract_id": "DE-EMP-C00000001-7" }
                }))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    base
}

/// SR-150, SR-153, SR-155: a registered CPO partner reads this provider's
/// cards, is answered a real-time authorisation, and reports a session — only
/// for a CPO it declared; nobody else is answered.
// 050-ocpi-partner-flow/SR-150 050-ocpi-partner-flow/SR-153 050-ocpi-partner-flow/SR-155
#[tokio::test]
async fn a_cpo_partner_reads_cards_is_authorised_and_reports_a_session() {
    let peer = peer_platform().await;
    let (mine, node) = this_node().await;
    let client = OcpiClient::with_config(KitConfig::for_testing()).expect("a client");
    let token_a = CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").expect("a token");
    let selected = ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        token_a.clone(),
    )
    .discover(client.transport())
    .await
    .expect("versions")
    .select_best(client.transport())
    .await
    .expect("details");
    selected
        .require(&[
            (ModuleId::Tokens, ocpi_kit::InterfaceRole::Sender),
            (ModuleId::Sessions, ocpi_kit::InterfaceRole::Receiver),
        ])
        .expect("this node offers the eMSP's tokens and takes sessions");
    let sessions_url = selected
        .details()
        .endpoints
        .iter()
        .find(|e| e.identifier == ModuleId::Sessions)
        .map(|e| e.url.as_str().trim_end_matches('/').to_owned())
        .expect("advertised");
    // SR-150: before registration, Token A reads no cards.
    let tokens_url = format!("http://{mine}/ocpi/2.3.0/tokens");
    let list = OcpiRequest::new(
        http::Method::GET,
        KitUrl::new_lenient(tokens_url.clone()),
        ModuleId::Tokens,
    );
    assert!(
        client
            .transport()
            .send::<serde_json::Value>(&list, &token_a, &Default::default())
            .await
            .is_err()
    );
    let theirs = ocpi_kit::testkit::sample::credentials(
        "TOKEN-B-FROM-THE-PEER",
        &format!("http://{peer}/ocpi/versions"),
    )
    .expect("a credentials object");
    let partner = selected
        .register(client.transport(), &theirs)
        .await
        .expect("the handshake completes");
    let token_c = partner.token().clone();

    let cards = client
        .transport()
        .send::<serde_json::Value>(&list, &token_c, &Default::default())
        .await
        .expect("a registered CPO reads the cards");
    let cards = cards.as_array().cloned().unwrap_or_default();
    assert_eq!(cards.len(), 2, "{cards:?}");
    assert_eq!(cards[0]["country_code"], "DE");
    assert_eq!(
        cards[1]["valid"], false,
        "a blocked card is offered invalid"
    );

    for (uid, allowed) in [("04A1B2C3D4E5F6", "ALLOWED"), ("04DEADBEEF0001", "BLOCKED")] {
        let ask = OcpiRequest::new(
            http::Method::POST,
            KitUrl::new_lenient(format!("{tokens_url}/{uid}/authorize")),
            ModuleId::Tokens,
        );
        let answer = client
            .transport()
            .send::<serde_json::Value>(&ask, &token_c, &Default::default())
            .await
            .expect("answered");
        assert_eq!(answer["allowed"], allowed, "{uid}");
    }

    let session = |owner: &str, id: &str| {
        let (cc, party) = owner.split_once('*').unwrap();
        serde_json::json!({
            "country_code": cc, "party_id": party, "id": id,
            "start_date_time": "2026-12-03T10:00:00Z", "kwh": 0,
            "cdr_token": { "country_code": "DE", "party_id": "EMP", "uid": "04A1B2C3D4E5F6",
                           "type": "RFID", "contract_id": "DE-EMP-C00000001-7" },
            "auth_method": "WHITELIST", "location_id": "LOC1", "evse_uid": "EVSE1",
            "connector_id": "1", "currency": "EUR", "status": "ACTIVE",
            "last_updated": "2026-12-03T10:00:00Z"
        })
    };
    let put = |owner: &str, id: &str| {
        OcpiRequest::new(
            http::Method::PUT,
            KitUrl::new_lenient(format!("{sessions_url}/{}/{id}", owner.replace('*', "/"))),
            ModuleId::Sessions,
        )
        .with_body(&session(owner, id))
        .unwrap()
    };
    // A PUT is answered 1000 with no data.
    let taken = client
        .transport()
        .send::<serde_json::Value>(&put("NL*TNM", "S-1"), &token_c, &Default::default())
        .await;
    assert!(
        matches!(
            taken,
            Ok(_) | Err(ocpi_kit::transport::OcpiError::MissingData { .. })
        ),
        "a session of a CPO the partner declared is taken: {taken:?}"
    );
    let refused = client
        .transport()
        .send::<serde_json::Value>(&put("BE*ALT", "S-2"), &token_c, &Default::default())
        .await;
    assert!(
        refused.is_err(),
        "SR-153: a CPO the partner did not declare: {refused:?}"
    );
    let state = node.lock().unwrap();
    let owner = "NL*TNM".parse().unwrap();
    let held = state.state().session(&owner, "S-1").expect("journalled");
    assert_eq!(held.cdr_token.uid.as_str(), "04A1B2C3D4E5F6");
}

/// A partner platform that takes a registration: it answers the POST with
/// its own credentials (Token C) and, for the refusal case, advertises its
/// endpoints on another origin than the one its versions are read from.
struct Answering {
    versions: String,
}

impl ocpi_kit::server::CredentialsHandler for Answering {
    async fn get(
        &self,
        _: ocpi_kit::server::RequestContext,
    ) -> ocpi_kit::server::Handled<Credentials> {
        Ok(
            ocpi_kit::testkit::sample::credentials("TOKEN-C-FROM-THE-PARTNER", &self.versions)
                .unwrap(),
        )
    }
    async fn post(
        &self,
        _: Credentials,
        _: ocpi_kit::server::RequestContext,
    ) -> ocpi_kit::server::Handled<Credentials> {
        Ok(
            ocpi_kit::testkit::sample::credentials("TOKEN-C-FROM-THE-PARTNER", &self.versions)
                .unwrap(),
        )
    }
    async fn put(
        &self,
        credentials: Credentials,
        context: ocpi_kit::server::RequestContext,
    ) -> ocpi_kit::server::Handled<Credentials> {
        self.post(credentials, context).await
    }
    async fn delete(&self, _: ocpi_kit::server::RequestContext) -> ocpi_kit::server::Handled<()> {
        Ok(())
    }
}

async fn answering_partner(advertised_host: &str) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let base = format!("http://{advertised_host}:{port}/ocpi");
    let tokens = Arc::new(InMemoryTokenStore::new());
    tokens.insert(
        CredentialsToken::new("TOKEN-A-FROM-THE-PARTNER").unwrap(),
        ocpi_kit::testkit::bootstrap_peer(
            "DE*EMP",
            vec![ocpi_kit::v2_3_0::credentials::PartyRole::new(
                ocpi_kit::testkit::test_msp(),
                ocpi_kit::v2_3_0::types::Role::Emsp,
            )],
        ),
    );
    let inner = ocpi_kit::server::OcpiRouter::new(KitUrl::new_lenient(base.clone()), tokens)
        .credentials(Answering {
            versions: format!("{base}/versions"),
        })
        .build();
    let app = axum::Router::new().nest("/ocpi", inner);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}/ocpi/versions")
}

/// SR-151, SR-152: emob registers with a partner from its side, keeps the
/// partner's Token C sealed and its endpoints, and refuses a partner whose
/// details point anywhere but its own origin — before Token B leaves.
// 050-ocpi-partner-flow/SR-151 050-ocpi-partner-flow/SR-152
#[tokio::test]
async fn this_node_registers_with_a_partner_and_refuses_one_pointing_elsewhere() {
    let node = Arc::new(StdMutex::new(
        Node::open(node(), Memory::new(), data_key()).expect("an empty journal folds"),
    ));
    let parties = emob_service::estate::Parties {
        operator: "DE*ABC".parse().unwrap(),
        provider: "DE*EMP".parse().unwrap(),
    };
    let me = roamd::daemon::credentials(&parties, "http://127.0.0.1:1/ocpi").unwrap();
    let mint: roamd::inbound::MintToken = Arc::new(|peer: &str| format!("TOKEN-B-FOR-{peer}"));
    let reach = roamd::reach::ReachBack::allowing(["127.0.0.1", "localhost"]).unwrap();
    let initiator = |node: &Arc<StdMutex<Node<Memory>>>| {
        Handshake::new(
            me.clone(),
            Arc::clone(node),
            Arc::clone(&mint),
            reach.clone(),
        )
    };

    let elsewhere = answering_partner("localhost").await;
    let refused = initiator(&node)
        .initiate("NL*TNM", &elsewhere, "TOKEN-A-FROM-THE-PARTNER")
        .await
        .expect_err("endpoints on another origin");
    assert!(refused.contains("outside"), "{refused}");
    assert!(
        !refused.contains("TOKEN"),
        "SR-151: no token in the reason: {refused}"
    );
    assert_eq!(node.lock().unwrap().state().peers().registered().count(), 0);

    let partner = answering_partner("127.0.0.1").await;
    initiator(&node)
        .initiate("NL*TNM", &partner, "TOKEN-A-FROM-THE-PARTNER")
        .await
        .expect("registered");
    let held = node.lock().unwrap();
    let registration = held
        .state()
        .peers()
        .registered()
        .find(|r| r.peer_id == "NL*TNM")
        .expect("journalled")
        .clone();
    assert!(
        registration.endpoint("credentials", "SENDER").is_some()
            || !registration.endpoints.is_empty()
    );
    assert!(
        !format!("{:?}", registration.outgoing).contains("TOKEN-C"),
        "Token C is sealed"
    );
    assert!(
        registration
            .roles
            .iter()
            .any(|(_, role)| *role == emob_core::Role::Cpo),
        "{:?}",
        registration.roles
    );
}

/// `roamd`'s receiver over `node`, signed under `secret` by this deployment's
/// `csmsd`.
async fn receiving<J: emob_service::journal::Journal>(
    node: Arc<StdMutex<Node<J>>>,
    secret: &str,
) -> std::net::SocketAddr {
    let cpo = roamd::cpo::Cpo::reaching(
        Arc::clone(&node),
        "DE*ABC".parse().unwrap(),
        "http://127.0.0.1:9",
        "service".to_owned(),
        roamd::reach::ReachBack::strict().unwrap(),
    )
    .expect("the CPO side");
    let app = roamd::receive::router(
        roamd::receive::Shared {
            node,
            secret: emob_service::webhook::Secret::standard(secret).unwrap(),
            locations: Arc::new([("CP-1".to_owned(), location())].into()),
            csmsd: emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt")
                .unwrap()
                .source("csmsd"),
            refused: Arc::default(),
            cpo,
        },
        emob_service::Operators::default(),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    addr
}

/// `cdr` as `csmsd` delivers it, signed under `secret`.
async fn deliver_cdr(
    to: std::net::SocketAddr,
    cdr: serde_json::Value,
    secret: &str,
) -> (http::StatusCode, String) {
    deliver_cdr_of(to, cdr, "NL*TNM", secret).await
}

/// The same, charged with a card of `issuer`.
async fn deliver_cdr_of(
    to: std::net::SocketAddr,
    cdr: serde_json::Value,
    issuer: &str,
    secret: &str,
) -> (http::StatusCode, String) {
    let key = format!(
        "{}/{}",
        cdr["key"]["party"].as_str().unwrap(),
        cdr["key"]["id"].as_str().unwrap()
    );
    let csmsd = emob_service::cloudevent::Emitter::new(
        &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
        "csmsd",
    );
    let event = csmsd
        .event(
            &key,
            &emob_events::cdr::ISSUED,
            "session/s-roam",
            &emob_events::envelope::Cause::by(&Actor::Timer),
            time::macros::datetime!(2026-11-19 12:00 UTC),
            serde_json::json!({
                "cdr": cdr,
                "token": {
                    "issuer": issuer,
                    "uid": "045F2C9A",
                    "token_type": serde_json::to_value(TokenType::Rfid).unwrap(),
                    "contract_id": "NL-TNM-C00122045-K",
                },
                "signed": raw_records(),
                "station": "CP-1",
            }),
        )
        .unwrap();
    deliver_event(to, &key, &event, secret).await
}

/// `event` as `csmsd` delivers it, signed under `secret`.
async fn deliver_event(
    to: std::net::SocketAddr,
    key: &str,
    event: &impl serde::Serialize,
    secret: &str,
) -> (http::StatusCode, String) {
    use emob_service::webhook;
    let payload = serde_json::to_vec(event).unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let signature = webhook::sign(
        &webhook::Delivery {
            id: key,
            timestamp: now,
            payload: &payload,
        },
        &webhook::Secret::standard(secret).unwrap(),
    )
    .unwrap();
    let response = reqwest::Client::new()
        .post(format!("http://{to}/v1/deliveries"))
        .header(webhook::ID_HEADER, key)
        .header(webhook::TIMESTAMP_HEADER, now.to_string())
        .header(webhook::SIGNATURE_HEADER, signature)
        .body(payload)
        .send()
        .await
        .unwrap();
    (response.status(), response.text().await.unwrap())
}

/// A consigned record delivered again is a duplicate; another record under
/// the same key — a different `ended_at` — is answered 409 and changes
/// nothing; the same source and id signed by another sender is refused before
/// it is read.
// 048-stack-conformance/SR-134
#[tokio::test]
async fn sr_134_a_conflicting_copy_of_a_consigned_record_is_409() {
    const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
    let (node, key, _) = queued();
    let node = Arc::new(StdMutex::new(node));
    let before = node.lock().unwrap().journal().records().unwrap().len();
    let held = node
        .lock()
        .unwrap()
        .state()
        .consignment(&key)
        .unwrap()
        .ended_at;
    let at = receiving(Arc::clone(&node), SECRET).await;

    let same = serde_json::to_value(issued("cdr-77", None)).unwrap();
    let (status, body) = deliver_cdr(at, same.clone(), SECRET).await;
    assert_eq!(status, http::StatusCode::OK, "{body}");
    assert!(body.contains(r#""duplicate":true"#), "{body}");

    let mut other = same;
    let ended = other["ended_at"]
        .as_str()
        .unwrap()
        .replace(":30:00", ":31:00");
    other["ended_at"] = serde_json::json!(ended);
    let (status, body) = deliver_cdr(at, other.clone(), SECRET).await;
    assert_eq!(status, http::StatusCode::CONFLICT, "{body}");
    assert!(body.contains("conflicting delivery"), "{body}");

    let (status, body) = deliver_cdr(at, other, "whsec_YW5vdGhlci1zZW5kZXJzLXNlY3JldC1rZXk=").await;
    assert_eq!(status, http::StatusCode::UNAUTHORIZED, "{body}");

    let node = node.lock().unwrap();
    assert_eq!(
        node.journal().records().unwrap().len(),
        before,
        "nothing is journalled"
    );
    assert_eq!(node.state().consignment(&key).unwrap().ended_at, held);
}

/// A partner's record of this provider's driver's charge is
/// received with the evidence its signed values give against emob's own key
/// registry, and owed to billing in the same fact until billing takes it.
// 043-roaming-retail-close/SR-030
#[test]
fn sr_030_a_partner_record_for_this_providers_driver_is_owed_to_billing_with_its_evidence() {
    let (document, ours) = crossing();
    assert!(
        ours.energy_billable,
        "the fixture's values verify against the registry"
    );
    let handoff = |provider: &str| roamd::inbound::Handoff {
        emitter: emob_service::cloudevent::Emitter::new(
            &emob_service::estate::Deployment::new("https://emob.example", "t").unwrap(),
            "roamd",
        ),
        provider: provider.parse().unwrap(),
        keys: Arc::new(key_registry()),
    };
    let mut held = Node::open(node(), Memory::new(), data_key()).expect("an empty journal folds");
    let by = Actor::partner(&PartyId::new("DE", "ABC").unwrap());
    let verdict = held
        .receive(
            &by,
            &peer(),
            &emob_roam::Crossing::lossless(document.clone()),
            Some(ours.clone()),
            |inbound| {
                // The card is NL*TNM's: another provider's driver is not billed here.
                assert!(
                    handoff("DE*EMP")
                        .owed(&by, &document, inbound, at(60))
                        .is_none()
                );
                handoff("NL*TNM").owed(&by, &document, inbound, at(60))
            },
        )
        .unwrap();
    let Verdict::Accepted(inbound) = verdict else {
        panic!("a coherent document from a known partner is accepted");
    };
    let owed: Vec<_> = held.state().owed().collect();
    assert_eq!(owed.len(), 1);
    let event: serde_json::Value = serde_json::from_str(owed[0].1).unwrap();
    assert_eq!(event["type"], "de.emob.cdr.received");
    assert_eq!(event["id"], inbound.cdr.key.to_string());
    assert_eq!(event["data"]["partner"], "DE*ABC");
    assert_eq!(event["data"]["stated_net"], "12.15");
    assert_eq!(event["data"]["stated_gross"], "14.46");
    assert_eq!(event["data"]["cdr"]["evidence"]["energy_billable"], true);
    assert_eq!(event["data"]["token"]["contract_id"], "NL-TNM-C00122045-K");
    assert_eq!(event["dataclassification"], "confidential");
    // The driver's verification material: each signed value that verified,
    // as the partner sent it.
    let sent: Vec<&str> = document
        .signed_data
        .as_ref()
        .unwrap()
        .signed_values
        .iter()
        .map(|v| v.signed_data.as_str())
        .collect();
    let handed = event["data"]["signed_values"].as_array().unwrap();
    assert_eq!(handed.len(), ours.payload_digests.len());
    assert!(
        handed
            .iter()
            .all(|v| sent.contains(&v["signed_data"].as_str().unwrap())),
        "{handed:?}"
    );

    // Owed across a restart, until billing takes it.
    let records = held.journal().records().unwrap();
    let replay = Memory::new();
    for record in &records {
        replay
            .append(&record.kind, &record.actor, &record.body)
            .unwrap();
    }
    let mut restarted = Node::open(node(), replay, data_key()).unwrap();
    assert_eq!(
        restarted.state().owed().count(),
        1,
        "the handoff survives a restart"
    );
    restarted
        .note(
            &Actor::Timer,
            roamd::node::Event::HandedOver {
                key: inbound.cdr.key.clone(),
            },
        )
        .unwrap();
    assert_eq!(restarted.state().owed().count(), 0);
}

// ── the version a partner registered in ─────────────────────────────────────

/// A CDRs receiver that keeps the exact bytes and headers it was sent.
type Received = Arc<StdMutex<Vec<(http::HeaderMap, Vec<u8>)>>>;

async fn raw_receiver() -> (std::net::SocketAddr, Received) {
    let seen: Received = Arc::default();
    let recorded = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/ocpi/cdrs",
        axum::routing::post(move |headers: http::HeaderMap, body: axum::body::Bytes| {
            recorded.lock().unwrap().push((headers, body.to_vec()));
            async { axum::Json(ok_envelope()) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, seen)
}

/// `partner` as it is after registering in `version`; a 2.1.1 platform lists
/// its endpoints without a role, which the kit reads as `SENDER`.
fn registered_in(addr: std::net::SocketAddr, version: VersionNumber) -> roamd::Registration {
    let mut to = registered_at(addr);
    if version == VersionNumber::V2_1_1 {
        to.endpoints[0].role = "SENDER".to_owned();
    }
    to.version = version;
    to
}

// 064-the-estate-among-others/SR-453
#[tokio::test]
async fn sr_453_a_record_leaves_in_its_partners_version_and_the_journal_holds_that_body() {
    use sha2::Digest as _;

    for version in roamd::peering::versions() {
        let (addr, seen) = raw_receiver().await;
        let (mut node, key, document) = queued();
        let to = registered_in(addr, version.clone());
        let record = dispatcher().render(&document, &to, None).unwrap();
        node.sending(&Actor::Timer, &key, record.sent.clone())
            .unwrap();
        let answer = deliver(&to, &record).await;
        assert!(
            matches!(answer, Answer::Accepted { .. }),
            "{version}: {answer:?}"
        );
        node.answered(&Actor::Timer, &key, &answer, at(40), &record.sent.digest)
            .unwrap();

        let arrived = seen.lock().unwrap();
        let (headers, body) = &arrived[0];
        let [sent] = node.state().sent(&key) else {
            panic!("{version}: one body left")
        };
        assert_eq!(sent.version, version);
        assert_eq!(sent.digest, hex::encode(sha2::Sha256::digest(body)));
        let cdr: serde_json::Value = serde_json::from_slice(body).unwrap();
        let lost = |pointer: &str| {
            sent.loss
                .iter()
                .any(|note| note.pointer.starts_with(pointer))
        };
        match version {
            VersionNumber::V2_1_1 => {
                // Flat: no owner, no token, the token header as it was issued.
                assert!(cdr.get("country_code").is_none() && cdr.get("cdr_token").is_none());
                assert_eq!(cdr["auth_id"], token().contract_id.to_string());
                assert!(cdr.get("stop_date_time").is_some());
                assert_eq!(headers["authorization"], "Token a-test-credentials-token");
                assert!(!headers.contains_key("ocpi-from-party-id"));
                assert!(
                    lost("/signed_data"),
                    "the signed values 2.1.1 cannot carry are named: {:?}",
                    sent.loss
                );
            }
            VersionNumber::V2_2_1 => {
                assert!(cdr["total_cost"].get("excl_vat").is_some(), "{cdr}");
                assert!(cdr.get("signed_data").is_some(), "{cdr}");
            }
            _ => assert!(cdr["total_cost"].get("before_taxes").is_some(), "{cdr}"),
        }
    }
}

// 064-the-estate-among-others/SR-453
#[test]
fn sr_453_a_registration_in_another_version_leaves_both_bodies_on_record() {
    let (mut node, key, document) = queued();
    let addr = "127.0.0.1:1".parse().unwrap();
    for version in [
        VersionNumber::V2_2_1,
        VersionNumber::V2_2_1,
        VersionNumber::V2_3_0,
    ] {
        let record = dispatcher()
            .render(&document, &registered_in(addr, version), None)
            .unwrap();
        node.sending(&Actor::Timer, &key, record.sent).unwrap();
    }
    let versions = |node: &Node<Memory>| -> Vec<VersionNumber> {
        node.state()
            .sent(&key)
            .iter()
            .map(|sent| sent.version.clone())
            .collect()
    };
    let both = [VersionNumber::V2_2_1, VersionNumber::V2_3_0];
    assert_eq!(versions(&node), both, "a repeated body is one fact");

    let replay = Memory::new();
    for record in &node.journal().records().unwrap() {
        replay
            .append(&record.kind, &record.actor, &record.body)
            .unwrap();
    }
    let restarted = Node::open(self::node(), replay, data_key()).unwrap();
    assert_eq!(versions(&restarted), both);
}

/// A partner's CDRs Receiver that runs `then` on the node when a record
/// arrives, and answers `status`.
async fn receiver_that(
    status: u16,
    then: impl Fn(&[u8]) + Clone + Send + Sync + 'static,
) -> std::net::SocketAddr {
    let app = axum::Router::new().route(
        "/ocpi/cdrs",
        axum::routing::post(move |body: axum::body::Bytes| {
            then(&body);
            async move {
                (
                    http::StatusCode::from_u16(status).unwrap(),
                    axum::Json(ok_envelope()),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

async fn drain(node: &StdMutex<Node<Memory>>) {
    let to = "NL*TNM".parse().unwrap();
    roamd::daemon::drain_to(node, &dispatcher(), &to, |_| None).await;
}

fn kinds(node: &StdMutex<Node<Memory>>) -> Vec<String> {
    let node = node.lock().unwrap();
    let records = node.journal().records().unwrap();
    records.into_iter().map(|record| record.kind).collect()
}

// 064-the-estate-among-others/SR-453
#[tokio::test]
async fn sr_453_the_journal_holds_the_body_before_the_partner_does() {
    let (node, key, _) = queued();
    let node = Arc::new(StdMutex::new(node));
    let known: Arc<StdMutex<Vec<bool>>> = Arc::default();
    let addr = receiver_that(200, {
        let (node, known, key) = (Arc::clone(&node), Arc::clone(&known), key.clone());
        move |body| {
            let digest = hex::encode(Sha256::digest(body));
            let node = node.lock().unwrap();
            let held = node.state().sent(&key).iter().any(|s| s.digest == digest);
            known.lock().unwrap().push(held);
        }
    })
    .await;
    node.lock()
        .unwrap()
        .register(&Actor::Estate, registered_at(addr))
        .unwrap();

    drain(&node).await;
    assert_eq!(*known.lock().unwrap(), [true], "recorded, then sent, once");
    assert_eq!(
        kinds(&node),
        ["consigned", "registered", "sent", "delivered"]
    );
    let held = node.lock().unwrap();
    assert!(
        held.state()
            .consignment(&key)
            .unwrap()
            .delivery
            .is_accepted()
    );
    // The answer names the body it is an answer to.
    let delivered = held.journal().records().unwrap().pop().unwrap();
    let delivered: serde_json::Value = serde_json::from_str(&delivered.body).unwrap();
    assert_eq!(
        delivered["digest"].as_str().unwrap(),
        held.state().sent(&key)[0].digest
    );
}

// 064-the-estate-among-others/SR-453
#[tokio::test]
async fn sr_453_a_record_with_nowhere_to_go_is_never_written_down_as_sent() {
    let (mut node, _, _) = queued();
    let mut silent = registered_at("127.0.0.1:1".parse().unwrap());
    silent.endpoints.clear();
    node.register(&Actor::Estate, silent).unwrap();
    let node = StdMutex::new(node);
    drain(&node).await;
    assert_eq!(kinds(&node), ["consigned", "registered"]);
}

// 064-the-estate-among-others/SR-453
#[tokio::test]
async fn sr_453_a_refused_token_is_no_verdict_on_the_record() {
    let (mut node, _, _) = queued();
    let addr = receiver_that(401, |_| {}).await;
    node.register(&Actor::Estate, registered_at(addr)).unwrap();
    let node = StdMutex::new(node);
    drain(&node).await;
    assert_eq!(node.lock().unwrap().state().pending().count(), 1);
    assert_eq!(kinds(&node), ["consigned", "registered", "sent"]);
}

// 064-the-estate-among-others/SR-453
#[tokio::test]
async fn sr_453_a_refusal_of_a_registration_since_replaced_leaves_the_record_owed() {
    let (node, key, _) = queued();
    let node = Arc::new(StdMutex::new(node));
    let at_hand: Arc<StdMutex<Option<roamd::Registration>>> = Arc::default();
    let addr = receiver_that(422, {
        let (node, at_hand) = (Arc::clone(&node), Arc::clone(&at_hand));
        move |_| {
            if let Some(anew) = at_hand.lock().unwrap().take() {
                node.lock().unwrap().register(&Actor::Estate, anew).unwrap();
            }
        }
    })
    .await;
    let first = registered_at(addr);
    let mut anew = first.clone();
    anew.incoming = data_key().digest(roamd::peering::INCOMING, b"THE-NEXT-TOKEN");
    *at_hand.lock().unwrap() = Some(anew);
    node.lock()
        .unwrap()
        .register(&Actor::Estate, first)
        .unwrap();

    drain(&node).await;
    assert_eq!(node.lock().unwrap().state().pending().count(), 1);
    // The next one is sent under a registration that stands: a verdict.
    drain(&node).await;
    let held = node.lock().unwrap();
    assert_eq!(held.state().pending().count(), 0);
    assert!(matches!(
        held.state().consignment(&key).unwrap().delivery,
        Delivery::Refused { .. }
    ));
}

/// OCPI 2.1.1 states a total without tax: it is handed on as net, and nothing
/// settles it as gross.
#[test]
fn a_record_that_states_no_tax_is_never_read_as_gross() {
    let (mut document, ours) = crossing();
    document.total_cost.taxes.clear();
    let mut node = opened();
    let Verdict::Accepted(inbound) = pushed(&mut node, &document, Some(ours)) else {
        panic!("a coherent document from a known partner is accepted");
    };
    assert_eq!(inbound.stated_net.to_string(), "12.15 EUR");
    assert_eq!(inbound.stated_gross, None);
    let handoff = roamd::inbound::Handoff {
        emitter: emob_service::cloudevent::Emitter::new(
            &emob_service::estate::Deployment::new("https://emob.example", "t").unwrap(),
            "roamd",
        ),
        provider: "NL*TNM".parse().unwrap(),
        keys: Arc::new(key_registry()),
    };
    let owed = handoff
        .owed(&Actor::Timer, &document, &inbound, at(60))
        .expect("this provider's driver");
    let event: serde_json::Value = serde_json::from_str(&owed).unwrap();
    assert_eq!(event["data"]["stated_net"], "12.15");
    assert!(event["data"].get("stated_gross").is_none());
}

// ── what an answer settles, and what it does not ────────────────────────────

/// A receiver that answers each POST with the next of `answers`, then accepts.
async fn receiver_answering(answers: Vec<(u16, u16)>) -> std::net::SocketAddr {
    let answers = Arc::new(StdMutex::new(answers.into_iter()));
    let app = axum::Router::new().route(
        "/ocpi/cdrs",
        axum::routing::post(move || {
            let next = answers.lock().unwrap().next();
            async move {
                let (http, ocpi) = next.unwrap_or((200, 1000));
                let mut said = ok_envelope();
                said["status_code"] = ocpi.into();
                (http::StatusCode::from_u16(http).unwrap(), axum::Json(said))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

/// An outage is not a judgement: the record goes again and is taken.
// 068-audit-fixes/FR-020
#[tokio::test]
async fn an_answer_that_judges_nothing_leaves_the_record_owed_until_it_is_taken() {
    for (http, ocpi) in [
        (502, 1000),
        (503, 1000),
        (429, 1000),
        (408, 1000),
        (200, 3000),
        (200, 3001),
        (200, 4002),
    ] {
        let (mut node, key, _) = queued();
        let addr = receiver_answering(vec![(http, ocpi)]).await;
        node.register(&Actor::Estate, registered_at(addr)).unwrap();
        let node = StdMutex::new(node);
        drain(&node).await;
        assert_eq!(
            node.lock().unwrap().state().pending().count(),
            1,
            "HTTP {http}, OCPI {ocpi} judged no record"
        );
        drain(&node).await;
        let held = node.lock().unwrap();
        let delivery = &held.state().consignment(&key).unwrap().delivery;
        assert!(
            delivery.is_accepted(),
            "HTTP {http}, OCPI {ocpi}: {delivery:?}"
        );
    }
    for (http, ocpi) in [(400, 2001), (422, 2001), (200, 2001)] {
        let (mut node, key, _) = queued();
        let addr = receiver_answering(vec![(http, ocpi)]).await;
        node.register(&Actor::Estate, registered_at(addr)).unwrap();
        let node = StdMutex::new(node);
        drain(&node).await;
        let held = node.lock().unwrap();
        let delivery = &held.state().consignment(&key).unwrap().delivery;
        assert!(
            matches!(delivery, Delivery::Refused { .. }),
            "HTTP {http}, OCPI {ocpi} is a verdict: {delivery:?}"
        );
    }
}

// ── the addresses a partner names ───────────────────────────────────────────

/// A listener that counts the connections it is given and answers none.
async fn counting() -> (std::net::SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let reached = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = Arc::clone(&reached);
    tokio::spawn(async move {
        while listener.accept().await.is_ok() {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    (addr, reached)
}

/// A partner platform whose versions document is `status` and `body`.
async fn versions_answering(status: u16, body: String) -> std::net::SocketAddr {
    let app = axum::Router::new().route(
        "/ocpi/versions",
        axum::routing::get(move || {
            let body = body.clone();
            async move { (http::StatusCode::from_u16(status).unwrap(), body) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr
}

/// Register at `mine` with credentials naming `versions`, and what it says.
async fn refused_registration(mine: std::net::SocketAddr, versions: &str) -> String {
    let client = OcpiClient::with_config(KitConfig::for_testing()).unwrap();
    ocpi_kit::client::Registration::new(
        KitUrl::new_lenient(format!("http://{mine}/ocpi/versions")),
        CredentialsToken::new("TOKEN-A-HANDED-OVER-BY-EMAIL").unwrap(),
    )
    .discover(client.transport())
    .await
    .unwrap()
    .select_best(client.transport())
    .await
    .unwrap()
    .register(
        client.transport(),
        &ocpi_kit::testkit::sample::credentials("TOKEN-B-FROM-THE-PEER", versions).unwrap(),
    )
    .await
    .expect_err("nothing was registered")
    .to_string()
}

/// The version-details address is the partner's word too: one on a host the
/// estate does not list gets no request, whoever started the registration.
// 068-audit-fixes/FR-022
#[tokio::test]
async fn a_version_details_address_is_guarded_like_the_one_before_it() {
    let (inside, reached) = counting().await;
    let peer = versions_answering(
        200,
        serde_json::json!({
            "status_code": 1000, "timestamp": "2026-12-31T10:00:00Z",
            "data": [{ "version": "2.3.0", "url": format!("http://localhost:{}/2.3.0", inside.port()) }]
        })
        .to_string(),
    )
    .await;
    // The allowlist opens 127.0.0.1 and nothing else.
    let (mine, node) = this_node().await;
    let versions = format!("http://{peer}/ocpi/versions");
    let said = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        refused_registration(mine, &versions),
    )
    .await
    .expect("refused before anything is fetched");
    assert!(
        !said.contains("localhost"),
        "the address is repeated: {said}"
    );

    let parties = emob_service::estate::Parties {
        operator: "DE*ABC".parse().unwrap(),
        provider: "DE*EMP".parse().unwrap(),
    };
    let initiator = Handshake::new(
        roamd::daemon::credentials(&parties, "http://127.0.0.1:1/ocpi").unwrap(),
        Arc::clone(&node),
        Arc::new(|_: &str| "TOKEN-B".to_owned()),
        roamd::reach::ReachBack::allowing(["127.0.0.1"]).unwrap(),
    );
    let failed = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        initiator.initiate("NL*TNM", &versions, "TOKEN-A-FROM-THE-PARTNER"),
    )
    .await
    .expect("refused before anything is fetched")
    .expect_err("the details are elsewhere");
    assert!(failed.starts_with("version details:"), "{failed}");
    assert_eq!(reached.load(std::sync::atomic::Ordering::SeqCst), 0);
}

/// What an address answered is for the log. A registrant that reads it back
/// has a proxy into whatever this node can reach.
// 068-audit-fixes/FR-022
#[tokio::test]
async fn what_a_fetch_answered_is_never_told_to_the_registrant() {
    const INSIDE: &str = "root:x:0:0:inside";
    let (mine, _node) = this_node().await;
    for (status, body) in [
        (500, INSIDE.to_owned()),
        (400, INSIDE.to_owned()),
        (200, INSIDE.to_owned()),
        (
            200,
            serde_json::json!({
                "status_code": 1000, "timestamp": "2026-12-31T10:00:00Z",
                "data": [{ "version": INSIDE, "url": "http://127.0.0.1:1/x" }]
            })
            .to_string(),
        ),
        (
            200,
            serde_json::json!({
                "status_code": 2000, "status_message": INSIDE,
                "timestamp": "2026-12-31T10:00:00Z"
            })
            .to_string(),
        ),
    ] {
        let peer = versions_answering(status, body.clone()).await;
        let said = refused_registration(mine, &format!("http://{peer}/ocpi/versions")).await;
        assert!(!said.contains(INSIDE), "HTTP {status} {body}: {said}");
    }
}

// ── a journal that stops taking records ─────────────────────────────────────

/// A journal that refuses every record once `broken`.
struct Breaking {
    inner: Memory,
    broken: Arc<std::sync::atomic::AtomicBool>,
}

impl emob_service::journal::Journal for Breaking {
    fn append(
        &self,
        kind: &str,
        by: &Actor,
        body: &str,
    ) -> Result<emob_service::journal::Record, emob_service::journal::JournalError> {
        if self.broken.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(emob_service::journal::JournalError::Io {
                path: "journal".into(),
                doing: "appended",
                source: std::io::Error::other("unavailable"),
            });
        }
        self.inner.append(kind, by, body)
    }
    fn records(
        &self,
    ) -> Result<Vec<emob_service::journal::Record>, emob_service::journal::JournalError> {
        self.inner.records()
    }
}

/// A `de.emob.session.changed` of a card `issuer` issued, as `csmsd` emits it.
fn session_event(issuer: &str, id: &str) -> impl serde::Serialize {
    emob_service::cloudevent::Emitter::new(
        &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
        "csmsd",
    )
    .event(
        id,
        &emob_events::session::CHANGED,
        "session/DE*ABC/77",
        &emob_events::envelope::Cause::by(&Actor::Timer),
        time::macros::datetime!(2026-11-19 12:00 UTC),
        serde_json::json!({
            "session": id, "station": "CP-1", "location": "site-1",
            "evse": "DE*ABC*E0001",
            "card": { "issuer": issuer, "uid": "045F2C9A", "token_type": "Rfid",
                      "contract_id": "NL-TNM-C00122045-K" },
            "state": "active", "started_at": "2026-11-19T11:00:00Z", "kwh": "1.5",
            "currency": "EUR", "at": "2026-11-19T12:00:00Z",
        }),
    )
    .unwrap()
}

/// `csmsd` keeps what it is answered 503 for and sends it again; a 200 or a
/// 422 would be the end of it.
// 068-audit-fixes/FR-023
#[tokio::test]
async fn a_delivery_the_journal_does_not_take_is_answered_503() {
    const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";
    let broken = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let journal = Breaking {
        inner: Memory::new(),
        broken: Arc::clone(&broken),
    };
    let mut held = Node::open(node(), journal, data_key()).unwrap();
    held.register(
        &Actor::Estate,
        registered_at("127.0.0.1:1".parse().unwrap()),
    )
    .unwrap();
    let at = receiving(Arc::new(StdMutex::new(held)), SECRET).await;
    // Nobody issues this card, and no retry changes that.
    let (status, body) = deliver_event(
        at,
        "session/1",
        &session_event("FR*NOB", "session/1"),
        SECRET,
    )
    .await;
    assert_eq!(status, http::StatusCode::OK, "{body}");
    assert!(body.contains(r#""sent":false"#), "{body}");

    broken.store(true, std::sync::atomic::Ordering::SeqCst);
    // The first is the append that fails, the second meets the halted node.
    for id in ["session/2", "session/3"] {
        let (status, body) = deliver_event(at, id, &session_event("NL*TNM", id), SECRET).await;
        assert_eq!(status, http::StatusCode::SERVICE_UNAVAILABLE, "{body}");
    }
    let cdr = serde_json::to_value(issued("cdr-78", None)).unwrap();
    let (status, body) = deliver_cdr(at, cdr, SECRET).await;
    assert_eq!(status, http::StatusCode::SERVICE_UNAVAILABLE, "{body}");
}

// ── one partner that hangs ──────────────────────────────────────────────────

/// A platform that answers every request, and the paths it was asked.
async fn recording() -> (std::net::SocketAddr, Arc<StdMutex<Vec<String>>>) {
    let seen: Arc<StdMutex<Vec<String>>> = Arc::default();
    let recorded = Arc::clone(&seen);
    let app = axum::Router::new().fallback(move |method: http::Method, uri: http::Uri| {
        recorded
            .lock()
            .unwrap()
            .push(format!("{method} {}", uri.path()));
        async {
            let mut said = ok_envelope();
            said["data"] = serde_json::json!([]);
            axum::Json(said)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    (addr, seen)
}

/// `roamd` over the demo estate with two eMSP partners more: `DE*CPB`, which
/// takes a connection and never answers, and `DE*EMX`. The billing service is
/// `healthy` as well.
// 068-audit-fixes/FR-021
#[tokio::test]
async fn a_partner_that_hangs_delays_no_other_partner_and_not_billing() {
    use emob_service::journal::Personal;
    const SECRET: &str = "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw";

    // Accepted by the system, read by nobody.
    let hanging = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (healthy, seen) = recording().await;

    let partner = |party: &str, token: &str| {
        format!(
            r#"
[[partners]]
party = "{party}"
token_a_env = "{token}"
billing = {{ name = "P", street = "Weg 1", post_code = "10115", city = "Berlin", country = "DE", vat_id = "DE123456780" }}
"#
        )
    };
    let text = include_str!("../../../deploy/estate.example.toml")
        .replace("retry_secs = 5", "retry_secs = 1")
        .replace("http://127.0.0.1:9584", &format!("http://{healthy}"))
        .replace(
            "\n[billing]\n",
            &format!(
                "{}{}\n[billing]\n",
                partner("DE*CPB", "TOKEN_A_CPB"),
                partner("DE*EMX", "TOKEN_A_EMX"),
            ),
        );
    let estate: roamd::daemon::Estate = emob_service::estate::from_str(&text).unwrap();
    let csmsd = estate.deployment.source("csmsd");
    assert_eq!(estate.services.billd, format!("http://{healthy}"));
    let signing = emob_service::head::SigningKey::generate();
    let dir = std::env::temp_dir().join(format!(
        "emob-roamd-hanging-{}-{}",
        std::process::id(),
        time::OffsetDateTime::now_utc().unix_timestamp_nanos()
    ));
    let running = roamd::daemon::run(roamd::daemon::Options {
        http: "127.0.0.1:0".parse().unwrap(),
        ops: "127.0.0.1:0".parse().unwrap(),
        journal: dir.join("roamd"),
        estate,
        env: Arc::new(move |name: &str| {
            Some(match name {
                "EMOB_WEBHOOK_SECRET" => SECRET.to_owned(),
                "ROAMD_SIGNING_KEY" => signing.clone(),
                "ROAMD_DATA_KEY" => "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=".to_owned(),
                other => format!("the-secret-of-{other}"),
            })
        }),
        shutdown: emob_service::Shutdown::new(),
        identity: emob_service::Identity::new("roamd", "test"),
    })
    .await
    .unwrap();

    let registered = |party: &str, at: std::net::SocketAddr| {
        let mut to = registered_at(at);
        to.peer_id = party.to_owned();
        to.incoming = data_key().digest(roamd::peering::INCOMING, party.as_bytes());
        to.outgoing = running
            .node
            .lock()
            .unwrap()
            .key()
            .seal_str(roamd::peering::OUTGOING, "token-b");
        to.roles = vec![(party.parse().unwrap(), emob_core::Role::Emsp)];
        for (module, role) in [("sessions", "RECEIVER"), ("tokens", "SENDER")] {
            to.endpoints.push(roamd::peering::Endpoint {
                module: module.to_owned(),
                role: role.to_owned(),
                url: format!("http://{at}/ocpi/{module}"),
            });
        }
        to
    };
    let (_, _, document) = queued();
    let theirs = issued("cdr-theirs", None);
    for (party, at) in [
        ("DE*CPB", hanging.local_addr().unwrap()),
        ("DE*EMX", healthy),
    ] {
        let to = registered(party, at);
        running
            .node
            .lock()
            .unwrap()
            .register(&Actor::Estate, to)
            .unwrap();
    }
    running
        .node
        .lock()
        .unwrap()
        .note(
            &Actor::Timer,
            roamd::Event::Received {
                document: Personal::new("theirs".to_owned(), Box::new(document.value)),
                owed: Some(Personal::new("theirs".to_owned(), "{}".to_owned())),
                cdr: Box::new(theirs),
                loss: Vec::new(),
            },
        )
        .unwrap();
    // The hanging partner is first in every queue.
    for (id, issuer) in [("cdr-1", "DE*CPB"), ("cdr-2", "DE*EMX")] {
        let cdr = serde_json::to_value(issued(id, None)).unwrap();
        let (status, body) = deliver_cdr_of(running.http, cdr, issuer, SECRET).await;
        assert_eq!(status, http::StatusCode::OK, "{csmsd}: {body}");
        let session = session_event(issuer, id);
        let (status, body) = deliver_event(running.http, id, &session, SECRET).await;
        assert_eq!(status, http::StatusCode::OK, "{body}");
        assert!(body.contains(r#""sent":true"#), "{body}");
    }

    let wanted = [
        "POST /ocpi/cdrs",
        "PUT /ocpi/sessions/DE/ABC/cdr-2",
        "GET /ocpi/tokens",
        "POST /v1/deliveries",
    ];
    let missing = || -> Vec<&str> {
        let seen = seen.lock().unwrap();
        let missing = wanted.iter().filter(|w| !seen.iter().any(|s| s == *w));
        missing.copied().collect()
    };
    // Well inside one partner's thirty-second timeout.
    for _ in 0..150 {
        if missing().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert_eq!(missing(), Vec::<&str>::new());
    running.kill().await;
}

/// A dead partner costs one attempt a pass, and the record that met it does
/// not stand in front of the others for ever.
// 068-audit-fixes/FR-021
#[tokio::test]
async fn a_partner_nobody_answers_for_is_tried_once_a_pass_and_not_always_with_the_same_record() {
    let seen: Received = Arc::default();
    let recorded = Arc::clone(&seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Reads a request and hangs up.
    tokio::spawn(async move {
        use tokio::io::AsyncReadExt as _;
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = vec![0; 256 * 1024];
            let mut read = 0;
            while let Ok(Ok(more)) = tokio::time::timeout(
                std::time::Duration::from_millis(200),
                socket.read(&mut request[read..]),
            )
            .await
            {
                if more == 0 {
                    break;
                }
                read += more;
            }
            request.truncate(read);
            recorded
                .lock()
                .unwrap()
                .push((http::HeaderMap::new(), request));
        }
    });
    let (mut node, _, _) = queued();
    let token = token();
    let context = Context {
        token: &token,
        location: location(),
        signed: payloads(),
        public_key: None,
        last_updated: at(31),
    };
    node.consign(
        &Actor::service("csmsd"),
        &issued("cdr-78", None),
        &token,
        Some(&context),
    )
    .unwrap();
    node.register(&Actor::Estate, registered_at(addr)).unwrap();
    let node = StdMutex::new(node);
    let dispatcher = dispatcher();
    let to = "NL*TNM".parse().unwrap();
    let mut tried = Vec::new();
    for _ in 0..3 {
        roamd::daemon::drain_to(&node, &dispatcher, &to, |_| None).await;
        let requests = std::mem::take(&mut *seen.lock().unwrap());
        assert_eq!(requests.len(), 1, "one attempt a pass");
        let text = String::from_utf8_lossy(&requests[0].1).into_owned();
        tried.push(if text.contains("cdr-77") { 77 } else { 78 });
    }
    assert_eq!(tried, [77, 78, 77]);
    assert_eq!(node.lock().unwrap().state().pending().count(), 2);
}
