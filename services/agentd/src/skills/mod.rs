//! What the agents do. Each is code with one right answer for the same input;
//! the services they read and ask decide, and what they decide is not decided
//! again here.

pub mod compliance;
pub mod evidence;
pub mod invoice;
pub mod station;
pub mod tariff;

use agentplane::core::{Label, Sensitivity, SourceId};
use agentplane::prelude::*;
use agentplane::tools::ToolId;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Digest as _, Sha256};

use crate::finding::Step;
use crate::manifest::Loaded;

/// What an agent may reach: the tools its manifest grants, as itself.
#[derive(Debug, Clone)]
pub struct Hands {
    agent: String,
    tools: Vec<String>,
}

impl Hands {
    pub(crate) fn of(loaded: &Loaded) -> Self {
        Self {
            agent: loaded.name.clone(),
            tools: loaded.tools.clone(),
        }
    }

    fn descriptor(&self) -> SkillDescriptor {
        SkillDescriptor::new(self.agent.as_str())
            .provides(emob_service::agent::manifest::capability(&self.agent).as_str())
    }

    /// The arguments are the agent's own words: what the manifests' protected
    /// fields ask for.
    fn own(&self, arguments: Value) -> Tainted<Value> {
        let source = SourceId::new(format!("peer:agent:{}", self.agent));
        let label = Label::untrusted(source).with_sensitivity(Sensitivity::Public);
        Tainted::with_label(arguments, label)
    }

    async fn call(
        &self,
        cx: &mut StepCtx<'_>,
        tool: &str,
        arguments: Value,
    ) -> Result<Value, SkillError> {
        let (server, name) = tool.split_once('/').unwrap_or(("", tool));
        let answer = cx
            .call_tool(ToolId::new(server, name), self.own(arguments))
            .await?;
        Ok(answer.peek().clone())
    }

    /// Read `tool`, and the digest of what it said.
    async fn read<T: DeserializeOwned>(
        &self,
        cx: &mut StepCtx<'_>,
        tool: &str,
        arguments: Value,
    ) -> Result<(T, String), SkillError> {
        let said = self.call(cx, tool, arguments).await?;
        let digest = digest(&said);
        Ok((understood(tool, said)?, digest))
    }

    /// Ask for `tool` and say what became of it; a tool the manifest does not
    /// grant is `refused` and never leaves.
    async fn command(
        &self,
        cx: &mut StepCtx<'_>,
        tool: &str,
        arguments: Value,
    ) -> Result<Step, SkillError> {
        let name = tool.split_once('/').map_or(tool, |(_, name)| name);
        let at = cx.now().await?;
        let step = |answer: &str, reason: Option<&str>| Step {
            tool: name.to_owned(),
            answer: answer.to_owned(),
            reason: reason.map(str::to_owned),
            at,
        };
        if !self.tools.iter().any(|granted| granted == tool) {
            return Ok(step("refused", Some("not_granted")));
        }
        let said = self.call(cx, tool, arguments).await?;
        Ok(if let Some(outcome) = said["outcome"].as_str() {
            step(outcome, said["reason"].as_str())
        } else if let Some(code) = said["code"].as_str() {
            step("refused", Some(code))
        } else {
            step("prepared", None)
        })
    }
}

/// What a service answered, or a failed run: nothing is guessed from an answer
/// that cannot be read.
fn understood<T: DeserializeOwned>(tool: &str, said: Value) -> Result<T, SkillError> {
    serde_json::from_value(said)
        .map_err(|error| SkillError::Other(format!("{tool} answered something else: {error}")))
}

/// SHA-256 of a JSON value; its objects' keys are in order.
#[must_use]
pub fn digest(value: &Value) -> String {
    hex::encode(Sha256::digest(value.to_string().as_bytes()))
}

/// What a run was asked, or a failed run.
fn asked<T: DeserializeOwned>(input: &Tainted<Value>) -> Result<T, SkillError> {
    serde_json::from_value(input.peek().clone())
        .map_err(|error| SkillError::Input(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // 071-agents-do-the-work/SR-501
    #[test]
    fn sr_501_an_answer_an_agent_cannot_read_fails_its_run() {
        let read = |said| understood::<tariff::Offers>("csmsd/offers", said);
        assert!(read(json!({ "offers": [] })).is_ok());
        for said in [
            json!({}),
            json!(null),
            json!({ "offers": [{ "evse": "nowhere" }] }),
        ] {
            let failed = read(said).unwrap_err().to_string();
            assert!(
                failed.contains("csmsd/offers answered something else"),
                "{failed}"
            );
        }
    }
}
