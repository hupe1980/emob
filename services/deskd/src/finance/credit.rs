//! Credit a handed-over line of a closed month, reviewed and then confirmed:
//! for a billing error, a dispute or goodwill, or because the agreement was
//! withdrawn. `billd` keeps the two apart and decides what is left on a line.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use emob_core::Currency;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::Page;
use crate::api::{Answer, Body, FinanceWriter, Operator, Problem, Writer, at, valid_reference};
use crate::fetch::Why;
use crate::retail::{valid_account, valid_period};

pub(super) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/credits/lines", post(lines))
        .route("/credits/review", post(review))
        .route("/credits/confirm", post(confirm))
}

/// Which lines: one closed month, or a withdrawn agreement's in it.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agreement: Option<String>,
    account: String,
    period: String,
    #[serde(default)]
    page: u32,
}

/// Why a line is credited, when its agreement was not withdrawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum Reason {
    BillingError,
    ServiceDispute,
    Goodwill,
}

/// A credit of one line. Exactly one of `agreement` and `reason` says why.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Credit {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agreement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<Reason>,
    account: String,
    period: String,
    line: String,
    amount: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<String>,
}

/// A handed-over line.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct BilledLine {
    /// Its reference at the account system.
    pub line: String,
    /// The agreement it bills.
    #[serde(default)]
    pub agreement: Option<String>,
    /// The session or the month it comes from.
    pub source: String,
    /// `session` or `monthly`.
    pub kind: String,
    /// How the bill names it.
    #[serde(default)]
    pub description: Option<String>,
    /// What was handed over, gross.
    pub gross: String,
    /// What can still be credited, gross.
    pub left: String,
    /// The credit of the withdrawal, when it was recorded.
    #[serde(default)]
    pub credit: Option<String>,
}

/// `POST /api/credits/lines`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct MonthLines {
    /// The withdrawn agreement, when only its lines are shown.
    #[serde(default)]
    pub agreement: Option<String>,
    /// Who pays.
    pub account: String,
    /// `YYYY-MM`.
    pub period: String,
    /// Which close of the month.
    pub revision: u32,
    /// The currency.
    #[schemars(with = "String")]
    pub currency: Currency,
    /// The lines.
    pub lines: Vec<BilledLine>,
    /// The next page.
    pub next_page: Option<u32>,
}

/// Where a credit stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum CreditStage {
    /// Reviewed.
    Ready,
    /// Recorded.
    Credited,
}

/// `POST /api/credits/review` and `/confirm`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct CreditDecision {
    /// Who pays.
    pub account: String,
    /// `YYYY-MM`.
    pub period: String,
    /// The line.
    pub line: String,
    /// The credit, gross.
    pub amount: String,
    /// The currency.
    #[schemars(with = "String")]
    pub currency: Currency,
    /// What can be credited after it, gross.
    pub left: String,
    /// Where it stands.
    pub state: CreditStage,
    /// The reference to confirm with.
    pub review: String,
    /// The credit's reference, once recorded.
    pub credit: Option<String>,
}

/// A handed-over line's reference, as `billd` names it.
fn reference(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && value.bytes().all(|b| b.is_ascii_graphic())
}

/// An amount as `billd` writes it: digits, a point, two digits.
fn money(value: &str) -> bool {
    value.split_once('.').is_some_and(|(whole, cents)| {
        !whole.is_empty()
            && whole.len() <= 12
            && cents.len() == 2
            && whole
                .bytes()
                .chain(cents.bytes())
                .all(|b| b.is_ascii_digit())
    })
}

/// What a clerk typed, as the amount `billd` reads: `1,2` is `1.20`. Either
/// decimal separator is one; grouping and rounding are ambiguous in a credit
/// and refused.
fn amount(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let (whole, fraction) = raw.split_once(['.', ',']).unwrap_or((raw, ""));
    let digits = usize::try_from(Currency::EUR.minor_unit_digits()).ok()?;
    if whole.is_empty()
        || whole.len() > 12
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || fraction.len() > digits
        || !fraction.bytes().all(|b| b.is_ascii_digit())
        || (fraction.is_empty() && whole != raw)
    {
        return None;
    }
    let whole = whole.trim_start_matches('0');
    let whole = if whole.is_empty() { "0" } else { whole };
    let text = format!("{whole}.{fraction:0<digits$}");
    text.bytes()
        .any(|b| (b'1'..=b'9').contains(&b))
        .then_some(text)
}

impl MonthLines {
    fn answers(&self, asked: &Selection) -> bool {
        self.agreement == asked.agreement
            && self.account == asked.account
            && self.period == asked.period
            && self.currency == Currency::EUR
            && self.lines.len() <= 50
            && self.lines.iter().all(|line| {
                reference(&line.line)
                    && money(&line.gross)
                    && money(&line.left)
                    && line.credit.as_deref().is_none_or(reference)
            })
            && self
                .next_page
                .is_none_or(|next| Some(next) == asked.page.checked_add(1))
    }
}

impl Credit {
    fn valid(&self) -> bool {
        self.agreement.as_deref().is_none_or(valid_reference)
            && self.agreement.is_some() != self.reason.is_some()
            && valid_account(&self.account)
            && valid_period(&self.period)
            && reference(&self.line)
    }
}

impl CreditDecision {
    fn answers(&self, asked: &Credit) -> bool {
        self.account == asked.account
            && self.period == asked.period
            && self.line == asked.line
            && self.amount == asked.amount
            && money(&self.left)
            && self.currency == Currency::EUR
            && valid_reference(&self.review)
            && match (self.state, &asked.review) {
                (CreditStage::Ready, None) => self.credit.is_none(),
                (CreditStage::Credited, Some(expected)) => {
                    self.review == *expected && self.credit.as_deref().is_some_and(reference)
                }
                _ => false,
            }
    }
}

async fn ask<T: DeserializeOwned>(
    desk: &Page,
    operator: &Operator,
    action: &str,
    input: &Value,
) -> Result<T, Why> {
    let url = at(&desk.billd, &format!("/v1/billd/{action}"));
    desk.reader
        .operator_action(&url, &operator.token, input)
        .await
}

/// Whoever handles a withdrawal sees its lines; every other line is finance's.
async fn lines(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Selection>,
) -> Answer<MonthLines> {
    if asked.agreement.is_none() && !operator.access.can_finance() {
        return Err(Problem::new(
            axum::http::StatusCode::FORBIDDEN,
            crate::api::Code::ReadOnly,
        ));
    }
    if !asked.agreement.as_deref().is_none_or(valid_reference)
        || !valid_account(&asked.account)
        || !valid_period(&asked.period)
    {
        return Err(Problem::invalid());
    }
    let action = if asked.agreement.is_some() {
        "withdrawal/evidence"
    } else {
        "adjustment/lookup"
    };
    match ask::<MonthLines>(&desk, &operator, action, &json!(asked)).await {
        Ok(lines) if lines.answers(&asked) => Ok(Json(lines)),
        Ok(_) => Err(Problem::unavailable("billd")),
        Err(why) => Err(Problem::asked("billd", why)),
    }
}

const fn desk_of(credit: &Credit, confirm: bool) -> &'static str {
    match (credit.agreement.is_some(), confirm) {
        (true, false) => "withdrawal/review",
        (true, true) => "withdrawal/confirm",
        (false, false) => "adjustment/review",
        (false, true) => "adjustment/confirm",
    }
}

async fn review(
    State(desk): State<Arc<Page>>,
    FinanceWriter(operator): FinanceWriter,
    Body(mut asked): Body<Credit>,
) -> Answer<CreditDecision> {
    if !asked.valid() || asked.review.is_some() {
        return Err(Problem::invalid());
    }
    asked.amount = amount(&asked.amount).ok_or(Problem::invalid().at("amount"))?;
    match ask::<CreditDecision>(&desk, &operator, desk_of(&asked, false), &json!(asked)).await {
        Ok(decision) if decision.answers(&asked) => Ok(Json(decision)),
        Ok(_) => Err(Problem::unavailable("billd")),
        Err(why) => Err(Problem::asked("billd", why)),
    }
}

/// `billd` compares the reviewed amount as text: it goes back as it came.
async fn confirm(
    State(desk): State<Arc<Page>>,
    FinanceWriter(operator): FinanceWriter,
    Body(asked): Body<Credit>,
) -> Answer<CreditDecision> {
    if !asked.valid()
        || !asked.review.as_deref().is_some_and(valid_reference)
        || !money(&asked.amount)
    {
        return Err(Problem::invalid());
    }
    match ask::<CreditDecision>(&desk, &operator, desk_of(&asked, true), &json!(asked)).await {
        Ok(decision) if decision.answers(&asked) => Ok(Json(decision)),
        Ok(_) => Err(Problem::confirmed("billd", Why::Unreadable)),
        Err(why) => Err(Problem::confirmed("billd", why)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_credit_amount_is_exact_to_the_cent_and_never_rounded() {
        assert_eq!(amount("60,5").as_deref(), Some("60.50"));
        assert_eq!(amount(" 1.20 ").as_deref(), Some("1.20"));
        assert_eq!(amount("012").as_deref(), Some("12.00"));
        assert_eq!(amount("0,05").as_deref(), Some("0.05"));
        for invalid in [
            "60.001",
            ".5",
            "2.",
            "-2",
            "0",
            "0,00",
            "2e1",
            "1,200.10",
            "9223372036854775808",
        ] {
            assert_eq!(amount(invalid), None, "{invalid}");
        }
    }

    fn credit(why: &Value) -> Credit {
        let mut fields = json!({"account": "PAYER-FLEET", "period": "2026-11",
            "line": "PAYER-FLEET/2026-11/0a1b", "amount": "1.20", "review": "e".repeat(64)});
        fields
            .as_object_mut()
            .unwrap()
            .extend(why.as_object().unwrap().clone());
        serde_json::from_value(fields).unwrap()
    }

    #[test]
    fn a_credit_says_why_once_and_goes_where_that_is_decided() {
        let dispute = credit(&json!({"reason": "service_dispute"}));
        let withdrawn = credit(&json!({"agreement": "a".repeat(64)}));
        assert!(dispute.valid() && withdrawn.valid());
        assert_eq!(desk_of(&dispute, true), "adjustment/confirm");
        assert_eq!(desk_of(&withdrawn, true), "withdrawal/confirm");
        assert!(json!(dispute).get("agreement").is_none());
        assert!(!credit(&json!({})).valid());
        assert!(!credit(&json!({"reason": "goodwill", "agreement": "a".repeat(64)})).valid());
    }

    #[test]
    fn only_the_reviewed_line_and_amount_with_their_receipt_is_a_credit() {
        let asked = credit(&json!({"reason": "service_dispute"}));
        let reply = json!({"account": "PAYER-FLEET", "period": "2026-11",
            "line": "PAYER-FLEET/2026-11/0a1b", "amount": "1.20", "review": "e".repeat(64),
            "currency": "EUR", "left": "1.67", "state": "credited",
            "credit": "credit/PAYER-FLEET/0a1b"});
        let accepted = |reply: Value| {
            serde_json::from_value::<CreditDecision>(reply)
                .unwrap()
                .answers(&asked)
        };
        assert!(accepted(reply.clone()));
        for (key, bad) in [
            ("line", json!("PAYER-FLEET/2026-11/ffff")),
            ("period", json!("2026-10")),
            ("review", json!("c".repeat(64))),
            ("amount", json!("1.21")),
            ("left", json!("-1.00")),
            ("credit", Value::Null),
            ("state", json!("ready")),
        ] {
            let mut other = reply.clone();
            other[key] = bad;
            assert!(!accepted(other), "{key}");
        }
    }
}
