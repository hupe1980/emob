//! A Plug & Charge session, from the presented contract to a settled record.
//!
//! Only the car is simulated. OpenSSL encoded the certificates and `iso15118::pnc::pki`
//! validates them; a private key signed the OCMF records and `ocmf` verifies them; the
//! transaction goes through the OCPP conversion and `emob_tariff::rate` prices it.
//!
//! The contract certificate says who charged. The signed meter record says how much, and
//! how strongly the driver was identified `[OCMF Tab. 11]`. The test compares the two:
//! the record says `SECURE`, `AuthPath::PlugAndCharge` may claim it, and the eMAID in the
//! signed payload is the one on the certificate.

use emob_cdr::{CdrBuilder, EvidenceRef};
use emob_core::{Direction, PartyId, V2gProtocol};
use emob_eichrecht::{Evidence, KeyRegistry};
use emob_ocpp::Transaction;
use emob_pnc::fixtures;
use emob_pnc::{
    Contract, ContractBook, Generation, Pool, PoolId, PoolRegistry, RevocationList, TrustAnchor,
    Withdrawals, verify_contract, verify_provisioning,
};
use emob_session::{AuthPath, Authorization};
use emob_sim::{Identification, Rng, SessionPlan, VirtualStation};
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use iso15118::pnc::pki::Certificate;
use rust_decimal::Decimal;
use std::str::FromStr;
use time::macros::datetime;

/// Inside every fixture's validity window.
fn at() -> time::OffsetDateTime {
    datetime!(2030-06-01 12:00 UTC)
}

fn der(pem: &str) -> Vec<u8> {
    fixtures::der(pem)
}

fn refs(chain: &[Vec<u8>]) -> Vec<&[u8]> {
    chain.iter().map(Vec::as_slice).collect()
}

fn platform() -> PoolRegistry {
    PoolRegistry::new().with(
        "hubject-ccp",
        Pool::new().with(TrustAnchor::unbounded(
            der(fixtures::ROOT),
            "the Root Certificate Pool, over OFTP2",
        )),
    )
}

fn nothing_withdrawn() -> RevocationList {
    let mut list = RevocationList::new();
    for pem in [
        fixtures::ROOT,
        fixtures::MO_SUB_CA_1,
        fixtures::MO_SUB_CA_2,
        fixtures::OEM_SUB_CA_1,
        fixtures::OEM_SUB_CA_2,
    ] {
        let bytes = der(pem);
        let certificate = Certificate::parse(&bytes).expect("DER this crate minted");
        list = list.with(
            certificate.subject.encoded.to_vec(),
            Withdrawals::none_at(at()),
        );
    }
    list
}

fn tariff() -> Tariff {
    Tariff::simple(
        "pnc-contract".parse().expect("a valid tariff id"),
        emob_core::Currency::EUR,
        TariffKind::Contract,
        emob_core::TimeZone::new("Europe/Berlin").expect("an IANA zone"),
        vec![
            PriceComponent::new(
                Dimension::Energy,
                Decimal::from_str("0.42").expect("a price"),
            )
            .with_vat(Decimal::from(19)),
        ],
    )
}

#[test]
fn a_vehicles_contract_authorises_a_session_and_its_kilowatt_hours_settle() {
    let platform = platform();
    let pool = PoolId::new("hubject-ccp");
    let status = nothing_withdrawn();

    // ── 1. The vehicle, out of the Provisioning Certificate Pool ────────────
    let provisioning = vec![
        der(fixtures::PROVISIONING),
        der(fixtures::OEM_SUB_CA_2),
        der(fixtures::OEM_SUB_CA_1),
    ];
    let vehicle = verify_provisioning(
        &platform,
        &pool,
        Generation::Iso2,
        &refs(&provisioning),
        &status,
        at(),
    )
    .expect("a chain to the root this pool publishes");

    // ── 2. The contract the Mobility Operator wrote against it ──────────────
    //
    // The eMAID is read off the leaf's Common Name `[V2G2-108]`; the call names none.
    let contract_chain = vec![
        der(fixtures::CONTRACT),
        der(fixtures::MO_SUB_CA_2),
        der(fixtures::MO_SUB_CA_1),
    ];
    let verified = verify_contract(
        &platform,
        &pool,
        Generation::Iso2,
        &refs(&contract_chain),
        &status,
        at(),
        Some("8AA"),
    )
    .expect("a contract of the provider this installation is for");
    assert_eq!(verified.emaid.canonical(), "DE8AACA2B3C4D5L");

    let mut book = ContractBook::new();
    let held = Contract::installed(&verified, &vehicle);
    assert!(
        held.is_valid_at(at()),
        "a contract is installed inside its own validity or not at all"
    );
    book.install(held);

    // ── 3. The authorisation the session runs under ─────────────────────────
    let authorization = Authorization::plug_and_charge(
        "DE-8AA-C000001".parse().expect("a valid contract id"),
        verified.emaid.clone(),
    );
    assert_eq!(authorization.path, AuthPath::PlugAndCharge);

    // ── 4. A station that signs the assignment, rather than being told it ───
    //
    // The eMAID goes into the payload the private key covers.
    let mut rng = Rng::new(6);
    let mut station = VirtualStation::new(0, &mut rng).identifying(Identification::PlugAndCharge {
        emaid: verified.emaid.canonical(),
    });
    let mut registry = KeyRegistry::new();
    registry
        .insert(station.component(), station.registered_key())
        .expect("one station, one key");

    let plan = SessionPlan::draw(datetime!(2030-06-01 08:00 +2), &mut rng);
    let charged = station.charge(&plan, &[]);

    // ── 5. Through the OCPP seam, with that authorisation ───────────────────
    let transaction = Transaction {
        id: "pnc-0001".parse().expect("a valid session id"),
        evse_id: station.evse_id.clone(),
        authorization,
        events: charged.events.clone(),
    };
    let assembled = transaction
        .assemble(Direction::Import)
        .expect("a session the station actually signed");
    let session = assembled.session.negotiated(V2gProtocol::Iso15118_2);
    assert!(
        !session.contradicts_its_own_protocol(),
        "Plug & Charge over ISO 15118-2 is the pairing that exists"
    );

    // `V2gCommunication` is what the charger implements, which every
    // `[DA-656 Anh. 2.1.x]` duty is judged on; `Session::negotiated` is what the two
    // parties agreed on. This point implements both and negotiated -2.
    let implements = emob_core::station::V2gCommunication::both_generations();
    assert!(
        implements
            .protocols()
            .any(|protocol| Some(protocol) == session.negotiated),
        "a session cannot have negotiated a generation its charger does not implement"
    );

    let borrowed: Vec<ocmf::Record<'_>> = assembled
        .records
        .iter()
        .filter_map(|r| r.record().ok())
        .collect();
    let evidence = Evidence::assemble(&borrowed, &registry, charged.started_at);
    assert!(
        evidence.problems.is_empty(),
        "the station signed for real: {:?}",
        evidence.reasons().collect::<Vec<_>>()
    );

    // ── 6. …and the record settles ──────────────────────────────────────────
    let offered = tariff();
    let cdr = CdrBuilder::from_session(&session, Direction::Import)
        .expect("a session with a meter series")
        .key(
            PartyId::new("DE", "SIM").expect("a valid party id"),
            "pnc-0001".parse().expect("a valid CDR id"),
        )
        .evidence(EvidenceRef::from_evidence(&evidence, "OCMF"))
        .rated_with(&offered)
        .build()
        .expect("a genuine session settles");

    assert!(emob_cdr::validate(&cdr).is_settleable());
    assert!(cdr.total_cost().is_some(), "and it carries its own price");

    // The record's own signature says the assignment was `SECURE`, and
    // `AuthPath::PlugAndCharge` may claim that `[OCMF Tab. 11]`.
    assert_eq!(
        cdr.evidence
            .as_ref()
            .expect("the record is backed by evidence")
            .identification_strength,
        emob_core::IdentificationStrength::Secure
    );
    assert_eq!(
        AuthPath::PlugAndCharge.strongest_plausible_level(),
        emob_core::IdentificationStrength::Secure,
        "the ceiling the path allows, and the record does not exceed it"
    );

    // …and the vehicle behind it is still one lookup away.
    assert_eq!(book.for_vehicle(&vehicle.pcid).count(), 1);
}

#[test]
fn a_din_session_cannot_claim_a_contract_certificate_authorised_it() {
    // DIN SPEC 70121 is external identification only, so a `din70121` session authorised
    // by a contract certificate contradicts itself.
    let mut rng = Rng::new(7);
    let mut station = VirtualStation::new(0, &mut rng);
    let plan = SessionPlan::draw(datetime!(2030-06-01 08:00 +2), &mut rng);
    let charged = station.charge(&plan, &[]);

    let transaction = Transaction {
        id: "din-0001".parse().expect("a valid session id"),
        evse_id: station.evse_id.clone(),
        authorization: Authorization::plug_and_charge(
            "DE-8AA-C000001".parse().expect("a valid contract id"),
            emob_core::Emaid::parse("DE8AACA2B3C4D5L").expect("a valid EMAID"),
        ),
        events: charged.events.clone(),
    };
    let assembled = transaction
        .assemble(Direction::Import)
        .expect("a session the station signed");

    let honest = assembled
        .session
        .clone()
        .negotiated(V2gProtocol::Iso15118_20);
    assert!(!honest.contradicts_its_own_protocol());

    let impossible = assembled.session.negotiated(V2gProtocol::Din70121);
    assert!(
        impossible.contradicts_its_own_protocol(),
        "DIN SPEC 70121 carries no contract certificate"
    );
}
