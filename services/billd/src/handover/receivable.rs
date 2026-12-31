//! A partner invoice, or its cancellation, as the receivable the account
//! system books (`POST /v1/receivables` there): its number, the digest of the
//! file the partner has, and what is owed per VAT category and rate.

use emob_billing::PaymentDetails;
use emob_billing::invoice::Invoice;
use emob_core::Currency;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;

use super::{Answered, Due, Handover, Kind, Prepared, State, refused};
use crate::Billd;

/// The section a partner invoice's revenue is booked to.
const SECTION: &str = "roaming";

/// The section of the rounding amount (BT-114), which is no supply.
const ROUNDING: &str = "rundung";

/// What names a partner invoice at the account system.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receivable {
    /// The document's number.
    pub number: String,
    /// The contract it is owed under.
    pub contract: String,
    /// `sha256:<hex>` over the file the partner was given.
    pub digest: String,
    /// On a cancellation: the invoice it cancels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancels: Option<String>,
}

/// The reference of a document's handover.
pub(crate) fn invoice_reference(number: &str) -> String {
    format!("invoice/{number}")
}

impl Due {
    pub(crate) fn receivable(
        invoice: &Invoice,
        account: String,
        contract: String,
        file: &str,
        at: OffsetDateTime,
    ) -> Self {
        Self {
            reference: invoice_reference(&invoice.number),
            account,
            kind: if invoice.cancels.is_some() {
                Kind::Cancellation
            } else {
                Kind::Invoice
            },
            period: None,
            revision: None,
            valid_from: None,
            holder_digest: None,
            receivable: Some(Receivable {
                number: invoice.number.clone(),
                contract,
                digest: format!("sha256:{}", hex::encode(Sha256::digest(file))),
                cancels: invoice.cancels.as_ref().map(|c| c.number.clone()),
            }),
            at,
        }
    }
}

/// The request, or why the account system cannot take the document.
fn body(account: &str, owed: &Receivable, invoice: &Invoice) -> Result<Value, String> {
    if invoice.currency != Currency::EUR {
        return Err(format!(
            "the account system takes EUR only, and the invoice is in {}",
            invoice.currency
        ));
    }
    let sign = if invoice.kind.is_credit_note() {
        Decimal::NEGATIVE_ONE
    } else {
        Decimal::ONE
    };
    // No "-0.00": a zero has no sign.
    let money = |amount: Decimal| {
        let amount = amount * sign;
        format!(
            "{:.2}",
            if amount.is_zero() {
                Decimal::ZERO
            } else {
                amount
            }
        )
    };
    let mut items = Vec::with_capacity(invoice.tax.len() + 1);
    for tax in &invoice.tax {
        let category = tax.category.code();
        if !matches!(category, "S" | "Z" | "E" | "AE" | "O") {
            return Err(format!(
                "the account system takes no VAT category {category}"
            ));
        }
        items.push(json!({
            "contract": owed.contract,
            "section": SECTION,
            "category": category,
            "rate": tax.rate.unwrap_or_default().normalize().to_string(),
            "net": money(tax.taxable),
            "tax": money(tax.tax),
        }));
    }
    if !invoice.payable_rounding.is_zero() {
        items.push(json!({
            "contract": owed.contract,
            "section": ROUNDING,
            "category": "O",
            "rate": "0",
            "net": money(invoice.payable_rounding),
            "tax": "0.00",
        }));
    }
    let mut body = json!({
        "number": owed.number,
        "digest": owed.digest,
        "account": account,
        "issue_date": invoice.issued_on.to_string(),
        "due_date": invoice.due_on.unwrap_or(invoice.issued_on).max(invoice.issued_on).to_string(),
        "items": items,
        "gross": money(invoice.payable_total().amount()),
    });
    if let Some(cancels) = &owed.cancels {
        body["cancels"] = json!(cancels);
    } else if let Some(PaymentDetails::DirectDebit {
        mandate_reference, ..
    }) = &invoice.payment
    {
        body["mandate"] = json!(mandate_reference);
    }
    Ok(body)
}

pub(super) fn prepare(state: &Billd, handover: &Handover, now: OffsetDateTime) -> Prepared {
    let Some(owed) = &handover.due.receivable else {
        return refused(handover, "the handover names no invoice", now);
    };
    // Its original never got there: there is nothing to take back.
    let gone = owed.cancels.as_ref().is_some_and(|original| {
        state
            .retail
            .handovers
            .get(&invoice_reference(original))
            .is_some_and(|h| h.state == State::Superseded)
    });
    if gone {
        return Prepared::Answer(
            Box::new(Answered {
                reference: handover.due.reference.clone(),
                state: State::Superseded,
                status: None,
                reason: None,
                usage: None,
                at: now,
            }),
            None,
        );
    }
    let Some(document) = state.issued(&owed.number) else {
        return refused(handover, "the invoice is not in the books", now);
    };
    match body(&handover.due.account, owed, &document.invoice) {
        Ok(body) => Prepared::Receivable(body),
        Err(why) => refused(handover, why, now),
    }
}
