//! `invoice_correction`: prepares the cancellation of an invoice whose records
//! were corrected. `billd` computes and keeps the proposal; a person confirms it,
//! and no agent's token opens that route.

use agentplane::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Hands, asked};
use crate::finding::{Finding, Kind, Outcome, Report, Words};

/// What a run is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    /// The invoice.
    pub invoice: String,
    /// How many of its records were corrected.
    pub corrections: usize,
}

/// One invoice with corrected records, as `billd` lists it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Item {
    /// The invoice.
    pub number: String,
    /// How many of its records were corrected.
    pub corrections: usize,
    /// Who prepared its cancellation.
    pub prepared_by: Option<String>,
}

/// The answer of `billd/cancellations`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Items {
    /// The invoices.
    pub items: Vec<Item>,
}

/// The specialist.
#[derive(Debug)]
pub struct InvoiceCorrection(pub Hands);

/// The reason the document states, in the language of the invoice.
fn reason(corrections: usize) -> String {
    if corrections == 1 {
        "Ein abgerechneter Ladevorgang wurde berichtigt.".to_owned()
    } else {
        format!("{corrections} abgerechnete Ladevorgänge wurden berichtigt.")
    }
}

#[async_trait]
impl Skill for InvoiceCorrection {
    fn descriptor(&self) -> SkillDescriptor {
        self.0.descriptor()
    }

    async fn invoke(
        &self,
        cx: &mut StepCtx<'_>,
        input: Tainted<Value>,
    ) -> Result<agentplane::prelude::Outcome, SkillError> {
        let case: Case = asked(&input)?;
        let mut steps = Vec::new();
        // First with an invoice in its place, then, where nothing is left to
        // bill, the cancellation alone.
        for reissue in [true, false] {
            let step = self
                .0
                .command(
                    cx,
                    "billd/propose_cancellation",
                    json!({
                        "invoice": case.invoice,
                        "reason": reason(case.corrections),
                        "reissue": reissue,
                    }),
                )
                .await?;
            let refused = step.reason.clone();
            steps.push(step);
            match refused.as_deref() {
                None => return Report::of(Outcome::Prepared, None, steps).done(),
                Some("not_billable") if reissue => {}
                // Somebody was faster: nothing is left to prepare.
                Some(
                    why @ ("not_found" | "already_cancelled" | "already_proposed" | "dismissed"
                    | "is_a_cancellation"),
                ) => return Report::of(Outcome::Healthy, Some(why), steps).done(),
                Some("paused") => {
                    return Report::of(Outcome::Left, refused.as_deref(), steps).done();
                }
                Some(why) => return refusal(&case, why, steps).done(),
            }
        }
        refusal(&case, "not_billable", steps).done()
    }
}

fn refusal(case: &Case, why: &str, steps: Vec<crate::finding::Step>) -> Report {
    let mut report = Report::of(Outcome::HandedOver, Some(why), steps.clone());
    report.findings.push(Finding {
        key: case.invoice.clone(),
        kind: Kind::Invoice,
        subject: case.invoice.clone(),
        headline: Words::new(
            format!("Rechnung {}: Stornierung nicht vorbereitet", case.invoice),
            format!("Invoice {}: the cancellation is not prepared", case.invoice),
        ),
        next: Some(Words::new(
            "Die Rechnung öffnen und die Berichtigung von Hand entscheiden.",
            "Open the invoice and decide on the correction by hand.",
        )),
        cite: None,
        why: None,
        fault: None,
        evidence: vec![case.invoice.clone()],
        covers: case.corrections,
        energy: None,
        tried: steps,
    });
    report
}
