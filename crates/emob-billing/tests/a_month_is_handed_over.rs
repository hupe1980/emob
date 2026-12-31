//! A closed month, as the lines the account system bills (SR-424, SR-425, SR-464).

use std::str::FromStr;

use emob_billing::handover::{
    self, BATCH, HandoverError, Item, Line, Month, Product, balanced, batches, carried, credit,
    lines, reversal, section_key,
};
use rust_decimal::Decimal;
use time::macros::date;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn item(product: Product, source: &str, agreement: &str, section: &str, gross: &str) -> Item {
    Item {
        product,
        source: source.to_owned(),
        agreement: agreement.to_owned(),
        section: section.to_owned(),
        gross: dec(gross),
        description: format!("Laden {source}"),
        evidence: format!("sha256:{}", "ab".repeat(32)),
    }
}

fn november(revision: u32, items: &[Item]) -> Month<'_> {
    Month {
        account: "ACC-1",
        period: "2026-11",
        revision,
        service: (date!(2026 - 11 - 01), date!(2026 - 11 - 30)),
        tax_rate: dec("0.19"),
        items,
    }
}

fn items() -> Vec<Item> {
    vec![
        item(Product::Fee, "AG-1", "AG-1", "laden", "4.99"),
        item(Product::Charging, "DE*EMB*1", "AG-1", "laden", "12.34"),
        item(Product::Roaming, "DE*PAR*7", "AG-2", "laden-2", "0.01"),
    ]
}

fn sum(lines: &[Line]) -> Decimal {
    lines.iter().map(|line| line.gross).sum()
}

#[test]
fn the_lines_sum_to_the_payable_without_a_rounding_line() {
    let items = items();
    let lines = lines(&november(1, &items));
    assert_eq!(lines.len(), items.len(), "one line per item, none added");
    balanced(&lines, dec("17.34")).unwrap();
    assert_eq!(
        balanced(&lines, dec("17.35")),
        Err(HandoverError::Unbalanced {
            lines: dec("17.34"),
            payable: dec("17.35"),
        })
    );
    assert!(lines.iter().all(|line| line.corrects.is_none()));
    assert_eq!(lines[0].contract, "emob:agreement/AG-1");
    assert_eq!(lines[2].product.as_str(), "ROAMING");
}

#[test]
fn the_same_facts_give_the_same_references() {
    let items = items();
    let first = lines(&november(1, &items));
    let again = lines(&november(1, &items));
    assert_eq!(first, again);
    for line in &first {
        let hex = line.reference.strip_prefix("ACC-1/2026-11/").unwrap();
        assert_eq!(hex.len(), 16);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
    }
    let mut seen: Vec<_> = first.iter().map(|line| &line.reference).collect();
    seen.sort_unstable();
    seen.dedup();
    assert_eq!(seen.len(), first.len(), "every line has its own reference");
    // Another close of the same items is other lines.
    let second = lines(&november(2, &items));
    assert!(
        first
            .iter()
            .zip(&second)
            .all(|(a, b)| a.reference != b.reference)
    );
    assert_eq!(
        handover::reference("ACC-1", "2026-11", 2),
        "month/ACC-1/2026-11/2"
    );
}

#[test]
fn a_credit_past_zero_is_refused_naming_the_original() {
    let items = items();
    let lines = lines(&november(1, &items));
    let original = &lines[1];
    let part = credit(original, dec("2.34"), dec("12.34"), "case-1").unwrap();
    assert_eq!(part.gross, dec("-2.34"));
    assert_eq!(part.corrects.as_deref(), Some(original.reference.as_str()));
    assert_ne!(part.reference, original.reference);
    assert_eq!(
        part,
        credit(original, dec("2.34"), dec("12.34"), "case-1").unwrap()
    );
    assert_ne!(
        part.reference,
        credit(original, dec("2.34"), dec("12.34"), "case-2")
            .unwrap()
            .reference
    );

    let refused = credit(original, dec("10.01"), dec("10.00"), "case-3").unwrap_err();
    assert_eq!(
        refused,
        HandoverError::PastZero {
            original: original.reference.clone(),
            asked: dec("10.01"),
            left: dec("10.00"),
        }
    );
    assert!(refused.to_string().contains(&original.reference));
    for amount in ["0", "-1", "0.001"] {
        assert!(matches!(
            credit(original, dec(amount), dec("10.00"), "case-4"),
            Err(HandoverError::NotAnAmount { .. })
        ));
    }
    assert!(matches!(
        credit(&part, dec("1.00"), dec("2.34"), "case-5"),
        Err(HandoverError::OfACorrection { .. })
    ));
}

#[test]
fn a_re_closed_month_nets_to_the_new_payable() {
    let first_items = items();
    let first = lines(&november(1, &first_items));
    // One line was credited in part before the month was closed again.
    let credited = credit(&first[1], dec("2.34"), dec("12.34"), "case-1").unwrap();
    let standing: Vec<_> = first
        .iter()
        .map(|line| {
            let left = if line.reference == first[1].reference {
                dec("10.00")
            } else {
                line.gross
            };
            (line.clone(), left)
        })
        .collect();
    let taken_back = reversal(&standing);
    assert_eq!(taken_back.len(), first.len());
    for (back, (line, left)) in taken_back.iter().zip(&standing) {
        assert_eq!(back.corrects.as_deref(), Some(line.reference.as_str()));
        assert_eq!(back.gross, -*left);
    }

    let mut second_items = items();
    second_items[1].gross = dec("9.00");
    let second = lines(&november(2, &second_items));
    // The credit outlives the close it was given on (068-audit-fixes/FR-031).
    let kept = carried(&[(second[1].clone(), dec("2.34"))]);
    assert_eq!(kept[0].corrects.as_ref(), Some(&second[1].reference));
    assert_ne!(kept[0].reference, credited.reference);
    let everything: Vec<Line> = first
        .iter()
        .cloned()
        .chain([credited])
        .chain(taken_back)
        .chain(second)
        .chain(kept)
        .collect();
    assert_eq!(
        sum(&everything),
        dec("11.66"),
        "4.99 + 9.00 + 0.01, less the credit"
    );

    // A line with nothing left, and a correction, are not taken back again.
    let spent = vec![(first[0].clone(), Decimal::ZERO)];
    assert!(reversal(&spent).is_empty());
}

#[test]
fn a_second_agreement_is_laden_2_and_is_never_renumbered() {
    let mut keys: Vec<String> = Vec::new();
    for _ in 0..2 {
        keys.push(section_key(keys.len()));
    }
    assert_eq!(keys, ["laden", "laden-2"]);
    // A later agreement takes the next key and moves no earlier one.
    keys.push(section_key(keys.len()));
    assert_eq!(keys, ["laden", "laden-2", "laden-3"]);
}

#[test]
fn a_thousand_and_one_events_are_two_batches_sections_first() {
    let sections = vec!["section"; 2];
    let charges = vec!["charge"; BATCH - 1];
    let cut = batches(sections, charges);
    assert_eq!(cut.len(), 2);
    assert_eq!(cut[0].len(), BATCH);
    assert_eq!(&cut[0][..2], ["section", "section"]);
    assert_eq!(cut[1], ["charge"]);
    assert_eq!(batches(vec![1], vec![2; BATCH - 1]).len(), 1);
    assert!(batches::<u8>(Vec::new(), Vec::new()).is_empty());
}
