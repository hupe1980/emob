//! The shell every emob daemon shares: configuration, the estate file, the journal,
//! sign-in, the HTTP server and its probes, signed webhooks.
//!
//! ```
//! use emob_service::Actor;
//!
//! // Every journal record names who caused it, in a spelling that round-trips.
//! let actor: Actor = "station:CP-1".parse()?;
//! assert_eq!(actor.to_string(), "station:CP-1");
//! assert!("station:".parse::<Actor>().is_err(), "an empty identity is refused");
//! # Ok::<(), emob_service::ActorError>(())
//! ```
//!
//! The domain crates do no I/O and take every instant as an argument; this crate is where
//! a daemon's clock, sockets and files are.
//!
//! `cargo run -p emob-service --example heartbeat` is the smallest service on it.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic, clippy::nursery)]
#![allow(
    clippy::module_name_repetitions,
    reason = "`ServerError` in `serve` is the name the type has at every call site"
)]

pub mod agent;
pub mod authority;
pub mod cloudevent;
pub mod config;
#[cfg(feature = "dataschema")]
pub mod dataschema;
pub mod estate;
pub mod head;
pub mod health;
#[cfg(feature = "local-idp")]
pub mod idp;
pub mod journal;
pub mod metrics;
pub mod oidc;
pub mod page;
pub mod publication;
pub mod recovery;
pub mod security_txt;
pub mod serve;
pub mod session;
pub mod shutdown;
pub mod telemetry;
pub mod ui;
pub mod vault;
pub mod webhook;
pub mod witness;

// `Role` is `emob-core`'s — see its documentation for why one concept has one
// type here.
pub use authority::{Agents, Capabilities, Operators, PartyScope, Principal, Token, caps};
pub use config::{ConfigError, Secret, load, load_from};
pub use emob_core::Role;
pub use emob_events::{Actor, ActorError};
pub use health::{Identity, Probe, Readiness};
pub use journal::{Folded, Journal, JournalError, Kinded, Record};
pub use serve::{Server, ServerError};
pub use shutdown::Shutdown;
pub use webhook::{Delivery, SecretError};

/// Where a daemon reads "now" from.
///
/// `main` passes [`system_clock`]; a test or a simulated estate passes its own, so a run
/// is reproducible.
pub type Clock = std::sync::Arc<dyn Fn() -> time::OffsetDateTime + Send + Sync>;

/// The wall clock.
#[must_use]
pub fn system_clock() -> Clock {
    std::sync::Arc::new(time::OffsetDateTime::now_utc)
}
