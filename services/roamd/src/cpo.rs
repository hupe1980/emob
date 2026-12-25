//! emob as a roaming partner's CPO (spec 051): what a partner eMSP's app
//! reads of emob's stations and prices, how its cards charge here, how it sees
//! the session, and how it starts one.
//!
//! | Module | Interface | What it is built from |
//! |---|---|---|
//! | Locations | Sender, and PUT/PATCH to the partner's Receiver | `csmsd`'s public points, through the site register the national access point feed is built from |
//! | Tariffs | Sender, and PUT to the partner's Receiver | the estate's tariffs, the objects that rate the session |
//! | Tokens | Receiver, and a pull of the partner's Sender | the partner's cards, held in the journal |
//! | Sessions | Sender, and PUT to the issuer's Receiver | `de.emob.session.changed` |
//! | Commands | Receiver | `csmsd`'s remote start, stop and hold |
//!
//! A card a partner holds is answered at the tap by [`authorize`]: `ALWAYS`
//! from the held list, `ALLOWED` and `ALLOWED_OFFLINE` by the issuer in real
//! time with the held list behind it, `NEVER` by the issuer only
//! `[OCPI 2.3.0 §mod_tokens_whitelisttype_enum]`.
//!
//! A uid two partners hold is a collision (spec 064): every holder is asked
//! at once, and the tap is the card of the one that allowed it. No list is
//! read, and nobody charges on a guess.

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

use crate::node::{Event, Node};
use crate::reach::ReachBack;

/// The most commands one partner may send in a minute (SR-394).
pub const COMMANDS_PER_MINUTE: u32 = 10;
/// How long a command's pre-authorisation lets its card start at its EVSE.
pub const PRE_AUTHORISED: time::Duration = time::Duration::minutes(5);
/// The longest a real-time authorisation at the issuer may take (SR-392).
pub const REAL_TIME: Duration = Duration::from_millis(1500);
/// What `csmsd` needs of its own budget to read the answer (SR-449).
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

/// A uid two or more partners hold a valid card of (SR-450).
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
            },
        );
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

/// What a partner reads of emob: Locations and Tariffs, and what could not be
/// published with the reason (spec 051).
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
    /// When `csmsd`'s points were last read.
    pub fetched: Option<time::OffsetDateTime>,
}

/// One thing left out of what partners read.
#[derive(Debug, Clone, Serialize)]
pub struct Excluded {
    /// A Location or a Tariff, by id.
    pub what: String,
    /// Why, naming the field.
    pub reason: String,
}

/// Build what partners read from `csmsd`'s public points and the estate's
/// tariffs, as they stand `now` — what does not cross is left out with its
/// reason, never truncated (constitution VIII).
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

/// One object owed to a partner: the latest state wins.
#[derive(Debug, Clone)]
pub enum Push {
    /// A whole Location.
    Location(Box<Location>),
    /// An EVSE's status.
    Status {
        /// Its Location.
        location: String,
        /// The EVSE.
        evse: String,
        /// Its status.
        status: Status,
        /// When it changed.
        at: time::OffsetDateTime,
    },
    /// A Tariff.
    Tariff(Box<Tariff>),
    /// A session, to its issuer.
    Session(Box<Session>),
}

impl Push {
    fn key(&self) -> String {
        match self {
            Self::Location(location) => format!("location/{}", location.id.as_str()),
            Self::Status { evse, .. } => format!("status/{evse}"),
            Self::Tariff(tariff) => format!("tariff/{}", tariff.id.as_str()),
            Self::Session(session) => format!("session/{}", session.id.as_str()),
        }
    }
}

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
    client: OcpiClient,
    reach: ReachBack,
    budget: Mutex<BTreeMap<String, (Instant, u32)>>,
    queue: Mutex<BTreeMap<String, BTreeMap<String, Push>>>,
    pushed: Mutex<BTreeMap<String, Pushed>>,
    welcomed: Mutex<std::collections::BTreeSet<String>>,
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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
    /// The OCPI client could not be built, or the operator is not a party.
    pub fn new(
        node: &Arc<Mutex<Node<J>>>,
        estate: &crate::daemon::Estate,
        service: &emob_service::Secret,
        config: &ocpi_kit::client::ClientConfig,
        reach: &ReachBack,
    ) -> anyhow::Result<Self> {
        Self::reaching(
            Arc::clone(node),
            estate.parties.operator.clone(),
            &estate.services.csmsd,
            service.expose().to_owned(),
            config.clone(),
            reach.clone(),
        )
    }

    /// The CPO side over `node`, publishing as `operator`, reaching `csmsd`
    /// at its address with `service`.
    ///
    /// # Errors
    ///
    /// The OCPI client could not be built, or the operator is not a party.
    pub fn reaching(
        node: Arc<Mutex<Node<J>>>,
        operator: PartyId,
        csmsd: &str,
        service: String,
        config: ocpi_kit::client::ClientConfig,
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
                client: OcpiClient::with_config(config)
                    .map_err(|error| anyhow::anyhow!("the OCPI client: {error}"))?,
                reach,
                budget: Mutex::new(BTreeMap::new()),
                queue: Mutex::new(BTreeMap::new()),
                pushed: Mutex::new(BTreeMap::new()),
                welcomed: Mutex::new(std::collections::BTreeSet::new()),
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
        for (peer, queue) in lock(&self.inner.queue).iter() {
            pushed.entry(peer.clone()).or_default().waiting = queue.len();
        }
        pushed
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
        let points = self.points().await?;
        let now = time::OffsetDateTime::now_utc();
        let fresh = publish(&self.inner.operator, parties, &points, tariffs, now);
        let before = self.published();
        let mut pushes = Vec::new();
        for (id, location) in &fresh.locations {
            if before.locations.get(id) != Some(location) {
                pushes.push(Push::Location(Box::new(location.clone())));
            }
        }
        for (id, tariff) in &fresh.tariffs {
            if before.tariffs.get(id) != Some(tariff) {
                pushes.push(Push::Tariff(Box::new(tariff.clone())));
            }
        }
        *self
            .inner
            .published
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = fresh;
        if before.fetched.is_some() {
            for push in pushes {
                self.queue_to_all(&push);
            }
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
        self.node()
            .state()
            .peers()
            .registered()
            .filter(|r| {
                r.roles
                    .iter()
                    .any(|(_, role)| *role == emob_core::Role::Emsp)
            })
            .filter(|r| r.endpoint(module, "RECEIVER").is_some())
            .map(|r| r.peer_id.clone())
            .collect()
    }

    fn queue_to(&self, peer: &str, push: Push) {
        lock(&self.inner.queue)
            .entry(peer.to_owned())
            .or_default()
            .insert(push.key(), push);
    }

    fn queue_to_all(&self, push: &Push) {
        let module = match push {
            Push::Location(_) | Push::Status { .. } => "locations",
            Push::Tariff(_) => "tariffs",
            Push::Session(_) => "sessions",
        };
        for peer in self.receivers(module) {
            self.queue_to(&peer, push.clone());
        }
    }

    /// The minute's work: read `csmsd`'s points again, push everything to a
    /// partner that registered since, and read each partner's cards that are
    /// due (FR-004).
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
            let registered: Vec<String> = node
                .state()
                .peers()
                .registered()
                .filter(|r| {
                    r.roles
                        .iter()
                        .any(|(_, role)| *role == emob_core::Role::Emsp)
                })
                .map(|r| r.peer_id.clone())
                .collect();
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
        self.pull_cards().await;
    }

    /// A partner just registered: everything it may read, pushed once.
    pub fn welcome(&self, peer_id: &str) {
        let published = self.published();
        for location in published.locations.into_values() {
            self.queue_to(peer_id, Push::Location(Box::new(location)));
        }
        for tariff in published.tariffs.into_values() {
            self.queue_to(peer_id, Push::Tariff(Box::new(tariff)));
        }
    }

    /// A point changed: its EVSE's status, to every partner (spec 051).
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
            let Some((_, location_id)) = published.evses.get(&evse).cloned() else {
                return;
            };
            if let Some(location) = published.locations.get_mut(&location_id) {
                for held in &mut location.evses {
                    if held.uid.as_str() == evse {
                        held.status = status.clone();
                        held.last_updated = changed.at.into();
                    }
                }
                location.last_updated = changed.at.into();
            }
            location_id
        };
        self.queue_to_all(&Push::Status {
            location,
            evse,
            status,
            at: changed.at,
        });
    }

    /// A partner card's session changed: journal it and send it to the issuer
    /// (SR-395).
    ///
    /// # Errors
    ///
    /// The session names no issuer this node peers with, or the journal
    /// refused it.
    pub fn session_changed(&self, changed: &emob_events::session::Changed) -> anyhow::Result<()> {
        let issuer = changed.card.issuer.clone();
        let location = changed.location.clone();
        let (peer_id, auth_method) = {
            let node = self.node();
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
                .map(|sent| sent.session.auth_method.as_str().to_owned());
            // A shared uid is settled by asking, whatever its list says.
            let shared = held.valid_holders(&changed.card.uid).len() > 1;
            let method = if let Some(told) = told {
                told
            } else if commanded {
                "COMMAND".to_owned()
            } else if !shared && card.is_some_and(|c| c.token.whitelist == WhitelistType::Always) {
                "WHITELIST".to_owned()
            } else {
                "AUTH_REQUEST".to_owned()
            };
            let peer = node
                .state()
                .peers()
                .registered()
                .find(|r| r.roles.contains(&(issuer.clone(), emob_core::Role::Emsp)))
                .map(|r| r.peer_id.clone())
                .ok_or_else(|| anyhow::anyhow!("no registered partner issues {issuer}'s cards"))?;
            (peer, method)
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
        }))?;
        self.node().note(
            &Actor::station(&changed.station).unwrap_or(Actor::Timer),
            Event::SessionSent {
                issuer: issuer.clone(),
                station,
                transaction,
                session: Personal::new(
                    format!("{issuer}/{}", changed.card.uid),
                    Box::new(session.clone()),
                ),
            },
        )?;
        self.queue_to(&peer_id, Push::Session(Box::new(session)));
        Ok(())
    }

    /// Send every queued push once; what fails stays queued, latest state
    /// first.
    pub async fn drain(&self) {
        let queued: Vec<(String, Vec<Push>)> = lock(&self.inner.queue)
            .iter()
            .map(|(peer, pushes)| (peer.clone(), pushes.values().cloned().collect()))
            .collect();
        for (peer_id, pushes) in queued {
            let Some(registration) = self
                .node()
                .state()
                .peers()
                .registered()
                .find(|r| r.peer_id == peer_id)
                .cloned()
            else {
                lock(&self.inner.queue).remove(&peer_id);
                continue;
            };
            let key = self.node().key();
            let peer = match registration.as_client_peer(&key, &self.inner.me) {
                Ok(peer) => peer,
                Err(error) => {
                    self.failed(&peer_id, error.to_string());
                    continue;
                }
            };
            for push in pushes {
                let target = match &push {
                    Push::Session(_) => "sessions",
                    Push::Tariff(_) => "tariffs",
                    _ => "locations",
                };
                let Some(url) = registration.endpoint(target, "RECEIVER") else {
                    lock(&self.inner.queue)
                        .entry(peer_id.clone())
                        .or_default()
                        .remove(&push.key());
                    continue;
                };
                if let Err(why) = self.inner.reach.admit(url).await {
                    self.failed(&peer_id, why);
                    continue;
                }
                let session = self.inner.client.peer(&peer, self.inner.me.clone());
                let owner = self.inner.me.clone();
                let sent = match &push {
                    Push::Location(location) => {
                        session
                            .locations_receiver()
                            .put_location(&owner, location)
                            .await
                    }
                    Push::Status {
                        location,
                        evse,
                        status,
                        at,
                    } => {
                        let patch: Patch<Evse> = match serde_json::from_value(json!({
                            "status": status,
                            "last_updated": rfc3339(*at),
                        })) {
                            Ok(patch) => patch,
                            Err(error) => {
                                self.failed(&peer_id, error.to_string());
                                continue;
                            }
                        };
                        session
                            .locations_receiver()
                            .patch(&owner, location, Some(evse), None, &patch)
                            .await
                    }
                    Push::Tariff(tariff) => {
                        session.tariffs_receiver().put_tariff(&owner, tariff).await
                    }
                    Push::Session(sent) => self.push_session(&session, sent).await,
                };
                match sent {
                    Ok(()) => {
                        let mut queue = lock(&self.inner.queue);
                        if let Some(pending) = queue.get_mut(&peer_id) {
                            // Only if nothing newer replaced it meanwhile.
                            if pending
                                .get(&push.key())
                                .is_some_and(|held| same(held, &push))
                            {
                                pending.remove(&push.key());
                            }
                        }
                        lock(&self.inner.pushed)
                            .entry(peer_id.clone())
                            .or_default()
                            .ok_at = Some(time::OffsetDateTime::now_utc());
                    }
                    Err(error) => self.failed(&peer_id, crate::inbound::clause(&error)),
                }
            }
        }
    }

    fn failed(&self, peer_id: &str, why: String) {
        tracing::warn!(peer = %peer_id, %why, "a push to a partner failed; it stays queued");
        let mut pushed = lock(&self.inner.pushed);
        let entry = pushed.entry(peer_id.to_owned()).or_default();
        entry.failed = Some(why);
        entry.failed_at = Some(time::OffsetDateTime::now_utc());
    }

    /// Read the card list of every registered eMSP partner never read or last
    /// read an hour ago, since that pull (`date_from`), and hold what changed
    /// (FR-004).
    pub async fn pull_cards(&self) {
        let now = time::OffsetDateTime::now_utc();
        let partners: Vec<crate::peering::Registration> = {
            let node = self.node();
            node.state()
                .peers()
                .registered()
                .filter(|r| {
                    r.roles
                        .iter()
                        .any(|(_, role)| *role == emob_core::Role::Emsp)
                })
                .filter(|r| r.endpoint("tokens", "SENDER").is_some())
                .filter(|r| {
                    node.state()
                        .cpo
                        .pulled
                        .get(&r.peer_id)
                        .is_none_or(|at| now - *at >= time::Duration::hours(1))
                })
                .cloned()
                .collect()
        };
        for registration in partners {
            let started = time::OffsetDateTime::now_utc();
            if let Err(why) = self.pull_from(&registration, started).await {
                tracing::warn!(peer = %registration.peer_id, %why, "a partner's cards could not be read");
                self.failed(&registration.peer_id, format!("card list: {why}"));
            }
        }
    }

    async fn pull_from(
        &self,
        registration: &crate::peering::Registration,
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
        if let Some(url) = registration.endpoint("tokens", "SENDER") {
            self.inner
                .reach
                .admit(url)
                .await
                .map_err(anyhow::Error::msg)?;
        }
        let peer = registration.as_client_peer(&self.node().key(), &self.inner.me)?;
        let session = self.inner.client.peer(&peer, self.inner.me.clone());
        let query = PageQuery {
            date_from: since.and_then(|at| {
                ocpi_kit::types::DateTime::from_unix_timestamp(at.unix_timestamp()).ok()
            }),
            ..PageQuery::default()
        };
        // The partner's words are not repeated in the log or on the desk: a
        // body can echo the token it was sent (SR-151).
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

    /// Hold a partner's card, and journal the collision it raises or ends:
    /// a uid is shared while two partners hold a valid card of it (SR-450).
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

fn same(a: &Push, b: &Push) -> bool {
    match (a, b) {
        (Push::Location(x), Push::Location(y)) => x == y,
        (Push::Tariff(x), Push::Tariff(y)) => x == y,
        (Push::Session(x), Push::Session(y)) => {
            x.last_updated.unix_timestamp() == y.last_updated.unix_timestamp()
                && x.status == y.status
        }
        (Push::Status { at: x, .. }, Push::Status { at: y, .. }) => x == y,
        _ => false,
    }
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
        // The card's own party, the URL's and a declared eMSP must all be one
        // (SR-390): a partner pushes only cards it issues.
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
        // patch renaming the uid would overwrite another card (N72).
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
    /// The gate every command passes (SR-394): a card of a party the caller
    /// declared, an EVSE emob publishes, a session or reservation of its own.
    /// A refusal is the OCPI result and why.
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

    /// Refuse a reference another partner's live command already holds (N72).
    ///
    /// Commands are folded by reference, and OCPI makes a reservation id or an
    /// authorisation reference unique only within its eMSP: a second partner
    /// reusing one would take over the first's hold — its cancellation, its
    /// reservation number, its pre-authorised card.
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

    /// POST the result to the partner's `response_url`, only where the
    /// reach-back guard admits it (SR-393).
    async fn post_result(&self, peer_id: &str, response_url: &str, result: &CommandResult) {
        if let Err(why) = self.inner.reach.admit(response_url).await {
            tracing::warn!(peer = %peer_id, %why, "a command result was not posted: the response_url is not reachable from here");
            return;
        }
        let Some(registration) = self
            .node()
            .state()
            .peers()
            .registered()
            .find(|r| r.peer_id == peer_id)
            .cloned()
        else {
            return;
        };
        let key = self.node().key();
        let Ok(peer) = registration.as_client_peer(&key, &self.inner.me) else {
            return;
        };
        // The kit's typed post: through the client's URL policy and egress
        // guard as well as this node's reach-back guard, and never retried.
        let session = self.inner.client.peer(&peer, self.inner.me.clone());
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
    /// How long an issuer may take: `min(1.5 s, within_ms − 100 ms)`, or
    /// `None` when no time is left (SR-449).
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

/// Answer `csmsd` about a card `empd` never issued (FR-005, SR-391, SR-392):
/// the empd answer contract, with `Unknown` for a card nobody holds.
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
    // Only the card's own issuer starts a charge on it: a command of anybody
    // else settles nothing (SR-448).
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
    // The held card names the person, not the issuer's echo of it: its
    // party was checked when it was held (SR-390).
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

    /// The command of the one holder that started this charge; none when two
    /// holders did, which are asked like any tap (SR-448).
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
    /// Settle a tap on a shared uid by asking every holder at once, under one
    /// deadline: exactly one `ALLOWED` is the card, anything else refuses. No
    /// whitelist entry is read, also for `ALWAYS` (SR-447 to SR-450).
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
        // Journalled before it is answered: a tap that charges and is not in
        // the journal is one nobody can account for (SR-450).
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

    /// Ask every holder with a Tokens endpoint at once: each with what it
    /// answered, when that was `ALLOWED` before the deadline. Silence, a
    /// failure and a late answer are each one `not allowed` (SR-449).
    ///
    /// The question names no party `[OCPI 2.3.0 §mod_tokens]`, so a platform
    /// is asked once for all its parties that hold the uid, and its `ALLOWED`
    /// counts for the holder its answer's token names, or for nobody.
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
            .node()
            .state()
            .peers()
            .registered()
            .find(|r| r.peer_id == card.peer_id)
            .cloned()
            .ok_or_else(|| OcpiError::NotFound("the issuer is not registered".into()))?;
        if let Some(url) = registration.endpoint("tokens", "SENDER") {
            self.inner
                .reach
                .admit(url)
                .await
                .map_err(OcpiError::Transport)?;
        }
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
        self.inner
            .client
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

/// Only the station's own `Accepted` is an accepted start. An answer without its
/// word is not one (refuse rather than guess), and a `Rejected` — a profile the
/// station cannot accept among them `[OCPP 2.0.1 F01.FR.26]` — is passed on with
/// the reason code the station gave.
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
