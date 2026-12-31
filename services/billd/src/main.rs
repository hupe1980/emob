//! `billd`, the daemon that closes a month. Configuration only; what runs is
//! [`billd::daemon::run`].

use anyhow::{Context as _, Result};
use billd::daemon::{Options, run};
use emob_service::{Identity, Shutdown, estate, identity, journal};

#[tokio::main]
async fn main() -> Result<()> {
    let me: Identity = identity!();
    emob_service::telemetry::init(me, "info,billd=debug");

    let path = estate::path();
    let mut estate: billd::daemon::Estate =
        estate::load(&path).with_context(|| format!("reading the estate at {}", path.display()))?;
    estate.dir = path.parent().map(ToOwned::to_owned).unwrap_or_default();

    let shutdown = Shutdown::new();
    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });

    let running = run(Options {
        http: emob_service::serve::bind_address("billd", "127.0.0.1:9584")?,
        ops: emob_service::serve::ops_address(
            "billd",
            emob_service::serve::bind_address("billd", "127.0.0.1:9584")?,
        )?,
        journal: journal::dir().join("billd"),
        estate,
        env: estate::process_env(),
        shutdown,
        identity: me,
    })
    .await?;
    running.wait().await;
    Ok(())
}
