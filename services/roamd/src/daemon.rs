//! `roamd`, started: the node folded, the estate's partners offered their
//! `Token A`, the inbound OCPI router mounted behind the reach-back guard, the
//! receiver of `csmsd`'s deliveries, and the drain loop that pushes.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use emob_poi::site::{Address, ChargingPoint, Connector, Coordinates, Facility, Site};
use emob_roam::{Partner as RoamPartner, PartnerRegistry, Wire};
use emob_service::estate::{
    Env, EstateError, Operator, Parties, Partner, PartnerRole, Roaming, Services, Station,
};
use emob_service::head::{self, SigningKey};
use emob_service::journal::{Journal as _, Store};
use emob_service::vault::DataKey;
use emob_service::{Actor, Identity, Readiness, Server, Shutdown};
use ocpi_kit::client::ClientConfig;
use ocpi_kit::types::{CiString, OcpiString, Url as KitUrl, UrlPolicy};
use ocpi_kit::v2_3_0::credentials::{Credentials, CredentialsRole};
use serde::Deserialize;

use crate::reach::ReachBack;
use crate::{Answer, Dispatcher, Handshake, Node, Roamd};

/// The probe `/readyz` names while it waits.
pub const PARTNERS: &str = "partners";

/// The variable holding the key credentials tokens are digested and sealed
/// under (SR-044): 32 random bytes, base64.
pub const DATA_KEY: &str = "ROAMD_DATA_KEY";

/// The node, folded from its sealed journal under `ROAMD_DATA_KEY`, its head
/// signed under `ROAMD_SIGNING_KEY` — a journal shorter than, diverged from or
/// written past its signed head does not start (SR-096) — and each estate
/// partner offered its `Token A`.
///
/// # Errors
///
/// An unset key or `Token A`, a journal that cannot be read, one that disagrees with its
/// signed head, one that does not fold.
pub async fn open(estate: &Estate, journal: &std::path::Path, env: &Env) -> Result<Node<Journal>> {
    let mut offers = Vec::new();
    for (index, partner) in estate.partners.iter().enumerate() {
        let token = partner
            .token_a_env
            .resolve_in(&format!("partners[{index}].token_a_env"), env)?;
        offers.push((partner.party.to_string(), token));
    }
    let key = Arc::new(DataKey::from_env(DATA_KEY, env)?);
    let signing = SigningKey::for_daemon("roamd", env)?;
    let file = Store::options()
        .named("roamd")
        .signed(signing)
        .sealed(Arc::clone(&key), "roamd/journal")
        .retained(8)
        .file_waiting(journal)
        .await
        .context("checking roamd's journal against its signed head")?;
    let mut node =
        Node::open(Roamd::new(registry(estate)), file, key).context("folding roamd's journal")?;
    // Each estate partner is handed its `Token A` once; a partner that has
    // registered since holds a token of its own.
    for (peer, token) in offers {
        if !node.state().peers().has_offer_for(&peer) {
            node.offer(&Actor::Estate, &peer, token.expose())?;
        }
    }
    Ok(node)
}

/// roamd's journal: every record body sealed under [`DATA_KEY`] — its
/// consignments carry the card's UID a partner's CDR needs (SR-048), and its
/// registrations the partners' tokens (SR-044) — and its head signed beside it.
pub type Journal = Store;

/// What `roamd` reads of the estate.
#[derive(Debug, Clone, Deserialize)]
pub struct Estate {
    /// Where this estate runs: the `source` of every event.
    pub deployment: emob_service::estate::Deployment,
    /// The operator.
    pub parties: Parties,
    /// Where the stations stand, for the CDR's location.
    pub stations: Vec<Station>,
    /// Whom records go to.
    #[serde(default)]
    pub partners: Vec<Partner>,
    /// Who may read the read model.
    #[serde(default)]
    pub operators: Vec<Operator>,
    /// The webhook secret and the retry interval.
    pub services: Services,
    /// This node's face to its partners.
    pub roaming: Roaming,
    /// The tariffs, published to partners as OCPI Tariffs (spec 051).
    #[serde(default)]
    pub tariffs: Vec<emob_service::estate::TariffSpec>,
    /// Partner CPOs' points a provider plan is offered at (spec 043).
    #[serde(default)]
    pub external_points: Vec<emob_service::estate::ExternalPoint>,
    /// The meter keys a partner's signed values are verified against.
    #[serde(default)]
    pub meter_keys: Vec<emob_service::estate::MeterKey>,
}

/// A station's location as a CDR carries it.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `stations[index].location`.
pub fn location(
    index: usize,
    station: &Station,
) -> Result<ocpi_kit::v2_3_0::cdrs::CdrLocation, EstateError> {
    point_location(&format!("stations[{index}]"), &Point::of(station))
}

/// What a CDR's location is built from: the point and its place — what the
/// estate holds for a station, and what `de.emob.cdr.issued` carries (spec 021).
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
pub struct Point {
    /// The EVSE id.
    pub evse: emob_core::EvseId,
    /// The connector.
    pub connector: emob_core::ConnectorType,
    /// Rated power, kW.
    pub rated_power_kw: rust_decimal::Decimal,
    /// The place.
    pub location: emob_service::estate::Location,
}

impl Point {
    /// The point an estate station is.
    #[must_use]
    pub fn of(station: &Station) -> Self {
        Self {
            evse: station.evse.clone(),
            connector: station.connector,
            rated_power_kw: station.rated_power_kw,
            location: station.location.clone(),
        }
    }
}

/// A point's location as a CDR carries it; `key` prefixes the field names a
/// refusal gives.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `<key>.location.<field>`.
pub fn point_location(
    key: &str,
    station: &Point,
) -> Result<ocpi_kit::v2_3_0::cdrs::CdrLocation, EstateError> {
    let at = |field: &str| format!("{key}.location.{field}");
    let place = &station.location;
    let site = Site {
        facility: Facility::new(&place.id),
        name: place.name.clone(),
        coordinates: Coordinates {
            latitude: place.latitude,
            longitude: place.longitude,
        },
        address: Address {
            street: place.street.clone(),
            house_number: place.house_number.clone(),
            postcode: place.postal_code.clone(),
            city: place.city.clone(),
            country_code: place.country.clone(),
        },
        time_zone: emob_core::TimeZone::new(&place.time_zone).map_err(|error| {
            EstateError::Invalid {
                key: at("time_zone"),
                reason: error.to_string(),
            }
        })?,
        stations: Vec::new(),
    };
    let point = ChargingPoint::new(
        Facility::new(station.evse.to_string()),
        station.evse.clone(),
        Connector::new(station.connector, station.rated_power_kw),
    );
    emob_roam::ocpi::location::cdr_location(&site, &point, &point.connectors[0], 0).map_err(
        |error| EstateError::Invalid {
            key: format!("{key}.location"),
            reason: error.to_string(),
        },
    )
}

/// The partner registry the estate describes.
#[must_use]
pub fn registry(estate: &Estate) -> PartnerRegistry {
    estate.partners.iter().fold(
        PartnerRegistry::new(estate.parties.operator.clone()),
        |registry, partner| {
            let mut entry = RoamPartner::emsp(partner.party.clone());
            entry.roles = partner
                .roles
                .iter()
                .map(|role| match role {
                    PartnerRole::Cpo => emob_core::Role::Cpo,
                    PartnerRole::Emsp => emob_core::Role::Emsp,
                })
                .collect();
            entry.cdr_owners.clone_from(&partner.cdr_owners);
            if partner.signed_data {
                entry = entry.on_signed_data();
            }
            if let Some(days) = partner.settles_within_days {
                entry = entry.settling_within(time::Duration::days(days));
            }
            registry.with(entry)
        },
    )
}

/// This node's own credentials, as it hands them to a registrant.
///
/// # Errors
///
/// A party id OCPI cannot carry.
pub fn credentials(parties: &Parties, public_url: &str) -> Result<Credentials> {
    use ocpi_kit::v2_3_0::types::Role;
    let mut roles = Vec::with_capacity(2);
    for (party, role) in [
        (&parties.operator, Role::Cpo),
        (&parties.provider, Role::Emsp),
    ] {
        roles.push(
            CredentialsRole::builder()
                .role(role)
                .business_details(
                    ocpi_kit::v2_3_0::locations::BusinessDetails::builder()
                        .name(party.to_string())
                        .build(),
                )
                .party_id(CiString::new(party.party_id()).map_err(anyhow::Error::msg)?)
                .country_code(CiString::new(party.country_code()).map_err(anyhow::Error::msg)?)
                .build(),
        );
    }
    Ok(Credentials::builder()
        .token(OcpiString::<64>::new("replaced-when-answering").map_err(anyhow::Error::msg)?)
        .url(KitUrl::new_lenient(format!(
            "{}/versions",
            public_url.trim_end_matches('/')
        )))
        .roles(roles)
        .build())
}

/// A credentials token nobody can guess: 32 random bytes, hex.
fn mint() -> crate::inbound::MintToken {
    Arc::new(|_peer: &str| {
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).expect("the operating system has a random source");
        hex::encode(bytes)
    })
}

/// The kit's own URL policy, opened only as far as the estate's allowlist.
fn client_config(roaming: &Roaming) -> ClientConfig {
    if roaming.reach_back_allow.is_empty() {
        return ClientConfig::default();
    }
    ClientConfig::default().with_url_policy(UrlPolicy {
        allowed_schemes: vec!["https".to_owned(), "http".to_owned()],
        allow_private_networks: true,
        ..UrlPolicy::default()
    })
}

/// What a `roamd` is started with.
pub struct Options {
    /// The HTTP address (shell, receiver, read model and `/ocpi`).
    pub http: SocketAddr,
    /// The operations listener: `/livez`, `/readyz`, `/metrics` (port `0` in a test).
    pub ops: SocketAddr,
    /// The journal file.
    pub journal: PathBuf,
    /// The estate.
    pub estate: Estate,
    /// Where secrets are looked up.
    pub env: Env,
    /// The stop signal.
    pub shutdown: Shutdown,
    /// Who this is.
    pub identity: Identity,
}

/// A `roamd` that is running.
pub struct Running {
    /// Where it answers.
    pub http: SocketAddr,
    /// Where the probes and metrics answer.
    pub ops: SocketAddr,
    /// The node.
    pub node: Arc<Mutex<Node<Journal>>>,
    shutdown: Shutdown,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    /// Stop as a crash would.
    pub async fn kill(self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks {
            let _ = task.await;
        }
    }

    /// Wait for the shutdown signal and the drain.
    pub async fn wait(self) {
        self.shutdown.wait().await;
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Start `roamd`.
///
/// # Errors
///
/// An unset secret, a station location the estate cannot describe, a journal
/// that does not fold, an address that cannot be bound.
pub async fn run(options: Options) -> Result<Running> {
    let Options {
        http,
        ops,
        journal,
        estate,
        env,
        shutdown,
        identity,
    } = options;
    let secret = emob_service::estate::webhook_secret(&estate.services, &env)?;
    let operators = emob_service::estate::operator_tokens(&estate.operators, &env)?;
    let mut locations = BTreeMap::new();
    for (index, station) in estate.stations.iter().enumerate() {
        locations.insert(station.identity.clone(), location(index, station)?);
    }

    let readiness = Readiness::new().expecting(PARTNERS);
    let node = open(&estate, &journal, &env).await?;
    let latest = node.journal().latest();
    tracing::info!(
        position = node
            .journal()
            .head()
            .map(|head| head.position)
            .unwrap_or_default(),
        registered = node.state().peers().registered().count(),
        "the consignment ledger is what the journal says it is"
    );
    readiness.up(PARTNERS);
    let node = Arc::new(Mutex::new(node));

    let reach = ReachBack::allowing(estate.roaming.reach_back_allow.clone());
    let config = client_config(&estate.roaming);
    let service = emob_service::estate::service_credential(&estate.services, &env, &operators)?;
    let cpo = crate::cpo::Cpo::new(&node, &estate, &service, &config, &reach)?;
    let ocpi = ocpi_router(&estate, &env, &operators, &node, &config, &reach, &cpo)?;
    let attempts: Attempts = Arc::default();
    let mut tasks =
        registrations_with(&estate, &env, &node, &config, &reach, &attempts, &shutdown)?;
    let routes = crate::receive::router(
        crate::receive::Shared {
            node: Arc::clone(&node),
            secret: secret.clone(),
            locations: Arc::new(locations),
            csmsd: estate.deployment.source("csmsd"),
            refused: Arc::new(AtomicU64::new(0)),
            cpo: cpo.clone(),
        },
        operators.clone(),
    )
    .merge(emob_service::serve::operator_only(
        head::router("roamd", latest)
            .merge(registrations(Arc::clone(&attempts), &node, &cpo))
            .merge(sessions(Arc::clone(&node)))
            .merge(published(&cpo)),
        operators.clone(),
    ))
    .merge(cpo_routes(&estate, &env, &node, &cpo, &service, operators)?)
    .merge(ocpi);
    tasks.push(cpo_ticks(&estate, &cpo, &shutdown)?);

    let dispatcher =
        Dispatcher::new(&estate.parties.operator, config).context("building the OCPI client")?;
    let queue = Arc::clone(&node);
    let pushing = cpo.clone();
    let billing = Billing::of(&estate, secret)?;
    let stopping = shutdown.clone();
    let every = std::time::Duration::from_secs(estate.services.retry_secs.max(1));
    tasks.push(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    drain(&queue, &dispatcher, &reach, |id| pushing.place(id)).await;
                    hand_over(&queue, &billing).await;
                    pushing.drain().await;
                }
                () = stopping.wait() => return,
            }
        }
    }));

    let bound = emob_service::serve::Listeners::bind(http, ops).await?;
    let (addr, ops) = (bound.public_addr, bound.ops_addr);
    let server = Server::new(identity, readiness, shutdown.clone())
        .public(Some(estate.roaming.public_url.clone()))
        .with(routes)
        .draining_for(std::time::Duration::from_secs(3));
    tasks.push(tokio::spawn(async move {
        if let Err(error) = server.serve_with_ops(bound.public, bound.ops).await {
            tracing::error!(%error, "roamd stopped");
        }
    }));
    Ok(Running {
        http: addr,
        ops,
        node,
        shutdown,
        tasks,
    })
}

/// The CPO side's operator and service routes (spec 051): re-open a
/// registration, and answer `csmsd` about a partner's card.
fn cpo_routes(
    estate: &Estate,
    env: &Env,
    node: &Arc<Mutex<Node<Journal>>>,
    cpo: &crate::cpo::Cpo<Journal>,
    service: &emob_service::Secret,
    operators: emob_service::Operators,
) -> Result<axum::Router> {
    Ok(
        emob_service::serve::operator_write(reopen(estate, env, node)?, operators).merge(
            emob_service::serve::service_only(
                authorize(cpo),
                emob_service::Token::new(service.expose()),
            ),
        ),
    )
}

/// The CPO side's minute: `csmsd`'s points read again, a new partner
/// welcomed, cards read where due.
fn cpo_ticks(
    estate: &Estate,
    cpo: &crate::cpo::Cpo<Journal>,
    shutdown: &Shutdown,
) -> Result<tokio::task::JoinHandle<()>> {
    let tariffs = emob_service::estate::histories(&estate.tariffs)?;
    let parties = estate.parties.clone();
    let cpo = cpo.clone();
    let stopping = shutdown.clone();
    Ok(tokio::spawn(async move {
        loop {
            cpo.tick(&parties, &tariffs).await;
            // Every five seconds until `csmsd`'s points were read once — it
            // may start after this daemon — and every minute after that.
            let wait = if cpo.published().fetched.is_some() {
                std::time::Duration::from_mins(1)
            } else {
                std::time::Duration::from_secs(5)
            };
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = stopping.wait() => return,
            }
        }
    }))
}

/// The last registration attempt with each partner emob registers with.
type Attempts = Arc<Mutex<BTreeMap<String, Attempt>>>;

/// One registration attempt, as the desk shows it: never a token (SR-151).
#[derive(Debug, Clone, serde::Serialize)]
struct Attempt {
    #[serde(with = "time::serde::rfc3339")]
    at: time::OffsetDateTime,
    registered: bool,
    /// The clause that failed.
    #[serde(skip_serializing_if = "Option::is_none")]
    failed: Option<String>,
}

/// One estate partner as the desk shows it (spec 051): whether it is
/// registered and in which roles, the last attempt to register with it, how
/// many of its cards are held and when they were read, and the last push to
/// it. Never a token, never a card (SR-151, SR-396).
#[derive(Debug, serde::Serialize)]
struct PartnerState {
    registered: bool,
    /// `CPO NL*TNM`, `EMSP NL*TNM`, …
    roles: Vec<String>,
    /// Whether its Token A is waiting to be used.
    open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    attempt: Option<Attempt>,
    cards: usize,
    #[serde(with = "time::serde::rfc3339::option")]
    cards_read_at: Option<time::OffsetDateTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pushed: Option<crate::cpo::Pushed>,
}

/// `GET /v1/roamd/registrations` (operators): every estate partner's state.
fn registrations(
    attempts: Attempts,
    node: &Arc<Mutex<Node<Journal>>>,
    cpo: &crate::cpo::Cpo<Journal>,
) -> axum::Router {
    let node = Arc::clone(node);
    let cpo = cpo.clone();
    axum::Router::new().route(
        "/v1/roamd/registrations",
        axum::routing::get(move || {
            let attempts = Arc::clone(&attempts);
            let node = Arc::clone(&node);
            let cpo = cpo.clone();
            async move {
                let pushes = cpo.pushes();
                let attempts = lock(&attempts).clone();
                let node = lock(&node);
                let state = node.state();
                let rows: BTreeMap<String, PartnerState> = state
                    .registry()
                    .partners()
                    .iter()
                    .map(|partner| {
                        let party = partner.party.to_string();
                        let registration = state.peers().for_party(&partner.party);
                        let peer =
                            registration.map_or_else(|| party.clone(), |r| r.peer_id.clone());
                        (
                            party.clone(),
                            PartnerState {
                                registered: registration.is_some(),
                                roles: registration
                                    .map(|r| {
                                        r.roles
                                            .iter()
                                            .map(|(party, role)| {
                                                let role = match role {
                                                    emob_core::Role::Cpo => "CPO",
                                                    emob_core::Role::Emsp => "EMSP",
                                                    _ => "OTHER",
                                                };
                                                format!("{role} {party}")
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default(),
                                open: registration.is_none() && state.peers().has_offer_for(&party),
                                attempt: attempts.get(&party).cloned(),
                                cards: state.cpo.cards_of(&peer),
                                cards_read_at: state.cpo.pulled.get(&peer).copied(),
                                pushed: pushes.get(&peer).cloned(),
                            },
                        )
                    })
                    .collect();
                axum::Json(rows)
            }
        }),
    )
}

/// `GET /v1/roamd/published` (operators): what partners read, counted, and
/// what was left out with the reason (spec 051).
fn published(cpo: &crate::cpo::Cpo<Journal>) -> axum::Router {
    let cpo = cpo.clone();
    axum::Router::new().route(
        "/v1/roamd/published",
        axum::routing::get(move || {
            let cpo = cpo.clone();
            async move {
                let published = cpo.published();
                axum::Json(serde_json::json!({
                    "fetched_at": published.fetched.map(|at| at
                        .format(&time::format_description::well_known::Rfc3339)
                        .unwrap_or_default()),
                    "locations": published.locations.len(),
                    "evses": published.evses.len(),
                    "tariffs": published.tariffs.len(),
                    "excluded": published.excluded,
                }))
            }
        }),
    )
}

/// `POST /v1/roamd/partners/{party}/reopen` (writing operators): hand an
/// estate partner its Token A again, without a restart, once it is no longer
/// registered and its last one was spent (FR-009, SR-398).
fn reopen(estate: &Estate, env: &Env, node: &Arc<Mutex<Node<Journal>>>) -> Result<axum::Router> {
    let mut tokens = BTreeMap::new();
    for (index, partner) in estate.partners.iter().enumerate() {
        let token = partner
            .token_a_env
            .resolve_in(&format!("partners[{index}].token_a_env"), env)?;
        tokens.insert(partner.party.to_string(), token);
    }
    let tokens = Arc::new(tokens);
    let node = Arc::clone(node);
    Ok(axum::Router::new().route(
        "/v1/roamd/partners/{party}/reopen",
        axum::routing::post(
            move |axum::Extension(by): axum::Extension<Actor>,
                  axum::extract::Path(party): axum::extract::Path<String>| {
                let tokens = Arc::clone(&tokens);
                let node = Arc::clone(&node);
                async move {
                    use axum::response::IntoResponse as _;
                    let answer = |status: axum::http::StatusCode, reason: &str| {
                        (status, axum::Json(serde_json::json!({ "reason": reason })))
                            .into_response()
                    };
                    let Some(token) = tokens.get(&party) else {
                        return answer(
                            axum::http::StatusCode::NOT_FOUND,
                            "no such partner in the estate",
                        );
                    };
                    let mut node = lock(&node);
                    let registered = party
                        .parse::<emob_core::PartyId>()
                        .ok()
                        .is_some_and(|p| node.state().peers().for_party(&p).is_some());
                    if registered {
                        return answer(
                            axum::http::StatusCode::CONFLICT,
                            "the partner is registered: it unregisters first",
                        );
                    }
                    if node.state().peers().has_offer_for(&party) {
                        return answer(
                            axum::http::StatusCode::CONFLICT,
                            "its Token A is already open",
                        );
                    }
                    match node.offer(&by, &party, token.expose()) {
                        Ok(()) => {
                            tracing::info!(%party, %by, "a partner's registration was re-opened");
                            answer(axum::http::StatusCode::OK, "its Token A works again, once")
                        }
                        Err(error) => answer(
                            axum::http::StatusCode::SERVICE_UNAVAILABLE,
                            &error.to_string(),
                        ),
                    }
                }
            },
        ),
    ))
}

/// `POST /v1/roamd/authorize` (the service token): `csmsd` asks about a card
/// `empd` never issued (FR-005).
fn authorize(cpo: &crate::cpo::Cpo<Journal>) -> axum::Router {
    let cpo = cpo.clone();
    axum::Router::new().route(
        "/v1/roamd/authorize",
        axum::routing::post(move |axum::Json(ask): axum::Json<crate::cpo::Ask>| {
            let cpo = cpo.clone();
            async move { axum::Json(crate::cpo::authorize(&cpo, &ask).await) }
        }),
    )
}

/// `GET /v1/roamd/sessions` (operators): every partner session, its card's
/// UID masked to the last four characters (SR-155).
fn sessions(node: Arc<Mutex<Node<Journal>>>) -> axum::Router {
    axum::Router::new().route(
        "/v1/roamd/sessions",
        axum::routing::get(move || {
            let node = Arc::clone(&node);
            async move {
                let node = lock(&node);
                let rows: Vec<serde_json::Value> = node
                    .state()
                    .sessions()
                    .map(|(owner, session)| {
                        let mut row = serde_json::to_value(session).unwrap_or_default();
                        let uid = row["cdr_token"]["uid"]
                            .as_str()
                            .unwrap_or_default()
                            .to_owned();
                        let tail: String = uid
                            .chars()
                            .rev()
                            .take(4)
                            .collect::<Vec<_>>()
                            .into_iter()
                            .rev()
                            .collect();
                        row["cdr_token"]["uid"] = serde_json::json!(format!("…{tail}"));
                        serde_json::json!({ "owner": owner.to_string(), "session": row })
                    })
                    .collect();
                axum::Json(rows)
            }
        }),
    )
}

/// The `/ocpi` router: versions, credentials, the CDR and session receivers,
/// and the token sender over `empd`.
fn ocpi_router(
    estate: &Estate,
    env: &Env,
    operators: &emob_service::Operators,
    node: &Arc<Mutex<Node<Journal>>>,
    config: &ClientConfig,
    reach: &ReachBack,
    cpo: &crate::cpo::Cpo<Journal>,
) -> Result<axum::Router> {
    let base = KitUrl::new_lenient(estate.roaming.public_url.trim_end_matches('/').to_owned());
    let handshake = Handshake::new(
        credentials(&estate.parties, &estate.roaming.public_url)?,
        Arc::clone(node),
        mint(),
        config.clone(),
        reach.clone(),
    )
    .map_err(anyhow::Error::msg)?;
    Ok(crate::inbound::router(
        base,
        "/ocpi",
        Arc::clone(node),
        handshake,
        crate::emsp::Tokens::new(
            Arc::clone(node),
            &estate.services.empd,
            emob_service::estate::service_credential(&estate.services, env, operators)?
                .expose()
                .to_owned(),
            estate.parties.provider.clone(),
        )
        .at_points(&estate.external_points),
        cpo.clone(),
        crate::inbound::Handoff {
            emitter: emob_service::cloudevent::Emitter::new(&estate.deployment, "roamd"),
            provider: estate.parties.provider.clone(),
            keys: Arc::new(emob_service::estate::key_registry(&estate.meter_keys)?),
        },
    ))
}

/// One task per partner emob registers with from its side.
fn registrations_with(
    estate: &Estate,
    env: &Env,
    node: &Arc<Mutex<Node<Journal>>>,
    config: &ClientConfig,
    reach: &ReachBack,
    attempts: &Attempts,
    shutdown: &Shutdown,
) -> Result<Vec<tokio::task::JoinHandle<()>>> {
    let mut tasks = Vec::new();
    for (index, partner) in estate.partners.iter().enumerate() {
        let Some(register) = &partner.register else {
            continue;
        };
        let token = register
            .token_env
            .resolve_in(&format!("partners[{index}].register.token_env"), env)?;
        let initiator = Handshake::new(
            credentials(&estate.parties, &estate.roaming.public_url)?,
            Arc::clone(node),
            mint(),
            config.clone(),
            reach.clone(),
        )
        .map_err(anyhow::Error::msg)?;
        tasks.push(tokio::spawn(register_with(
            initiator,
            Arc::clone(node),
            partner.party.to_string(),
            register.versions.clone(),
            token.expose().to_owned(),
            Arc::clone(attempts),
            shutdown.clone(),
        )));
    }
    Ok(tasks)
}

/// Register with `peer` until it holds, backing off from 30 s to an hour.
async fn register_with(
    initiator: Handshake<Journal>,
    node: Arc<Mutex<Node<Journal>>>,
    peer: String,
    versions: String,
    token_a: String,
    attempts: Attempts,
    stopping: Shutdown,
) {
    let mut wait = std::time::Duration::from_secs(30);
    loop {
        if lock(&node)
            .state()
            .peers()
            .registered()
            .any(|r| r.peer_id == peer)
        {
            return;
        }
        let outcome = initiator.initiate(&peer, &versions, &token_a).await;
        let failed = outcome.as_ref().err().cloned();
        lock(&attempts).insert(
            peer.clone(),
            Attempt {
                at: time::OffsetDateTime::now_utc(),
                registered: failed.is_none(),
                failed: failed.clone(),
            },
        );
        let Some(why) = failed else {
            tracing::info!(%peer, "registered with the partner");
            return;
        };
        tracing::warn!(%peer, %why, "the registration did not complete; trying again");
        tokio::select! {
            () = tokio::time::sleep(wait) => {}
            () = stopping.wait() => return,
        }
        wait = (wait * 2).min(std::time::Duration::from_hours(1));
    }
}

/// Where partner records for this provider's drivers go: `billd`, signed with
/// the estate's secret (spec 043).
struct Billing {
    client: emob_service::webhook::transport::Client,
    url: String,
    secret: emob_service::webhook::Secret,
}

impl Billing {
    fn of(estate: &Estate, secret: emob_service::webhook::Secret) -> Result<Self> {
        Ok(Self {
            client: emob_service::webhook::transport::Client::new(std::time::Duration::from_secs(
                10,
            ))?,
            url: format!(
                "{}/v1/deliveries",
                estate.services.billd.trim_end_matches('/')
            ),
            secret,
        })
    }
}

/// Hand each owed record to billing once; only an acknowledgement is
/// recorded, so a record billing never took is sent again.
async fn hand_over(service: &Mutex<Node<Journal>>, billing: &Billing) {
    let owed: Vec<(emob_cdr::CdrKey, String)> = lock(service)
        .state()
        .owed()
        .map(|(key, body)| (key.clone(), body.clone()))
        .collect();
    for (key, body) in owed {
        let at = time::OffsetDateTime::now_utc();
        let reply = billing
            .client
            .post(&billing.url, &billing.secret, &key.to_string(), body, at)
            .await;
        match reply.map(|reply| (reply.disposition(), reply)) {
            Ok((emob_service::webhook::transport::Disposition::Accepted, _)) => {
                if let Err(error) =
                    lock(service).note(&Actor::Timer, crate::Event::HandedOver { key })
                {
                    tracing::error!(%error, "a handoff to billing could not be journalled");
                }
            }
            Ok((emob_service::webhook::transport::Disposition::Refused, reply)) => {
                tracing::warn!(%key, status = %reply.status, "billing refused a partner record; it stays owed for a person to read");
            }
            Ok((_, reply)) => {
                tracing::info!(%key, status = %reply.status, "billing did not take a partner record yet");
            }
            Err(error) => tracing::info!(%key, %error, "billing was not reached"),
        }
    }
}

/// Send each pending consignment once, recording what came back.
///
/// Only an answer is recorded: a push nobody answered leaves the record owed,
/// and [`Roamd::unsettled`] reports it against that partner's window.
///
/// A registration can change while a name resolves or a partner answers. The
/// record is then left for the next drain: an answer to a withdrawn token is no
/// verdict on the record.
///
/// `place` answers with the published Location of an id, which an older version
/// embeds.
pub async fn drain<J: emob_service::journal::Journal>(
    service: &Mutex<Node<J>>,
    dispatcher: &Dispatcher,
    reach: &ReachBack,
    place: impl Fn(&str) -> Option<ocpi_kit::v2_3_0::locations::Location>,
) {
    let now = time::OffsetDateTime::now_utc();
    let pending: Vec<_> = lock(service).state().pending().cloned().collect();
    emob_service::metrics::owed("roamd", pending.len());

    for consignment in pending {
        if consignment.wire != Wire::Ocpi {
            tracing::warn!(key = %consignment.key, wire = %consignment.wire, "no client for this wire yet, so the record stays queued");
            continue;
        }
        let Some(document) = lock(service).state().document(&consignment.key).cloned() else {
            tracing::warn!(key = %consignment.key, "this record was routed without a document, so there is nothing to send");
            continue;
        };
        let registered = || {
            lock(service)
                .state()
                .peers()
                .registered()
                .find(|peer| {
                    peer.roles
                        .contains(&(consignment.recipient().clone(), emob_core::Role::Emsp))
                })
                .cloned()
        };
        let Some(to) = registered() else {
            tracing::debug!(key = %consignment.key, recipient = %consignment.recipient(), "no platform has registered for this party yet, so the record stays owed");
            continue;
        };
        let changed = || registered().is_none_or(|held| held.incoming != to.incoming);
        let key = lock(service).key();
        let route = match dispatcher.route(&to, &key) {
            Ok(route) => route,
            Err(why) => {
                tracing::warn!(key = %consignment.key, %why, "this record cannot be sent, so it stays owed");
                continue;
            }
        };
        // The endpoint is one the peer advertised, so it passes the same guard
        // its versions URL did.
        if let Err(why) = reach.admit(route.endpoint()).await {
            tracing::error!(key = %consignment.key, %why, "the partner's endpoint is refused");
            continue;
        }
        let place = place(document.value.cdr_location.id.as_str());
        let record = match dispatcher.render(&document, &to, place.as_ref()) {
            Ok(record) => record,
            Err(why) => {
                tracing::error!(key = %consignment.key, recipient = %consignment.recipient(), %why, "the record stays queued");
                continue;
            }
        };
        if changed() {
            tracing::info!(key = %consignment.key, "the partner registered anew, so the record goes with the next drain");
            continue;
        }
        // Before the bytes leave: a body the journal did not take is not sent.
        if let Err(error) =
            lock(service).sending(&Actor::Timer, &consignment.key, record.sent.clone())
        {
            tracing::error!(key = %consignment.key, %error, "the body could not be recorded, so it is not sent");
            continue;
        }
        let mut answer = dispatcher.deliver(&route, &record).await;
        if let Answer::Refused { reason } = &answer
            && changed()
        {
            answer = Answer::Unreached {
                why: format!("the partner registered anew while this was sent: {reason}"),
            };
        }
        match &answer {
            Answer::Accepted { .. } => {
                tracing::info!(key = %consignment.key, recipient = %consignment.recipient(), "the partner took it");
            }
            Answer::Refused { reason } => {
                tracing::error!(key = %consignment.key, reason = reason.as_str(), "the partner refused it — a person has to read this, not a retry");
            }
            Answer::Unreached { why } => {
                tracing::warn!(key = %consignment.key, why = why.as_str(), "nobody answered, so the record stays owed");
            }
        }
        if let Err(error) = lock(service).answered(
            &Actor::Timer,
            &consignment.key,
            &answer,
            now,
            &record.sent.digest,
        ) {
            tracing::error!(key = %consignment.key, %error, "the answer could not be recorded");
        }
    }

    for late in lock(service).state().unsettled(now) {
        tracing::error!(unsettled = %late, "a record is past its partner's own window");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_service::journal::Memory;

    fn estate() -> Estate {
        serde_json::from_value(serde_json::json!({
            "deployment": { "origin": "http://127.0.0.1", "tenant": "t" },
            "parties": { "operator": "DE*EMB", "provider": "DE*EMP" },
            "stations": [],
            "partners": [{
                "party": "DE*EMT", "token_a_env": "TOKEN_A",
                "billing": { "name": "EMT", "street": "Ring 2", "post_code": "80331",
                             "city": "München", "country": "DE", "vat_id": "DE123456789" },
            }],
            "operators": [
                { "name": "writer", "token_env": "WRITER", "write": true },
                { "name": "reader", "token_env": "READER" },
            ],
            "services": {
                "billd": "http://billd", "roamd": "http://roamd", "empd": "http://empd",
                "csmsd": "http://csmsd", "webhook_secret_env": "WEBHOOK",
                "service_token_env": "SERVICE",
            },
            "roaming": { "public_url": "http://127.0.0.1/ocpi" },
        }))
        .unwrap()
    }

    fn env() -> Env {
        Arc::new(|name: &str| {
            Some(match name {
                "TOKEN_A" => "token-a-handed-over".to_owned(),
                "WRITER" => "writer-token".to_owned(),
                "READER" => "reader-token".to_owned(),
                _ => return None,
            })
        })
    }

    // 051-ocpi-cpo-side/SR-398
    #[tokio::test]
    async fn sr_398_a_registration_is_re_opened_by_a_writer_only_once_and_never_while_registered() {
        let estate = estate();
        let key = Arc::new(emob_service::vault::DataKey::from_bytes(&[9; 32]));
        let node = Node::open(Roamd::new(registry(&estate)), Memory::new(), key).unwrap();
        let node = Arc::new(Mutex::new(node));
        let operators = emob_service::estate::operator_tokens(&estate.operators, &env()).unwrap();
        let app =
            emob_service::serve::operator_write(reopen(&estate, &env(), &node).unwrap(), operators);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        let ask = |party: &str, token: &str| {
            let url = format!("http://{addr}/v1/roamd/partners/{party}/reopen");
            let token = token.to_owned();
            async move {
                reqwest::Client::new()
                    .post(url)
                    .bearer_auth(token)
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .as_u16()
            }
        };
        assert_eq!(
            ask("DE*EMT", "reader-token").await,
            403,
            "a reader re-opens nothing"
        );
        assert!(!lock(&node).state().peers().has_offer_for("DE*EMT"));
        assert_eq!(
            ask("NL*XYZ", "writer-token").await,
            404,
            "not an estate partner"
        );
        assert_eq!(ask("DE*EMT", "writer-token").await, 200);
        assert!(lock(&node).state().peers().has_offer_for("DE*EMT"));
        assert_eq!(
            ask("DE*EMT", "writer-token").await,
            409,
            "its Token A is already open"
        );
        // One lock per statement: a guard in a temporary lives to the `;`.
        let key = lock(&node).key();
        let registration = crate::peering::Registration {
            peer_id: "DE*EMT".to_owned(),
            incoming: key.digest(crate::peering::INCOMING, b"token-c"),
            outgoing: key.seal_str(crate::peering::OUTGOING, "token-b"),
            raw_token: false,
            versions_url: "https://emt.example/versions".to_owned(),
            version: ocpi_kit::VersionNumber::V2_3_0,
            endpoints: Vec::new(),
            roles: vec![("DE*EMT".parse().unwrap(), emob_core::Role::Emsp)],
        };
        lock(&node).register(&Actor::Estate, registration).unwrap();
        assert_eq!(
            ask("DE*EMT", "writer-token").await,
            409,
            "never while registered"
        );
        // The re-opening is a journalled fact, naming the operator who did it.
        let offers: Vec<_> = lock(&node)
            .journal()
            .records()
            .unwrap()
            .into_iter()
            .filter(|record| record.kind == "offered")
            .map(|record| record.actor.to_string())
            .collect();
        assert_eq!(offers, ["operator:writer"]);
    }
}
