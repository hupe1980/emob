//! emob as a roaming partner's CPO: what a partner eMSP's app reads of emob's stations
//! and prices, how its cards charge here, how it sees the session, and how it starts one.
//!
//! | Module | Interface | What it is built from |
//! |---|---|---|
//! | Locations | Sender, and PUT/PATCH to the partner's Receiver | `csmsd`'s public points, through the site register the national access point feed is built from |
//! | Tariffs | Sender, and PUT to the partner's Receiver | the estate's tariffs, the objects that rate the session |
//! | Tokens | Receiver, and a pull of the partner's Sender | the partner's cards, held in the journal |
//! | Sessions | Sender, and PUT to the issuer's Receiver | `de.emob.session.changed` |
//! | Commands | Receiver | `csmsd`'s remote start, stop and hold |
//!
//! A card a partner holds is answered at the tap by [`authorize`]: `ALWAYS` from the held
//! list, `ALLOWED` and `ALLOWED_OFFLINE` by the issuer in real time with the held list
//! behind it, `NEVER` by the issuer only `[OCPI 2.3.0 §mod_tokens_whitelisttype_enum]`.
//!
//! A uid two partners hold is a collision: every holder is asked at once, and the tap is
//! the card of the one that allowed it. No list is read.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use emob_core::PartyId;
use emob_poi::status::PointStatus;
use emob_service::Actor;
use emob_service::journal::Personal;
use emob_service::publication::PublicPoint;
use ocpi_kit::client::OcpiClient;
use ocpi_kit::server::{
    CdrsSender, CommandsReceiver, Created, Handled, LocationsSender, RequestContext,
    SessionsSender, TariffsSender, TokensReceiver,
};
use ocpi_kit::transport::{OcpiError, Page, PageMeta, PageQuery, Patch, StatusCode, TokenRole};
use ocpi_kit::types::PartyRef;
use ocpi_kit::v2_3_0::commands::{Command, CommandResponse, CommandResult, CommandResultType};
use ocpi_kit::v2_3_0::locations::{Connector, Evse, Location, Status};
use ocpi_kit::v2_3_0::sessions::{ChargingPreferences, ChargingPreferencesResponse, Session};
use ocpi_kit::v2_3_0::tariffs::Tariff;
use ocpi_kit::v2_3_0::tokens::{
    AllowedType, AuthorizationInfo, LocationReferences, Token, WhitelistType,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::dispatch::{Failure, resuming};
use crate::node::{Event, Node, NodeError};
use crate::peering::Registration;
use crate::reach::ReachBack;

/// The most commands one partner may send in a minute.
pub const COMMANDS_PER_MINUTE: u32 = 10;
/// How long a command's pre-authorisation lets its card start at its EVSE.
pub const PRE_AUTHORISED: time::Duration = time::Duration::minutes(5);
/// The longest a real-time authorisation at the issuer may take.
pub const REAL_TIME: Duration = Duration::from_millis(1500);
/// What `csmsd` needs of its own budget to read the answer.
pub const MARGIN: Duration = Duration::from_millis(100);
/// How long a completed session stays listed for the issuer's `GET`.
pub const KEPT: time::Duration = time::Duration::days(31);

fn remote(code: u16, message: impl Into<String>) -> OcpiError {
    OcpiError::Remote {
        status_code: StatusCode::new(code),
        status_message: Some(message.into()),
    }
}

fn party_of(country: &str, party: &str) -> Option<PartyId> {
    PartyId::new(country, party).ok()
}

/// A partner card, as this node holds it.
#[derive(Debug, Clone)]
pub struct HeldCard {
    /// The platform that sent it.
    pub peer_id: String,
    /// The card.
    pub token: Token,
}

impl HeldCard {
    /// Its issuer.
    #[must_use]
    pub fn issuer(&self) -> Option<PartyId> {
        party_of(
            self.token.country_code.as_str(),
            self.token.party_id.as_str(),
        )
    }
}

/// A command that passed the gate: what, for whom, where — and, for a start
/// or a hold, the card it pre-authorises at that EVSE.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Commanded {
    /// The partner it came from.
    pub partner: PartyId,
    /// Its platform.
    pub peer_id: String,
    /// `START_SESSION`, `STOP_SESSION`, `RESERVE_NOW`, `CANCEL_RESERVATION`.
    pub kind: String,
    /// The EVSE, when it names one.
    pub evse: Option<String>,
    /// The card it pre-authorises, when it carries one.
    pub uid: Option<String>,
    /// Its reference: the authorisation reference a start carries, or the
    /// reservation id.
    pub reference: String,
    /// When it arrived.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// What came of it.
    #[serde(default)]
    pub outcome: Option<String>,
    /// For a hold: the station's reservation number.
    #[serde(default)]
    pub held: Option<u64>,
}

/// A session at an emob point, as its issuer was told.
#[derive(Debug, Clone)]
pub struct Sent {
    /// The issuer.
    pub issuer: PartyId,
    /// The station.
    pub station: String,
    /// The transaction.
    pub transaction: String,
    /// The session.
    pub session: Session,
    /// Whether the issuer has yet to answer for this state of it.
    pub owed: bool,
}

/// Why a session's change was not taken.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    /// Nobody to send it to.
    #[error("no registered partner issues {0}'s cards")]
    NoIssuer(PartyId),
    /// Deliveries arrive out of order; a session only moves forward.
    #[error("a newer state of the session is held")]
    Older,
    /// A field OCPI cannot carry.
    #[error("the session cannot be written as OCPI: {0}")]
    Unwritable(serde_json::Error),
    /// Nothing was recorded.
    #[error(transparent)]
    Node(#[from] NodeError),
}

/// The CPO side's folded state: what the journal says.
#[derive(Debug, Default)]
pub struct Held {
    /// Cards by upper-cased uid, then issuer.
    cards: BTreeMap<String, BTreeMap<PartyId, HeldCard>>,
    /// Where each partner's next card pull starts.
    pub(crate) pulled: BTreeMap<String, time::OffsetDateTime>,
    /// Commands by reference.
    commands: BTreeMap<String, Commanded>,
    /// Sessions by station and transaction: two stations may reuse a
    /// transaction id, which is the OCPI session id.
    sent: BTreeMap<(String, String), Sent>,
    /// Uids two partners hold, by the position each was raised at.
    collisions: BTreeMap<u64, Collision>,
    /// Each collision's position, by the card's keyed digest.
    collision_of: BTreeMap<String, u64>,
    /// The next position.
    raised: u64,
}

/// A uid two or more partners hold a valid card of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collision {
    /// The keyed digest of the uid.
    pub card: String,
    /// The uid.
    pub uid: String,
    /// Every partner holding a valid card of it.
    pub holders: Vec<PartyId>,
    /// When the second holder appeared.
    pub since: time::OffsetDateTime,
    /// The last tap.
    pub last: Option<Tap>,
}

/// What came of a tap on a shared uid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tap {
    /// Whether it may charge.
    pub outcome: TapOutcome,
    /// The partner whose card it was, when accepted.
    pub party: Option<PartyId>,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
}

/// Whether a tap on a shared uid may charge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TapOutcome {
    /// Exactly one holder allowed it.
    Accepted,
    /// Nobody did, or more than one.
    Refused,
}

impl Held {
    pub(crate) fn hold(&mut self, peer_id: String, token: Token) {
        let card = HeldCard { peer_id, token };
        if let Some(issuer) = card.issuer() {
            self.cards
                .entry(card.token.uid.as_str().to_uppercase())
                .or_default()
                .insert(issuer, card);
        }
    }

    /// Keep, of the cards `peer_id` handed over, those of the issuers `kept`
    /// names. Its card list is read from the start again: what it registered
    /// for may have changed.
    pub(crate) fn keep_cards(&mut self, peer_id: &str, kept: impl Fn(&PartyId) -> bool) {
        for held in self.cards.values_mut() {
            held.retain(|issuer, card| card.peer_id != peer_id || kept(issuer));
        }
        self.cards.retain(|_, held| !held.is_empty());
        self.pulled.remove(peer_id);
        // A collision the partner was half of ends with it.
        let ended: Vec<String> = self
            .collisions
            .values()
            .filter(|collision| self.valid_holders(&collision.uid).len() < 2)
            .map(|collision| collision.card.clone())
            .collect();
        for card in ended {
            self.collision_ended(&card);
        }
        let holders: Vec<Vec<PartyId>> = self
            .collisions
            .values()
            .map(|collision| self.valid_holders(&collision.uid))
            .collect();
        for (collision, holders) in self.collisions.values_mut().zip(holders) {
            collision.holders = holders;
        }
    }

    pub(crate) fn collision_raised(
        &mut self,
        card: String,
        uid: String,
        holders: Vec<PartyId>,
        at: time::OffsetDateTime,
    ) {
        if let Some(collision) = self
            .collision_of
            .get(&card)
            .and_then(|position| self.collisions.get_mut(position))
        {
            collision.holders = holders;
            return;
        }
        self.collision_of.insert(card.clone(), self.raised);
        self.collisions.insert(
            self.raised,
            Collision {
                card,
                uid,
                holders,
                since: at,
                last: None,
            },
        );
        self.raised += 1;
    }

    pub(crate) fn collision_tapped(&mut self, card: &str, tap: Tap) {
        if let Some(collision) = self
            .collision_of
            .get(card)
            .and_then(|position| self.collisions.get_mut(position))
        {
            collision.last = Some(tap);
        }
    }

    pub(crate) fn collision_ended(&mut self, card: &str) {
        if let Some(position) = self.collision_of.remove(card) {
            self.collisions.remove(&position);
        }
    }

    /// The collisions raised before `position`, oldest first, with their
    /// positions.
    #[must_use]
    pub fn collisions_before(
        &self,
        position: u64,
    ) -> impl DoubleEndedIterator<Item = (u64, &Collision)> {
        self.collisions
            .range(..position)
            .map(|(position, collision)| (*position, collision))
    }

    /// How many uids are shared now.
    #[must_use]
    pub fn collision_count(&self) -> usize {
        self.collisions.len()
    }

    pub(crate) fn command(&mut self, command: Commanded) {
        // A day of commands is what a pre-authorisation or a stop can still
        // need; older ones are the journal's, not the fold's.
        let horizon = command.at - time::Duration::days(1);
        self.commands.retain(|_, held| held.at > horizon);
        self.commands.insert(command.reference.clone(), command);
    }

    pub(crate) fn answered(&mut self, reference: &str, outcome: String) {
        if let Some(command) = self.commands.get_mut(reference) {
            command.outcome = Some(outcome);
        }
    }

    pub(crate) fn sent(
        &mut self,
        issuer: PartyId,
        station: String,
        transaction: String,
        session: Session,
    ) {
        let at = session.last_updated.unix_timestamp();
        let horizon = at - KEPT.whole_seconds();
        self.sent
            .retain(|_, held| held.session.last_updated.unix_timestamp() > horizon);
        self.sent.insert(
            (station.clone(), transaction.clone()),
            Sent {
                issuer,
                station,
                transaction,
                session,
                owed: true,
            },
        );
    }

    pub(crate) fn delivered(&mut self, station: String, transaction: String) {
        if let Some(sent) = self.sent.get_mut(&(station, transaction)) {
            sent.owed = false;
        }
    }

    /// The sessions a platform has yet to answer for, when it takes any.
    fn owed_to<'a>(&'a self, to: &'a Registration) -> impl Iterator<Item = Key> + 'a {
        self.sent
            .iter()
            .filter(|(_, sent)| {
                sent.owed
                    && to
                        .roles
                        .contains(&(sent.issuer.clone(), emob_core::Role::Emsp))
                    && to.endpoint("sessions", "RECEIVER").is_some()
            })
            .map(|((station, transaction), _)| Key::Session {
                station: station.clone(),
                transaction: transaction.clone(),
            })
    }

    /// Every partner's card of a uid.
    #[must_use]
    pub fn holders(&self, uid: &str) -> Vec<&HeldCard> {
        self.cards
            .get(&uid.trim().to_uppercase())
            .map(|held| held.values().collect())
            .unwrap_or_default()
    }

    /// The partners holding a valid card of a uid.
    #[must_use]
    pub fn valid_holders(&self, uid: &str) -> Vec<PartyId> {
        self.holders(uid)
            .into_iter()
            .filter(|card| card.token.valid)
            .filter_map(HeldCard::issuer)
            .collect()
    }

    /// How many cards a platform has handed over.
    #[must_use]
    pub fn cards_of(&self, peer_id: &str) -> usize {
        self.cards
            .values()
            .flat_map(BTreeMap::values)
            .filter(|card| card.peer_id == peer_id)
            .count()
    }

    /// The card `uid` as `issuer` holds it.
    #[must_use]
    pub fn card_of(&self, issuer: &PartyId, uid: &str) -> Option<&HeldCard> {
        self.cards.get(&uid.trim().to_uppercase())?.get(issuer)
    }

    /// The live starts and holds that pre-authorised `uid` at `evse`.
    pub fn pre_authorised<'a>(
        &'a self,
        uid: &'a str,
        evse: Option<&'a str>,
        at: time::OffsetDateTime,
    ) -> impl Iterator<Item = &'a Commanded> {
        self.commands.values().filter(move |command| {
            matches!(command.kind.as_str(), "START_SESSION" | "RESERVE_NOW")
                && command
                    .uid
                    .as_deref()
                    .is_some_and(|held| held.eq_ignore_ascii_case(uid.trim()))
                && evse.is_none_or(|evse| command.evse.as_deref() == Some(evse))
                && at - command.at <= PRE_AUTHORISED
                // Pending, or the station accepted it. A start that failed, timed out,
                // found the EVSE occupied or was rejected pre-authorises nothing.
                && command.outcome.as_deref().is_none_or(|outcome| outcome == "ACCEPTED")
        })
    }

    /// A command by reference.
    #[must_use]
    pub fn command_of(&self, reference: &str) -> Option<&Commanded> {
        self.commands.get(reference)
    }

    /// A session of `issuer`'s card sent under OCPI id `id`.
    #[must_use]
    pub fn session(&self, issuer: &PartyId, id: &str) -> Option<&Sent> {
        self.sent
            .values()
            .find(|sent| &sent.issuer == issuer && sent.session.id.as_str() == id)
    }

    /// The sessions of `issuer`'s cards, oldest change first.
    pub fn sessions_of<'a>(&'a self, issuer: &'a PartyId) -> impl Iterator<Item = &'a Sent> {
        self.sent
            .values()
            .filter(move |sent| &sent.issuer == issuer)
    }
}

/// What a partner reads of emob: Locations and Tariffs, and what could not be published
/// with the reason.
#[derive(Debug, Default, Clone)]
pub struct Published {
    /// Every Location, by id.
    pub locations: BTreeMap<String, Location>,
    /// Every Tariff, by id.
    pub tariffs: BTreeMap<String, Tariff>,
    /// What was left out, and why.
    pub excluded: Vec<Excluded>,
    /// Each EVSE uid's station and Location.
    pub evses: BTreeMap<String, (String, String)>,
    /// When `csmsd`'s points were last asked for.
    pub fetched: Option<time::OffsetDateTime>,
    /// When `csmsd` announced the status of an EVSE, where that was after
    /// `fetched`.
    announced: BTreeMap<String, time::OffsetDateTime>,
}

impl Published {
    fn evse(&self, uid: &str) -> Option<&Evse> {
        let (_, location) = self.evses.get(uid)?;
        let mut evses = self.locations.get(location)?.evses.iter();
        evses.find(|evse| evse.uid.as_str() == uid)
    }

    /// Whether the status held of an EVSE is newer than `at`. A listed status
    /// carries its station's clock, which may run ahead, so it is taken for no
    /// newer than the list itself.
    fn knows_newer(&self, uid: &str, at: time::OffsetDateTime) -> bool {
        let listed = self
            .evse(uid)
            .zip(self.fetched)
            .is_some_and(|(held, asked)| held.last_updated > at.into() && asked > at);
        self.announced.get(uid).map_or(listed, |held| *held > at)
    }

    /// Set an EVSE's status, answering with its Location's id.
    fn announce(&mut self, uid: &str, status: &Status, at: time::OffsetDateTime) -> Option<String> {
        let (_, id) = self.evses.get(uid)?;
        let location = self.locations.get_mut(id)?;
        for evse in &mut location.evses {
            if evse.uid.as_str() == uid {
                evse.status = status.clone();
                evse.last_updated = at.into();
            }
        }
        location.last_updated = at.into();
        Some(id.clone())
    }
}

/// One thing left out of what partners read.
#[derive(Debug, Clone, Serialize)]
pub struct Excluded {
    /// A Location or a Tariff, by id.
    pub what: String,
    /// Why, naming the field.
    pub reason: String,
}

/// Build what partners read from `csmsd`'s public points and the estate's tariffs, as
/// they stand `now`. What does not cross is left out with its reason, never truncated.
#[must_use]
pub fn publish(
    operator: &PartyId,
    parties: &emob_service::estate::Parties,
    points: &[PublicPoint],
    tariffs: &BTreeMap<String, emob_tariff::TariffHistory>,
    now: time::OffsetDateTime,
) -> Published {
    let mut published = Published {
        fetched: Some(now),
        ..Published::default()
    };
    for (id, history) in tariffs {
        let Some(tariff) = history.in_force_at(now) else {
            continue;
        };
        let since = tariff
            .valid_from
            .unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
        match emob_roam::ocpi::tariff::to_ocpi(tariff, operator, since) {
            Ok(crossing) => {
                published.tariffs.insert(id.clone(), crossing.value);
            }
            Err(error) => published.excluded.push(Excluded {
                what: format!("tariff {id}"),
                reason: error.to_string(),
            }),
        }
    }
    let sites = match emob_service::publication::sites(parties, points) {
        Ok(sites) => sites,
        Err(error) => {
            published.excluded.push(Excluded {
                what: "every location".to_owned(),
                reason: error.to_string(),
            });
            return published;
        }
    };
    let by_evse: BTreeMap<String, &PublicPoint> =
        points.iter().map(|p| (p.evse.to_string(), p)).collect();
    for site in &sites {
        let crossed = emob_roam::ocpi::location::location(operator, site, |point| {
            let held = by_evse.get(&point.evse_id.to_string());
            emob_roam::ocpi::location::PointState {
                status: held
                    .and_then(|p| p.observation.as_ref())
                    .and_then(|seen| PointStatus::from_ocpp(&seen.status))
                    .unwrap_or(PointStatus::Unknown),
                tariff: held
                    .map(|p| p.tariff.clone())
                    .filter(|id| published.tariffs.contains_key(id)),
                last_updated: held.map_or(time::OffsetDateTime::UNIX_EPOCH, |p| {
                    p.changed_at
                        .max(p.status_changed_at.unwrap_or(p.changed_at))
                }),
            }
        });
        match crossed {
            Ok(location) => {
                for evse in &location.evses {
                    if let Some(point) = by_evse.get(evse.uid.as_str()) {
                        published.evses.insert(
                            evse.uid.as_str().to_owned(),
                            (point.identity.clone(), location.id.as_str().to_owned()),
                        );
                    }
                }
                published
                    .locations
                    .insert(location.id.as_str().to_owned(), location);
            }
            Err(error) => published.excluded.push(Excluded {
                what: format!("location {}", site.facility.id),
                reason: error.to_string(),
            }),
        }
    }
    published
}

/// The last push to one partner.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Pushed {
    /// When the last push went through.
    #[serde(with = "time::serde::rfc3339::option")]
    pub ok_at: Option<time::OffsetDateTime>,
    /// The last failure, and when.
    pub failed: Option<String>,
    /// When it failed.
    #[serde(with = "time::serde::rfc3339::option")]
    pub failed_at: Option<time::OffsetDateTime>,
    /// How many pushes wait.
    pub waiting: usize,
}

/// What is owed to a partner. A Location goes before the sessions and statuses
/// that name it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    /// A Location, by id.
    Location(String),
    /// A Tariff, by id.
    Tariff(String),
    /// A session, to its issuer.
    Session {
        /// The station.
        station: String,
        /// The transaction.
        transaction: String,
    },
    /// An EVSE's status, by uid.
    Status(String),
}

impl Key {
    /// The module whose Receiver takes it.
    fn module(&self) -> &'static str {
        match self {
            Self::Location(_) | Self::Status(_) => "locations",
            Self::Tariff(_) => "tariffs",
            Self::Session { .. } => "sessions",
        }
    }
}

/// An owed object as it stands when it is sent: the latest state wins.
#[derive(Debug, Clone, PartialEq)]
enum Push {
    /// A whole Location.
    Location(Box<Location>),
    /// An EVSE's status.
    Status(Announced),
    /// A Tariff.
    Tariff(Box<Tariff>),
    /// A session.
    Session(Box<Session>),
}

/// An EVSE's status as `csmsd` announced it.
#[derive(Debug, Clone, PartialEq)]
struct Announced {
    location: String,
    evse: String,
    status: Status,
    at: time::OffsetDateTime,
}

/// What waits for a partner beside its sessions. In memory: a restarted node
/// pushes every Location and Tariff again.
type Queue = BTreeMap<Key, Option<Announced>>;

/// The CPO side's handlers and their shared state.
pub struct Cpo<J: emob_service::journal::Journal> {
    inner: Arc<Inner<J>>,
}

impl<J: emob_service::journal::Journal> Clone for Cpo<J> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

struct Inner<J: emob_service::journal::Journal> {
    node: Arc<Mutex<Node<J>>>,
    published: RwLock<Published>,
    operator: PartyId,
    me: PartyRef,
    csmsd: String,
    service: String,
    http: reqwest::Client,
    reach: ReachBack,
    budget: Mutex<BTreeMap<String, (Instant, u32)>>,
    queue: Mutex<BTreeMap<String, Queue>>,
    /// What each partner last went silent on.
    silent_on: Mutex<BTreeMap<String, Key>>,
    pushed: Mutex<BTreeMap<String, Pushed>>,
    welcomed: Mutex<std::collections::BTreeSet<String>>,
    /// When each partner's card list was last asked for, read or not.
    pull_tried: Mutex<BTreeMap<String, Instant>>,
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The registered platforms holding the eMSP role.
fn emsps<J: emob_service::journal::Journal>(node: &Node<J>) -> impl Iterator<Item = &Registration> {
    node.state().peers().registered().filter(|r| {
        r.roles
            .iter()
            .any(|(_, role)| *role == emob_core::Role::Emsp)
    })
}

/// Whether the caller is a registered partner holding the eMSP role, and the
/// parties it holds it for.
fn emsp_parties<J: emob_service::journal::Journal>(
    node: &Node<J>,
    context: &RequestContext,
) -> Vec<PartyId> {
    if context.peer.role != TokenRole::C {
        return Vec::new();
    }
    node.state()
        .peers()
        .registered()
        .find(|r| r.peer_id == context.peer.peer_id)
        .map(|r| {
            r.roles
                .iter()
                .filter(|(_, role)| *role == emob_core::Role::Emsp)
                .map(|(party, _)| party.clone())
                .collect()
        })
        .unwrap_or_default()
}

impl<J: emob_service::journal::Journal> Cpo<J> {
    /// The CPO side over `node`, publishing as the estate's operator,
    /// reaching `csmsd` with the service token.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built, or the operator is not a party.
    pub fn new(
        node: &Arc<Mutex<Node<J>>>,
        estate: &crate::daemon::Estate,
        service: &emob_service::Secret,
        reach: &ReachBack,
    ) -> anyhow::Result<Self> {
        Self::reaching(
            Arc::clone(node),
            estate.parties.operator.clone(),
            &estate.services.csmsd,
            service.expose().to_owned(),
            reach.clone(),
        )
    }

    /// The CPO side over `node`, publishing as `operator`, reaching `csmsd`
    /// at its address with `service`.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built, or the operator is not a party.
    pub fn reaching(
        node: Arc<Mutex<Node<J>>>,
        operator: PartyId,
        csmsd: &str,
        service: String,
        reach: ReachBack,
    ) -> anyhow::Result<Self> {
        let me = PartyRef::new(operator.country_code(), operator.party_id())
            .map_err(|error| anyhow::anyhow!("{operator} cannot head an OCPI request: {error}"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                node,
                published: RwLock::new(Published::default()),
                operator,
                me,
                csmsd: csmsd.trim_end_matches('/').to_owned(),
                service,
                http: reqwest::Client::builder()
                    .timeout(Duration::from_secs(10))
                    .build()?,
                reach,
                budget: Mutex::new(BTreeMap::new()),
                queue: Mutex::new(BTreeMap::new()),
                silent_on: Mutex::new(BTreeMap::new()),
                pushed: Mutex::new(BTreeMap::new()),
                welcomed: Mutex::new(std::collections::BTreeSet::new()),
                pull_tried: Mutex::new(BTreeMap::new()),
            }),
        })
    }

    fn node(&self) -> std::sync::MutexGuard<'_, Node<J>> {
        lock(&self.inner.node)
    }

    /// The parties the caller may act for as an eMSP, or a refusal.
    fn admit(&self, context: &RequestContext) -> Result<Vec<PartyId>, OcpiError> {
        let parties = emsp_parties(&self.node(), context);
        if parties.is_empty() {
            Err(OcpiError::Unauthorized(
                "only a registered eMSP partner reads this CPO's modules".into(),
            ))
        } else {
            Ok(parties)
        }
    }

    /// PUT a session with its Location: OCPI 2.1.1 embeds the one later
    /// versions name.
    async fn push_session(
        &self,
        partner: &ocpi_kit::client::PeerSession<'_>,
        sent: &Session,
    ) -> Result<(), OcpiError> {
        let sessions = partner.sessions_receiver();
        match self.place(sent.location_id.as_str()) {
            Some(place) => sessions.put_session_at(&self.inner.me, sent, &place).await,
            None => sessions.put_session(&self.inner.me, sent).await,
        }
    }

    /// The published Location `id` names, for a partner whose version embeds it.
    #[must_use]
    pub fn place(&self, id: &str) -> Option<Location> {
        self.inner
            .published
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .locations
            .get(id)
            .cloned()
    }

    /// What partners read now.
    #[must_use]
    pub fn published(&self) -> Published {
        self.inner
            .published
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The last push to each partner.
    #[must_use]
    pub fn pushes(&self) -> BTreeMap<String, Pushed> {
        let mut pushed = lock(&self.inner.pushed).clone();
        for (peer, waiting) in self.waiting() {
            pushed.entry(peer).or_default().waiting = waiting;
        }
        pushed
    }

    /// The platforms something is owed to.
    #[must_use]
    pub fn owing(&self) -> Vec<String> {
        self.waiting().into_keys().collect()
    }

    fn waiting(&self) -> BTreeMap<String, usize> {
        let mut waiting: BTreeMap<String, usize> = lock(&self.inner.queue)
            .iter()
            .map(|(peer, queue)| (peer.clone(), queue.len()))
            .collect();
        let node = self.node();
        for to in emsps(&node) {
            *waiting.entry(to.peer_id.clone()).or_default() += node.state().cpo.owed_to(to).count();
        }
        waiting.retain(|_, count| *count > 0);
        waiting
    }

    fn registration(&self, peer_id: &str) -> Option<Registration> {
        let node = self.node();
        let mut registered = node.state().peers().registered();
        registered.find(|r| r.peer_id == peer_id).cloned()
    }

    /// Read `csmsd`'s public points and rebuild what partners read; queue a
    /// PUT of each Location or Tariff that changed to every partner with a
    /// Receiver.
    ///
    /// # Errors
    ///
    /// `csmsd` could not be read; what partners read is left as it was.
    pub async fn refresh(
        &self,
        parties: &emob_service::estate::Parties,
        tariffs: &BTreeMap<String, emob_tariff::TariffHistory>,
    ) -> anyhow::Result<()> {
        // Stamped before the list is read: what was announced since is newer.
        let asked = time::OffsetDateTime::now_utc();
        let points = self.points().await?;
        let mut fresh = publish(&self.inner.operator, parties, &points, tariffs, asked);
        let mut changed = Vec::new();
        {
            let mut held = self
                .inner
                .published
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (evse, at) in &held.announced {
                if *at > asked
                    && let Some(status) = held.evse(evse).map(|evse| evse.status.clone())
                    && fresh.announce(evse, &status, *at).is_some()
                {
                    fresh.announced.insert(evse.clone(), *at);
                }
            }
            if held.fetched.is_some() {
                for (id, location) in &fresh.locations {
                    if held.locations.get(id) != Some(location) {
                        changed.push(Key::Location(id.clone()));
                    }
                }
                for (id, tariff) in &fresh.tariffs {
                    if held.tariffs.get(id) != Some(tariff) {
                        changed.push(Key::Tariff(id.clone()));
                    }
                }
            }
            *held = fresh;
        }
        for key in changed {
            self.queue_to_all(&key, None);
        }
        Ok(())
    }

    async fn points(&self) -> anyhow::Result<Vec<PublicPoint>> {
        use emob_service::publication::RegistryPage;
        let mut points = Vec::new();
        let mut query = format!("{}/v1/csmsd/points", self.inner.csmsd);
        loop {
            let page: RegistryPage = self
                .inner
                .http
                .get(&query)
                .bearer_auth(&self.inner.service)
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            points.extend(page.points);
            let Some(next) = page.next else {
                return Ok(points);
            };
            anyhow::ensure!(
                next == points.len() && next < 100_000,
                "invalid registry cursor"
            );
            query = format!(
                "{}/v1/csmsd/points?revision={}&offset={next}",
                self.inner.csmsd, page.revision
            );
        }
    }

    /// Every registered eMSP partner, with the Receiver it published for
    /// `module`.
    fn receivers(&self, module: &str) -> Vec<String> {
        emsps(&self.node())
            .filter(|r| r.endpoint(module, "RECEIVER").is_some())
            .map(|r| r.peer_id.clone())
            .collect()
    }

    fn queue_to(&self, peer: &str, key: Key, announced: Option<Announced>) {
        lock(&self.inner.queue)
            .entry(peer.to_owned())
            .or_default()
            .insert(key, announced);
    }

    fn queue_to_all(&self, key: &Key, announced: Option<&Announced>) {
        for peer in self.receivers(key.module()) {
            self.queue_to(&peer, key.clone(), announced.cloned());
        }
    }

    /// The minute's work: read `csmsd`'s points again, and push everything to a
    /// partner that registered since.
    pub async fn tick(
        &self,
        parties: &emob_service::estate::Parties,
        tariffs: &BTreeMap<String, emob_tariff::TariffHistory>,
    ) {
        if let Err(error) = self.refresh(parties, tariffs).await {
            tracing::warn!(%error, "csmsd's points could not be read; partners keep what they had");
        }
        let fresh: Vec<String> = {
            let node = self.node();
            let mut welcomed = lock(&self.inner.welcomed);
            let registered: Vec<String> = emsps(&node).map(|r| r.peer_id.clone()).collect();
            welcomed.retain(|peer| registered.contains(peer));
            registered
                .into_iter()
                .filter(|peer| welcomed.insert(peer.clone()))
                .collect()
        };
        if self.published().fetched.is_some() {
            for peer in &fresh {
                self.welcome(peer);
            }
        } else {
            lock(&self.inner.welcomed).retain(|peer| !fresh.contains(peer));
        }
    }

    /// A partner just registered: everything it may read, pushed once.
    pub fn welcome(&self, peer_id: &str) {
        let published = self.published();
        let locations = published.locations.into_keys().map(Key::Location);
        for key in locations.chain(published.tariffs.into_keys().map(Key::Tariff)) {
            self.queue_to(peer_id, key, None);
        }
    }

    /// A point changed: its EVSE's status, to every partner. One that arrives behind a
    /// newer one is dropped.
    pub fn point_changed(&self, changed: &emob_events::point::Changed) {
        let status = emob_roam::ocpi::location::evse_status(
            PointStatus::from_profile_str(&changed.status).unwrap_or(PointStatus::Unknown),
        );
        let evse = changed.evse.to_string();
        let location = {
            let mut published = self
                .inner
                .published
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if published.knows_newer(&evse, changed.at) {
                return;
            }
            let Some(location) = published.announce(&evse, &status, changed.at) else {
                return;
            };
            published.announced.insert(evse.clone(), changed.at);
            location
        };
        self.queue_to_all(
            &Key::Status(evse.clone()),
            Some(&Announced {
                location,
                evse,
                status,
                at: changed.at,
            }),
        );
    }

    /// A partner card's session changed: journal it and send it to the issuer.
    ///
    /// # Errors
    ///
    /// [`SessionError`]: nobody peers with this node for the card, a newer
    /// state is held, or the journal refused it.
    pub fn session_changed(
        &self,
        changed: &emob_events::session::Changed,
    ) -> Result<(), SessionError> {
        let issuer = changed.card.issuer.clone();
        let location = changed.location.clone();
        // One lock from what is held to what is noted, so that of two changes
        // at once the newer one stands.
        let mut node = self.node();
        let auth_method = {
            let held = &node.state().cpo;
            let card = held.card_of(&issuer, &changed.card.uid);
            let commanded = changed
                .authorization_reference
                .as_deref()
                .and_then(|reference| held.command_of(reference))
                .is_some();
            // The method is the tap's: what the issuer was told first stands,
            // whoever pushes or withdraws the uid while it charges.
            let told = held
                .sent
                .get(&(changed.station.clone(), changed.session.clone()))
                .map(|sent| &sent.session);
            if told.is_some_and(|told| supersedes(told, changed)) {
                return Err(SessionError::Older);
            }
            // A shared uid is settled by asking, whatever its list says.
            let shared = held.valid_holders(&changed.card.uid).len() > 1;
            let method = if let Some(told) = told {
                told.auth_method.as_str().to_owned()
            } else if commanded {
                "COMMAND".to_owned()
            } else if !shared && card.is_some_and(|c| c.token.whitelist == WhitelistType::Always) {
                "WHITELIST".to_owned()
            } else {
                "AUTH_REQUEST".to_owned()
            };
            if !emsps(&node).any(|r| r.roles.contains(&(issuer.clone(), emob_core::Role::Emsp))) {
                return Err(SessionError::NoIssuer(issuer));
            }
            method
        };
        let (station, transaction) = (changed.station.clone(), changed.session.clone());
        let session: Session = serde_json::from_value(json!({
            "country_code": self.inner.operator.country_code(),
            "party_id": self.inner.operator.party_id(),
            "id": changed.session,
            "start_date_time": rfc3339(changed.started_at),
            "end_date_time": changed.ended_at.map(rfc3339),
            "kwh": changed.kwh.to_string(),
            "cdr_token": {
                "country_code": issuer.country_code(),
                "party_id": issuer.party_id(),
                "uid": changed.card.uid,
                "type": ocpi_token_type(&changed.card.token_type),
                "contract_id": changed.card.contract_id,
            },
            "auth_method": auth_method,
            "authorization_reference": changed.authorization_reference,
            "location_id": location,
            "evse_uid": changed.evse.to_string(),
            "connector_id": "1",
            "currency": changed.currency,
            "status": match changed.state {
                emob_events::session::State::Active => "ACTIVE",
                emob_events::session::State::Completed => "COMPLETED",
                emob_events::session::State::Invalid => "INVALID",
            },
            "last_updated": rfc3339(changed.at),
        }))
        .map_err(SessionError::Unwritable)?;
        node.note(
            &Actor::station(&changed.station).unwrap_or(Actor::Timer),
            Event::SessionSent {
                issuer: issuer.clone(),
                station,
                transaction,
                session: Personal::new(format!("{issuer}/{}", changed.card.uid), Box::new(session)),
            },
        )?;
        Ok(())
    }

    /// Send a platform what it is owed, each object once and as it stands now.
    /// What fails stays owed; when the platform takes nothing at all the pass
    /// ends, and the next one begins behind the object it went silent on.
    pub async fn drain_to(&self, peer_id: &str) {
        let Some(to) = self.registration(peer_id) else {
            lock(&self.inner.queue).remove(peer_id);
            return;
        };
        let key = self.node().key();
        let peer = match to.as_client_peer(&key, &self.inner.me) {
            Ok(peer) => peer,
            Err(error) => return self.failed(peer_id, error.to_string()),
        };
        let mut owed: Vec<Key> = self.node().state().cpo.owed_to(&to).collect();
        if let Some(queue) = lock(&self.inner.queue).get_mut(peer_id) {
            // It may have registered anew without a Receiver.
            queue.retain(|key, _| to.endpoint(key.module(), "RECEIVER").is_some());
            owed.extend(queue.keys().cloned());
        }
        owed.sort();
        let after = lock(&self.inner.silent_on).remove(peer_id);
        let owed = resuming(owed, |key| after.as_ref().is_none_or(|after| key > after));

        let mut clients: BTreeMap<&str, Option<OcpiClient>> = BTreeMap::new();
        for key in owed {
            let module = key.module();
            let Some(url) = to.endpoint(module, "RECEIVER") else {
                continue;
            };
            let Some(push) = self.as_it_stands(peer_id, &key) else {
                self.unqueue(peer_id, &key, None);
                continue;
            };
            if !clients.contains_key(module) {
                let client = match self.inner.reach.to(url).await {
                    Ok(client) => Some(client.clone()),
                    Err(why) => {
                        self.failed(peer_id, why);
                        None
                    }
                };
                clients.insert(module, client);
            }
            let Some(client) = clients.get(module).and_then(Option::as_ref) else {
                continue;
            };
            let answered = self
                .push(&client.peer(&peer, self.inner.me.clone()), &push)
                .await;
            let refused = match answered {
                Ok(()) => {
                    lock(&self.inner.pushed)
                        .entry(peer_id.to_owned())
                        .or_default()
                        .ok_at = Some(time::OffsetDateTime::now_utc());
                    None
                }
                Err(error) => {
                    let why = crate::inbound::clause(&error);
                    self.failed(peer_id, why.clone());
                    match Failure::of(&error) {
                        Failure::Closed => {
                            lock(&self.inner.silent_on).insert(peer_id.to_owned(), key);
                            return;
                        }
                        // An answer to a withdrawn token is no verdict, and a
                        // Location not known yet may still arrive.
                        Failure::Judged
                            if !unknown_location(&error)
                                && self
                                    .registration(peer_id)
                                    .is_some_and(|held| held.incoming == to.incoming) =>
                        {
                            Some(why)
                        }
                        _ => continue,
                    }
                }
            };
            match (&key, &push) {
                (
                    Key::Session {
                        station,
                        transaction,
                    },
                    Push::Session(session),
                ) => self.answered_for(station, transaction, session, refused),
                _ if refused.is_none() => self.unqueue(peer_id, &key, Some(&push)),
                _ => {}
            }
        }
    }

    /// What `key` names, as it stands now; `None` when it is no longer owed.
    fn as_it_stands(&self, peer_id: &str, key: &Key) -> Option<Push> {
        if let Key::Session {
            station,
            transaction,
        } = key
        {
            let node = self.node();
            let held = &node.state().cpo.sent;
            return held
                .get(&(station.clone(), transaction.clone()))
                .filter(|sent| sent.owed)
                .map(|sent| Push::Session(Box::new(sent.session.clone())));
        }
        self.queued(lock(&self.inner.queue).get(peer_id)?, key)
    }

    fn queued(&self, queue: &Queue, key: &Key) -> Option<Push> {
        let announced = queue.get(key)?;
        let published = self
            .inner
            .published
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match key {
            Key::Location(id) => {
                let location = published.locations.get(id)?;
                Some(Push::Location(Box::new(location.clone())))
            }
            Key::Tariff(id) => {
                let tariff = published.tariffs.get(id)?;
                Some(Push::Tariff(Box::new(tariff.clone())))
            }
            Key::Status(_) => announced.clone().map(Push::Status),
            Key::Session { .. } => None,
        }
    }

    async fn push(
        &self,
        partner: &ocpi_kit::client::PeerSession<'_>,
        push: &Push,
    ) -> Result<(), OcpiError> {
        let owner = &self.inner.me;
        match push {
            Push::Location(location) => {
                partner
                    .locations_receiver()
                    .put_location(owner, location)
                    .await
            }
            Push::Status(said) => {
                let patch: Patch<Evse> = serde_json::from_value(json!({
                    "status": said.status,
                    "last_updated": rfc3339(said.at),
                }))
                .map_err(|error| OcpiError::MalformedJson(error.to_string()))?;
                partner
                    .locations_receiver()
                    .patch(owner, &said.location, Some(&said.evse), None, &patch)
                    .await
            }
            Push::Tariff(tariff) => partner.tariffs_receiver().put_tariff(owner, tariff).await,
            Push::Session(session) => self.push_session(partner, session).await,
        }
    }

    /// The partner has `sent`, or nothing is left to send: no longer queued,
    /// unless something newer replaced it meanwhile. What changes is published
    /// before it is queued, so one look under the queue's lock settles it.
    fn unqueue(&self, peer_id: &str, key: &Key, sent: Option<&Push>) {
        if let Some(queue) = lock(&self.inner.queue).get_mut(peer_id)
            && self.queued(queue, key).as_ref() == sent
        {
            queue.remove(key);
        }
    }

    /// The issuer answered for a session, so a restart does not send it again.
    fn answered_for(
        &self,
        station: &str,
        transaction: &str,
        session: &Session,
        refused: Option<String>,
    ) {
        let mut node = self.node();
        let held = &node.state().cpo.sent;
        // Only if nothing newer replaced it meanwhile.
        if held
            .get(&(station.to_owned(), transaction.to_owned()))
            .is_none_or(|held| held.session != *session)
        {
            return;
        }
        if let Err(error) = node.note(
            &Actor::Timer,
            Event::SessionDelivered {
                station: station.to_owned(),
                transaction: transaction.to_owned(),
                refused,
            },
        ) {
            tracing::error!(%error, "a session's answer could not be recorded; it is sent again");
        }
    }

    fn failed(&self, peer_id: &str, why: String) {
        tracing::warn!(peer = %peer_id, %why, "a push to a partner failed");
        let mut pushed = lock(&self.inner.pushed);
        let entry = pushed.entry(peer_id.to_owned()).or_default();
        entry.failed = Some(why);
        entry.failed_at = Some(time::OffsetDateTime::now_utc());
    }

    /// The platforms whose card list is due: never read, or read an hour ago.
    /// One that could not be read is tried again after a minute.
    #[must_use]
    pub fn cards_due(&self) -> Vec<String> {
        let now = time::OffsetDateTime::now_utc();
        let node = self.node();
        let tried = lock(&self.inner.pull_tried);
        emsps(&node)
            .filter(|r| r.endpoint("tokens", "SENDER").is_some())
            .filter(|r| {
                let pulled = node.state().cpo.pulled.get(&r.peer_id);
                pulled.is_none_or(|at| now - *at >= time::Duration::hours(1))
                    && tried
                        .get(&r.peer_id)
                        .is_none_or(|at| at.elapsed() >= Duration::from_mins(1))
            })
            .map(|r| r.peer_id.clone())
            .collect()
    }

    /// Read a platform's card list, since the last read (`date_from`), and
    /// hold what changed.
    pub async fn pull_cards_of(&self, peer_id: &str) {
        let Some(registration) = self.registration(peer_id) else {
            return;
        };
        lock(&self.inner.pull_tried).insert(peer_id.to_owned(), Instant::now());
        let started = time::OffsetDateTime::now_utc();
        if let Err(why) = self.pull_from(&registration, started).await {
            tracing::warn!(peer = %peer_id, %why, "a partner's cards could not be read");
            self.failed(peer_id, format!("card list: {why}"));
        }
    }

    async fn pull_from(
        &self,
        registration: &Registration,
        started: time::OffsetDateTime,
    ) -> anyhow::Result<()> {
        let since = self
            .node()
            .state()
            .cpo
            .pulled
            .get(&registration.peer_id)
            .copied();
        let declared: Vec<PartyId> = registration
            .roles
            .iter()
            .filter(|(_, role)| *role == emob_core::Role::Emsp)
            .map(|(party, _)| party.clone())
            .collect();
        let url = registration
            .endpoint("tokens", "SENDER")
            .ok_or_else(|| anyhow::anyhow!("the partner publishes none"))?;
        let client = self.inner.reach.to(url).await.map_err(anyhow::Error::msg)?;
        let peer = registration.as_client_peer(&self.node().key(), &self.inner.me)?;
        let session = client.peer(&peer, self.inner.me.clone());
        let query = PageQuery {
            date_from: since.and_then(|at| {
                ocpi_kit::types::DateTime::from_unix_timestamp(at.unix_timestamp()).ok()
            }),
            ..PageQuery::default()
        };
        // The partner's words are not repeated in the log or on the desk: a body can echo
        // the token it was sent.
        let said = |error: OcpiError| anyhow::anyhow!(crate::inbound::clause(&error));
        let cards = session
            .tokens()
            .list(query)
            .map_err(said)?
            .collect_all()
            .await
            .map_err(said)?;
        let mut held = 0usize;
        for card in cards {
            let Some(issuer) = party_of(card.country_code.as_str(), card.party_id.as_str()) else {
                continue;
            };
            if !declared.contains(&issuer) {
                continue;
            }
            let unchanged = self
                .node()
                .state()
                .cpo
                .card_of(&issuer, card.uid.as_str())
                .is_some_and(|current| current.token == card);
            if unchanged {
                continue;
            }
            self.hold(&issuer, &registration.peer_id, card)?;
            held += 1;
        }
        self.node().note(
            &Actor::Timer,
            Event::CardsPulled {
                peer_id: registration.peer_id.clone(),
                at: started,
            },
        )?;
        tracing::info!(peer = %registration.peer_id, held, "a partner's cards were read");
        Ok(())
    }

    /// Hold a partner's card, and journal the collision it raises or ends: a uid is
    /// shared while two partners hold a valid card of it.
    fn hold(
        &self,
        issuer: &PartyId,
        peer_id: &str,
        card: Token,
    ) -> Result<(), crate::node::NodeError> {
        let uid = card.uid.as_str().to_uppercase();
        let mut node = self.node();
        let before = node.state().cpo.valid_holders(&uid);
        node.note(
            &Actor::partner(issuer),
            Event::CardHeld {
                peer_id: peer_id.to_owned(),
                card: Personal::new(format!("{issuer}/{}", card.uid.as_str()), Box::new(card)),
            },
        )?;
        let holders = node.state().cpo.valid_holders(&uid);
        if holders == before {
            return Ok(());
        }
        let at = time::OffsetDateTime::now_utc();
        let card = node.key().digest(CARD, uid.as_bytes()).hex().to_owned();
        if holders.len() > 1 {
            tracing::warn!(%card, holders = holders.len(), "two partners hold one uid");
            node.note(
                &Actor::partner(issuer),
                Event::CollisionRaised {
                    card,
                    uid: Personal::new(uid.clone(), uid),
                    holders,
                    at,
                },
            )
        } else if before.len() > 1 {
            node.note(&Actor::partner(issuer), Event::CollisionEnded { card, at })
        } else {
            Ok(())
        }
    }

    fn within_budget(&self, peer: &str) -> bool {
        let mut budget = lock(&self.inner.budget);
        let now = Instant::now();
        let (since, used) = budget.entry(peer.to_owned()).or_insert((now, 0));
        if now.duration_since(*since) >= Duration::from_mins(1) {
            *since = now;
            *used = 0;
        }
        *used += 1;
        *used <= COMMANDS_PER_MINUTE
    }
}

/// Whether what the issuer was told stands against `changed`: it is newer, or
/// the session ended and `changed` still has it running. A transaction id the
/// station used again starts after the end.
fn supersedes(told: &Session, changed: &emob_events::session::Changed) -> bool {
    let ended = matches!(told.status.as_str(), "COMPLETED" | "INVALID");
    told.last_updated > changed.at.into()
        || (ended
            && changed.state == emob_events::session::State::Active
            && told.last_updated >= changed.started_at.into())
}

/// `2003 Unknown Location` `[OCPI 2.3.0 §status_codes]`.
fn unknown_location(error: &OcpiError) -> bool {
    matches!(error, OcpiError::Remote { status_code, .. } if *status_code == StatusCode::UNKNOWN_LOCATION)
}

fn rfc3339(at: time::OffsetDateTime) -> String {
    at.format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

/// The OCPI spelling of a card type as `csmsd` names it (`Rfid`, `AppUser`).
fn ocpi_token_type(name: &str) -> &'static str {
    match name {
        "AppUser" => "APP_USER",
        "AdHocUser" => "AD_HOC_USER",
        "Emaid" => "EMAID",
        "Other" => "OTHER",
        _ => "RFID",
    }
}

/// `csmsd`'s spelling of an OCPI card type.
fn emob_token_type(token: &Token) -> &'static str {
    match token.token_type.as_str() {
        "APP_USER" => "AppUser",
        "AD_HOC_USER" => "AdHocUser",
        "EMAID" => "Emaid",
        "OTHER" => "Other",
        _ => "Rfid",
    }
}

fn in_window(updated: &ocpi_kit::types::DateTime, query: &PageQuery) -> bool {
    let at = updated.unix_timestamp();
    query
        .date_from
        .is_none_or(|from| at >= from.unix_timestamp())
        && query.date_to.is_none_or(|to| at < to.unix_timestamp())
}

fn page<T: Clone>(items: Vec<T>, query: &PageQuery) -> Page<T> {
    let limit = query.limit.unwrap_or(100).min(100);
    let offset = query.offset.unwrap_or(0);
    let total = items.len() as u64;
    Page {
        items: items
            .into_iter()
            .skip(usize::try_from(offset).unwrap_or(usize::MAX))
            .take(usize::try_from(limit).unwrap_or(100))
            .collect(),
        meta: PageMeta {
            next: None,
            total_count: Some(total),
            limit: Some(limit),
        },
    }
}

impl<J: emob_service::journal::Journal> LocationsSender for Cpo<J> {
    async fn list(&self, query: PageQuery, context: RequestContext) -> Handled<Page<Location>> {
        self.admit(&context)?;
        let items = self
            .published()
            .locations
            .into_values()
            .filter(|location| in_window(&location.last_updated, &query))
            .collect();
        Ok(page(items, &query))
    }

    async fn location(&self, location_id: String, context: RequestContext) -> Handled<Location> {
        self.admit(&context)?;
        self.published()
            .locations
            .remove(&location_id)
            .ok_or_else(|| OcpiError::NotFound(format!("no location {location_id}")))
    }

    async fn evse(
        &self,
        location_id: String,
        evse_uid: String,
        context: RequestContext,
    ) -> Handled<Evse> {
        let location = self.location(location_id, context).await?;
        location
            .evses
            .into_iter()
            .find(|evse| evse.uid.as_str() == evse_uid)
            .ok_or_else(|| OcpiError::NotFound(format!("no EVSE {evse_uid}")))
    }

    async fn connector(
        &self,
        location_id: String,
        evse_uid: String,
        connector_id: String,
        context: RequestContext,
    ) -> Handled<Connector> {
        let evse = self.evse(location_id, evse_uid, context).await?;
        evse.connectors
            .into_iter()
            .find(|connector| connector.id.as_str() == connector_id)
            .ok_or_else(|| OcpiError::NotFound(format!("no connector {connector_id}")))
    }
}

impl<J: emob_service::journal::Journal> TariffsSender for Cpo<J> {
    async fn list(&self, query: PageQuery, context: RequestContext) -> Handled<Page<Tariff>> {
        self.admit(&context)?;
        let items = self
            .published()
            .tariffs
            .into_values()
            .filter(|tariff| in_window(&tariff.last_updated, &query))
            .collect();
        Ok(page(items, &query))
    }
}

impl<J: emob_service::journal::Journal> TokensReceiver for Cpo<J> {
    async fn token(
        &self,
        owner: PartyRef,
        token_uid: String,
        _token_type: Option<ocpi_kit::v2_3_0::tokens::TokenType>,
        context: RequestContext,
    ) -> Handled<Token> {
        let parties = self.admit(&context)?;
        let issuer = party_of(owner.country_code.as_str(), owner.party_id.as_str())
            .filter(|party| parties.contains(party))
            .ok_or_else(|| remote(2001, "this partner did not declare that eMSP"))?;
        self.node()
            .state()
            .cpo
            .card_of(&issuer, &token_uid)
            .map(|card| card.token.clone())
            .ok_or_else(|| OcpiError::NotFound("unknown token".into()))
    }

    async fn put_token(
        &self,
        owner: PartyRef,
        token: Token,
        context: RequestContext,
    ) -> Handled<Created> {
        let parties = self.admit(&context)?;
        // The card's own party, the URL's and a declared eMSP must all be one: a partner
        // pushes only cards it issues.
        let issuer = party_of(token.country_code.as_str(), token.party_id.as_str())
            .filter(|party| parties.contains(party))
            .filter(|party| {
                party_of(owner.country_code.as_str(), owner.party_id.as_str()).as_ref()
                    == Some(party)
            })
            .ok_or_else(|| remote(2001, "this partner did not declare that eMSP"))?;
        let created = self
            .node()
            .state()
            .cpo
            .card_of(&issuer, token.uid.as_str())
            .is_none();
        self.hold(&issuer, &context.peer.peer_id, token)
            .map_err(|error| remote(3000, error.to_string()))?;
        Ok(Created::from(created))
    }

    async fn patch_token(
        &self,
        owner: PartyRef,
        token_uid: String,
        token_type: Option<ocpi_kit::v2_3_0::tokens::TokenType>,
        patch: Patch<Token>,
        context: RequestContext,
    ) -> Handled<()> {
        let current = self
            .token(
                owner.clone(),
                token_uid.clone(),
                token_type,
                context.clone(),
            )
            .await?;
        let patched = patch
            .apply(&current)
            .map_err(|error| remote(2001, error.to_string()))?;
        // The kit holds a PUT's body to its URL; a patch is applied here, so a
        // patch renaming the uid would overwrite another card.
        if patched.uid.as_str() != token_uid {
            return Err(remote(2001, "a patch does not rename a token's uid"));
        }
        self.put_token(owner, patched, context).await.map(|_| ())
    }
}

impl<J: emob_service::journal::Journal> SessionsSender for Cpo<J> {
    async fn list(&self, query: PageQuery, context: RequestContext) -> Handled<Page<Session>> {
        let parties = self.admit(&context)?;
        let node = self.node();
        let items = parties
            .iter()
            .flat_map(|party| node.state().cpo.sessions_of(party))
            .map(|sent| sent.session.clone())
            .filter(|session| in_window(&session.last_updated, &query))
            .collect();
        Ok(page(items, &query))
    }

    async fn set_charging_preferences(
        &self,
        _session_id: String,
        _preferences: ChargingPreferences,
        context: RequestContext,
    ) -> Handled<ChargingPreferencesResponse> {
        self.admit(&context)?;
        serde_json::from_value(json!("NOT_POSSIBLE"))
            .map_err(|_| remote(3000, "charging preferences are not supported"))
    }
}

impl<J: emob_service::journal::Journal> CdrsSender for Cpo<J> {
    async fn list(
        &self,
        query: PageQuery,
        context: RequestContext,
    ) -> Handled<Page<ocpi_kit::v2_3_0::cdrs::Cdr>> {
        let parties = self.admit(&context)?;
        let node = self.node();
        let items = node
            .state()
            .sent_records()
            .filter(|(issuer, _)| parties.contains(issuer))
            .map(|(_, cdr)| cdr.clone())
            .filter(|cdr| in_window(&cdr.last_updated, &query))
            .collect();
        Ok(page(items, &query))
    }
}

/// A command's answer: `result` and, for a refusal, why.
fn respond(result: &str, why: Option<&str>) -> Handled<CommandResponse> {
    let message: Vec<serde_json::Value> = why
        .map(|text| json!({ "language": "en", "text": text }))
        .into_iter()
        .collect();
    let timeout = if result == "ACCEPTED" { 30 } else { 0 };
    serde_json::from_value(json!({ "result": result, "timeout": timeout, "message": message }))
        .map_err(|_| remote(3000, "the answer could not be written"))
}

/// The EVSE a start names, or the only one at its Location — and only one
/// emob publishes at that Location.
fn start_evse(
    start: &ocpi_kit::v2_3_0::commands::StartSession,
    published: &Published,
) -> Option<String> {
    start
        .evse_uid
        .as_ref()
        .map(|e| e.as_str().to_owned())
        .or_else(|| {
            published
                .locations
                .get(start.location_id.as_str())
                .filter(|l| l.evses.len() == 1)
                .map(|l| l.evses[0].uid.as_str().to_owned())
        })
        .filter(|e| {
            published
                .evses
                .get(e)
                .is_some_and(|(_, l)| l == start.location_id.as_str())
        })
}

/// What a command that passed the gate is about.
struct Gated {
    kind: &'static str,
    partner: PartyId,
    evse: Option<String>,
    uid: Option<String>,
    reference: String,
}

impl<J: emob_service::journal::Journal> Cpo<J> {
    /// The gate every command passes: a card of a party the caller declared, an EVSE emob
    /// publishes, a session or reservation of its own. A refusal is the OCPI result and
    /// why.
    fn gate(
        &self,
        command: &Command,
        parties: &[PartyId],
        published: &Published,
        now: time::OffsetDateTime,
    ) -> Result<Gated, (&'static str, &'static str)> {
        const NOT_ITS_CARD: (&str, &str) = ("REJECTED", "the card is not one this partner issues");
        let declared = |country: &str, party: &str| {
            party_of(country, party).filter(|issuer| parties.contains(issuer))
        };
        match command {
            Command::StartSession(start) => {
                let issuer = declared(
                    start.token.country_code.as_str(),
                    start.token.party_id.as_str(),
                )
                .ok_or(NOT_ITS_CARD)?;
                let evse = start_evse(start, published)
                    .ok_or(("REJECTED", "UNKNOWN_LOCATION: emob publishes no such EVSE"))?;
                let reference = start.authorization_reference.as_ref().map_or_else(
                    || format!("cmd-{}", now.unix_timestamp_nanos()),
                    |r| r.as_str().to_owned(),
                );
                self.own_reference(&reference, &issuer)?;
                Ok(Gated {
                    kind: "START_SESSION",
                    partner: issuer,
                    evse: Some(evse),
                    uid: Some(start.token.uid.as_str().to_owned()),
                    reference,
                })
            }
            Command::StopSession(stop) => {
                let sent = {
                    let node = self.node();
                    parties
                        .iter()
                        .find_map(|issuer| {
                            node.state().cpo.session(issuer, stop.session_id.as_str())
                        })
                        .cloned()
                };
                let sent = sent.ok_or(("UNKNOWN_SESSION", "no session of this partner's card"))?;
                Ok(Gated {
                    kind: "STOP_SESSION",
                    partner: sent.issuer,
                    evse: Some(sent.session.evse_uid.as_str().to_owned()),
                    uid: None,
                    reference: format!("stop-{}", stop.session_id.as_str()),
                })
            }
            Command::ReserveNow(hold) => {
                let issuer = declared(
                    hold.token.country_code.as_str(),
                    hold.token.party_id.as_str(),
                )
                .ok_or(NOT_ITS_CARD)?;
                let evse = hold
                    .evse_uid
                    .as_ref()
                    .map(|e| e.as_str().to_owned())
                    .filter(|e| published.evses.contains_key(e))
                    .ok_or((
                        "REJECTED",
                        "UNKNOWN_LOCATION: a reservation names one EVSE emob publishes",
                    ))?;
                self.own_reference(hold.reservation_id.as_str(), &issuer)?;
                Ok(Gated {
                    kind: "RESERVE_NOW",
                    partner: issuer,
                    evse: Some(evse),
                    uid: Some(hold.token.uid.as_str().to_owned()),
                    reference: hold.reservation_id.as_str().to_owned(),
                })
            }
            Command::CancelReservation(cancel) => {
                let held = self
                    .node()
                    .state()
                    .cpo
                    .command_of(cancel.reservation_id.as_str())
                    .cloned()
                    .filter(|h| parties.contains(&h.partner) && h.held.is_some())
                    .ok_or(("REJECTED", "no such reservation of this partner"))?;
                Ok(Gated {
                    kind: "CANCEL_RESERVATION",
                    partner: held.partner,
                    evse: held.evse,
                    uid: None,
                    reference: format!("cancel-{}", held.reference),
                })
            }
            _ => Err(("NOT_SUPPORTED", "this CPO does not support the command")),
        }
    }

    /// Refuse a reference another partner's live command already holds.
    ///
    /// Commands are folded by reference, and OCPI makes a reservation id or an
    /// authorisation reference unique only within its eMSP: a second partner reusing one
    /// would take over the first's hold.
    fn own_reference(
        &self,
        reference: &str,
        issuer: &PartyId,
    ) -> Result<(), (&'static str, &'static str)> {
        let taken = self
            .node()
            .state()
            .cpo
            .command_of(reference)
            .is_some_and(|held| &held.partner != issuer);
        if taken {
            Err(("REJECTED", "the reference is another partner's"))
        } else {
            Ok(())
        }
    }

    /// Carry a command out at the station, journal what came of it, and post
    /// the result to the partner.
    fn spawn_command(
        &self,
        command: Command,
        peer_id: String,
        station: String,
        partner: PartyId,
        reference: String,
    ) {
        let this = self.clone();
        tokio::spawn(async move {
            let response_url = command.response_url().as_str().to_owned();
            let result = this
                .carry_out(&command, &station, &partner, &reference)
                .await;
            let outcome = serde_json::to_value(result.result)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "FAILED".to_owned());
            if let Err(error) = this.inner.node.lock().map_or(Ok(()), |mut node| {
                node.note(
                    &Actor::partner(&partner),
                    Event::CommandAnswered {
                        reference: reference.clone(),
                        outcome: outcome.clone(),
                    },
                )
            }) {
                tracing::error!(%error, "a command's outcome could not be journalled");
            }
            this.post_result(&peer_id, &response_url, &result).await;
        });
    }
}

impl<J: emob_service::journal::Journal> CommandsReceiver for Cpo<J> {
    async fn command(&self, command: Command, context: RequestContext) -> Handled<CommandResponse> {
        let parties = self.admit(&context)?;
        let peer_id = context.peer.peer_id.clone();
        let refuse = |result: &str, why: &str| {
            tracing::info!(peer = %peer_id, result, why, "a command was not accepted");
            respond(result, Some(why))
        };
        if !self.within_budget(&peer_id) {
            return refuse("REJECTED", "too many commands: at most 10 a minute");
        }
        let now = time::OffsetDateTime::now_utc();
        let published = self.published();
        let gated = match self.gate(&command, &parties, &published, now) {
            Ok(gated) => gated,
            Err((result, why)) => return refuse(result, why),
        };
        let Some(station) = gated
            .evse
            .as_ref()
            .and_then(|e| published.evses.get(e))
            .map(|(station, _)| station.clone())
        else {
            return refuse("REJECTED", "the EVSE is not published");
        };
        let commanded = Commanded {
            partner: gated.partner.clone(),
            peer_id: peer_id.clone(),
            kind: gated.kind.to_owned(),
            evse: gated.evse,
            uid: gated.uid.clone(),
            reference: gated.reference.clone(),
            at: now,
            outcome: None,
            held: None,
        };
        self.node()
            .note(
                &Actor::partner(&gated.partner),
                Event::Commanded {
                    command: Personal::new(
                        format!("{}/{}", gated.partner, gated.uid.as_deref().unwrap_or("-")),
                        Box::new(commanded),
                    ),
                },
            )
            .map_err(|error| remote(3000, error.to_string()))?;
        tracing::info!(peer = %peer_id, kind = gated.kind, %station, "a command was accepted");
        self.spawn_command(command, peer_id, station, gated.partner, gated.reference);
        respond("ACCEPTED", None)
    }
}

impl<J: emob_service::journal::Journal> Cpo<J> {
    async fn carry_out(
        &self,
        command: &Command,
        station: &str,
        partner: &PartyId,
        reference: &str,
    ) -> CommandResult {
        let base = format!("{}/v1/csmsd/stations/{station}", self.inner.csmsd);
        let (url, body) = match command {
            Command::StartSession(start) => (
                format!("{base}/start"),
                json!({ "uid": start.token.uid.as_str(), "partner": partner }),
            ),
            Command::StopSession(stop) => {
                let transaction = self
                    .node()
                    .state()
                    .cpo
                    .session(partner, stop.session_id.as_str())
                    .map(|s| s.transaction.clone())
                    .unwrap_or_default();
                (
                    format!("{base}/stop"),
                    json!({ "transaction": transaction, "partner": partner }),
                )
            }
            Command::ReserveNow(hold) => {
                let minutes = (hold.expiry_date.unix_timestamp()
                    - time::OffsetDateTime::now_utc().unix_timestamp())
                .div_euclid(60)
                .clamp(5, 1440);
                (
                    format!("{base}/holds"),
                    json!({ "uid": hold.token.uid.as_str(), "minutes": minutes, "partner": partner }),
                )
            }
            Command::CancelReservation(cancel) => {
                let number = self
                    .node()
                    .state()
                    .cpo
                    .command_of(cancel.reservation_id.as_str())
                    .and_then(|held| held.held)
                    .unwrap_or_default();
                (format!("{base}/holds/{number}/release"), json!({}))
            }
            _ => return result(CommandResultType::NotSupported, "not supported"),
        };
        let answer = self
            .inner
            .http
            .post(&url)
            .bearer_auth(&self.inner.service)
            .json(&body)
            .send()
            .await;
        let Ok(answer) = answer else {
            return result(CommandResultType::Failed, "the CSMS could not be reached");
        };
        let status = answer.status();
        let said: serde_json::Value = answer.json().await.unwrap_or_default();
        if !status.is_success() {
            let why = said["reason"].as_str().unwrap_or("refused").to_owned();
            let kind = if why.contains("offline") {
                CommandResultType::EvseInoperative
            } else if why.contains("charging") {
                CommandResultType::EvseOccupied
            } else {
                CommandResultType::Rejected
            };
            return result(kind, &why);
        }
        if let Command::ReserveNow(_) = command
            && let Some(number) = said["number"].as_u64()
            && let Ok(mut node) = self.inner.node.lock()
        {
            let held = node.state().cpo.command_of(reference).cloned();
            if let Some(mut held) = held {
                held.held = Some(number);
                let _ = node.note(
                    &Actor::partner(partner),
                    Event::Commanded {
                        command: Personal::new(
                            format!("{partner}/{}", held.uid.as_deref().unwrap_or("-")),
                            Box::new(held),
                        ),
                    },
                );
            }
            return result(CommandResultType::Accepted, "held");
        }
        the_stations_word(&said)
    }

    /// POST the result to the partner's `response_url`, only where the reach-back guard
    /// admits it.
    async fn post_result(&self, peer_id: &str, response_url: &str, result: &CommandResult) {
        let client = match self.inner.reach.to(response_url).await {
            Ok(client) => client,
            Err(why) => {
                tracing::warn!(peer = %peer_id, %why, "a command result was not posted: the response_url is not reachable from here");
                return;
            }
        };
        let Some(registration) = self.registration(peer_id) else {
            return;
        };
        let key = self.node().key();
        let Ok(peer) = registration.as_client_peer(&key, &self.inner.me) else {
            return;
        };
        // The kit's typed post, never retried.
        let session = client.peer(&peer, self.inner.me.clone());
        let posted = session
            .commands()
            .post_result(&ocpi_kit::types::Url::new_lenient(response_url), result)
            .await;
        if let Err(error) = posted {
            tracing::warn!(peer = %peer_id, error = %crate::inbound::clause(&error), "a command result was not taken");
        }
    }
}

fn result(kind: CommandResultType, text: &str) -> CommandResult {
    serde_json::from_value(json!({
        "result": kind,
        "message": [{ "language": "en", "text": text }],
    }))
    .unwrap_or_else(|_| unreachable!("a command result with a message is well-formed"))
}

/// The purpose a uid is digested under: the session's reference and the
/// collision's name.
const CARD: &str = "roamd/card";

/// What `csmsd` asks: `{ uid, evse, within_ms }`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    /// The uid the station read.
    pub uid: String,
    /// The point.
    #[serde(default)]
    pub evse: Option<String>,
    /// What `csmsd` has left of its budget for this authorisation.
    pub within_ms: u64,
}

impl Ask {
    /// How long an issuer may take: `min(1.5 s, within_ms − 100 ms)`, or `None` when no
    /// time is left.
    #[must_use]
    pub fn real_time(&self) -> Option<Duration> {
        Duration::from_millis(self.within_ms)
            .checked_sub(MARGIN)
            .filter(|left| !left.is_zero())
            .map(|left| left.min(REAL_TIME))
    }
}

/// One answer in the empd contract: the card and both references only when
/// it may charge.
fn answered(
    status: &str,
    reason: &str,
    card: Option<&Token>,
    authorization: Option<String>,
    digest: impl Fn(&str) -> String,
) -> serde_json::Value {
    let card = card.filter(|_| status == "Accepted");
    json!({
        "status": status,
        "reason": reason,
        "token": card.map(|token| json!({
            "issuer": format!("{}*{}", token.country_code.as_str(), token.party_id.as_str()),
            "uid": token.uid.as_str(),
            "token_type": emob_token_type(token),
            "contract_id": token.contract_id.as_str(),
        })),
        "reference": card.map(|token| digest(token.uid.as_str())),
        "authorization_reference": authorization.filter(|_| card.is_some()),
    })
}

/// What the held card says without the issuer: its `valid` flag.
fn from_the_list(card: &HeldCard) -> (&'static str, &'static str) {
    if card.token.valid {
        ("Accepted", "the issuer's card list allows it")
    } else {
        ("Blocked", "the issuer's card list marks it invalid")
    }
}

/// Answer `csmsd` about a card `empd` never issued: the empd answer contract, with
/// `Unknown` for a card nobody holds.
pub async fn authorize<J: emob_service::journal::Journal>(
    cpo: &Cpo<J>,
    ask: &Ask,
) -> serde_json::Value {
    let started = tokio::time::Instant::now();
    let now = time::OffsetDateTime::now_utc();
    let (holders, commanded, key) = {
        let node = cpo.node();
        let held = &node.state().cpo;
        (
            held.holders(&ask.uid)
                .into_iter()
                .filter(|card| node.state().issues_here(card))
                .cloned()
                .collect::<Vec<HeldCard>>(),
            held.pre_authorised(&ask.uid, ask.evse.as_deref(), now)
                .cloned()
                .collect::<Vec<Commanded>>(),
            node.key(),
        )
    };
    let digest = |uid: &str| {
        key.digest(CARD, uid.trim().to_uppercase().as_bytes())
            .hex()
            .to_owned()
    };
    let valid: Vec<&HeldCard> = holders.iter().filter(|card| card.token.valid).collect();
    if valid.len() > 1 {
        let shared = Shared {
            card: digest(&ask.uid),
            cards: valid,
            commanded,
            deadline: ask.real_time().map(|within| started + within),
        };
        return cpo.settle(&shared, ask.evse.as_deref(), digest).await;
    }
    // A holder that marks its card invalid is no second claim on the uid.
    let card = match (valid.first(), holders.as_slice()) {
        (Some(card), _) => *card,
        (None, [card]) => card,
        (None, []) => {
            return answered(
                "Unknown",
                "no roaming partner holds this card",
                None,
                None,
                digest,
            );
        }
        (None, _) => {
            let why = "every partner that holds this uid marks it invalid";
            return answered("Blocked", why, None, None, digest);
        }
    };
    let issuer = card.issuer().map(|p| p.to_string()).unwrap_or_default();
    // Only the card's own issuer starts a charge on it: a command of anybody else settles
    // nothing.
    let own = commanded
        .into_iter()
        .find(|command| card.issuer().as_ref() == Some(&command.partner));
    let (status, reason, authorization) = if let Some(command) = own {
        (
            "Accepted",
            "the issuer started this charge by command".to_owned(),
            Some(command.reference),
        )
    } else if card.token.whitelist == WhitelistType::Always {
        let (status, reason) = from_the_list(card);
        (status, reason.to_owned(), None)
    } else if let Some(within) = ask.real_time() {
        let asked =
            tokio::time::timeout_at(started + within, cpo.ask_issuer(card, ask.evse.as_deref()));
        match asked.await {
            Ok(Ok(info)) => (
                match info.allowed {
                    AllowedType::Allowed => "Accepted",
                    AllowedType::Blocked => "Blocked",
                    AllowedType::Expired => "Expired",
                    _ => "Invalid",
                },
                format!("the issuer answered {}", info.allowed.as_str()),
                info.authorization_reference.map(|r| r.as_str().to_owned()),
            ),
            _ if card.token.whitelist == WhitelistType::Never => (
                "Invalid",
                "the issuer did not answer, and its card list allows no charge without it"
                    .to_owned(),
                None,
            ),
            _ => {
                let (status, reason) = from_the_list(card);
                (status, format!("the issuer did not answer: {reason}"), None)
            }
        }
    } else {
        (
            "Invalid",
            "no time was left to ask the issuer, so the card is refused rather than waved through"
                .to_owned(),
            None,
        )
    };
    tracing::info!(peer = %card.peer_id, %issuer, status, %reason, "partner authorisation");
    // The held card names the person, not the issuer's echo of it: its party was checked
    // when it was held.
    answered(status, &reason, Some(&card.token), authorization, digest)
}

/// A tap on a uid two or more partners hold a valid card of.
struct Shared<'a> {
    /// The uid's keyed digest: the collision's name.
    card: String,
    /// Each holder's card.
    cards: Vec<&'a HeldCard>,
    /// The live commands that pre-authorised the uid at this point.
    commanded: Vec<Commanded>,
    /// When every issuer's answer is due; `None` when no time is left.
    deadline: Option<tokio::time::Instant>,
}

impl Shared<'_> {
    /// `two partners hold this uid`, or how many do.
    fn held(&self) -> String {
        match self.cards.len() {
            2 => "two partners hold this uid".to_owned(),
            holders => format!("{holders} partners hold this uid"),
        }
    }

    fn card_of(&self, party: &PartyId) -> Option<&HeldCard> {
        self.cards
            .iter()
            .copied()
            .find(|card| card.issuer().as_ref() == Some(party))
    }

    /// The command of the one holder that started this charge; none when two holders did,
    /// which are asked like any tap.
    fn commander(&self) -> Option<&Commanded> {
        let mut by_holder = BTreeMap::new();
        for command in &self.commanded {
            if self.card_of(&command.partner).is_some() {
                by_holder.insert(&command.partner, command);
            }
        }
        match by_holder.len() {
            1 => by_holder.into_values().next(),
            _ => None,
        }
    }
}

impl<J: emob_service::journal::Journal> Cpo<J> {
    /// Settle a tap on a shared uid by asking every holder at once, under one deadline:
    /// exactly one `ALLOWED` is the card, anything else refuses. No whitelist entry is
    /// read, also for `ALWAYS`.
    async fn settle(
        &self,
        shared: &Shared<'_>,
        evse: Option<&str>,
        digest: impl Fn(&str) -> String,
    ) -> serde_json::Value {
        let held = shared.held();
        let two = shared.cards.len() == 2;
        let mut asked = Vec::new();
        let mut allowed = Vec::new();
        let mut reference = None;
        let settled: Result<PartyId, String> = if let Some(command) = shared.commander() {
            reference = Some(command.reference.clone());
            Ok(command.partner.clone())
        } else if let Some(deadline) = shared.deadline {
            let answers = self.ask_holders(&shared.cards, deadline, evse).await;
            asked = answers.iter().map(|(party, _)| party.clone()).collect();
            allowed = answers
                .iter()
                .filter(|(_, info)| info.is_some())
                .map(|(party, _)| party.clone())
                .collect();
            match emob_roam::collision::settle(
                answers.iter().map(|(party, info)| (party, info.is_some())),
            ) {
                Ok(party) => {
                    reference = answers
                        .into_iter()
                        .find(|(asked, _)| *asked == party)
                        .and_then(|(_, info)| info?.authorization_reference)
                        .map(|reference| reference.as_str().to_owned());
                    Ok(party)
                }
                Err(_) if asked.is_empty() => Err(format!(
                    "{held} and {} can be asked",
                    if two { "neither" } else { "none" }
                )),
                Err(emob_roam::collision::Unsettled::Several) => Err(format!(
                    "{held} and {} allowed it",
                    if two { "both" } else { "more than one" }
                )),
                Err(emob_roam::collision::Unsettled::Nobody) => Err(format!(
                    "{held} and {} allowed it",
                    if two { "neither" } else { "none" }
                )),
            }
        } else {
            Err(format!("{held} and no time was left to ask them"))
        };
        let commanded = settled.is_ok() && asked.is_empty();
        let (party, reason) = match settled {
            Ok(party) if commanded => (
                Some(party),
                "the issuer started this charge by command".to_owned(),
            ),
            Ok(party) => {
                let reason = format!("{held}; {party} allowed it");
                (Some(party), reason)
            }
            Err(reason) => (None, reason),
        };
        tracing::info!(card = %shared.card, ?party, %reason, "a tap on a shared uid");
        // Journalled before it is answered, so every tap that charges is in the journal.
        let noted = self.node().note(
            &Actor::service("csmsd"),
            Event::CollisionTapped {
                card: shared.card.clone(),
                asked,
                allowed,
                outcome: if party.is_some() {
                    TapOutcome::Accepted
                } else {
                    TapOutcome::Refused
                },
                party: party.clone(),
                reason: reason.clone(),
                commanded,
                at: time::OffsetDateTime::now_utc(),
            },
        );
        if let Err(error) = noted {
            return answered("Invalid", &error.to_string(), None, None, digest);
        }
        match party.as_ref().and_then(|party| shared.card_of(party)) {
            Some(card) => answered("Accepted", &reason, Some(&card.token), reference, digest),
            None => answered("Invalid", &reason, None, None, digest),
        }
    }

    /// Ask every holder with a Tokens endpoint at once: each with what it answered, when
    /// that was `ALLOWED` before the deadline. Silence, a failure and a late answer are
    /// each one `not allowed`.
    ///
    /// The question names no party `[OCPI 2.3.0 §mod_tokens]`, so a platform is asked
    /// once for all its parties that hold the uid, and its `ALLOWED` counts for the
    /// holder its answer's token names, or for nobody.
    async fn ask_holders(
        &self,
        cards: &[&HeldCard],
        deadline: tokio::time::Instant,
        evse: Option<&str>,
    ) -> Vec<(PartyId, Option<AuthorizationInfo>)> {
        // One question per platform and token type, with every holder it is for.
        let mut questions: Vec<(&HeldCard, Vec<PartyId>)> = Vec::new();
        {
            let node = self.node();
            let peers = node.state().peers();
            for card in cards {
                let askable = peers
                    .registered()
                    .any(|r| r.peer_id == card.peer_id && r.endpoint("tokens", "SENDER").is_some());
                let Some(party) = card.issuer().filter(|_| askable) else {
                    continue;
                };
                match questions.iter_mut().find(|(asked, _)| {
                    asked.peer_id == card.peer_id && asked.token.token_type == card.token.token_type
                }) {
                    Some((_, parties)) => parties.push(party),
                    None => questions.push((card, vec![party])),
                }
            }
        }
        let answers = futures_util::future::join_all(
            questions
                .iter()
                .map(|(card, _)| tokio::time::timeout_at(deadline, self.ask_issuer(card, evse))),
        )
        .await;
        let mut heard = Vec::new();
        for ((card, parties), answer) in questions.into_iter().zip(answers) {
            let peer = &card.peer_id;
            let info = match answer {
                Ok(Ok(info)) => Some(info).filter(|info| info.allowed == AllowedType::Allowed),
                Ok(Err(error)) => {
                    tracing::warn!(%peer, why = %unanswered(&error), "a holder of a shared uid did not answer");
                    None
                }
                Err(_) => {
                    tracing::warn!(%peer, why = "no answer inside the deadline", "a holder of a shared uid did not answer");
                    None
                }
            };
            let named = info.as_ref().and_then(|info| {
                party_of(
                    info.token.country_code.as_str(),
                    info.token.party_id.as_str(),
                )
            });
            if info.is_some() && !named.as_ref().is_some_and(|named| parties.contains(named)) {
                tracing::warn!(%peer, "an ALLOWED for a party that was not asked counts for nobody");
            }
            for party in parties {
                let own = info.clone().filter(|_| named.as_ref() == Some(&party));
                heard.push((party, own));
            }
        }
        heard
    }
}

/// Why a holder gave no answer, without the URL that ends in the uid.
fn unanswered(error: &OcpiError) -> String {
    match error {
        OcpiError::Remote { .. }
        | OcpiError::Unauthorized(_)
        | OcpiError::MalformedJson(_)
        | OcpiError::Status { .. }
        | OcpiError::Decode { .. }
        | OcpiError::Invalid(_) => crate::inbound::clause(error),
        _ => "the partner could not be reached".to_owned(),
    }
}

impl<J: emob_service::journal::Journal> Cpo<J> {
    async fn ask_issuer(
        &self,
        card: &HeldCard,
        evse: Option<&str>,
    ) -> Result<AuthorizationInfo, OcpiError> {
        let registration = self
            .registration(&card.peer_id)
            .ok_or_else(|| OcpiError::NotFound("the issuer is not registered".into()))?;
        let url = registration
            .endpoint("tokens", "SENDER")
            .ok_or_else(|| OcpiError::NotFound("the issuer publishes no Tokens Sender".into()))?;
        let client = self
            .inner
            .reach
            .to(url)
            .await
            .map_err(OcpiError::Transport)?;
        let key = self.node().key();
        let peer = registration
            .as_client_peer(&key, &self.inner.me)
            .map_err(|error| OcpiError::Transport(error.to_string()))?;
        let location = evse.and_then(|evse| {
            let published = self.published();
            let (_, location) = published.evses.get(evse)?.clone();
            serde_json::from_value::<LocationReferences>(json!({
                "location_id": location, "evse_uids": [evse],
            }))
            .ok()
        });
        client
            .peer(&peer, self.inner.me.clone())
            .tokens()
            .authorize(
                card.token.uid.as_str(),
                Some(card.token.token_type.clone()),
                location.as_ref(),
            )
            .await
    }
}

/// Only the station's own `Accepted` is an accepted start. An answer without its word is
/// not one, and a `Rejected`, such as for a profile the station cannot accept
/// `[OCPP 2.0.1 F01.FR.26]`, is passed on with the station's reason code.
fn the_stations_word(said: &serde_json::Value) -> CommandResult {
    match (said["status"].as_str(), said["reason_code"].as_str()) {
        (Some("Accepted"), _) => result(CommandResultType::Accepted, "accepted by the station"),
        (None, _) => result(
            CommandResultType::Failed,
            "the CSMS answered without the station's word",
        ),
        (Some(word), Some(code)) => result(
            CommandResultType::Rejected,
            &format!("the station answered {word} ({code})"),
        ),
        (Some(word), None) => result(
            CommandResultType::Rejected,
            &format!("the station answered {word}"),
        ),
    }
}
