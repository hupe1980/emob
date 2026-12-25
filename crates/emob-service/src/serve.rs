//! The HTTP surface every daemon mounts, and the shape of the one it adds.
//!
//! # What is here and what is not
//!
//! Two listeners. The public one carries the daemon's own routes and `/about`.
//! The operations one carries what an orchestrator and a scraper need —
//! `/livez`, `/readyz` and `/metrics` (OPS-1) — and nothing else, so a probe
//! or a metric is never reachable where a station or a browser is.
//!
//! There is no route here that answers a question about charging, because a
//! route that answered one would be a rule living in the shell — and a rule in
//! the shell is a rule CI does not run. The daemons are thin for the same
//! reason `csmsd` is: everything that could be *wrong* is in a domain crate,
//! under test there.

use std::net::SocketAddr;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse as _;
use axum::routing::get;

use crate::health::{Identity, Readiness};
use crate::shutdown::Shutdown;

/// Where a daemon listens, from the environment.
///
/// Three answers in order, and the order is the point.
///
/// 1. `<DAEMON>_HTTP_BIND` — the specific one, for an operator running two of
///    something on one host.
/// 2. `EMOB_HTTP_BIND` — the estate-wide one. A container image sets this, and
///    it is the reason it exists: **the default is loopback, and loopback
///    inside a container is unreachable.** A daemon that came up healthy,
///    logged that it was listening, and answered nothing is the failure this
///    closes — found by running the image rather than by reading it.
/// 3. `fallback` — the daemon's own default, which is a **local** address on
///    purpose. A platform that decides money should not become reachable
///    because somebody forgot to configure it.
///
/// # Errors
///
/// [`ServerError::Bind`] when whichever value was found is not a socket
/// address, naming the variable it came from — because "invalid socket address"
/// with three possible sources is a message that costs an hour.
pub fn bind_address(daemon: &str, fallback: &str) -> Result<SocketAddr, ServerError> {
    let specific = format!("{}_HTTP_BIND", daemon.to_ascii_uppercase());
    let (from, text) = std::env::var(&specific)
        .map(|value| (specific.clone(), value))
        .or_else(|_| {
            std::env::var("EMOB_HTTP_BIND").map(|value| ("EMOB_HTTP_BIND".to_owned(), value))
        })
        .unwrap_or_else(|_| ("the default".to_owned(), fallback.to_owned()));
    text.parse()
        .map_err(|_| ServerError::BadAddress { from, text })
}

/// Where a daemon's **second** socket listens — a CSMS's OCPP endpoint, a site
/// controller's SHIP session.
///
/// Its own variable and **not** `EMOB_HTTP_BIND`: the estate-wide one names the
/// address the shell answers on, and a daemon that applied it to two sockets
/// would bind the second to the first's port and fail at start-up with a
/// message about an address already in use.
///
/// # Errors
///
/// [`ServerError::BadAddress`] when the value is not a socket address.
pub fn bind_socket(variable: &str, fallback: &str) -> Result<SocketAddr, ServerError> {
    let (from, text) = std::env::var(variable).map_or_else(
        |_| ("the default".to_owned(), fallback.to_owned()),
        |value| (variable.to_owned(), value),
    );
    text.parse()
        .map_err(|_| ServerError::BadAddress { from, text })
}

/// Where a daemon's operations listener binds.
///
/// `<DAEMON>_OPS_BIND`, then `EMOB_OPS_BIND`, else the public address with its
/// port plus 100 — so every daemon has a predictable one, and never the public
/// port. A public port of `0` (a test) gives an operations port of `0`.
///
/// # Errors
///
/// [`ServerError::BadAddress`] when a variable is not a socket address;
/// [`ServerError::NoOpsPort`] when the default would pass port 65535.
pub fn ops_address(daemon: &str, public: SocketAddr) -> Result<SocketAddr, ServerError> {
    let specific = format!("{}_OPS_BIND", daemon.to_ascii_uppercase());
    let found = std::env::var(&specific)
        .map(|value| (specific.clone(), value))
        .or_else(|_| {
            std::env::var("EMOB_OPS_BIND").map(|value| ("EMOB_OPS_BIND".to_owned(), value))
        });
    if let Ok((from, text)) = found {
        return text
            .parse()
            .map_err(|_| ServerError::BadAddress { from, text });
    }
    let port = match public.port() {
        0 => 0,
        port => port.checked_add(100).ok_or(ServerError::NoOpsPort {
            variable: specific,
            public: port,
        })?,
    };
    Ok(SocketAddr::new(public.ip(), port))
}

/// A daemon's two listeners, bound before it says it runs.
#[derive(Debug)]
pub struct Listeners {
    /// The public one.
    pub public: tokio::net::TcpListener,
    /// Where it is bound.
    pub public_addr: SocketAddr,
    /// The operations one: `/livez`, `/readyz`, `/metrics`.
    pub ops: tokio::net::TcpListener,
    /// Where it is bound.
    pub ops_addr: SocketAddr,
}

impl Listeners {
    /// Bind the public address and the operations address.
    ///
    /// # Errors
    ///
    /// [`ServerError::Bind`] naming the address that could not be bound.
    pub async fn bind(public: SocketAddr, ops: SocketAddr) -> Result<Self, ServerError> {
        let bind = |addr| async move {
            let listener = tokio::net::TcpListener::bind(addr)
                .await
                .map_err(|source| ServerError::Bind { addr, source })?;
            let bound = listener
                .local_addr()
                .map_err(|source| ServerError::Bind { addr, source })?;
            Ok::<_, ServerError>((listener, bound))
        };
        let (public, public_addr) = bind(public).await?;
        let (ops, ops_addr) = bind(ops).await?;
        Ok(Self {
            public,
            public_addr,
            ops,
            ops_addr,
        })
    }
}

/// What the infrastructure routes read.
#[derive(Debug, Clone)]
struct Infra {
    identity: Identity,
    readiness: Readiness,
    notes: Vec<String>,
    #[cfg(feature = "serde")]
    security: Option<Disclosure>,
}

/// A daemon's security.txt: where the operator's file comes from, the daemon's
/// own public origin, and the clock that judges the file's `Expires`.
#[cfg(feature = "serde")]
#[derive(Clone)]
struct Disclosure {
    source: Source,
    own: Option<String>,
    clock: crate::Clock,
}

/// The operator's file: read from its path on every request, so a renewed and
/// re-signed file is served without a restart, or held in memory for a test.
#[cfg(feature = "serde")]
#[derive(Clone)]
enum Source {
    File(std::path::PathBuf),
    Held(std::sync::Arc<crate::security_txt::SecurityTxt>),
}

#[cfg(feature = "serde")]
impl std::fmt::Debug for Disclosure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Disclosure")
            .field("own", &self.own)
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "serde")]
impl Disclosure {
    /// The file as it is now, or why it cannot be read.
    fn file(&self) -> Result<std::sync::Arc<crate::security_txt::SecurityTxt>, String> {
        match &self.source {
            Source::Held(file) => Ok(file.clone()),
            Source::File(path) => std::fs::read(path)
                .map(|bytes| std::sync::Arc::new(crate::security_txt::SecurityTxt::read(bytes)))
                .map_err(|error| format!("{} cannot be read: {error}", path.display())),
        }
    }

    /// The file and what the daemon does with it now.
    fn judged(
        &self,
    ) -> (
        Option<std::sync::Arc<crate::security_txt::SecurityTxt>>,
        crate::security_txt::Standing,
    ) {
        match self.file() {
            Ok(file) => {
                let standing = file.standing(self.own.as_deref(), (self.clock)());
                (Some(file), standing)
            }
            Err(reason) => (None, crate::security_txt::Standing::Refused { reason }),
        }
    }

    /// What `/readyz` says about it, when anything. Never a reason to be
    /// unready: a security contact does not take a service out of its load
    /// balancer.
    fn note(&self) -> Option<String> {
        use crate::security_txt::Standing;
        match self.judged().1 {
            Standing::Good => None,
            Standing::Expiring { expires } => Some(format!(
                "degraded: security.txt expires on {}; the operator renews and re-signs it",
                expires.date()
            )),
            Standing::Expired { expires } => Some(format!(
                "degraded: security.txt expired on {} and is still served, since a stale \
                 contact beats none; the operator renews and re-signs it",
                expires.date()
            )),
            Standing::Refused { reason } => Some(format!(
                "degraded: /.well-known/security.txt answers 404: {reason}"
            )),
        }
    }
}

/// A daemon's HTTP server.
#[derive(Debug)]
pub struct Server {
    identity: Identity,
    readiness: Readiness,
    shutdown: Shutdown,
    routes: Router,
    drain: std::time::Duration,
    public: Option<String>,
    notes: Vec<String>,
    #[cfg(feature = "serde")]
    security: Option<Disclosure>,
}

impl Server {
    /// A server with the infrastructure routes and nothing else.
    #[must_use]
    pub fn new(identity: Identity, readiness: Readiness, shutdown: Shutdown) -> Self {
        Self {
            identity,
            readiness,
            shutdown,
            routes: Router::new(),
            drain: std::time::Duration::from_secs(5),
            public: None,
            notes: Vec::new(),
            #[cfg(feature = "serde")]
            security: None,
        }
    }

    /// The URL the internet reaches this daemon on, when it has one: the origin
    /// a browser's `Origin` must name for a write, the reason to send HSTS when
    /// it is HTTPS [RFC 6797 §7.2], and the origin security.txt is judged for.
    #[must_use]
    pub fn public(mut self, url: Option<String>) -> Self {
        self.public = url.map(|url| url.trim_end_matches('/').to_owned());
        self
    }

    /// A standing note for `/readyz`: something the operator must fix that is
    /// no reason to take the daemon out of its load balancer, such as a
    /// consumer page without its operator's imprint. Logged at start too.
    #[must_use]
    pub fn noting(mut self, note: impl Into<String>) -> Self {
        self.notes.push(format!("degraded: {}", note.into()));
        self
    }

    /// Mount a daemon's own routes.
    #[must_use]
    pub fn with(mut self, routes: Router) -> Self {
        self.routes = self.routes.merge(routes);
        self
    }

    /// Serve the operator's signed security.txt as written [RFC 9116], judged
    /// for the daemon's own public origin `own`. A file that fails the check
    /// answers 404 and `/readyz` says why; 30 days before `Expires`, and after
    /// it, `/readyz` says so and the file is still served. None of it makes the
    /// daemon unready. Without a file the route answers 404.
    #[cfg(feature = "serde")]
    #[must_use]
    pub fn security(
        mut self,
        file: Option<crate::security_txt::SecurityTxt>,
        own: Option<String>,
    ) -> Self {
        self.security = file.map(|file| Disclosure {
            source: Source::Held(std::sync::Arc::new(file)),
            own,
            clock: crate::system_clock(),
        });
        self
    }

    /// [`security`](Self::security) with the file the estate's `[security]`
    /// names ([`crate::estate::Security::path`]), judged for the daemon's
    /// [`public`](Self::public) URL and read on every request: a renewed file
    /// is served without a restart, and a missing one is a 404 that `/readyz`
    /// names, not a daemon that will not start.
    #[cfg(feature = "serde")]
    #[must_use]
    pub fn disclosing(mut self, security: Option<&crate::estate::Security>) -> Self {
        let beside = crate::estate::path();
        let beside = beside.parent().unwrap_or_else(|| std::path::Path::new("."));
        let own = self.public.clone();
        self.security = security
            .and_then(|security| security.path(beside))
            .map(|path| Disclosure {
                source: Source::File(path),
                own,
                clock: crate::system_clock(),
            });
        self
    }

    /// Judge the security.txt at the instants `clock` gives, for a test.
    #[cfg(feature = "serde")]
    #[must_use]
    pub fn judged_by(mut self, clock: crate::Clock) -> Self {
        if let Some(security) = &mut self.security {
            security.clock = clock;
        }
        self
    }

    /// How long to keep serving after the stop signal.
    ///
    /// The right window is a property of what the daemon does — a CSMS holding
    /// a two-hour session cannot drain it and a publisher can drain in a second
    /// — so it is stated rather than assumed.
    #[must_use]
    pub const fn draining_for(mut self, window: std::time::Duration) -> Self {
        self.drain = window;
        self
    }

    /// The public router, for a test that wants to call it without a socket.
    pub fn router(&self) -> Router {
        let infra = self.infra();
        // The infrastructure route carries its own state and is resolved to a
        // stateless router *before* the merge, so a daemon's routes keep whatever
        // state they were built with.
        let catalog = Catalog {
            daemon: self.identity,
            public: self.public.clone(),
        };
        let shell: Router = Router::new()
            .route("/about", get(about))
            .route(
                API_CATALOG,
                get(move |headers: HeaderMap| std::future::ready(catalog.answer(&headers))),
            )
            .with_state(infra);
        #[cfg(feature = "serde")]
        let shell = match self.security.clone() {
            Some(security) => shell
                .route(
                    crate::security_txt::PATH,
                    get(move || std::future::ready(security_txt(&security))),
                )
                .route(
                    "/security.txt",
                    get(|| {
                        std::future::ready(axum::response::Redirect::permanent(
                            crate::security_txt::PATH,
                        ))
                    }),
                ),
            None => shell,
        };
        let daemon = self.identity.name;
        let guard = std::sync::Arc::new(Guard::new(self.public.as_deref()));
        self.routes
            .clone()
            .merge(shell)
            .layer(axum::middleware::from_fn(move |request, next| {
                guarded(guard.clone(), request, next)
            }))
            .layer(axum::middleware::from_fn(move |request, next| {
                traced(daemon, request, next)
            }))
    }

    /// The operations router: `/livez`, `/readyz`, `/metrics`.
    pub fn ops_router(&self) -> Router {
        Router::new()
            .route("/livez", get(live))
            .route("/readyz", get(ready))
            .route("/metrics", get(metrics))
            .with_state(self.infra())
    }

    fn infra(&self) -> Infra {
        Infra {
            identity: self.identity,
            readiness: self.readiness.clone(),
            notes: self.notes.clone(),
            #[cfg(feature = "serde")]
            security: self.security.clone(),
        }
    }

    /// Bind and serve until the shutdown signal, then drain.
    ///
    /// # Errors
    ///
    /// [`ServerError`] when the address cannot be bound or the server stops
    /// with one.
    pub async fn listen(self, addr: SocketAddr) -> Result<(), ServerError> {
        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|source| ServerError::Bind { addr, source })?;
        self.serve_on(listener).await
    }

    /// Serve on a listener the caller bound — what a daemon started in-process
    /// on port `0` uses, so it can say which port it got. The operations
    /// listener binds at [`ops_address`].
    ///
    /// # Errors
    ///
    /// [`ServerError`] when the operations address cannot be bound or a server
    /// stops with one.
    pub async fn serve_on(self, listener: tokio::net::TcpListener) -> Result<(), ServerError> {
        let public = listener
            .local_addr()
            .map_err(|source| ServerError::Serve { source })?;
        let addr = ops_address(self.identity.name, public)?;
        let ops = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(|source| ServerError::Bind { addr, source })?;
        self.serve_with_ops(listener, ops).await
    }

    /// Serve the public routes on `listener` and the operations routes on `ops`.
    ///
    /// # Errors
    ///
    /// [`ServerError::Serve`] when a server stops with one.
    pub async fn serve_with_ops(
        self,
        listener: tokio::net::TcpListener,
        ops: tokio::net::TcpListener,
    ) -> Result<(), ServerError> {
        // Checked at start as in the health check, so a file that will not be
        // served is in the first lines an operator reads.
        #[cfg(feature = "serde")]
        if let Some(note) = self.security.as_ref().and_then(Disclosure::note) {
            tracing::warn!(daemon = self.identity.name, "{note}");
        }
        for note in &self.notes {
            tracing::warn!(daemon = self.identity.name, "{note}");
        }
        let router = self.router();
        let ops_router = self.ops_router();
        let addr = listener
            .local_addr()
            .map_err(|source| ServerError::Serve { source })?;
        let ops_addr = ops
            .local_addr()
            .map_err(|source| ServerError::Serve { source })?;

        tracing::info!(
            daemon = self.identity.name,
            version = self.identity.version,
            %addr,
            operations = %ops_addr,
            "listening"
        );

        // The two-step stop. Readiness goes first so the orchestrator takes this
        // instance out of rotation, and only then does the drain window start —
        // so the window is time nothing new is being routed into.
        let readiness = self.readiness.clone();
        let shutdown = self.shutdown.clone();
        let drain = self.drain;
        let signal = async move {
            shutdown.wait().await;
            for (name, _) in readiness.report() {
                readiness.set(
                    name,
                    crate::health::Probe::down("this instance is stopping"),
                );
            }
            tracing::info!(?drain, "draining");
            tokio::time::sleep(drain).await;
        };
        let stopped = self.shutdown.clone();
        let operations = connections(ops, ops_router, async move { stopped.wait().await });
        let public = connections(listener, router, signal);
        tokio::join!(public, operations);
        Ok(())
    }
}

/// Serve `router` on `listener` until `signal`, then let open requests finish.
///
/// Every connection is a task of this future's own: when the future is dropped
/// — the daemon's task aborted, as a crash — its connections go with it, and so
/// does every handle they held on the daemon's state and journal. A server
/// whose connections outlived it would keep a journal locked that a restarted
/// instance needs.
async fn connections(
    listener: tokio::net::TcpListener,
    router: Router,
    signal: impl core::future::Future<Output = ()>,
) {
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use hyper_util::server::conn::auto;
    use hyper_util::service::TowerToHyperService;

    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let mut open = tokio::task::JoinSet::new();
    let mut signal = core::pin::pin!(signal);
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let service = TowerToHyperService::new(router.clone());
                let connection = auto::Builder::new(TokioExecutor::new())
                    .serve_connection_with_upgrades(TokioIo::new(stream), service)
                    .into_owned();
                let connection = graceful.watch(connection);
                open.spawn(async move {
                    let _ = connection.await;
                });
            }
            Some(_) = open.join_next(), if !open.is_empty() => {}
            () = &mut signal => break,
        }
    }
    drop(listener);
    tokio::select! {
        () = graceful.shutdown() => {}
        () = tokio::time::sleep(std::time::Duration::from_secs(30)) => {}
    }
    open.shutdown().await;
}

/// The header a request id travels in, both ways.
pub const REQUEST_ID: &str = "x-request-id";

/// An inbound request id, when it is one a log line can carry as it is: 1 to
/// What every answer of a daemon's public router is held to (all-platforms
/// requirement 63): its own origin, and whether it is reached over HTTPS.
#[derive(Debug)]
struct Guard {
    origin: Option<String>,
    https: bool,
}

impl Guard {
    fn new(public: Option<&str>) -> Self {
        let origin = public.and_then(|url| {
            let (scheme, rest) = url.split_once("://")?;
            let host = rest.split('/').next()?;
            Some(format!(
                "{}://{}",
                scheme.to_ascii_lowercase(),
                host.to_ascii_lowercase()
            ))
        });
        let https = origin.as_deref().is_some_and(|o| o.starts_with("https://"));
        Self { origin, https }
    }

    /// Why a state-changing request is refused as cross-site, if it is.
    ///
    /// A browser says where a request comes from in `Sec-Fetch-Site`; one that
    /// does not still sends `Origin` on every write. A client that sends
    /// neither is no browser, so it carries nobody's cookie or Basic
    /// credential across sites, and its own credential is checked as before.
    fn cross_site(&self, headers: &axum::http::HeaderMap) -> Option<String> {
        if let Some(site) = headers.get("sec-fetch-site") {
            return match site.as_bytes() {
                b"same-origin" | b"none" => None,
                other => Some(format!(
                    "Sec-Fetch-Site: {}: a write comes from this site only",
                    String::from_utf8_lossy(other)
                )),
            };
        }
        let origin = headers
            .get(axum::http::header::ORIGIN)?
            .to_str()
            .unwrap_or("?");
        let own = self.origin.clone().or_else(|| {
            let host = headers.get(axum::http::header::HOST)?.to_str().ok()?;
            let scheme = origin.split("://").next().unwrap_or("http");
            Some(format!("{scheme}://{host}"))
        });
        (own.as_deref() != Some(&origin.to_ascii_lowercase()))
            .then(|| format!("Origin: {origin}: a write comes from this site only"))
    }
}

/// The headers the stack's probe checks on every answer, the nonce a page's
/// policy names, and the refusal of a cross-site write before any handler
/// runs. A route that set a header keeps its own value.
async fn guarded(
    guard: std::sync::Arc<Guard>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{HeaderValue, Method, StatusCode, header};
    use axum::response::IntoResponse as _;
    let writes = !matches!(
        *request.method(),
        Method::GET | Method::HEAD | Method::OPTIONS | Method::TRACE
    );
    let refused = guard.cross_site(request.headers()).filter(|_| writes);
    let mut response = if let Some(detail) = refused {
        (
            StatusCode::FORBIDDEN,
            [
                (header::CONTENT_TYPE, "application/problem+json"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            format!(
                r#"{{"type":"about:blank","title":"Forbidden","status":403,"detail":{}}}"#,
                json_string(&detail)
            ),
        )
            .into_response()
    } else {
        let credentials = request.headers().contains_key(header::AUTHORIZATION)
            || request.headers().contains_key(header::COOKIE);
        let mut response = crate::ui::with_nonce(crate::ui::fresh_nonce(), next.run(request)).await;
        if credentials {
            response
                .headers_mut()
                .entry(header::CACHE_CONTROL)
                .or_insert(HeaderValue::from_static("no-store"));
        }
        response
    };
    let page = response
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|kind| kind.as_bytes().starts_with(b"text/html"));
    let status = response.status();
    let headers = response.headers_mut();
    let mut set = |name: header::HeaderName, value: &'static str| {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    };
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::REFERRER_POLICY, "strict-origin-when-cross-origin");
    set(
        header::HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin",
    );
    set(
        header::HeaderName::from_static("permissions-policy"),
        PERMISSIONS_POLICY,
    );
    if !page {
        set(
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; frame-ancestors 'none'",
        );
    }
    if guard.https {
        // A year, as the stack asks; subdomains and preload are the operator's
        // to add at the gateway [RFC 6797 §6.1].
        set(header::STRICT_TRANSPORT_SECURITY, "max-age=31536000");
    }
    if status == StatusCode::TOO_MANY_REQUESTS {
        set(header::RETRY_AFTER, "60");
    } else if status == StatusCode::SERVICE_UNAVAILABLE {
        set(header::RETRY_AFTER, "5");
    }
    response
}

/// What no emob page uses, denied.
const PERMISSIONS_POLICY: &str = "accelerometer=(), camera=(), geolocation=(), gyroscope=(), \
                                  magnetometer=(), microphone=(), payment=(), usb=()";

/// Where a daemon says which APIs it serves `[RFC 9727 § 3]`.
pub const API_CATALOG: &str = "/.well-known/api-catalog";

/// The daemons with operations in `schemas/openapi.json`: their catalog names
/// it. A test keeps the list and the document in step.
const DESCRIBED: [&str; 5] = ["billd", "csmsd", "empd", "roamd", "tariffd"];

/// A daemon's API catalog: the API description and its README, at the tag of
/// the release it runs, so what it links describes what answers.
#[derive(Clone)]
struct Catalog {
    daemon: Identity,
    public: Option<String>,
}

impl Catalog {
    /// `application/linkset+json` with the RFC 9727 profile, and the `Link`
    /// that names the catalog, on `GET` and `HEAD` alike.
    fn answer(&self, headers: &HeaderMap) -> axum::response::Response {
        let anchor = self.public.as_deref().map_or_else(
            || {
                let host = headers
                    .get(header::HOST)
                    .and_then(|h| h.to_str().ok())
                    .unwrap_or("localhost");
                format!("http://{host}/")
            },
            |public| format!("{}/", public.trim_end_matches('/')),
        );
        let repository = env!("CARGO_PKG_REPOSITORY");
        let tag = format!("v{}", self.daemon.version);
        let name = self.daemon.name;
        let mut links = format!(
            r#""service-doc":[{{"href":{},"type":"text/html"}}]"#,
            json_string(&format!(
                "{repository}/blob/{tag}/services/{name}/README.md"
            ))
        );
        if DESCRIBED.contains(&name) {
            let raw = repository.replacen("github.com", "raw.githubusercontent.com", 1);
            let _ = std::fmt::Write::write_fmt(
                &mut links,
                format_args!(
                    r#","service-desc":[{{"href":{},"type":"application/vnd.oai.openapi+json;version=3.1"}}]"#,
                    json_string(&format!("{raw}/{tag}/schemas/openapi.json"))
                ),
            );
        }
        (
            [
                (
                    header::CONTENT_TYPE,
                    r#"application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727""#,
                ),
                (header::LINK, r#"</.well-known/api-catalog>; rel="api-catalog""#),
            ],
            format!(
                r#"{{"linkset":[{{"anchor":{},{links}}}]}}"#,
                json_string(&anchor)
            ),
        )
            .into_response()
    }
}

/// `text` as a JSON string literal.
fn json_string(text: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 64 of `[A-Za-z0-9._-]`. Anything else — a newline, a quote, a kilobyte — is
/// replaced by a fresh id rather than written into somebody's incident
/// timeline (SR-102).
fn request_id(headers: &axum::http::HeaderMap) -> String {
    headers
        .get(REQUEST_ID)
        .and_then(|value| value.to_str().ok())
        .filter(|id| {
            (1..=64).contains(&id.len())
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .map_or_else(
            || {
                let mut bytes = [0_u8; 16];
                aws_lc_rs::rand::fill(&mut bytes)
                    .unwrap_or_else(|_| unreachable!("the system RNG does not fail"));
                hex::encode(bytes)
            },
            str::to_owned,
        )
}

/// One span per request: its id, its method, the **route** it matched and —
/// once a gate admitted somebody — the actor. Never the raw path: for
/// `/r/{token}` that is a capability, and a query string can hold anything.
async fn traced(
    daemon: &'static str,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use tracing::Instrument as _;
    let started = std::time::Instant::now();
    let id = request_id(request.headers());
    let route = request
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let method = request.method().clone();
    let span = tracing::info_span!(
        "request",
        id = %id,
        method = %method,
        route = route.as_deref().unwrap_or("unmatched"),
        actor = tracing::field::Empty,
    );
    continue_trace(&span, request.headers());
    let mut response = next.run(request).instrument(span.clone()).await;
    let status = response.status().as_u16();
    span.in_scope(|| tracing::info!(status, "answered"));
    crate::metrics::request(
        daemon,
        method.as_str(),
        route.as_deref(),
        status,
        started.elapsed(),
    );
    if let Ok(value) = axum::http::HeaderValue::from_str(&id) {
        response.headers_mut().insert(REQUEST_ID, value);
    }
    response
}

/// The longest `tracestate` a request may carry into a span (SR-133).
const MAX_TRACESTATE: usize = 512;

/// Continue the caller's trace: a well-formed W3C `traceparent` becomes the
/// request span's parent (CE-8 allows that for an inbound request outside any
/// other span). The W3C propagator parses it; a malformed one yields no valid
/// context and is dropped, as is a `tracestate` over 512 bytes, never stored
/// (SR-133).
fn continue_trace(span: &tracing::Span, headers: &axum::http::HeaderMap) {
    use opentelemetry::trace::TraceContextExt as _;
    use tracing_opentelemetry::OpenTelemetrySpanExt as _;
    let Some(traceparent) = headers.get("traceparent").and_then(|v| v.to_str().ok()) else {
        return;
    };
    let mut carrier = std::collections::HashMap::new();
    carrier.insert("traceparent".to_owned(), traceparent.to_owned());
    if let Some(state) = headers
        .get("tracestate")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() <= MAX_TRACESTATE)
    {
        carrier.insert("tracestate".to_owned(), state.to_owned());
    }
    let context = opentelemetry::global::get_text_map_propagator(|p| p.extract(&carrier));
    if context.span().span_context().is_valid() {
        let _ = span.set_parent(context);
    }
}

/// Say who a request is acting as: the [`crate::Actor`] a gate authenticated,
/// as a request extension a handler takes with `Extension<Actor>`, and on the
/// request's log span.
pub fn acting(request: &mut axum::extract::Request, actor: crate::Actor) {
    tracing::Span::current().record("actor", tracing::field::display(&actor));
    request.extensions_mut().insert(actor);
}

/// Why a daemon could not serve.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ServerError {
    /// The address could not be bound.
    #[error("{addr} could not be bound: {source}")]
    Bind {
        /// Which address.
        addr: SocketAddr,
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// A configured bind address is not a socket address.
    #[error(
        "{from} is {text:?}, which is not a socket address — a bind is \
         `<host>:<port>`, and inside a container the host has to be `0.0.0.0` \
         because loopback there is reachable by nothing"
    )]
    BadAddress {
        /// Which variable it came from, or "the default".
        from: String,
        /// What it said.
        text: String,
    },
    /// The public port leaves no room for the default operations port.
    #[error(
        "the operations port defaults to the public port plus 100, and {public} \
         leaves no room: set {variable} or EMOB_OPS_BIND"
    )]
    NoOpsPort {
        /// The daemon's own variable.
        variable: String,
        /// The public port.
        public: u16,
    },
    /// The server stopped with an error.
    #[error("the server stopped: {source}")]
    Serve {
        /// Why.
        #[source]
        source: std::io::Error,
    },
}

/// Liveness: the runtime is still scheduling.
///
/// Deliberately says nothing about dependencies. A liveness probe that failed
/// because a database was down would make a restart the cure for something that
/// was never in this process — and restarting a CSMS drops every station's
/// socket.
async fn live() -> StatusCode {
    StatusCode::OK
}

/// Readiness: every declared dependency is up.
///
/// The body lists what is not, because an operator reading a `503` needs the
/// reason in the same request rather than in a log they have to go and find.
///
/// A degraded note (a security.txt about to lapse, or not served) is listed
/// with a `200`: it is the operator's to fix, and no reason to take traffic away.
async fn ready(State(infra): State<Infra>) -> (StatusCode, String) {
    #[cfg(feature = "serde")]
    let mut notes: Vec<String> = infra.security.iter().filter_map(Disclosure::note).collect();
    #[cfg(not(feature = "serde"))]
    let mut notes: Vec<String> = Vec::new();
    notes.extend(infra.notes.iter().cloned());
    if infra.readiness.is_ready() {
        return (StatusCode::OK, notes.join("\n"));
    }
    let mut lines = infra.readiness.blockers();
    lines.extend(notes);
    (StatusCode::SERVICE_UNAVAILABLE, lines.join("\n"))
}

/// `/metrics`: the process's metrics as `OpenMetrics` text.
async fn metrics() -> ([(axum::http::header::HeaderName, &'static str); 1], String) {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            crate::metrics::CONTENT_TYPE,
        )],
        crate::metrics::render(),
    )
}

/// The operator's file as written, or 404 when it fails the check.
#[cfg(feature = "serde")]
fn security_txt(security: &Disclosure) -> axum::response::Response {
    use axum::response::IntoResponse as _;
    match security.judged() {
        (Some(file), standing)
            if !matches!(standing, crate::security_txt::Standing::Refused { .. }) =>
        {
            (
                [(
                    axum::http::header::CONTENT_TYPE,
                    "text/plain; charset=utf-8",
                )],
                file.bytes().to_vec(),
            )
                .into_response()
        }
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Who this is.
async fn about(State(infra): State<Infra>) -> String {
    format!("{} {}", infra.identity.name, infra.identity.version)
}

/// Read a request's headers and body, refusing one over `limit` bytes with `413`.
///
/// On its declared `content-length` before a byte of it is read, and otherwise
/// as soon as the bytes read pass the limit, so an endless body is never
/// buffered whole.
///
/// # Errors
///
/// [`StatusCode::PAYLOAD_TOO_LARGE`].
pub async fn read_bounded(
    request: axum::extract::Request,
    limit: usize,
) -> Result<(axum::http::HeaderMap, axum::body::Bytes), StatusCode> {
    let (parts, body) = request.into_parts();
    let declared = parts
        .headers
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if declared.is_some_and(|length| length > limit) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let bytes = axum::body::to_bytes(body, limit)
        .await
        .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
    Ok((parts.headers, bytes))
}

/// Put routes behind the estate's service token: one daemon calling another,
/// never an operator and never anybody else (spec 051, SR-397).
///
/// `401` without a body for any other bearer, an operator's included —
/// [`crate::estate::service_credential`] already refuses a service token
/// equal to an operator's.
pub fn service_only(routes: Router, service: crate::Token) -> Router {
    let service = std::sync::Arc::new(service);
    routes.layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let service = std::sync::Arc::clone(&service);
            async move {
                let admitted = request
                    .headers()
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "))
                    .is_some_and(|offered| service.verify(offered));
                if admitted {
                    next.run(request).await
                } else {
                    axum::response::IntoResponse::into_response(StatusCode::UNAUTHORIZED)
                }
            }
        },
    ))
}

/// Put a route behind the estate's agent tokens: `csmsd`'s gate and nothing
/// else. An admitted request carries its agent as an [`crate::Actor`]
/// extension ([`acting`]).
///
/// `401` without a body for any other bearer, and for every bearer when the
/// estate lists no agent. Every token is compared; the loop does not stop at
/// a match.
pub fn agent_only(routes: Router, agents: Vec<(crate::Actor, crate::Token)>) -> Router {
    let agents = std::sync::Arc::new(agents);
    routes.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            let agents = std::sync::Arc::clone(&agents);
            async move {
                let offered = request
                    .headers()
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "));
                let mut admitted = None;
                for (actor, token) in agents.iter() {
                    if offered.is_some_and(|offered| token.verify(offered)) {
                        admitted = Some(actor.clone());
                    }
                }
                match admitted {
                    Some(actor) => {
                        acting(&mut request, actor);
                        next.run(request).await
                    }
                    None => axum::response::IntoResponse::into_response(StatusCode::UNAUTHORIZED),
                }
            }
        },
    ))
}

/// Put a daemon's read model behind the estate's operator tokens.
///
/// `401` without a body for anybody else — including everybody, when the estate
/// names no operator: a read model nobody configured access to is one nobody
/// may read, not one everybody may. An admitted request carries its operator
/// as an [`crate::Actor`] extension ([`acting`]).
pub fn operator_only(routes: Router, operators: crate::authority::Operators) -> Router {
    operator_gate(routes, operators, |_| true)
}

/// Require a named operator whose estate grant allows writes. Unknown
/// credentials receive 401 and a valid read-only credential receives 403.
pub fn operator_write(routes: Router, operators: crate::authority::Operators) -> Router {
    operator_gate(
        routes,
        operators,
        crate::authority::OperatorAccess::can_write,
    )
}

/// Require a named operator explicitly granted finance access.
pub fn finance_only(routes: Router, operators: crate::authority::Operators) -> Router {
    operator_gate(
        routes,
        operators,
        crate::authority::OperatorAccess::can_finance,
    )
}

/// Require a named operator granted finance and writes: one who may act on money.
pub fn finance_write(routes: Router, operators: crate::authority::Operators) -> Router {
    operator_gate(routes, operators, |access| {
        access.can_finance() && access.can_write()
    })
}

/// Require a named operator explicitly entrusted with customer erasure.
pub fn privacy_only(routes: Router, operators: crate::authority::Operators) -> Router {
    operator_gate(
        routes,
        operators,
        crate::authority::OperatorAccess::can_privacy,
    )
}

fn operator_gate(
    routes: Router,
    operators: crate::authority::Operators,
    allows: fn(crate::authority::OperatorAccess) -> bool,
) -> Router {
    routes.layer(axum::middleware::from_fn(
        move |mut request: axum::extract::Request, next: axum::middleware::Next| {
            let operators = operators.clone();
            async move {
                use axum::response::IntoResponse as _;
                let authorization = request
                    .headers()
                    .get(axum::http::header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok());
                match operators.admit(authorization) {
                    None => (
                        StatusCode::UNAUTHORIZED,
                        [(axum::http::header::WWW_AUTHENTICATE, "Bearer")],
                    )
                        .into_response(),
                    Some((_, access)) if !allows(access) => StatusCode::FORBIDDEN.into_response(),
                    Some((actor, access)) => {
                        acting(&mut request, actor.clone());
                        request.extensions_mut().insert(access);
                        next.run(request).await
                    }
                }
            }
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower_service::Service as _;

    fn server(readiness: Readiness) -> Server {
        Server::new(Identity::new("testd", "0.1.0"), readiness, Shutdown::new())
    }

    async fn call(router: &mut Router, path: &str) -> (StatusCode, String) {
        let response = router
            .call(Request::builder().uri(path).body(Body::empty()).unwrap())
            .await
            .expect("infallible");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .expect("a body");
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    /// The signed fixture: a throwaway `OpenPGP` key's cleartext signature over
    /// a file that expires on 2027-06-30 and names `https://receipts.example.org`.
    #[cfg(feature = "serde")]
    const SIGNED: &[u8] = include_bytes!("../tests/fixtures/security.txt.asc");

    #[cfg(feature = "serde")]
    fn on(day: &str) -> crate::Clock {
        let at = time::OffsetDateTime::parse(day, &time::format_description::well_known::Rfc3339)
            .unwrap();
        std::sync::Arc::new(move || at)
    }

    #[cfg(feature = "serde")]
    fn serving(fixture: &[u8], own: &str, day: &str) -> Server {
        server(Readiness::new().expecting("up"))
            .security(
                Some(crate::security_txt::SecurityTxt::read(fixture.to_vec())),
                Some(own.into()),
            )
            .judged_by(on(day))
    }

    // all-platforms requirement 61.
    #[cfg(feature = "serde")]
    #[tokio::test]
    async fn the_operators_signed_security_txt_is_served_as_written_and_kept_past_its_expiry() {
        let own = "https://receipts.example.org";
        let mut silent = server(Readiness::new()).router();
        assert_eq!(
            call(&mut silent, crate::security_txt::PATH).await.0,
            StatusCode::NOT_FOUND,
            "no file, no contact guessed"
        );

        // Byte for byte, and the short path redirects to it.
        let fine = serving(SIGNED, own, "2027-01-01T00:00:00Z");
        let response = fine
            .router()
            .call(
                Request::builder()
                    .uri(crate::security_txt::PATH)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[axum::http::header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        assert_eq!(&bytes[..], SIGNED);
        let short = fine
            .router()
            .call(
                Request::builder()
                    .uri("/security.txt")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(short.status(), StatusCode::PERMANENT_REDIRECT);
        assert_eq!(
            short.headers()[axum::http::header::LOCATION],
            crate::security_txt::PATH
        );
        fine.readiness.up("up");
        assert_eq!(
            call(&mut fine.ops_router(), "/readyz").await,
            (StatusCode::OK, String::new())
        );

        // Thirty days ahead the health check says so; the file is still served.
        let soon = serving(SIGNED, own, "2027-06-10T00:00:00Z");
        soon.readiness.up("up");
        let (status, body) = call(&mut soon.ops_router(), "/readyz").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            body.contains("security.txt expires on 2027-06-30"),
            "{body}"
        );
        assert_eq!(
            call(&mut soon.router(), crate::security_txt::PATH).await.0,
            StatusCode::OK
        );

        // Past its Expires it is still served, since a stale contact beats
        // none, and the health check says so while the daemon stays ready.
        let stale = serving(SIGNED, own, "2027-07-01T00:00:00Z");
        stale.readiness.up("up");
        let (status, body) = call(&mut stale.router(), crate::security_txt::PATH).await;
        assert_eq!((status, body.as_bytes()), (StatusCode::OK, SIGNED));
        let (status, body) = call(&mut stale.ops_router(), "/readyz").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(
            body.contains("expired on 2027-06-30 and is still served"),
            "{body}"
        );

        // Not naming this daemon, or naming no one: 404, and why.
        let anonymous = String::from_utf8_lossy(SIGNED)
            .replace("Contact: mailto:security@example.org\n", "")
            .into_bytes();
        for (fixture, own, why) in [
            (SIGNED.to_vec(), "https://desk.example.org", "no Canonical"),
            (anonymous, own, "no Contact"),
        ] {
            let refused = serving(&fixture, own, "2027-01-01T00:00:00Z");
            refused.readiness.up("up");
            assert_eq!(
                call(&mut refused.router(), crate::security_txt::PATH).await,
                (StatusCode::NOT_FOUND, String::new()),
                "{why}"
            );
            let (status, body) = call(&mut refused.ops_router(), "/readyz").await;
            assert_eq!(
                status,
                StatusCode::OK,
                "the operator's to fix, not a reason to drain"
            );
            assert!(body.contains(why), "{why}: {body}");
        }
    }

    // A missing file is a 404 the health check names, not a daemon that will
    // not start; the renewed file is served without a restart.
    #[cfg(feature = "serde")]
    #[tokio::test]
    async fn the_operators_file_is_read_as_it_is_now() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("security.txt");
        let mut server = server(Readiness::new().expecting("up"));
        server.security = Some(Disclosure {
            source: Source::File(path.clone()),
            own: Some("https://receipts.example.org".into()),
            clock: on("2027-01-01T00:00:00Z"),
        });
        server.readiness.up("up");
        assert_eq!(
            call(&mut server.router(), crate::security_txt::PATH)
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        let (status, body) = call(&mut server.ops_router(), "/readyz").await;
        assert_eq!(status, StatusCode::OK);
        assert!(body.contains("cannot be read"), "{body}");

        std::fs::write(&path, SIGNED).unwrap();
        let (status, body) = call(&mut server.router(), crate::security_txt::PATH).await;
        assert_eq!((status, body.as_bytes()), (StatusCode::OK, SIGNED));
        assert_eq!(
            call(&mut server.ops_router(), "/readyz").await,
            (StatusCode::OK, String::new())
        );
    }

    /// A daemon at `public` with a page that loads a script, a JSON route, a
    /// write, a busy route and a route that chose its own caching.
    fn hardened(public: &str) -> Router {
        use axum::routing::post;
        let page = || async {
            crate::ui::html(crate::ui::page(
                &crate::ui::Shell {
                    title: "t",
                    place: "p",
                    lang: crate::ui::Lang::En,
                    reading: false,
                    script: Some("/x.js"),
                },
                "<p>page</p>",
            ))
        };
        server(Readiness::new())
            .public(Some(public.to_owned()))
            .with(
                Router::new()
                    .route("/page", get(page))
                    .route(
                        "/json",
                        get(|| async { axum::Json(serde_json::json!({"a": 1})) }),
                    )
                    .route("/write", post(|| async { "written" }))
                    .route("/busy", get(|| async { StatusCode::TOO_MANY_REQUESTS }))
                    .route(
                        "/cached",
                        get(|| async {
                            (
                                [(axum::http::header::CACHE_CONTROL, "max-age=60")],
                                "public",
                            )
                        }),
                    ),
            )
            .router()
    }

    async fn answer(router: &mut Router, request: Request<Body>) -> axum::response::Response {
        router.call(request).await.expect("infallible")
    }

    fn header<'a>(response: &'a axum::response::Response, name: &str) -> &'a str {
        response
            .headers()
            .get(name)
            .map_or("", |value| value.to_str().unwrap())
    }

    // 061-every-answer-hardened/SR-113
    #[tokio::test]
    async fn sr_113_a_page_runs_only_its_own_nonced_scripts() {
        let mut router = hardened("https://desk.example.org");
        let mut nonces = Vec::new();
        for _ in 0..2 {
            let page = answer(
                &mut router,
                Request::get("/page").body(Body::empty()).unwrap(),
            )
            .await;
            let policy = header(&page, "content-security-policy").to_owned();
            for directive in [
                "'strict-dynamic'",
                "object-src 'none'",
                "base-uri 'none'",
                "frame-ancestors 'none'",
                "form-action 'self'",
                "require-trusted-types-for 'script'",
                "trusted-types 'none'",
            ] {
                assert!(policy.contains(directive), "{directive}: {policy}");
            }
            let nonce = policy
                .split("'nonce-")
                .nth(1)
                .and_then(|rest| rest.split('\'').next())
                .expect("a nonce")
                .to_owned();
            assert_eq!(nonce.len(), 24, "128 bits, base64");
            let body = axum::body::to_bytes(page.into_body(), 64 * 1024)
                .await
                .unwrap();
            let html = String::from_utf8_lossy(&body);
            assert!(
                html.contains(&format!(
                    "<script type=\"module\" nonce=\"{nonce}\" src=\"/x.js\">"
                )),
                "{html}"
            );
            nonces.push(nonce);
        }
        assert_ne!(nonces[0], nonces[1], "fresh per answer");
    }

    // 061-every-answer-hardened/SR-114
    #[tokio::test]
    async fn sr_114_a_cross_site_write_is_refused_before_its_handler() {
        let mut router = hardened("https://desk.example.org");
        let write = |headers: &[(&str, &str)]| {
            let mut request = Request::post("/write");
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            request.body(Body::empty()).unwrap()
        };
        for (headers, why) in [
            (
                vec![("sec-fetch-site", "cross-site")],
                "Sec-Fetch-Site: cross-site",
            ),
            (
                vec![("sec-fetch-site", "same-site")],
                "Sec-Fetch-Site: same-site",
            ),
            (
                vec![("origin", "https://evil.example")],
                "Origin: https://evil.example",
            ),
            (vec![("origin", "null")], "Origin: null"),
        ] {
            let refused = answer(&mut router, write(&headers)).await;
            assert_eq!(refused.status(), StatusCode::FORBIDDEN, "{why}");
            assert_eq!(header(&refused, "content-type"), "application/problem+json");
            let body = axum::body::to_bytes(refused.into_body(), 4096)
                .await
                .unwrap();
            let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert!(
                problem["detail"].as_str().unwrap().contains(why),
                "{problem}"
            );
        }
        for (headers, who) in [
            (
                vec![("sec-fetch-site", "same-origin")],
                "a form on this site",
            ),
            (
                vec![("sec-fetch-site", "none")],
                "the person typing the URL",
            ),
            (
                vec![("origin", "https://desk.example.org")],
                "this origin without Fetch Metadata",
            ),
            (vec![], "a station, a partner or a webhook sender"),
        ] {
            let passed = answer(&mut router, write(&headers)).await;
            assert_eq!(passed.status(), StatusCode::OK, "{who}");
        }
        // A read is never refused for where it comes from.
        let read = answer(
            &mut router,
            Request::get("/json")
                .header("sec-fetch-site", "cross-site")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(read.status(), StatusCode::OK);
        // Without a public URL the request's own host is the origin.
        let mut local = server(Readiness::new())
            .with(Router::new().route("/write", axum::routing::post(|| async { "ok" })))
            .router();
        let same = Request::post("/write")
            .header("host", "127.0.0.1:8080")
            .header("origin", "http://127.0.0.1:8080")
            .body(Body::empty())
            .unwrap();
        assert_eq!(answer(&mut local, same).await.status(), StatusCode::OK);
        let other = Request::post("/write")
            .header("host", "127.0.0.1:8080")
            .header("origin", "http://127.0.0.1:9999")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            answer(&mut local, other).await.status(),
            StatusCode::FORBIDDEN
        );
    }

    // 061-every-answer-hardened/SR-115
    /// 062-http-as-the-rfcs-mean-it/SR-118.
    #[tokio::test]
    async fn sr_118_the_api_catalog_names_the_document_of_this_release() {
        let catalog = |name| {
            Server::new(
                Identity::new(name, "0.18.0"),
                Readiness::new(),
                Shutdown::new(),
            )
            .public(Some("https://cp.example/".to_owned()))
            .router()
        };
        let mut csmsd = catalog("csmsd");
        for method in ["GET", "HEAD"] {
            let response = answer(
                &mut csmsd,
                Request::builder()
                    .method(method)
                    .uri(API_CATALOG)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK, "{method}");
            assert_eq!(
                header(&response, "content-type"),
                r#"application/linkset+json; profile="https://www.rfc-editor.org/info/rfc9727""#
            );
            assert_eq!(
                header(&response, "link"),
                r#"</.well-known/api-catalog>; rel="api-catalog""#
            );
        }
        let response = answer(
            &mut csmsd,
            Request::get(API_CATALOG).body(Body::empty()).unwrap(),
        )
        .await;
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let linkset: serde_json::Value = serde_json::from_slice(&body).unwrap();
        let entry = &linkset["linkset"][0];
        assert_eq!(entry["anchor"], "https://cp.example/");
        assert_eq!(
            entry["service-desc"][0]["href"],
            "https://raw.githubusercontent.com/hupe1980/emob/v0.18.0/schemas/openapi.json"
        );
        assert_eq!(
            entry["service-doc"][0]["href"],
            "https://github.com/hupe1980/emob/blob/v0.18.0/services/csmsd/README.md"
        );
        // A daemon with no operation in the document links only its README.
        let response = answer(
            &mut catalog("portald"),
            Request::get(API_CATALOG).body(Body::empty()).unwrap(),
        )
        .await;
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let linkset: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert!(linkset["linkset"][0].get("service-desc").is_none());
        // The list of described daemons is the document's.
        let document: serde_json::Value = serde_json::from_slice(
            &std::fs::read(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../schemas/openapi.json"
            ))
            .unwrap(),
        )
        .unwrap();
        let mut named = std::collections::BTreeSet::new();
        let mut walk = vec![&document];
        while let Some(value) = walk.pop() {
            match value {
                serde_json::Value::Object(map) => {
                    if let Some(serde_json::Value::String(daemon)) = map.get("x-emob-service") {
                        named.insert(daemon.as_str());
                    }
                    walk.extend(map.values());
                }
                serde_json::Value::Array(items) => walk.extend(items),
                _ => {}
            }
        }
        assert_eq!(named, DESCRIBED.into_iter().collect());
    }

    #[tokio::test]
    async fn sr_115_every_answer_carries_the_stacks_headers() {
        let mut router = hardened("https://receipts.example.org/");
        let json = answer(
            &mut router,
            Request::get("/json")
                .header("authorization", "Bearer t")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        for (name, value) in [
            ("x-content-type-options", "nosniff"),
            (
                "content-security-policy",
                "default-src 'none'; frame-ancestors 'none'",
            ),
            ("cache-control", "no-store"),
            ("strict-transport-security", "max-age=31536000"),
            ("referrer-policy", "strict-origin-when-cross-origin"),
            ("cross-origin-opener-policy", "same-origin"),
        ] {
            assert_eq!(header(&json, name), value, "{name}");
        }
        assert!(header(&json, "permissions-policy").contains("camera=()"));
        // Without credentials nothing forbids a cache; a route's own choice stands.
        let open = answer(
            &mut router,
            Request::get("/json").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(header(&open, "cache-control"), "");
        let cached = answer(
            &mut router,
            Request::get("/cached")
                .header("cookie", "a=b")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(header(&cached, "cache-control"), "max-age=60");
        let busy = answer(
            &mut router,
            Request::get("/busy").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(header(&busy, "retry-after"), "60");
        // A page keeps its own policy; a loopback daemon sends no HSTS.
        let page = answer(
            &mut router,
            Request::get("/page").body(Body::empty()).unwrap(),
        )
        .await;
        assert!(header(&page, "content-security-policy").starts_with("default-src 'self'"));
        let mut local = hardened("http://127.0.0.1:8080");
        let plain = answer(
            &mut local,
            Request::get("/json").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(header(&plain, "strict-transport-security"), "");
    }

    #[tokio::test]
    async fn liveness_is_up_while_readiness_waits() {
        // The distinction that stops a restart being the cure for a dependency
        // being down.
        let readiness = Readiness::new().expecting("registry");
        let mut router = server(readiness.clone()).ops_router();

        assert_eq!(call(&mut router, "/livez").await.0, StatusCode::OK);

        let (status, body) = call(&mut router, "/readyz").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(body.contains("registry"), "{body}");

        readiness.up("registry");
        assert_eq!(call(&mut router, "/readyz").await.0, StatusCode::OK);
    }

    // 048-stack-conformance/SR-132
    #[tokio::test]
    async fn sr_132_probes_and_metrics_are_never_on_the_public_port() {
        let readiness = Readiness::new().expecting("x");
        readiness.up("x");
        let server = server(readiness);
        let mut public = server.router();
        for path in ["/livez", "/readyz", "/metrics", "/health/ready"] {
            assert_eq!(
                call(&mut public, path).await.0,
                StatusCode::NOT_FOUND,
                "{path}"
            );
        }
        let mut ops = server.ops_router();
        let (status, text) = call(&mut ops, "/metrics").await;
        assert_eq!(status, StatusCode::OK);
        assert!(text.contains("emob_http_server_requests_total{daemon=\"testd\",method=\"GET\",route=\"unmatched\",status=\"4xx\"}"), "{text}");
    }

    #[test]
    fn the_operations_port_follows_the_public_one() {
        let public: SocketAddr = "127.0.0.1:9584".parse().unwrap();
        assert_eq!(ops_address("nobodyd", public).unwrap().port(), 9684);
        assert_eq!(
            ops_address("nobodyd", "127.0.0.1:0".parse().unwrap())
                .unwrap()
                .port(),
            0
        );
        let refused = ops_address("nobodyd", "127.0.0.1:65500".parse().unwrap())
            .unwrap_err()
            .to_string();
        assert!(refused.contains("NOBODYD_OPS_BIND"), "{refused}");
    }

    #[tokio::test]
    async fn a_daemons_own_routes_mount_beside_the_infrastructure_ones() {
        let readiness = Readiness::new().expecting("x");
        readiness.up("x");
        let mine = Router::new().route("/sessions", get(|| async { "none" }));
        let mut router = server(readiness).with(mine).router();

        assert_eq!(
            call(&mut router, "/sessions").await,
            (StatusCode::OK, "none".to_owned())
        );
        assert_eq!(
            call(&mut router, "/about").await.1,
            "testd 0.1.0",
            "and the daemon says who it is"
        );
    }

    #[tokio::test]
    async fn sr_034_a_read_model_answers_its_operators_and_nobody_else() {
        use crate::authority::{Operators, Token};
        let model = Router::new().route("/v1/testd", get(|| async { "{}" }));
        let mut guarded = operator_only(
            model.clone(),
            Operators::new(vec![(
                crate::Actor::operator("ops").unwrap(),
                Token::new("ops"),
            )]),
        );
        let request = |token: Option<&str>| {
            let mut builder = Request::builder().uri("/v1/testd");
            if let Some(token) = token {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            builder.body(Body::empty()).unwrap()
        };
        let status = |response: axum::response::Response| response.status();
        assert_eq!(
            status(guarded.call(request(Some("ops"))).await.unwrap()),
            StatusCode::OK
        );
        assert_eq!(
            status(guarded.call(request(Some("guess"))).await.unwrap()),
            StatusCode::UNAUTHORIZED
        );
        let challenge = guarded.call(request(None)).await.unwrap();
        assert_eq!(challenge.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            challenge.headers()[axum::http::header::WWW_AUTHENTICATE],
            "Bearer"
        );
        let mut unconfigured = operator_only(model, Operators::default());
        assert_eq!(
            status(unconfigured.call(request(Some(""))).await.unwrap()),
            StatusCode::UNAUTHORIZED
        );
    }

    // 051-ocpi-cpo-side/SR-397
    #[tokio::test]
    async fn sr_397_a_service_route_answers_the_service_token_and_nobody_else() {
        use crate::authority::Token;
        let model = Router::new().route("/v1/testd/authorize", get(|| async { "{}" }));
        let mut guarded = service_only(model, Token::new("service-secret"));
        let request = |token: Option<&str>| {
            let mut builder = Request::builder().uri("/v1/testd/authorize");
            if let Some(token) = token {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            builder.body(Body::empty()).unwrap()
        };
        for (offered, want) in [
            (None, StatusCode::UNAUTHORIZED),
            (Some("ops"), StatusCode::UNAUTHORIZED),
            (Some("service-secre"), StatusCode::UNAUTHORIZED),
            (Some("service-secret"), StatusCode::OK),
        ] {
            let answer = guarded.call(request(offered)).await.unwrap();
            assert_eq!(answer.status(), want, "{offered:?}");
        }
    }

    // 064-the-estate-among-others/SR-457
    #[tokio::test]
    async fn sr_457_the_gate_answers_an_agent_as_itself_and_nobody_else() {
        use crate::authority::Token;
        let gate = || {
            Router::new().route(
                "/v1/testd/agent/calls",
                get(
                    |axum::Extension(actor): axum::Extension<crate::Actor>| async move {
                        actor.to_string()
                    },
                ),
            )
        };
        let request = |token: Option<&str>| {
            let mut builder = Request::builder().uri("/v1/testd/agent/calls");
            if let Some(token) = token {
                builder = builder.header("authorization", format!("Bearer {token}"));
            }
            builder.body(Body::empty()).unwrap()
        };
        let agents = vec![
            (
                crate::Actor::agent("support").unwrap(),
                Token::new("a-token"),
            ),
            (crate::Actor::agent("field").unwrap(), Token::new("b-token")),
        ];
        let mut guarded = agent_only(gate(), agents);
        for (offered, want) in [
            (None, None),
            (Some("ops"), None),
            (Some("a-toke"), None),
            (Some("a-token"), Some("agent:support")),
            (Some("b-token"), Some("agent:field")),
        ] {
            let answer = guarded.call(request(offered)).await.unwrap();
            match want {
                None => assert_eq!(answer.status(), StatusCode::UNAUTHORIZED, "{offered:?}"),
                Some(actor) => {
                    let body = axum::body::to_bytes(answer.into_body(), 64).await.unwrap();
                    assert_eq!(body, actor.as_bytes(), "{offered:?}");
                }
            }
        }
        let mut unconfigured = agent_only(gate(), Vec::new());
        let answer = unconfigured.call(request(Some("a-token"))).await.unwrap();
        assert_eq!(answer.status(), StatusCode::UNAUTHORIZED);
    }
}
