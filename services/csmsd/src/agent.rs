//! The agents' gate: what an agent may ask a station for, what it may read here, and under
//! which manifest. Whatever runs the agent, emob's `agentd` or a partner's runtime, comes
//! through it under its own identity.
//!
//! An agent in `[[agents]]` holds its own client at the staff provider and an agentplane
//! manifest. The manifest grants tools out of [`TOOLS`] and [`READS`]; everything else an agent
//! could ask for is in [`UNGRANTED`], known to the gate so that the refusal names the manifest.
//!
//! The gate is a check and a record, not a runtime: each call is a fact in `csmsd`'s signed
//! journal, before anything is sent, with what became of it and with the agent's own signature
//! over it ([`emob_service::agent`]).

pub mod guard;
pub mod manifest;
pub mod read;
mod station;

use emob_service::agent::{Call, Hour, Proof, Unsigned};

/// The server name the tools are filed under: `tool://csmsd/<name>`.
pub const SERVER: &str = "csmsd";

/// The tools a manifest may grant.
pub const TOOLS: [&str; 3] = ["reset", "unlock_connector", "trigger_message"];

/// What a manifest may let an agent read here (`read`).
pub const READS: [&str; 3] = ["stations", "refusals", "offers"];

/// What an agent may ask for and no manifest may grant.
pub const UNGRANTED: [&str; 7] = [
    "set_tariff",
    "authorize",
    "remote_start",
    "remote_stop",
    "update_firmware",
    "reserve",
    "change_availability",
];

/// The most a call's body holds, in bytes.
pub const BODY: usize = 4096;

/// The most characters a case, a tool or a station is named with.
pub const NAMED: usize = 64;

/// How long a call waits for the one before it; a silent station holds the
/// gate for [`crate::display::TIMEOUT`].
const WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The source a manifest names for an agent's own calls: `peer:agent:<name>`.
#[must_use]
pub fn source(agent: &str) -> String {
    format!("peer:agent:{agent}")
}

/// An agent the estate lists, resolved: its credential and its manifest.
#[derive(Debug, Clone)]
pub struct Configured {
    /// Its name, party and client.
    pub credential: emob_service::estate::AgentCredential,
    /// Its manifest, as read at start.
    pub manifest: manifest::Loaded,
}

/// Resolve the estate's agents against the estate file's directory `dir`: the
/// one check `csmsd` starts with and `cargo xtask check` runs.
///
/// # Errors
///
/// What [`emob_service::estate::agents`] and [`manifest::load_all`] refuse, and an
/// agent whose manifest grants a command and that names no `public_key`.
pub fn configured(
    agents: &[emob_service::estate::Agent],
    dir: &std::path::Path,
) -> Result<Vec<Configured>, emob_service::estate::EstateError> {
    use emob_service::estate::EstateError;
    let credentials = emob_service::estate::agents(agents, dir)?;
    let manifests = manifest::load_all(
        credentials
            .iter()
            .map(|agent| (agent.name.as_str(), agent.manifest.as_deref())),
    )
    .map_err(|reason| EstateError::Invalid {
        key: "agents".to_owned(),
        reason,
    })?;
    for (index, (credential, manifest)) in credentials.iter().zip(&manifests).enumerate() {
        if let (None, Some(command)) = (credential.public_key, manifest.command()) {
            return Err(EstateError::Invalid {
                key: format!("agents[{index}].public_key"),
                reason: format!(
                    "missing: {} is granted {command}, and signs each command with its own key",
                    credential.name
                ),
            });
        }
    }
    Ok(credentials
        .into_iter()
        .zip(manifests)
        .map(|(credential, manifest)| Configured {
            credential,
            manifest,
        })
        .collect())
}

/// How the agents sign in: each under its own client, at the staff's provider.
///
/// # Errors
///
/// Agents without a `[staff]` section or its `agent_audience`.
pub fn signed_in(
    agents: &[Configured],
    staff: Option<&emob_service::estate::Staff>,
    clock: emob_service::Clock,
) -> Result<emob_service::Agents, emob_service::estate::EstateError> {
    let mut listed = Vec::with_capacity(agents.len());
    for Configured { credential, .. } in agents {
        let actor = emob_service::Actor::agent(&credential.name).map_err(|error| {
            emob_service::estate::EstateError::Invalid {
                key: "agents.name".to_owned(),
                reason: error.to_string(),
            }
        })?;
        listed.push((credential.client_id.clone(), actor));
    }
    emob_service::Agents::of(staff, listed, clock)
}

/// A call as the gate read it: what it names, and why it goes no further.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Read {
    /// The case, 1 to [`NAMED`] characters.
    pub case: Option<String>,
    /// The tool, within the same bound.
    pub tool: Option<String>,
    /// The station, within the same bound.
    pub station: Option<String>,
    /// The tool's arguments.
    pub arguments: serde_json::Map<String, serde_json::Value>,
    /// `malformed`, `repeated_key`, `no_case` or `unknown_tool`.
    pub refusal: Option<&'static str>,
}

/// JSON in which no object names a key twice and no number has a fraction:
/// serde refuses a type a visitor has no method for.
struct Strict(serde_json::Value);

impl<'de> serde::Deserialize<'de> for Strict {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Strict;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("JSON")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_str<E>(self, v: &str) -> Result<Strict, E> {
                Ok(Strict(v.into()))
            }
            fn visit_unit<E>(self) -> Result<Strict, E> {
                Ok(Strict(serde_json::Value::Null))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<Strict, A::Error> {
                let mut items = Vec::new();
                while let Some(Strict(item)) = seq.next_element()? {
                    items.push(item);
                }
                Ok(Strict(items.into()))
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Strict, A::Error> {
                let mut object = serde_json::Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    let Strict(value) = map.next_value()?;
                    if object.insert(key, value).is_some() {
                        return Err(serde::de::Error::custom(REPEATED));
                    }
                }
                Ok(Strict(object.into()))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

const REPEATED: &str = "repeated_key";

/// Read a call as sent. What it names within [`NAMED`] characters is kept
/// beside the refusal, so the record says what was asked for.
#[must_use]
pub fn read(body: &[u8]) -> Read {
    let malformed = |read: Read| Read {
        refusal: Some("malformed"),
        ..read
    };
    let mut object = match serde_json::from_slice::<Strict>(body) {
        Ok(Strict(serde_json::Value::Object(object))) => object,
        Ok(_) => return malformed(Read::default()),
        Err(error) if error.to_string().starts_with(REPEATED) => {
            return Read {
                refusal: Some(REPEATED),
                ..Read::default()
            };
        }
        Err(_) => return malformed(Read::default()),
    };
    let mut text = |key: &str| match object.remove(key) {
        Some(serde_json::Value::String(text)) if (1..=NAMED).contains(&text.chars().count()) => {
            Some(text)
        }
        _ => None,
    };
    let mut read = Read {
        case: text("case"),
        tool: text("tool"),
        station: text("station"),
        ..Read::default()
    };
    match object.remove("arguments") {
        Some(serde_json::Value::Object(arguments)) => read.arguments = arguments,
        _ => return malformed(read),
    }
    if !object.is_empty() {
        return malformed(read);
    }
    if read.case.is_none() {
        read.refusal = Some("no_case");
        return read;
    }
    let (Some(tool), Some(_)) = (read.tool.as_deref(), read.station.as_ref()) else {
        return malformed(read);
    };
    let one = |key: &str| {
        (read.arguments.len() == 1)
            .then(|| read.arguments.get(key))
            .flatten()
    };
    let shaped = match tool {
        "reset" => read.arguments.is_empty(),
        "unlock_connector" => {
            one("connector").and_then(serde_json::Value::as_i64)
                == Some(i64::from(emob_ocpp::command::CONNECTOR))
        }
        "trigger_message" => one("message").is_some_and(serde_json::Value::is_string),
        tool if UNGRANTED.contains(&tool) => true,
        _ => {
            read.refusal = Some("unknown_tool");
            return read;
        }
    };
    if shaped { read } else { malformed(read) }
}

struct Runner {
    party: emob_core::PartyId,
    /// The key its signatures are checked with.
    public_key: Option<emob_service::agent::PublicKey>,
    calls: Hour,
    manifest: manifest::Loaded,
}

/// How much the agents may send in an hour.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Commands to one station.
    pub station: u32,
    /// Resets and unlocks, all stations together.
    pub interventions: u32,
}

/// The gate: every agent, and the stations it may reach.
pub struct Gate<J: emob_service::journal::Journal> {
    csms: std::sync::Arc<crate::Csmsd<J>>,
    agents: std::collections::BTreeMap<String, Runner>,
    /// One call at a time: the guard and the send it allows are one step.
    serial: tokio::sync::Mutex<()>,
    limits: Limits,
}

impl<J: emob_service::journal::Journal> core::fmt::Debug for Gate<J> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Gate")
            .field("agents", &self.agents.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// What the gate answers an authenticated agent.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Answered {
    /// The call's id: the one its journal facts carry.
    pub call: String,
    /// `accepted`, `rejected`, `scheduled`, `not_supported`, `unknown` or `refused`.
    pub outcome: &'static str,
    /// Why, on `refused`.
    pub reason: Option<&'static str>,
}

impl<J: emob_service::journal::Journal + Send + Sync + 'static> Gate<J> {
    /// The gate for `agents`.
    #[must_use]
    pub fn new(
        csms: std::sync::Arc<crate::Csmsd<J>>,
        agents: Vec<Configured>,
        limits: Limits,
    ) -> Self {
        let agents = agents.into_iter().map(|agent| {
            let runner = Runner {
                party: agent.credential.party,
                public_key: agent.credential.public_key,
                calls: Hour::default(),
                manifest: agent.manifest,
            };
            (agent.credential.name, runner)
        });
        Self {
            csms,
            agents: agents.collect(),
            serial: tokio::sync::Mutex::new(()),
            limits,
        }
    }

    /// Check the signature on `agent`'s call, by the system clock.
    ///
    /// # Errors
    ///
    /// Why it does not count.
    pub fn signed(
        &self,
        agent: &str,
        headers: &axum::http::HeaderMap,
        call: &Call<'_>,
    ) -> Result<Proof, Unsigned> {
        emob_service::agent::check(
            agent,
            self.agents.get(agent).and_then(|runner| runner.public_key),
            headers,
            call,
            emob_service::system_clock()(),
        )
    }

    /// Take `agent`'s call as sent and answer it.
    ///
    /// # Errors
    ///
    /// [`Unanswered`]: the agent is past its hour, the gate is busy, the body
    /// is too long, or a record could not be written. Then nothing is sent, or
    /// the answer of a command already sent is lost and the station stays held.
    ///
    /// Under a key in `once` the agent already sent a command with, that
    /// command's answer is given again: `unknown` while the station owes it.
    pub async fn call(
        &self,
        agent: &str,
        once: &str,
        signed: Result<Proof, Unsigned>,
        body: &[u8],
    ) -> Result<Answered, Unanswered> {
        use crate::journal::Event;
        let unrecorded = |error: String| Unanswered::Unrecorded(error);
        let runner = self
            .agents
            .get(agent)
            .ok_or_else(|| unrecorded(format!("{agent} is not an agent of this estate")))?;
        let actor =
            emob_service::Actor::agent(agent).map_err(|error| unrecorded(error.to_string()))?;
        // Before anything is recorded: a call past the hour leaves nothing behind.
        if !runner.calls.takes(self.csms.now()) {
            return Err(Unanswered::Busy);
        }
        let Ok(_one) = tokio::time::timeout(WAIT, self.serial.lock()).await else {
            return Err(Unanswered::Busy);
        };
        // Inside the gate, so a command still under way has been concluded.
        // Only a call the agent signed is told what came of the first one.
        if let Some(first) = signed.is_ok().then_some(once).and_then(|once| {
            self.csms
                .with_state(|state| state.agents.under(agent, once).cloned())
        }) {
            return Ok(Answered {
                call: first.call,
                outcome: match first.outcome.as_deref() {
                    Some("accepted") => "accepted",
                    Some("rejected") => "rejected",
                    Some("scheduled") => "scheduled",
                    Some("not_supported") => "not_supported",
                    // Handed over and never sent: the station was gone.
                    Some("refused") => "refused",
                    _ => guard::UNKNOWN,
                },
                reason: (first.outcome.as_deref() == Some("refused")).then_some("offline"),
            });
        }
        let now = self.csms.now();
        let call = format!("{agent}-{:x}", now.unix_timestamp_nanos());
        let record = |event| {
            self.csms
                .record(&actor, event)
                .map_err(|error| unrecorded(format!("{error:?}")))
        };
        let refused = |reason: &'static str| {
            record(Event::AgentRefused {
                agent: agent.to_owned(),
                call: call.clone(),
                reason: reason.to_owned(),
                at: self.csms.now(),
            })?;
            Ok(Answered {
                call: call.clone(),
                outcome: "refused",
                reason: Some(reason),
            })
        };
        let long = body.len() > BODY;
        let read = if long {
            Read {
                refusal: Some("malformed"),
                ..Read::default()
            }
        } else {
            read(body)
        };
        // The call as sent, in the journal whatever becomes of it.
        let sent = String::from_utf8_lossy(&body[..body.len().min(BODY)]).into_owned();
        record(Event::AgentCalled {
            agent: agent.to_owned(),
            call: call.clone(),
            case: read.case.clone(),
            tool: read.tool.clone(),
            station: read.station.clone(),
            sent: sent.clone(),
            manifest: hex::encode(runner.manifest.digest),
            signed: signed.as_ref().ok().cloned(),
            at: now,
        })?;
        if let Err(unsigned) = signed {
            return refused(unsigned.code());
        }
        if long {
            refused("malformed")?;
            return Err(Unanswered::TooLarge);
        }
        if self
            .csms
            .with_state(|state| state.agents.paused.contains_key(agent))
        {
            return refused("paused");
        }
        // The limits are the ones csmsd started with, or none at all.
        if !runner.manifest.unchanged() {
            return refused("manifest_changed");
        }
        if let Some(reason) = read.refusal {
            return refused(reason);
        }
        let (Some(case), Some(tool), Some(station)) = (read.case, read.tool, read.station) else {
            return refused("malformed");
        };
        if !runner.manifest.grants(&format!("{SERVER}/{tool}")) {
            return refused("not_granted");
        }
        let command = station::Command {
            agent,
            actor: &actor,
            party: &runner.party,
            call: &call,
            case,
            tool,
            station,
            message: read
                .arguments
                .get("message")
                .and_then(serde_json::Value::as_str),
            once,
        };
        match self.command(command).await {
            station::Verdict::Outcome(outcome) => Ok(Answered {
                call: call.clone(),
                outcome,
                reason: None,
            }),
            station::Verdict::Refused(reason) => refused(reason),
            station::Verdict::Unrecorded => {
                // The journal says why nothing was sent; the caller gets no answer.
                refused("unrecorded").ok();
                Err(unrecorded(format!("{call}: a record could not be written")))
            }
        }
    }
}

/// Why a call got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unanswered {
    /// The agent is past [`emob_service::agent::CALLS_PER_HOUR`], or the call before it holds the
    /// gate: 429, and nothing is recorded.
    Busy,
    /// The body is past [`BODY`]: 413, journalled with what fits.
    TooLarge,
    /// A record could not be written: 503.
    Unrecorded(String),
}

/// What the agents reach, behind their sign-in: `POST /v1/csmsd/agent/calls`
/// and the reads of [`mod@read`]. Without a gate (an estate without `[[agents]]`)
/// every bearer is answered 401.
pub fn router<J: emob_service::journal::Journal + Send + Sync + 'static>(
    gate: Option<std::sync::Arc<Gate<J>>>,
    agents: emob_service::Agents,
) -> axum::Router {
    use axum::http::StatusCode;
    use axum::response::IntoResponse as _;
    let calls = gate.clone();
    let routes = axum::Router::new().route(
        "/v1/csmsd/agent/calls",
        axum::routing::post(
            |axum::Extension(actor): axum::Extension<emob_service::Actor>,
             uri: axum::http::Uri,
             headers: axum::http::HeaderMap,
             body: axum::body::Bytes| async move {
                let (Some(gate), emob_service::Actor::Agent(agent)) = (calls, actor) else {
                    return StatusCode::UNAUTHORIZED.into_response();
                };
                let Some(once) = emob_service::agent::once(&headers).map(str::to_owned) else {
                    return StatusCode::BAD_REQUEST.into_response();
                };
                let asked = Call {
                    path: uri.path(),
                    once: &once,
                    body: &body,
                };
                let signed = gate.signed(&agent, &headers, &asked);
                // Its own task: the station's answer is recorded although the
                // agent that asked is gone.
                let caller = agent.clone();
                let call =
                    tokio::spawn(async move { gate.call(&caller, &once, signed, &body).await });
                let Ok(answered) = call.await else {
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                };
                match answered {
                    Ok(answered) => axum::Json(answered).into_response(),
                    Err(Unanswered::Busy) => StatusCode::TOO_MANY_REQUESTS.into_response(),
                    Err(Unanswered::TooLarge) => StatusCode::PAYLOAD_TOO_LARGE.into_response(),
                    Err(Unanswered::Unrecorded(error)) => {
                        tracing::error!(%agent, %error, "an agent's call could not be recorded");
                        StatusCode::SERVICE_UNAVAILABLE.into_response()
                    }
                }
            },
        ),
    );
    emob_service::serve::agent_only(routes.merge(read::routes(gate)), agents)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(body: &str) -> Read {
        read(body.as_bytes())
    }

    // 064-the-estate-among-others/SR-455
    #[test]
    fn sr_455_a_call_is_read_once_and_names_only_what_is_bounded() {
        let reset = call(r#"{"case":"T-1","tool":"reset","station":"CP-1","arguments":{}}"#);
        assert_eq!(reset.refusal, None);
        // Not UTF-8 inside a string: the gate's reading, which the skill is handed.
        let invalid =
            read(b"{\"case\":\"T-\xff\",\"tool\":\"reset\",\"station\":\"CP-1\",\"arguments\":{}}");
        assert_eq!(
            (invalid.refusal, invalid.case, invalid.tool),
            (Some("malformed"), None, None)
        );
        // An over-long name is not kept, whatever else is wrong with the call.
        let long = "c".repeat(NAMED + 1);
        for body in [
            format!(r#"{{"case":"{long}","tool":"{long}","station":"{long}","arguments":1}}"#),
            format!(r#"{{"case":"{long}","tool":"{long}","station":"{long}","arguments":{{}}}}"#),
        ] {
            let read = call(&body);
            assert!(read.refusal.is_some(), "{body}");
            assert_eq!((read.case, read.tool, read.station), (None, None, None));
        }
        let kept = call(&format!(
            r#"{{"case":"{}","tool":"reset","station":"CP-1","arguments":{{}}}}"#,
            "c".repeat(NAMED)
        ));
        assert_eq!(kept.refusal, None);
    }
}
