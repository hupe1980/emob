//! `poid`: the daemon that publishes an operator's charge points.
//!
//! `[AFIR Art. 20(2)]` splits the duty in two, and so does the profile: the **table** is
//! the estate as it stands and goes out on a cadence, a **status** message is a change
//! and goes out when there is one. See [`poid`].

use std::net::SocketAddr;

use anyhow::{Context as _, Result};
use emob_poi::datex::Publisher;
use emob_poi::site::Facility;
use emob_service::head::{self, SigningKey};
use emob_service::journal::Journal as _;
use emob_service::{Identity, Readiness, Server, Shutdown, estate, identity};
use poid::Ledger;

/// What the daemon waits for before it takes traffic.
const INVENTORY: &str = "inventory";

#[tokio::main]
async fn main() -> Result<()> {
    let me: Identity = identity!();
    emob_service::telemetry::init(me, "info,poid=debug");

    let http: SocketAddr = emob_service::serve::bind_address("poid", "127.0.0.1:9582")?;

    let readiness = Readiness::new().expecting(INVENTORY);
    let shutdown = Shutdown::new();

    // Which snapshot the access point holds comes back from the journal. Without it the
    // whole estate would be published again after every restart, which an access point
    // rate-limits.
    //
    // The journal's head is signed after every append, so a copy cut short by a restored
    // backup or an edit refuses to start.
    let journal_path = emob_service::journal::dir().join("poid");
    tracing::info!(path = %journal_path.display(), "folding the journal");
    let journal = emob_service::journal::Store::options()
        .named("poid")
        .signed(SigningKey::for_daemon("poid", &estate::process_env())?)
        .file(&journal_path)
        .context("opening poid's journal against its signed head — see EMOB_JOURNAL_DIR")?;
    let latest = journal.latest();
    let ledger = Ledger::open(journal).context("folding poid's journal")?;
    let held = ledger
        .last_accepted()
        .context("reading what the access point last took")?;

    let path = estate::path();
    let estate: poid::http::Estate =
        estate::load(&path).with_context(|| format!("reading the estate at {}", path.display()))?;
    let env = estate::process_env();
    let operators =
        emob_service::Operators::of(estate.staff.as_ref(), emob_service::system_clock())?;
    let service = estate::service_credential(&estate.services, &env)?;
    let sites = poid::http::sites(&estate)?;
    let mut view = poid::http::View::of(&sites, held.clone());
    if estate.mobilithek.is_none() {
        view.dynamic.problem = Some("No registered Mobilithek offers configured".to_owned());
    }

    // The identifier the national access point issued: refused when absent rather than
    // published as a placeholder.
    let publisher = Publisher {
        country: estate.parties.operator.country_code().to_owned(),
        national_identifier: std::env::var("POID_NAP_IDENTIFIER")
            .ok()
            .filter(|value| !value.trim().is_empty())
            .context(
                "POID_NAP_IDENTIFIER is not set: the identifier the national access point \
                 issued this operator — `just dev-keys` sets DE-NAP-DEV for one machine",
            )?,
        language: "de".to_owned(),
    };
    let table = Facility::new(format!("{}-TABLE", estate.parties.operator));
    // Checked now, so a tariff or a [mobilithek] section that cannot work
    // refuses the start rather than the first round. A price the profile
    // cannot state costs only its own points their price.
    for (tariff, reason) in poid::unpublishable(&estate.tariffs, time::OffsetDateTime::now_utc())? {
        tracing::error!(%tariff, %reason, "this tariff's price is left out of the feed");
    }
    let client = estate
        .mobilithek
        .as_ref()
        .map(poid::push::client)
        .transpose()?;
    match &held {
        Some(accepted) => tracing::info!(
            published_at = %accepted.published_at,
            accepted_at = %accepted.at,
            head = ledger.journal().head().map(|head| head.position).unwrap_or_default(),
            "the access point holds this snapshot, and a status message may address its versions"
        ),
        None => tracing::warn!(
            "no snapshot has ever been accepted: every point this operator runs is absent from \
             the feed `[AFIR Art. 20(2)]`"
        ),
    }
    readiness.up(INVENTORY);

    // The local view stays available in estates without registered offers.
    let shared = std::sync::Arc::new(std::sync::RwLock::new(view));
    if let Some(receiver) = client {
        let source = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let token = service.clone();
        let checkpoint = ledger.last_dynamic()?;
        shared
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dynamic = checkpoint.delivery.clone();
        let mut worker = poid::live::Worker {
            ledger,
            publisher,
            table,
            estate,
            receiver,
            source,
            token,
            held,
            checkpoint,
        };
        let (view, stopping) = (std::sync::Arc::clone(&shared), shutdown.clone());
        tokio::spawn(async move {
            let mut delay = 5;
            loop {
                match worker.round(&view).await {
                    Ok(()) => delay = 5,
                    Err(error) => {
                        tracing::warn!(%error, "publication incomplete");
                        let problem = Some(
                            if error.downcast_ref::<poid::push::Refused>().is_some() {
                                format!("{error:#}")
                            } else {
                                "Source data could not be read consistently or represented in the registered profile".to_owned()
                            },
                        );
                        if worker.checkpoint.delivery.problem != problem {
                            worker.checkpoint.delivery.problem = problem;
                            if let Err(error) = worker.ledger.progress(
                                &worker.checkpoint,
                                &worker.checkpoint.delivery,
                                None,
                            ) {
                                tracing::error!(%error,"cannot persist publication evidence");
                                return;
                            }
                        }
                        let mut current = view
                            .write()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        current.dynamic.clone_from(&worker.checkpoint.delivery);
                        current.last_accepted.clone_from(&worker.held);
                        delay = (delay * 2).min(30);
                    }
                }
                tokio::select! {
                    () = tokio::time::sleep(std::time::Duration::from_secs(delay)) => {}
                    () = stopping.wait() => return,
                }
            }
        });
    }

    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });

    Server::new(me, readiness, shutdown)
        .with(
            poid::http::router(shared, operators.clone()).merge(emob_service::serve::head_only(
                head::router("poid", latest),
                emob_service::Token::new(service.expose()),
                operators,
            )),
        )
        .draining_for(std::time::Duration::from_secs(3))
        .listen(http)
        .await?;
    Ok(())
}
