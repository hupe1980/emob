//! An agent's manifest: read, held to the gate's rules, and digested.
//!
//! The manifest is agentplane's `kind: Agent`. `csmsd` accepts one shape of
//! it: the agent's own name and capability, grants out of the three tools,
//! each mutating and with exactly the protected fields below, and neither a
//! model nor an execution, since no model runs here. `csmsd` and
//! `cargo xtask check` both call [`load_all`], so an estate the check passes
//! starts.

use std::path::{Path, PathBuf};

use agentplane::core::{ProtectedField, SourceId};
use agentplane::manifest::Manifest;
use emob_ocpp::command::Trigger;
use sha2::{Digest as _, Sha256};

use super::{SERVER, TOOLS, capability, source};

/// A manifest that passed, with what a call is checked against.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The agent it belongs to.
    pub agent: String,
    /// Where it was read from.
    pub path: PathBuf,
    /// The declaration.
    pub manifest: Manifest,
    /// SHA-256 of the file as read: a call compares the file against it.
    pub file: [u8; 32],
}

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

/// SHA-256 of the file at `path`.
///
/// # Errors
///
/// The file cannot be read; the reason names it.
pub fn file_digest(path: &Path) -> Result<[u8; 32], String> {
    std::fs::read(path)
        .map(|bytes| Sha256::digest(&bytes).into())
        .map_err(|error| format!("{} cannot be read: {error}", path.display()))
}

/// Read `agent`'s manifest at `path` and hold it to the gate's rules.
///
/// # Errors
///
/// A reason that names the file and what is wrong: unreadable, not a manifest,
/// another agent's name or capability, a model or an execution, a tool outside
/// the three, a read-only grant, or a grant without its protected fields.
pub fn load(agent: &str, path: &Path) -> Result<Loaded, String> {
    let file = file_digest(path)?;
    let refuse = |reason: String| format!("{}: {reason}", path.display());
    let text = std::fs::read_to_string(path).map_err(|error| refuse(error.to_string()))?;
    let manifest = Manifest::parse(&text).map_err(|error| refuse(error.to_string()))?;
    if manifest.metadata.name != agent {
        return Err(refuse(format!(
            "metadata.name is {}, the agent is {agent}",
            manifest.metadata.name
        )));
    }
    let spec = &manifest.spec;
    if spec.capabilities.provides != [capability(agent)] {
        return Err(refuse(format!(
            "capabilities.provides must be exactly [{}]",
            capability(agent)
        )));
    }
    if spec.execution.is_some() {
        return Err(refuse("spec.execution: no model runs here".to_owned()));
    }
    if spec.models.is_some() || spec.model.is_some() {
        return Err(refuse("spec.models: no model runs here".to_owned()));
    }
    for grant in &spec.tools {
        let Some(tool) = TOOLS
            .into_iter()
            .find(|tool| grant.reference == format!("tool://{SERVER}/{tool}"))
        else {
            return Err(refuse(format!(
                "{} is not a tool a manifest may grant: only {}",
                grant.reference,
                TOOLS
                    .map(|tool| format!("tool://{SERVER}/{tool}"))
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
    Ok(Loaded {
        agent: agent.to_owned(),
        path: path.to_owned(),
        manifest,
        file,
    })
}

/// Read every agent's manifest, each as [`load`] does.
///
/// # Errors
///
/// The first manifest [`load`] refuses, or two agents that name one manifest,
/// naming both.
pub fn load_all<'a>(
    agents: impl IntoIterator<Item = (&'a str, &'a Path)>,
) -> Result<Vec<Loaded>, String> {
    let mut loaded: Vec<Loaded> = Vec::new();
    for (agent, path) in agents {
        // Before the rules: one file for two agents fails the name rule for
        // one of them, and that reason would hide this one.
        let file = file_digest(path)?;
        if let Some(other) = loaded.iter().find(|other| other.file == file) {
            return Err(format!(
                "{} and {agent} share one manifest ({})",
                other.agent,
                path.display()
            ));
        }
        loaded.push(load(agent, path)?);
    }
    Ok(loaded)
}
