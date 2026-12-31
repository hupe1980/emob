//! What a closing decides beyond the document: when it happens, which number it
//! carries, what supersedes what, and which account each posting lands in.
//! `emob-billing` tests what a document says.
//!
//! The month is signed for real: OCMF records made with a private key at test
//! time, verified, rated and assembled as a station's would be.

use billd::{Billd, ChartOfAccounts, ClosingError, Numbering, Submission};
use emob_billing::invoice::Subscription;
use emob_billing::{Counterparty, InvoiceBuilder, TaxStatus, postings};
use emob_cdr::{CdrBuilder, CdrLedger, EvidenceRef};
use emob_core::{Currency, Direction, Energy, PartyId};
use emob_eichrecht::registry::{ComponentRef, RegisteredKey};
use emob_eichrecht::{Evidence, KeyRegistry};
use emob_session::{
    Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
};
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use ocmf::{Curve, PublicKey};
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{DerSignature, SigningKey};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::str::FromStr;
use time::macros::{date, datetime};

const METER_SERIAL: &str = "BQ27400330016";

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn kwh(s: &str) -> Energy {
    Energy::from_kwh(dec(s)).unwrap()
}

fn day(n: i64) -> time::OffsetDateTime {
    datetime!(2026-06-01 10:00 +2) + time::Duration::days(n)
}

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x42u8; 32].into()).unwrap()
}

/// A real OCMF record, signed with the key the registry knows.
fn signed_record(
    session: u64,
    pagination: u64,
    marker: &str,
    register: &str,
    at: time::OffsetDateTime,
) -> String {
    let payload = format!(
        r#"{{"FV":"1.4","GI":"ACME CS-1","GS":"GW-1","PG":"T{pagination}","MV":"Phoenix Contact","MM":"EEM-350-D-MCB","MS":"{METER_SERIAL}","IS":true,"IL":"TRUSTED","IF":["OCPP_AUTH_TLS"],"IT":"CENTRAL","ID":"s{session}","RD":[{{"TM":"{}-{:02}-{:02}T{:02}:{:02}:00,000+0200 S","TX":"{marker}","RV":{register},"RI":"01-00:B2.08.00*FF","RU":"kWh","RT":"AC","EF":"","ST":"G"}}]}}"#,
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
    );
    let digest = Sha256::digest(payload.as_bytes());
    let sig: DerSignature = signing_key().sign_prehash(&digest).unwrap();
    format!(
        "OCMF|{payload}|{{\"SD\":\"{}\"}}",
        hex::encode(sig.as_bytes())
    )
}

fn registry() -> KeyRegistry {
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
        .unwrap();
    registry
}

/// One session on day `n`, half an hour long.
fn session(n: i64, id: &str, from: &str, to: &str) -> (Session, Evidence) {
    let start = day(n);
    let end = start + time::Duration::minutes(30);
    let counter = u64::try_from(n).unwrap() * 2;

    let raw = [
        signed_record(counter, counter + 1, "B", from, start),
        signed_record(counter, counter + 2, "E", to, end),
    ];
    let records: Vec<_> = raw
        .iter()
        .map(|r| ocmf::Record::parse(r).unwrap())
        .collect();
    let evidence = Evidence::assemble(&records, &registry(), end);

    let mut session = Session::open(
        id.parse().unwrap(),
        "DE*AB7*E840*6487".parse().unwrap(),
        Authorization::ad_hoc(),
        start,
    );
    session
        .transition_to(SessionState::Charging, start)
        .unwrap();
    session
        .attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        start,
                        kwh(from),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    )
                    .signed(),
                    MeterReading::new(
                        end,
                        kwh(to),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    )
                    .signed(),
                ],
            )
            .unwrap(),
        )
        .unwrap();
    session.end(end, EndReason::Local).unwrap();
    (session, evidence)
}

/// A tariff that states no VAT of its own, so the place of supply governs.
fn tariff(price: &str) -> Tariff {
    Tariff::simple(
        "ad-hoc-2026".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        vec![PriceComponent::new(Dimension::Energy, dec(price))],
    )
}

/// Three days of charging, in a ledger.
fn month(price: &str) -> CdrLedger {
    let mut ledger = CdrLedger::new();
    let party = PartyId::new("DE", "ABC").unwrap();
    let tariff = tariff(price);

    for (n, id, from, to) in [
        (0_i64, "s-1", "100.000", "129.500"),
        (1, "s-2", "129.500", "150.000"),
        (2, "s-3", "150.000", "163.333"),
    ] {
        let (session, evidence) = session(n, id, from, to);
        let cdr = CdrBuilder::from_session(&session, Direction::Import)
            .unwrap()
            .key(party.clone(), format!("cdr-{id}").parse().unwrap())
            .evidence(EvidenceRef::from_evidence(&evidence, "OCMF"))
            .rated_with(&tariff)
            .build()
            .unwrap();
        assert!(ledger.accept(cdr).is_stored());
    }
    ledger
}

fn cpo() -> Counterparty {
    Counterparty::new(
        "Stadtwerke Musterstadt GmbH",
        "Musterstadt",
        TaxStatus::business("DE", "DE123456789"),
    )
    .at("Hauptstraße 1", "12345")
    .reachable_at("de-cpo@example.org", "EM")
    .registered_as("HRB 12345", None)
    .contactable("Rechnungswesen", "+49 555 123456", "rechnung@example.org")
}

fn driver() -> Counterparty {
    Counterparty::new(
        "Erika Mustermann",
        "Beispielstadt",
        TaxStatus::consumer("DE"),
    )
    .at("Nebenweg 7", "54321")
}

/// The closing the caller hands over: a document `emob-billing` assembled, with
/// the number this service issued.
fn closing(
    ledger: &CdrLedger,
    buyer: Counterparty,
) -> impl FnOnce(String) -> Result<emob_billing::invoice::Invoice, emob_billing::BillingError> + '_
{
    move |number| {
        Ok(InvoiceBuilder::new(
            number,
            date!(2026 - 07 - 01),
            (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            cpo(),
            buyer,
        )
        .supplied_from("DE", dec("19"))
        .ledger(ledger)
        .due_on(date!(2026 - 07 - 15))
        .build()?
        .value)
    }
}

fn service() -> Billd {
    Billd::new(
        "emob",
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        Numbering::series("R"),
    )
}

fn trial_balance(billd: &Billd) -> doubleentry::report::TrialBalance<{ billd::SCALE }> {
    billd
        .journal()
        .trial_balance(&doubleentry::BalanceQuery::all())
        .expect("the journal totals its own postings")
}

/// What one account holds in euro; `None` where nothing was ever posted.
fn balance_of(billd: &Billd, path: &str) -> Option<doubleentry::Balance<{ billd::SCALE }>> {
    let currency = doubleentry::Currency::new("EUR").unwrap();
    trial_balance(billd)
        .get(&path.parse().unwrap(), currency)
        .map(|row| row.balance)
}

#[test]
fn a_month_closes_once_and_the_second_closing_is_refused_by_name() {
    let ledger = month("0.49");
    let mut billd = service();

    let number = billd
        .issue("2026-06", date!(2026 - 07 - 01), closing(&ledger, driver()))
        .unwrap()
        .invoice
        .number
        .clone();
    assert_eq!(number, "R-2026-0001");

    // A second invoice for the same records would collect June twice.
    let again = billd.issue("2026-06", date!(2026 - 07 - 01), closing(&ledger, driver()));
    assert!(
        matches!(
            again,
            Err(ClosingError::AlreadyClosed { ref period, ref number })
                if period == "2026-06" && number == "R-2026-0001"
        ),
        "{again:?}"
    );

    // The refusal spent no number: another month gets 0002.
    let july = billd
        .issue("2026-07", date!(2026 - 07 - 01), closing(&ledger, driver()))
        .unwrap()
        .invoice
        .number
        .clone();
    assert_eq!(july, "R-2026-0002");
}

#[test]
fn a_document_the_recipient_refused_is_not_one_to_book() {
    let ledger = month("0.49");
    let mut billd = service();
    billd
        .issue("2026-06", date!(2026 - 07 - 01), closing(&ledger, driver()))
        .unwrap();

    // Issued and not accepted, so not in the books.
    let unbooked = billd.book("R-2026-0001");
    assert!(
        matches!(unbooked, Err(ClosingError::NotAccepted { ref number }) if number == "R-2026-0001"),
        "{unbooked:?}"
    );

    billd
        .rejected("R-2026-0001", date!(2026 - 07 - 02), "Leitweg-ID unknown")
        .unwrap();
    assert!(billd.book("R-2026-0001").is_err());
    assert!(matches!(
        billd.issued("R-2026-0001").unwrap().submission,
        Submission::Rejected { .. }
    ));

    // The number stays spent `[UStG §14(4) Nr. 4]`.
    let corrected = billd
        .issue(
            "2026-06-resubmitted",
            date!(2026 - 07 - 01),
            closing(&ledger, driver()),
        )
        .unwrap();
    assert_eq!(corrected.invoice.number, "R-2026-0002");
}

#[test]
fn an_accepted_month_reaches_the_books_and_they_balance() {
    let ledger = month("0.49");
    let mut billd = service();
    billd
        .issue("2026-06", date!(2026 - 07 - 01), closing(&ledger, driver()))
        .unwrap();
    billd
        .accepted(
            "R-2026-0001",
            date!(2026 - 07 - 02),
            Some("ZRE-2026-88123".to_owned()),
        )
        .unwrap();

    let recorded = billd.book("R-2026-0001").unwrap();
    assert!(!recorded.replayed);
    assert!(billd.issued("R-2026-0001").unwrap().booked);

    // 63.333 kWh at 0.49 gross: 12.15 + 8.44 + 5.49 = 26.08 taxable, 4.96 VAT,
    // 31.04 receivable. The books state the same figures the document does.
    let trial = trial_balance(&billd);
    assert!(trial.is_balanced(), "{trial:?}");

    let vat = balance_of(&billd, "liabilities:vat:DE:19")
        .expect("the German VAT account was opened by the posting");
    let net = vat.net();
    let amount = net.abs();
    assert!(net.is_negative(), "a credit balance");
    assert_eq!(amount.to_string(), "4.96");

    let receivable =
        balance_of(&billd, "assets:receivable").expect("the receivable was opened by the posting");
    let net = receivable.net();
    let amount = net.abs();
    assert!(net.is_positive(), "a debit balance");
    assert_eq!(amount.to_string(), "31.04");

    assert!(matches!(
        billd.book("R-2026-0001"),
        Err(ClosingError::AlreadyBooked { .. })
    ));

    // A process that crashed between the journal's write and the flag: the
    // entry is keyed on the invoice number, so the replay finds it.
    let mut replayed = service();
    replayed
        .issue("2026-06", date!(2026 - 07 - 01), closing(&ledger, driver()))
        .unwrap();
    replayed
        .accepted("R-2026-0001", date!(2026 - 07 - 02), None)
        .unwrap();
    let first = replayed.book("R-2026-0001").unwrap();
    let entry = replayed
        .journal()
        .entry(first.id)
        .expect("the entry the journal recorded");
    assert_eq!(entry.parts().postings.len(), 3);
}

#[test]
fn a_vat_liability_has_a_creditor_so_two_countries_are_two_accounts() {
    // C-60/23: the subscription is a separate and independent supply of
    // services, so one document can owe tax in two places: for the electricity
    // where the point stands, for the network access where the provider sits.
    let ledger = month("0.49");
    let mut billd = service();

    // A German provider billing a Dutch driver who charged in France. The
    // electricity is taxed where it was drawn `[UStG §3g]`; the fee where the
    // supplier sits `[UStG §3a(1)]`, because the customer is a private person.
    let dutch_driver = Counterparty::new("Jan de Vries", "Amsterdam", TaxStatus::consumer("NL"))
        .at("Prinsengracht 1", "1015");

    billd
        .issue("2026-06-FR", date!(2026 - 07 - 01), move |number| {
            Ok(InvoiceBuilder::new(
                number,
                date!(2026 - 07 - 01),
                (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
                emob_core::TimeZone::new("Europe/Berlin").unwrap(),
                cpo(),
                dutch_driver,
            )
            .supplied_from("FR", dec("20"))
            .vat_rate_in("DE", dec("19"))
            .ledger(&ledger)
            .subscription(Subscription::new(
                "network access, June 2026",
                dec("4.99"),
                date!(2026 - 06 - 01),
                date!(2026 - 06 - 30),
            ))
            .due_on(date!(2026 - 07 - 15))
            .build()?
            .value)
        })
        .unwrap();
    billd
        .accepted("R-2026-0001", date!(2026 - 07 - 02), None)
        .unwrap();
    billd.book("R-2026-0001").unwrap();

    let invoice = &billd.issued("R-2026-0001").unwrap().invoice;
    let roles = postings::postings_for(invoice);
    assert!(
        roles.roles().contains(&&postings::Role::ServiceRevenue),
        "the subscription is revenue in its own right: {:?}",
        roles.roles()
    );

    // Two accounts, because they are two filings.
    let french = balance_of(&billd, "liabilities:vat:FR:20")
        .expect("the electricity is owed to the French authority");
    assert_eq!(french.net().abs().to_string(), "5.17");
    let german = balance_of(&billd, "liabilities:vat:DE:19")
        .expect("the network access is owed to the German one");
    assert_eq!(german.net().abs().to_string(), "0.95");
}

#[test]
fn an_operators_own_chart_of_accounts_is_the_one_that_is_posted_to() {
    // An operator on SKR 03 maps the roles to its own accounts.
    let ledger = month("0.49");
    let chart = ChartOfAccounts::new()
        .mapping(&postings::Role::Receivable, "1400")
        .mapping(&postings::Role::EnergyRevenue, "8400")
        .mapping(
            &postings::Role::VatPayable {
                rate: dec("19"),
                place_of_supply: "DE".to_owned(),
            },
            "1776",
        );

    let mut billd = Billd::new(
        "emob",
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        Numbering::series("R").resuming_after(2026, 6),
    )
    .posting_to(chart);
    let issued = billd
        .issue("2026-06", date!(2026 - 07 - 01), closing(&ledger, driver()))
        .unwrap();
    // A series resumed from the store carries on.
    assert_eq!(issued.invoice.number, "R-2026-0007");

    billd
        .accepted("R-2026-0007", date!(2026 - 07 - 02), None)
        .unwrap();
    billd.book("R-2026-0007").unwrap();

    let vat = balance_of(&billd, "1776").unwrap();
    assert_eq!(vat.net().abs().to_string(), "4.96");
    assert!(
        balance_of(&billd, "liabilities:vat:DE:19").is_none(),
        "the default path is not opened beside the operator's own"
    );
}

// ── The invariants hold whatever order the calls arrive in ──────────────────
//
// A generated sequence of issue, accept, reject and book, with the invariants
// checked after every call.

/// SplitMix64: a seeded sequence can be replayed, and the workspace has no
/// `rand`.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, high: usize) -> usize {
        usize::try_from(self.next() % high as u64).unwrap_or(0)
    }
}

/// What the books hold for the customer, in cents, as a signed figure.
fn receivable(billd: &Billd) -> i128 {
    let Some(balance) = balance_of(billd, "assets:receivable") else {
        return 0;
    };
    balance.net().to_minor()
}

/// The invariants, checked after every call.
fn books_hold(billd: &Billd) -> Result<(), String> {
    // 1. The journal balances.
    let trial = trial_balance(billd);
    if !trial.is_balanced() {
        return Err(format!("the journal does not balance: {trial:?}"));
    }

    // 2. Nothing is in the books that the recipient did not accept.
    for document in billd.documents() {
        if document.booked && !document.submission.is_accepted() {
            return Err(format!(
                "{} is booked and not accepted: {:?}",
                document.invoice.number, document.submission
            ));
        }
    }

    // 3. The receivable is the booked documents' gross, each once, and no two
    //    documents share a period.
    let booked: Decimal = billd
        .documents()
        .filter(|d| d.booked)
        .map(|d| d.invoice.payable_total().amount())
        .sum();
    let held = Decimal::new(i64::try_from(receivable(billd)).unwrap(), 2);
    if held != booked {
        return Err(format!(
            "the receivable holds {held}, the documents {booked}"
        ));
    }
    if billd.documents().count() > 3 {
        return Err("a period was closed twice".to_owned());
    }
    Ok(())
}

#[test]
fn the_books_hold_under_any_order_of_calls() {
    let ledger = month("0.49");

    for seed in 0..128_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) | 1);
        let mut billd = service();
        billd
            .issue("2026-06", date!(2026 - 07 - 01), closing(&ledger, driver()))
            .expect("the first closing");
        books_hold(&billd).unwrap_or_else(|broken| panic!("seed {seed}, at issue: {broken}"));

        for step in 0..32 {
            let numbers: Vec<String> = billd
                .documents()
                .map(|d| d.invoice.number.clone())
                .collect();
            let number = numbers[rng.below(numbers.len())].clone();
            match rng.below(5) {
                0 => {
                    let _ = billd.accepted(&number, date!(2026 - 07 - 10), None);
                }
                1 => {
                    let _ = billd.rejected(&number, date!(2026 - 07 - 10), "schema");
                }
                2 | 3 => {
                    let _ = billd.book(&number);
                }
                _ => {
                    let period = ["2026-06", "2026-07", "2026-08"][rng.below(3)];
                    let _ = billd.issue(period, date!(2026 - 07 - 01), closing(&ledger, driver()));
                }
            }
            books_hold(&billd).unwrap_or_else(|broken| {
                let story: Vec<String> = billd
                    .documents()
                    .map(|d| {
                        format!(
                            "{} booked={} payable={}",
                            d.invoice.number,
                            d.booked,
                            d.invoice.payable_total()
                        )
                    })
                    .collect();
                panic!("seed {seed}, step {step}: {broken}\n{}", story.join("\n"))
            });
        }
    }
}

// ── The same facts, across a restart ────────────────────────────────────────

use billd::Books;
use emob_service::Actor;
use emob_service::journal::{Journal, Store};

/// Who the decisions below are recorded as: an operator.
fn ops() -> Actor {
    Actor::operator("ops").expect("an operator name")
}

/// A journal file of this test's own, removed when it is done.
struct Scratch(std::path::PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir()
            .join(format!("emob-billd-{}-{name}", std::process::id()))
            .join("billd");
        let _ = std::fs::remove_dir_all(path.parent().expect("a parent"));
        Self(path)
    }

    /// The journal's file of records.
    fn file(&self) -> std::path::PathBuf {
        self.0.join("journal.jsonl")
    }

    fn books(&self) -> Books<Store> {
        Books::open(
            "emob",
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            Numbering::series("R"),
            ChartOfAccounts::new(),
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
fn a_number_spent_before_a_restart_is_not_spent_again() {
    let scratch = Scratch::new("numbers");
    let june = month("0.49");

    let first = {
        let mut books = scratch.books();
        books
            .issue(
                &ops(),
                "2026-06",
                date!(2026 - 07 - 01),
                closing(&june, driver()),
            )
            .expect("June closes")
    };
    assert_eq!(first, "R-2026-0001");

    // The process is gone; its decisions are in one file.
    let mut books = scratch.books();

    // The period is still closed, by the document that closed it.
    let refused = books
        .issue(
            &ops(),
            "2026-06",
            date!(2026 - 07 - 01),
            closing(&june, driver()),
        )
        .expect_err("June was closed before the restart");
    assert!(
        matches!(
            refused,
            billd::BooksError::Closing(ref e)
                if matches!(**e, ClosingError::AlreadyClosed { ref number, .. } if number == "R-2026-0001")
        ),
        "{refused:?}"
    );

    // The counter resumed where the journal says it was.
    let july = month("0.49");
    let next = books
        .issue(
            &ops(),
            "2026-07",
            date!(2026 - 07 - 01),
            closing(&july, driver()),
        )
        .expect("July closes");
    assert_eq!(
        next, "R-2026-0002",
        "a counter that restarted at one issues a number a document already carries"
    );
}

#[test]
fn the_books_come_back_balanced_and_a_month_is_not_posted_twice() {
    let scratch = Scratch::new("books");
    let june = month("0.49");

    let number = {
        let mut books = scratch.books();
        let number = books
            .issue(
                &ops(),
                "2026-06",
                date!(2026 - 07 - 01),
                closing(&june, driver()),
            )
            .expect("June closes");
        books
            .accepted(
                &ops(),
                &number,
                date!(2026 - 07 - 02),
                Some("BE-1".to_owned()),
            )
            .expect("the recipient took it");
        books.book(&ops(), &number).expect("it reaches the books");
        number
    };

    let books = scratch.books();
    // The receivable is the month's gross, once. A fold that posted again would
    // double it, and every entry would still balance.
    let receivable = balance_of(books.state(), "assets:receivable")
        .expect("the receivable was opened by the posting");
    let net = receivable.net();
    let amount = net.abs();
    assert!(net.is_positive(), "a debit balance");
    assert_eq!(
        amount.to_string(),
        "31.04",
        "the replay posted the month a second time"
    );
    assert!(
        books.state().issued(&number).is_some_and(|d| d.booked),
        "the replay must remember that this document is in the books"
    );
}

#[test]
fn a_journal_somebody_edited_is_refused_rather_than_folded() {
    let scratch = Scratch::new("tamper");
    let june = month("0.49");
    {
        let mut books = scratch.books();
        let number = books
            .issue(
                &ops(),
                "2026-06",
                date!(2026 - 07 - 01),
                closing(&june, driver()),
            )
            .expect("June closes");
        books
            .accepted(&ops(), &number, date!(2026 - 07 - 02), None)
            .expect("taken");
    }

    // The number on the recorded document is changed, and the next record's
    // link is not.
    let text = std::fs::read_to_string(scratch.file()).expect("read");
    let edited = text.replacen("R-2026-0001", "R-2026-9999", 1);
    assert_ne!(edited, text, "the fixture must actually change the record");
    std::fs::write(scratch.file(), edited).expect("written");

    let refused = Store::open(&scratch.0)
        .expect_err("a rewritten journal is not a record of what this service decided");
    assert!(refused.to_string().contains("is broken"), "{refused}");
}

#[test]
fn the_journal_names_what_kind_of_fact_each_record_is() {
    let scratch = Scratch::new("kinds");
    let june = month("0.49");
    let mut books = scratch.books();
    let number = books
        .issue(
            &ops(),
            "2026-06",
            date!(2026 - 07 - 01),
            closing(&june, driver()),
        )
        .expect("June closes");
    books
        .accepted(&ops(), &number, date!(2026 - 07 - 02), None)
        .expect("taken");
    books.book(&ops(), &number).expect("booked");

    let kinds: Vec<String> = books
        .journal()
        .records()
        .expect("the chain holds")
        .into_iter()
        .map(|r| r.kind)
        .collect();
    assert_eq!(kinds, ["issued", "submitted", "booked"]);
}

/// The calendar closes each partner's month from the records `csmsd` delivered,
/// once.
mod the_calendar {
    use std::sync::Mutex;

    use billd::Books;
    use billd::daemon::{Estate, close_what_is_due};
    use emob_service::Actor;
    use emob_service::journal::Memory;
    use time::macros::date;

    fn estate() -> Estate {
        emob_service::estate::from_str(
            &emob_service::idp::shared()
                .in_estate(include_str!("../../../deploy/estate.example.toml")),
        )
        .expect("the demo estate")
    }

    #[test]
    fn a_partners_month_closes_once_from_what_was_delivered() {
        let estate = estate();
        let partner = estate.partners[0].party.clone();
        let books = Mutex::new(
            Books::open(
                "emob",
                emob_core::TimeZone::new("Europe/Berlin").unwrap(),
                billd::Numbering::series("R"),
                billd::ChartOfAccounts::new(),
                Memory::new(),
            )
            .unwrap(),
        );
        // June's three sessions, delivered as `csmsd` would deliver them.
        for cdr in super::month("0.49").iter() {
            assert!(
                books
                    .lock()
                    .unwrap()
                    .receive(&Actor::service("csmsd"), cdr.clone(), partner.clone(), None)
                    .unwrap()
            );
        }

        // Still June: nothing is due.
        close_what_is_due(&books, &estate, date!(2026 - 06 - 30));
        assert_eq!(books.lock().unwrap().state().documents().count(), 0);

        // July: June closes, with every record on it.
        close_what_is_due(&books, &estate, date!(2026 - 07 - 01));
        let held = books.lock().unwrap();
        let documents: Vec<_> = held.state().documents().collect();
        assert_eq!(documents.len(), 1);
        assert_eq!(documents[0].invoice.records().len(), 3);
        assert_eq!(
            held.state()
                .closes(&format!("{partner}/2026-06"))
                .map(|d| &d.invoice.number),
            Some(&documents[0].invoice.number)
        );
        drop(held);

        // The next tick in July finds the month closed and leaves it.
        close_what_is_due(&books, &estate, date!(2026 - 07 - 02));
        assert_eq!(books.lock().unwrap().state().documents().count(), 1);
    }

    fn open(journal: Memory) -> Mutex<Books<Memory>> {
        Mutex::new(
            Books::open(
                "emob",
                emob_core::TimeZone::new("Europe/Berlin").unwrap(),
                billd::Numbering::series("R"),
                billd::ChartOfAccounts::new(),
                journal,
            )
            .unwrap(),
        )
    }

    /// One session of day `n` after 1 June, delivered.
    fn deliver(books: &Mutex<Books<Memory>>, estate: &Estate, n: i64) -> emob_cdr::CdrKey {
        let id = format!("late-{n}");
        let (session, evidence) = super::session(n, &id, "200.000", "210.000");
        let cdr = super::CdrBuilder::from_session(&session, super::Direction::Import)
            .unwrap()
            .key(estate.parties.operator.clone(), id.parse().unwrap())
            .evidence(super::EvidenceRef::from_evidence(&evidence, "OCMF"))
            .rated_with(&super::tariff("0.49"))
            .build()
            .unwrap();
        let key = cdr.key.clone();
        let partner = estate.partners[0].party.clone();
        assert!(
            books
                .lock()
                .unwrap()
                .receive(&Actor::service("csmsd"), cdr, partner, None)
                .unwrap()
        );
        key
    }

    /// A record that arrives after its month closed is on the next close's
    /// supplement: its own number, the month it was supplied in
    /// `[UStG §14(4) Nr. 6]`, and nothing the first invoice billed.
    // 068-audit-fixes/FR-030
    #[test]
    fn a_late_record_is_invoiced_once_with_the_next_close() {
        let estate = estate();
        let books = open(Memory::new());
        let first = deliver(&books, &estate, 1);
        close_what_is_due(&books, &estate, date!(2026 - 07 - 01));
        let late = deliver(&books, &estate, 5);
        close_what_is_due(&books, &estate, date!(2026 - 07 - 20));
        assert_eq!(
            books.lock().unwrap().state().documents().count(),
            1,
            "one supplement a month at most, with the next close"
        );

        close_what_is_due(&books, &estate, date!(2026 - 08 - 01));
        close_what_is_due(&books, &estate, date!(2026 - 08 - 02));
        let cut = {
            let held = books.lock().unwrap();
            let documents: Vec<_> = held.state().documents().map(|d| &d.invoice).collect();
            assert_eq!(documents.len(), 2, "the late record is invoiced, once");
            assert_eq!(documents[0].records(), [&first]);
            assert_eq!(documents[1].records(), [&late]);
            assert_eq!(documents[1].number, "R-2026-0002");
            assert_eq!(
                documents[1].period_from,
                date!(2026 - 06 - 01),
                "June's supply"
            );
            assert!(
                documents[1]
                    .notes
                    .iter()
                    .any(|note| note.text.contains("R-2026-0001")),
                "{:?}",
                documents[1].notes
            );
            held.journal().copy().unwrap()
        };

        // What was billed is known after a restart as well.
        let books = open(Memory::from_cold_cut(&cut).unwrap());
        close_what_is_due(&books, &estate, date!(2026 - 09 - 01));
        assert_eq!(books.lock().unwrap().state().documents().count(), 2);
    }

    /// A month the calendar missed, because `billd` was down or the document
    /// was refused, is closed when it can be, oldest first.
    // 068-audit-fixes/FR-030
    #[test]
    fn every_ended_month_with_records_is_closed_not_only_the_last_one() {
        let estate = estate();
        let books = open(Memory::new());
        let june = deliver(&books, &estate, 1);
        let july = deliver(&books, &estate, 35);
        let running = deliver(&books, &estate, 95);
        close_what_is_due(&books, &estate, date!(2026 - 09 - 10));
        let held = books.lock().unwrap();
        let billed: Vec<_> = held
            .state()
            .documents()
            .flat_map(|d| d.invoice.records())
            .collect();
        assert_eq!(billed, [&june, &july], "and not {running}, still running");
    }
}

/// billd's journal is sealed under `BILLD_DATA_KEY`: nothing that identifies
/// the driver's card or the debtor is on disk in the clear, and a journal
/// written under another key is refused.
// 005-safe-to-expose/SR-087
mod sealed {
    use std::sync::Arc;

    use billd::Books;
    use emob_billing::invoice::PaymentDetails;
    use emob_service::Actor;
    use emob_service::journal::Store;
    use emob_service::vault::DataKey;

    use super::{ChartOfAccounts, Numbering, Scratch, cpo, date, dec, driver, month, ops};

    const UID: &str = "04A1B2C3D4E5F6";
    const IBAN: &str = "DE89370400440532013000";
    const RECEIPT: &str = "http://127.0.0.1:9001/r/receipt-token-of-the-driver";

    fn books(scratch: &Scratch, key: &Arc<DataKey>) -> Result<Books<Store>, String> {
        Books::open(
            "emob",
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            Numbering::series("R"),
            ChartOfAccounts::new(),
            Store::options()
                .sealed(Arc::clone(key), "billd/journal")
                .file(&scratch.0)
                .expect("the journal opens"),
        )
        .map_err(|error| error.to_string())
    }

    #[test]
    fn sr_087_billds_journal_holds_no_uid_no_debtor_name_and_no_iban() {
        let scratch = Scratch::new("sealed");
        let key = Arc::new(DataKey::from_bytes(&[4; 32]));
        let partner = emob_core::PartyId::new("DE", "MSP").unwrap();
        let june = month("0.49");
        {
            let mut held = books(&scratch, &key).expect("an empty journal folds");
            for cdr in june.iter() {
                let mut cdr = cdr.clone();
                cdr.authorization_reference = Some(UID.to_owned());
                assert!(
                    held.receive(
                        &Actor::service("csmsd"),
                        cdr,
                        partner.clone(),
                        Some(RECEIPT.to_owned())
                    )
                    .unwrap()
                );
            }
            held.issue(&ops(), "2026-06", date!(2026 - 07 - 01), |number| {
                Ok(emob_billing::InvoiceBuilder::new(
                    number,
                    date!(2026 - 07 - 01),
                    (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
                    emob_core::TimeZone::new("Europe/Berlin").unwrap(),
                    cpo(),
                    driver(),
                )
                .supplied_from("DE", dec("19"))
                .ledger(&june)
                .due_on(date!(2026 - 07 - 15))
                .paid_by(PaymentDetails::DirectDebit {
                    mandate_reference: "MANDATE-1".to_owned(),
                    creditor_identifier: "DE98ZZZ09999999999".to_owned(),
                    debited_iban: IBAN.to_owned(),
                })
                .build()?
                .value)
            })
            .expect("June closes");
        }

        let text = std::fs::read_to_string(scratch.file()).expect("the journal is on disk");
        for secret in [UID, IBAN, "Erika Mustermann", "Nebenweg 7", RECEIPT] {
            assert!(!text.contains(secret), "billd's journal holds {secret}");
        }
        // The kinds stay readable.
        assert!(text.contains(r#""received""#) && text.contains(r#""issued""#));

        // Under its own key the books come back whole.
        let back = books(&scratch, &key).expect("the journal folds under its key");
        assert_eq!(back.state().received().count(), 3);
        assert_eq!(back.state().documents().count(), 1);
        drop(back);

        // Under another key they do not come back at all.
        let foreign = Arc::new(DataKey::from_bytes(&[5; 32]));
        let refused = books(&scratch, &foreign).expect_err("a foreign key reads nothing");
        assert!(refused.contains("data key"), "{refused}");
    }

    /// Without `BILLD_DATA_KEY` the daemon does not start, and names the
    /// variable.
    #[tokio::test]
    async fn sr_087_billd_refuses_to_start_without_its_data_key() {
        let scratch = Scratch::new("no-key");
        let estate: billd::daemon::Estate = emob_service::estate::from_str(
            &emob_service::idp::shared()
                .in_estate(include_str!("../../../deploy/estate.example.toml")),
        )
        .expect("the demo estate");
        let env: emob_service::estate::Env = Arc::new(|name| match name {
            "EMOB_SERVICE_TOKEN" => Some("service-token".to_owned()),
            "EMOB_WEBHOOK_SECRET" => Some("whsec_c2VjcmV0LXNlY3JldC1zZWNyZXQ=".to_owned()),
            _ => None,
        });
        let refused = billd::daemon::run(billd::daemon::Options {
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: scratch.0.clone(),
            estate,
            env,
            shutdown: emob_service::Shutdown::new(),
            identity: emob_service::Identity::new("billd", "test"),
        })
        .await
        .err()
        .expect("billd does not start without a data key");
        assert!(
            format!("{refused:#}").contains(billd::daemon::DATA_KEY),
            "{refused:#}"
        );
    }
}

/// billd signs where its journal ends, so records cut off the end, which the
/// chain cannot show, stop the daemon. Only operators read the signed head.
// 008-the-journal-you-can-trust/SR-096, SR-103
mod signed {
    use std::io::{Read as _, Write as _};
    use std::sync::Arc;

    use billd::Books;
    use emob_service::head::SigningKey;
    use emob_service::journal::Store;
    use emob_service::vault::DataKey;

    use super::{ChartOfAccounts, Numbering, Scratch, closing, date, driver, month, ops};

    const SEED: [u8; 32] = [7; 32];

    fn books(scratch: &Scratch) -> Result<Books<billd::daemon::Journal>, String> {
        let journal = Store::options()
            .signed(SigningKey::from_seed(&SEED, "billd"))
            .sealed(Arc::new(DataKey::from_bytes(&[4; 32])), "billd/journal")
            .file(&scratch.0)
            .map_err(|error| error.to_string())?;
        Books::open(
            "emob",
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            Numbering::series("R"),
            ChartOfAccounts::new(),
            journal,
        )
        .map_err(|error| error.to_string())
    }

    #[test]
    fn sr_096_a_journal_cut_by_one_record_does_not_start() {
        let scratch = Scratch::new("cut");
        let june = month("0.49");
        {
            let mut books = books(&scratch).expect("an empty journal opens");
            let number = books
                .issue(
                    &ops(),
                    "2026-06",
                    date!(2026 - 07 - 01),
                    closing(&june, driver()),
                )
                .expect("June closes");
            books
                .accepted(&ops(), &number, date!(2026 - 07 - 02), None)
                .expect("taken");
            books.book(&ops(), &number).expect("booked");
        }
        drop(books(&scratch).expect("a whole journal opens again"));

        // The last fact and its signature go; every record left still chains.
        let text = std::fs::read_to_string(scratch.file()).expect("read");
        let kept: Vec<&str> = text.lines().collect();
        assert_eq!(kept.len(), 6, "three facts, each signed");
        std::fs::write(scratch.file(), format!("{}\n", kept[..4].join("\n"))).expect("cut");

        let refused = books(&scratch).expect_err("a cut journal is not the history billd signed");
        assert!(
            refused.contains("ends at 4") && refused.contains("signed a head at 6"),
            "{refused}"
        );
    }

    fn get(addr: std::net::SocketAddr, path: &str, token: Option<&str>) -> String {
        let mut stream = std::net::TcpStream::connect(addr).expect("connects");
        let auth = token.map_or_else(String::new, |t| format!("authorization: Bearer {t}\r\n"));
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nhost: billd\r\n{auth}connection: close\r\n\r\n"
        )
        .expect("sent");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("answered");
        answer
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sr_103_the_signed_head_is_an_operators_read() {
        let scratch = Scratch::new("head");
        let estate: billd::daemon::Estate = emob_service::estate::from_str(
            &emob_service::idp::shared()
                .in_estate(include_str!("../../../deploy/estate.example.toml")),
        )
        .expect("the demo estate");
        let data = DataKey::generate();
        let signing = SigningKey::generate();
        let env: emob_service::estate::Env = Arc::new(move |name| match name {
            "EMOB_SERVICE_TOKEN" => Some("service-token".to_owned()),
            "EMOB_WEBHOOK_SECRET" => Some("whsec_c2VjcmV0LXNlY3JldC1zZWNyZXQ=".to_owned()),
            billd::daemon::DATA_KEY => Some(data.clone()),
            "BILLD_SIGNING_KEY" => Some(signing.clone()),
            "EMOB_KONTO_SIGNING_SECRET" => {
                Some("whsec_a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ==".into())
            }
            "EMOB_KONTO_PRODUCER_TOKEN" => Some("konto-producer-token-0001".into()),
            _ => None,
        });
        let running = billd::daemon::run(billd::daemon::Options {
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: scratch.0.clone(),
            estate,
            env,
            shutdown: emob_service::Shutdown::new(),
            identity: emob_service::Identity::new("billd", "test"),
        })
        .await
        .expect("billd starts with its keys");
        let addr = running.http;

        let (anonymous, operator) = tokio::task::spawn_blocking(move || {
            let reader = emob_service::idp::bearer("leser", &["read"]);
            (
                get(addr, "/v1/billd/head", None),
                get(addr, "/v1/billd/head", Some(reader)),
            )
        })
        .await
        .expect("asked");
        running.kill().await;

        assert!(anonymous.starts_with("HTTP/1.1 401"), "{anonymous}");
        assert!(operator.starts_with("HTTP/1.1 200"), "{operator}");
        assert!(operator.contains("emob/billd\n0\n"), "{operator}");
    }
}

/// The invoice reaches its recipient: the page, its files and the signed
/// handover to the operator system.
// 010-ready-for-2027/SR-116, SR-122
mod an_invoice_reaches_its_recipient {
    use std::sync::{Arc, Mutex};

    use billd::Books;
    use billd::daemon::{Estate, close_what_is_due};
    use billd::deliver::Dispatcher;
    use billd::invoice_page::{self, Invoices};
    use emob_billing::Syntax;
    use emob_service::Actor;
    use emob_service::estate::{InvoiceContact, InvoiceSpecification, MandateSeed};
    use emob_service::journal::Memory;
    use emob_service::webhook;
    use time::macros::date;

    const DEBTOR_IBAN: &str = "DE02120300000000202051";
    const SECRET: &str = "whsec_c2VjcmV0LXNlY3JldC1zZWNyZXQ=";

    /// The example estate, with its partner on XRechnung and a mandate.
    fn estate(xrechnung_complete: bool) -> Estate {
        let mut estate: Estate = emob_service::estate::from_str(
            &emob_service::idp::shared()
                .in_estate(include_str!("../../../deploy/estate.example.toml")),
        )
        .expect("the example estate");
        estate.billing.seller.electronic_address = Some("rechnung@abc.example".to_owned());
        estate.billing.contact = Some(InvoiceContact {
            name: "Rechnungswesen".to_owned(),
            phone: "+49 30 1234567".to_owned(),
            email: "rechnung@abc.example".to_owned(),
        });
        estate.billing.creditor_id = Some("DE98ZZZ09999999999".to_owned());
        let partner = &mut estate.partners[0];
        partner.specification = InvoiceSpecification::Xrechnung;
        partner.billing.electronic_address = Some("ap@msp.example".to_owned());
        partner.mandate = Some(MandateSeed {
            reference: "MSP-2026-01".to_owned(),
            iban: DEBTOR_IBAN.to_owned(),
        });
        if xrechnung_complete {
            partner.buyer_reference = Some("MSP-AP-4711".to_owned());
        }
        estate
    }

    /// June delivered with receipt links, and closed on 1 July.
    fn closed(estate: &Estate) -> Arc<Mutex<Books<Memory>>> {
        closed_for(estate, &[])
    }

    fn closed_for(estate: &Estate, subscribers: &[&str]) -> Arc<Mutex<Books<Memory>>> {
        let books = Arc::new(Mutex::new(
            Books::open(
                "emob",
                emob_core::TimeZone::new("Europe/Berlin").unwrap(),
                billd::Numbering::series("R"),
                billd::ChartOfAccounts::new(),
                Memory::new(),
            )
            .unwrap()
            .delivering_to(
                subscribers.iter().map(|s| (*s).to_owned()).collect(),
                billd::daemon::delivery_syntax(estate),
            ),
        ));
        let partner = estate.partners[0].party.clone();
        for (n, cdr) in super::month("0.49").iter().enumerate() {
            books
                .lock()
                .unwrap()
                .receive(
                    &Actor::service("csmsd"),
                    cdr.clone(),
                    partner.clone(),
                    Some(format!("https://csms.example/r/receipt-{n}")),
                )
                .unwrap();
        }
        close_what_is_due(&books, estate, date!(2026 - 07 - 01));
        books
    }

    async fn serve(router: axum::Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{addr}")
    }

    fn valid(xml: &str) -> bool {
        let read = en16931_formats::read(xml.as_bytes()).expect("a document en16931 reads");
        en16931::validate(&read.invoice).is_valid()
    }

    #[test]
    fn sr_122_a_month_its_partners_specification_rejects_is_not_issued() {
        // XRechnung needs a buyer reference (BR-DE-15); without one the closing
        // is refused.
        let incomplete = estate(false);
        let books = closed(&incomplete);
        assert_eq!(books.lock().unwrap().state().documents().count(), 0);
        let closing = billd::daemon::closing(
            &incomplete,
            &incomplete.partners[0],
            2026,
            time::Month::June,
            date!(2026 - 07 - 01),
        );
        let refused = books
            .lock()
            .unwrap()
            .close(&Actor::Timer, &closing)
            .expect_err("XRechnung without BT-10");
        assert!(refused.to_string().contains("BR-DE-15"), "{refused}");
        let books = closed(&estate(true));
        let state = books.lock().unwrap();
        let issued = state.state().documents().next().expect("June is closed");
        assert_eq!(issued.specification, emob_billing::Specification::XRechnung);
    }

    #[tokio::test]
    async fn sr_116_sr_117_the_page_shows_the_bill_and_nothing_more() {
        let estate = estate(true);
        let books = closed(&estate);
        let invoices = Arc::new(Invoices::ephemeral(None).unwrap());
        let number = books
            .lock()
            .unwrap()
            .state()
            .documents()
            .next()
            .unwrap()
            .invoice
            .number
            .clone();
        let base = serve(invoice_page::router(
            Arc::clone(&books),
            Arc::clone(&invoices),
        ))
        .await;
        let client = reqwest::Client::new();
        let path = invoices.path(&number);

        let page = client.get(format!("{base}{path}")).send().await.unwrap();
        assert_eq!(page.status(), 200);
        let headers = page.headers().clone();
        assert_eq!(headers["x-robots-tag"], "noindex, nofollow");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(headers["referrer-policy"], "no-referrer");
        let html = page.text().await.unwrap();
        assert!(html.len() < 30_000, "{} bytes", html.len());
        assert!(
            html.contains(&number) && html.contains("fällig am"),
            "German first"
        );
        assert!(html.contains("SEPA-Lastschrift") && html.contains("DE…2051"));
        assert!(!html.contains(DEBTOR_IBAN), "the debtor IBAN is masked");
        for n in 0..3 {
            assert!(html.contains(&format!("https://csms.example/r/receipt-{n}")));
        }
        assert!(html.contains("XRechnung 3.0 · UBL") && !html.contains("<script"));
        let english = client
            .get(format!("{base}{path}?lang=en"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(english.contains("due on"));

        // Both files are XRechnung that en16931 reads back and validates.
        for (file, syntax) in [("ubl.xml", Syntax::Ubl), ("cii.xml", Syntax::Cii)] {
            let answer = client
                .get(format!("{base}{path}/{file}"))
                .send()
                .await
                .unwrap();
            assert_eq!(answer.status(), 200);
            assert!(
                answer.headers()["content-disposition"]
                    .to_str()
                    .unwrap()
                    .contains("xrechnung")
            );
            let xml = answer.text().await.unwrap();
            assert!(valid(&xml), "{file}");
            let state = books.lock().unwrap();
            let issued = state.state().issued(&number).unwrap();
            assert_eq!(xml, invoice_page::file(issued, syntax).unwrap());
        }

        // An unknown or malformed token is the router's own empty 404.
        let unrouted = client.get(format!("{base}/nowhere")).send().await.unwrap();
        for wrong in [
            "/i/AAAAAAAAAAAAAAAAAAAAAA",
            "/i/short",
            "/i/AAAAAAAAAAAAAAAAAAAAAA/ubl.xml",
        ] {
            let answer = client.get(format!("{base}{wrong}")).send().await.unwrap();
            assert_eq!(answer.status(), 404, "{wrong}");
            assert_eq!(answer.headers().len(), unrouted.headers().len(), "{wrong}");
            assert!(answer.text().await.unwrap().is_empty(), "{wrong}");
        }
    }

    #[tokio::test]
    async fn sr_118_a_flood_is_answered_429() {
        let books = closed(&estate(true));
        let invoices = Arc::new(Invoices::ephemeral(None).unwrap());
        let base = serve(invoice_page::router_limited(books, invoices, 2)).await;
        let client = reqwest::Client::new();
        let mut statuses = Vec::new();
        for _ in 0..3 {
            let answer = client
                .get(format!("{base}/i/AAAAAAAAAAAAAAAAAAAAAA"))
                .send()
                .await
                .unwrap();
            statuses.push(answer.status().as_u16());
        }
        assert_eq!(statuses.last(), Some(&429), "{statuses:?}");
    }

    /// A receiver answering from a script, keeping what it was sent.
    #[derive(Clone, Default)]
    struct Receiver {
        answers: Arc<Mutex<Vec<(u16, String)>>>,
        seen: Arc<Mutex<Vec<(String, String)>>>,
    }

    async fn receiver(answers: Vec<(u16, &str)>) -> (String, Receiver) {
        let held = Receiver {
            answers: Arc::new(Mutex::new(
                answers
                    .into_iter()
                    .rev()
                    .map(|(s, b)| (s, b.to_owned()))
                    .collect(),
            )),
            ..Receiver::default()
        };
        let state = held.clone();
        let router = axum::Router::new().route(
            "/in",
            axum::routing::post(
                move |headers: axum::http::HeaderMap, body: axum::body::Bytes| {
                    let state = state.clone();
                    async move {
                        let secret = webhook::Secret::standard(SECRET).unwrap();
                        let id = webhook::receive(
                            &headers,
                            &body,
                            &[secret],
                            time::OffsetDateTime::now_utc(),
                            time::Duration::minutes(5),
                        )
                        .expect("signed with the estate's secret");
                        state
                            .seen
                            .lock()
                            .unwrap()
                            .push((id, String::from_utf8(body.to_vec()).unwrap()));
                        let (status, text) = state
                            .answers
                            .lock()
                            .unwrap()
                            .pop()
                            .unwrap_or((200, String::new()));
                        (axum::http::StatusCode::from_u16(status).unwrap(), text)
                    }
                },
            ),
        );
        (format!("{}/in", serve(router).await), held)
    }

    fn dispatcher(url: &str) -> Dispatcher {
        Dispatcher::new(
            url,
            webhook::Secret::standard(SECRET).unwrap(),
            emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
                "billd",
            ),
            std::time::Duration::from_secs(5),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn sr_119_sr_120_a_retry_then_an_acceptance_books_the_invoice_once() {
        let books = closed(&estate(true));
        let invoices = Invoices::ephemeral(None).unwrap();
        let (url, held) = receiver(vec![
            (503, "starting"),
            (200, r#"{"reference":"PEPPOL-1"}"#),
        ])
        .await;
        let dispatcher = dispatcher(&url);

        assert_eq!(
            dispatcher.drain(&books, &invoices).await,
            0,
            "a 503 records nothing"
        );
        assert_eq!(dispatcher.drain(&books, &invoices).await, 1);
        assert_eq!(
            dispatcher.drain(&books, &invoices).await,
            0,
            "nothing is pending"
        );
        let seen = held.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2, "the third drain sent nothing");

        let state = books.lock().unwrap();
        let issued = state.state().documents().next().unwrap();
        assert_eq!(seen[1].0, issued.invoice.number, "webhook-id is the number");
        let event: emob_events::envelope::CloudEvent<String> =
            emob_events::envelope::open_as(seen[1].1.as_bytes(), &emob_events::invoice::ISSUED)
                .expect("a de.emob.invoice.issued CloudEvent");
        assert_eq!(
            event.data,
            invoice_page::file(issued, Syntax::Ubl).unwrap(),
            "the file is the data"
        );
        assert_eq!(event.datacontenttype, "application/xml");
        assert_eq!(
            event.subject.as_deref(),
            Some(format!("invoice/{}", issued.invoice.number).as_str())
        );
        assert!(matches!(
            &issued.submission,
            billd::Submission::Accepted { reference: Some(r), .. } if r == "PEPPOL-1"
        ));
        assert!(issued.booked, "accepted, then booked");
    }

    /// A cancellation goes out like any invoice, after the one it names was
    /// answered for: to the operator system and to each subscriber.
    #[tokio::test]
    async fn sr_492_a_cancellation_is_delivered_after_its_invoice() {
        let estate = estate(true);
        let books = closed_for(&estate, &["dwh"]);
        let invoices = Invoices::ephemeral(None).unwrap();
        let clerk = Actor::operator("kasse").unwrap();
        let request = billd::cancel::Request {
            reason: "falscher Empfänger".to_owned(),
            reissue: true,
        };
        let today = date!(2026 - 07 - 03);
        {
            let mut held = books.lock().unwrap();
            let (_, review) = held
                .state()
                .preview(&estate, &clerk, "R-2026-0001", &request, today)
                .unwrap();
            held.cancel(&clerk, &estate, "R-2026-0001", &request, &review, today)
                .unwrap();
        }

        let (url, held) = receiver(vec![(503, "starting"), (200, ""), (200, "")]).await;
        let dispatcher = dispatcher(&url);
        dispatcher.drain(&books, &invoices).await;
        assert!(
            !held
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.0 == "R-2026-0002"),
            "the original is not answered for"
        );
        for _ in 0..3 {
            dispatcher.drain(&books, &invoices).await;
        }
        let seen: Vec<_> = held.seen.lock().unwrap().clone();
        let at = |number: &str| seen.iter().rposition(|s| s.0 == number).unwrap();
        assert!(at("R-2026-0001") < at("R-2026-0002"));
        // BT-3 381 names the original (BG-3); so does the new invoice, a 380.
        for (number, kind) in [("R-2026-0002", "381"), ("R-2026-0003", "380")] {
            let xml = &seen[at(number)].1;
            assert!(xml.contains(&format!("TypeCode>{kind}<")), "{number}");
            assert!(xml.contains("R-2026-0001"), "{number} names the original");
        }
        {
            let state = books.lock().unwrap();
            assert!(state.state().documents().all(|d| d.booked));
            let new = &state.state().issued("R-2026-0003").unwrap().invoice;
            let owed = new.payable_total().amount() * super::dec("100");
            assert_eq!(super::Decimal::from(super::receivable(state.state())), owed);
        }

        let (url, held) = receiver(vec![(503, "starting")]).await;
        let subscribers = subscribers(&url);
        subscribers.drain(&books, &invoices).await;
        assert!(
            !held
                .seen
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.0 == "R-2026-0002"),
            "the subscriber does not know the original yet"
        );
        for _ in 0..3 {
            subscribers.drain(&books, &invoices).await;
        }
        assert!(
            held.seen
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.0 == "R-2026-0002")
        );

        // The page says what it is, and leads to the documents beside it.
        let paths = [1, 2, 3].map(|n| invoices.path(&format!("R-2026-000{n}")));
        let base = serve(invoice_page::router(Arc::clone(&books), Arc::new(invoices))).await;
        let mut pages = Vec::new();
        for path in &paths {
            let page = reqwest::get(format!("{base}{path}")).await.unwrap();
            pages.push(page.text().await.unwrap());
        }
        assert!(pages[0].contains("Storniert mit") && pages[0].contains(&paths[1]));
        assert!(pages[1].contains("Stornorechnung") && pages[1].contains(&paths[0]));
        assert!(pages[1].contains("falscher Empfänger") && !pages[1].contains("Zahlbetrag"));
        assert!(!pages[1].contains("Gutschrift"));
        assert!(pages[2].contains("Ersetzt Rechnung") && pages[2].contains(&paths[0]));
    }

    /// The process died between the recipient's answer and the posting: the
    /// document is accepted in the journal and in no account.
    // 068-audit-fixes/FR-032
    #[tokio::test]
    async fn an_accepted_invoice_a_crash_left_unbooked_is_booked() {
        use emob_service::journal::Journal as _;
        let books = closed(&estate(true));
        let cut = {
            let mut books = books.lock().unwrap();
            let number = books
                .state()
                .documents()
                .next()
                .unwrap()
                .invoice
                .number
                .clone();
            books
                .accepted(&Actor::service("erp"), &number, date!(2026 - 07 - 02), None)
                .unwrap();
            books.journal().copy().unwrap()
        };
        let restored = Arc::new(Mutex::new(
            Books::open(
                "emob",
                emob_core::TimeZone::new("Europe/Berlin").unwrap(),
                billd::Numbering::series("R"),
                billd::ChartOfAccounts::new(),
                Memory::from_cold_cut(&cut).unwrap(),
            )
            .unwrap(),
        ));
        let (url, held) = receiver(vec![]).await;
        dispatcher(&url)
            .drain(&restored, &Invoices::ephemeral(None).unwrap())
            .await;
        assert!(held.seen.lock().unwrap().is_empty(), "it was already sent");
        let books = restored.lock().unwrap();
        assert!(books.state().documents().all(|d| d.booked));
        let kinds: Vec<_> = books
            .journal()
            .records()
            .unwrap()
            .into_iter()
            .map(|r| r.kind)
            .collect();
        assert_eq!(kinds.iter().filter(|k| *k == "booked").count(), 1);
    }

    #[tokio::test]
    async fn retry_preserves_issued_xml_after_restart_with_a_new_syntax() {
        use emob_service::estate::{EnvRef, InvoiceDelivery, InvoiceSyntax};

        let (url, held) = receiver(vec![(503, ""), (204, "")]).await;
        let mut first = estate(true);
        first.billing.delivery = Some(InvoiceDelivery {
            url: url.clone(),
            secret_env: EnvRef::new("TEST_SECRET"),
            syntax: InvoiceSyntax::Cii,
        });
        let books = closed(&first);
        let invoices = Invoices::ephemeral(None).unwrap();
        let sender = dispatcher(&url);
        assert_eq!(sender.drain(&books, &invoices).await, 0);

        let cut = books.lock().unwrap().journal().copy().unwrap();
        drop(books);
        let restored = Books::open(
            "emob",
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            billd::Numbering::series("R"),
            billd::ChartOfAccounts::new(),
            Memory::from_cold_cut(&cut).unwrap(),
        )
        .unwrap()
        .delivering_to(Vec::new(), Syntax::Ubl);
        let restored = Arc::new(Mutex::new(restored));
        assert_eq!(sender.drain(&restored, &invoices).await, 1);
        let sent = held.seen.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            sent[0], sent[1],
            "a new default applies only to newly issued documents"
        );
        let envelope: serde_json::Value = serde_json::from_str(&sent[1].1).unwrap();
        assert!(
            envelope["data"]
                .as_str()
                .unwrap()
                .contains("CrossIndustryInvoice")
        );
    }

    async fn recover_invoice(
        http: std::net::SocketAddr,
        number: &str,
        subscriber: &str,
        key: &webhook::Secret,
    ) -> reqwest::Response {
        let body = serde_json::to_string(&serde_json::json!({
            "purpose": "recover", "subscriber": subscriber, "type": "de.emob.invoice.issued", "id": number,
        })).unwrap();
        let now = time::OffsetDateTime::now_utc();
        let proof = webhook::Delivery::new("invoice-query", now, body.as_bytes());
        reqwest::Client::new()
            .post(format!("http://{http}/v1/subscriber-events/recover"))
            .header("content-type", "application/json")
            .header(webhook::ID_HEADER, proof.id)
            .header(webhook::TIMESTAMP_HEADER, proof.timestamp.to_string())
            .header(
                webhook::SIGNATURE_HEADER,
                webhook::sign(&proof, key).unwrap(),
            )
            .body(body)
            .send()
            .await
            .unwrap()
    }

    // platform-interfaces/SR-030, platform-interfaces/SR-031
    #[tokio::test]
    async fn a_subscriber_recovers_the_issued_invoice_after_restart() {
        use emob_service::estate::{EnvRef, InvoiceDelivery, InvoiceSyntax, Subscriber};
        let scratch = super::Scratch::new("invoice-recovery");
        let data_key = emob_service::vault::DataKey::generate();
        let signing_key = emob_service::head::SigningKey::generate();
        let env: emob_service::estate::Env = Arc::new(move |name| match name {
            "EMOB_SERVICE_TOKEN" => Some("service-token".to_owned()),
            "EMOB_WEBHOOK_SECRET" => Some(SECRET.to_owned()),
            "ERP_SECRET" => Some("whsec_ZXJwLXJlY2VpdmVy".to_owned()),
            "ORIGINAL" => Some("whsec_b3JpZ2luYWw=".to_owned()),
            "LATER" => Some("whsec_bGF0ZXI=".to_owned()),
            billd::daemon::DATA_KEY => Some(data_key.clone()),
            "BILLD_SIGNING_KEY" => Some(signing_key.clone()),
            "EMOB_KONTO_SIGNING_SECRET" => {
                Some("whsec_a29udG8tc2lnbmluZy1zZWNyZXQtMDAwMQ==".into())
            }
            "EMOB_KONTO_PRODUCER_TOKEN" => Some("konto-producer-token-0001".into()),
            _ => None,
        });
        let options = |estate| billd::daemon::Options {
            http: "127.0.0.1:0".parse().unwrap(),
            ops: "127.0.0.1:0".parse().unwrap(),
            journal: scratch.0.clone(),
            estate,
            env: Arc::clone(&env),
            shutdown: emob_service::Shutdown::new(),
            identity: emob_service::Identity::new("billd", "test"),
        };
        let pending = serve(axum::Router::new().route(
            "/in",
            axum::routing::post(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
        ))
        .await;
        let url = format!("{pending}/in");
        let subscriber = |name: &str, key: &str| Subscriber {
            name: name.to_owned(),
            secret_env: EnvRef::new(key),
            types: vec!["de.emob.invoice.issued".to_owned()],
            url: url.clone(),
        };
        let mut config = estate(true);
        config.billing.delivery = Some(InvoiceDelivery {
            url: url.clone(),
            secret_env: EnvRef::new("ERP_SECRET"),
            syntax: InvoiceSyntax::Cii,
        });
        config.subscribers = vec![subscriber("warehouse", "ORIGINAL")];
        let original = billd::daemon::run(options(config.clone())).await.unwrap();
        let partner = config.partners[0].party.clone();
        for cdr in super::month("0.49").iter() {
            original
                .books
                .lock()
                .unwrap()
                .receive(&Actor::service("csmsd"), cdr.clone(), partner.clone(), None)
                .unwrap();
        }
        close_what_is_due(&original.books, &config, date!(2026 - 07 - 01));
        let (number, expected) = {
            let books = original.books.lock().unwrap();
            let d = books.state().documents().next().unwrap();
            let xml = invoice_page::file(d, Syntax::Cii).unwrap();
            assert!(xml.contains("CrossIndustryInvoice"));
            (
                d.invoice.number.clone(),
                billd::deliver::event(
                    &emob_service::cloudevent::Emitter::new(
                        &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt")
                            .unwrap(),
                        "billd",
                    ),
                    &d.invoice.number,
                    billd::deliver::issued_at(books.state().zone(), d.invoice.issued_on),
                    &xml,
                    original.invoices.url(&d.invoice.number).as_deref(),
                )
                .unwrap(),
            )
        };
        original.kill().await;

        config.billing.delivery.as_mut().unwrap().syntax = InvoiceSyntax::Ubl;
        config.subscribers.push(subscriber("late-reader", "LATER"));
        let restored = billd::daemon::run(options(config)).await.unwrap();
        let original_key = webhook::Secret::standard("whsec_b3JpZ2luYWw=").unwrap();
        let response = recover_invoice(restored.http, &number, "warehouse", &original_key).await;
        assert_eq!(response.status(), 200);
        let headers = response.headers().clone();
        let body = response.bytes().await.unwrap();
        assert_eq!(
            webhook::receive(
                &headers,
                &body,
                &[original_key],
                time::OffsetDateTime::now_utc(),
                time::Duration::minutes(5)
            )
            .unwrap(),
            number
        );
        assert_eq!(body.as_ref(), expected.as_bytes());
        let later_key = webhook::Secret::standard("whsec_bGF0ZXI=").unwrap();
        let denied = recover_invoice(restored.http, &number, "late-reader", &later_key).await;
        assert_eq!(denied.status(), 404);
        assert!(denied.bytes().await.unwrap().is_empty());
        restored.kill().await;
    }

    fn subscribers(url: &str) -> billd::deliver::Subscribers {
        billd::deliver::Subscribers::new(
            vec![emob_service::estate::Subscription {
                name: "dwh".to_owned(),
                url: url.to_owned(),
                secret: webhook::Secret::standard(SECRET).unwrap(),
                types: vec!["de.emob.invoice.*".to_owned()],
            }],
            emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
                "billd",
            ),
            std::time::Duration::from_secs(5),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn a_subscriber_receives_each_invoice_event_once_and_decides_nothing() {
        let books = closed_for(&estate(true), &["dwh"]);
        let invoices = Invoices::ephemeral(None).unwrap();
        let (url, held) = receiver(vec![(503, "starting"), (200, "")]).await;
        let subscribers = subscribers(&url);

        assert_eq!(
            subscribers.drain(&books, &invoices).await,
            0,
            "a 503 records nothing"
        );
        assert_eq!(subscribers.drain(&books, &invoices).await, 1);
        assert_eq!(
            subscribers.drain(&books, &invoices).await,
            0,
            "nothing is owed"
        );
        let seen = held.seen.lock().unwrap().clone();
        assert_eq!(seen.len(), 2);

        let state = books.lock().unwrap();
        let issued = state.state().documents().next().unwrap();
        let event: emob_events::envelope::CloudEvent<String> =
            emob_events::envelope::open_as(seen[1].1.as_bytes(), &emob_events::invoice::ISSUED)
                .unwrap();
        assert_eq!(
            event.source,
            "http://127.0.0.1/tenants/musterstadt/emob/billd"
        );
        assert_eq!(event.id, issued.invoice.number);
        assert_eq!(issued.answered.get("dwh"), Some(&None), "taken");
        // The published schemas describe what was sent.
        let sent: serde_json::Value = serde_json::from_str(&seen[1].1).unwrap();
        for (schema, document) in [
            (
                "https://hupe1980.github.io/emob/schemas/events/v1/envelope.json",
                &sent,
            ),
            (sent["dataschema"].as_str().unwrap(), &sent["data"]),
        ] {
            let errors = emob_service::dataschema::errors(schema, document);
            assert!(errors.is_empty(), "{schema}: {errors:?}");
        }
        assert_eq!(
            issued.submission,
            billd::Submission::Issued,
            "only the operator system accepts"
        );
        assert!(!issued.booked);
    }

    #[tokio::test]
    async fn a_subscribers_refusal_is_recorded_once_and_not_retried() {
        let books = closed_for(&estate(true), &["dwh"]);
        let invoices = Invoices::ephemeral(None).unwrap();
        let (url, held) = receiver(vec![(422, "unknown schema")]).await;
        let subscribers = subscribers(&url);
        assert_eq!(subscribers.drain(&books, &invoices).await, 1);
        assert_eq!(subscribers.drain(&books, &invoices).await, 0);
        assert_eq!(held.seen.lock().unwrap().len(), 1);
        let state = books.lock().unwrap();
        let issued = state.state().documents().next().unwrap();
        assert!(
            matches!(issued.answered.get("dwh"), Some(Some(reason)) if reason.contains("unknown schema")),
            "{:?}",
            issued.answered
        );
    }

    #[tokio::test]
    async fn a_document_issued_before_a_subscriber_existed_is_not_owed_to_it() {
        let books = closed(&estate(true));
        let invoices = Invoices::ephemeral(None).unwrap();
        let (url, held) = receiver(vec![]).await;
        assert_eq!(subscribers(&url).drain(&books, &invoices).await, 0);
        assert!(held.seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn sr_120_a_final_refusal_is_recorded_and_not_booked() {
        let books = closed(&estate(true));
        let invoices = Invoices::ephemeral(None).unwrap();
        let (url, _held) = receiver(vec![(422, "BR-DE-15 missing")]).await;
        assert_eq!(dispatcher(&url).drain(&books, &invoices).await, 1);
        let state = books.lock().unwrap();
        let issued = state.state().documents().next().unwrap();
        assert!(matches!(
            &issued.submission,
            billd::Submission::Rejected { reason, .. } if reason.contains("BR-DE-15")
        ));
        assert!(!issued.booked);
    }

    #[test]
    fn sr_121_a_remote_plain_http_target_is_refused() {
        let refused = Dispatcher::new(
            "http://erp.example/in",
            webhook::Secret::standard(SECRET).unwrap(),
            emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap(),
                "billd",
            ),
            std::time::Duration::from_secs(5),
        );
        assert!(refused.is_err());
    }
}

#[path = "retail/invoice.rs"]
mod retail_invoice;
