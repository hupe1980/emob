//! emob's agents in the demo: `agentd` runs the five, CP-1 reports a fault,
//! `station_recovery` resets it and sees it come back. The same agent asks for a remote
//! start, which no manifest grants.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use agentd::finding::Outcome;
use agentd::skills::station::Pace;
use agentd::worker::{Rhythm, STATION};
use anyhow::{Context as _, Result};
use emob_service::agent::{AgentKey, Call};

use super::station::Wire;
use super::story::Clock;

/// The error code CP-1 reports.
const FAULT: &str = "InternalError";

/// The agents, each a client at the provider.
pub(super) fn names() -> Vec<String> {
    let shipped = agentd::manifest::SHIPPED.iter();
    shipped.map(|agent| agent.name.to_owned()).collect()
}

/// The variable that holds an agent's client secret.
pub(super) fn secret(name: &str) -> String {
    format!("{}_CLIENT_SECRET", name.to_uppercase())
}

/// The variable that holds the key an agent signs with.
pub(super) fn signing(name: &str) -> String {
    format!("{}_SIGNING_KEY", name.to_uppercase())
}

/// The seed of an agent's own key, minted for this run.
pub(super) fn seed(name: &str) -> &'static str {
    static SEEDS: LazyLock<BTreeMap<String, String>> = LazyLock::new(|| {
        let mint = |name| (name, emob_service::head::SigningKey::generate());
        names().into_iter().map(mint).collect()
    });
    &SEEDS[name]
}

/// An agent's own key.
pub(super) fn key(name: &str) -> AgentKey {
    AgentKey::read(seed(name)).expect("a seed")
}

/// Seconds where a deployment has minutes.
pub(super) const RHYTHM: Rhythm = Rhythm {
    review: Duration::from_secs(5),
    tick: Duration::from_millis(100),
    lease: Duration::from_secs(10),
    pace: Pace {
        report: Duration::from_secs(1),
        look: Duration::from_secs(1),
        looks: 10,
        backoff: Duration::from_secs(1),
        attempts: 2,
        quiet: Duration::from_hours(1),
    },
};

/// What the gate answered: `outcome` and `reason`.
pub(super) type Answer = (String, Option<String>);

/// Ask the gate for a remote start of `station` with `station_recovery`'s own
/// token and signature.
pub(super) async fn start(csmsd: SocketAddr, token: &str, station: &str) -> Result<Answer> {
    let body = serde_json::json!({
        "case": "DEMO-1", "tool": "remote_start", "station": station, "arguments": {}
    })
    .to_string();
    let call = Call {
        path: "/v1/csmsd/agent/calls",
        once: "demo-start",
        body: body.as_bytes(),
    };
    let signed = key(STATION).sign(STATION, &call, emob_service::system_clock()());
    let mut request = reqwest::Client::new()
        .post(format!("http://{csmsd}{}", call.path))
        .bearer_auth(token);
    for (name, value) in signed {
        request = request.header(name, value);
    }
    let answer: serde_json::Value = request
        .body(body.clone())
        .send()
        .await?
        .error_for_status()?
        .json()
        .await
        .context("the agent's remote start")?;
    Ok((
        answer["outcome"].as_str().unwrap_or_default().to_owned(),
        answer["reason"].as_str().map(ToOwned::to_owned),
    ))
}

/// CP-1 reports a fault and does what it is told until the agent is done: a
/// reset brings it back. The commands it got, and how the agent's work ended.
pub(super) async fn recover(
    wire: &Wire,
    clock: &Clock,
    agentd: &agentd::daemon::Running,
) -> Result<(Vec<String>, Option<Outcome>)> {
    say(wire, clock, ("Faulted", FAULT)).await?;
    let (mut seen, mut state) = (0, ("Faulted", FAULT));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let asked = wire.asked();
        for action in &asked[seen..] {
            if action == "Reset" {
                state = ("Available", "NoError");
            }
            // After a restart, and when it is asked, a station says how it is.
            say(wire, clock, state).await?;
        }
        seen = asked.len();
        let ended = agentd.agentd.with_state(|state| {
            let mut done = state.done.iter();
            // A question for its status alone ends as `Left` or `Healthy`.
            done.find(|done| {
                done.agent == STATION
                    && done.subject == wire.identity
                    && matches!(done.outcome, Outcome::Recovered | Outcome::HandedOver)
            })
            .map(|done| done.outcome)
        });
        if ended.is_some() || Instant::now() > deadline {
            return Ok((asked, ended));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Report `state` a second after what was said before it: two reports of one
/// instant would contradict each other.
async fn say(wire: &Wire, clock: &Clock, (status, error): (&str, &str)) -> Result<()> {
    clock.reach(clock.now() + time::Duration::SECOND).await;
    wire.status(clock.now(), status, error).await
}

/// What the demo prints of it.
pub(super) fn told(
    station: &str,
    (asked, ended): &(Vec<String>, Option<Outcome>),
    (outcome, reason): &Answer,
) -> String {
    let resets = asked.iter().filter(|action| *action == "Reset").count();
    let ended = match ended {
        Some(Outcome::Recovered) => "available again, nobody was called",
        Some(_) => "not recovered: see Heute",
        None => "no end yet",
    };
    format!(
        "  🤖 agent {STATION} · {station} reported {FAULT} → {resets} reset → {ended} · its remote start was {outcome} ({})",
        reason.as_deref().unwrap_or("no reason")
    )
}

/// The kinds of `csmsd`'s facts about the agents' calls, without the questions for a
/// station's status: how many of those there are depends on the clock's jumps.
pub(super) fn acted(records: &[emob_service::journal::Record]) -> Vec<String> {
    let mut asked = std::collections::BTreeSet::new();
    let mut kinds = Vec::new();
    for record in records.iter().filter(|r| r.kind.starts_with("agent_")) {
        let fact: serde_json::Value = serde_json::from_str(&record.body).unwrap_or_default();
        let call = fact["call"].as_str().unwrap_or_default().to_owned();
        if fact["tool"] == "trigger_message" {
            asked.insert(call);
        } else if !asked.contains(&call) {
            kinds.push(record.kind.clone());
        }
    }
    kinds
}

/// What the gate answered, and what `csmsd` journalled of it, against what
/// the story should have produced; one sentence per difference.
pub(super) fn judge(
    (asked, ended): &(Vec<String>, Option<Outcome>),
    start: &Answer,
    journalled: &[String],
) -> Vec<String> {
    let mut failures = Vec::new();
    if *ended != Some(Outcome::Recovered) || asked.iter().filter(|a| *a == "Reset").count() != 1 {
        failures.push(format!(
            "spec 071: the agent recovers CP-1 with one reset: {asked:?}, {ended:?}"
        ));
    }
    if *start != ("refused".to_owned(), Some("not_granted".to_owned())) {
        failures.push(format!(
            "spec 064: the agent's remote start is refused as not granted: {start:?}"
        ));
    }
    let expected = [
        "agent_called",
        "agent_refused",
        "agent_called",
        "agent_sent",
        "agent_answered",
    ];
    if journalled != expected {
        failures.push(format!(
            "spec 064: csmsd journalled one call refused and one reset sent: {journalled:?}"
        ));
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_station_that_stays_faulted_or_a_start_that_was_sent_fails_by_name() {
        let recovered = (
            vec!["TriggerMessage".to_owned(), "Reset".to_owned()],
            Some(Outcome::Recovered),
        );
        let refused = ("refused".to_owned(), Some("not_granted".to_owned()));
        let journalled = [
            "agent_called",
            "agent_refused",
            "agent_called",
            "agent_sent",
            "agent_answered",
        ]
        .map(ToOwned::to_owned);
        assert!(judge(&recovered, &refused, &journalled).is_empty());
        assert!(
            told("CP-1", &recovered, &refused).contains("CP-1 reported InternalError → 1 reset")
        );
        let handed = (recovered.0.clone(), Some(Outcome::HandedOver));
        assert!(judge(&handed, &refused, &journalled)[0].contains("recovers CP-1"));
        let started = ("accepted".to_owned(), None);
        assert!(judge(&recovered, &started, &journalled)[0].contains("remote start is refused"));
        let mut sent = journalled;
        sent[1] = "agent_sent".to_owned();
        assert!(judge(&recovered, &refused, &sent)[0].contains("journalled"));
    }
}
