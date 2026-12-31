//! What an agent has to be before it prepares a cancellation: itself, by its own
//! signature; granted it, by its manifest; and not paused, by `csmsd`.

use std::collections::BTreeMap;
use std::path::Path;

use axum::http::HeaderMap;
use emob_service::Actor;
use emob_service::agent::manifest::Loaded;
use emob_service::agent::{Call, Hour, Pauses, Proof, PublicKey};
use emob_service::estate::{AgentCredential, EstateError};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::Refusal;

/// The tool a manifest grants for a proposal.
const PROPOSE: &str = "billd/propose_cancellation";
/// The tool a manifest grants for reading what is open.
const READ: &str = "billd/cancellations";

/// The agent emob brings that has a tool here, and the manifest it ships with.
const SHIPPED: (&str, &str) = (
    "invoice_correction",
    include_str!("../../../agentd/agents/invoice_correction.yaml"),
);

/// What an agent signed: with the proof beside it, the body checks again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signed {
    /// The body as sent.
    pub sent: String,
    /// The signature over it.
    pub proof: Proof,
}

impl Signed {
    pub(crate) fn of(proof: Proof, body: &[u8]) -> Self {
        Self {
            sent: String::from_utf8_lossy(body).into_owned(),
            proof,
        }
    }
}

struct Runner {
    public_key: Option<PublicKey>,
    /// None for an agent emob brings that has no tool here.
    manifest: Option<Loaded>,
    calls: Hour,
}

/// The agents, and whom to ask whether one is paused.
pub(crate) struct Gate {
    agents: BTreeMap<String, Runner>,
    pauses: Pauses,
}

impl Gate {
    /// The estate's agents with their manifests.
    ///
    /// # Errors
    ///
    /// A manifest that cannot be read, or that grants the proposal as a read.
    pub fn new(agents: Vec<AgentCredential>, pauses: Pauses) -> Result<Self, EstateError> {
        let runner = |(index, agent): (usize, AgentCredential)| {
            let manifest = manifest(&agent.name, agent.manifest.as_deref()).map_err(|reason| {
                EstateError::Invalid {
                    key: format!("agents[{index}].manifest"),
                    reason,
                }
            })?;
            let runner = Runner {
                public_key: agent.public_key,
                manifest,
                calls: Hour::default(),
            };
            Ok((agent.name, runner))
        };
        Ok(Self {
            agents: agents
                .into_iter()
                .enumerate()
                .map(runner)
                .collect::<Result<_, _>>()?,
            pauses,
        })
    }

    fn runner(&self, actor: &Actor) -> Result<(&str, &Runner), Refusal> {
        let Actor::Agent(name) = actor else {
            return Err(Refusal::Agent("not_granted"));
        };
        self.agents
            .get_key_value(name.as_str())
            .map(|(name, runner)| (name.as_str(), runner))
            .ok_or(Refusal::Agent("not_granted"))
    }

    /// Whether `actor` may read what is open.
    pub fn may_read(&self, actor: &Actor) -> Result<(), Refusal> {
        granted(self.runner(actor)?.1, READ)
    }

    /// Whether `actor` may propose what `call` says, at `now`. Its proof goes into
    /// the fact.
    pub async fn admit(
        &self,
        actor: &Actor,
        headers: &HeaderMap,
        call: &Call<'_>,
        now: OffsetDateTime,
    ) -> Result<Proof, Refusal> {
        let (agent, runner) = self.runner(actor)?;
        if !runner.calls.takes(now) {
            return Err(Refusal::Busy);
        }
        let signed_at = emob_service::system_clock()();
        let proof = emob_service::agent::check(agent, runner.public_key, headers, call, signed_at)
            .map_err(|unsigned| Refusal::Agent(unsigned.code()))?;
        granted(runner, PROPOSE)?;
        match self.pauses.paused(agent).await {
            Ok(false) => Ok(proof),
            Ok(true) => Err(Refusal::Agent("paused")),
            Err(why) => {
                tracing::warn!(%agent, %why, "an agent's proposal was not taken");
                Err(Refusal::Unavailable)
            }
        }
    }
}

fn granted(runner: &Runner, tool: &str) -> Result<(), Refusal> {
    match &runner.manifest {
        Some(manifest) if !manifest.grants(tool) => Err(Refusal::Agent("not_granted")),
        Some(manifest) if !manifest.unchanged() => Err(Refusal::Agent("manifest_changed")),
        Some(_) => Ok(()),
        None => Err(Refusal::Agent("not_granted")),
    }
}

/// `agent`'s manifest, at `path` or the shipped one; none for an agent without
/// a tool here.
///
/// # Errors
///
/// A file that is not its manifest, or that grants the proposal as a read.
pub fn manifest(agent: &str, path: Option<&Path>) -> Result<Option<Loaded>, String> {
    let shipped = (agent == SHIPPED.0).then_some(SHIPPED.1);
    if path.is_none() && shipped.is_none() {
        return Ok(None);
    }
    let loaded = Loaded::read(agent, path, shipped)?;
    let mut tools = loaded.manifest.spec.tools.iter();
    if tools.any(|tool| tool.reference == format!("tool://{PROPOSE}") && !tool.mutates) {
        return Err(format!("{agent}: {PROPOSE} must be `mutates: true`"));
    }
    Ok(Some(loaded))
}
