//! The provider's decisions, each one a fact that spans two systems: a mapping held
//! behind a key, and a contract's window against a clock.

use emob_core::{ContractId, Currency, PartyId};
use emob_roam::TokenType;
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use empd::{Allowed, Contract, Empd, ProviderError, Whitelist};
use rust_decimal::Decimal;
use std::str::FromStr;
use time::macros::{date, datetime};

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn me() -> PartyId {
    PartyId::new("DE", "MSP").unwrap()
}

/// The ISO 15118-1 reference vector, check digit and all.
fn contract() -> ContractId {
    "NL-TNM-000122045-U".parse().unwrap()
}

fn provider() -> Empd {
    Empd::new(me(), emob_service::vault::DataKey::from_bytes(&[1; 32]))
        .with(Contract::new(contract(), date!(2026 - 01 - 01)))
}

fn tariff() -> Tariff {
    Tariff::simple(
        "ad-hoc-2026".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Flat, dec("0.35")),
        ],
    )
}

#[test]
fn the_uid_is_held_here_and_reaches_only_the_record_that_is_leaving() {
    // OCPI requires a uid on every outgoing CDR, `emob_session::Authorization` refuses to
    // store one, and this service holds the mapping.
    let mut provider = provider();
    let token = provider
        .issue_token(
            &contract(),
            "04A1B2C3D4E5F6",
            TokenType::Rfid,
            Whitelist::Allowed,
        )
        .unwrap();

    // What a session may carry is a keyed digest, and it is not the uid.
    assert_eq!(token.as_str().len(), 64);
    assert!(!token.as_str().contains("04A1B2C3D4E5F6"));

    // …and the uid appears exactly at the edge that has to send it.
    let presented = provider.present(&token).unwrap();
    assert_eq!(presented.uid, "04A1B2C3D4E5F6");
    assert_eq!(presented.issuer, me());
    assert_eq!(presented.contract_id, contract());

    // The digest is keyed, so a second provider holding the same card cannot
    // recompute this one's references — which is the whole privacy property.
    let mut other = Empd::new(
        PartyId::new("NL", "TNM").unwrap(),
        emob_service::vault::DataKey::from_bytes(&[2; 32]),
    )
    .with(Contract::new(contract(), date!(2026 - 01 - 01)));
    let elsewhere = other
        .issue_token(
            &contract(),
            "04A1B2C3D4E5F6",
            TokenType::Rfid,
            Whitelist::Allowed,
        )
        .unwrap();
    assert_ne!(token.as_str(), elsewhere.as_str());
}

#[test]
fn a_mistyped_contract_identifier_is_refused_at_the_counter() {
    // Refused at issue, before any session is billed to a mistyped contract.
    let mut provider = Empd::new(me(), emob_service::vault::DataKey::from_bytes(&[1; 32])).with(
        Contract::new("NL-TNM-000122045-X".parse().unwrap(), date!(2026 - 01 - 01)),
    );
    let refused = provider.issue_token(
        &"NL-TNM-000122045-X".parse().unwrap(),
        "04A1B2C3D4E5F6",
        TokenType::Rfid,
        Whitelist::Allowed,
    );
    assert!(
        matches!(refused, Err(ProviderError::Contract(_))),
        "{refused:?}"
    );
}

#[test]
fn a_contracts_window_is_a_clock_question_and_the_answer_is_expired() {
    let mut provider = Empd::new(me(), emob_service::vault::DataKey::from_bytes(&[1; 32]))
        .with(Contract::new(contract(), date!(2026 - 01 - 01)).until(date!(2026 - 06 - 30)));
    let token = provider
        .issue_token(&contract(), "04A1", TokenType::AppUser, Whitelist::Allowed)
        .unwrap();

    assert_eq!(
        provider.authorize(&token, date!(2026 - 06 - 30)).unwrap(),
        Allowed::Allowed,
        "a contract that runs *until* the last of the month covers that day"
    );
    assert_eq!(
        provider.authorize(&token, date!(2026 - 07 - 01)).unwrap(),
        Allowed::Expired
    );
    assert_eq!(
        provider.authorize(&token, date!(2025 - 12 - 31)).unwrap(),
        Allowed::Expired
    );

    // A blocked token stops the driver whatever else is true, which is why it
    // is asked first.
    provider.block(&token).unwrap();
    assert_eq!(
        provider.authorize(&token, date!(2026 - 06 - 01)).unwrap(),
        Allowed::Blocked
    );
}

#[test]
fn the_whitelist_is_a_two_sided_rule_and_both_sides_are_refusals() {
    let mut provider = provider();
    let never = provider
        .issue_token(&contract(), "04A1", TokenType::Rfid, Whitelist::Never)
        .unwrap();
    let always = provider
        .issue_token(&contract(), "04B2", TokenType::Rfid, Whitelist::Always)
        .unwrap();

    // NEVER means always ask. A session started from a list was not authorised
    // by this provider, and its CDR arrives with nobody to bill.
    let started = provider.started_from_list(&never, date!(2026 - 06 - 01));
    assert!(
        matches!(started, Err(ProviderError::StartedFromListWhenNever { .. })),
        "{started:?}"
    );
    assert_eq!(
        provider.authorize(&never, date!(2026 - 06 - 01)).unwrap(),
        Allowed::Allowed
    );

    // ALWAYS means never ask. An operator that asks has a stale list, and may start
    // tokens from it that this provider has since blocked.
    let asked = provider.authorize(&always, date!(2026 - 06 - 01));
    assert!(
        matches!(asked, Err(ProviderError::AskedAboutAlways { .. })),
        "{asked:?}"
    );
    assert_eq!(
        provider
            .started_from_list(&always, date!(2026 - 06 - 01))
            .unwrap(),
        Allowed::Allowed
    );
    assert_eq!(Whitelist::Always.as_str(), "ALWAYS");
    assert!(Allowed::Allowed.is_allowed());
}

// ── …and across a restart ───────────────────────────────────────────────────
//
// A lost block would **admit** a card its owner reported stolen.

use emob_service::Actor;
use emob_service::journal::{Journal, Store};
use empd::{Book, BookError};

struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir()
            .join(format!("emob-empd-{}-{name}", std::process::id()))
            .join("empd");
        let _ = std::fs::remove_dir_all(path.parent().expect("a parent"));
        Self(path)
    }

    fn book(&self) -> Book<Store> {
        Book::open(
            Empd::new(me(), emob_service::vault::DataKey::from_bytes(&[1; 32])),
            Store::open(&self.0).expect("the journal opens"),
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
fn a_token_issued_before_a_restart_still_authorises_and_a_blocked_one_still_does_not() {
    let scratch = Scratch::new("tokens");

    let (good, lost) = {
        let mut book = scratch.book();
        book.with(
            &Actor::Estate,
            Contract::new(contract(), date!(2026 - 01 - 01)),
        )
        .expect("the contract is held");
        let good = book
            .issue_token(
                &Actor::Estate,
                &contract(),
                "04A1",
                TokenType::AppUser,
                Whitelist::Allowed,
            )
            .expect("issued");
        let lost = book
            .issue_token(
                &Actor::Estate,
                &contract(),
                "04B2",
                TokenType::Rfid,
                Whitelist::Allowed,
            )
            .expect("issued");
        book.block(&Actor::Estate, &lost)
            .expect("the driver reported it stolen");
        (good, lost)
    };

    let book = scratch.book();
    assert_eq!(
        book.authorize(&good, date!(2026 - 06 - 01)).expect("known"),
        Allowed::Allowed
    );
    assert_eq!(
        book.authorize(&lost, date!(2026 - 06 - 01)).expect("known"),
        Allowed::Blocked,
        "a restart must not un-block a card its owner reported stolen"
    );
}

#[test]
fn a_journal_edited_in_the_middle_will_not_start_the_provider() {
    let scratch = Scratch::new("tamper");
    {
        let mut book = scratch.book();
        book.with(
            &Actor::Estate,
            Contract::new(contract(), date!(2026 - 01 - 01)),
        )
        .expect("held");
        for uid in ["04A1", "04B2", "04C3"] {
            let _ = book
                .issue_token(
                    &Actor::Estate,
                    &contract(),
                    uid,
                    TokenType::Rfid,
                    Whitelist::Allowed,
                )
                .expect("issued");
        }
    }

    let file = scratch.0.join("journal.jsonl");
    let text = std::fs::read_to_string(&file).expect("read");
    let mut lines: Vec<&str> = text.lines().collect();
    lines.remove(2);
    std::fs::write(&file, format!("{}\n", lines.join("\n"))).expect("written");

    let refused = Store::open(&scratch.0)
        .expect_err("a journal with a record removed is not this provider's ledger");
    assert!(refused.to_string().contains("is broken"), "{refused}");
}

#[test]
fn the_journal_names_what_kind_of_fact_each_record_is() {
    let scratch = Scratch::new("kinds");
    let mut book = scratch.book();
    book.with(
        &Actor::Estate,
        Contract::new(contract(), date!(2026 - 01 - 01)),
    )
    .expect("held");
    let token = book
        .issue_token(
            &Actor::Estate,
            &contract(),
            "04A1",
            TokenType::Rfid,
            Whitelist::Allowed,
        )
        .expect("issued");
    book.block(&Actor::Estate, &token).expect("blocked");

    let kinds: Vec<String> = book
        .journal()
        .records()
        .expect("the chain holds")
        .into_iter()
        .map(|r| r.kind)
        .collect();
    assert_eq!(kinds, ["contracted", "issued", "blocked"]);

    // SR-100: each fact names who caused it.
    let actors: Vec<String> = book
        .journal()
        .records()
        .expect("the chain holds")
        .into_iter()
        .map(|r| r.actor.to_string())
        .collect();
    assert_eq!(actors, ["estate", "estate", "estate"]);

    // A token's uid is never in the clear: it is sealed under the data key, and the
    // reference beside it is an HMAC with the key's id.
    let raw = book.journal().records().expect("records");
    assert!(
        !raw.iter().any(|r| r.body.contains("04A1")),
        "SR-046: a journal copy holds no uid"
    );
    let issued = raw.iter().find(|r| r.kind == "issued").expect("issued");
    assert!(
        issued.body.contains(book.state().key_id().as_str()),
        "SR-047: the key id is journalled beside the reference: {}",
        issued.body
    );
    let _ = BookError::Halted { why: String::new() };
}

#[test]
fn sr_046_destroying_the_key_erases_every_uid_and_keeps_the_chain() {
    let scratch = Scratch::new("erasure");
    let token = {
        let mut book = scratch.book();
        book.with(
            &Actor::Estate,
            Contract::new(contract(), date!(2026 - 01 - 01)),
        )
        .expect("held");
        let token = book
            .issue_token(
                &Actor::Estate,
                &contract(),
                "04A1B2C3D4E5F6",
                TokenType::Rfid,
                Whitelist::Allowed,
            )
            .expect("issued");
        assert!(
            book.state().present(&token).is_ok(),
            "presentable under its key"
        );
        token
    };
    // The deployment's key is destroyed and replaced.
    let reopened = Book::open(
        Empd::new(me(), emob_service::vault::DataKey::from_bytes(&[42; 32])),
        Store::open(&scratch.0).expect("opens"),
    )
    .expect("the chain still verifies and folds");
    assert!(
        matches!(
            reopened.state().present(&token),
            Err(empd::ProviderError::Erased { .. })
        ),
        "the uid is unreadable"
    );
    assert_ne!(
        reopened.state().reference_for("04A1B2C3D4E5F6"),
        token,
        "and the card no longer resolves to its old reference"
    );
}

#[test]
fn sr_047_the_reference_is_an_hmac_under_the_data_key() {
    let a = Empd::new(me(), emob_service::vault::DataKey::from_bytes(&[1; 32]));
    let b = Empd::new(me(), emob_service::vault::DataKey::from_bytes(&[2; 32]));
    assert_eq!(a.reference_for("04A1"), a.reference_for("04A1"));
    assert_ne!(a.reference_for("04A1"), b.reference_for("04A1"));
    let expected =
        emob_service::vault::DataKey::from_bytes(&[1; 32]).digest("empd/token-ref", b"04A1");
    assert_eq!(a.reference_for("04A1").as_str(), expected.hex());
}

#[test]
fn public_plan_rates_operator_and_provider_fees_as_one_gross_contract_price() {
    let mut base = tariff();
    for component in &mut base.elements[0].components {
        component.vat = Some(dec("19"));
    }
    let terms = empd::PublicPlanFees {
        energy: dec("0.11"),
        session: dec("0.15"),
        roaming: dec("0.30"),
        vat: dec("19"),
    };
    let retail = empd::public_retail_tariff(&base, terms).unwrap();
    assert_eq!(retail.kind, TariffKind::Contract);
    // Ten kWh at 0.49 + 0.11, with three distinct one-off charges of
    // 0.35, 0.15 and 0.30. The old quote method still has its own callers.
    let example = emob_tariff::worked_total(
        &retail,
        dec("10"),
        dec("10"),
        datetime!(2026-11-25 12:00 UTC),
    )
    .unwrap();
    assert_eq!(example.amount(), dec("6.80"));
}
