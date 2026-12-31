//! `agentd`'s journal: what was opened, how it ended, and what is still to be
//! done by a person.
//!
//! A piece of work is recorded before it starts and closed with its findings in
//! one fact, so a restart finds the open ones and runs them on. What the run did
//! step by step is in the run store; its last hash is kept here, in a journal
//! that is signed.

use std::collections::{BTreeMap, VecDeque};

use emob_service::journal::Kinded;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::finding::{Finding, Outcome, Report, Step};

/// How long a work's id is remembered: an event told again is known.
const REMEMBERED: time::Duration = time::Duration::days(7);

/// How many ended works the desk may be shown.
const SHOWN: usize = 100;

/// The subject of a review, which is about everything the agent sees.
pub const ESTATE: &str = "estate";

/// One piece of work for one agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Work {
    /// Names it, and the run that does it.
    pub id: String,
    /// The agent.
    pub agent: String,
    /// The station or invoice, or [`ESTATE`].
    pub subject: String,
    /// The event that asked for it; none for a review of `agentd`'s own.
    #[serde(default)]
    pub event: Option<String>,
    /// What the run is asked.
    pub input: serde_json::Value,
    /// When it was opened.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// A fact of `agentd`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    /// An agent has something to do.
    Opened(Work),
    /// It ended, and this is all the agent says about the subject now.
    Closed {
        /// The work.
        work: String,
        /// How it ended.
        report: Report,
        /// The run in the run store.
        run: String,
        /// The last hash of the run's chain.
        seal: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// What an agent said about a subject is no longer so.
    Cleared {
        /// The agent.
        agent: String,
        /// The subject.
        subject: String,
        /// When that was seen.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
}

impl Kinded for Event {
    fn kind(&self) -> &'static str {
        match self {
            Self::Opened(_) => "opened",
            Self::Closed { .. } => "closed",
            Self::Cleared { .. } => "cleared",
        }
    }
}

/// A work that ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Done {
    /// The agent.
    pub agent: String,
    /// The subject.
    pub subject: String,
    /// How it ended.
    pub outcome: Outcome,
    /// Why, where the outcome leaves it open.
    pub reason: Option<String>,
    /// The commands it sent.
    pub steps: Vec<Step>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// What an agent last said about a subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Last {
    /// How it ended.
    pub outcome: Outcome,
    /// Why.
    pub reason: Option<String>,
    /// The digest of what a review read.
    pub read: Option<String>,
    /// The day a review was about.
    pub on: Option<String>,
    /// When.
    pub at: OffsetDateTime,
}

/// A finding, and since when it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Standing {
    /// The agent that says so.
    pub agent: String,
    /// When it was first found.
    #[serde(with = "time::serde::rfc3339")]
    pub since: OffsetDateTime,
    /// The finding, as last updated.
    #[serde(flatten)]
    pub finding: Finding,
}

/// The state, folded.
#[derive(Debug, Clone, Default)]
pub struct State {
    /// Works that have not ended.
    pub open: BTreeMap<String, Work>,
    /// Ids of works, and when each was opened.
    seen: BTreeMap<String, OffsetDateTime>,
    /// What each agent last said, by agent and subject.
    pub last: BTreeMap<(String, String), Last>,
    /// When an agent last brought a station back.
    pub recovered: BTreeMap<String, OffsetDateTime>,
    /// What stands, by agent and subject.
    findings: BTreeMap<(String, String), Vec<Standing>>,
    /// What the agents did, the oldest first.
    pub done: VecDeque<Done>,
}

impl State {
    /// Whether a work was already opened under `id`.
    #[must_use]
    pub fn knows(&self, id: &str) -> bool {
        self.seen.contains_key(id)
    }

    /// Whether `agent` is at work on `subject`.
    #[must_use]
    pub fn busy(&self, agent: &str, subject: &str) -> bool {
        self.open
            .values()
            .any(|work| work.agent == agent && work.subject == subject)
    }

    /// What `agent` says about `subject` now.
    #[must_use]
    pub fn standing(&self, agent: &str, subject: &str) -> &[Standing] {
        self.findings
            .get(&(agent.to_owned(), subject.to_owned()))
            .map_or(&[], Vec::as_slice)
    }

    /// The subjects `agent` says something about.
    #[must_use]
    pub fn subjects(&self, agent: &str) -> Vec<String> {
        self.findings
            .keys()
            .filter(|(by, _)| by == agent)
            .map(|(_, subject)| subject.clone())
            .collect()
    }

    /// Everything that stands.
    pub fn findings(&self) -> impl Iterator<Item = &Standing> {
        self.findings.values().flatten()
    }

    /// Fold one fact in.
    pub fn apply(&mut self, event: Event) {
        match event {
            Event::Opened(work) => {
                let at = work.at;
                self.seen.retain(|_, seen| at - *seen < REMEMBERED);
                self.seen.insert(work.id.clone(), at);
                self.open.insert(work.id.clone(), work);
            }
            Event::Closed {
                work, report, at, ..
            } => {
                let Some(work) = self.open.remove(&work) else {
                    return;
                };
                self.closed(work, report, at);
            }
            Event::Cleared { agent, subject, .. } => {
                self.findings.remove(&(agent, subject));
            }
        }
    }

    fn closed(&mut self, work: Work, report: Report, at: OffsetDateTime) {
        let key = (work.agent.clone(), work.subject.clone());
        if report.outcome == Outcome::Recovered {
            self.recovered.insert(work.subject.clone(), at);
        }
        self.last.insert(
            key.clone(),
            Last {
                outcome: report.outcome,
                reason: report.reason.clone(),
                read: report.read,
                on: work.input["on"].as_str().map(str::to_owned),
                at,
            },
        );
        // A run that failed or waited says nothing new about the subject.
        if !matches!(report.outcome, Outcome::Failed | Outcome::Left) {
            let before = self.findings.remove(&key).unwrap_or_default();
            let now: Vec<Standing> = report
                .findings
                .into_iter()
                .map(|finding| Standing {
                    agent: work.agent.clone(),
                    since: before
                        .iter()
                        .find(|standing| standing.finding.key == finding.key)
                        .map_or(at, |standing| standing.since),
                    finding,
                })
                .collect();
            if !now.is_empty() {
                self.findings.insert(key, now);
            }
        }
        let acted = report.steps.iter().any(|step| step.answer != "refused");
        if acted || report.outcome == Outcome::HandedOver {
            if self.done.len() >= SHOWN {
                self.done.pop_front();
            }
            self.done.push_back(Done {
                agent: work.agent,
                subject: work.subject,
                outcome: report.outcome,
                reason: report.reason,
                steps: report.steps,
                at,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::{Kind, Words};
    use time::macros::datetime;

    const AT: OffsetDateTime = datetime!(2026-11-03 10:00 UTC);

    fn work(id: &str, at: OffsetDateTime) -> Event {
        Event::Opened(Work {
            id: id.into(),
            agent: "evidence_triage".into(),
            subject: ESTATE.into(),
            event: None,
            input: serde_json::json!({}),
            at,
        })
    }

    fn finding(key: &str, covers: usize) -> Finding {
        Finding {
            key: key.into(),
            kind: Kind::Evidence,
            subject: key.into(),
            headline: Words::new("x", "x"),
            next: None,
            cite: None,
            why: None,
            fault: None,
            evidence: Vec::new(),
            covers,
            energy: None,
            tried: Vec::new(),
        }
    }

    fn close(id: &str, report: Report, at: OffsetDateTime) -> Event {
        Event::Closed {
            work: id.into(),
            report,
            run: "r".into(),
            seal: "s".into(),
            at,
        }
    }

    // 071-agents-do-the-work/SR-501
    #[test]
    fn sr_501_the_same_finding_is_updated_keeps_its_first_day_and_closes_when_gone() {
        let mut state = State::default();
        let later = AT + time::Duration::HOUR;
        let say = |findings| Report::reviewed(findings, "d".into());
        for (id, at, findings) in [
            ("1", AT, vec![finding("M1", 3), finding("M2", 1)]),
            ("2", later, vec![finding("M1", 5)]),
        ] {
            state.apply(work(id, at));
            state.apply(close(id, say(findings), at));
        }
        let standing: Vec<_> = state.findings().collect();
        assert_eq!(standing.len(), 1, "M2 is gone, M1 is one entry");
        assert_eq!((standing[0].since, standing[0].finding.covers), (AT, 5));
        // A run that failed takes nothing back.
        state.apply(work("3", later));
        state.apply(close(
            "3",
            Report::of(Outcome::Failed, None, Vec::new()),
            later,
        ));
        assert_eq!(state.findings().count(), 1);
        state.apply(work("4", later));
        state.apply(close("4", say(Vec::new()), later));
        assert_eq!(state.findings().count(), 0);
    }

    // 071-agents-do-the-work/SR-493
    #[test]
    fn sr_493_an_id_is_known_for_a_week() {
        let mut state = State::default();
        state.apply(work("1", AT));
        assert!(state.knows("1") && state.busy("evidence_triage", ESTATE));
        state.apply(work("2", AT + time::Duration::days(8)));
        assert!(!state.knows("1") && state.knows("2"));
    }
}
