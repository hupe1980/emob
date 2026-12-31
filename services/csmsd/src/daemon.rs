//! `csmsd`, started: two sockets, the outbox loop, and the readiness that says
//! what it waits for.
//!
//! `main.rs` reads the environment and calls [`run`]; a test calls [`run`] with
//! port `0`, a journal in a temporary directory and its own [`Env`], and gets
//! the real daemon.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result};
use emob_service::estate::{self, Env};
use emob_service::head::{self, SigningKey};
use emob_service::health::Probe;
use emob_service::journal::{Journal as _, Lease, Location, Store};
use emob_service::vault::DataKey;
use emob_service::{Identity, Readiness, Server, Shutdown};
use ocpp_kit::transport::Csms;

use crate::authorize::{Backend, Ordered};
use crate::edge::{Edge, Gate, Security};
use crate::estate::Estate;
use crate::outbox::Dispatcher;
use crate::{Csmsd, Shared};

/// The probe `/readyz` names while it waits.
pub const PROVISIONING: &str = "provisioning";
/// The key registry: empty is not ready, because every session would be
/// refused.
pub const KEY_REGISTRY: &str = "key-registry";

/// What a `csmsd` is started with.
pub struct Options {
    /// The OCPP WebSocket address.
    pub ocpp: SocketAddr,
    /// The shell's HTTP address.
    pub http: SocketAddr,
    /// The operations listener: `/livez`, `/readyz`, `/metrics` (port `0` in a test).
    pub ops: SocketAddr,
    /// The journal file.
    pub journal: PathBuf,
    /// The estate's sections `csmsd` reads.
    pub estate: Estate,
    /// Where secrets are looked up.
    pub env: Env,
    /// The stop signal.
    pub shutdown: Shutdown,
    /// Who this is.
    pub identity: Identity,
    /// What time it is — what the facts that end an attempt are dated by.
    pub clock: emob_service::Clock,
}

/// The variable holding the data key csmsd's journal is sealed under
///: 32 random bytes, base64.
pub const DATA_KEY: &str = "CSMSD_DATA_KEY";

/// csmsd's journal: every record body sealed under [`DATA_KEY`], the card's UID in the spool,
/// every append signed under `CSMSD_SIGNING_KEY` and the head kept beside it, so a journal cut
/// at its end does not start. On a shared store (`[journal] store`) a standby instance waits on
/// the lease and takes over by claiming the next segment.
pub type Journal = Store;

/// A `csmsd` that is running.
pub struct Running {
    /// Where stations connect.
    pub ocpp: SocketAddr,
    /// Where the shell answers.
    pub http: SocketAddr,
    /// Where the probes and metrics answer.
    pub ops: SocketAddr,
    /// The CSMS, for a caller that reads its state.
    pub csmsd: Arc<Csmsd<Journal>>,
    /// The readiness the shell reports.
    pub readiness: Readiness,
    /// The agents' gate, when the estate lists an agent.
    pub gate: Option<Arc<crate::agent::Gate<Journal>>>,
    /// The station edge: what it refused, counted.
    pub edge: Arc<Edge>,
    /// Set when another instance took the journal over and this one stopped.
    pub deposed: Arc<std::sync::atomic::AtomicBool>,
    shutdown: Shutdown,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    /// Stop as a crash would: every task aborted, nothing drained.
    pub async fn kill(self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks {
            let _ = task.await;
        }
    }

    /// Wait until the shutdown signal, then stop.
    pub async fn wait(self) {
        self.shutdown.wait().await;
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

/// The hook a deposed writer runs: mark it, and stop serving at once.
fn stop_when_deposed(
    deposed: &Arc<std::sync::atomic::AtomicBool>,
    readiness: &Readiness,
    shutdown: &Shutdown,
) -> emob_service::journal::Deposed {
    let (deposed, readiness, shutdown) = (Arc::clone(deposed), readiness.clone(), shutdown.clone());
    Arc::new(move || {
        if !deposed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            tracing::error!("another instance took csmsd's journal over: this one stops");
            for (name, _) in readiness.report() {
                readiness.set(name, Probe::down("another instance writes the journal"));
            }
            shutdown.stop();
        }
    })
}

/// Wait as a standby while another instance holds the lease, then claim the
/// shared journal. Safety is the store's create-only segments; the lease only
/// keeps a healthy writer from being deposed.
async fn take_over(
    opening: emob_service::journal::Opening,
    shared: &emob_service::estate::JournalStore,
    shutdown: &Shutdown,
) -> Result<(Store, Option<Lease>)> {
    let location = Location::parse(&shared.store).of("csmsd");
    let mut instance = [0_u8; 8];
    aws_lc_rs::rand::fill(&mut instance).map_err(|_| anyhow::anyhow!("no randomness"))?;
    let lease = Lease::of(&location, hex::encode(instance))?
        .context("a shared journal store has a lease")?
        .lasting(Duration::from_secs(shared.lease_seconds));
    while lease.held_by_another(time::OffsetDateTime::now_utc()).await {
        tracing::info!(%location, "standby: another instance writes csmsd's journal");
        tokio::select! {
            () = tokio::time::sleep(lease.renewal()) => {}
            () = shutdown.wait() => anyhow::bail!("stopped while standing by"),
        }
    }
    lease.renew(time::OffsetDateTime::now_utc()).await?;
    let at = location.clone();
    let store = tokio::task::spawn_blocking(move || opening.at(&at))
        .await?
        .with_context(|| format!("taking csmsd's journal over at {location}"))?;
    tracing::info!(%location, "writing csmsd's journal");
    Ok((store, Some(lease)))
}

/// Renew the lease while this instance writes.
async fn renew(lease: Lease, shutdown: Shutdown) {
    loop {
        tokio::select! {
            () = tokio::time::sleep(lease.renewal()) => {
                if let Err(error) = lease.renew(time::OffsetDateTime::now_utc()).await {
                    tracing::warn!(%error, "the lease could not be renewed");
                }
            }
            () = shutdown.wait() => return,
        }
    }
}

/// The receipt key every instance on a shared store derives alike.
fn shared_receipt_key(key: &DataKey) -> [u8; 32] {
    let digest = key.digest("csmsd/receipt-key", b"v1");
    let mut out = [0_u8; 32];
    hex::decode_to_slice(digest.hex(), &mut out)
        .unwrap_or_else(|_| unreachable!("a digest is 32 bytes of hex"));
    out
}

/// Start `csmsd`.
///
/// # Errors
///
/// The estate refuses (a key named), a secret is unset, the journal does not
/// fold, or a socket cannot be bound.
pub async fn run(options: Options) -> Result<Running> {
    let Options {
        ocpp,
        http,
        ops,
        journal,
        estate,
        env,
        shutdown,
        identity,
        clock,
    } = options;

    let readiness = Readiness::new()
        .expecting(PROVISIONING)
        .expecting(KEY_REGISTRY);

    estate::validate_public_plans(&estate.public_plans, &estate.receipts.public_url)?;
    crate::estate::fleet(&estate)?;
    let registry = crate::estate::registry(&estate.meter_keys)?;
    let zone = crate::estate::zone(&estate)?;
    let operators =
        emob_service::Operators::of(estate.staff.as_ref(), emob_service::system_clock())?;
    let secret = estate::webhook_secret(&estate.services, &env)?;
    let subscriptions = estate::subscriptions(&estate.subscribers, &env)?;
    estate::separate_subscriber_keys(&subscriptions, &secret)?;
    let issued_to: Vec<String> = subscriptions
        .iter()
        .filter(|s| s.takes(emob_events::cdr::ISSUED.kind))
        .map(|s| s.name.clone())
        .collect();
    let service_token = estate::service_credential(&estate.services, &env)?;
    let sites = crate::site::Sites::of(
        estate::sites(&estate.sites, &estate.stations)?,
        &estate.services,
        &env,
        shutdown.clone(),
    )?;

    let feed_back =
        crate::feed_back::Sites::of(crate::estate::feed_back(&estate)?, &estate.services, &env)?;

    if registry.is_empty() {
        readiness.set(
            KEY_REGISTRY,
            Probe::down(
                "the key registry is empty: every session would be refused, because no signed \
                 value can be verified without a key provisioned out of band",
            ),
        );
    } else {
        readiness.up(KEY_REGISTRY);
    }

    let authority = Arc::new(Ordered::new(
        Backend::empd(&estate.services.empd, service_token.clone())?,
        Some(Backend::roamd(
            &estate.services.roamd,
            service_token.clone(),
        )?),
        Duration::from_millis(estate.services.authorize_timeout_ms),
    ));
    let key = Arc::new(DataKey::from_env(DATA_KEY, &env)?);
    let deposed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opening = Store::options()
        .named("csmsd")
        .signed(SigningKey::for_daemon("csmsd", &env)?)
        .sealed(Arc::clone(&key), "csmsd/journal")
        .retained(8)
        .on_deposed(stop_when_deposed(&deposed, &readiness, &shutdown));
    let (file, lease) = match &estate.journal {
        Some(shared) => take_over(opening, shared, &shutdown).await?,
        None => (
            opening
                .file_waiting(&journal)
                .await
                .context("opening csmsd's journal against its signed head")?,
            None,
        ),
    };
    // Every instance on a shared store issues the same receipt links: the key
    // is derived from the data key they share, not drawn into a local file.
    let receipts = match &lease {
        Some(_) => crate::receipt::Receipts::with_key(
            shared_receipt_key(&key),
            &estate.receipts.public_url,
        ),
        None => crate::receipt::Receipts::open(
            journal
                .parent()
                .unwrap_or_else(|| std::path::Path::new(".")),
            &estate.receipts.public_url,
        )
        .context("opening the receipt key beside csmsd's journal")?,
    };
    let latest = file.latest();
    let csmsd = Arc::new(
        Csmsd::open(
            estate.parties.operator.clone(),
            registry,
            authority,
            file,
            zone,
            emob_service::cloudevent::Emitter::new(&estate.deployment, "csmsd"),
        )
        .context("folding csmsd's journal")?
        .with_clock(clock)
        .pricing(crate::estate::tariffs(&estate)?)
        .claiming(crate::quota::Terms::of(&estate)?)
        .on_feeders(crate::estate::feeders(&estate)?)
        .steering(sites)
        .feeding_back(feed_back)
        .with_public_plans(&estate.public_plans)
        .with_external_points(&estate.external_points)
        .delivering_to(issued_to)
        .roaming(
            estate.parties.provider.clone(),
            subscriptions
                .iter()
                .map(|s| (s.name.clone(), s.types.clone()))
                .collect(),
        )
        .telling_agentd(estate.services.agentd.is_some())
        .issuing_receipts(receipts)
        .trusting(crate::estate::plug_and_charge(&estate.csms)?)
        .relaying_ocsp(crate::estate::ocsp_responders(&estate.csms)?)
        .signing_for_stations(crate::certificates::StationCa::from_estate(
            &estate.csms,
            emob_service::system_clock()(),
        )?),
    );
    // The estate seeds the registry; afterwards the registry rules.
    if csmsd.with_state(|state| state.offer_archive.has_terms()) {
        estate::validate_public_origin(&estate.receipts.public_url)?;
    }
    if csmsd.with_state(|state| {
        state.registry.values().any(|station| {
            station.publicly_accessible
                && state
                    .stations
                    .get(&station.identity)
                    .is_some_and(crate::journal::Known::has_connector_report)
        })
    }) {
        csmsd
            .record(
                &emob_service::Actor::Timer,
                crate::journal::Event::PublicationRestarted {
                    at: csmsd.publication_since,
                },
            )
            .map_err(|error| anyhow::anyhow!("recording the publication restart: {error}"))?;
    }
    csmsd.activate_public_plans()?;
    let seeded = csmsd.seed(&estate.stations).map_err(|error| {
        anyhow::anyhow!("seeding the station registry from the estate: {error}")
    })?;
    if csmsd.registered_count() == 0 {
        readiness.set(
            PROVISIONING,
            Probe::down("no station is registered, so every connection is answered 404"),
        );
    } else {
        readiness.up(PROVISIONING);
    }
    tracing::info!(
        seeded,
        registered = csmsd.registered_count(),
        "the station registry"
    );
    let sites = crate::receipt::sites(&estate.stations);
    tracing::info!(
        settled = csmsd.settled(),
        pending = csmsd.with_state(|state| state.owed()),
        head = csmsd.with_journal(|journal| journal.head().map(|h| h.position).unwrap_or_default()),
        "the ledger is what the journal says it is"
    );

    // Every version csmsd speaks. The gate pins each station to the one it was provisioned for.
    let versions = [
        ocpp_kit::Version::V2_1,
        ocpp_kit::Version::V2_0_1,
        ocpp_kit::Version::V1_6,
    ];
    // The credential each station's profile requires, TLS or a
    // reason there is none, and the limits — all in `edge`.
    let security = Arc::new(Security::from_estate(&estate.csms, &estate.stations, ocpp)?);
    let edge = Arc::new(Edge::new(&estate.csms)?);
    let mut builder = edge
        .limit(Csms::builder())
        .bind(ocpp)
        .versions(versions)
        .max_connections(estate.csms.max_connections)
        .handshake_timeout(Duration::from_secs(10))
        .authenticate(Gate::new(
            Arc::clone(&csmsd) as Arc<dyn crate::edge::Registry>,
            Arc::clone(&security),
        ))
        .handler(Shared(Arc::clone(&csmsd)));
    if let Some(tls) = security.tls() {
        builder = builder.tls(tls);
    }
    let csms = builder.build()?;
    // The stations that show their receipt link on their display.
    crate::display::check(&estate.stations)?;
    csmsd.reaching(csms.handle());

    let mut tasks = Vec::new();
    if let Some(lease) = lease {
        tasks.push(tokio::spawn(renew(lease, shutdown.clone())));
    }
    let (tariffs, connected, stopping) = (Arc::clone(&csmsd), csms.handle(), shutdown.clone());
    tasks.push(tokio::spawn(async move {
        let run = async {
            loop {
                let mut work = tokio::task::JoinSet::new();
                for id in connected.sessions() {
                    if work.len() >= 8 {
                        work.join_next().await;
                    }
                    let (csms, handle) = (Arc::clone(&tariffs), connected.clone());
                    work.spawn(async move {
                        crate::display::install_tariff(&csms, &handle, &id).await;
                    });
                }
                while work.join_next().await.is_some() {}
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        };
        tokio::select! { () = run => {}, () = stopping.wait() => {} }
    }));
    let (watcher, stopping) = (Arc::clone(&edge).watch(csms.handle()), shutdown.clone());
    tasks.push(tokio::spawn(async move {
        tokio::select! {
            () = watcher => {}
            () = stopping.wait() => {}
        }
    }));
    let (standing, stopping) = (
        Arc::clone(&csmsd).keep_standing(csms.handle()),
        shutdown.clone(),
    );
    tasks.push(tokio::spawn(async move {
        tokio::select! { () = standing => {}, () = stopping.wait() => {} }
    }));
    let (steering, stopping) = (Arc::clone(&csmsd), shutdown.clone());
    tasks.push(tokio::spawn(async move {
        tokio::select! { () = steering.steer_feed_back() => {}, () = stopping.wait() => {} }
    }));
    // A station silent past its heartbeat becomes `Offline`, once, and a reservation past its time
    // ends.
    let (presence, stopping) = (Arc::clone(&csmsd), shutdown.clone());
    tasks.push(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if let Err(error) = presence.sweep() {
                        tracing::error!(%error, "the presence sweep could not record a fact");
                    }
                    // A held point frees on time, whatever the station says.
                    let expired = presence.expire_reservations();
                    if expired > 0 {
                        tracing::info!(expired, "reservations expired");
                    }
                }
                () = stopping.wait() => return,
            }
        }
    }));

    let ocpp_listener = tokio::net::TcpListener::bind(ocpp)
        .await
        .with_context(|| format!("binding the OCPP socket {ocpp}"))?;
    let ocpp_addr = ocpp_listener.local_addr()?;
    let stopping = shutdown.clone();
    tasks.push(tokio::spawn(async move {
        tokio::select! {
            result = csms.serve_on(ocpp_listener) => {
                if let Err(error) = result {
                    tracing::error!(%error, "the OCPP socket stopped");
                }
            }
            () = stopping.wait() => {}
        }
    }));

    let archive = Arc::clone(&csmsd);
    let recovery = emob_service::recovery::router(
        subscriptions.clone(),
        emob_events::cdr::ISSUED.kind,
        move |subscriber, id| {
            let key = (
                id.to_owned(),
                crate::journal::Target::Subscriber(subscriber.to_owned()),
            );
            let delivery = archive
                .with_state(|state| state.outbox.get(&key).map(|(delivery, _)| delivery.clone()));
            Ok(delivery.map(|delivery| crate::outbox::with_receipt(&archive, &delivery).body))
        },
    );
    let dispatcher = Arc::new(
        Dispatcher::new(
            &estate.services.billd,
            &estate.services.roamd,
            secret,
            Duration::from_secs(10),
        )?
        .with_agentd(estate.services.agentd.as_deref())
        .with_subscribers(subscriptions),
    );
    let retry = Duration::from_secs(estate.services.retry_secs.max(1));
    let outbox = Arc::clone(&csmsd);
    let stopping = shutdown.clone();
    tasks.push(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(retry);
        loop {
            tokio::select! {
                _ = ticker.tick() => dispatcher.drain(&outbox).await,
                () = stopping.wait() => return,
            }
        }
    }));

    // The agents: refused here, by name, before anything listens.
    let agents = crate::agent::configured(&estate.agents, &estate.csms.dir)?;
    let agents_signed_in =
        crate::agent::signed_in(&agents, estate.staff.as_ref(), emob_service::system_clock())?;
    let gate = (!agents.is_empty()).then(|| {
        Arc::new(crate::agent::Gate::new(
            Arc::clone(&csmsd),
            agents,
            crate::agent::Limits {
                station: estate.csms.agent_actions_per_hour,
                interventions: estate.csms.agent_interventions_per_hour,
            },
        ))
    });

    let http_listener = tokio::net::TcpListener::bind(http)
        .await
        .with_context(|| format!("binding the shell {http}"))?;
    let http_addr = http_listener.local_addr()?;
    let ops_listener = tokio::net::TcpListener::bind(ops)
        .await
        .with_context(|| format!("binding {ops}"))?;
    let ops = ops_listener.local_addr()?;
    let operators_for_agents = operators.clone();
    let shell = Server::new(identity, readiness.clone(), shutdown.clone())
        .public(Some(estate.receipts.public_url.clone()))
        .disclosing(estate.security.as_ref())
        .with(recovery)
        .with(emob_service::serve::head_only(
            head::router("csmsd", latest),
            emob_service::Token::new(service_token.expose()),
            operators.clone(),
        ))
        .with(crate::read::router(
            Arc::clone(&csmsd),
            operators,
            security.admits_certificates(),
        ))
        .with(crate::remote::router(
            Arc::clone(&csmsd),
            emob_service::Token::new(service_token.expose()),
        ))
        .with(crate::site::router(Arc::clone(&csmsd)))
        .with(crate::feed_back::http::own_router(Arc::clone(&csmsd)))
        .with(crate::agent::read::desk(gate.clone(), operators_for_agents))
        .with(crate::agent::read::standing(
            gate.clone(),
            emob_service::Token::new(service_token.expose()),
        ))
        .with(crate::agent::router(gate.clone(), agents_signed_in))
        .with(crate::receipt::router(Arc::clone(&csmsd), sites))
        .with(crate::reliability::router(Arc::clone(&csmsd)))
        .with(crate::price::router(Arc::clone(&csmsd), estate.operator()))
        .with(crate::provider_price::router(Arc::clone(&csmsd)))
        // Long enough for an in-progress `StopTransaction` to land.
        .draining_for(Duration::from_secs(15));
    tasks.push(tokio::spawn(async move {
        if let Err(error) = shell.serve_with_ops(http_listener, ops_listener).await {
            tracing::error!(%error, "the shell stopped");
        }
    }));

    tracing::info!(%ocpp_addr, %http_addr, "csmsd listening");
    Ok(Running {
        ocpp: ocpp_addr,
        http: http_addr,
        ops,
        csmsd,
        gate,
        readiness,
        edge,
        deposed,
        shutdown,
        tasks,
    })
}
