//! **The consignment ledger's invariants hold whatever order the calls arrive in.**
//!
//! The node is driven with a generated sequence of calls (consign, accept, refuse,
//! replace) and every invariant is checked after each of them, because the rules are
//! about transitions: one call must not undo what another established
//! `[OCPI 2.3.0 §mod_cdrs]`.

use emob_cdr::{CdrBuilder, CdrKey, EvidenceRef};
use emob_core::{Currency, Direction, Energy, PartyId};
use emob_eichrecht::registry::{ComponentRef, RegisteredKey};
use emob_eichrecht::{Evidence, KeyRegistry};
use emob_roam::{Partner, PartnerRegistry, RoamingToken, TokenType};
use emob_session::{
    Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
};
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use ocmf::{Curve, PublicKey};
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{DerSignature, SigningKey};
use roamd::{DispatchError, Roamd};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::str::FromStr;
use time::macros::datetime;

const METER_SERIAL: &str = "BQ27400330016";

/// SplitMix64 — the workspace takes no `rand`, and a replayable property test
/// wants a seeded sequence anyway.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, high: u64) -> u64 {
        self.next() % high
    }
}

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

fn registry() -> KeyRegistry {
    let mut registry = KeyRegistry::new();
    registry
        .insert(
            ComponentRef::Meter {
                serial: METER_SERIAL.into(),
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

fn wholesale() -> Tariff {
    Tariff::simple(
        "cpo-ad-hoc".parse().expect("a valid tariff id"),
        Currency::EUR,
        TariffKind::AdHoc,
        emob_core::TimeZone::new("Europe/Berlin").expect("a bundled zone"),
        vec![PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
    )
}

fn evidence() -> Evidence {
    let texts = [
        signed_record(1, "B", "100.000", 0),
        signed_record(2, "E", "129.500", 30),
    ];
    let records: Vec<_> = texts
        .iter()
        .map(|text| ocmf::Record::parse(text).expect("a well-formed record"))
        .collect();
    Evidence::assemble(&records, &registry(), at(0))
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

fn token() -> RoamingToken {
    RoamingToken::new(
        PartyId::new("NL", "TNM").expect("a valid party"),
        "045F2C9A",
        TokenType::Rfid,
        "NL-TNM-C00122045-K".parse().expect("a valid contract id"),
    )
    .expect("a routable token")
}

fn node() -> Roamd {
    Roamd::new(
        PartnerRegistry::new(PartyId::new("DE", "ABC").expect("a valid party")).with(
            Partner::emsp(PartyId::new("NL", "TNM").expect("a valid party"))
                .on_signed_data()
                .settling_within(time::Duration::days(30)),
        ),
    )
}

/// Every rule the ledger states, asked of the whole ledger after every call.
fn invariants_hold(node: &Roamd, keys: &[CdrKey], now: time::OffsetDateTime) -> Result<(), String> {
    let accepted: Vec<&CdrKey> = keys
        .iter()
        .filter(|key| {
            node.consignment(key)
                .is_some_and(|held| held.delivery.is_accepted())
        })
        .collect();

    // 1. `[OCPI 2.3.0 §mod_cdrs]`: a record the eMSP has is sealed.
    for key in &accepted {
        if node.pending().any(|consignment| &&consignment.key == key) {
            return Err(format!("{key} is accepted and also waiting for a socket"));
        }
        if node.unsettled(now).iter().any(|late| &&late.key == key) {
            return Err(format!("{key} is accepted and also reported unsettled"));
        }
    }

    // 2. …and a pending record is not an accepted one, from the other side, so
    //    the two collections cannot both be right about a record and disagree.
    for consignment in node.pending() {
        if consignment.delivery.is_accepted() {
            return Err(format!(
                "{} is pending and accepted at once",
                consignment.key
            ));
        }
    }

    // 3. Every record `unsettled` names is one somebody addressed, and past the window
    //    that partner agreed to.
    for late in node.unsettled(now) {
        let Some(held) = node.consignment(&late.key) else {
            return Err(format!("{} is unsettled and was never consigned", late.key));
        };
        if held.delivery.is_accepted() {
            return Err(format!("{} is unsettled and accepted", late.key));
        }
        if now - held.ended_at <= late.agreed {
            return Err(format!(
                "{} is inside its window and reported late",
                late.key
            ));
        }
    }

    // 4. The operator view's index is exactly the records nobody has accepted, and its
    //    positions only grow, so a page cut at one is stable.
    let indexed: Vec<(u64, &CdrKey)> = node
        .unaccepted_before(u64::MAX)
        .map(|(position, consignment)| (position, &consignment.key))
        .collect();
    let open = node
        .consignments()
        .filter(|consignment| !consignment.delivery.is_accepted())
        .count();
    if indexed.len() != open || node.unaccepted_count() != open {
        return Err(format!(
            "the view indexes {} records and {open} are not accepted",
            indexed.len()
        ));
    }
    if let Some((_, key)) = indexed.iter().find(|(_, key)| {
        node.consignment(key)
            .is_none_or(|held| held.delivery.is_accepted())
    }) {
        return Err(format!("{key} is accepted and still in the view's index"));
    }
    Ok(())
}

#[test]
fn the_seal_holds_under_any_sequence_of_calls() {
    let token = token();
    // Four records and the replacement each of them may have, which is the
    // smallest set in which a correction has an order at all.
    let originals: Vec<emob_cdr::Cdr> = (0..4).map(|n| issued(&format!("cdr-{n}"), None)).collect();
    let keys: Vec<CdrKey> = originals.iter().map(|cdr| cdr.key.clone()).collect();
    let replacements: Vec<emob_cdr::Cdr> = (0..4)
        .map(|n| issued(&format!("cdr-{n}-R"), Some(keys[n].clone())))
        .collect();
    let all: Vec<CdrKey> = keys
        .iter()
        .chain(replacements.iter().map(|cdr| &cdr.key))
        .cloned()
        .collect();

    let mut rng = Rng(0x005E_A1ED);
    for run in 0..400_u64 {
        let mut node = node();
        // Whether each original has been taken by the partner, tracked here so
        // the property can state the seal without asking the ledger the very
        // question it is checking.
        let mut taken = [false; 4];

        for step in 0..24 {
            let n = usize::try_from(rng.below(4)).unwrap_or(0);
            let now = at(60 * 24 * 40); // past every partner's window
            match rng.below(4) {
                0 => {
                    let outcome = node.consign(&originals[n], &token);
                    if taken[n] {
                        assert!(
                            matches!(outcome, Err(DispatchError::AlreadyAccepted { .. })),
                            "run {run} step {step}: a sealed record was consigned again: \
                             {outcome:?}"
                        );
                    }
                }
                1 => {
                    if node.accepted(&keys[n], at(40), None).is_ok() {
                        taken[n] = true;
                    }
                }
                2 => {
                    let outcome = node.refused(&keys[n], at(41), "the total does not match");
                    assert!(
                        !taken[n] || matches!(outcome, Err(DispatchError::AlreadyAccepted { .. })),
                        "run {run} step {step}: an acceptance was taken back: {outcome:?}"
                    );
                }
                _ => {
                    // A replacement may go exactly when the original was never
                    // taken. Read before the call, because the call borrows
                    // the node.
                    let already = node.consignment(&replacements[n].key).is_some();
                    let outcome = node
                        .consign(&replacements[n], &token)
                        .map(|held| held.key.to_string());
                    if taken[n] {
                        assert!(
                            matches!(outcome, Err(DispatchError::NotReversed { .. })),
                            "run {run} step {step}: a replacement went beside a taken record: \
                             {outcome:?}"
                        );
                    } else if !already {
                        assert!(
                            outcome.is_ok(),
                            "run {run} step {step}: nothing was owed back and the replacement \
                             was refused anyway: {outcome:?}"
                        );
                    }
                }
            }

            if let Err(broken) = invariants_hold(&node, &all, now) {
                panic!("run {run} step {step}: {broken}");
            }
        }
    }
}

// ── …and it holds across a restart ──────────────────────────────────────
//
// `consign` enforces the seal of `[OCPI 2.3.0 §mod_cdrs]` by reading a delivery this node
// recorded, so a stopped and restarted node has to know it.

use emob_service::Actor;
use emob_service::journal::{Journal, Store};
use roamd::{Node, NodeError};

fn data_key() -> emob_service::vault::DataKey {
    emob_service::vault::DataKey::from_bytes(&[5; 32])
}

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir()
            .join(format!("emob-roamd-{}-{name}", std::process::id()))
            .join("roamd");
        let _ = std::fs::remove_dir_all(path.parent().expect("a parent"));
        Self(path)
    }

    fn node(&self) -> Node<Store> {
        Node::open(
            node(),
            Store::open(&self.0).expect("the journal opens"),
            data_key(),
        )
        .expect("the journal folds")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().expect("a parent"));
    }
}

#[test]
fn a_record_the_partner_has_taken_is_still_sealed_after_a_restart() {
    let scratch = Scratch::new("seal");
    let cdr = issued("one", None);
    let token = token();

    let key = {
        let mut node = scratch.node();
        let key = node
            .consign(&Actor::service("csmsd"), &cdr, &token, None)
            .expect("it is routed");
        node.accepted(
            &Actor::Timer,
            &key,
            at(30),
            Some("https://emsp/cdrs/one".to_owned()),
        )
        .expect("the partner took it");
        key
    };

    // The node is gone. What it sent is in one file.
    let mut node = scratch.node();

    let refused = node
        .consign(&Actor::service("csmsd"), &cdr, &token, None)
        .expect_err("a CDR cannot be changed or replaced once sent");
    assert!(
        matches!(
            refused,
            NodeError::Dispatch(ref e) if matches!(**e, DispatchError::AlreadyAccepted { .. })
        ),
        "{refused:?}"
    );

    // …and the node still knows where the partner put it, which is the URL
    // `[OCPI 2.3.0 §mod_cdrs]` makes the receiver return so the sender can read
    // back what it sent.
    let held = node.state().consignment(&key).expect("the ledger holds it");
    assert!(held.delivery.is_accepted());
}

#[test]
fn a_replacement_still_cannot_go_beside_a_taken_record_after_a_restart() {
    let scratch = Scratch::new("correction");
    let original = issued("two", None);
    let token = token();

    let key = {
        let mut node = scratch.node();
        let key = node
            .consign(&Actor::service("csmsd"), &original, &token, None)
            .expect("routed");
        node.accepted(&Actor::Timer, &key, at(30), None)
            .expect("taken");
        key
    };

    let mut node = scratch.node();
    let replacement = issued("two-r", Some(key.clone()));
    let refused = node
        .consign(&Actor::service("csmsd"), &replacement, &token, None)
        .expect_err("the original stands");
    assert!(
        matches!(
            refused,
            NodeError::Dispatch(ref e) if matches!(**e, DispatchError::NotReversed { .. })
        ),
        "a restart must not forget that the original is out and unreversed: {refused:?}"
    );
}

#[test]
fn a_refused_record_may_still_be_sent_again_after_a_restart() {
    let scratch = Scratch::new("refused");
    let cdr = issued("three", None);
    let token = token();

    {
        let mut node = scratch.node();
        let key = node
            .consign(&Actor::service("csmsd"), &cdr, &token, None)
            .expect("routed");
        node.refused(&Actor::Timer, &key, at(30), "the periods do not sum")
            .expect("the partner said why");
    }

    // A refusal is not a seal: the record was never billed, and correcting and
    // re-sending it is the whole remedy. A restart must not turn a refusal into
    // one.
    let mut node = scratch.node();
    node.consign(&Actor::service("csmsd"), &cdr, &token, None)
        .expect("a refused record is still this node's to send");
}

#[test]
fn a_journal_edited_in_the_middle_will_not_start_the_node() {
    let scratch = Scratch::new("tamper");
    {
        let mut node = scratch.node();
        for id in ["four", "five", "six"] {
            let cdr = issued(id, None);
            let key = node
                .consign(&Actor::service("csmsd"), &cdr, &token(), None)
                .expect("routed");
            node.accepted(&Actor::Timer, &key, at(30), None)
                .expect("taken");
        }
    }

    // Somebody removes an acceptance from the middle — the edit that would let
    // a settled record be sent a second time.
    let text = std::fs::read_to_string(scratch.0.join("journal.jsonl")).expect("read");
    let mut lines: Vec<&str> = text.lines().collect();
    lines.remove(1);
    std::fs::write(
        scratch.0.join("journal.jsonl"),
        format!("{}\n", lines.join("\n")),
    )
    .expect("written");

    let refused = Store::open(&scratch.0)
        .expect_err("a journal with a record removed is not this node's ledger");
    assert!(refused.to_string().contains("is broken"), "{refused}");
}

/// What a chain cannot prove about itself: a journal with its **last** record cut off is
/// byte-for-byte the file a process killed mid-append leaves, so `records` accepts it.
/// The remedy is a witness outside the process: a head that went backwards between two
/// observations is a truncated tail.
#[test]
fn a_truncated_tail_is_not_detectable_from_the_file_and_the_head_is_the_witness() {
    let scratch = Scratch::new("truncated");
    let cdr = issued("seven", None);

    let witnessed = {
        let mut node = scratch.node();
        let key = node
            .consign(&Actor::service("csmsd"), &cdr, &token(), None)
            .expect("routed");
        node.accepted(&Actor::Timer, &key, at(30), None)
            .expect("taken");
        // What an operator would have written down somewhere else.
        node.journal().head().expect("a head")
    };

    let text = std::fs::read_to_string(scratch.0.join("journal.jsonl")).expect("read");
    let lines: Vec<&str> = text.lines().collect();
    std::fs::write(scratch.0.join("journal.jsonl"), format!("{}\n", lines[0])).expect("written");

    // The node starts, because nothing in the file is wrong.
    let node = Node::open(node(), Store::open(&scratch.0).expect("opens"), data_key())
        .expect("a truncated journal is indistinguishable from a shorter one");
    assert!(
        !node
            .state()
            .consignment(&cdr.key)
            .expect("the consignment survived")
            .delivery
            .is_accepted(),
        "the acceptance is gone, which is the damage the file cannot report"
    );

    // …and the witness is what reports it.
    let now = node.journal().head().expect("a head");
    assert_ne!(
        now, witnessed,
        "a head that has moved backwards is the only evidence a tail was cut"
    );
}
