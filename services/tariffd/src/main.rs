//! `tariffd`: the daemon that publishes a tariff version.
//!
//! Every tick it asks which versions take effect within the lead and checks that each
//! crosses to all three audiences. See [`tariffd`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;

use anyhow::{Context as _, Result};
use emob_core::PartyId;
use emob_service::{Identity, Readiness, Server, Shutdown, estate, identity};
use tariffd::{Audience, Tariffd};

/// What the daemon waits for before it takes traffic.
const TARIFFS: &str = "tariffs";

/// How far ahead of a version taking effect it is published: the price has to be known to
/// the driver **before** they initiate a session `[AFIR Art. 5(4)]`.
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

    // The estate's tariffs: the same entries `csmsd` rates with, built by the same
    // function, so the price published is the price billed.
    let path = estate::path();
    let estate: tariffd::http::Estate =
        estate::load(&path).with_context(|| format!("reading the estate at {}", path.display()))?;
    let operators =
        emob_service::Operators::of(estate.staff.as_ref(), emob_service::system_clock())?;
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

/// One tick of the schedule: check that each due version crosses to every audience, and
/// say who delivers it.
fn publish_due(service: &Mutex<Tariffd>, party: &PartyId) {
    let now = time::OffsetDateTime::now_utc();

    // The lock is held only to prepare.
    let prepared = {
        let held = lock(service);
        held.due(now, LEAD)
            .into_iter()
            .filter_map(|version| match held.prepare(version, party, now) {
                Ok(publication) => Some(publication),
                Err(error) => {
                    // A version no audience can be given is not a version to
                    // publish partially. It is said once, not every minute.
                    if once(format!("unprepared {error}")) {
                        tracing::error!(%error, "a version could not be prepared for any audience");
                    }
                    None
                }
            })
            .collect::<Vec<_>>()
    };

    // A version that cannot cross to every audience is refused for all of them. The
    // daemons that hold the sockets deliver the payloads: `csmsd` to its stations, `poid`
    // to the national access point, `roamd` to roaming partners.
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

/// Whether `line` is said for the first time in this process: a state is logged when it
/// starts, not on every pass of the loop.
fn once(line: String) -> bool {
    static SAID: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    SAID.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(line)
}

/// A lock that survives a panic elsewhere: the guarded value is a plain map, and
/// publishing has to go on.
fn lock(service: &Mutex<Tariffd>) -> std::sync::MutexGuard<'_, Tariffd> {
    service
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
