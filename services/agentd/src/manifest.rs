//! The manifests: one file for each specialist, checked before anything listens.
//!
//! `agents/<name>.yaml` says what an agent is called on the desk, which events
//! wake it, which tools it may call and how much it may do. The estate may name
//! a file of its own; the services hold every call to the same file.

use std::path::Path;

use agentplane::manifest::Manifest;
use emob_service::agent::manifest;

use crate::finding::Words;
use crate::skills;

/// Where a manifest's title and purpose for the desk are.
const TITLE: &str = "emob.de/title";
const PURPOSE: &str = "emob.de/purpose";
/// Where its events are: types, separated by commas.
const EVENTS: &str = "emob.de/events";

/// An agent emob brings, and what its code needs.
#[derive(Debug)]
pub struct Shipped {
    /// Its name in the estate and in every journal.
    pub name: &'static str,
    /// The manifest it ships with.
    pub text: &'static str,
    /// The events its code understands.
    pub events: &'static [&'static str],
    /// What it cannot work without.
    pub reads: &'static [&'static str],
    /// What it does when its manifest grants it.
    pub commands: &'static [&'static str],
}

macro_rules! shipped {
    ($name:literal, $events:expr, $reads:expr, $commands:expr) => {
        Shipped {
            name: $name,
            text: include_str!(concat!("../agents/", $name, ".yaml")),
            events: $events,
            reads: $reads,
            commands: $commands,
        }
    };
}

/// Every agent emob brings.
pub static SHIPPED: [Shipped; 5] = [
    shipped!(
        "station_recovery",
        &[emob_events::point::CHANGED.kind],
        &["csmsd/stations"],
        &[
            "csmsd/reset",
            "csmsd/unlock_connector",
            "csmsd/trigger_message"
        ]
    ),
    shipped!(
        "evidence_triage",
        &[emob_events::session::REFUSED.kind],
        &["csmsd/refusals"],
        &[]
    ),
    shipped!("tariff_review", &[], &["csmsd/offers"], &[]),
    shipped!("compliance_sweep", &[], &["csmsd/offers"], &[]),
    shipped!(
        "invoice_correction",
        &[],
        &["billd/cancellations"],
        &["billd/propose_cancellation"]
    ),
];

/// A manifest that passed.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The agent.
    pub name: String,
    /// What the desk calls it.
    pub title: Words,
    /// What it is for.
    pub purpose: Words,
    /// The event types that wake it.
    pub events: Vec<String>,
    /// The tools it may call: `<service>/<tool>`.
    pub tools: Vec<String>,
    /// The declaration.
    pub manifest: Manifest,
}

/// Read `agent`'s manifest, at `path` or the shipped one.
///
/// # Errors
///
/// A reason that names the file: an agent emob does not bring, a file that is
/// no manifest or another agent's, a missing title, an event emob does not
/// publish or the agent has no code for, a tool it has no code for, a missing
/// read, or a model or execution section, which no agent here has.
pub fn load(agent: &str, path: Option<&Path>) -> Result<Loaded, String> {
    let shipped = SHIPPED
        .iter()
        .find(|shipped| shipped.name == agent)
        .ok_or_else(|| {
            format!("{agent}: agentd brings no agent of that name; an outside agent keeps its own secret")
        })?;
    let from = path.map_or_else(
        || format!("the manifest {agent} ships with"),
        |path| path.display().to_string(),
    );
    let loaded = manifest::Loaded::read(agent, path, Some(shipped.text))?;
    checked(shipped, loaded.manifest).map_err(|reason| format!("{from}: {reason}"))
}

/// What an agent emob brings has to be beyond that.
fn checked(shipped: &Shipped, manifest: Manifest) -> Result<Loaded, String> {
    if manifest.spec.models.is_some() || manifest.spec.execution.is_some() {
        return Err("this agent is code: it has no models and no execution section".to_owned());
    }
    let annotation = |key: &str| manifest.metadata.annotations.get(key).cloned();
    let words = |key: &str| -> Result<Words, String> {
        let one = |language: &str| {
            let key = format!("{key}-{language}");
            annotation(&key).ok_or_else(|| format!("metadata.annotations has no {key}"))
        };
        Ok(Words {
            de: one("de")?,
            en: one("en")?,
        })
    };
    let events: Vec<String> = annotation(EVENTS)
        .map(|events| {
            events
                .split(',')
                .map(|event| event.trim().to_owned())
                .collect()
        })
        .unwrap_or_default();
    for event in &events {
        if emob_events::find(event).is_none() {
            return Err(format!(
                "{EVENTS} names {event}, which emob does not publish"
            ));
        }
        if !shipped.events.contains(&event.as_str()) {
            return Err(format!(
                "{EVENTS} names {event}, which this agent does not read"
            ));
        }
    }
    let mut tools = Vec::new();
    for grant in &manifest.spec.tools {
        let tool = grant
            .reference
            .strip_prefix("tool://")
            .filter(|tool| shipped.reads.contains(tool) || shipped.commands.contains(tool))
            .ok_or_else(|| format!("{} is no tool of this agent", grant.reference))?;
        tools.push(tool.to_owned());
    }
    if let Some(missing) = shipped
        .reads
        .iter()
        .find(|read| !tools.iter().any(|tool| tool == *read))
    {
        return Err(format!("without tool://{missing} it cannot work"));
    }
    Ok(Loaded {
        name: shipped.name.to_owned(),
        title: words(TITLE)?,
        purpose: words(PURPOSE)?,
        events,
        tools,
        manifest,
    })
}

/// The agent's code, with the tools its manifest grants.
pub(crate) fn agent(loaded: &Loaded) -> agentplane::runtime::Agent {
    let agent = agentplane::runtime::Agent::new(&loaded.manifest);
    let hands = skills::Hands::of(loaded);
    match loaded.name.as_str() {
        "station_recovery" => agent.skill(skills::station::StationRecovery(hands)),
        "evidence_triage" => agent.skill(skills::evidence::EvidenceTriage(hands)),
        "tariff_review" => agent.skill(skills::tariff::TariffReview(hands)),
        "compliance_sweep" => agent.skill(skills::compliance::ComplianceSweep(hands)),
        "invoice_correction" => agent.skill(skills::invoice::InvoiceCorrection(hands)),
        // `load` admits the five above.
        _ => agent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 071-agents-do-the-work/SR-493
    #[test]
    fn sr_493_every_shipped_manifest_loads_and_its_events_are_ones_emob_publishes() {
        for shipped in &SHIPPED {
            let loaded = load(shipped.name, None).unwrap();
            assert_eq!(loaded.events, shipped.events, "{}", shipped.name);
            assert!(!loaded.title.de.is_empty() && !loaded.purpose.en.is_empty());
            let all = shipped.reads.len() + shipped.commands.len();
            assert_eq!(loaded.tools.len(), all, "{}", shipped.name);
            for kind in shipped.events {
                assert!(csmsd::AGENTD_TAKES.contains(kind), "csmsd sends {kind}");
            }
        }
    }

    // 071-agents-do-the-work/SR-499
    #[test]
    fn sr_499_a_manifest_that_grants_what_the_agent_has_no_code_for_does_not_start() {
        let shipped = &SHIPPED[0];
        let edit = |from: &str, to: &str| {
            assert!(shipped.text.contains(from), "{from}");
            let text = shipped.text.replace(from, to);
            manifest::Loaded::read(shipped.name, None, Some(&text))
                .and_then(|loaded| checked(shipped, loaded.manifest))
                .unwrap_err()
        };
        for (from, to, why) in [
            ("tool://csmsd/reset", "tool://csmsd/remote_start", "no tool"),
            ("tool://csmsd/reset", "tool://billd/confirm", "no tool"),
            (
                "tool://csmsd/stations",
                "tool://csmsd/refusals",
                "no tool of this agent",
            ),
            (
                "de.emob.point.changed",
                "de.emob.point.exploded",
                "does not publish",
            ),
            (
                "de.emob.point.changed",
                "de.emob.cdr.issued",
                "does not read",
            ),
            ("name: station_recovery", "name: support", "metadata.name"),
            ("emob.de/title-de", "emob.de/title-fr", "title-de"),
        ] {
            let refused = edit(from, to);
            assert!(refused.contains(why), "{refused}");
        }
        assert!(
            load("support", None)
                .unwrap_err()
                .contains("brings no agent")
        );
    }
}
