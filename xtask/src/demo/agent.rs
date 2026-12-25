//! The agent that acts on a station through `csmsd`'s gate (spec 064): one
//! reset its manifest grants, one remote start no manifest can.

use std::path::Path;

use anyhow::{Context as _, Result};

/// The agent's name in `[[agents]]`.
pub(super) const NAME: &str = "support";
/// The variable its token is named by.
pub(super) const TOKEN_ENV: &str = "EMOB_AGENT_SUPPORT_TOKEN";

const MANIFEST: &str = include_str!("../../../deploy/agents/support.yaml");

/// Write the agent's key and manifest beside the estate; the key's public
/// half, for the estate to name.
pub(super) fn files(dir: &Path, seed: &str) -> Result<String> {
    super::write_private(&dir.join(format!("{NAME}.key")), seed)?;
    std::fs::write(dir.join(format!("{NAME}.yaml")), MANIFEST)
        .context("writing the agent's manifest")?;
    let seed: [u8; 32] = hex::decode(seed)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .context("the agent's key is a 32-byte seed in hex")?;
    emob_service::estate::agent_public_key(&seed).context("the agent's public key")
}

/// What the gate answered: `outcome` and `reason`.
pub(super) type Answer = (String, Option<String>);

/// Ask the gate for `tool` on `station`.
async fn call(
    csmsd: std::net::SocketAddr,
    token: &str,
    station: &str,
    tool: &str,
) -> Result<Answer> {
    let answer: serde_json::Value = reqwest::Client::new()
        .post(format!("http://{csmsd}/v1/csmsd/agent/calls"))
        .bearer_auth(token)
        .json(&serde_json::json!({
            "case": "DEMO-1", "tool": tool, "station": station, "arguments": {}
        }))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok((
        answer["outcome"].as_str().unwrap_or_default().to_owned(),
        answer["reason"].as_str().map(ToOwned::to_owned),
    ))
}

/// Play the agent's calls on `station`: a reset, then a remote start.
pub(super) async fn act(
    csmsd: std::net::SocketAddr,
    token: &str,
    station: &str,
) -> Result<[Answer; 2]> {
    Ok([
        call(csmsd, token, station, "reset")
            .await
            .context("the agent's reset")?,
        call(csmsd, token, station, "remote_start")
            .await
            .context("the agent's remote start")?,
    ])
}

/// The two calls as the demo prints them.
pub(super) fn told(station: &str, [reset, start]: &[Answer; 2]) -> String {
    let said = |(outcome, reason): &Answer| match reason {
        Some(reason) => format!("{outcome} ({reason})"),
        None => outcome.clone(),
    };
    format!(
        "  🤖 agent {NAME} · {station}  reset {} · remote start {} — the manifest grants no start",
        said(reset),
        said(start)
    )
}

/// What the gate answered, and what `csmsd` journalled of it, against what
/// the story should have produced; one sentence per difference.
pub(super) fn judge(answers: &[Answer; 2], journalled: &[String]) -> Vec<String> {
    let mut failures = Vec::new();
    if answers[0] != ("accepted".to_owned(), None) {
        failures.push(format!(
            "spec 064: the agent's reset is accepted by the station: {:?}",
            answers[0]
        ));
    }
    if answers[1] != ("refused".to_owned(), Some("not_granted".to_owned())) {
        failures.push(format!(
            "spec 064: the agent's remote start is refused as not granted: {:?}",
            answers[1]
        ));
    }
    let expected = [
        "agent_called",
        "agent_sent",
        "agent_answered",
        "agent_called",
        "agent_refused",
    ];
    if journalled != expected {
        failures.push(format!(
            "spec 064: csmsd journalled one command sent and one call refused: {journalled:?}"
        ));
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn as_told() -> ([Answer; 2], Vec<String>) {
        (
            [
                ("accepted".to_owned(), None),
                ("refused".to_owned(), Some("not_granted".to_owned())),
            ],
            [
                "agent_called",
                "agent_sent",
                "agent_answered",
                "agent_called",
                "agent_refused",
            ]
            .map(ToOwned::to_owned)
            .to_vec(),
        )
    }

    #[test]
    fn a_reset_that_was_not_accepted_or_a_start_that_was_sent_fails_by_name() {
        let (answers, journalled) = as_told();
        assert!(judge(&answers, &journalled).is_empty());
        assert_eq!(
            told("CP-1", &answers),
            "  🤖 agent support · CP-1  reset accepted · remote start refused (not_granted) — the manifest grants no start"
        );

        let mut unanswered = answers.clone();
        unanswered[0].0 = "unknown".to_owned();
        assert!(judge(&unanswered, &journalled)[0].contains("reset is accepted"));

        let mut started = answers.clone();
        started[1] = ("accepted".to_owned(), None);
        assert!(judge(&started, &journalled)[0].contains("remote start is refused"));

        let mut sent = journalled;
        sent[4] = "agent_sent".to_owned();
        assert!(judge(&answers, &sent)[0].contains("journalled"));
    }
}
