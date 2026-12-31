//! `agentd`, started. `main.rs` reads the environment and calls [`run`]; a test
//! calls it with port `0` and its own [`Env`] and gets the real daemon.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use agentplane::prelude::RedbStore;
use anyhow::{Context as _, Result};
use emob_service::agent::{AgentKey, Pauses, PublicKey};
use emob_service::cloudevent::Emitter;
use emob_service::estate::{self, Env, EnvRef, SignIn};
use emob_service::head::{self, SigningKey};
use emob_service::journal::Store;
use emob_service::oidc::Provider;
use emob_service::{Identity, Operators, Readiness, Server, Shutdown};

use crate::estate::Estate;
use crate::gate::{Credentials, Gate};
use crate::manifest;
use crate::worker::{Agentd, Rhythm};

const JOURNAL: &str = "journal";

/// What an `agentd` is started with.
pub struct Options {
    /// The shell's HTTP address.
    pub http: SocketAddr,
    /// The operations listener (port `0` in a test).
    pub ops: SocketAddr,
    /// The journal's directory; the runs are kept beside it.
    pub journal: PathBuf,
    /// The estate's sections `agentd` reads.
    pub estate: Estate,
    /// Where secrets are looked up.
    pub env: Env,
    /// The stop signal.
    pub shutdown: Shutdown,
    /// Who this is.
    pub identity: Identity,
    /// What time it is, for the facts and the day a duty is judged on.
    pub clock: emob_service::Clock,
    /// How it keeps time, where a test or a demo is in a hurry; the estate's
    /// `review_minutes` otherwise.
    pub rhythm: Option<Rhythm>,
}

/// An `agentd` that is running.
#[derive(Debug)]
pub struct Running {
    /// Where the shell answers.
    pub http: SocketAddr,
    /// Where the probes and metrics answer.
    pub ops: SocketAddr,
    /// The agents, for a caller that reads their state.
    pub agentd: Arc<Agentd>,
    shutdown: Shutdown,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    /// The run store's file, which one handle at a time opens.
    runs: PathBuf,
}

impl Running {
    /// Stop as a crash would: every task aborted, nothing drained. Returns once
    /// the run store is free again.
    pub async fn kill(self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks {
            let _ = task.await;
        }
        self.shutdown.stop();
        drop(self.agentd);
        for _ in 0..1000 {
            // A write on its way ends first: it cannot be aborted.
            if RedbStore::open(&self.runs).is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Wait until the shutdown signal, then stop. A run on its way is left
    /// where it is and goes on at the next start.
    pub async fn wait(self) {
        self.shutdown.wait().await;
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// The agents this estate runs here: their manifests, their sign-in and their keys.
fn agents(
    estate: &Estate,
    env: &Env,
) -> Result<(BTreeMap<String, manifest::Loaded>, Vec<Credentials>)> {
    let mut loaded = BTreeMap::new();
    let mut logins = Vec::new();
    for (index, agent) in estate::agents(&estate.agents, &estate.dir)?
        .into_iter()
        .enumerate()
    {
        // An agent without a secret here runs somewhere else.
        let Some(variable) = &agent.client_secret_env else {
            continue;
        };
        let staff = estate
            .staff
            .as_ref()
            .context("the estate lists agents and no [staff] to sign them in with")?;
        let audience = staff.agent_audience.clone().context(
            "the estate lists agents: staff.agent_audience names whom their tokens are for",
        )?;
        let manifest =
            manifest::load(&agent.name, agent.manifest.as_deref()).map_err(anyhow::Error::msg)?;
        let key = signing_key(index, agent.signing_key_env.as_ref(), env)?;
        let ours = key.as_ref().map(AgentKey::public);
        let commands = manifest.manifest.spec.tools.iter().any(|tool| tool.mutates);
        anyhow::ensure!(
            ours == agent.public_key && (ours.is_some() || !commands),
            "agents[{index}]: {} signs its commands with its own key: {}",
            agent.name,
            ours.map_or_else(
                || "signing_key_env names no key".to_owned(),
                |key| format!("the one in signing_key_env has public_key = \"{key}\"")
            )
        );
        let secret = variable.resolve_in(&format!("agents[{index}].client_secret_env"), env)?;
        let provider = Provider::new(&SignIn {
            client_id: agent.client_id,
            audience,
            ..staff.sign_in.clone()
        });
        loaded.insert(agent.name.clone(), manifest);
        logins.push(Credentials {
            agent: agent.name,
            provider,
            secret,
            key,
        });
    }
    Ok((loaded, logins))
}

fn signing_key(index: usize, variable: Option<&EnvRef>, env: &Env) -> Result<Option<AgentKey>> {
    let field = format!("agents[{index}].signing_key_env");
    variable
        .map(|variable| {
            let seed = variable.resolve_in(&field, env)?;
            AgentKey::read(seed.expose()).map_err(|why| anyhow::anyhow!("{field}: {why}"))
        })
        .transpose()
}

/// The public key of each agent that has a `signing_key_env`: what the estate
/// names as its `public_key`.
///
/// # Errors
///
/// A variable is unset or holds no key; the reason names its field.
pub fn keys(estate: &Estate, env: &Env) -> Result<Vec<(String, PublicKey)>> {
    let mut keys = Vec::new();
    for (index, agent) in estate.agents.iter().enumerate() {
        if let Some(key) = signing_key(index, agent.signing_key_env.as_ref(), env)? {
            keys.push((agent.name.clone(), key.public()));
        }
    }
    Ok(keys)
}

/// The run store beside `journal`, and where it is.
fn run_store(journal: PathBuf) -> Result<(PathBuf, RedbStore)> {
    let mut folder = journal.into_os_string();
    folder.push(".runs");
    let folder = PathBuf::from(folder);
    std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let runs = folder.join("runs.redb");
    let kept = RedbStore::open(&runs).context("opening the agents' run store")?;
    Ok((runs, kept))
}

/// Start `agentd`.
///
/// # Errors
///
/// A manifest or the estate is refused, a secret or key is unset or not the one
/// the estate names, the journal or the run store does not open, or a socket
/// cannot be bound.
pub async fn run(options: Options) -> Result<Running> {
    let Options {
        http,
        ops,
        journal,
        estate,
        env,
        shutdown,
        identity,
        clock,
        rhythm,
    } = options;
    let readiness = Readiness::new().expecting(JOURNAL);
    let operators = Operators::of(estate.staff.as_ref(), emob_service::system_clock())?;
    let secret = estate::webhook_secret(&estate.services, &env)?;
    let service = estate::service_credential(&estate.services, &env)?;
    let section = estate.agentd.unwrap_or_default();
    anyhow::ensure!(
        (1..=1440).contains(&section.review_minutes),
        "agentd.review_minutes is {}, and has to be 1 to 1440",
        section.review_minutes
    );
    let rhythm = rhythm.unwrap_or_else(|| Rhythm {
        review: Duration::from_secs(u64::from(section.review_minutes) * 60),
        ..Rhythm::default()
    });
    let (loaded, logins) = agents(&estate, &env)?;
    let gate = Arc::new(Gate::new(
        &estate.services.csmsd,
        &estate.services.billd,
        logins,
    )?);
    let pauses = Pauses::new(
        &estate.services.csmsd,
        emob_service::Secret::new(service.expose()),
    )?;
    let store = Store::options()
        .named("agentd")
        .signed(SigningKey::for_daemon("agentd", &env)?)
        .file(&journal)
        .context("opening agentd's journal against its signed head")?;
    let latest = store.latest();
    let (runs, kept) = run_store(journal)?;
    let (agentd, opened) =
        Agentd::open(store, Arc::new(kept), loaded, gate, pauses, clock, rhythm)?;
    readiness.up(JOURNAL);
    tracing::info!(
        agents = ?agentd.agents().keys().collect::<Vec<_>>(),
        open = agentd.with_state(|state| state.open.len()),
        "the agents emob brings"
    );

    let mut tasks = Vec::new();
    let mut until_stopped = |work: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>| {
        let stopping = shutdown.clone();
        tasks.push(tokio::spawn(async move {
            tokio::select! { () = work => {}, () = stopping.wait() => {} }
        }));
    };
    until_stopped(Box::pin(Arc::clone(&agentd).work_through(opened)));
    until_stopped(Box::pin(Arc::clone(&agentd).keep_time()));
    for agent in agentd.agents().keys() {
        until_stopped(Box::pin(Arc::clone(&agentd).review_on(agent.clone())));
    }

    let http_listener = tokio::net::TcpListener::bind(http)
        .await
        .with_context(|| format!("binding {http}"))?;
    let http = http_listener.local_addr()?;
    let ops_listener = tokio::net::TcpListener::bind(ops)
        .await
        .with_context(|| format!("binding {ops}"))?;
    let ops = ops_listener.local_addr()?;
    let csmsd = Emitter::new(&estate.deployment, "csmsd")
        .source()
        .to_owned();
    let shell = Server::new(identity, readiness, shutdown.clone())
        .with(emob_service::serve::head_only(
            head::router("agentd", latest),
            emob_service::Token::new(service.expose()),
            operators.clone(),
        ))
        .with(crate::webhook::router(Arc::clone(&agentd), secret, csmsd))
        .with(crate::read::router(Arc::clone(&agentd), operators));
    tasks.push(tokio::spawn(async move {
        if let Err(error) = shell.serve_with_ops(http_listener, ops_listener).await {
            tracing::error!(%error, "the shell stopped");
        }
    }));
    tracing::info!(%http, "agentd listening");
    Ok(Running {
        http,
        ops,
        agentd,
        shutdown,
        tasks,
        runs,
    })
}
