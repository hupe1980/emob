//! The one way out: each tool is a route of the service that owns the effect,
//! called with the agent's own token.
//!
//! It signs each command with the agent's own key, over the bytes it sends.
//! `agentd` checks the manifest before a call leaves and the service checks it
//! again on its side. Every command carries a key that stays the same when the
//! call is repeated, so a call whose answer was lost is asked again and not sent
//! again.

use std::collections::BTreeMap;
use std::time::Duration;

use agentplane::prelude::async_trait;
use agentplane::tools::{Destination, ToolClient, ToolError, ToolId};
use emob_service::agent::{AgentKey, Call};
use emob_service::config::Secret;
use emob_service::oidc::Provider;
use reqwest::StatusCode;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

/// How long a call may take: past the time `csmsd` waits for a station.
const TIMEOUT: Duration = Duration::from_secs(45);

/// How long before its end a token is no longer used, in seconds.
const EARLY: i64 = 30;

/// Who an agent is to the services.
#[derive(Debug)]
pub struct Credentials {
    /// Its name.
    pub agent: String,
    /// Where it signs in.
    pub provider: Provider,
    /// Its client secret there.
    pub secret: Secret,
    /// The key it signs its commands with; none for one that only reads.
    pub key: Option<AgentKey>,
}

/// An agent's credentials, and the token it holds.
struct Login {
    own: Credentials,
    token: tokio::sync::Mutex<Option<(Secret, i64)>>,
}

/// What reaches the services.
pub struct Gate {
    http: reqwest::Client,
    csmsd: String,
    billd: String,
    logins: BTreeMap<String, Login>,
}

impl core::fmt::Debug for Gate {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Gate")
            .field("agents", &self.logins.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// One request, made out of a tool and its arguments.
struct Ask {
    get: bool,
    url: String,
    body: Option<Value>,
}

impl Gate {
    /// The services at `csmsd` and `billd`, for the agents in `logins`.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn new(
        csmsd: &str,
        billd: &str,
        logins: impl IntoIterator<Item = Credentials>,
    ) -> anyhow::Result<Self> {
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .connect_timeout(Duration::from_secs(5))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            csmsd: csmsd.trim_end_matches('/').to_owned(),
            billd: billd.trim_end_matches('/').to_owned(),
            logins: logins
                .into_iter()
                .map(|own| {
                    let token = tokio::sync::Mutex::default();
                    (own.agent.clone(), Login { own, token })
                })
                .collect(),
        })
    }

    async fn token(&self, agent: &str, fresh: bool) -> Result<Secret, String> {
        let login = self
            .logins
            .get(agent)
            .ok_or_else(|| format!("{agent} has no sign-in"))?;
        // Tokens are judged by the system clock, a demo's clock never.
        let now = emob_service::system_clock()().unix_timestamp();
        let mut held = login.token.lock().await;
        if let Some((token, until)) = held.as_ref().filter(|_| !fresh)
            && now < until - EARLY
        {
            return Ok(token.clone());
        }
        let granted = login
            .own
            .provider
            .client_credentials(&login.own.secret, now)
            .await
            .map_err(|refused| refused.to_string())?;
        let token = granted.0.clone();
        *held = Some(granted);
        Ok(token)
    }

    fn ask(&self, tool: &ToolId, arguments: &Value, run: Option<&str>) -> Result<Ask, String> {
        let (csmsd, billd) = (&self.csmsd, &self.billd);
        let text = |key: &str| {
            arguments[key]
                .as_str()
                .ok_or_else(|| format!("{key} is missing"))
        };
        let read = |url| Ask {
            get: true,
            url,
            body: None,
        };
        let command = |arguments: Value| -> Result<Ask, String> {
            Ok(Ask {
                get: false,
                url: format!("{csmsd}/v1/csmsd/agent/calls"),
                body: Some(json!({
                    "case": run.ok_or("a command needs a run")?,
                    "tool": tool.tool,
                    "station": text("station")?,
                    "arguments": arguments,
                })),
            })
        };
        match (tool.server.as_str(), tool.tool.as_str()) {
            ("csmsd", "stations") => {
                let one = arguments["station"]
                    .as_str()
                    .map(|station| format!("?station={}", encoded(station)))
                    .unwrap_or_default();
                Ok(read(format!("{csmsd}/v1/csmsd/agent/stations{one}")))
            }
            ("csmsd", "refusals" | "offers") => {
                Ok(read(format!("{csmsd}/v1/csmsd/agent/{}", tool.tool)))
            }
            ("csmsd", "reset") => command(json!({})),
            ("csmsd", "unlock_connector") => command(json!({ "connector": 1 })),
            ("csmsd", "trigger_message") => command(json!({ "message": text("message")? })),
            ("billd", "cancellations") => Ok(read(format!("{billd}/v1/billd/cancellations"))),
            ("billd", "propose_cancellation") => Ok(Ask {
                get: false,
                url: format!(
                    "{billd}/v1/billd/invoices/{}/cancellation/proposals",
                    encoded(text("invoice")?)
                ),
                body: Some(json!({
                    "case": run.ok_or("a command needs a run")?,
                    "reason": text("reason")?,
                    "reissue": arguments["reissue"].as_bool().ok_or("reissue is missing")?,
                })),
            }),
            _ => Err("no route".to_owned()),
        }
    }

    /// The headers of a command of `agent` to `url`, signed now.
    fn signed(
        &self,
        agent: &str,
        url: &str,
        once: Option<&str>,
        body: &[u8],
    ) -> Result<reqwest::header::HeaderMap, String> {
        let key = self
            .logins
            .get(agent)
            .and_then(|login| login.own.key.as_ref())
            .ok_or_else(|| format!("{agent} has no key to sign a command with"))?;
        let url = reqwest::Url::parse(url).map_err(|error| error.to_string())?;
        let call = Call {
            path: url.path(),
            once: once.ok_or("a command needs a key to repeat it under")?,
            body,
        };
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::CONTENT_TYPE,
            reqwest::header::HeaderValue::from_static("application/json"),
        );
        // The system clock, as the services check it: a demo's clock never.
        for (name, value) in key.sign(agent, &call, emob_service::system_clock()()) {
            headers.insert(name, value.parse().map_err(|_| format!("no {name}"))?);
        }
        Ok(headers)
    }

    /// Call `tool` as `agent`; `key` is the same each time one call is tried.
    ///
    /// # Errors
    ///
    /// A [`ToolError`] that says whether the call may have arrived.
    pub async fn request(
        &self,
        agent: &str,
        tool: &ToolId,
        arguments: &Value,
        run: Option<&str>,
        key: Option<&str>,
    ) -> Result<Value, ToolError> {
        let refused = |detail: String| ToolError::Refused {
            tool: tool.clone(),
            detail,
        };
        let unreachable = |detail: String| ToolError::Unreachable {
            tool: tool.clone(),
            detail,
        };
        let ask = self.ask(tool, arguments, run).map_err(refused)?;
        let mut fresh = false;
        loop {
            let token = self.token(agent, fresh).await.map_err(unreachable)?;
            let mut request = if ask.get {
                self.http.get(&ask.url)
            } else {
                self.http.post(&ask.url)
            }
            .bearer_auth(token.expose());
            if let Some(body) = &ask.body {
                let body = body.to_string();
                let headers = self
                    .signed(agent, &ask.url, key, body.as_bytes())
                    .map_err(refused)?;
                request = request.headers(headers).body(body);
            }
            let answer = match request.send().await {
                Ok(answer) => answer,
                Err(error) if error.is_connect() || ask.get => {
                    return Err(unreachable(error.without_url().to_string()));
                }
                Err(error) => {
                    return Err(ToolError::TimedOut {
                        tool: tool.clone(),
                        detail: error.without_url().to_string(),
                    });
                }
            };
            let status = answer.status();
            // A token ended or revoked early: signed in again, once.
            if status == StatusCode::UNAUTHORIZED && !fresh {
                fresh = true;
                continue;
            }
            return match status {
                status if status.is_success() => answer.json().await.map_err(|error| {
                    if ask.get {
                        ToolError::Malformed {
                            tool: tool.clone(),
                            detail: error.without_url().to_string(),
                        }
                    } else {
                        ToolError::TimedOut {
                            tool: tool.clone(),
                            detail: "the answer broke off".to_owned(),
                        }
                    }
                }),
                // A decision of the service about this one case is an answer.
                StatusCode::BAD_REQUEST
                | StatusCode::FORBIDDEN
                | StatusCode::NOT_FOUND
                | StatusCode::CONFLICT
                | StatusCode::UNPROCESSABLE_ENTITY => {
                    let said: Value = answer.json().await.unwrap_or_default();
                    match said["code"].as_str() {
                        Some(_) => Ok(said),
                        None => Err(refused(format!("answered {status}"))),
                    }
                }
                StatusCode::TOO_MANY_REQUESTS => Err(unreachable(format!("answered {status}"))),
                status if status.is_server_error() && !ask.get => Err(ToolError::TimedOut {
                    tool: tool.clone(),
                    detail: format!("answered {status}"),
                }),
                status if status.is_server_error() => {
                    Err(unreachable(format!("answered {status}")))
                }
                status => Err(refused(format!("answered {status}"))),
            };
        }
    }
}

/// `text` as one path segment or query value.
fn encoded(text: &str) -> String {
    use core::fmt::Write as _;
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

#[async_trait]
impl ToolClient for Gate {
    async fn call(
        &self,
        tool: &ToolId,
        arguments: &Value,
        provenance: Option<&agentplane::core::Provenance>,
    ) -> Result<Value, ToolError> {
        // The runtime names the agent whose manifest let the call through.
        let provenance = provenance.ok_or_else(|| ToolError::Refused {
            tool: tool.clone(),
            detail: "the call names no agent".to_owned(),
        })?;
        // The services take a key of 64 characters.
        let key = hex::encode(Sha256::digest(provenance.dedupe_key().to_string()));
        self.request(
            emob_service::agent::manifest::agent_of(&provenance.agent),
            tool,
            arguments,
            Some(&provenance.run.to_string()),
            Some(&key),
        )
        .await
    }

    fn destination(&self, tool: &ToolId) -> Destination {
        let base = if tool.server == "billd" {
            &self.billd
        } else {
            &self.csmsd
        };
        let host = reqwest::Url::parse(base)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned));
        Destination::Remote(host.unwrap_or_default())
    }
}
