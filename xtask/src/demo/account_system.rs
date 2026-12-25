//! The account system the demo hands its closed months to: the receiver of
//! `cargo xtask account-system`, in process.

use anyhow::Result;

pub(super) use crate::account_system::{Receiver, judge};

/// Start the receiver on the port the estate names.
pub(super) async fn start(
    addr: std::net::SocketAddr,
    secret: &str,
    token: &str,
) -> Result<(Receiver, tokio::task::JoinHandle<()>)> {
    let receiver = Receiver::new(secret, token, None)?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let serving = receiver.serve(listener);
    Ok((receiver, serving))
}
