//! The agent's gate (spec 064): what an agent may ask a station for, and under
//! which manifest.
//!
//! An agent in `[[agents]]` holds a bearer token, a signing key and an
//! agentplane manifest. The manifest grants tools out of [`TOOLS`]; everything
//! else an agent could ask for is in [`UNGRANTED`], known to the gate so that
//! the refusal names the manifest.

pub mod guard;
pub mod manifest;
mod station;

/// The server name the tools are filed under: `tool://csmsd/<name>`.
pub const SERVER: &str = "csmsd";

/// The tools a manifest may grant.
pub const TOOLS: [&str; 3] = ["reset", "unlock_connector", "trigger_message"];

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

/// The most calls one agent is answered in an hour, sent or refused: each is
/// two facts and a signed run, so this bounds what a token can make `csmsd` keep.
pub const CALLS_PER_HOUR: usize = 120;

/// How long a call waits for the one before it; a silent station holds the
/// gate for [`crate::display::TIMEOUT`].
const WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// The source an agent's call is labelled with: `peer:agent:<name>`.
#[must_use]
pub fn source(agent: &str) -> String {
    format!("peer:agent:{agent}")
}

/// The capability an agent's manifest provides: `station.act.<name>`.
#[must_use]
pub fn capability(agent: &str) -> String {
    format!("station.act.{agent}")
}

/// An agent the estate lists, resolved: its credential and its manifest.
#[derive(Debug, Clone)]
pub struct Configured {
    /// Its name, party, token and key.
    pub credential: emob_service::estate::AgentCredential,
    /// Its manifest, as read at start.
    pub manifest: manifest::Loaded,
}

/// Resolve the estate's agents against the estate file's directory `dir`: the
/// one check `csmsd` starts with and `cargo xtask check` runs.
///
/// # Errors
///
/// What [`emob_service::estate::agents`] and [`manifest::load_all`] refuse, and
/// agents without `[csms] agent_store`.
pub fn configured(
    agents: &[emob_service::estate::Agent],
    csms: Option<&emob_service::estate::Csms>,
    dir: &std::path::Path,
    env: &emob_service::estate::Env,
    operators: &emob_service::Operators,
    service: Option<&emob_service::Secret>,
) -> Result<Vec<Configured>, emob_service::estate::EstateError> {
    use emob_service::estate::EstateError;
    if agents.is_empty() {
        return Ok(Vec::new());
    }
    if csms.and_then(|csms| csms.agent_store.as_ref()).is_none() {
        return Err(EstateError::Invalid {
            key: "csms.agent_store".to_owned(),
            reason: "an estate with `[[agents]]` names the file their signed records are kept in"
                .to_owned(),
        });
    }
    let credentials = emob_service::estate::agents(agents, dir, env, operators, service)?;
    let manifests = manifest::load_all(
        credentials
            .iter()
            .map(|agent| (agent.name.as_str(), agent.manifest.as_path())),
    )
    .map_err(|reason| EstateError::Invalid {
        key: "agents".to_owned(),
        reason,
    })?;
    Ok(credentials
        .into_iter()
        .zip(manifests)
        .map(|(credential, manifest)| Configured {
            credential,
            manifest,
        })
        .collect())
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

/// The skill every agent runs: ask for the tool the call names. The gate's
/// reading of the call decides; a call it refused is not read a second time.
/// Which tools answer is the manifest's to say, and agentplane's to enforce.
#[derive(Debug)]
struct Act {
    agent: String,
}

#[agentplane::prelude::async_trait]
impl agentplane::prelude::Skill for Act {
    fn descriptor(&self) -> agentplane::prelude::SkillDescriptor {
        agentplane::prelude::SkillDescriptor::new("act").provides(capability(&self.agent).as_str())
    }

    async fn invoke(
        &self,
        cx: &mut agentplane::prelude::StepCtx<'_>,
        input: agentplane::prelude::Tainted<serde_json::Value>,
    ) -> Result<agentplane::prelude::Outcome, agentplane::prelude::SkillError> {
        use agentplane::prelude::{Outcome, SkillError, Tainted};
        let text = |key: &str| input.peek().get(key).and_then(serde_json::Value::as_str);
        if let Some(reason) = text("refusal") {
            return Err(SkillError::Input(reason.to_owned()));
        }
        // Read without a refusal, the body is UTF-8 and `sent` is its bytes.
        let read = read(text("sent").unwrap_or_default().as_bytes());
        if let Some(reason) = read.refusal {
            return Err(SkillError::Input(reason.to_owned()));
        }
        let mut arguments = read.arguments;
        arguments.insert(
            "station".to_owned(),
            read.station.unwrap_or_default().into(),
        );
        let answer = cx
            .call_tool(
                agentplane::tools::ToolId::new(SERVER, read.tool.unwrap_or_default()),
                // A station's name and a command are no secret, and the
                // call stays in this process: public, from the agent.
                Tainted::with_label(
                    serde_json::Value::Object(arguments),
                    agentplane::core::Label::untrusted(agentplane::core::SourceId::new(source(
                        &self.agent,
                    )))
                    .with_sensitivity(agentplane::core::Sensitivity::Public),
                ),
            )
            .await?;
        Ok(Outcome::done(answer))
    }
}

struct Runner {
    key: String,
    /// When this agent called in the last hour: [`CALLS_PER_HOUR`] counts these.
    calls: std::sync::Mutex<std::collections::VecDeque<time::OffsetDateTime>>,
    manifest: manifest::Loaded,
    runtime: std::sync::Arc<agentplane::prelude::Runtime>,
}

/// The gate: every agent's runtime over one signed store.
pub struct Gate<J: emob_service::journal::Journal> {
    csms: std::sync::Arc<crate::Csmsd<J>>,
    agents: std::collections::BTreeMap<String, Runner>,
    /// One call at a time: the guard and the send it allows are one step.
    serial: tokio::sync::Mutex<()>,
    slot: std::sync::Arc<std::sync::Mutex<station::Slot>>,
    store: std::sync::Arc<agentplane::prelude::RedbStore>,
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
    /// The call's id: the one its journal facts and its signed record carry.
    pub call: String,
    /// `accepted`, `rejected`, `scheduled`, `not_supported`, `unknown` or `refused`.
    pub outcome: &'static str,
    /// Why, on `refused`.
    pub reason: Option<&'static str>,
}

impl<J: emob_service::journal::Journal + Send + Sync + 'static> Gate<J> {
    /// Open the signed store at `store` and build each agent's runtime.
    ///
    /// # Errors
    ///
    /// The store cannot be opened, or agentplane refuses a manifest.
    pub fn open(
        csms: std::sync::Arc<crate::Csmsd<J>>,
        agents: Vec<Configured>,
        store: &std::path::Path,
        limit: u32,
    ) -> Result<Self, String> {
        use agentplane::prelude::{RedbStore, Runtime};
        use agentplane::tools::{ToolCatalog, ToolId, ToolSafety};
        let mut keys: std::collections::BTreeMap<
            agentplane::core::Digest,
            std::sync::Arc<dyn agentplane::core::Signer>,
        > = std::collections::BTreeMap::new();
        for agent in &agents {
            let digest = agent
                .manifest
                .manifest
                .digest()
                .map_err(|error| format!("{}: {error}", agent.manifest.path.display()))?;
            keys.insert(
                digest,
                std::sync::Arc::new(agentplane::policy::Ed25519Signer::new(
                    agent.credential.public_key.clone(),
                    &agent.credential.seed,
                )),
            );
        }
        let opened = RedbStore::open(store)
            .and_then(|opened| opened.signing_by_agent(keys))
            .map_err(|error| format!("{}: {error}", store.display()))?;
        let store = std::sync::Arc::new(opened);
        let slot = std::sync::Arc::new(std::sync::Mutex::new(station::Slot::default()));
        let mut runners = std::collections::BTreeMap::new();
        for Configured {
            credential,
            manifest,
        } in agents
        {
            let name = credential.name.clone();
            let actor = emob_service::Actor::agent(&name).map_err(|error| error.to_string())?;
            // Every tool an agent could name is in the catalogue under the
            // same source rule, so one the manifest leaves out is refused by
            // the manifest and not for being unheard of.
            let mut catalog = ToolCatalog::from_manifest(&manifest.manifest);
            for tool in TOOLS.into_iter().chain(UNGRANTED) {
                let id = ToolId::new(SERVER, tool);
                if catalog.safety(&id).is_none() {
                    catalog = catalog.allow(
                        id,
                        ToolSafety::default().protect(
                            agentplane::core::ProtectedField::from_sources(
                                "",
                                [agentplane::core::SourceId::new(source(&name))],
                            ),
                        ),
                    );
                }
            }
            let client = std::sync::Arc::new(station::Station {
                csms: std::sync::Arc::clone(&csms),
                agent: name.clone(),
                actor,
                party: credential.party.clone(),
                limit,
                slot: std::sync::Arc::clone(&slot),
            });
            let runtime = Runtime::builder_on(std::sync::Arc::clone(&store))
                .tools(std::sync::Arc::new(catalog), client)
                .agent(
                    agentplane::runtime::Agent::new(&manifest.manifest).skill(Act {
                        agent: name.clone(),
                    }),
                )
                .try_build()
                .map_err(|error| format!("{}: {error}", manifest.path.display()))?;
            runners.insert(
                name,
                Runner {
                    key: credential.public_key,
                    calls: std::sync::Mutex::default(),
                    manifest,
                    runtime,
                },
            );
        }
        Ok(Self {
            csms,
            agents: runners,
            serial: tokio::sync::Mutex::new(()),
            slot,
            store,
        })
    }

    /// The signed store: each call is a run there, under its agent's key.
    #[must_use]
    pub fn store(&self) -> std::sync::Arc<agentplane::prelude::RedbStore> {
        std::sync::Arc::clone(&self.store)
    }

    /// Take `agent`'s call as sent and answer it.
    ///
    /// # Errors
    ///
    /// [`Unanswered`]: the agent is past its hour, the gate is busy, the body
    /// is too long, or a record could not be written. Then nothing is sent, or
    /// the answer of a command already sent is lost and the station stays held.
    pub async fn call(&self, agent: &str, body: &[u8]) -> Result<Answered, Unanswered> {
        use crate::journal::Event;
        use agentplane::prelude::Tainted;
        let unrecorded = |error: String| Unanswered::Unrecorded(error);
        let runner = self
            .agents
            .get(agent)
            .ok_or_else(|| unrecorded(format!("{agent} is not an agent of this estate")))?;
        let actor =
            emob_service::Actor::agent(agent).map_err(|error| unrecorded(error.to_string()))?;
        // Before anything is recorded: a call past the hour leaves nothing behind.
        {
            let now = self.csms.now();
            let mut calls = crate::lock(&runner.calls);
            while calls
                .front()
                .is_some_and(|earlier| now - *earlier >= time::Duration::HOUR)
            {
                calls.pop_front();
            }
            if calls.len() >= CALLS_PER_HOUR {
                return Err(Unanswered::Busy);
            }
            calls.push_back(now);
        }
        let Ok(_one) = tokio::time::timeout(WAIT, self.serial.lock()).await else {
            return Err(Unanswered::Busy);
        };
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
            key: runner.key.clone(),
            at: now,
        })?;
        if long {
            refused("malformed")?;
            return Err(Unanswered::TooLarge);
        }
        // These two are in the journal only: a run would be signed under the
        // manifest as loaded, or under a key the case was not opened with.
        if manifest::file_digest(&runner.manifest.path).ok() != Some(runner.manifest.file) {
            return refused("manifest_changed");
        }
        if let Some(case) = &read.case {
            let first = self.csms.with_state(|state| {
                state
                    .agents
                    .cases
                    .get(&(agent.to_owned(), case.clone()))
                    .cloned()
            });
            if first.is_some_and(|first| first != runner.key) {
                return refused("key_changed");
            }
        }
        *crate::lock(&self.slot) = station::Slot {
            call: call.clone(),
            case: read.case.clone().unwrap_or_default(),
            key: runner.key.clone(),
            verdict: None,
        };
        let label = agentplane::core::SourceId::new(source(agent));
        let input = Tainted::from_source(
            serde_json::json!({
                "call": call,
                "agent": agent,
                "sent": sent,
                "refusal": read.refusal,
            }),
            label,
        );
        let mut terms = agentplane::runtime::RunTerms::default().admitted_by(actor.to_string());
        if let Some(case) = &read.case {
            // One key: agentplane joins the first open case that matches any.
            terms = terms.correlated("case", &[case_key(agent, case)]);
        }
        let ran = runner
            .runtime
            .start(capability(agent).as_str(), input)
            .terms(terms)
            .run()
            .await;
        let verdict = crate::lock(&self.slot).verdict.take();
        if let Err(error) = &ran {
            tracing::error!(%agent, %call, %error, "the signed record of an agent's call is incomplete");
        }
        let granted = read.tool.as_deref().is_some_and(|tool| {
            let reference = format!("tool://{SERVER}/{tool}");
            let grants = &runner.manifest.manifest.spec.tools;
            grants.iter().any(|grant| grant.reference == reference)
        });
        match concluded(verdict, ran.is_ok(), &read, granted) {
            Concluded::Outcome(outcome) => Ok(Answered {
                call,
                outcome,
                reason: None,
            }),
            Concluded::Refused(reason) => {
                if granted && reason == "not_granted" {
                    tracing::error!(%agent, %call, "agentplane refused a granted call");
                }
                refused(reason)
            }
            Concluded::Unrecorded => {
                // The journal says why nothing was sent; the caller gets no answer.
                refused("unrecorded").ok();
                Err(unrecorded(format!("{call}: a record could not be written")))
            }
        }
    }
}

/// The one key a run is bound to its case with: the agent's name is
/// `[a-z0-9_]`, so two agents' cases never meet.
fn case_key(agent: &str, case: &str) -> agentplane::core::CorrelationKey {
    agentplane::core::CorrelationKey::new("case", format!("{agent}/{case}"))
}

/// Why a call got no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unanswered {
    /// The agent is past [`CALLS_PER_HOUR`], or the call before it holds the
    /// gate: 429, and nothing is recorded.
    Busy,
    /// The body is past [`BODY`]: 413, journalled with what fits.
    TooLarge,
    /// A record could not be written: 503.
    Unrecorded(String),
}

/// What a finished run comes to.
#[derive(Debug, PartialEq, Eq)]
enum Concluded {
    /// The station's word, or `unknown`.
    Outcome(&'static str),
    /// Not sent, and why.
    Refused(&'static str),
    /// Not sent, and no record says so.
    Unrecorded,
}

/// A sent command's word stands even when the run's record is incomplete; a
/// run that left no verdict was stopped by the store (`recorded` is false),
/// by the gate's reading, or by the manifest.
fn concluded(
    verdict: Option<station::Verdict>,
    recorded: bool,
    read: &Read,
    granted: bool,
) -> Concluded {
    match (verdict, read.refusal) {
        (Some(station::Verdict::Outcome(outcome)), _) => Concluded::Outcome(outcome),
        (Some(station::Verdict::Refused(reason)), _) => Concluded::Refused(reason),
        (Some(station::Verdict::Unrecorded), _) => Concluded::Unrecorded,
        (None, _) if !recorded => Concluded::Unrecorded,
        (None, Some(reason)) => Concluded::Refused(reason),
        (None, None) if granted && read.tool.as_deref() == Some("trigger_message") => {
            Concluded::Refused("message_not_allowed")
        }
        (None, None) => Concluded::Refused("not_granted"),
    }
}

/// `POST /v1/csmsd/agent/calls`, behind the agents' tokens. Without a gate
/// (an estate without `[[agents]]`) every bearer is answered 401.
pub fn router<J: emob_service::journal::Journal + Send + Sync + 'static>(
    gate: Option<std::sync::Arc<Gate<J>>>,
    tokens: Vec<(emob_service::Actor, emob_service::Token)>,
) -> axum::Router {
    use axum::http::StatusCode;
    use axum::response::IntoResponse as _;
    let routes = axum::Router::new().route(
        "/v1/csmsd/agent/calls",
        axum::routing::post(
            |axum::Extension(actor): axum::Extension<emob_service::Actor>,
             body: axum::body::Bytes| async move {
                let (Some(gate), emob_service::Actor::Agent(agent)) = (gate, actor) else {
                    return StatusCode::UNAUTHORIZED.into_response();
                };
                match gate.call(&agent, &body).await {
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
    emob_service::serve::agent_only(routes, tokens)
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

    // 064-the-estate-among-others/SR-459
    #[test]
    fn sr_459_a_case_is_bound_by_one_key_per_agent() {
        assert_ne!(case_key("support", "T-1"), case_key("field", "T-1"));
        assert_ne!(case_key("support", "T-1"), case_key("support", "T-2"));
        assert_eq!(case_key("support", "T-1"), case_key("support", "T-1"));
    }

    // 064-the-estate-among-others/SR-460
    #[test]
    fn sr_460_a_record_that_cannot_be_written_refuses_the_call() {
        use station::Verdict;
        let granted = call(r#"{"case":"T-1","tool":"reset","station":"CP-1","arguments":{}}"#);
        // The store failed before the tool was reached, or the journal at the intent.
        assert_eq!(
            concluded(None, false, &granted, true),
            Concluded::Unrecorded
        );
        assert_eq!(
            concluded(Some(Verdict::Unrecorded), true, &granted, true),
            Concluded::Unrecorded
        );
        // A command that left keeps its word though the run's record is incomplete.
        assert_eq!(
            concluded(Some(Verdict::Outcome("unknown")), false, &granted, true),
            Concluded::Outcome("unknown")
        );
        assert_eq!(
            concluded(Some(Verdict::Refused("limit")), true, &granted, true),
            Concluded::Refused("limit")
        );
        assert_eq!(
            concluded(None, true, &granted, false),
            Concluded::Refused("not_granted")
        );
        let firmware = call(
            r#"{"case":"T-1","tool":"trigger_message","station":"CP-1","arguments":{"message":"FirmwareStatusNotification"}}"#,
        );
        assert_eq!(
            concluded(None, true, &firmware, true),
            Concluded::Refused("message_not_allowed")
        );
        let malformed = call("not json");
        assert_eq!(
            concluded(None, true, &malformed, false),
            Concluded::Refused("malformed")
        );
    }
}
