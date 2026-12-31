//! A simulated control box for the demo and `just dev`: it plays the grid
//! operator towards one `sited` on loopback.
//!
//! ```sh
//! cargo run -p sited --example control_box -- identity target/dev-tls/control-box
//! cargo run -p sited --example control_box -- target/dev-tls/control-box <sited's SKI> 127.0.0.1:4712
//! ```
//!
//! It then reads lines: a power in kW, `free`, or `silent` to fall
//! silent until the next power.

mod guard;

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use eebus::cert::{self, CertParams, Identity};
use guard::{ControlBox, Grid};
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive as _;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::sync::{mpsc, watch};

const USAGE: &str =
    "control_box identity <file> | control_box <file> <SKI of sited> <127.0.0.1:port> [kW]";

fn files(base: &Path) -> (PathBuf, PathBuf) {
    (base.with_extension("pem"), base.with_extension("key"))
}

fn identity(base: &Path) -> Result<Identity> {
    let (certificate, key) = files(base);
    let read = |path: &Path| {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
    };
    Ok(Identity::from_pem(&read(&certificate)?, &read(&key)?)?)
}

fn create(base: &Path) -> Result<Identity> {
    let (certificate, key) = files(base);
    if certificate.exists() {
        return identity(base);
    }
    let made = cert::self_signed(CertParams::new(guard::SHIP_ID))?;
    std::fs::write(&key, made.key_pem())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::write(&certificate, made.certificate_pem())?;
    Ok(made)
}

fn said(line: &str) -> Result<Grid> {
    if line == "free" {
        return Ok(Grid::Free);
    }
    let kw = Decimal::from_str_exact(line)
        .with_context(|| format!("{line:?} is not a power in kW, `free` or `silent`"))?;
    (kw * Decimal::from(1_000))
        .to_i64()
        .map(|watts| Grid::AtMost(watts, None))
        .context("not a power")
}

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (base, site, address, first) = match args.as_slice() {
        ["identity", base] => {
            println!("{}", create(Path::new(base))?.ski.to_display_string());
            return Ok(());
        }
        [base, site, address] => (base, site, address, Grid::Free),
        [base, site, address, kw] => (base, site, address, said(kw)?),
        _ => anyhow::bail!("usage: {USAGE}"),
    };
    let (base, site, address) = (Path::new(base), site.parse()?, address.parse()?);
    let (told, mut heard) = mpsc::unbounded_channel();
    let (grid, _) = watch::channel(first);
    let dial = || -> Result<_> {
        let control_box = ControlBox::new(identity(base)?, site, address, 4_200)?;
        Ok(tokio::spawn(
            control_box.run(grid.subscribe(), told.clone()),
        ))
    };
    let mut running = Some(dial()?);
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut listening = true;
    loop {
        let ended = async {
            match &mut running {
                Some(running) => running.await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            Some(said) = heard.recv() => println!("{said}"),
            ended = ended => return ended?,
            line = lines.next_line(), if listening => match line?.as_deref().map(str::trim) {
                None => listening = false,
                Some("") => {}
                Some("silent") => {
                    if let Some(running) = running.take() {
                        running.abort();
                    }
                    println!("silent");
                }
                Some(line) => match said(line) {
                    Ok(now) => {
                        grid.send_replace(now);
                        if running.is_none() {
                            running = Some(dial()?);
                        }
                    }
                    Err(error) => println!("{error:#}"),
                },
            },
        }
    }
}
