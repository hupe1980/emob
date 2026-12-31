//! The OCPP leg of a site's § 14a limit: `sited` decides what each of its stations may draw,
//! and this module sends it to them.
//!
//! # Two profiles per station
//!
//! | Profile | What it is | Ends |
//! |---|---|---|
//! | standing | what the station may draw when nobody steers it | never |
//! | leased | what it may draw now | with its lease, unless `sited` renews it |
//!
//! When `sited`, this daemon or the link to a station fails, the lease runs out and the station
//! falls to its standing limit by itself. The standing limit is a fact, so this daemon puts it
//! back after every connection and boot, with or without `sited`. A lease is sent only on top
//! of a confirmed standing limit.
//!
//! # Who may set one
//!
//! The site's own token, on the site's own stations. The estate's service token and a person's
//! sign-in are refused, so a token out of a box at one site reaches no other site.
//!
//! | Route | What it answers |
//! |---|---|
//! | `GET /v1/csmsd/sites/{site}` | its stations: connected under which link, charging or not; waits for a change |
//! | `PUT /v1/csmsd/sites/{site}/stations/{identity}/limit` | what the station answered |

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse as _, Response};
use emob_core::EvseId;
use emob_ocpp::StationLimit;
use emob_ocpp::setpoint::{LEASED_ID, STANDING_ID};
use emob_service::estate::{ControlledSite, Env, EstateError, Ocpp, Services};
use emob_service::journal::Journal;
use emob_service::{Actor, Shutdown, Token};
use ocpp_kit::transport::{CsmsHandle, SessionEvent};
use ocpp_kit::types::Identity;
use ocpp_kit::{v1_6, v2_0_1, v2_1};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Csmsd;
use crate::display::{TIMEOUT, failure_name, wire};
use crate::lock;

/// The shortest and the longest lease `sited` may ask for, in seconds: long
/// enough to be renewed in time, short enough that a dead controller does not
/// leave a station at yesterday's power.
pub const LEASE_SECONDS: core::ops::RangeInclusive<u32> = 60..=600;

/// How long a view may be waited for.
const LONGEST_WAIT: Duration = Duration::from_secs(25);

/// How long a connected station may take to boot before it is asked anyway: a
/// station that only reconnects sends no `BootNotification`.
const BOOT_GRACE: Duration = Duration::from_secs(5);

/// How long after a refused or unanswered standing limit it is tried again.
const AGAIN: Duration = Duration::from_secs(60);

/// What a station has confirmed under its present link.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Standing {
    link: String,
    kw: Option<Decimal>,
}

struct SiteOf {
    site: ControlledSite,
    token: Token,
}

/// The sites this CSMS sends limits for, and which link each station is on.
#[derive(Default)]
pub struct Sites {
    sites: Vec<SiteOf>,
    /// The open session of each station that is ready for a request, and its
    /// number here.
    links: Mutex<BTreeMap<String, (ocpp_kit::transport::SessionId, u64)>>,
    /// When this process began to follow them: a link of the process before it
    /// is another link.
    since: std::sync::OnceLock<i128>,
    /// Ends the waiting views, so that a stop does not wait for them.
    shutdown: Shutdown,
    /// One command at a time per station, and what it confirmed last.
    turns: Mutex<BTreeMap<String, Arc<tokio::sync::Mutex<Option<Standing>>>>>,
    /// Counts up whenever something a view shows may have changed.
    changed: tokio::sync::watch::Sender<u64>,
}

impl core::fmt::Debug for Sites {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Sites").finish_non_exhaustive()
    }
}

impl Sites {
    /// The estate's sites, each with its own token.
    ///
    /// # Errors
    ///
    /// [`EstateError`] naming `sites[index].token_env` for a token that is not
    /// set, that another site has, or that is the estate's service token.
    pub fn of(
        sites: Vec<ControlledSite>,
        services: &Services,
        env: &Env,
        shutdown: Shutdown,
    ) -> Result<Self, EstateError> {
        let service = emob_service::estate::service_credential(services, env)?;
        let mut held: Vec<SiteOf> = Vec::new();
        for (index, site) in sites.into_iter().enumerate() {
            let key = format!("sites[{index}].token_env");
            let secret = site.spec.token_env.resolve_in(&key, env)?;
            let token = Token::new(secret.expose());
            if token.verify(service.expose()) || held.iter().any(|other| other.token == token) {
                return Err(EstateError::Invalid {
                    key,
                    reason: format!(
                        "{} holds a token something else in this estate has: a site's token opens its own stations alone",
                        site.spec.token_env.variable()
                    ),
                });
            }
            held.push(SiteOf { site, token });
        }
        Ok(Self {
            sites: held,
            shutdown,
            ..Self::default()
        })
    }

    /// Something a view shows may have changed.
    pub(crate) fn nudge(&self) {
        if !self.sites.is_empty() {
            self.changed
                .send_modify(|count| *count = count.wrapping_add(1));
        }
    }

    fn admitted(&self, id: &str, headers: &HeaderMap) -> Option<&ControlledSite> {
        let offered = emob_service::serve::bearer(headers)?;
        self.sites
            .iter()
            .find(|held| held.site.spec.id == id && held.token.verify(offered))
            .map(|held| &held.site)
    }

    fn turn(&self, identity: &str) -> Arc<tokio::sync::Mutex<Option<Standing>>> {
        Arc::clone(lock(&self.turns).entry(identity.to_owned()).or_default())
    }

    fn holds(&self, identity: &str) -> bool {
        self.sites
            .iter()
            .any(|held| held.site.point(identity).is_some())
    }
}

/// One station of a site, as its controller sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StationView {
    /// Its OCPP identity.
    pub identity: String,
    /// The point it is.
    pub evse: EvseId,
    /// The connection and boot it is on, or `None` while it is not reachable.
    /// What was confirmed under another link has to be confirmed again.
    pub link: Option<String>,
    /// Whether a transaction is open there.
    pub charging: bool,
}

/// A site's stations at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteView {
    /// What `?after=` takes to wait for the next change.
    pub version: String,
    /// In the site's serving order.
    pub stations: Vec<StationView>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Since {
    after: Option<String>,
    wait: Option<u64>,
}

/// What a station is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    /// What it may draw when nobody steers it, in kW.
    pub standing_kw: Decimal,
    /// What it may draw now, in kW; absent to leave it at the standing limit
    /// once a running lease ends.
    pub now_kw: Option<Decimal>,
    /// How long `now_kw` holds without a renewal.
    pub lease_seconds: u32,
}

/// What a station made of one profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// Whether it holds the limit.
    pub confirmed: bool,
    /// Its own word, or why there is none.
    pub said: String,
}

impl Answer {
    fn not(said: impl Into<String>) -> Self {
        Self {
            confirmed: false,
            said: said.into(),
        }
    }
}

/// What a station made of an [`Order`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Obeyed {
    /// The link it was asked on.
    pub link: Option<String>,
    /// The standing limit.
    pub standing: Answer,
    /// The leased one, when one was asked for.
    pub now: Option<Answer>,
}

/// Ask a station to take `limit`; `Accepted` or its own word for no.
async fn install(
    handle: &CsmsHandle,
    target: &Identity,
    ocpp: Ocpp,
    limit: &StationLimit,
) -> Answer {
    let answer = match ocpp {
        Ocpp::V1_6 => {
            let request = v1_6::SetChargingProfileRequest::new(0, limit.v1_6());
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| answer.map(|answer| (wire(&answer.status), None)))
        }
        Ocpp::V2_0_1 => {
            let request = v2_0_1::SetChargingProfileRequest::new(0, limit.v2_0_1());
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| {
                    answer.map(|answer| {
                        (
                            wire(&answer.status),
                            answer.status_info.map(|info| info.reason_code),
                        )
                    })
                })
        }
        Ocpp::V2_1 => {
            let request = v2_1::SetChargingProfileRequest::new(0, limit.v2_1());
            tokio::time::timeout(TIMEOUT, handle.call(target, request))
                .await
                .map(|answer| {
                    answer.map(|answer| {
                        (
                            wire(&answer.status),
                            answer.status_info.map(|info| info.reason_code),
                        )
                    })
                })
        }
    };
    match answer {
        Ok(Ok((status, reason))) => Answer {
            confirmed: status == "Accepted",
            said: reason.map_or_else(|| status.clone(), |reason| format!("{status} ({reason})")),
        },
        Ok(Err(failure)) => Answer::not(failure_name(&failure)),
        Err(_) => Answer::not("no answer"),
    }
}

/// [`install`] in watts and, for a station that rejects them, in amperes.
async fn install_either(
    handle: &CsmsHandle,
    target: &Identity,
    ocpp: Ocpp,
    limit: &StationLimit,
) -> Answer {
    let first = install(handle, target, ocpp, limit).await;
    if !first.said.starts_with("Rejected") {
        return first;
    }
    match limit.in_amps() {
        Some(amps) => install(handle, target, ocpp, &amps).await,
        None => first,
    }
}

/// Take both of this module's profiles off a station that is at no site any
/// more. `Unknown` is a station that holds none.
async fn clear(handle: &CsmsHandle, target: &Identity, ocpp: Ocpp) -> bool {
    for id in [LEASED_ID, STANDING_ID] {
        let status = match ocpp {
            Ocpp::V1_6 => {
                let request = v1_6::ClearChargingProfileRequest::new().with_id(id);
                tokio::time::timeout(TIMEOUT, handle.call(target, request))
                    .await
                    .map(|answer| answer.map(|answer| wire(&answer.status)))
            }
            Ocpp::V2_0_1 => {
                let request =
                    v2_0_1::ClearChargingProfileRequest::new().with_charging_profile_id(id);
                tokio::time::timeout(TIMEOUT, handle.call(target, request))
                    .await
                    .map(|answer| answer.map(|answer| wire(&answer.status)))
            }
            Ocpp::V2_1 => {
                let request = v2_1::ClearChargingProfileRequest::new().with_charging_profile_id(id);
                tokio::time::timeout(TIMEOUT, handle.call(target, request))
                    .await
                    .map(|answer| answer.map(|answer| wire(&answer.status)))
            }
        };
        if !matches!(status, Ok(Ok(_))) {
            return false;
        }
    }
    true
}

impl<J: Journal> Csmsd<J> {
    /// The sites whose limits this CSMS sends.
    #[must_use]
    pub fn steering(mut self, sites: Sites) -> Self {
        self.sites = sites;
        self
    }

    /// The connection and boot a station is on.
    fn link(&self, identity: &str) -> Option<String> {
        let (_, number) = *lock(&self.sites.links).get(identity)?;
        self.registered(identity)?;
        let boots = self.with_state(|state| {
            state
                .stations
                .get(identity)
                .map_or(0, |known| known.boot_generation)
        });
        let since = self.sites.since.get()?;
        Some(format!("{since:x}.{number}.{boots}"))
    }

    fn site_view(&self, site: &ControlledSite) -> SiteView {
        let stations: Vec<StationView> = site
            .points
            .iter()
            .map(|point| StationView {
                identity: point.identity.clone(),
                evse: point.device.evse_id().clone(),
                link: self.link(&point.identity),
                charging: self.with_state(|state| state.charging(&point.identity)),
            })
            .collect();
        SiteView {
            version: version_of(&stations),
            stations,
        }
    }

    /// Follow the stations' connections, and put the recorded standing limit
    /// back on every one that connects or boots.
    pub fn keep_standing(self: Arc<Self>, handle: CsmsHandle) -> impl Future<Output = ()> {
        // From before the first station connects, not from the first poll.
        let events = handle.events();
        let _ = self
            .sites
            .since
            .set(emob_service::system_clock()().unix_timestamp_nanos());
        self.follow(handle, events)
    }

    async fn follow(
        self: Arc<Self>,
        handle: CsmsHandle,
        mut events: ocpp_kit::transport::Events<SessionEvent>,
    ) {
        let mut changed = self.sites.changed.subscribe();
        let mut tried: BTreeMap<String, (String, tokio::time::Instant)> = BTreeMap::new();
        let mut numbered = 0_u64;
        let (ready, mut readied) = tokio::sync::mpsc::unbounded_channel();
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(SessionEvent::Opened { identity, session, .. }) => {
                        let (handle, ready) = (handle.clone(), ready.clone());
                        tokio::spawn(async move {
                            if let Some(open) = handle.session(&identity) {
                                let _ = tokio::time::timeout(BOOT_GRACE, open.wait_ready()).await;
                            }
                            let _ = ready.send((identity.to_string(), session));
                        });
                    }
                    Some(SessionEvent::Closed { identity, session, .. }) => {
                        let mut links = lock(&self.sites.links);
                        let identity = identity.to_string();
                        if links.get(&identity).is_some_and(|(open, _)| *open == session) {
                            links.remove(&identity);
                        }
                        drop(links);
                        self.sites.nudge();
                    }
                    Some(_) => {}
                    None => return,
                },
                Some((identity, session)) = readied.recv() => {
                    // A session that closed meanwhile is not a link.
                    let open = Identity::new(&identity)
                        .is_ok_and(|target| handle.session(&target).is_some());
                    if open {
                        numbered += 1;
                        lock(&self.sites.links).insert(identity, (session, numbered));
                        self.sites.nudge();
                    }
                }
                _ = changed.changed() => {}
                () = tokio::time::sleep(AGAIN) => {}
            }
            self.put_back(&mut tried);
        }
    }

    /// Start the work for every linked station whose recorded standing limit is
    /// not confirmed under its present link.
    fn put_back(self: &Arc<Self>, tried: &mut BTreeMap<String, (String, tokio::time::Instant)>) {
        let recorded: Vec<(String, Decimal)> = self.with_state(|state| {
            state
                .standing
                .iter()
                .map(|(station, kw)| (station.clone(), *kw))
                .collect()
        });
        for (identity, kw) in recorded {
            let Some(link) = self.link(&identity) else {
                continue;
            };
            if tried
                .get(&identity)
                .is_some_and(|(last, at)| *last == link && at.elapsed() < AGAIN)
            {
                continue;
            }
            tried.insert(identity.clone(), (link, tokio::time::Instant::now()));
            let csmsd = Arc::clone(self);
            tokio::spawn(async move {
                if csmsd.sites.holds(&identity) {
                    let turn = csmsd.sites.turn(&identity);
                    let mut held = turn.lock().await;
                    let answer = csmsd.stand(&mut held, &identity, kw).await;
                    if !answer.confirmed {
                        tracing::warn!(station = %identity, said = %answer.said, "a standing limit was not put back");
                    }
                } else {
                    csmsd.release(&identity).await;
                }
            });
        }
    }

    /// The standing limit of a station, confirmed under its present link.
    async fn stand(&self, held: &mut Option<Standing>, identity: &str, kw: Decimal) -> Answer {
        let Some(link) = self.link(identity) else {
            return Answer::not("offline");
        };
        if held
            .as_ref()
            .is_some_and(|held| held.link == link && held.kw == Some(kw))
        {
            return Answer {
                confirmed: true,
                said: "Accepted".to_owned(),
            };
        }
        let limit = StationLimit::standing(kw, self.now())
            .and_then(|limit| limit.on_phases(self.phases(identity, kw)));
        let Some(limit) = limit else {
            return Answer::not("not a limit OCPP can carry");
        };
        let answer = self.send(identity, &limit).await;
        *held = Some(Standing {
            link,
            kw: answer.confirmed.then_some(kw),
        });
        if answer.confirmed
            && self.with_state(|state| state.standing.get(identity) != Some(&kw))
            && let Err(error) = self.record(
                &Actor::Timer,
                crate::journal::Event::StandingLimit {
                    station: identity.to_owned(),
                    kw: Some(kw),
                    at: self.now(),
                },
            )
        {
            tracing::error!(station = %identity, ?error, "a standing limit could not be recorded");
        }
        answer
    }

    /// The phases a station charges at `kw` on: one, where it can switch and the
    /// power is less than three phases carry.
    fn phases(&self, identity: &str, kw: Decimal) -> u8 {
        self.sites
            .sites
            .iter()
            .find_map(|held| held.site.point(identity))
            .map_or(3, |point| {
                let floor = emob_smart::feeder::floor_kw(point.phases);
                let switches = point.device.technical_floor_kw() < floor;
                if switches && kw > Decimal::ZERO && kw < floor {
                    1
                } else {
                    point.phases
                }
            })
    }

    async fn send(&self, identity: &str, limit: &StationLimit) -> Answer {
        let (station, target, handle) = match self.connected(identity) {
            Ok(connected) => connected,
            Err(refusal) => return Answer::not(refusal.reason),
        };
        install_either(handle, &target, station.ocpp, limit).await
    }

    /// A station that left its site is released from the site's limit.
    async fn release(&self, identity: &str) {
        let turn = self.sites.turn(identity);
        let _held = turn.lock().await;
        let Ok((station, target, handle)) = self.connected(identity) else {
            return;
        };
        if clear(handle, &target, station.ocpp).await {
            let gone = crate::journal::Event::StandingLimit {
                station: identity.to_owned(),
                kw: None,
                at: self.now(),
            };
            if let Err(error) = self.record(&Actor::Timer, gone) {
                tracing::error!(station = %identity, ?error, "a released limit could not be recorded");
            }
        }
    }

    /// Give a station of a site its limits, and say what it answered.
    pub(crate) async fn limit(&self, identity: &str, order: Order) -> Obeyed {
        let turn = self.sites.turn(identity);
        let mut held = turn.lock().await;
        let link = self.link(identity);
        let standing = self.stand(&mut held, identity, order.standing_kw).await;
        let now = match order.now_kw {
            None => None,
            // Without a standing limit a lease would end in full power.
            Some(_) if !standing.confirmed => Some(Answer::not("no standing limit")),
            Some(kw) => {
                let limit = StationLimit::leased(kw, self.now(), order.lease_seconds)
                    .and_then(|limit| limit.on_phases(self.phases(identity, kw)));
                Some(match limit {
                    Some(limit) => self.send(identity, &limit).await,
                    None => Answer::not("not a limit OCPP can carry"),
                })
            }
        };
        Obeyed {
            link,
            standing,
            now,
        }
    }
}

fn version_of(stations: &[StationView]) -> String {
    use sha2::{Digest as _, Sha256};
    let text = serde_json::to_vec(stations).unwrap_or_default();
    hex::encode(&Sha256::digest(text)[..8])
}

type Shared<J> = Arc<Csmsd<J>>;

async fn view_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path(id): Path<String>,
    Query(since): Query<Since>,
    headers: HeaderMap,
) -> Response {
    let Some(site) = csmsd.sites.admitted(&id, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let mut changed = csmsd.sites.changed.subscribe();
    let until = tokio::time::Instant::now()
        + Duration::from_secs(since.wait.unwrap_or_default()).min(LONGEST_WAIT);
    loop {
        changed.mark_unchanged();
        let view = csmsd.site_view(site);
        if since.after.as_ref() != Some(&view.version) {
            return Json(view).into_response();
        }
        tokio::select! {
            _ = changed.changed() => {}
            () = csmsd.sites.shutdown.wait() => {
                return StatusCode::SERVICE_UNAVAILABLE.into_response();
            }
            () = tokio::time::sleep_until(until) => return Json(view).into_response(),
        }
    }
}

fn unprocessable(field: &str, reason: impl Into<String>) -> Response {
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        Json(json!({ "field": field, "reason": reason.into() })),
    )
        .into_response()
}

async fn limit_route<J: Journal>(
    State(csmsd): State<Shared<J>>,
    Path((id, identity)): Path<(String, String)>,
    headers: HeaderMap,
    Json(order): Json<Order>,
) -> Response {
    let Some(site) = csmsd.sites.admitted(&id, &headers) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let Some(point) = site.point(&identity) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let most = point.device.connection_kw();
    for (field, kw) in [
        ("standing_kw", Some(order.standing_kw)),
        ("now_kw", order.now_kw),
    ] {
        if kw.is_some_and(|kw| kw < Decimal::ZERO || kw > most) {
            return unprocessable(field, format!("{identity} is connected at 0 to {most} kW"));
        }
    }
    if !LEASE_SECONDS.contains(&order.lease_seconds) {
        return unprocessable("lease_seconds", "a lease is 60 to 600 seconds");
    }
    // To its end whatever becomes of the caller: a station that confirmed and
    // is not recorded as such would be asked again.
    match tokio::spawn(async move { csmsd.limit(&identity, order).await }).await {
        Ok(obeyed) => Json(obeyed).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// What a site's `sited` may do, behind the site's own token.
pub fn router<J: Journal>(csmsd: Shared<J>) -> axum::Router {
    axum::Router::new()
        .route(
            "/v1/csmsd/sites/{site}",
            axum::routing::get(view_route::<J>),
        )
        .route(
            "/v1/csmsd/sites/{site}/stations/{identity}/limit",
            axum::routing::put(limit_route::<J>),
        )
        .with_state(csmsd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_508_a_token_two_places_hold_is_refused() {
        let example = include_str!("../../../deploy/estate.example.toml");
        let estate: crate::estate::Estate = emob_service::estate::from_str(example).unwrap();
        let sites = emob_service::estate::sites(&estate.sites, &estate.stations).unwrap();
        let of = |sites: Vec<ControlledSite>, site: &'static str| {
            let env: Env = Arc::new(move |name| {
                Some(match name {
                    "SITED_BETRIEBSHOF_TOKEN" => site.to_owned(),
                    _ => "the-service-token".to_owned(),
                })
            });
            Sites::of(sites, &estate.services, &env, Shutdown::new())
        };
        of(sites.clone(), "a-token-of-its-own").unwrap();
        let twice = [sites.clone(), sites.clone()].concat();
        for (sites, token, key) in [
            (sites, "the-service-token", "sites[0].token_env"),
            (twice, "a-token-of-its-own", "sites[1].token_env"),
        ] {
            let refused = of(sites, token).unwrap_err().to_string();
            assert!(refused.contains(key), "{refused}");
        }
    }
}
