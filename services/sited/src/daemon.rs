//! `sited`, started: its site picked, its identity read, its journal folded,
//! the EEBUS socket open and the CSMS followed.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use emob_service::estate::{self, ControlledSite, Env, Services, SiteSpec, Station};
use emob_service::head::{self, SigningKey};
use emob_service::journal::Store;
use emob_service::{Clock, Identity, Readiness, Server, Shutdown, Token};
use serde::Deserialize;

use crate::control::Controller;
use crate::csms::Csms;
use crate::ship::Session;

/// The variable naming the site, when the estate has more than one.
pub const SITE: &str = "SITED_SITE";

/// The probe `/readyz` names until the control box may connect.
pub const EEBUS: &str = "eebus";

/// What `sited` reads of the estate.
#[derive(Debug, Clone, Deserialize)]
pub struct Estate {
    /// The fleet, for the site's points.
    #[serde(default)]
    pub stations: Vec<Station>,
    /// The sites.
    #[serde(default)]
    pub sites: Vec<SiteSpec>,
    /// Where `csmsd` is.
    pub services: Services,
}

impl Estate {
    /// The site this process steers: `named`, or the estate's only one.
    ///
    /// # Errors
    ///
    /// The estate has no site, more than one with none named, or none of that
    /// name; or a site that does not fit it.
    pub fn site(&self, named: Option<&str>) -> Result<ControlledSite> {
        let mut sites = estate::sites(&self.sites, &self.stations)?;
        let known = || {
            self.sites
                .iter()
                .map(|site| site.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        if let Some(named) = named.filter(|named| !named.is_empty()) {
            return sites
                .into_iter()
                .find(|site| site.spec.id == named)
                .with_context(|| format!("{SITE} names {named}, and the estate has: {}", known()));
        }
        anyhow::ensure!(!sites.is_empty(), "the estate has no [[sites]] entry");
        anyhow::ensure!(
            sites.len() == 1,
            "one sited steers one site: set {SITE} to one of {}",
            known()
        );
        Ok(sites.remove(0))
    }
}

/// What a `sited` is started with.
pub struct Options {
    /// The HTTP address.
    pub http: SocketAddr,
    /// The operations listener: `/livez`, `/readyz`, `/metrics` (port `0` in a test).
    pub ops: SocketAddr,
    /// The journal directory.
    pub journal: PathBuf,
    /// The directory of the estate file, which the site's files are relative to.
    pub dir: PathBuf,
    /// The site it steers.
    pub site: ControlledSite,
    /// The estate's sections `sited` reads.
    pub estate: Estate,
    /// Where secrets are looked up.
    pub env: Env,
    /// The stop signal.
    pub shutdown: Shutdown,
    /// Who this is.
    pub identity: Identity,
    /// What time it is: what the evidence is dated by.
    pub clock: Clock,
}

/// A `sited` that is running.
pub struct Running {
    /// Where it answers.
    pub http: SocketAddr,
    /// Where the probes and metrics answer.
    pub ops: SocketAddr,
    /// Where the control box connects.
    pub eebus: SocketAddr,
    /// The controller.
    pub controller: Arc<Controller>,
    shutdown: Shutdown,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    /// Stop as a crash would.
    pub async fn kill(self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks {
            let _ = task.await;
        }
    }

    /// Wait for the shutdown signal and the drain.
    pub async fn wait(self) {
        self.shutdown.wait().await;
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// Start `sited`.
///
/// # Errors
///
/// A secret or the site's certificate is missing, the journal does not fold, or
/// a socket cannot be bound.
pub async fn run(options: Options) -> Result<Running> {
    let Options {
        http,
        ops,
        journal,
        dir,
        site,
        estate,
        env,
        shutdown,
        identity,
        clock,
    } = options;
    let token = site.spec.token_env.resolve_in("sites.token_env", &env)?;
    let node = crate::identity::read(&site, &dir)?;
    let ship_id = crate::identity::ship_id(&site);
    let readiness = Readiness::new().expecting(EEBUS);

    let store = Store::options()
        .named("sited")
        .signed(SigningKey::for_daemon("sited", &env)?)
        .file_waiting(&journal)
        .await
        .context("opening sited's journal against its signed head")?;
    let latest = store.latest();
    let csms = Csms::new(&estate.services.csmsd, &site.spec.id, token.clone())?;
    let controller =
        Arc::new(Controller::open(site, store, clock).context("folding sited's journal")?);

    let (session, eebus) = Session::open(Arc::clone(&controller), node, &ship_id).await?;
    readiness.up(EEBUS);

    let bound = emob_service::serve::Listeners::bind(http, ops).await?;
    let (addr, ops) = (bound.public_addr, bound.ops_addr);
    let server = Server::new(identity, readiness, shutdown.clone())
        // One credential at the edge, the site's own: neither the estate's
        // service token nor a person's sign-in is ever sent to a box on a site.
        .with(emob_service::serve::service_only(
            crate::http::router(Arc::clone(&controller)).merge(head::router("sited", latest)),
            Token::new(token.expose()),
        ))
        .draining_for(std::time::Duration::from_secs(3));
    let tasks = vec![
        tokio::spawn(session.run(shutdown.clone())),
        tokio::spawn(Arc::clone(&controller).run(csms, shutdown.clone())),
        tokio::spawn(async move {
            if let Err(error) = server.serve_with_ops(bound.public, bound.ops).await {
                tracing::error!(%error, "sited stopped");
            }
        }),
    ];
    tracing::info!(%addr, %eebus, site = %controller.site().spec.id, "sited listening");
    Ok(Running {
        http: addr,
        ops,
        eebus,
        controller,
        shutdown,
        tasks,
    })
}
