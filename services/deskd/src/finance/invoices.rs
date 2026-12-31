//! The partner invoices `billd` issued, and cancelling one: a preview, then a
//! confirmation that holds only for that preview. `billd` decides.

use std::sync::Arc;

use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::api::{
    Answer, Body, Code, Finance, FinanceWriter, Params, Problem, Text, at, valid_reference,
};
use crate::fetch::Why;
use crate::model::{Page, Submission};
use crate::signin::Desk;
use crate::station::segment;

pub(super) fn routes() -> Router<Arc<crate::Page>> {
    Router::new()
        .route("/invoices", get(list))
        .route("/invoices/{number}", get(one))
        .route("/invoices/preview", post(preview))
        .route("/invoices/confirm", post(confirm))
        .route("/invoices/dismiss", post(dismiss))
}

/// One document.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct InvoiceRow {
    /// Its number.
    pub number: String,
    /// `invoice` or `cancellation`.
    pub kind: String,
    /// Whose it is.
    pub partner: String,
    /// `YYYY-MM`.
    pub period: String,
    /// `YYYY-MM-DD`.
    pub issued_on: String,
    /// `YYYY-MM-DD`.
    pub due_on: Option<String>,
    /// The gross total; negative on a cancellation.
    pub total: String,
    /// ISO 4217.
    pub currency: String,
    /// Where it stands with its recipient.
    pub submission: Submission,
    /// The invoice it cancels.
    pub cancels: Option<String>,
    /// The cancelled invoice it stands in place of.
    pub replaces: Option<String>,
    /// The document that cancelled it.
    pub cancelled_by: Option<String>,
    /// The invoice issued in its place.
    pub replaced_by: Option<String>,
    /// A cancellation of it is proposed.
    pub proposed: bool,
}

/// Where a document stands with the account system.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Collection {
    /// A handover's state, `no_account` or `not_due`.
    pub state: String,
    /// Why it waits or was refused.
    pub reason: Option<String>,
}

/// A billed record and the one that corrects it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Correction {
    /// The record billed.
    pub record: String,
    /// The one that corrects it.
    pub by: String,
}

/// What an agent prepared.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Prepared {
    /// `agent:<name>`.
    pub by: String,
    /// The agent's case.
    pub case: String,
    /// The reason it offers.
    pub reason: String,
    /// Whether it proposes a new invoice.
    pub reissue: bool,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
}

/// A standing proposal to cancel an invoice.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Proposal {
    /// Its id.
    #[serde(rename = "proposal")]
    pub id: String,
    /// The records corrected since.
    pub corrections: Vec<Correction>,
    /// What an agent prepared.
    pub prepared: Option<Prepared>,
}

/// `GET /api/invoices/{number}`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct InvoiceView {
    /// What the list says of it.
    #[serde(flatten)]
    pub row: InvoiceRow,
    /// Net.
    pub net: String,
    /// VAT.
    pub tax: String,
    /// How many sessions.
    pub sessions: u64,
    /// What it says beside its lines.
    pub notes: Vec<String>,
    /// The page its recipient reads.
    pub page: Option<String>,
    /// Nothing without an account system.
    pub collection: Option<Collection>,
    /// It can still be cancelled.
    pub cancellable: bool,
    /// The proposal that stands.
    pub proposal: Option<Proposal>,
}

/// Net, tax and total as money the partner owes.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Sums {
    /// Net.
    pub net: String,
    /// VAT.
    pub tax: String,
    /// Gross.
    pub total: String,
    /// How many sessions.
    pub sessions: i64,
}

/// A session whose net changes.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Change {
    /// The record billed.
    pub record: String,
    /// The one that corrects it.
    pub by: Option<String>,
    /// Its net on the original.
    pub before: String,
    /// Its net on the new invoice; nothing where that does not bill it.
    pub after: Option<String>,
}

/// `POST /api/invoices/preview`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct CancellationPreview {
    /// What the confirmation has to carry.
    pub review: String,
    /// The invoice.
    pub number: String,
    /// Whose it is.
    pub partner: String,
    /// ISO 4217.
    pub currency: String,
    /// A new invoice is issued.
    pub reissue: bool,
    /// The date of both documents.
    pub issued_on: String,
    /// What was invoiced.
    pub original: Sums,
    /// What the cancellation takes back.
    pub cancellation: Sums,
    /// The new invoice.
    pub invoice: Option<Sums>,
    /// What the partner owes more, or less.
    pub difference: Sums,
    /// The sessions that change.
    pub changes: Vec<Change>,
    /// How many more change.
    pub changes_omitted: u64,
    /// What else differs on the new invoice.
    pub terms: Vec<String>,
}

/// `POST /api/invoices/confirm`.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct Cancelled {
    /// The invoice.
    pub number: String,
    /// The cancellation's number.
    pub cancellation: String,
    /// The new invoice's number.
    pub invoice: Option<String>,
}

#[derive(Deserialize)]
struct From {
    after: Option<u64>,
}

/// A number as the series writes one.
fn valid(number: &str) -> bool {
    !number.is_empty() && number.len() <= 64 && number.bytes().all(|b| b.is_ascii_graphic())
}

async fn list(desk: Desk, _: Finance, Params(from): Params<From>) -> Answer<Page<InvoiceRow>> {
    let query = from
        .after
        .map_or_else(String::new, |after| format!("&after={after}"));
    let url = at(&desk.billd, &format!("/v1/billd/invoices?limit=50{query}"));
    match desk.reader.fetch::<Page<InvoiceRow>>(&url).await {
        Ok(list) if list.items.len() <= 50 => Ok(Json(list)),
        Ok(_) => Err(Problem::unavailable("billd")),
        Err(why) => Err(Problem::asked("billd", why)),
    }
}

/// Only a page on the web is a link.
fn linked(page: Option<String>) -> Option<String> {
    page.filter(|url| url.starts_with("https://") || url.starts_with("http://"))
}

async fn one(
    desk: Desk,
    _: Finance,
    axum::extract::Path(number): axum::extract::Path<String>,
) -> Answer<InvoiceView> {
    if !valid(&number) {
        return Err(Problem::not_found());
    }
    let url = at(
        &desk.billd,
        &format!("/v1/billd/invoices/{}", segment(&number)),
    );
    match desk.reader.fetch::<InvoiceView>(&url).await {
        Ok(view) if view.row.number == number => Ok(Json(InvoiceView {
            page: linked(view.page.clone()),
            ..view
        })),
        Ok(_) => Err(Problem::unavailable("billd")),
        Err(why) => Err(Problem::asked("billd", why)),
    }
}

/// What a clerk asks for; `review` only when it is confirmed.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Asked {
    #[serde(skip_serializing)]
    number: String,
    reason: String,
    reissue: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    review: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Dismissed {
    #[serde(skip_serializing)]
    number: String,
    proposal: String,
}

/// `billd`'s refusal, in the desk's words.
fn refused(status: u16, body: &Value) -> Problem {
    let reason = body["reason"].as_str().unwrap_or_default();
    let say = |de: String, en: String| Problem::refused("billd", None, Text { de, en });
    match (status, body["code"].as_str()) {
        (401 | 403, _) => Problem::asked("billd", Why::Refused),
        (_, Some("invalid")) => say(
            "Der Grund hat 1 bis 500 Zeichen und keinen Zeilenumbruch.".to_owned(),
            "A reason has 1 to 500 characters and no line break.".to_owned(),
        )
        .at("reason"),
        (_, Some("already_cancelled")) => say(
            "Die Rechnung ist bereits storniert.".to_owned(),
            "The invoice is already cancelled.".to_owned(),
        ),
        (_, Some("is_a_cancellation")) => say(
            "Eine Stornorechnung wird nicht storniert.".to_owned(),
            "A cancellation is not cancelled.".to_owned(),
        ),
        (_, Some("not_billable")) => say(
            format!("Die Dokumente lassen sich so nicht erstellen: {reason}"),
            format!("The documents cannot be made like this: {reason}"),
        ),
        _ => Problem::asked("billd", Why::Status(status)),
    }
}

/// `POST` one step of a cancellation.
async fn step(desk: &Desk, number: &str, step: &str, body: &Value) -> Result<Value, Problem> {
    if !valid(number) {
        return Err(Problem::invalid());
    }
    let path = format!("/v1/billd/invoices/{}/cancellation/{step}", segment(number));
    let url = at(&desk.billd, &path);
    match desk.reader.write(reqwest::Method::POST, &url, body).await {
        Ok((200 | 204, answer)) => Ok(answer),
        Ok((status, answer)) => Err(refused(status, &answer)),
        Err(why) => Err(Problem::asked("billd", why)),
    }
}

/// The answer as `T`, when it is about what was asked.
fn read<T: DeserializeOwned>(answer: Value, about: impl Fn(&T) -> bool) -> Result<T, Problem> {
    serde_json::from_value(answer)
        .ok()
        .filter(about)
        .ok_or_else(|| Problem::unavailable("billd"))
}

/// A confirmation that got no clear answer may have taken effect.
fn unsure(problem: Problem) -> Problem {
    if problem.code == Code::Unavailable {
        Problem::confirmed("billd", Why::NoAnswer)
    } else {
        problem
    }
}

async fn preview(
    desk: Desk,
    _: FinanceWriter,
    Body(asked): Body<Asked>,
) -> Answer<CancellationPreview> {
    if asked.review.is_some() {
        return Err(Problem::invalid());
    }
    let answer = step(&desk, &asked.number, "preview", &json!(asked)).await?;
    read(answer, |preview: &CancellationPreview| {
        preview.number == asked.number
            && preview.reissue == asked.reissue
            && preview.reissue == preview.invoice.is_some()
            && valid_reference(&preview.review)
    })
    .map(Json)
}

async fn confirm(desk: Desk, _: FinanceWriter, Body(asked): Body<Asked>) -> Answer<Cancelled> {
    if !asked.review.as_deref().is_some_and(valid_reference) {
        return Err(Problem::invalid());
    }
    step(&desk, &asked.number, "confirm", &json!(asked))
        .await
        .and_then(|answer| {
            read(answer, |done: &Cancelled| {
                done.number == asked.number && done.invoice.is_some() == asked.reissue
            })
        })
        .map(Json)
        .map_err(unsure)
}

async fn dismiss(
    desk: Desk,
    _: FinanceWriter,
    Body(asked): Body<Dismissed>,
) -> Result<StatusCode, Problem> {
    if !valid_reference(&asked.proposal) {
        return Err(Problem::invalid());
    }
    step(&desk, &asked.number, "dismiss", &json!(asked))
        .await
        .map(|_| StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_of_billd_is_said_in_the_desks_words() {
        let of =
            |status, code: &str| refused(status, &json!({"code": code, "reason": "why it is so"}));
        assert_eq!(of(409, "changed").code, Code::Conflict);
        assert_eq!(of(404, "not_found").code, Code::NotFound);
        assert_eq!(of(503, "unavailable").code, Code::Unavailable);
        assert_eq!(unsure(of(503, "unavailable")).code, Code::Unconfirmed);
        assert_eq!(unsure(of(409, "changed")).code, Code::Conflict);
        assert_eq!(of(403, "").code, Code::Denied);
        assert_eq!(of(400, "invalid").field.as_deref(), Some("reason"));
        let unbillable = of(422, "not_billable").reason.unwrap();
        assert!(unbillable.de.ends_with("why it is so"));
        for code in ["already_cancelled", "is_a_cancellation"] {
            assert_eq!(of(409, code).code, Code::Refused, "{code}");
        }
    }

    #[test]
    fn a_number_is_one_path_segment_and_a_page_is_on_the_web() {
        assert!(valid("R-2026-0001") && valid("2026/0001"));
        for number in ["", "a b", "ä", &"1".repeat(65)] {
            assert!(!valid(number), "{number:?}");
        }
        assert_eq!(linked(Some("javascript:alert(1)".to_owned())), None);
        assert!(linked(Some("https://bills.example/i/x".to_owned())).is_some());
    }
}
