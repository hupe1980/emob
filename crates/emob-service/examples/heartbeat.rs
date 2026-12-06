//! The smallest service on `emob-service`: one configuration file, one journal,
//! one fact per start, one read route, and the probes every emob daemon has.
//!
//! ```sh
//! cargo run -p emob-service --example heartbeat -- --check-config
//! cargo run -p emob-service --example heartbeat
//! curl -s localhost:9599/v1/heartbeat     # {"starts":1,"greeting":"still here"}
//! curl -s localhost:9699/readyz           # the operations port: public + 100
//! ```
//!
//! Stop it with Ctrl-C and start it again: the count comes back from the
//! journal, one higher. Walked through in the guide
//! <https://hupe1980.github.io/emob/docs/service-sdk/>.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::{Json, Router, extract::State, routing::get};
use emob_service::journal::{Folded, Kinded, Store};
use emob_service::{Actor, Identity, Readiness, Server, Shutdown};
use serde::{Deserialize, Serialize};

/// `heartbeat.toml`. Unknown keys are refused, so a typo is not a default.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    /// Where the journal lives.
    journal: PathBuf,
    /// What the read route answers beside the count.
    greeting: String,
}

/// The one fact this service decides. A service's state is its journal: what
/// it knows after a restart is what it recorded before.
#[derive(Debug, Serialize, Deserialize)]
enum Fact {
    /// The service started.
    Started {
        /// When, in RFC 3339.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
}

impl Kinded for Fact {
    fn kind(&self) -> &'static str {
        match self {
            Self::Started { .. } => "started",
        }
    }
}

/// The state the journal folds into.
#[derive(Debug, Default)]
struct Starts(u64);

fn apply(state: &mut Starts, fact: Fact) {
    match fact {
        Fact::Started { .. } => state.0 += 1,
    }
}

type Journal = Arc<Mutex<Folded<Starts, Fact, Store>>>;

#[derive(Serialize)]
struct Answer {
    starts: u64,
    greeting: String,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("heartbeat: {error}");
            std::process::ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    let me = Identity::new("heartbeat", env!("CARGO_PKG_VERSION"));
    emob_service::telemetry::init(me, "info");

    let path = std::env::var_os("HEARTBEAT_CONFIG").map_or_else(
        || {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/examples/heartbeat.toml"
            ))
        },
        PathBuf::from,
    );
    let config: Config = emob_service::config::load(&path, "HEARTBEAT")?;
    // HEARTBEAT_HTTP_BIND, else EMOB_HTTP_BIND, else the loopback default.
    let http = emob_service::serve::bind_address("heartbeat", "127.0.0.1:9599")?;

    if std::env::args().any(|arg| arg == "--check-config") {
        println!("{:<8} {}", "journal", config.journal.display());
        println!("{:<8} http://{http}/v1/heartbeat", "serves");
        println!(
            "{:<8} /livez /readyz /metrics on the public port + 100",
            "probes"
        );
        return Ok(());
    }

    let readiness = Readiness::new().expecting("journal");
    let shutdown = Shutdown::new();

    // Rebuild the state from the journal, then record this start before
    // serving anything: a fact that is not durable was not decided.
    let mut folded = Folded::open(Starts::default(), Store::open(&config.journal)?, apply)?;
    folded.record(
        &Actor::Timer,
        Fact::Started {
            at: time::OffsetDateTime::now_utc(),
        },
    )?;
    tracing::info!(starts = folded.state().0, "started");
    let journal: Journal = Arc::new(Mutex::new(folded));
    readiness.up("journal");

    let greeting = config.greeting;
    let routes = Router::new()
        .route(
            "/v1/heartbeat",
            get(|State(journal): State<Journal>| async move {
                let starts = journal.lock().map_or(0, |folded| folded.state().0);
                Json(Answer { starts, greeting })
            }),
        )
        .with_state(journal);

    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });

    Server::new(me, readiness, shutdown)
        .with(routes)
        .listen(http)
        .await?;
    Ok(())
}
