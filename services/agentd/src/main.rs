//! `agentd`: the agents at work; `agentd keys` prints the `public_key` of each
//! one that signs. Configuration only; what runs is
//! [`agentd::daemon::run`].

use agentd::daemon::{Options, keys, run};
use anyhow::{Context as _, Result};
use emob_service::{Identity, Shutdown, estate, identity, journal, serve};

#[tokio::main]
async fn main() -> Result<()> {
    let path = estate::path();
    let mut estate: agentd::estate::Estate =
        estate::load(&path).with_context(|| format!("reading the estate at {}", path.display()))?;
    estate.dir = path.parent().map(ToOwned::to_owned).unwrap_or_default();
    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("keys") => {
            for (agent, key) in keys(&estate, &estate::process_env())? {
                println!("{agent} {key}");
            }
            return Ok(());
        }
        Some(other) => anyhow::bail!("agentd has one command, `keys`; {other:?} is not one"),
    }
    let me: Identity = identity!();
    emob_service::telemetry::init(me, "info,agentd=debug,agentplane=warn");
    let shutdown = Shutdown::new();
    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });
    let http = serve::bind_address("agentd", "127.0.0.1:9580")?;
    run(Options {
        http,
        ops: serve::ops_address("agentd", http)?,
        journal: journal::dir().join("agentd"),
        estate,
        env: estate::process_env(),
        shutdown,
        identity: me,
        clock: emob_service::system_clock(),
        rhythm: None,
    })
    .await?
    .wait()
    .await;
    Ok(())
}
