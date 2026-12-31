//! A closed retail month as the lines an account system bills.
//!
//! The month is handed over as lines, one per item at its
//! agreed gross, so the lines sum to the payable by construction. Nothing is
//! ever edited: a credit, and the take-back of a re-closed month, are negative
//! lines that name the original in `corrects`. Every reference is derived from
//! the facts, so a replay hands over the same bytes.

use rust_decimal::Decimal;
use sha2::{Digest as _, Sha256};
use time::Date;

/// The most events one batch carries; a longer month goes in consecutive batches.
pub const BATCH: usize = 1_000;

/// What a line charges for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Product {
    /// A charge at the estate's own point.
    Charging,
    /// A charge at a partner's point.
    Roaming,
    /// An agreement's monthly fee.
    Fee,
    /// Energy the driver's car fed back: a credit, and no supply to them.
    FeedBack,
}

impl Product {
    /// The word a line carries on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Charging => "CHARGING",
            Self::Roaming => "ROAMING",
            Self::Fee => "FEE",
            Self::FeedBack => "FEED_BACK",
        }
    }
}

/// One billed item of a closed month.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// What it charges for.
    pub product: Product,
    /// The record's key, or the agreement's id for its fee.
    pub source: String,
    /// The agreement it was rated under.
    pub agreement: String,
    /// The agreement's section key on the account.
    pub section: String,
    /// The agreed gross, to the cent; negative for energy fed back.
    pub gross: Decimal,
    /// What the customer reads.
    pub description: String,
    /// `sha256:<hex>` over the rating evidence.
    pub evidence: String,
}

/// A closed month: who, when, which close, and what was billed.
#[derive(Clone, Copy, Debug)]
pub struct Month<'a> {
    /// The contract account.
    pub account: &'a str,
    /// `YYYY-MM`.
    pub period: &'a str,
    /// 1 for the first close, one more for each re-close.
    pub revision: u32,
    /// The month's first and last day.
    pub service: (Date, Date),
    /// The VAT rate as a fraction, `0.19`.
    pub tax_rate: Decimal,
    /// The billed items.
    pub items: &'a [Item],
}

/// One line an account system bills.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// `<account>/<period>/<16 hex>`: the line's identity at the account system.
    pub reference: String,
    /// The contract account.
    pub account: String,
    /// `YYYY-MM`.
    pub period: String,
    /// `emob:agreement/<id>`.
    pub contract: String,
    /// What it charges for.
    pub product: Product,
    /// The section it is shown under.
    pub section: String,
    /// The days it covers, both inclusive.
    pub service: (Date, Date),
    /// Signed gross; negative on a correction and on energy fed back.
    pub gross: Decimal,
    /// The VAT rate as a fraction.
    pub tax_rate: Decimal,
    /// What the customer reads.
    pub description: String,
    /// `sha256:<hex>` over the rating evidence.
    pub evidence: String,
    /// The original line a correction takes from.
    pub corrects: Option<String>,
}

/// Why a handover was refused before anything was sent.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HandoverError {
    /// The lines do not sum to what the customer owes.
    #[error("the lines sum to {lines}, the month's payable is {payable}")]
    Unbalanced {
        /// The lines' gross sum.
        lines: Decimal,
        /// The closed month's payable.
        payable: Decimal,
    },
    /// The credit would take its original below zero.
    #[error("a credit of {asked} takes line {original} past zero: {left} is left")]
    PastZero {
        /// The original line's reference.
        original: String,
        /// What was asked.
        asked: Decimal,
        /// What stands on the original.
        left: Decimal,
    },
    /// A credit is a positive amount to the cent.
    #[error("a credit on line {original} must be a positive amount to the cent")]
    NotAnAmount {
        /// The original line's reference.
        original: String,
    },
    /// A correction is never corrected.
    #[error("line {original} is itself a correction")]
    OfACorrection {
        /// The line that was named.
        original: String,
    },
}

fn tag(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        // Length-prefixed, so two part lists never hash alike.
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hex::encode(&hash.finalize()[..8])
}

/// The handover reference of a month: its `webhook-id` and its journal key.
#[must_use]
pub fn reference(account: &str, period: &str, revision: u32) -> String {
    format!("month/{account}/{period}/{revision}")
}

/// The section key of an account's next agreement, after `taken` earlier ones:
/// `laden`, then `laden-2`, … A key once given is journalled and never changes.
#[must_use]
pub fn section_key(taken: usize) -> String {
    if taken == 0 {
        "laden".to_owned()
    } else {
        format!("laden-{}", taken + 1)
    }
}

/// `emob:agreement/<id>`, the form the account system knows a contract by.
#[must_use]
pub fn contract(agreement: &str) -> String {
    format!("emob:agreement/{agreement}")
}

/// The month's lines, one per item at its agreed gross.
#[must_use]
pub fn lines(month: &Month<'_>) -> Vec<Line> {
    let revision = month.revision.to_string();
    month
        .items
        .iter()
        .map(|item| Line {
            reference: format!(
                "{}/{}/{}",
                month.account,
                month.period,
                tag(&[
                    item.product.as_str(),
                    &item.source,
                    &item.agreement,
                    &revision
                ])
            ),
            account: month.account.to_owned(),
            period: month.period.to_owned(),
            contract: contract(&item.agreement),
            product: item.product,
            section: item.section.clone(),
            service: month.service,
            gross: item.gross,
            tax_rate: month.tax_rate,
            description: item.description.clone(),
            evidence: item.evidence.clone(),
            corrects: None,
        })
        .collect()
}

/// Refuse a month whose lines do not sum to its payable, to the cent.
///
/// # Errors
/// [`HandoverError::Unbalanced`], naming both sums.
pub fn balanced(lines: &[Line], payable: Decimal) -> Result<(), HandoverError> {
    let sum: Decimal = lines.iter().map(|line| line.gross).sum();
    if sum == payable {
        Ok(())
    } else {
        Err(HandoverError::Unbalanced {
            lines: sum,
            payable,
        })
    }
}

fn correction(original: &Line, amount: Decimal, reference: String) -> Line {
    Line {
        reference,
        gross: -amount,
        corrects: Some(original.reference.clone()),
        ..original.clone()
    }
}

/// A credit of `amount` on `original`, of which `left` stands. `key` is the
/// credit's own identity, so the same credit is the same line again.
///
/// # Errors
/// A credit of a correction, one that is no positive amount to the cent, and
/// one past what is left are refused naming the original.
pub fn credit(
    original: &Line,
    amount: Decimal,
    left: Decimal,
    key: &str,
) -> Result<Line, HandoverError> {
    let named = || original.reference.clone();
    if original.corrects.is_some() {
        return Err(HandoverError::OfACorrection { original: named() });
    }
    if amount <= Decimal::ZERO || amount.round_dp(2) != amount {
        return Err(HandoverError::NotAnAmount { original: named() });
    }
    if amount > left {
        return Err(HandoverError::PastZero {
            original: named(),
            asked: amount,
            left,
        });
    }
    let reference = format!(
        "{}/{}/{}",
        original.account,
        original.period,
        tag(&["credit", &original.reference, key])
    );
    Ok(correction(original, amount, reference))
}

/// What a re-close takes back: one line per line of the previous revision, of
/// the opposite sign, for what stands on it after its credits. A line with
/// nothing left is not named again.
#[must_use]
pub fn reversal(standing: &[(Line, Decimal)]) -> Vec<Line> {
    standing
        .iter()
        .filter(|(line, left)| line.corrects.is_none() && !left.is_zero())
        .map(|(line, left)| {
            let reference = format!(
                "{}/{}/{}",
                line.account,
                line.period,
                tag(&["reversal", &line.reference])
            );
            correction(line, *left, reference)
        })
        .collect()
}

/// What a re-close keeps: the credits given on the close before.
///
/// Each is a negative line on the same item's new line. [`reversal`] took back
/// only what stood after them, so without this the item is billed in full again.
#[must_use]
pub fn carried(credited: &[(Line, Decimal)]) -> Vec<Line> {
    credited
        .iter()
        .map(|(line, amount)| {
            let reference = format!(
                "{}/{}/{}",
                line.account,
                line.period,
                tag(&["carried", &line.reference])
            );
            correction(line, *amount, reference)
        })
        .collect()
}

/// The month's events cut into batches of at most [`BATCH`], sections first:
/// the account system refuses a charge that names a section it has not seen.
#[must_use]
pub fn batches<T>(sections: Vec<T>, lines: Vec<T>) -> Vec<Vec<T>> {
    let mut all = sections;
    all.extend(lines);
    let mut out = Vec::with_capacity(all.len().div_ceil(BATCH));
    let mut rest = all.into_iter().peekable();
    while rest.peek().is_some() {
        out.push(rest.by_ref().take(BATCH).collect());
    }
    out
}
