//! The standalone customer portal. Customers sign in at the operator's identity provider; the provider daemon owns the grants, billing the charging receipts, and the account system the bills.
#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]
mod browser;
mod client;
mod signin;
mod views;

use std::net::{IpAddr, SocketAddr};

use anyhow::{Context as _, Result, ensure};
use emob_service::estate::{Portal, ReceiptSection, Services};
use emob_service::{Identity, Readiness, Server, Shutdown, serve};
use reqwest::Url;
use serde::Deserialize;

/// What the portal reads of the estate.
#[derive(Clone, Deserialize)]
pub struct Estate {
    /// Whom to tell about a vulnerability: `/.well-known/security.txt`.
    #[serde(default)]
    pub security: Option<emob_service::estate::Security>,
    /// Browser-facing origin used for form and cookie security.
    pub portal: Portal,
    /// Where the staff sign in: a customer's token must never be one of theirs.
    #[serde(default)]
    pub staff: Option<emob_service::estate::Staff>,
    /// Owner addresses on the private service network.
    pub services: Services,
    /// Browser-facing origin of permitted charging receipts.
    pub receipts: Option<ReceiptSection>,
    /// The account system, whose portal holds the customer's bills and balance.
    #[serde(default)]
    pub account_system: Option<emob_service::estate::AccountSystem>,
}

fn origin(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).context("expected an absolute HTTP(S) origin")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/",
        "expected an HTTP(S) origin without credentials, path, query or fragment"
    );
    Ok(url)
}

impl Estate {
    /// Validate the browser and owner origins and the identity provider before serving.
    ///
    /// # Errors
    ///
    /// Returns the affected configuration field when a URL is invalid, when public HTTP leaves loopback, or what `[portal.sign_in]` refuses.
    pub fn validate(&self) -> Result<()> {
        let portal = origin(&self.portal.public_url).context("portal.public_url")?;
        let loopback = portal.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        });
        ensure!(
            portal.scheme() == "https" || loopback,
            "portal.public_url requires HTTPS outside loopback"
        );
        self.portal.sign_in.validate("portal.sign_in")?;
        if let Some(staff) = &self.staff {
            staff.apart_from(&self.portal.sign_in)?;
        }
        origin(&self.services.empd).context("services.empd")?;
        origin(&self.services.billd).context("services.billd")?;
        if let Some(system) = &self.account_system {
            system.validate()?;
        }
        if let Some(receipts) = &self.receipts {
            origin(&receipts.public_url).context("receipts.public_url")?;
        }
        for (key, url) in [
            ("portal.imprint_url", &self.portal.imprint_url),
            ("portal.privacy_url", &self.portal.privacy_url),
        ] {
            if let Some(url) = url {
                let parsed = Url::parse(url).with_context(|| format!("{key}: {url}"))?;
                ensure!(
                    parsed.scheme() == "https",
                    "{key} must be an https:// page the operator publishes, not {url}"
                );
            }
        }
        Ok(())
    }

    /// What `/readyz` says about the legal information a consumer page needs
    /// [DDG § 5]: one note per link the operator has not given.
    fn legal_notes(&self) -> Vec<&'static str> {
        let mut notes = Vec::new();
        if self.portal.imprint_url.is_none() {
            notes.push("portal.imprint_url is not set: the portal shows no imprint (DDG § 5)");
        }
        if self.portal.privacy_url.is_none() {
            notes.push("portal.privacy_url is not set: the portal shows no privacy notice");
        }
        notes
    }
}

/// Dependencies for starting the portal as a process or in an embedded estate.
pub struct Options {
    /// HTTP listener address, including port zero for an embedded instance.
    pub http: SocketAddr,
    /// The operations listener: `/livez`, `/readyz`, `/metrics` (port `0` in a test).
    pub ops: SocketAddr,
    /// Customer, receipt and owner origins.
    pub estate: Estate,
    /// Where the client secret is looked up.
    pub env: emob_service::estate::Env,
    /// Graceful shutdown signal.
    pub shutdown: Shutdown,
    /// Service name and version.
    pub identity: Identity,
}

/// Running customer listener.
pub struct Running {
    /// Bound HTTP address.
    pub http: SocketAddr,
    /// Where the probes and metrics answer.
    pub ops: SocketAddr,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Running {
    /// Wait until the process receives its shutdown signal.
    ///
    /// # Errors
    ///
    /// Returns an error if the server task or listener failed.
    pub async fn wait(self) -> Result<()> {
        self.task.await?
    }

    /// Release the listener immediately for an embedded estate restart.
    pub async fn kill(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

/// Start the customer listener and attach the estate health endpoints.
///
/// # Errors
///
/// Returns an error for invalid configuration, an unset client secret, HTTP client initialization or a bind failure.
pub async fn run(opts: Options) -> Result<Running> {
    run_with_clock(opts, emob_service::system_clock()).await
}

/// [`run`] on a clock a test moves: sessions end by it.
///
/// # Errors
///
/// As [`run`].
pub async fn run_with_clock(opts: Options, clock: emob_service::Clock) -> Result<Running> {
    opts.estate.validate()?;
    let owners = client::Owners::new(&opts.estate, &opts.env, clock)?;
    let ready = Readiness::new().expecting("portal");
    ready.up("portal");
    let service = opts.estate.legal_notes().into_iter().fold(
        Server::new(opts.identity, ready, opts.shutdown)
            .public(Some(opts.estate.portal.public_url.clone()))
            .disclosing(opts.estate.security.as_ref()),
        Server::noting,
    );
    let service = service.with(browser::routes(owners));
    let serve::Listeners {
        public: listener,
        public_addr: http,
        ops: operations,
        ops_addr,
    } = serve::Listeners::bind(opts.http, opts.ops).await?;
    let task = tokio::spawn(async move { Ok(service.serve_with_ops(listener, operations).await?) });
    Ok(Running {
        http,
        ops: ops_addr,
        task,
    })
}
