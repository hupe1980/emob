//! `sited` steers one site; `sited identity` creates the certificate it goes by
//! and prints the SKI the control box has to trust.

use anyhow::{Context as _, Result};
use emob_service::{Identity, Shutdown, estate, identity, journal};
use sited::daemon::{Estate, Options, SITE, run};

#[tokio::main]
async fn main() -> Result<()> {
    let me: Identity = identity!();
    let path = estate::path();
    let estate: Estate =
        estate::load(&path).with_context(|| format!("reading the estate at {}", path.display()))?;
    let site = estate.site(std::env::var(SITE).ok().as_deref())?;
    let dir = path
        .parent()
        .map_or_else(|| ".".into(), std::path::Path::to_path_buf);

    match std::env::args().nth(1).as_deref() {
        None => {}
        Some("identity") => {
            let (identity, new) = sited::identity::create(&site, &dir)?;
            let (certificate, key) = sited::identity::files(&site, &dir);
            println!(
                "site         {}\ncertificate  {}{}\nkey          {}\nSKI          {}\n\n\
                 Enter this SKI at the control box.",
                site.spec.id,
                certificate.display(),
                if new { " (new)" } else { "" },
                key.display(),
                identity.ski.to_display_string(),
            );
            return Ok(());
        }
        Some(other) => anyhow::bail!("sited has one command, `identity`; {other:?} is not one"),
    }

    emob_service::telemetry::init(me, "info,sited=debug");
    let shutdown = Shutdown::new();
    let signal = shutdown.clone();
    tokio::spawn(async move { signal.on_signal().await });
    let http = emob_service::serve::bind_address("sited", "127.0.0.1:9586")?;
    let running = run(Options {
        http,
        ops: emob_service::serve::ops_address("sited", http)?,
        journal: journal::dir().join("sited"),
        dir,
        site,
        estate,
        env: estate::process_env(),
        shutdown,
        identity: me,
        clock: emob_service::system_clock(),
    })
    .await?;
    running.wait().await;
    Ok(())
}
