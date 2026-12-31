//! An agent's manifest: read, held to the gate's rules, and digested.
//!
//! The manifest is agentplane's `kind: Agent`. The gate accepts one shape of what
//! concerns it: the agent's own name and capability, commands out of the three
//! tools, each mutating and with exactly the protected fields below, and reads
//! out of [`READS`]. How the agent runs is its runtime's to judge, and a tool of
//! another daemon is that daemon's. `csmsd` and
//! `cargo xtask check` both call [`load_all`], so an estate the check passes
//! starts.

use std::path::Path;

use agentplane::core::{ProtectedField, SourceId};
use emob_ocpp::command::Trigger;
pub use emob_service::agent::manifest::Loaded;
use sha2::{Digest as _, Sha256};

use super::{READS, SERVER, TOOLS, source};

/// The agents emob brings and the manifest each ships with: `agentd` runs them,
/// and the gate holds them to it unless the estate names a file of its own.
pub const SHIPPED: [(&str, &str); 5] = [
    (
        "station_recovery",
        include_str!("../../../agentd/agents/station_recovery.yaml"),
    ),
    (
        "evidence_triage",
        include_str!("../../../agentd/agents/evidence_triage.yaml"),
    ),
    (
        "tariff_review",
        include_str!("../../../agentd/agents/tariff_review.yaml"),
    ),
    (
        "compliance_sweep",
        include_str!("../../../agentd/agents/compliance_sweep.yaml"),
    ),
    (
        "invoice_correction",
        include_str!("../../../agentd/agents/invoice_correction.yaml"),
    ),
];

/// The protected fields a grant of `tool` must carry, for `agent`.
///
/// `reset` and `unlock_connector` bind the whole call to the agent's own
/// source; `trigger_message` binds `/message` to the four reports.
#[must_use]
pub fn protected_fields(agent: &str, tool: &str) -> Vec<ProtectedField> {
    if tool == "trigger_message" {
        vec![ProtectedField::one_of(
            "/message",
            Trigger::ALL.map(|trigger| serde_json::Value::from(trigger.as_str())),
        )]
    } else {
        vec![ProtectedField::from_sources(
            "",
            [SourceId::new(source(agent))],
        )]
    }
}

/// Read `agent`'s manifest, at `path` or the shipped one, and hold it to the
/// gate's rules.
///
/// # Errors
///
/// A reason that names the file and what is wrong: no file for an agent emob does
/// not bring, unreadable, not a manifest,
/// another agent's name or capability, a tool this
/// gate does not have, a command granted as a read or a read as a command, or a
/// command without its protected fields.
pub fn load(agent: &str, path: Option<&Path>) -> Result<Loaded, String> {
    let shipped = SHIPPED.iter().find(|(name, _)| *name == agent);
    let loaded = Loaded::read(agent, path, shipped.map(|(_, text)| *text))?;
    let refuse = |reason: String| match path {
        Some(path) => format!("{}: {reason}", path.display()),
        None => format!("the manifest {agent} ships with: {reason}"),
    };
    let spec = &loaded.manifest.spec;
    for grant in &spec.tools {
        let elsewhere = grant
            .reference
            .strip_prefix("tool://")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(server, _)| server != SERVER);
        if elsewhere {
            continue;
        }
        if let Some(read) = READS
            .into_iter()
            .find(|read| grant.reference == format!("tool://{SERVER}/{read}"))
        {
            if grant.mutates {
                return Err(refuse(format!("{read} is a read: `mutates: false`")));
            }
            continue;
        }
        let Some(tool) = TOOLS
            .into_iter()
            .find(|tool| grant.reference == format!("tool://{SERVER}/{tool}"))
        else {
            return Err(refuse(format!(
                "{} is not a tool a manifest may grant: only {}",
                grant.reference,
                TOOLS
                    .into_iter()
                    .chain(READS)
                    .map(|tool| format!("tool://{SERVER}/{tool}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        };
        if !grant.mutates {
            return Err(refuse(format!("{tool} must be `mutates: true`")));
        }
        let mut declared = grant.protected_fields.clone();
        declared.sort_by(|left, right| left.path().cmp(right.path()));
        if declared != protected_fields(agent, tool) {
            return Err(refuse(format!(
                "{tool} must carry exactly its protected fields: {}",
                serde_json::to_string(&protected_fields(agent, tool)).unwrap_or_default()
            )));
        }
    }
    Ok(loaded)
}

/// Read every agent's manifest, each as [`load`] does.
///
/// # Errors
///
/// The first manifest [`load`] refuses, or two agents that name one manifest,
/// naming both.
pub fn load_all<'a>(
    agents: impl IntoIterator<Item = (&'a str, Option<&'a Path>)>,
) -> Result<Vec<Loaded>, String> {
    let mut loaded: Vec<Loaded> = Vec::new();
    for (agent, path) in agents {
        // Before the rules: one file for two agents fails the name rule for
        // one of them, and that reason would hide this one.
        if let Some(path) = path {
            let digest = std::fs::read(path)
                .map(Sha256::digest)
                .map_err(|error| format!("{} cannot be read: {error}", path.display()))?;
            if let Some(other) = loaded.iter().find(|other| other.digest == digest[..]) {
                return Err(format!(
                    "{} and {agent} share one manifest ({})",
                    other.agent,
                    path.display()
                ));
            }
        }
        loaded.push(load(agent, path)?);
    }
    Ok(loaded)
}
