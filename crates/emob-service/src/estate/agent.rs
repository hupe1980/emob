//! `[[agents]]`: an agent and the gate it acts through; `[agentd]`: the daemon
//! that runs the agents emob brings.

use std::path::{Path, PathBuf};

use emob_core::PartyId;
use serde::Deserialize;

use super::{EnvRef, EstateError};
use crate::agent::PublicKey;

/// `[[agents]]`: an agent that reads and acts through the services' own gates.
///
/// It asks the staff provider for a short-lived access token with its own client
/// credentials, for `staff.agent_audience`: good on the agents' routes and
/// nowhere else, and signs every command with its own key. What it may ask for is
/// the manifest's to say. The agents emob
/// brings run in `agentd`; an outside one is held to the same gate.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// Who this is: the name its journal records carry (`agent:<name>`), the
    /// manifest's `metadata.name`. Lowercase letters, digits and `_`, 1 to 32.
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = "^[a-z][a-z0-9_]{0,31}$"))
    )]
    pub name: String,
    /// The party whose stations it may act on.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^[A-Z]{2}\*?[A-Z0-9]{3}$"))
    )]
    pub party: PartyId,
    /// The client it is at the staff provider: the `client_id` of its tokens.
    pub client_id: String,
    /// The agentplane manifest that grants its tools, relative to the estate
    /// file. Without one, an agent emob brings has the manifest it ships with.
    #[serde(default)]
    pub manifest: Option<PathBuf>,
    /// The public half of the Ed25519 key it signs its commands with, 32 bytes in
    /// base64: required when its manifest grants one. No service has the private
    /// half. `agentd keys` prints it for the agents that run there.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[A-Za-z0-9+/]{43}=$")))]
    pub public_key: Option<String>,
    /// The variable holding the private half, 32 random bytes in base64, for an
    /// agent `agentd` runs.
    #[serde(default)]
    pub signing_key_env: Option<EnvRef>,
    /// The variable holding its client secret, for an agent `agentd` runs:
    /// `station_recovery`, `evidence_triage`, `tariff_review`,
    /// `compliance_sweep` or `invoice_correction`. An outside agent keeps its
    /// secret itself.
    #[serde(default)]
    pub client_secret_env: Option<EnvRef>,
}

/// `[agentd]`: how the agents emob brings are run.
#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Agentd {
    /// How often `agentd` reads the services itself, in minutes, 1 to 1440: what
    /// a lost event would have said is found then.
    #[serde(default = "review_minutes")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 1440)))]
    pub review_minutes: u32,
}

impl Default for Agentd {
    fn default() -> Self {
        Self {
            review_minutes: review_minutes(),
        }
    }
}

const fn review_minutes() -> u32 {
    15
}

/// An agent, checked.
#[derive(Debug, Clone)]
pub struct AgentCredential {
    /// The estate's name for it.
    pub name: String,
    /// The party whose stations it may act on.
    pub party: PartyId,
    /// The client it is at the staff provider.
    pub client_id: String,
    /// Where its manifest is, when the estate names one.
    pub manifest: Option<PathBuf>,
    /// The key its signatures are checked with.
    pub public_key: Option<PublicKey>,
    /// The variable holding its private key, when `agentd` runs it.
    pub signing_key_env: Option<EnvRef>,
    /// The variable holding its client secret, when `agentd` runs it.
    pub client_secret_env: Option<EnvRef>,
}

fn agent_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Resolve every agent; its manifest is relative to `dir`.
///
/// # Errors
///
/// [`EstateError::Invalid`], naming the key, for: a name that is not an agent
/// name or is repeated; a `client_id` that is empty or another agent's; a
/// `public_key` that is none or another agent's.
pub fn agents(agents: &[Agent], dir: &Path) -> Result<Vec<AgentCredential>, EstateError> {
    let mut resolved: Vec<AgentCredential> = Vec::with_capacity(agents.len());
    for (index, agent) in agents.iter().enumerate() {
        let invalid = |field: &str, reason: String| EstateError::Invalid {
            key: format!("agents[{index}].{field}"),
            reason,
        };
        if !agent_name(&agent.name) {
            return Err(invalid(
                "name",
                "expected 1 to 32 lowercase letters, digits or `_`, starting with a letter"
                    .to_owned(),
            ));
        }
        if let Some(other) = resolved.iter().find(|other| other.name == agent.name) {
            return Err(invalid(
                "name",
                format!("two agents are named {}", other.name),
            ));
        }
        if agent.client_id.trim().is_empty() {
            return Err(invalid(
                "client_id",
                "expected the agent's client id at the staff provider".to_owned(),
            ));
        }
        if let Some(other) = resolved
            .iter()
            .find(|other| other.client_id == agent.client_id)
        {
            return Err(invalid(
                "client_id",
                format!("{} and {} are one client", other.name, agent.name),
            ));
        }
        let public_key = agent
            .public_key
            .as_deref()
            .map(str::parse::<PublicKey>)
            .transpose()
            .map_err(|reason| invalid("public_key", reason))?;
        if let Some(other) = resolved
            .iter()
            .find(|other| public_key.is_some() && other.public_key == public_key)
        {
            return Err(invalid(
                "public_key",
                format!("{} and {} share one key", other.name, agent.name),
            ));
        }
        resolved.push(AgentCredential {
            name: agent.name.clone(),
            party: agent.party.clone(),
            client_id: agent.client_id.clone(),
            manifest: agent.manifest.as_ref().map(|path| dir.join(path)),
            public_key,
            signing_key_env: agent.signing_key_env.clone(),
            client_secret_env: agent.client_secret_env.clone(),
        });
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(name: &str, client: &str) -> Agent {
        Agent {
            name: name.to_owned(),
            party: "DE*ABC".parse().unwrap(),
            client_id: client.to_owned(),
            manifest: Some(format!("{name}.yaml").into()),
            public_key: None,
            signing_key_env: None,
            client_secret_env: None,
        }
    }

    fn resolve(listed: &[Agent]) -> Result<Vec<AgentCredential>, EstateError> {
        agents(listed, Path::new("/estate"))
    }

    fn refusal(listed: &[Agent]) -> (String, String) {
        match resolve(listed) {
            Err(EstateError::Invalid { key, reason }) => (key, reason),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn two_agents_resolve_each_with_its_own_client() {
        let resolved =
            resolve(&[agent("support", "client-a"), agent("field", "client-b")]).unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].client_id, "client-a");
        assert_eq!(
            resolved[1].manifest.as_deref(),
            Some(Path::new("/estate/field.yaml"))
        );
    }

    // 064-the-estate-among-others/SR-430
    #[test]
    fn sr_430_two_agents_are_never_one_client() {
        let (key, reason) = refusal(&[agent("support", "client-a"), agent("field", "client-a")]);
        assert_eq!(key, "agents[1].client_id");
        assert!(
            reason.contains("support") && reason.contains("field"),
            "{reason}"
        );
        let (key, _) = refusal(&[agent("support", " ")]);
        assert_eq!(key, "agents[0].client_id");
    }

    // 071-agents-do-the-work/SR-499
    #[test]
    fn sr_499_two_agents_never_share_a_key_and_a_key_is_32_bytes() {
        let keyed = |name: &str, key: &str| Agent {
            public_key: Some(key.to_owned()),
            ..agent(name, name)
        };
        let key = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE=";
        assert!(
            resolve(&[keyed("support", key)]).unwrap()[0]
                .public_key
                .is_some()
        );
        let (at, reason) = refusal(&[keyed("support", key), keyed("field", key)]);
        assert_eq!(at, "agents[1].public_key");
        assert!(
            reason.contains("support") && reason.contains("field"),
            "{reason}"
        );
        for wrong in ["", "AAAA", "not base64"] {
            assert_eq!(
                refusal(&[keyed("support", wrong)]).0,
                "agents[0].public_key"
            );
        }
    }

    #[test]
    fn a_name_that_is_no_agent_name_or_is_repeated_is_refused() {
        let (key, _) = refusal(&[agent("Support Agent", "client-a")]);
        assert_eq!(key, "agents[0].name");
        let (key, reason) = refusal(&[agent("support", "client-a"), agent("support", "client-b")]);
        assert_eq!(key, "agents[1].name");
        assert!(reason.contains("support"), "{reason}");
    }
}
