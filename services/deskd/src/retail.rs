//! Review and close one billing account's month with `billd`'s figures.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
pub(crate) use emob_service::estate::valid_account_id as valid_account;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Page;
use crate::api::{Answer, Body, Operator, Problem, Reader, Writer, at, valid_reference};
use crate::fetch::Why;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/accounts", get(accounts))
        .route("/months/review", post(review))
        .route("/months/lookup", post(lookup))
        .route("/months/close", post(close))
}

/// Who a billing account is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum AccountKind {
    /// A person.
    Private,
    /// A business and its vehicles.
    Fleet,
}

/// A billing account to choose.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct AccountChoice {
    /// Its reference.
    pub id: String,
    /// Who it is for.
    pub kind: AccountKind,
}

/// `GET /api/accounts`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct AccountList {
    /// The accounts.
    pub accounts: Vec<AccountChoice>,
}

async fn accounts(State(desk): State<Arc<Page>>) -> Answer<AccountList> {
    let mut list: AccountList = desk
        .reader
        .fetch(&at(&desk.empd, "/v1/empd/contracts/options"))
        .await
        .map_err(|why| Problem::read("empd", why))?;
    list.accounts.retain(|account| valid_account(&account.id));
    Ok(Json(list))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    account: String,
    period: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<String>,
}

/// `YYYY-MM`.
pub(crate) fn valid_period(value: &str) -> bool {
    value.len() == 7 && value.parse::<emob_session::reliability::Month>().is_ok()
}

/// Where a month stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum MonthState {
    /// It can be closed.
    Ready,
    /// Something holds it.
    Held,
    /// It is closed.
    Closed,
}

/// `POST /api/months/{review,lookup,close}`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct MonthView {
    /// Who pays.
    pub account: String,
    /// `YYYY-MM`, in UTC.
    pub period: String,
    /// Where it stands.
    pub state: MonthState,
    /// The reference to close with.
    pub review: Option<String>,
    /// 1 for the first close, one more for each re-close.
    pub revision: Option<u32>,
    /// The currency.
    pub currency: String,
    /// The sum of the nets.
    pub net: String,
    /// The VAT.
    pub tax: String,
    /// Net and VAT.
    pub gross: String,
    /// The rounding of the total.
    pub rounding: String,
    /// What is to be paid.
    pub payable: String,
    /// What is billed.
    pub lines: Vec<MonthLine>,
    /// What holds the month.
    pub withheld: Vec<Unbilled>,
    /// Partner records not billed this month (spec 043).
    #[serde(default)]
    pub set_aside: Vec<Unbilled>,
}

/// What a line bills.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    /// The monthly fee.
    Monthly,
    /// A session.
    Session,
}

/// One line of the month.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct MonthLine {
    /// What it bills.
    pub kind: LineKind,
    /// The agreement.
    pub agreement: String,
    /// The session or the month it comes from.
    pub source: String,
    /// The terms' reference.
    pub offer: String,
    /// Net.
    pub net: String,
    /// VAT.
    pub tax: String,
    /// Gross.
    pub gross: String,
    /// At a partner CPO's point: that CPO.
    #[serde(default)]
    pub cpo: Option<String>,
    /// Its own record's net.
    #[serde(default)]
    pub cpo_net: Option<String>,
    /// Its own record's gross.
    #[serde(default)]
    pub cpo_gross: Option<String>,
}

/// Something that is not billed, and the code of why.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Unbilled {
    /// The session.
    pub source: String,
    /// `billd`'s code.
    pub reason: String,
}

async fn month(
    desk: &Page,
    operator: &Operator,
    action: &str,
    asked: &Asked,
) -> Result<MonthView, Why> {
    let url = at(&desk.billd, &format!("/v1/billd/retail/{action}"));
    let month: MonthView = desk
        .reader
        .operator_action(&url, &operator.token, &json!(asked))
        .await?;
    let answers = month.account == asked.account
        && month.period == asked.period
        && (month.state != MonthState::Ready
            || month.review.as_deref().is_some_and(valid_reference));
    if answers {
        Ok(month)
    } else {
        Err(Why::Unreadable)
    }
}

fn valid(asked: &Asked, close: bool) -> Result<(), Problem> {
    if valid_account(&asked.account)
        && valid_period(&asked.period)
        && close == asked.review.is_some()
        && asked.review.as_deref().is_none_or(valid_reference)
    {
        Ok(())
    } else {
        Err(Problem::invalid())
    }
}

async fn review(
    State(desk): State<Arc<Page>>,
    Reader(operator): Reader,
    Body(asked): Body<Asked>,
) -> Answer<MonthView> {
    valid(&asked, false)?;
    month(&desk, &operator, "review", &asked)
        .await
        .map(Json)
        .map_err(|why| Problem::asked("billd", why))
}

async fn lookup(
    State(desk): State<Arc<Page>>,
    Reader(operator): Reader,
    Body(asked): Body<Asked>,
) -> Answer<MonthView> {
    valid(&asked, false)?;
    month(&desk, &operator, "lookup", &asked)
        .await
        .map(Json)
        .map_err(|why| Problem::asked("billd", why))
}

async fn close(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Asked>,
) -> Answer<MonthView> {
    valid(&asked, true)?;
    month(&desk, &operator, "close", &asked)
        .await
        .map(Json)
        .map_err(|why| Problem::confirmed("billd", why))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_period_is_a_calendar_month() {
        for ok in ["2026-01", "2026-12"] {
            assert!(valid_period(ok), "{ok}");
        }
        for no in [
            "2026-13",
            "2026-00",
            "2026-1",
            "26-01",
            "2026-11-01",
            "",
            "2026/11",
        ] {
            assert!(!valid_period(no), "{no}");
        }
    }

    #[test]
    fn a_close_carries_its_review_and_a_read_does_not() {
        let asked = |review: Option<String>| Asked {
            account: "PAYER-1".into(),
            period: "2026-11".into(),
            review,
        };
        assert!(valid(&asked(None), false).is_ok() && valid(&asked(None), true).is_err());
        let reviewed = asked(Some("a".repeat(64)));
        assert!(valid(&reviewed, true).is_ok() && valid(&reviewed, false).is_err());
        assert!(valid(&asked(Some("a".into())), true).is_err());
    }
}
