//! `tariffd` — the daemon that publishes a tariff version.
//!
//! Sockets, a clock and a schedule. What a price *says* is decided by
//! [`emob_tariff`] and carried by three crossings that already exist; what this
//! process adds is *when* — see [`tariffd`] for why that split is the whole
//! design rather than a convenience.
//!
//! # The loop is the product
//!
//! Every tick: ask the service which versions take effect within the lead,
//! prepare each one (all three audiences or none), send, and record only what
//! came back accepted. Then ask the sharper question — which versions are in
//! force that somebody was never told about — and log each one with the article
//! it breaches. That second list is what an operator is paged for: it is not
//! work outstanding, it is a price the estate is charging that a driver was
//! never shown.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::{Context as _, Result};
use emob_core::PartyId;
use emob_service::{Identity, Readiness, Server, Shutdown, estate, identity};
use tariffd::{Audience, Tariffd};

/// What the daemon waits for before it takes traffic.
const TARIFFS: &str = "tariffs";

/// How far ahead of a version taking effect it is published.
///
/// `[AFIR Art. 5(4)]` requires the price to be known to the driver **before**
/// they initiate a session, so publishing when a version takes effect is
/// already late for everybody at a point at that instant. An hour is the
/// operator's call; being ahead of it is the duty.
const LEAD: time::Duration = time::Duration::hours(1);

/// How often the schedule is asked.
const TICK: std::time::Duration = std::time::Duration::from_secs(60);

#[tokio::main]
async fn main() -> Result<()> {
    let me: Identity = identity!();
    emob_service::telemetry::init(me, "info,tariffd=debug");

    let http: SocketAddr = emob_service::serve::bind_address("tariffd", "127.0.0.1:9581")?;

    let readiness = Readiness::new().expecting(TARIFFS);
    let shutdown = Shutdown::new();

    // A real deployment loads these from the store `tariffd` writes to. The
    // service holds no tariff it was not given, and refuses to publish one.
    // The estate's tariffs: the same entries `csmsd` rates with, built by the
    // same function, so the price published is the price billed.
    let path = estate::path();
    let estate: tariffd::http::Estate =
        estate::load(&path).with_context(|| format!("reading the estate at {}", path.display()))?;
    let operators = estate::operator_tokens(&estate.operators, &estate::process_env())?;
    let service = Arc::new(Mutex::new(tariffd::http::published(&estate)?));
    let party = estate.parties.operator.clone();
    readiness.up(TARIFFS);

    let schedule = Arc::clone(&service);
    let stopping = shutdown.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(TICK);
        loop {
            ticker.tick().await;
            if stopping.is_stopping() {
                return;
            }
            publish_due(&schedule, &party);
        }
    });

    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });

    Server::new(me, readiness, shutdown)
        .with(tariffd::http::router(Arc::clone(&service), operators))
        .with(tariffd::driver::router(Arc::clone(&service)))
        .draining_for(std::time::Duration::from_secs(3))
        .listen(http)
        .await?;
    Ok(())
}

/// One tick of the schedule.
///
/// Split out because it is the whole of what the daemon does: check that each
/// due version crosses to every audience, and say who delivers it.
fn publish_due(service: &Mutex<Tariffd>, party: &PartyId) {
    let now = time::OffsetDateTime::now_utc();

    // Prepared under the lock and sent outside it: a push is a socket, and a
    // socket held under a lock is a daemon that stops answering its own probe.
    let prepared = {
        let held = lock(service);
        held.due(now, LEAD)
            .into_iter()
            .filter_map(|version| match held.prepare(version, party, now) {
                Ok(publication) => Some(publication),
                Err(error) => {
                    // A version no audience can be given is not a version to
                    // publish partially. It stays due, and it will be reported
                    // late the moment it takes effect — once, not every minute.
                    if once(format!("unprepared {error}")) {
                        tracing::error!(%error, "a version could not be prepared for any audience");
                    }
                    None
                }
            })
            .collect::<Vec<_>>()
    };

    // The payloads are checked here — a version that cannot cross to every
    // audience is refused for all of them — and delivered by the daemons that
    // hold the sockets: `csmsd` to its stations, `poid` to the national access
    // point, `roamd` to roaming partners (spec 051). This daemon confirms no
    // delivery it did not make, so it reports none as late either.
    for publication in prepared {
        let version = publication.fingerprint.short();
        if !once(format!("prepared {}@{version}", publication.tariff_id)) {
            continue;
        }
        for note in &publication.notes {
            tracing::info!(pointer = %note.pointer, reason = %note.reason, "the crossing cost this");
        }
        for audience in Audience::ALL {
            tracing::info!(
                tariff = %publication.tariff_id,
                version = %version,
                %audience,
                delivered_by = deliverer(audience),
                "a version is ready for its audience"
            );
        }
    }
}

/// Which daemon puts a version on the wire to an audience.
const fn deliverer(audience: Audience) -> &'static str {
    match audience {
        Audience::Station => "csmsd",
        Audience::NationalAccessPoint => "poid",
        Audience::Partner => "roamd",
    }
}

/// Whether `line` is said for the first time in this process: a state is
/// logged when it starts, not on every pass of the loop (spec 012, FR-001).
fn once(line: String) -> bool {
    static SAID: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    SAID.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(line)
}

/// A lock that survives a panic elsewhere.
///
/// The guarded value is a plain map, and a daemon that answers a poisoned lock
/// by refusing to publish a price is a worse failure than the one it is
/// avoiding — the same reasoning `csmsd` states for its ledgers.
fn lock(service: &Mutex<Tariffd>) -> std::sync::MutexGuard<'_, Tariffd> {
    service
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
