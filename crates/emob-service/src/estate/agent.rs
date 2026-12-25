//! `[[agents]]`: an agent that reaches a station through `csmsd`'s gate.

use std::path::{Path, PathBuf};

use emob_core::PartyId;
use serde::Deserialize;

use super::{Env, EnvRef, EstateError};
use crate::authority::Token;

/// `[[agents]]`: an agent that reaches a station through `csmsd`'s gate.
///
/// Its bearer token is good on `POST /v1/csmsd/agent/calls` and nowhere else;
/// what it may ask for is the manifest's to say.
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
    /// The variable holding its bearer token.
    pub token_env: EnvRef,
    /// The file holding its Ed25519 signing key: the 32-byte seed in hex.
    pub key_file: PathBuf,
    /// The key's public half in hex, as whoever verifies the records holds it.
    #[cfg_attr(feature = "schema", schemars(regex(pattern = "^[0-9a-f]{64}$")))]
    pub public_key: String,
    /// The agentplane manifest that grants its tools.
    pub manifest: PathBuf,
}

/// An agent with its secrets resolved.
#[derive(Clone)]
pub struct AgentCredential {
    /// The estate's name for it.
    pub name: String,
    /// The party whose stations it may act on.
    pub party: PartyId,
    /// Its bearer token.
    pub token: Token,
    /// The seed of its signing key.
    pub seed: [u8; 32],
    /// The key's public half, in hex: the key id its records carry.
    pub public_key: String,
    /// Where its manifest is.
    pub manifest: PathBuf,
}

impl core::fmt::Debug for AgentCredential {
    /// Never the token or the seed.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("AgentCredential")
            .field("name", &self.name)
            .field("party", &self.party)
            .field("public_key", &self.public_key)
            .field("manifest", &self.manifest)
            .finish_non_exhaustive()
    }
}

fn agent_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

fn variable_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// The public half of the Ed25519 key `seed` is, in hex: what `public_key`
/// holds. `None` for a seed the key cannot be built from.
#[must_use]
pub fn public_half(seed: &[u8; 32]) -> Option<String> {
    use aws_lc_rs::signature::KeyPair as _;
    let pair = aws_lc_rs::signature::Ed25519KeyPair::from_seed_unchecked(seed).ok()?;
    Some(hex::encode(pair.public_key().as_ref()))
}

/// Resolve every agent: its token, and its key read from `dir`.
///
/// `operators` and `service` are the estate's other bearers, which an agent's
/// token must differ from.
///
/// # Errors
///
/// [`EstateError::Unset`] for a missing token, and [`EstateError::Invalid`],
/// naming the key, for: a name that is not an agent name or is repeated; a
/// `token_env` that holds the token instead of naming a variable; a token an
/// operator, the service or another agent holds; a key file that cannot be read
/// or is not a seed; a `public_key` that is not the key file's; two agents with
/// one key.
pub fn agents(
    agents: &[Agent],
    dir: &Path,
    env: &Env,
    operators: &crate::Operators,
    service: Option<&super::Secret>,
) -> Result<Vec<AgentCredential>, EstateError> {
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
        if !variable_name(agent.token_env.variable()) {
            return Err(invalid(
                "token_env",
                "names the variable that holds the token, never the token".to_owned(),
            ));
        }
        let token = agent
            .token_env
            .resolve_in(&format!("agents[{index}].token_env"), env)?;
        let shared = if operators.identify(token.expose()).is_some() {
            Some("an operator".to_owned())
        } else if service.is_some_and(|service| service.expose() == token.expose()) {
            Some("the service".to_owned())
        } else {
            resolved
                .iter()
                .find(|other| other.token.verify(token.expose()))
                .map(|other| format!("the agent {}", other.name))
        };
        if let Some(holder) = shared {
            return Err(invalid(
                "token_env",
                format!("the token of {} is {holder}'s too", agent.name),
            ));
        }
        let path = dir.join(&agent.key_file);
        let seed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| hex::decode(text.trim()).ok())
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            .ok_or_else(|| {
                invalid(
                    "key_file",
                    format!("{} is not a readable 32-byte seed in hex", path.display()),
                )
            })?;
        if public_half(&seed).as_deref() != Some(agent.public_key.as_str()) {
            return Err(invalid(
                "public_key",
                format!("is not the public half of the key in {}", path.display()),
            ));
        }
        if let Some(other) = resolved
            .iter()
            .find(|other| other.public_key == agent.public_key)
        {
            return Err(invalid(
                "key_file",
                format!("{} and {} sign with one key", other.name, agent.name),
            ));
        }
        resolved.push(AgentCredential {
            name: agent.name.clone(),
            party: agent.party.clone(),
            token: Token::new(token.expose()),
            seed,
            public_key: agent.public_key.clone(),
            manifest: dir.join(&agent.manifest),
        });
    }
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use super::*;
    use crate::authority::OperatorAccess;

    const SEED_A: &str = "0101010101010101010101010101010101010101010101010101010101010101";
    const SEED_B: &str = "0202020202020202020202020202020202020202020202020202020202020202";

    fn public(seed: &str) -> String {
        let bytes: [u8; 32] = hex::decode(seed).unwrap().try_into().unwrap();
        public_half(&bytes).unwrap()
    }

    fn dir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.key"), SEED_A).unwrap();
        std::fs::write(dir.path().join("b.key"), format!("{SEED_B}\n")).unwrap();
        dir
    }

    fn env() -> Env {
        let values: BTreeMap<&str, &str> = [
            ("TOKEN_A", "agent-a-token"),
            ("TOKEN_B", "agent-b-token"),
            ("TOKEN_OPERATOR", "operator-token"),
            ("TOKEN_SERVICE", "service-token"),
        ]
        .into();
        Arc::new(move |name| values.get(name).map(|value| (*value).to_owned()))
    }

    fn agent(name: &str, token: &str, key: &str, seed: &str) -> Agent {
        Agent {
            name: name.to_owned(),
            party: "DE*ABC".parse().unwrap(),
            token_env: EnvRef::new(token),
            key_file: key.into(),
            public_key: public(seed),
            manifest: format!("{name}.yaml").into(),
        }
    }

    fn resolve(listed: &[Agent]) -> Result<Vec<AgentCredential>, EstateError> {
        let operators = crate::Operators::from_grants(vec![(
            crate::Actor::operator("leitstelle").unwrap(),
            Token::new("operator-token"),
            OperatorAccess::default(),
        )]);
        agents(
            listed,
            dir().path(),
            &env(),
            &operators,
            Some(&super::super::Secret::new("service-token")),
        )
    }

    fn refusal(listed: &[Agent]) -> (String, String) {
        match resolve(listed) {
            Err(EstateError::Invalid { key, reason }) => (key, reason),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn two_agents_resolve_each_with_its_own_token_and_key() {
        let resolved = resolve(&[
            agent("support", "TOKEN_A", "a.key", SEED_A),
            agent("field", "TOKEN_B", "b.key", SEED_B),
        ])
        .unwrap();
        assert_eq!(resolved.len(), 2);
        assert!(resolved[0].token.verify("agent-a-token"));
        assert_eq!(resolved[1].public_key, public(SEED_B));
        let shown = format!("{resolved:?}");
        assert!(!shown.contains("agent-a-token") && !shown.contains("seed"));
    }

    // 064-the-estate-among-others/SR-430
    #[test]
    fn sr_430_a_token_by_value_is_refused_by_name() {
        let (key, reason) = refusal(&[agent("support", "agent-a-token", "a.key", SEED_A)]);
        assert_eq!(key, "agents[0].token_env");
        assert!(reason.contains("never the token"), "{reason}");
        assert!(!reason.contains("agent-a-token"));
    }

    // 064-the-estate-among-others/SR-430
    #[test]
    fn sr_430_a_token_somebody_else_holds_is_refused_naming_the_holder() {
        let (key, reason) = refusal(&[agent("support", "TOKEN_OPERATOR", "a.key", SEED_A)]);
        assert_eq!(key, "agents[0].token_env");
        assert!(reason.contains("an operator"), "{reason}");

        let (_, reason) = refusal(&[agent("support", "TOKEN_SERVICE", "a.key", SEED_A)]);
        assert!(reason.contains("the service"), "{reason}");

        let (key, reason) = refusal(&[
            agent("support", "TOKEN_A", "a.key", SEED_A),
            agent("field", "TOKEN_A", "b.key", SEED_B),
        ]);
        assert_eq!(key, "agents[1].token_env");
        assert!(reason.contains("the agent support"), "{reason}");
        assert!(!reason.contains("agent-a-token"));
    }

    // 064-the-estate-among-others/SR-466
    #[test]
    fn sr_466_a_public_key_that_is_not_the_key_files_is_refused() {
        let (key, reason) = refusal(&[agent("support", "TOKEN_A", "a.key", SEED_B)]);
        assert_eq!(key, "agents[0].public_key");
        assert!(reason.contains("a.key"), "{reason}");
    }

    // 064-the-estate-among-others/SR-466
    #[test]
    fn sr_466_two_agents_with_one_key_are_refused_naming_both() {
        let (key, reason) = refusal(&[
            agent("support", "TOKEN_A", "a.key", SEED_A),
            agent("field", "TOKEN_B", "a.key", SEED_A),
        ]);
        assert_eq!(key, "agents[1].key_file");
        assert!(
            reason.contains("support") && reason.contains("field"),
            "{reason}"
        );
    }

    #[test]
    fn a_key_file_that_is_missing_or_no_seed_is_refused_naming_the_file() {
        let (key, reason) = refusal(&[agent("support", "TOKEN_A", "none.key", SEED_A)]);
        assert_eq!(key, "agents[0].key_file");
        assert!(reason.contains("none.key"), "{reason}");
    }

    #[test]
    fn a_name_that_is_no_agent_name_or_is_repeated_is_refused() {
        let (key, _) = refusal(&[agent("Support Agent", "TOKEN_A", "a.key", SEED_A)]);
        assert_eq!(key, "agents[0].name");
        let (key, reason) = refusal(&[
            agent("support", "TOKEN_A", "a.key", SEED_A),
            agent("support", "TOKEN_B", "b.key", SEED_B),
        ]);
        assert_eq!(key, "agents[1].name");
        assert!(reason.contains("support"), "{reason}");
    }

    // 064-the-estate-among-others/SR-462
    #[test]
    fn sr_462_an_agent_without_a_manifest_is_refused_naming_the_key() {
        #[derive(Debug, Deserialize)]
        struct Listed {
            #[allow(dead_code)]
            agents: Vec<Agent>,
        }
        let refused = crate::estate::from_str::<Listed>(
            r#"
            [[agents]]
            name = "support"
            party = "DE*ABC"
            token_env = "TOKEN_A"
            key_file = "a.key"
            public_key = "00"
            "#,
        )
        .unwrap_err()
        .to_string();
        assert!(refused.contains("manifest"), "{refused}");
    }
}
