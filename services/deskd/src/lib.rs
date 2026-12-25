//! `deskd` — the operator's desk.
//!
//! # It decides nothing
//!
//! Heute is what an operator opens in the morning: the charging success rate,
//! then everything that needs a person today, in the order it needs them. The
//! desk is one React page (`web/desk`, compiled in by [`assets`]); this daemon is
//! its backend. It reads the daemons that made each decision, checks that an
//! answer is the one asked for, and sends it on under `/api` as a typed view or
//! a typed refusal ([`api`]). It holds no journal and computes nothing that
//! decides: a figure on the desk is the figure the function that billed,
//! refused or published produced (design rule 2), worded.
//!
//! # Who gets in
//!
//! An operator's browser, by HTTP Basic whose password is one of the estate's
//! operator tokens ([`emob_service::ui::operator_page`]; SR-050). `deskd` reads
//! the daemons with the token `[desk] token_env` names, and forwards a change
//! with the operator's own. It binds loopback unless told otherwise, because
//! Basic sends the token with every request.
//!
//! # Layout
//!
//! | Module | Purpose |
//! |---|---|
//! | [`api`] | views, refusals, grants, and what every write must be |
//! | [`fetch`] | the reads and writes, their timeout and cap, since-when memory |
//! | [`model`] | the read models of the daemons |
//! | [`heute`] | Heute, a pure function of a [`heute::Snapshot`] |
//! | [`why`] | "Warum?": each finding in German and English |
//! | [`Watch`] | the witness: reads each daemon's signed head and remembers it (spec 008) |
//!
//! # The one thing `deskd` keeps
//!
//! The witness file. Every 30 seconds `deskd` reads `GET /v1/<name>/head` from
//! csmsd, billd, roamd and empd. It records each head
//! ([`emob_service::witness`]); a head that went backwards, forked or came
//! under another key is an alarm on Heute until somebody moves the file aside.
//! A daemon's volume does not hold this copy, which is the point.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use axum::Extension;
use axum::extract::State;
use axum::routing::get;
use emob_core::TimeZone;
use emob_service::authority::OperatorAccess;
use emob_service::estate::{self, Desk, Env, Operator, Services};
use emob_service::ui;
use emob_service::{Identity, Readiness, Server, Shutdown};
use serde::Deserialize;

pub mod api;
pub mod assets;
mod card;
mod contracts;
mod customer_access;
mod customer_erasure;
pub mod europe;
pub mod fetch;
mod finance;
pub mod heute;
mod investigation;
pub mod map;
pub mod mcp;
pub mod model;
mod reliability;
mod retail;
mod roaming;
pub mod station;
pub mod stations;
pub mod why;

/// What `deskd` reads of the estate.
#[derive(Debug, Clone, Deserialize)]
pub struct Estate {
    /// The token to read with.
    pub desk: Desk,
    /// Where `csmsd`, `billd` and `roamd` are.
    pub services: Services,
    /// Who may open the page.
    #[serde(default)]
    pub operators: Vec<Operator>,
    /// Which verifier keys the witness trusts.
    #[serde(default)]
    pub witness: estate::Witness,
    /// Where receipt links point, for the station page's sessions.
    #[serde(default)]
    pub receipts: Option<estate::ReceiptSection>,
}

/// Where the page reads "now" from: its date, its clock and the 90-day duty
/// window.
pub use emob_service::{Clock, system_clock};

/// What a `deskd` is started with.
pub struct Options {
    /// The HTTP address.
    pub http: SocketAddr,
    /// The operations listener: `/livez`, `/readyz`, `/metrics` (port `0` in a test).
    pub ops: SocketAddr,
    /// The estate's sections `deskd` reads.
    pub estate: Estate,
    /// Where secrets are looked up.
    pub env: Env,
    /// The stop signal.
    pub shutdown: Shutdown,
    /// Who this is.
    pub identity: Identity,
    /// What time it is.
    pub clock: Clock,
    /// The witness's own file — `EMOB_JOURNAL_DIR/witness` in a
    /// deployment, on a volume the daemons it watches do not share.
    pub witness: std::path::PathBuf,
}

/// deskd's one readiness probe: it can render the page.
const PAGE: &str = "page";

/// How often the witness reads the heads.
pub const WITNESS_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// The witness `deskd` runs: which daemons, where, and what it remembers.
pub struct Watch {
    reader: Arc<fetch::Reader>,
    daemons: Vec<(&'static str, String)>,
    witness: emob_service::witness::Witness,
    clock: Clock,
}

impl core::fmt::Debug for Watch {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Watch").finish_non_exhaustive()
    }
}

impl Watch {
    /// Read every daemon's head once and record it. A daemon that does not
    /// answer, or whose note does not verify, is named with the class of its
    /// failure and nothing is recorded for it.
    pub async fn round(
        &self,
    ) -> Vec<(&'static str, Result<emob_service::witness::Verdict, String>)> {
        let mut seen = Vec::with_capacity(self.daemons.len());
        for (name, base) in &self.daemons {
            let verdict = match self.reader.head(base, name).await {
                Ok((note, key)) => self
                    .witness
                    .observe(
                        name,
                        &note,
                        key.as_deref(),
                        (self.clock)(),
                        &emob_service::Actor::Timer,
                    )
                    .map_err(|error| error.to_string()),
                Err(why) => Err(format!("{why:?}")),
            };
            match &verdict {
                Ok(verdict) if verdict.is_alarm() => {
                    tracing::error!(daemon = name, ?verdict, "a journal head went wrong");
                }
                Ok(_) => {}
                Err(why) => tracing::warn!(daemon = name, why = %why, "a head was not witnessed"),
            }
            seen.push((*name, verdict));
        }
        seen
    }

    /// What the witness holds, per daemon.
    #[must_use]
    pub fn view(&self) -> Vec<emob_service::witness::Seen> {
        self.witness.view()
    }
}

/// A `deskd` that is running.
pub struct Running {
    /// Where the page is.
    pub http: SocketAddr,
    /// Where the probes and metrics answer.
    pub ops: SocketAddr,
    /// The witness.
    pub watch: Arc<Watch>,
    task: tokio::task::JoinHandle<()>,
    witnessing: tokio::task::JoinHandle<()>,
    shutdown: Shutdown,
}

impl Running {
    /// Stop now.
    pub async fn kill(self) {
        self.task.abort();
        self.witnessing.abort();
        let _ = self.task.await;
        let _ = self.witnessing.await;
    }

    /// Wait until the shutdown signal, then stop.
    pub async fn wait(self) {
        self.shutdown.wait().await;
        let _ = self.task.await;
    }
}

struct Page {
    reader: Arc<fetch::Reader>,
    watch: Arc<Watch>,
    csmsd: String,
    billd: String,
    roamd: String,
    poid: Option<String>,
    empd: String,
    zone: TimeZone,
    clock: Clock,
    receipts: String,
    ocpp_url: Option<String>,
    /// The host operators reach the desk at, besides loopback (spec 046).
    host: Option<String>,
}

/// The desk's data, every call under the operator's own grant.
fn api() -> axum::Router<Arc<Page>> {
    axum::Router::new()
        .route("/session", get(session))
        .route("/today", get(today))
        .merge(stations::routes())
        .merge(investigation::routes())
        .merge(card::routes())
        .merge(contracts::routes())
        .merge(retail::routes())
        .merge(finance::routes())
        .merge(customer_access::routes())
        .merge(customer_erasure::routes())
        .merge(roaming::routes())
        .merge(reliability::routes())
        .fallback(api::unknown)
        .method_not_allowed_fallback(api::unknown)
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
        .layer(axum::middleware::from_fn(api::guard))
}

/// The addresses of the desk. Each opens the same document, which reads what it
/// shows from `/api`.
const VIEWS: [&str; 17] = [
    "/",
    "/stations",
    "/stations/new",
    "/station/{identity}",
    "/station/{identity}/edit",
    "/sessions/{position}",
    "/lookup",
    "/contracts",
    "/contracts/withdrawal",
    "/retail-invoices",
    "/line-credits",
    "/handovers",
    "/customer-access",
    "/customer-erasure",
    "/roaming",
    "/reliability",
    "/gallery",
];

/// The desk and its data share the access boundary; its files hold nothing.
fn router(desk: Arc<Page>, operators: emob_service::Operators) -> axum::Router {
    let agent = mcp::routes(Arc::clone(&desk));
    let views = VIEWS.iter().fold(axum::Router::new(), |views, path| {
        views.route(path, get(assets::document))
    });
    // An address nobody has is said by the desk, in its own frame.
    let desk = views
        .nest("/api", api())
        .fallback(assets::missing)
        .with_state(desk);
    ui::operator_page(desk, operators.clone())
        .merge(emob_service::serve::operator_only(agent, operators))
        .merge(assets::files())
}

/// `GET /api/session`: what this operator may do, and where the desk is.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
#[allow(clippy::struct_excessive_bools)] // Three independent grants.
pub struct Session {
    /// May change something.
    pub write: bool,
    /// May see and move money.
    pub finance: bool,
    /// May erase a person's access.
    pub privacy: bool,
    /// The zone the desk tells the time in.
    pub zone: String,
}

async fn session(
    Extension(access): Extension<OperatorAccess>,
    State(desk): State<Arc<Page>>,
) -> axum::Json<Session> {
    axum::Json(Session {
        write: access.can_write(),
        finance: access.can_finance(),
        privacy: access.can_privacy(),
        zone: desk.zone.to_string(),
    })
}

/// `GET /api/today`: Heute.
async fn today(
    Extension(access): Extension<OperatorAccess>,
    State(desk): State<Arc<Page>>,
    api::Params(at): api::Params<heute::Cursors>,
) -> axum::Json<heute::Today> {
    let now = (desk.clock)();
    let rows = heute::ROWS;
    let csmsd_at = [
        ("refused", at.refused),
        ("silent", at.silent),
        ("agent", at.agent),
    ];
    let billd_at = [("invoices", at.invoices), ("handovers", at.handovers)];
    let roamd_at = [
        ("consignments", at.consignments),
        ("collisions", at.collisions),
    ];
    let (csmsd, billd, roamd, publication) = tokio::join!(
        desk.reader.read("csmsd", &desk.csmsd, rows, &csmsd_at, now),
        desk.reader.read("billd", &desk.billd, rows, &billd_at, now),
        desk.reader.read("roamd", &desk.roamd, rows, &roamd_at, now),
        desk.reader.publication(desk.poid.as_deref(), now),
    );
    axum::Json(heute::today(heute::Snapshot {
        access,
        csmsd,
        billd,
        roamd,
        publication,
        now,
        zone: desk.zone.clone(),
        journals: desk.watch.view(),
    }))
}

/// Start `deskd`.
///
/// # Errors
///
/// A secret the estate names is unset, the zone is not one, or the socket
/// cannot be bound.
pub async fn run(options: Options) -> Result<Running> {
    let Options {
        http,
        ops,
        estate,
        env,
        shutdown,
        identity,
        clock,
        witness,
    } = options;
    let operators = estate::operator_tokens(&estate.operators, &env)?;
    let token = estate::desk_read_credential(&estate.desk, &env, &operators)?;
    let zone =
        TimeZone::new(&estate.desk.time_zone).map_err(|error| estate::EstateError::Invalid {
            key: "desk.time_zone".to_owned(),
            reason: error.to_string(),
        })?;
    let reader = Arc::new(fetch::Reader::new(token)?);
    let daemons = vec![
        ("csmsd", estate.services.csmsd.clone()),
        ("billd", estate.services.billd.clone()),
        ("roamd", estate.services.roamd.clone()),
        ("empd", estate.services.empd.clone()),
    ];
    let watch = Arc::new(Watch {
        reader: Arc::clone(&reader),
        daemons,
        witness: emob_service::witness::Witness::open(&witness, &estate.witness.keys)
            .with_context(|| format!("opening the witness at {}", witness.display()))?,
        clock: Arc::clone(&clock),
    });
    let desk = Arc::new(Page {
        reader,
        watch: Arc::clone(&watch),
        csmsd: estate.services.csmsd.clone(),
        billd: estate.services.billd.clone(),
        roamd: estate.services.roamd.clone(),
        poid: estate.desk.poid.clone(),
        empd: estate.services.empd.clone(),
        zone,
        clock,
        receipts: estate
            .receipts
            .as_ref()
            .map(|r| r.public_url.clone())
            .unwrap_or_default(),
        ocpp_url: estate.desk.ocpp_url.clone(),
        host: estate
            .desk
            .public_url
            .as_deref()
            .and_then(|url| url.split_once("://"))
            .map(|(_, rest)| rest.split('/').next().unwrap_or_default().to_owned()),
    });

    // deskd keeps no state and reads what it shows when asked: once it can
    // answer, it is ready. Without a probe it would never be — an empty
    // readiness is "not ready" by design (found by `just run`, spec 012).
    mcp::served().map_err(anyhow::Error::msg)?;
    let readiness = Readiness::new().expecting(PAGE);
    readiness.up(PAGE);
    let server = Server::new(identity, readiness, shutdown.clone())
        .public(estate.desk.public_url.clone())
        .with(router(desk, operators));
    let listener = tokio::net::TcpListener::bind(http)
        .await
        .with_context(|| format!("binding {http}"))?;
    let addr = listener.local_addr()?;
    let ops_listener = tokio::net::TcpListener::bind(ops)
        .await
        .with_context(|| format!("binding {ops}"))?;
    let ops = ops_listener.local_addr()?;
    let task = tokio::spawn(async move {
        if let Err(error) = server.serve_with_ops(listener, ops_listener).await {
            tracing::error!(%error, "the page stopped");
        }
    });
    let rounds = Arc::clone(&watch);
    let stopping = shutdown.clone();
    let witnessing = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(WITNESS_EVERY);
        loop {
            tokio::select! {
                _ = ticker.tick() => { rounds.round().await; }
                () = stopping.wait() => return,
            }
        }
    });
    tracing::info!(%addr, "deskd listening — Heute is at /");
    Ok(Running {
        http: addr,
        ops,
        watch,
        task,
        witnessing,
        shutdown,
    })
}
