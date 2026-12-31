//! An agent's agentplane manifest, as every service reads it.
//!
//! It is the agent's own, digested, and compared with the file again at each call.
//! What a grant of its own tools has to look like is each service's to say.

use std::path::{Path, PathBuf};

use agentplane::manifest::Manifest;
use sha2::{Digest as _, Sha256};

const CAPABILITY: &str = "emob.agent.";

/// The capability an agent's manifest provides: `emob.agent.<name>`.
#[must_use]
pub fn capability(agent: &str) -> String {
    format!("{CAPABILITY}{agent}")
}

/// The agent a capability is of.
#[must_use]
pub fn agent_of(capability: &str) -> &str {
    capability.strip_prefix(CAPABILITY).unwrap_or(capability)
}

/// A manifest as read at the start.
#[derive(Debug, Clone)]
pub struct Loaded {
    /// The agent it belongs to.
    pub agent: String,
    /// The file it was read from; none for a shipped one.
    pub path: Option<PathBuf>,
    /// The declaration.
    pub manifest: Manifest,
    /// SHA-256 of its text.
    pub digest: [u8; 32],
}

impl Loaded {
    /// Read `agent`'s manifest at `path`, or the `shipped` one without a path.
    ///
    /// # Errors
    ///
    /// A reason that names the file: neither of the two, unreadable, no manifest,
    /// or another agent's name or capability.
    pub fn read(agent: &str, path: Option<&Path>, shipped: Option<&str>) -> Result<Self, String> {
        let text = match (path, shipped) {
            (Some(path), _) => std::fs::read_to_string(path)
                .map_err(|error| format!("{} cannot be read: {error}", path.display()))?,
            (None, Some(shipped)) => shipped.to_owned(),
            (None, None) => {
                return Err(format!(
                    "{agent}: `manifest` is missing, and emob brings no agent of that name"
                ));
            }
        };
        let refuse = |reason: String| {
            path.map_or_else(
                || format!("the manifest {agent} ships with: {reason}"),
                |path| format!("{}: {reason}", path.display()),
            )
        };
        let manifest = Manifest::parse(&text).map_err(|error| refuse(error.to_string()))?;
        if manifest.metadata.name != agent {
            return Err(refuse(format!(
                "metadata.name is {}, the agent is {agent}",
                manifest.metadata.name
            )));
        }
        if manifest.spec.capabilities.provides != [capability(agent)] {
            return Err(refuse(format!(
                "capabilities.provides must be exactly [{}]",
                capability(agent)
            )));
        }
        Ok(Self {
            agent: agent.to_owned(),
            path: path.map(Path::to_owned),
            manifest,
            digest: Sha256::digest(text.as_bytes()).into(),
        })
    }

    /// Whether the file still says what was read from it.
    #[must_use]
    pub fn unchanged(&self) -> bool {
        self.path.as_deref().is_none_or(|path| {
            std::fs::read(path).is_ok_and(|text| Sha256::digest(text)[..] == self.digest)
        })
    }

    /// Whether it grants `tool`, as `<service>/<tool>`.
    #[must_use]
    pub fn grants(&self, tool: &str) -> bool {
        self.manifest.spec.tools.iter().any(|grant| {
            grant
                .reference
                .strip_prefix("tool://")
                .is_some_and(|granted| granted == tool)
        })
    }

    /// The first command it grants: an agent with one signs its calls.
    #[must_use]
    pub fn command(&self) -> Option<&str> {
        let mut grants = self.manifest.spec.tools.iter();
        grants
            .find(|grant| grant.mutates)
            .map(|grant| grant.reference.as_str())
    }
}
