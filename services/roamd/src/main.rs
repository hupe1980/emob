//! `roamd`: the roaming daemon.
//!
//! **Outbound**, every tick: write each pending consignment in the version its partner is
//! registered in, record the body's digest, send, and record what came back. Then log
//! every record its partner agreed to have by now and does not, against *that partner's
//! own* window: a delivered session nobody has been billed for.
//!
//! **Inbound**, a partner pushes and is answered with a [`roamd::Verdict`]. The router is
//! mounted at `/ocpi/<version>`, behind the reach-back guard of [`roamd::reach`].
//!
//! This file is configuration only; [`roamd::daemon::run`] runs the daemon.

use anyhow::{Context as _, Result};
use emob_service::{Identity, Shutdown, estate, identity, journal};
use roamd::daemon::{Options, run};

#[tokio::main]
async fn main() -> Result<()> {
    let me: Identity = identity!();
    emob_service::telemetry::init(me, "info,roamd=debug");

    let path = estate::path();
    let estate: roamd::daemon::Estate =
        estate::load(&path).with_context(|| format!("reading the estate at {}", path.display()))?;

    let shutdown = Shutdown::new();
    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });

    let running = run(Options {
        http: emob_service::serve::bind_address("roamd", "127.0.0.1:9583")?,
        ops: emob_service::serve::ops_address(
            "roamd",
            emob_service::serve::bind_address("roamd", "127.0.0.1:9583")?,
        )?,
        journal: journal::dir().join("roamd"),
        estate,
        env: estate::process_env(),
        shutdown,
        identity: me,
    })
    .await?;
    running.wait().await;
    Ok(())
}
