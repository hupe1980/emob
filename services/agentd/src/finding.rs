//! What an agent says: findings a person acts on, and what it did itself.

use agentplane::prelude::*;
use emob_core::Energy;
use emob_eichrecht::FindingKind;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

/// A sentence in the desk's two languages.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Words {
    /// German.
    pub de: String,
    /// English.
    pub en: String,
}

impl Words {
    /// The two sentences.
    pub fn new(de: impl Into<String>, en: impl Into<String>) -> Self {
        Self {
            de: de.into(),
            en: en.into(),
        }
    }
}

/// What a finding is about, and so where the desk opens it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A station an agent could not bring back.
    Station,
    /// Refused sessions with one cause; the evidence is their positions.
    Evidence,
    /// A tariff that is unlawful at some points.
    Tariff,
    /// A duty some points fail, or will.
    Duty,
    /// What the estate does not state: a question to the operator.
    Unstated,
    /// An invoice whose correction could not be prepared.
    Invoice,
}

/// One thing a person has to do something about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// The same finding again has the same key: it is one entry, updated.
    pub key: String,
    /// What it is about.
    pub kind: Kind,
    /// The station, meter, tariff, duty or invoice.
    pub subject: String,
    /// What was found.
    pub headline: Words,
    /// What fixes it; none where `why` says so.
    #[serde(default)]
    pub next: Option<Words>,
    /// The rule it rests on, in brackets.
    #[serde(default)]
    pub cite: Option<String>,
    /// The cause of refused sessions, which the desk words.
    #[serde(default)]
    pub why: Option<FindingKind>,
    /// The error code of a station's fault.
    #[serde(default)]
    pub fault: Option<String>,
    /// The stations, points or sessions behind it, [`SHOWN`] at most.
    pub evidence: Vec<String>,
    /// How many there are.
    pub covers: usize,
    /// The energy that cannot be billed.
    #[serde(default)]
    pub energy: Option<Energy>,
    /// What the agent tried first.
    #[serde(default)]
    pub tried: Vec<Step>,
}

/// The most a finding lists as evidence; `covers` counts the rest.
pub const SHOWN: usize = 12;

/// The costliest first: by energy, then by how many it covers; questions last.
pub(crate) fn costliest(a: &Finding, b: &Finding) -> core::cmp::Ordering {
    let asks = |finding: &Finding| finding.kind == Kind::Unstated;
    asks(a)
        .cmp(&asks(b))
        .then(
            b.energy
                .partial_cmp(&a.energy)
                .unwrap_or(core::cmp::Ordering::Equal),
        )
        .then(b.covers.cmp(&a.covers))
}

/// Put the findings of one report in order.
pub fn rank(findings: &mut [Finding]) {
    findings.sort_by(|a, b| costliest(a, b).then_with(|| a.key.cmp(&b.key)));
}

/// One command an agent sent, and its answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    /// `reset`, `unlock_connector`, `trigger_message` or `propose_cancellation`.
    pub tool: String,
    /// What the service answered: `accepted`, `rejected`, `scheduled`,
    /// `not_supported`, `unknown`, `refused` or `prepared`.
    pub answer: String,
    /// Why, on `refused`.
    #[serde(default)]
    pub reason: Option<String>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// How a piece of work ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// The station was faulted, the agent acted, and it is well again.
    Recovered,
    /// There was nothing to do.
    Healthy,
    /// Left as it is for now, for the reason given; looked at again later.
    Left,
    /// A person has to go on.
    HandedOver,
    /// The case is prepared; a person confirms it.
    Prepared,
    /// A review ran; its findings are beside it.
    Reviewed,
    /// The agent could not do its work.
    Failed,
}

/// What a run answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// How it ended.
    pub outcome: Outcome,
    /// Why, in one word, where the outcome leaves it open.
    #[serde(default)]
    pub reason: Option<String>,
    /// The commands it sent.
    #[serde(default)]
    pub steps: Vec<Step>,
    /// All it has to say about its subject: what it no longer says is closed.
    #[serde(default)]
    pub findings: Vec<Finding>,
    /// The digest of what a review read.
    #[serde(default)]
    pub read: Option<String>,
}

impl Report {
    /// A report without findings.
    #[must_use]
    pub fn of(outcome: Outcome, reason: Option<&str>, steps: Vec<Step>) -> Self {
        Self {
            outcome,
            reason: reason.map(str::to_owned),
            steps,
            findings: Vec::new(),
            read: None,
        }
    }

    /// The report of a review.
    #[must_use]
    pub fn reviewed(mut findings: Vec<Finding>, read: String) -> Self {
        rank(&mut findings);
        Self {
            outcome: Outcome::Reviewed,
            reason: None,
            steps: Vec::new(),
            findings,
            read: Some(read),
        }
    }

    /// The answer of a run.
    ///
    /// # Errors
    ///
    /// Never for this type: every field is JSON.
    pub fn done(self) -> Result<agentplane::prelude::Outcome, SkillError> {
        let value =
            serde_json::to_value(self).map_err(|error| SkillError::Other(error.to_string()))?;
        Ok(agentplane::prelude::Outcome::done(Tainted::trusted(value)))
    }
}
