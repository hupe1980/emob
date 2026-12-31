//! `deskd`: the operator's desk.
//!
//! # It decides nothing
//!
//! The desk is one React page (`web/desk`, compiled in by [`assets`]), and this daemon is its
//! backend. It reads the daemons that made each decision, checks that an answer is the one
//! asked for, and sends it on under `/api` as a typed view or a typed refusal ([`api`]). It
//! holds no journal.
//!
//! # Who gets in
//!
//! Whoever the operator's identity provider signs in with a role the estate lists in
//! `[staff.roles]` (`signin`). The browser holds a session cookie and never a token. Every read
//! and every change is sent on with the person's own access token, and the daemon that owns the
//! fact checks it again.
//!
//! # Layout
//!
//! | Module | Purpose |
//! |---|---|
//! | [`api`] | views, refusals, grants, and what every write must be |
//! | `signin` | the sign-in, the session, and the gate in front of `/api` |
//! | [`fetch`] | the reads and writes, their timeout and cap, since-when memory |
//! | [`model`] | the read models of the daemons |
//! | [`agents`] | what emob's agents did and found, and the switch that pauses one |
//! | [`heute`] | Heute, a pure function of a [`heute::Snapshot`] |
//! | [`sites`] | the sites a grid operator may limit, read at each one's `sited` |
//! | [`why`] | "Warum?": each finding in German and English |
//! | [`Watch`] | the witness: reads each daemon's signed head and remembers it |
//!
//! # The one thing `deskd` keeps
//!
//! The witness file. Every 30 seconds `deskd` reads `GET /v1/<name>/head` from csmsd, billd,
//! roamd, empd and, where it runs, agentd, and records each head ([`emob_service::witness`]). A
//! head that went backwards, forked or came under another key is an alarm on Heute until
//! somebody moves the file aside. Keep the file off the daemons' own volumes.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use axum::Extension;
use axum::routing::get;
use emob_core::TimeZone;
use emob_service::authority::OperatorAccess;
use emob_service::estate::{self, Env, EstateError, Services, SignIn, Staff};
use emob_service::session::{Sessions, Site};
use emob_service::{Identity, Readiness, Server, Shutdown};
use serde::Deserialize;

pub mod agents;
pub mod api;
pub mod assets;
mod card;
mod contracts;
mod customer_access;
mod customer_erasure;
pub mod europe;
pub mod feed_back;
pub mod fetch;
mod finance;
pub mod heute;
mod investigation;
pub mod map;
pub mod mcp;
pub mod model;
pub mod quota;
mod reliability;
mod retail;
mod roaming;
mod signin;
pub mod sites;
pub mod station;
pub mod stations;
pub mod why;

use signin::{Desk, Gate};

/// What `deskd` reads of the estate.
#[derive(Debug, Clone, Deserialize)]
pub struct Estate {
    /// The desk itself.
    pub desk: estate::Desk,
    /// Where `csmsd`, `billd` and `roamd` are.
    pub services: Services,
    /// The zone billing counts its months in.
    pub billing: estate::BillingSection,
    /// Where the staff sign in, and what each role lets them do.
    pub staff: Staff,
    /// Where customers sign in: a customer's token must never open the desk.
    #[serde(default)]
    pub portal: Option<estate::Portal>,
    /// Which verifier keys the witness trusts.
    #[serde(default)]
    pub witness: estate::Witness,
    /// Where receipt links point, for the station page's sessions.
    #[serde(default)]
    pub receipts: Option<estate::ReceiptSection>,
    /// The sites a grid operator may limit, each with a `sited`.
    #[serde(default)]
    pub sites: Vec<estate::SiteSpec>,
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

/// One daemon the witness watches.
struct Watched {
    /// The name its head is kept under: `sited/<site>` for a site's.
    name: String,
    /// The daemon its address names.
    daemon: &'static str,
    base: String,
    reader: fetch::Reader,
}

/// The witness `deskd` runs: which daemons, where, and what it remembers.
pub struct Watch {
    daemons: Vec<Watched>,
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
    pub async fn round(&self) -> Vec<(String, Result<emob_service::witness::Verdict, String>)> {
        let mut seen = Vec::with_capacity(self.daemons.len());
        for Watched {
            name,
            daemon,
            base,
            reader,
        } in &self.daemons
        {
            let verdict = match reader.head(base, daemon).await {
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
            seen.push((name.clone(), verdict));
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

/// What the desk is made of; [`Desk`] is this for one person.
pub(crate) struct Page {
    /// The daemons, asked with the estate's service token. Only the witness
    /// reads with it; [`Desk`] puts a person's in its place.
    sources: fetch::Reader,
    gate: Gate,
    /// Where browsers reach the desk: scheme, host and port.
    origin: String,
    watch: Arc<Watch>,
    csmsd: String,
    billd: String,
    roamd: String,
    poid: Option<String>,
    empd: String,
    sites: Vec<sites::At>,
    /// `agentd`, when the estate runs emob's agents.
    agentd: Option<String>,
    zone: TimeZone,
    billing_zone: TimeZone,
    clock: Clock,
    receipts: String,
    ocpp_url: Option<String>,
    /// The host operators reach the desk at, besides loopback.
    host: Option<String>,
}

/// The desk's data, every call under the operator's own grant.
fn api(page: &Arc<Page>) -> axum::Router<Arc<Page>> {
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
        .merge(quota::routes())
        .merge(feed_back::routes())
        .merge(sites::routes())
        .merge(agents::routes())
        .fallback(api::unknown)
        .method_not_allowed_fallback(api::unknown)
        .layer(axum::extract::DefaultBodyLimit::max(8 * 1024))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(page),
            api::guard,
        ))
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(page),
            signin::admit,
        ))
}

/// The addresses of the desk. Each opens the same document, which reads what it
/// shows from `/api`.
const VIEWS: [&str; 25] = [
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
    "/invoices",
    "/invoices/{number}",
    "/handovers",
    "/customer-access",
    "/customer-erasure",
    "/roaming",
    "/reliability",
    "/quota",
    "/feed-back",
    "/feed-back/{site}",
    "/feed-back/{site}/{month}",
    "/sites",
    "/sites/{site}",
    "/gallery",
];

/// The document is served to whoever is signed in and the data to whoever has a
/// role; the build's files hold nothing.
fn router(page: Arc<Page>, issuer: Option<String>) -> axum::Router {
    let assistants = signin::assistants(mcp::routes(Arc::clone(&page)), &page, issuer);
    let views = VIEWS
        .iter()
        .fold(axum::Router::new(), |views, path| {
            views.route(path, get(assets::document))
        })
        .layer(axum::middleware::from_fn_with_state(
            Arc::clone(&page),
            signin::or_sign_in,
        ));
    let api = api(&page);
    views
        .route(signin::SIGNED_OUT, get(assets::document))
        .merge(signin::routes())
        .nest("/api", api)
        // An address nobody has is said by the desk, in its own frame.
        .fallback(assets::missing)
        .with_state(page)
        .merge(assistants)
        .merge(assets::files())
}

/// `GET /api/session`: who is signed in, what they may do, and where the desk is.
#[derive(Debug, Clone, serde::Serialize, schemars::JsonSchema)]
#[allow(clippy::struct_excessive_bools)] // Three independent grants.
pub struct Session {
    /// What the provider calls them, when it says so.
    pub name: Option<String>,
    /// What the people who signed in since `deskd` started are called, by the
    /// digest a record names them with.
    pub people: std::collections::BTreeMap<String, String>,
    /// May change something.
    pub write: bool,
    /// May see and move money.
    pub finance: bool,
    /// May erase a person's access.
    pub privacy: bool,
    /// The zone the desk tells the time in.
    pub zone: String,
    /// The zone billing counts its months in.
    pub billing_zone: String,
}

async fn session(
    Extension(access): Extension<OperatorAccess>,
    Extension(actor): Extension<emob_service::Actor>,
    desk: Desk,
) -> axum::Json<Session> {
    let people = desk.gate.people();
    let name = match &actor {
        emob_service::Actor::Operator(subject) => people.get(subject).cloned(),
        _ => None,
    };
    axum::Json(Session {
        name,
        people,
        write: access.can_write(),
        finance: access.can_finance(),
        privacy: access.can_privacy(),
        zone: desk.zone.to_string(),
        billing_zone: desk.billing_zone.to_string(),
    })
}

/// `GET /api/today`: Heute.
async fn today(
    Extension(access): Extension<OperatorAccess>,
    desk: Desk,
    api::Params(at): api::Params<heute::Cursors>,
) -> axum::Json<heute::Today> {
    let now = (desk.clock)();
    let rows = heute::ROWS;
    let csmsd_at = [
        ("refused", at.refused),
        ("silent", at.silent),
        ("agent", at.agent),
    ];
    let billd_at = [
        ("invoices", at.invoices),
        ("handovers", at.handovers),
        ("cancellations", at.cancellations),
    ];
    let roamd_at = [
        ("consignments", at.consignments),
        ("collisions", at.collisions),
    ];
    let ours = async {
        let base = desk.agentd.as_deref()?;
        let path = "/v1/agentd/today";
        Some(desk.reader.view("agentd", base, path, now).await)
    };
    let (csmsd, billd, roamd, publication, gate, agentd, sites) = tokio::join!(
        desk.reader.read("csmsd", &desk.csmsd, rows, &csmsd_at, now),
        desk.reader.read("billd", &desk.billd, rows, &billd_at, now),
        desk.reader.read("roamd", &desk.roamd, rows, &roamd_at, now),
        desk.reader.publication(desk.poid.as_deref(), now),
        desk.reader
            .view("the gate", &desk.csmsd, "/v1/csmsd/agents", now),
        ours,
        sites::read(&desk.sites, now),
    );
    axum::Json(heute::today(heute::Snapshot {
        access,
        csmsd,
        billd,
        roamd,
        publication,
        agents: agents::view(&gate, agentd),
        sites,
        now,
        zone: desk.zone.clone(),
        journals: desk.watch.view(),
    }))
}

/// The desk's origin: `[desk] public_url`, else the loopback address it binds.
/// The provider sends the browser back to it, and a change must come from it.
fn origin(public: Option<&str>, bound: SocketAddr) -> Result<String, EstateError> {
    match public {
        Some(public) => public_origin(public),
        None if bound.ip().is_loopback() => Ok(format!("http://{bound}")),
        None => Err(not_an_origin(
            "is needed when the desk listens beyond loopback: the provider sends people back to it",
        )),
    }
}

fn not_an_origin(reason: &str) -> EstateError {
    EstateError::Invalid {
        key: "desk.public_url".to_owned(),
        reason: reason.to_owned(),
    }
}

/// `[desk] public_url` as an origin.
///
/// # Errors
///
/// No URL, plain http outside loopback, or more than scheme, host and port.
pub fn public_origin(public: &str) -> Result<String, EstateError> {
    let url = url::Url::parse(public).map_err(|error| not_an_origin(&error.to_string()))?;
    let loopback = match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    };
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(not_an_origin("needs https outside loopback"));
    }
    if url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
        return Err(not_an_origin(
            "is an origin: scheme, host and port, no path",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

/// The desk's sessions at the staff's provider.
fn sessions(sign_in: &SignIn, env: &Env, origin: &str) -> Result<Arc<Sessions>, EstateError> {
    Ok(Sessions::new(
        sign_in,
        sign_in.client_secret("staff.sign_in", env)?,
        Site {
            cookie: "__Host-emob_desk",
            origin: origin.to_owned(),
            callback: signin::CALLBACK,
            home: "/",
            signed_out: signin::SIGNED_OUT,
        },
        // A session ends by the real time, whatever day the page shows.
        emob_service::system_clock(),
    ))
}

/// Witness the journalled daemons until `deskd` stops.
async fn rounds(watch: Arc<Watch>, stopping: Shutdown) {
    let mut ticker = tokio::time::interval(WITNESS_EVERY);
    loop {
        tokio::select! {
            _ = ticker.tick() => { watch.round().await; }
            () = stopping.wait() => return,
        }
    }
}

/// Every daemon whose journal the desk witnesses.
fn watched(estate: &Estate, sources: &fetch::Reader, sites: &[sites::At]) -> Vec<Watched> {
    let mut daemons: Vec<Watched> = [
        ("csmsd", Some(&estate.services.csmsd)),
        ("billd", Some(&estate.services.billd)),
        ("roamd", Some(&estate.services.roamd)),
        ("empd", Some(&estate.services.empd)),
        ("agentd", estate.services.agentd.as_ref()),
    ]
    .into_iter()
    .filter_map(|(daemon, base)| {
        Some(Watched {
            name: daemon.to_owned(),
            daemon,
            base: base?.clone(),
            reader: sources.clone(),
        })
    })
    .collect();
    daemons.extend(sites.iter().map(|site| Watched {
        name: format!("sited/{}", site.id),
        daemon: "sited",
        base: site.base.clone(),
        reader: site.reader.clone(),
    }));
    daemons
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
    let zone = TimeZone::new(&estate.desk.time_zone).map_err(|error| EstateError::Invalid {
        key: "desk.time_zone".to_owned(),
        reason: error.to_string(),
    })?;
    let service = estate::service_credential(&estate.services, &env)?;
    let operators = emob_service::Operators::of(Some(&estate.staff), emob_service::system_clock())?;
    if let Some(portal) = &estate.portal {
        estate.staff.apart_from(&portal.sign_in)?;
    }
    let listener = tokio::net::TcpListener::bind(http)
        .await
        .with_context(|| format!("binding {http}"))?;
    let addr = listener.local_addr()?;
    let origin = origin(estate.desk.public_url.as_deref(), addr)?;
    let sessions = sessions(&estate.staff.sign_in, &env, &origin)?;
    let sources = fetch::Reader::new(service)?;
    let sites = sites::reached(&estate.sites, &env)?;
    let watch = Arc::new(Watch {
        daemons: watched(&estate, &sources, &sites),
        witness: emob_service::witness::Witness::open(&witness, &estate.witness.keys)
            .with_context(|| format!("opening the witness at {}", witness.display()))?,
        clock: Arc::clone(&clock),
    });
    let desk = Arc::new(Page {
        sources,
        gate: Gate::new(sessions, operators),
        origin,
        watch: Arc::clone(&watch),
        csmsd: estate.services.csmsd.clone(),
        billd: estate.services.billd.clone(),
        roamd: estate.services.roamd.clone(),
        poid: estate.desk.poid.clone(),
        empd: estate.services.empd.clone(),
        sites,
        agentd: estate.services.agentd.clone(),
        zone,
        billing_zone: estate.billing.time_zone.clone(),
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

    // deskd keeps no state, so it is ready once it can answer. Without a probe it would never be
    // ready: an empty readiness is "not ready".
    mcp::served().map_err(anyhow::Error::msg)?;
    let readiness = Readiness::new().expecting(PAGE);
    readiness.up(PAGE);
    let server = Server::new(identity, readiness, shutdown.clone())
        .public(estate.desk.public_url.clone())
        .with(router(desk, Some(estate.staff.sign_in.issuer.clone())));
    let ops_listener = tokio::net::TcpListener::bind(ops)
        .await
        .with_context(|| format!("binding {ops}"))?;
    let ops = ops_listener.local_addr()?;
    let task = tokio::spawn(async move {
        if let Err(error) = server.serve_with_ops(listener, ops_listener).await {
            tracing::error!(%error, "the page stopped");
        }
    });
    let witnessing = tokio::spawn(rounds(Arc::clone(&watch), shutdown.clone()));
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
