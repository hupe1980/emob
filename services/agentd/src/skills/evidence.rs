//! `evidence_triage`: which meter and which cause are behind the refused
//! sessions.
//!
//! Groups the refusals `csmsd` recorded by meter and by the finding that
//! decided, costliest first, so that four hundred sessions of one broken meter
//! are one entry. It derives no cause of its own.

use std::collections::BTreeMap;

use agentplane::prelude::*;
use emob_core::Energy;
use emob_eichrecht::FindingKind;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Hands;
use crate::finding::{Finding, Kind, Report, SHOWN, Words};

/// One refused session, as `csmsd` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Refusal {
    /// Its position, under which the desk shows it.
    pub position: u64,
    /// The station.
    pub station: String,
    /// The meter its records name.
    pub meter: Option<String>,
    /// What was drawn, when the readings add up.
    pub energy: Option<Energy>,
    /// The kind of the deciding finding; none when no evidence decided.
    pub kind: Option<FindingKind>,
    /// Why, the deciding reason first.
    pub reasons: Vec<String>,
}

/// The answer of `csmsd/refusals`: the last seven days.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Refusals {
    /// The sessions, the newest first.
    pub refusals: Vec<Refusal>,
}

/// The specialist.
#[derive(Debug)]
pub struct EvidenceTriage(pub Hands);

#[async_trait]
impl Skill for EvidenceTriage {
    fn descriptor(&self) -> SkillDescriptor {
        self.0.descriptor()
    }

    async fn invoke(
        &self,
        cx: &mut StepCtx<'_>,
        _input: Tainted<Value>,
    ) -> Result<Outcome, SkillError> {
        let (read, digest) = self.0.read(cx, "csmsd/refusals", json!({})).await?;
        Report::reviewed(triage(&read), digest).done()
    }
}

#[derive(Default)]
struct Bucket {
    energy: Energy,
    known: bool,
    positions: Vec<u64>,
}

/// Group the refusals by meter, or station where none is named, and by cause.
///
/// Only the first finding counts, the one that decided: otherwise a session
/// with a shared fault and another of its own would look like a second fault.
#[must_use]
pub fn triage(read: &Refusals) -> Vec<Finding> {
    let mut buckets: BTreeMap<(String, Option<FindingKind>, String), Bucket> = BTreeMap::new();
    for refusal in &read.refusals {
        // Without a typed finding the reason itself is the cause.
        let cause = match (refusal.kind, refusal.reasons.first()) {
            (Some(_), _) => String::new(),
            (None, Some(reason)) => reason.clone(),
            (None, None) => continue,
        };
        let source = refusal.meter.as_ref().unwrap_or(&refusal.station);
        let bucket = buckets
            .entry((source.clone(), refusal.kind, cause))
            .or_default();
        bucket.energy += refusal.energy.unwrap_or_default();
        bucket.known |= refusal.energy.is_some();
        bucket.positions.push(refusal.position);
    }
    buckets
        .into_iter()
        .map(|((source, kind, cause), bucket)| {
            let n = bucket.positions.len();
            let headline = if n == 1 {
                Words::new(
                    format!("{source}: 1 Ladevorgang nicht abrechenbar"),
                    format!("{source}: 1 session cannot be billed"),
                )
            } else {
                Words::new(
                    format!("{source}: {n} Ladevorgänge nicht abrechenbar"),
                    format!("{source}: {n} sessions cannot be billed"),
                )
            };
            Finding {
                key: format!(
                    "{source}|{}",
                    kind.map_or(cause.clone(), |k| format!("{k:?}"))
                ),
                kind: Kind::Evidence,
                subject: source,
                headline,
                // The desk has one wording for each kind; a reason without a
                // kind is the station's or the tariff's and is quoted.
                next: kind.is_none().then(|| Words::new(cause.clone(), cause)),
                cite: kind.map(|kind| kind.citation().to_owned()),
                why: kind,
                fault: None,
                evidence: bucket
                    .positions
                    .iter()
                    .take(SHOWN)
                    .map(u64::to_string)
                    .collect(),
                covers: n,
                energy: bucket.known.then_some(bucket.energy),
                tried: Vec::new(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::Decimal;

    fn kwh(s: &str) -> Energy {
        Energy::from_kwh(s.parse::<Decimal>().unwrap()).unwrap()
    }

    fn refusal(position: u64, meter: Option<&str>, energy: &str, kind: FindingKind) -> Refusal {
        Refusal {
            position,
            station: "CP-1".into(),
            meter: meter.map(str::to_owned),
            energy: Some(kwh(energy)),
            kind: Some(kind),
            reasons: vec!["the chain's sentence".into()],
        }
    }

    // 071-agents-do-the-work/SR-501
    #[test]
    fn sr_501_four_hundred_refused_sessions_are_two_causes_the_costly_one_first() {
        let mut refusals: Vec<Refusal> = (0..20)
            .map(|n| refusal(n, Some("BQ2"), "1", FindingKind::Sequence))
            .collect();
        refusals.extend((20..400).map(|n| refusal(n, Some("BQ1"), "10", FindingKind::MeterState)));
        let mut findings = triage(&Refusals { refusals });
        crate::finding::rank(&mut findings);
        assert_eq!(findings.len(), 2);
        assert_eq!(
            (findings[0].subject.as_str(), findings[0].covers),
            ("BQ1", 380)
        );
        assert_eq!(findings[0].energy, Some(kwh("3800")));
        assert_eq!(findings[0].evidence.len(), SHOWN);
        assert_eq!(findings[0].cite.as_deref(), Some("[OCMF Tab. 7, EF]"));
        assert_eq!(findings[1].covers, 20);
    }

    #[test]
    fn one_meter_with_two_causes_is_two_findings_and_an_unnamed_meter_is_its_station() {
        let findings = triage(&Refusals {
            refusals: vec![
                refusal(1, Some("M1"), "5", FindingKind::MeterState),
                refusal(2, Some("M1"), "5", FindingKind::Sequence),
                refusal(3, None, "2", FindingKind::NoKey),
            ],
        });
        assert_eq!(findings.len(), 3);
        assert!(findings.iter().any(|f| f.subject == "CP-1"));
    }

    #[test]
    fn a_refusal_without_a_typed_finding_quotes_its_reason_and_without_one_is_none() {
        let bare = |reasons: Vec<String>| Refusal {
            kind: None,
            energy: None,
            reasons,
            ..refusal(1, None, "0", FindingKind::NoKey)
        };
        let findings = triage(&Refusals {
            refusals: vec![bare(vec!["no tariff".into()]), bare(Vec::new())],
        });
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].next.as_ref().unwrap().de, "no tariff");
        assert_eq!(findings[0].energy, None);
    }
}
