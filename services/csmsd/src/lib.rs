//! The CSMS: what a charging station connects to.
//!
//! # Two questions about the same traffic
//!
//! - Did the traffic arrive? A transaction in the journal keeps the `seqNo`s it has seen, so
//!   gaps and retries are recognised, also after a restart.
//! - What may be billed? The signed OCMF register, in exact decimal, through `emob-ocpp`,
//!   `emob-eichrecht` and `emob-cdr`. [`emob_ocpp::TransactionEvent`] has no field for a float.
//!
//! # What is here
//!
//! Sockets, routing and bookkeeping. The rules that read OCPP (where 1.6 puts the signed data,
//! what a `chargingState` means, when a reading is clock-aligned) are in `emob-ocpp`.
//!
//! OCPP 1.6 assigns a transaction id in the response to `StartTransaction`, so the CSMS
//! allocates it here, and every later message carries it. In 2.x the station allocates it.

#![forbid(unsafe_code)]
use core::future::Future;
use emob_events::envelope::CloudEvent;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use emob_cdr::{Acceptance, Cdr, CdrBuilder, CdrLedger, EvidenceRef};
use emob_core::{Direction, PartyId};
use emob_eichrecht::{Evidence, KeyRegistry};
use emob_events::cdr::RetailAuthorization;
use emob_ocpp::{Transaction, TransactionEvent};
use emob_service::Actor;
use emob_service::journal::{Folded, Journal, JournalError};
use ocpp_kit::csms::events::{Observed, WarningKind, observe_v16, observe_v21, observe_v201};
use ocpp_kit::engine::IncomingRequest;
use ocpp_kit::rpc::CallError;
use ocpp_kit::transport::{BoxFuture, Ctx, Handler};
use ocpp_kit::types::{DateTime, Identity};
use ocpp_kit::{RawValue, Version, v1_6, v2_0_1, v2_1};
use tracing::Instrument as _;

pub mod agent;
pub mod authorize;
pub mod carrier;
pub mod certificates;
pub mod daemon;
pub mod display;
pub mod edge;
pub mod estate;
pub mod feed_back;
mod investigation;
pub mod journal;
pub mod ocsp;
pub mod outbox;
pub mod pnc;
pub mod price;
pub mod provider_price;
pub mod queue;
pub mod quota;
pub mod read;
pub mod receipt;
pub mod registry;
pub mod reliability;
pub mod remote;
pub mod reservation;
mod roaming;
pub mod site;
pub mod station;

pub use authorize::{Answer, Authorize, Status};
pub use journal::{Delivery, DeliveryState, Event, Key, Open, Presented, State, Target};
pub use registry::ChargePoint;
pub use roaming::AGENTD_TAKES;

/// What became of one transaction.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// A CDR was built and the ledger accepted it.
    Settled {
        /// Which record.
        key: String,
        /// How much it billed.
        energy: String,
        /// How many duplicate records the transport delivered on the way. A retry is normal in
        /// OCPP; a high number points to a bad link.
        retries: usize,
        /// `seqNo`s the station never delivered, as inclusive ranges; empty on a complete
        /// transaction.
        ///
        /// The record still settles: its energy is the signed register's, and a lost signed value
        /// would have broken the chain's own pagination. The transaction's shape has a hole, and
        /// the occupancy fee per minute is read off that shape `[AFIR Art. 5(4)]`, which matters
        /// when a driver disputes it.
        gap: Vec<[i32; 2]>,
    },
    /// The transaction reached no billable record, and why. Every kilowatt-hour a meter moved
    /// either settles or is refused with a reason.
    Refused {
        /// Which station.
        identity: String,
        /// Which transaction.
        transaction: String,
        /// What the chain said, in the order it said it.
        reasons: Vec<String>,
        /// The evidence chain's findings, typed and cited. Empty when the refusal came from
        /// elsewhere, such as a tariff the point may not offer, a transaction without an id, or a
        /// ledger conflict.
        findings: Vec<emob_eichrecht::Finding>,
    },
    /// The ledger already held this record, so nothing changed and nothing is billed twice.
    ///
    /// Separate from [`Self::Settled`], which would count the money twice, and from a refusal,
    /// because the session did settle. This is what a retry on a flaky link looks like.
    AlreadySettled {
        /// Which record.
        key: String,
        /// What it billed, when it was first accepted.
        energy: String,
    },
    /// A station is signing with a key it was not provisioned with.
    ///
    /// The chain refuses the session against the registry anyway. It is reported separately because
    /// its fix is another: a meter was swapped and the registry was not told, and until it is, no
    /// session of this station can be billed.
    KeyMismatch {
        /// Which station.
        identity: String,
        /// What it claims to sign with.
        claimed: String,
    },
    /// A billable event arrived for a transaction that had already ended.
    ///
    /// It opens no second transaction. It is reported, because the signed value it carries is not
    /// on the record that settled: a station that keeps sending after its own `Ended` is billed
    /// short, and the fix is at the station.
    AfterTheEnd {
        /// Which station.
        identity: String,
        /// Which transaction.
        transaction: String,
    },
    /// A station sent a public key beside its signed value and the key does not decode.
    ///
    /// Billing goes on: the key that decides comes from the registry, out of band
    /// `[OCMF §Relation of Serial Numbers]`. It is reported because the claimed key cannot be
    /// compared with the registry, so a swapped meter would go unnoticed.
    UnreadableClaimedKey {
        /// Which station.
        identity: String,
        /// What made it unreadable.
        detail: String,
    },
}

/// The `data` of a `de.emob.cdr.issued` event, as `billd`, `roamd` and every
/// subscriber read it (`specs/archive/001-the-estate-runs/contracts/delivery.md`).
#[derive(Debug, serde::Serialize)]
pub struct CdrDelivery<'a> {
    /// The record, whole — the same value both receivers see.
    pub cdr: &'a Cdr,
    /// Whom it bills.
    pub token: &'a Presented,
    /// What the driver is owed for it, where the record is energy the car fed
    /// back. A record without one is a draw.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feed_back: Option<&'a emob_cdr::FeedBackCredit>,
    /// The signed OCMF records it rests on, as the station sent them.
    pub signed: Vec<String>,
    /// Present only on the private billing delivery for a native agreement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retail: Option<&'a RetailAuthorization>,
    /// The station that ran it.
    pub station: &'a str,
    /// The point and its place, from the registry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub point: Option<CdrPoint>,
}

/// What a CDR's location is built from.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CdrPoint {
    /// The EVSE id.
    pub evse: emob_core::EvseId,
    /// The connector.
    pub connector: emob_core::ConnectorType,
    /// Rated power, kW.
    pub rated_power_kw: rust_decimal::Decimal,
    /// The place.
    pub location: emob_service::estate::Location,
}

impl CdrPoint {
    /// The point of a station as it was registered.
    #[must_use]
    pub fn of(station: &emob_service::estate::Station) -> Self {
        Self {
            evse: station.evse.clone(),
            connector: station.connector,
            rated_power_kw: station.rated_power_kw,
            location: station.location.clone(),
        }
    }
}

/// The heartbeat interval every `BootNotificationResponse` hands a station, in seconds.
pub const HEARTBEAT_SECS: i32 = 300;

/// How long a station may be silent before it counts as offline: two
/// heartbeats, so one that comes a second late does not.
pub const OFFLINE_AFTER: time::Duration = time::Duration::seconds(2 * HEARTBEAT_SECS as i64);

/// How long a charge the station left open may still end after it started the
/// next one.
const SUPERSEDED_FOR: time::Duration = time::Duration::days(1);

/// The CSMS.
pub struct Csmsd<J: Journal> {
    public_plans: provider_price::PlansByPoint,
    /// Partner CPOs' points a plan is offered at, by EVSE id.
    external_points: std::collections::BTreeMap<String, emob_service::estate::ExternalPoint>,
    party: PartyId,
    registry: KeyRegistry,
    authority: Arc<dyn Authorize>,
    /// Everything else, folded from the journal.
    pub(crate) folded: Mutex<Folded<State, Event, J>>,
    /// When each station was last heard from, for the link. Only the *transitions* are journalled
    /// (`Online`, `Offline`), not each heartbeat.
    presence: Mutex<std::collections::BTreeMap<String, time::OffsetDateTime>>,
    /// When this process started; nothing heard before it is known.
    started: time::OffsetDateTime,
    /// Earliest trusted connector source time in the configured publication clock domain.
    publication_since: time::OffsetDateTime,
    /// The key receipts are minted under. `None` is a CSMS that
    /// issues none — a test that does not look at them; the daemon always
    /// sets one.
    receipts: Option<receipt::Receipts>,
    /// The Plug & Charge pools whose contracts this CSMS accepts.
    pools: emob_pnc::PoolRegistry,
    responders: ocsp::Responders,
    /// The stations that show their receipt link, and the CSMS that reaches
    /// them. Set once the CSMS is built, after this value is.
    handle: std::sync::OnceLock<ocpp_kit::transport::CsmsHandle>,
    /// Stations a reservation is being asked of now.
    reserving: Mutex<std::collections::BTreeSet<String>>,
    /// Where `at` on the facts that end an attempt comes from.
    clock: emob_service::Clock,
    /// The `[[subscribers]]` that take `de.emob.cdr.issued`, by name.
    subscribers: Vec<String>,
    /// What every record is emitted as: this deployment's `csmsd`.
    emitter: emob_service::cloudevent::Emitter,
    /// The estate's tariffs, which a registered station names.
    tariffs: std::collections::BTreeMap<String, emob_tariff::TariffHistory>,
    /// The provider `empd` runs: a card it did not issue is a roaming
    /// partner's, and its sessions are announced. `None` announces
    /// none.
    provider: Option<PartyId>,
    /// `[[subscribers]]` by name, with the types they take, for the live
    /// updates beside `roamd`.
    announcing: Vec<(String, Vec<String>)>,
    /// The announcements the THG-Quote is calculated with.
    quota: quota::Terms,
    /// Whether the estate runs emob's agents, who are told as well.
    agents_told: bool,
    /// The status last announced per station.
    statuses: Mutex<std::collections::BTreeMap<String, (String, Option<String>)>>,
    /// When each partner session was last announced.
    paced: Mutex<std::collections::BTreeMap<Key, time::OffsetDateTime>>,
    /// The CA stations' certificate requests are signed with.
    station_ca: Option<certificates::StationCa>,
    /// The grid operator's feeders and the stations on each.
    feeders: Vec<(emob_smart::Feeder, std::collections::BTreeSet<String>)>,
    /// The § 14a sites this CSMS sends limits for.
    pub(crate) sites: site::Sites,
    /// The sites where cars may feed energy back.
    pub(crate) feed_back: feed_back::Sites,
}

impl<J: Journal> core::fmt::Debug for Csmsd<J> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Csmsd")
            .field("party", &self.party)
            .finish_non_exhaustive()
    }
}

impl<J: Journal> Csmsd<J> {
    /// A CSMS whose state is what `journal` says it is. Each attempt is counted on its day in
    /// `zone`, the estate's `[desk] time_zone`.
    ///
    /// # Errors
    ///
    /// [`JournalError`] when the journal does not chain or holds a fact this build cannot read.
    pub fn open(
        party: PartyId,
        registry: KeyRegistry,
        authority: Arc<dyn Authorize>,
        journal: J,
        zone: emob_core::TimeZone,
        emitter: emob_service::cloudevent::Emitter,
    ) -> Result<Self, JournalError> {
        let started = time::OffsetDateTime::now_utc();
        Ok(Self {
            emitter,
            party,
            registry,
            authority,
            folded: Mutex::new(Folded::open(State::new(zone), journal, journal::apply)?),
            presence: Mutex::new(std::collections::BTreeMap::new()),
            started,
            publication_since: started,
            receipts: None,
            pools: emob_pnc::PoolRegistry::new(),
            responders: ocsp::Responders::default(),
            handle: std::sync::OnceLock::new(),
            reserving: Mutex::new(std::collections::BTreeSet::new()),
            clock: emob_service::system_clock(),
            subscribers: Vec::new(),
            public_plans: std::collections::BTreeMap::new(),
            external_points: std::collections::BTreeMap::new(),
            tariffs: std::collections::BTreeMap::new(),
            feeders: Vec::new(),
            sites: site::Sites::default(),
            feed_back: feed_back::Sites::default(),
            station_ca: None,
            provider: None,
            announcing: Vec::new(),
            quota: quota::Terms::default(),
            agents_told: false,
            statuses: Mutex::new(std::collections::BTreeMap::new()),
            paced: Mutex::new(std::collections::BTreeMap::new()),
        })
    }

    /// Announce partner sessions and point status: `provider` is
    /// the party whose cards stay here, and `subscribers` names each
    /// `[[subscribers]]` entry with the type patterns it takes.
    #[must_use]
    pub fn roaming(mut self, provider: PartyId, subscribers: Vec<(String, Vec<String>)>) -> Self {
        self.provider = Some(provider);
        self.announcing = subscribers;
        self
    }

    /// Calculate the THG-Quote with `terms`.
    #[must_use]
    pub fn claiming(mut self, terms: quota::Terms) -> Self {
        self.quota = terms;
        self
    }

    /// Tell `agentd` of a point that changed and a session that was refused.
    #[must_use]
    pub const fn telling_agentd(mut self, told: bool) -> Self {
        self.agents_told = told;
        self
    }

    /// Owe every record issued from now on to these subscribers as well.
    #[must_use]
    pub fn delivering_to(mut self, subscribers: Vec<String>) -> Self {
        self.subscribers = subscribers;
        self
    }

    /// Date the facts it decides by `clock` rather than the wall clock — a
    /// simulated estate's, so its "today" is the page's.
    #[must_use]
    pub fn with_clock(mut self, clock: emob_service::Clock) -> Self {
        self.started = clock();
        self.publication_since = self.started;
        self.clock = clock;
        self
    }

    /// Now, by this CSMS's clock.
    #[must_use]
    pub fn now(&self) -> time::OffsetDateTime {
        (self.clock)()
    }

    /// Issue a receipt for every transaction that settles or is refused at
    /// settlement, under `receipts`.
    #[must_use]
    pub fn issuing_receipts(mut self, receipts: receipt::Receipts) -> Self {
        self.receipts = Some(receipts);
        self
    }

    /// Accept Plug & Charge contracts that reach a root one of `pools`
    /// publishes `[V2G2-925]`. Without it, a forwarded contract
    /// certificate is refused, and the reason says that no pool is configured.
    #[must_use]
    pub fn trusting(mut self, pools: emob_pnc::PoolRegistry) -> Self {
        self.pools = pools;
        self
    }

    /// Sign stations' certificate requests with `ca`.
    #[must_use]
    pub fn signing_for_stations(mut self, ca: Option<certificates::StationCa>) -> Self {
        self.station_ca = ca;
        self
    }

    /// Answer a station's `SignCertificate`: whether its request is signed. A
    /// signed certificate is journalled, then sent once this answer is out.
    fn sign_certificate(
        &self,
        by: &Actor,
        identity: &Identity,
        action: &str,
        csr: &str,
        reply: certificates::Reply,
    ) -> Result<bool, CallError> {
        let Some(ca) = &self.station_ca else {
            return Err(CallError::not_supported(action));
        };
        let known = self.known(identity.as_str()).unwrap_or_default();
        let now = self.now();
        let today = known
            .signed
            .iter()
            .filter(|(at, _)| now - *at < time::Duration::days(1))
            .count();
        let serial = known
            .identity
            .as_ref()
            .and_then(|(said, _)| said.serial.as_deref());
        // A certificate is valid in real time, whatever clock prices a charge.
        let signed = if today < certificates::PER_DAY {
            ca.sign(
                identity.as_str(),
                serial,
                csr,
                emob_service::system_clock()(),
            )
        } else {
            Err(format!(
                "{today} certificates were signed for it within a day"
            ))
        };
        let signed = match signed {
            Ok(signed) => signed,
            Err(why) => {
                tracing::warn!(station = %identity, "a certificate request was refused: {why}");
                self.reported(
                    by,
                    identity,
                    station::security("CertificateRequestRefused", Some(&why)),
                )?;
                return Ok(false);
            }
        };
        self.record(
            by,
            Event::CertificateSigned {
                station: identity.to_string(),
                certificate: signed.certificate,
                at: now,
            },
        )?;
        let session = self
            .handle
            .get()
            .and_then(|handle| handle.session(identity));
        if let Some(session) = session {
            let station = identity.clone();
            tokio::spawn(async move {
                // After the `SignCertificateResponse`.
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
                let status = certificates::send(&session, reply, signed.chain).await;
                tracing::info!(%station, ?status, "sent a signed certificate");
            });
        }
        Ok(true)
    }

    /// Ask a connected station to request a new certificate; its word, or
    /// `None` when it is not connected.
    pub async fn ask_for_certificate_request(
        &self,
        station: &emob_service::estate::Station,
    ) -> Option<Result<String, String>> {
        let session = self
            .handle
            .get()?
            .session(&Identity::new(&station.identity).ok()?)?;
        Some(certificates::ask(&session, station.ocpp).await)
    }

    /// Whether this CSMS signs station certificates.
    #[must_use]
    pub const fn signs_certificates(&self) -> bool {
        self.station_ca.is_some()
    }

    /// Relay a station's `GetCertificateStatus` to `responders`, and to no
    /// other. Without it, the request is answered `Failed`.
    #[must_use]
    pub fn relaying_ocsp(mut self, responders: ocsp::Responders) -> Self {
        self.responders = responders;
        self
    }

    /// The OCSP response a station asked for, base64, at most `max_len`
    /// characters.
    async fn certificate_status(
        &self,
        identity: &Identity,
        request: ocsp::Request<'_>,
        max_len: usize,
    ) -> Result<String, ocsp::Failure> {
        let responder = request.responder;
        let serial = request.serial;
        let outcome = async {
            let responder = self.responders.allowed(responder)?;
            let id = request.cert_id()?;
            self.responders.ask(responder, &id, max_len).await
        }
        .await;
        match &outcome {
            Ok(_) => tracing::info!(station = %identity, responder, serial, "ocsp relayed"),
            Err(failure) => tracing::warn!(
                station = %identity,
                responder,
                code = failure.code,
                reason = %failure.reason,
                "ocsp not relayed"
            ),
        }
        outcome
    }

    /// Reach the connected stations through `handle`: to show a receipt, start a
    /// charge, or end the session of a station whose credential changed. A
    /// second call is ignored.
    pub fn reaching(&self, handle: ocpp_kit::transport::CsmsHandle) {
        let _ = self.handle.set(handle);
    }

    /// End a station's live session, so it connects again under what the
    /// registry says now.
    fn disconnect(&self, identity: &str) {
        let Some(session) = self
            .handle
            .get()
            .zip(Identity::new(identity).ok())
            .and_then(|(handle, target)| handle.session(&target))
        else {
            return;
        };
        tokio::spawn(async move { session.shutdown(std::time::Duration::from_secs(2)).await });
    }

    /// The price on a booted station's own display, when the estate asks for it: every tariff
    /// version still to come, over its window. Sent on its own task after the boot is answered,
    /// never journalled, and logged with the station and the outcome only.
    fn show_price(&self, identity: &Identity) {
        let (Some(handle), Some(public)) = (self.handle.get(), self.public_url()) else {
            return;
        };
        let Some(station) = self.registered(identity.as_str()) else {
            return;
        };
        if !station.show_price || !station.publicly_accessible {
            return;
        }
        let Some(history) = self.tariff(&station.tariff).cloned() else {
            return;
        };
        let url = format!("{public}{}", price::path(&station.evse));
        let (handle, target, now) = (handle.clone(), identity.clone(), self.now());
        let ocpp = station.ocpp;
        let pays = self.pays_feed_back(identity.as_str());
        tokio::spawn(async move {
            // After the `BootNotificationResponse`: a station takes no call
            // before it is accepted.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            let mut statuses = Vec::new();
            match ocpp {
                emob_service::estate::Ocpp::V1_6 => return,
                emob_service::estate::Ocpp::V2_0_1 => {
                    for request in price::messages_v201(target.as_str(), &history, &url, now) {
                        statuses.push(display_status(
                            tokio::time::timeout(display::TIMEOUT, handle.call(&target, request))
                                .await
                                .map(|answer| answer.map(|answer| display::wire(&answer.status))),
                        ));
                    }
                }
                emob_service::estate::Ocpp::V2_1 => {
                    for request in price::messages_v21(target.as_str(), &history, pays, &url, now) {
                        statuses.push(display_status(
                            tokio::time::timeout(display::TIMEOUT, handle.call(&target, request))
                                .await
                                .map(|answer| answer.map(|answer| display::wire(&answer.status))),
                        ));
                    }
                }
            }
            tracing::info!(station = %target, statuses = ?statuses, "price on the display");
        });
    }

    /// The receipt link for a transaction — `/r/{token}` — when this CSMS
    /// issues receipts. Minted again from the key, never read from the journal.
    #[must_use]
    pub fn receipt_path(&self, key: &Key) -> Option<String> {
        self.with_state(|state| self.filed_receipt_path(state, key))
    }

    fn filed_receipt_path(&self, state: &State, key: &Key) -> Option<String> {
        let receipts = self.receipts.as_ref()?;
        let digest = state.receipt_of.get(key)?;
        let issued = state.receipts.get(digest)?;
        issued.verdict.as_ref()?;
        let token = receipts.token(key);
        (receipt::digest(&token) == *digest).then(|| format!("/r/{token}"))
    }

    /// The absolute receipt link `billd` puts on the invoice line, for the
    /// settled record `cdr`.
    #[must_use]
    pub fn receipt_url_for_record(&self, cdr: &str) -> Option<String> {
        let receipts = self.receipts.as_ref()?;
        // By key, never by a search over every receipt issued.
        // A discharge has its session's receipt.
        let path = self.with_state(|state| {
            let key = state
                .receipt_for
                .get(cdr)
                .or_else(|| state.feed_back.of_record(cdr))?;
            self.filed_receipt_path(state, key)
        })?;
        Some(format!("{}{path}", receipts.public_url()))
    }

    /// The `Receipted` fact for a transaction, when this CSMS issues receipts.
    fn receipted(
        &self,
        key: &Key,
        point: &ChargePoint,
        at: Option<time::OffsetDateTime>,
        signed: Vec<String>,
    ) -> Option<Event> {
        let receipts = self.receipts.as_ref()?;
        let issued = self.with_state(|state| {
            state
                .receipt_of
                .get(key)
                .and_then(|digest| state.receipts.get(digest))
                .is_some_and(|issued| issued.verdict.is_some())
        });
        (!issued).then(|| receipts.issue(key, point.evse_id.clone(), at, signed))
    }

    /// The receipt link of `key` on its own station's display, when it
    /// shows one.
    fn show_receipt(&self, key: &Key) {
        if let (Some(handle), Some(receipts), Some(station)) =
            (self.handle.get(), &self.receipts, self.registered(&key.0))
        {
            display::send(handle, &station, &key.1, receipts.url(key));
        }
    }

    fn connector_report(
        &self,
        by: &Actor,
        identity: &Identity,
        status: String,
        fault: Option<String>,
        at: Option<time::OffsetDateTime>,
    ) -> Result<(), CallError> {
        if at.is_some_and(|source| source <= self.publication_since) {
            return Ok(());
        }
        let fault = fault.filter(|_| status == "Faulted");
        self.record(
            by,
            Event::ConnectorObserved {
                station: identity.to_string(),
                received_at: Some(self.now()),
                observation: at
                    .map(|at| emob_service::publication::ConnectorObservation { status, at }),
                fault,
            },
        )?;
        self.point_changed(by, identity.as_str())
    }

    /// A station was heard from now — and, when the fold holds it offline or
    /// has never seen it, that is a fact.
    fn heard(&self, by: &Actor, identity: &Identity) -> Result<(), CallError> {
        let station = identity.to_string();
        let now = self.now();
        lock(&self.presence).insert(station.clone(), now);
        let presence = self.with_state(|state| state.stations.get(&station)?.presence);
        if matches!(presence, Some(journal::Presence::Online(_))) {
            return Ok(());
        }
        self.record(
            by,
            Event::Online {
                station: station.clone(),
                at: now,
            },
        )?;
        self.point_changed(by, &station)?;
        if presence.is_some() {
            self.ask_status(identity);
        }
        Ok(())
    }

    /// Ask a station that is back for its connector's status, because what it said before the
    /// silence may have changed. A station that does not know the request says so, and its next
    /// report decides.
    fn ask_status(&self, identity: &Identity) {
        let Some(session) = self
            .handle
            .get()
            .and_then(|handle| handle.session(identity))
        else {
            return;
        };
        tokio::spawn(async move {
            // After the answer to the message that brought it back.
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            queue::ask_status(&session).await;
        });
    }

    /// When an undated 1.6 report was sent: now, on a connection whose queue is
    /// empty. Before that nobody can tell, and the station is asked once it is
    /// quiet ([`queue`]).
    fn undated(&self, ctx: &Ctx) -> Option<time::OffsetDateTime> {
        let queue = &ctx.session::<registry::Admitted>()?.queue;
        if queue.empty() {
            return Some(self.now());
        }
        if queue.wait() {
            let (queue, session) = (Arc::clone(queue), ctx.handle());
            tokio::spawn(async move {
                while let Some(wait) = queue.until_quiet(std::time::Instant::now()) {
                    // A connection that ended is never asked.
                    tokio::select! {
                        () = tokio::time::sleep(wait) => {}
                        _ = session.closed() => return,
                    }
                }
                if !queue::ask_status(&session).await {
                    queue.unanswered();
                }
            });
        }
        None
    }

    /// Every station heard from and silent past [`OFFLINE_AFTER`] becomes `Offline`, once. A
    /// station the fold holds online that this process has not heard from is measured from the
    /// later of its last fact and this process's start.
    ///
    /// # Errors
    ///
    /// When the journal refuses the fact.
    pub fn sweep(&self) -> Result<usize, CallError> {
        let now = self.now();
        let heard = lock(&self.presence).clone();
        let silent: Vec<(String, time::OffsetDateTime)> = lock(&self.folded)
            .state()
            .stations
            .iter()
            .filter_map(|(station, known)| match known.presence {
                Some(journal::Presence::Online(since)) => {
                    let last = heard
                        .get(station)
                        .copied()
                        .unwrap_or_else(|| since.max(self.started));
                    (now - last > OFFLINE_AFTER).then(|| (station.clone(), last))
                }
                _ => None,
            })
            .collect();
        for (station, last_heard) in &silent {
            self.record(
                &Actor::Timer,
                Event::Offline {
                    station: station.clone(),
                    last_heard: *last_heard,
                    at: now,
                },
            )?;
            self.point_changed(&Actor::Timer, station)?;
        }
        let abandoned: Vec<Key> = self.with_state(|state| {
            state
                .inflight
                .iter()
                .filter(|(_, open)| open.superseded.is_some_and(|at| now - at > SUPERSEDED_FOR))
                .map(|(key, _)| key.clone())
                .collect()
        });
        for key in abandoned {
            self.abandon(
                &Actor::Timer,
                key,
                "the station started another charge and never sent the end of this one",
            )?;
        }
        Ok(silent.len())
    }

    /// Journal a boot.
    fn booted(
        &self,
        by: &Actor,
        identity: &Identity,
        reason: String,
        said: station::StationIdentity,
    ) -> Result<(), CallError> {
        self.record(
            by,
            Event::Booted {
                station: identity.to_string(),
                at: self.now(),
                reason,
                identity: said,
            },
        )
    }

    /// Journal a station's own report.
    fn reported(
        &self,
        by: &Actor,
        identity: &Identity,
        report: station::Report,
    ) -> Result<(), CallError> {
        self.record(
            by,
            Event::Reported {
                station: identity.to_string(),
                at: self.now(),
                report,
            },
        )
    }

    /// The feeders a remote start is admitted on.
    #[must_use]
    pub fn on_feeders(
        mut self,
        feeders: Vec<(emob_smart::Feeder, std::collections::BTreeSet<String>)>,
    ) -> Self {
        self.feeders = feeders;
        self
    }

    /// The tariffs a registered station may name.
    #[must_use]
    pub fn pricing(
        mut self,
        tariffs: std::collections::BTreeMap<String, emob_tariff::TariffHistory>,
    ) -> Self {
        self.tariffs = tariffs;
        self
    }

    /// The registered station under `identity`.
    #[must_use]
    pub fn registered(&self, identity: &str) -> Option<emob_service::estate::Station> {
        lock(&self.folded).state().registry.get(identity).cloned()
    }

    /// How many stations are registered.
    #[must_use]
    pub fn registered_count(&self) -> usize {
        lock(&self.folded).state().registry.len()
    }

    /// Read the registry under one lock — what a search over ten thousand
    /// stations does, rather than a lock per row.
    pub fn with_registry<T>(
        &self,
        f: impl FnOnce(
            &std::collections::BTreeMap<String, emob_service::estate::Station>,
            &journal::State,
        ) -> T,
    ) -> T {
        let folded = lock(&self.folded);
        let state = folded.state();
        f(&state.registry, state)
    }

    /// Register every estate station the registry does not hold, as the estate. Afterwards the
    /// registry rules.
    ///
    /// # Errors
    ///
    /// When the journal refuses, or a seed fails the registry's own checks.
    pub fn seed(&self, stations: &[emob_service::estate::Station]) -> Result<usize, String> {
        let mut folded = lock(&self.folded);
        let state = folded.state();
        let mut listed = std::collections::BTreeSet::new();
        let mut events = Vec::new();
        for station in stations {
            if state
                .stations
                .get(&station.identity)
                .is_some_and(|known| known.registered_at.is_some())
            {
                continue;
            }
            registry::check(
                station,
                &state.registry,
                &state.evse_registry,
                &self.tariffs,
                None,
                self.now(),
            )
            .map_err(|e| e.to_string())?;
            if !listed.insert(station.identity.clone()) || !listed.insert(station.evse.to_string())
            {
                return Err(format!(
                    "{}: its identity or its point {} is listed twice",
                    station.identity, station.evse
                ));
            }
            events.push(Event::StationRegistered {
                offers: self.snapshots_for(station),
                station: Box::new(station.clone()),
                at: self.now(),
            });
        }
        let seeded = events.len();
        folded
            .record_all(&Actor::Estate, events)
            .map_err(|e| e.to_string())?;
        Ok(seeded)
    }

    /// Register a new station for `by`, minting its password when its profile
    /// uses one. The password is returned here and nowhere else.
    ///
    /// # Errors
    ///
    /// The [`registry::Refusal`]; nothing is journalled.
    pub fn register(
        &self,
        by: &Actor,
        mut station: emob_service::estate::Station,
    ) -> Result<Option<String>, registry::Refusal> {
        let password = if matches!(
            station.security_profile,
            emob_service::estate::SecurityProfile::TlsClientCertificate
        ) {
            station.password_hash = None;
            None
        } else {
            let (password, hash) = registry::mint(&station)?;
            station.password_hash = Some(hash);
            Some(password)
        };
        let offers = self.snapshots_for(&station);
        // Checked and recorded under one lock: of two registrations of one
        // point, only the first is a fact.
        let mut folded = lock(&self.folded);
        registry::check(
            &station,
            &folded.state().registry,
            &folded.state().evse_registry,
            &self.tariffs,
            None,
            self.now(),
        )?;
        folded
            .record(
                by,
                Event::StationRegistered {
                    offers,
                    station: Box::new(station),
                    at: self.now(),
                },
            )
            .map_err(|error| {
                tracing::error!(%error, "the journal refused a station registration");
                registry::Refusal {
                    field: "journal".to_owned(),
                    reason: "the journal refused the fact; nothing was registered".to_owned(),
                }
            })?;
        Ok(password)
    }

    /// Replace a registered station's record, keeping its credential unless
    /// `remint` asks for a new password (returned once). With `expected`, the
    /// record must still be that [`registry::version`]: the comparison, the
    /// checks and the fact happen under one lock, so of two writers who read
    /// the same version only the first is recorded `[RFC 9110 § 13.1.1]`.
    ///
    /// # Errors
    ///
    /// The [`registry::Refusal`], under [`registry::STALE`] for a version that
    /// is no longer the record's; nothing is journalled.
    pub fn update(
        &self,
        by: &Actor,
        mut station: emob_service::estate::Station,
        reason: &str,
        remint: bool,
        expected: Option<&str>,
    ) -> Result<Option<String>, registry::Refusal> {
        if reason.trim().chars().count() < 10 {
            return Err(registry::Refusal {
                field: "reason".to_owned(),
                reason: "say why, in ten characters or more — it is what Verlauf shows".to_owned(),
            });
        }
        let certificate = matches!(
            station.security_profile,
            emob_service::estate::SecurityProfile::TlsClientCertificate
        );
        // Minted before the lock: Argon2id takes long enough to stall stations.
        let minted = if remint && !certificate {
            Some(registry::mint(&station)?)
        } else {
            None
        };
        let offers = self.snapshots_for(&station);
        let mut folded = lock(&self.folded);
        let Some(held) = folded.state().registry.get(&station.identity).cloned() else {
            return Err(registry::Refusal {
                field: "identity".to_owned(),
                reason: format!("{} is not registered", station.identity),
            });
        };
        if let Some(expected) = expected
            && expected != registry::version(&held)
        {
            return Err(registry::Refusal {
                field: registry::STALE.to_owned(),
                reason: format!(
                    "{} was changed after version {expected} was read; it is {} now",
                    held.identity,
                    registry::version(&held)
                ),
            });
        }
        let password = match minted {
            Some((password, hash)) => {
                station.password_hash = Some(hash);
                Some(password)
            }
            None => {
                station.password_hash = if certificate {
                    None
                } else {
                    held.password_hash.clone()
                };
                None
            }
        };
        registry::check(
            &station,
            &folded.state().registry,
            &folded.state().evse_registry,
            &self.tariffs,
            Some(held.identity.as_str()),
            self.now(),
        )?;
        // What the edge admitted the station on. A tariff or an address applies
        // to the next charge without a new connection.
        let admission_changed = station.password_hash != held.password_hash
            || station.security_profile != held.security_profile
            || station.ocpp != held.ocpp;
        folded
            .record(
                by,
                Event::StationUpdated {
                    offers,
                    station: Box::new(station),
                    reason: reason.trim().to_owned(),
                    at: self.now(),
                },
            )
            .map_err(|error| {
                tracing::error!(%error, "the journal refused a station update");
                registry::Refusal {
                    field: "journal".to_owned(),
                    reason: "the journal refused the fact; nothing changed".to_owned(),
                }
            })?;
        drop(folded);
        if admission_changed {
            self.disconnect(&held.identity);
        }
        Ok(password)
    }

    /// Retire a station: its session ends, its next connection is refused, and a charge still open
    /// there is closed with that reason.
    ///
    /// # Errors
    ///
    /// The [`registry::Refusal`]; nothing is journalled.
    pub fn retire(
        &self,
        by: &Actor,
        identity: &str,
        reason: &str,
    ) -> Result<(), registry::Refusal> {
        if self.registered(identity).is_none() {
            return Err(registry::Refusal {
                field: "identity".to_owned(),
                reason: format!("{identity} is not registered"),
            });
        }
        if reason.trim().chars().count() < 10 {
            return Err(registry::Refusal {
                field: "reason".to_owned(),
                reason: "say why, in ten characters or more — it is what Verlauf shows".to_owned(),
            });
        }
        self.record(
            by,
            Event::StationRetired {
                identity: identity.to_owned(),
                reason: reason.trim().to_owned(),
                at: self.now(),
            },
        )
        .map_err(|_| registry::Refusal {
            field: "journal".to_owned(),
            reason: "the journal refused the fact; the station is still registered".to_owned(),
        })?;
        self.disconnect(identity);
        let open: Vec<Key> = self.with_state(|state| {
            state
                .open_at(identity)
                .map(|(key, _)| key.clone())
                .collect()
        });
        for key in open {
            self.abandon(by, key, "the station was retired before the charge ended")
                .map_err(|_| registry::Refusal {
                    field: "journal".to_owned(),
                    reason: "the station is retired; the journal refused to close its charge"
                        .to_owned(),
                })?;
        }
        Ok(())
    }

    /// Close a transaction that will never end, with the reason it bills nothing.
    fn abandon(&self, by: &Actor, key: Key, reason: &str) -> Result<(), CallError> {
        self.record(
            by,
            Event::Noted {
                at: self.now(),
                outcome: Outcome::Refused {
                    identity: key.0.clone(),
                    transaction: key.1.clone(),
                    reasons: vec![reason.to_owned()],
                    findings: Vec::new(),
                },
                closes: Some(key),
            },
        )
    }

    /// The reservation holding `identity`, when one is open and its time is ahead.
    #[must_use]
    pub fn reservation(&self, identity: &str) -> Option<journal::Reservation> {
        let now = self.now();
        lock(&self.folded)
            .state()
            .stations
            .get(identity)?
            .reservation
            .clone()
            .filter(|held| held.until > now)
    }

    /// `14:30` — when a held point frees, on the station's own wall clock.
    #[must_use]
    pub fn held_until(&self, identity: &str, until: time::OffsetDateTime) -> String {
        let zone = self
            .registered(identity)
            .map(|station| station.location.time_zone)
            .unwrap_or_default();
        reservation::wall_clock(&zone, until)
    }

    /// The provider's answer, held to the station's reservation:
    /// the reserved card charges and, at its start, ends the reservation
    /// honoured; every other card is `Invalid`, whatever the station decided.
    fn held(
        &self,
        by: &Actor,
        identity: &Identity,
        starting: bool,
        answer: Answer,
    ) -> Result<Answer, CallError> {
        let Some(held) = self.reservation(identity.as_str()) else {
            return Ok(answer);
        };
        // A card the provider refused keeps the provider's reason.
        if answer.status != Status::Accepted {
            return Ok(answer);
        }
        if answer.reference.as_deref() == Some(&held.reference) {
            if starting {
                self.record(
                    by,
                    Event::ReservationEnded {
                        station: identity.to_string(),
                        number: held.number,
                        how: journal::Ended::Honoured,
                        at: self.now(),
                    },
                )?;
            }
            return Ok(answer);
        }
        Ok(Answer::invalid(format!(
            "the point is reserved for another driver until {}",
            self.held_until(identity.as_str(), held.until)
        )))
    }

    /// Hold `identity` for the card `uid` for `minutes`: the
    /// provider must accept the card, the station must accept `ReserveNow`,
    /// and only then is the reservation a fact.
    ///
    /// # Errors
    ///
    /// The field and the reason: an unknown station, a held one, a length
    /// outside 5–1440 minutes, a card the provider refuses, a station that
    /// is not connected or answers anything but `Accepted`.
    pub async fn reserve(
        &self,
        by: &Actor,
        identity: &str,
        uid: &str,
        minutes: u32,
        reason: &str,
    ) -> Result<(u64, time::OffsetDateTime), registry::Refusal> {
        let refuse = |field: &str, reason: String| registry::Refusal {
            field: field.to_owned(),
            reason,
        };
        let station = self
            .registered(identity)
            .ok_or_else(|| refuse("identity", format!("{identity} is not registered")))?;
        if !reservation::MINUTES.contains(&minutes) {
            return Err(refuse(
                "minutes",
                "a point is held for 5 to 1440 minutes".to_owned(),
            ));
        }
        let reason = station::note_text(reason)
            .ok_or_else(|| refuse("reason", "say why the point is held".to_owned()))?;
        if let Some(held) = self.reservation(identity) {
            return Err(refuse(
                "reservation",
                format!(
                    "{identity} is held until {}; cancel that first",
                    self.held_until(identity, held.until)
                ),
            ));
        }
        // Two people asking at once would both be given the same number.
        let Some(_asking) = Reserving::of(self, identity) else {
            return Err(refuse(
                "reservation",
                format!("{identity} is being reserved by somebody else"),
            ));
        };
        let answer = self.ask_at(identity, uid.trim()).await;
        let reference = match (answer.status, answer.reference) {
            (Status::Accepted, Some(reference)) => reference,
            (Status::Accepted, None) => {
                return Err(refuse(
                    "uid",
                    "the provider names no reference for the card".to_owned(),
                ));
            }
            (status, _) => {
                return Err(refuse(
                    "uid",
                    format!("the provider answers {status:?}: {}", answer.reason),
                ));
            }
        };
        let Some(handle) = self.handle.get() else {
            return Err(refuse(
                "station",
                "this CSMS is not listening for stations".to_owned(),
            ));
        };
        let target =
            Identity::new(identity).map_err(|error| refuse("identity", error.to_string()))?;
        let number = lock(&self.folded)
            .state()
            .stations
            .get(identity)
            .map_or(0, |known| known.reservations_made)
            + 1;
        let id = i32::try_from(number)
            .map_err(|_| refuse("reservation", "too many reservations".to_owned()))?;
        let until = self.now() + time::Duration::minutes(i64::from(minutes));
        match reservation::reserve(handle, &target, station.ocpp, id, uid.trim(), until).await {
            Ok(status) if status == "Accepted" => {}
            Ok(status) => return Err(refuse("station", format!("{identity} answered {status}"))),
            Err(why) => return Err(refuse("station", format!("{identity}: {why}"))),
        }
        self.record(
            by,
            Event::Reserved {
                station: identity.to_owned(),
                number,
                reference,
                card: reservation::tail(uid),
                until,
                by: by.to_string(),
                reason,
                at: self.now(),
            },
        )
        .map_err(|_| refuse("journal", "the journal refused the reservation".to_owned()))?;
        tracing::info!(station = %identity, number, "a point is held");
        Ok((number, until))
    }

    /// Cancel reservation `number` on `identity`: `CancelReservation` to the station, best effort,
    /// and the end as a fact whatever the station answers.
    ///
    /// # Errors
    ///
    /// No such open reservation, or the journal refused.
    pub async fn cancel_reservation(
        &self,
        by: &Actor,
        identity: &str,
        number: u64,
    ) -> Result<(), registry::Refusal> {
        let refuse = |reason: String| registry::Refusal {
            field: "number".to_owned(),
            reason,
        };
        let held = self
            .reservation(identity)
            .filter(|held| held.number == number)
            .ok_or_else(|| refuse(format!("{identity} has no open reservation {number}")))?;
        if let (Some(handle), Some(station), Ok(target), Ok(id)) = (
            self.handle.get(),
            self.registered(identity),
            Identity::new(identity),
            i32::try_from(held.number),
        ) {
            let status = reservation::cancel(handle, &target, station.ocpp, id).await;
            tracing::info!(station = %identity, number, ?status, "reservation cancelled");
        }
        self.end_reservation(by, identity, number, journal::Ended::Cancelled)
            .map_err(|_| refuse("the journal refused the cancellation".to_owned()))
    }

    fn end_reservation(
        &self,
        by: &Actor,
        identity: &str,
        number: u64,
        how: journal::Ended,
    ) -> Result<(), CallError> {
        self.record(
            by,
            Event::ReservationEnded {
                station: identity.to_owned(),
                number,
                how,
                at: self.now(),
            },
        )
    }

    /// End every reservation whose time has passed — the minute sweep's job,
    /// so a held point frees on time even if the station never says so.
    pub fn expire_reservations(&self) -> usize {
        let now = self.now();
        let due: Vec<(String, u64)> = lock(&self.folded)
            .state()
            .stations
            .iter()
            .filter_map(|(identity, known)| {
                known
                    .reservation
                    .as_ref()
                    .filter(|held| held.until <= now)
                    .map(|held| (identity.clone(), held.number))
            })
            .collect();
        due.iter()
            .filter(|(identity, number)| {
                self.end_reservation(&Actor::Timer, identity, *number, journal::Ended::Expired)
                    .is_ok()
            })
            .count()
    }

    /// A 2.x station's `ReservationStatusUpdate`: its reservation is over.
    fn reservation_updated(
        &self,
        by: &Actor,
        identity: &Identity,
        id: i32,
        status: &str,
    ) -> Result<(), CallError> {
        let Some(held) = self
            .reservation(identity.as_str())
            .filter(|held| i64::try_from(held.number).ok() == Some(i64::from(id)))
        else {
            return Ok(());
        };
        let how = if status == "Expired" {
            journal::Ended::Expired
        } else {
            journal::Ended::Removed
        };
        self.end_reservation(by, identity.as_str(), held.number, how)
    }

    /// Write a note on a registered station under `by`; its number on that station.
    ///
    /// # Errors
    ///
    /// A [`registry::Refusal`] naming `identity` for a station not registered, `text` for an empty
    /// or overlong note, `journal` when the journal refuses.
    pub fn note(&self, by: &Actor, identity: &str, text: &str) -> Result<u64, registry::Refusal> {
        if self.registered(identity).is_none() {
            return Err(registry::Refusal {
                field: "identity".to_owned(),
                reason: format!("{identity} is not registered"),
            });
        }
        let text = station::note_text(text).ok_or_else(|| registry::Refusal {
            field: "text".to_owned(),
            reason: format!(
                "a note is 1 to {} characters — what the next person needs to know",
                station::NOTE_LEN
            ),
        })?;
        let at = self.now();
        // Numbered and appended under one lock, so two notes written at once
        // never share a number — removing one must not remove the other.
        let mut folded = lock(&self.folded);
        let number = folded
            .state()
            .stations
            .get(identity)
            .map_or(0, |known| known.notes_written)
            + 1;
        folded
            .record(
                by,
                Event::StationNoted {
                    identity: identity.to_owned(),
                    number,
                    by: by.to_string(),
                    text,
                    at,
                },
            )
            .map_err(|_| registry::Refusal {
                field: "journal".to_owned(),
                reason: "the journal refused the note".to_owned(),
            })?;
        Ok(number)
    }

    /// Take a note off a station; `false` when it has no such note.
    ///
    /// # Errors
    ///
    /// A [`registry::Refusal`] naming `journal` when the journal refuses.
    pub fn remove_note(
        &self,
        by: &Actor,
        identity: &str,
        number: u64,
    ) -> Result<bool, registry::Refusal> {
        let held = self
            .known(identity)
            .is_some_and(|known| known.notes.iter().any(|note| note.number == number));
        if !held {
            return Ok(false);
        }
        self.record(
            by,
            Event::NoteRemoved {
                identity: identity.to_owned(),
                number,
                at: self.now(),
            },
        )
        .map_err(|_| registry::Refusal {
            field: "journal".to_owned(),
            reason: "the journal refused the removal".to_owned(),
        })?;
        Ok(true)
    }

    /// Every version of a tariff, by its id.
    #[must_use]
    pub fn tariff(&self, id: &str) -> Option<&emob_tariff::TariffHistory> {
        self.tariffs.get(id)
    }

    /// Where the public pages — receipts and prices — are served, when they
    /// are.
    #[must_use]
    pub fn public_url(&self) -> Option<&str> {
        self.receipts.as_ref().map(receipt::Receipts::public_url)
    }

    /// What the facts say about one station.
    #[must_use]
    pub fn known(&self, identity: &str) -> Option<journal::Known> {
        lock(&self.folded).state().stations.get(identity).cloned()
    }

    /// When `identity` was last heard from, since this process started.
    #[must_use]
    pub fn last_heard(&self, identity: &str) -> Option<time::OffsetDateTime> {
        lock(&self.presence).get(identity).copied()
    }

    /// When this process started.
    #[must_use]
    pub const fn started(&self) -> time::OffsetDateTime {
        self.started
    }

    /// The key registry verification runs against.
    pub const fn registry(&self) -> &KeyRegistry {
        &self.registry
    }

    /// The records that settled.
    #[must_use]
    pub fn settled(&self) -> usize {
        lock(&self.folded).state().cdrs.len()
    }

    /// Everything that happened, in order.
    #[must_use]
    pub fn outcomes(&self) -> Vec<Outcome> {
        lock(&self.folded).state().outcomes.clone()
    }

    /// Read the folded state.
    pub fn with_state<T>(&self, f: impl FnOnce(&State) -> T) -> T {
        f(lock(&self.folded).state())
    }

    /// The CDR ledger, for a caller that wants the records themselves.
    pub fn with_cdrs<T>(&self, f: impl FnOnce(&CdrLedger) -> T) -> T {
        f(&lock(&self.folded).state().cdrs)
    }

    /// The journal, for a caller that reads what was decided.
    pub fn with_journal<T>(&self, f: impl FnOnce(&J) -> T) -> T {
        f(lock(&self.folded).journal())
    }

    /// Append a fact and fold it.
    ///
    /// When the journal refuses, the station is answered with an error and retries. `by` is who
    /// caused the fact: the station whose authenticated socket sent the message, the receiver whose
    /// answer ended a delivery, or this daemon's own loop; never what a message says about itself.
    pub(crate) fn record(&self, by: &Actor, event: Event) -> Result<(), CallError> {
        let refused = match &event {
            Event::Noted {
                outcome: Outcome::Refused { identity, .. },
                ..
            } => Some(identity.clone()),
            _ => None,
        };
        lock(&self.folded)
            .record(by, event)
            .map(|_| ())
            .map_err(|error| {
                tracing::error!(%error, "the journal refused a fact; the station will retry");
                CallError::internal(format!("this CSMS could not record the message: {error}"))
            })?;
        refused.map_or(Ok(()), |station| self.session_refused(by, &station))
    }

    /// A native agreement covers one point and one immutable retail offer. Check the
    /// registry again after the provider returns, before allowing a start or a hold.
    async fn ask_at(&self, identity: &str, uid: &str) -> Answer {
        let point = self.registered(identity).map(|station| station.evse);
        let answer = self
            .authority
            .ask(uid, point.as_ref())
            .await
            .from_provider();
        if answer.status != Status::Accepted {
            return answer;
        }
        let Some(token) = &answer.token else {
            return Answer::invalid("the provider returned no charging identity");
        };
        if let Some(scope) = &answer.retail {
            let current_point = self.registered(identity).map(|station| station.evse);
            if !token.uid.eq_ignore_ascii_case(uid)
                || !scope.authorization.is_well_formed()
                || current_point.as_ref() != Some(&scope.point)
                || point != current_point
                || token.issuer != scope.provider
                || self
                    .current_retail_reference(
                        &scope.point,
                        &scope.provider,
                        &scope.plan,
                        self.now(),
                    )
                    .as_ref()
                    != Some(&scope.authorization.reference)
            {
                return Answer::invalid("the driver's agreed offer is unavailable at this point");
            }
        }
        answer
    }

    /// Ask the provider about a token, and journal what it said.
    async fn authorize(
        &self,
        by: &Actor,
        identity: &Identity,
        transaction: Option<String>,
        uid: &str,
    ) -> Result<Answer, CallError> {
        self.decide(
            by,
            identity,
            transaction,
            uid,
            self.ask_at(identity.as_str(), uid),
        )
        .await
    }

    /// Authorise an OCPP 2.x token by its type and what came with it, and say what the station
    /// hears about a certificate.
    ///
    /// - `DirectPayment` and `NoAuthorization`: the station took the payment, or needs none. No
    ///   provider is asked `[AFIR Art. 5(1)]`.
    /// - A forwarded contract chain: checked in the trusted pools under both generations
    ///   `[DA-656 Anh. 2.1.2]`, then the provider is asked about the contract the leaf names.
    /// - Anything else: the provider is asked.
    async fn authorize_token(
        &self,
        by: &Actor,
        identity: &Identity,
        transaction: Option<String>,
        token: Token<'_>,
    ) -> Result<(Answer, Option<pnc::CertificateStatus>), CallError> {
        if authorize::paid_at_station(token.kind) {
            let answer = self
                .decide(by, identity, transaction, token.uid, async {
                    Answer::paid_at_station()
                })
                .await?;
            return Ok((answer, None));
        }
        let Some(pem) = token.certificate else {
            let answer = self.authorize(by, identity, transaction, token.uid).await?;
            return Ok((answer, None));
        };
        match pnc::verify(&self.pools, pem, token.uid, self.now()) {
            Err(refusal) => {
                tracing::info!(station = %identity, reason = %refusal.reason, "a contract certificate was refused");
                let answer = self
                    .decide(by, identity, transaction, token.uid, async {
                        Answer::invalid(refusal.reason)
                    })
                    .await?;
                Ok((answer, Some(refusal.status)))
            }
            Ok(verified) => {
                let contract = pnc::Contract::from(&verified);
                let answer = self
                    .decide(by, identity, transaction, token.uid, async {
                        let mut answer = self.ask_at(identity.as_str(), token.uid).await;
                        if answer.is_accepted() {
                            answer.contract = Some(contract);
                        }
                        answer
                    })
                    .await?;
                let status = if answer.contract.is_some() && answer.is_accepted() {
                    Some(pnc::CertificateStatus::Accepted)
                } else if matches!(answer.status, Status::Blocked | Status::Expired) {
                    Some(pnc::CertificateStatus::ContractCancelled)
                } else {
                    None
                };
                Ok((answer, status))
            }
        }
    }

    /// Journal a card payment once per PSP reference, and return the receipt
    /// link the station shows when the payment settled for a transaction
    /// this CSMS knows.
    fn payment(
        &self,
        by: &Actor,
        identity: &Identity,
        note: &v2_1::NotifySettlementRequest,
    ) -> Result<Option<String>, CallError> {
        let amount: rust_decimal::Decimal =
            note.settlement_amount
                .to_string()
                .parse()
                .map_err(|error| {
                    CallError::new(
                        ocpp_kit::rpc::ErrorCode::FormatViolation,
                        format!(
                            "settlementAmount {} is not a decimal: {error}",
                            note.settlement_amount
                        ),
                    )
                })?;
        let payment = journal::Payment {
            psp_ref: note.psp_ref.clone(),
            status: note.status.as_str().to_owned(),
            amount,
            settled_at: emob_ocpp::kit::instant(note.settlement_time),
            transaction: note.transaction_id.clone(),
        };
        let station = identity.to_string();
        let seen = lock(&self.folded)
            .state()
            .payments
            .contains_key(&(station.clone(), payment.psp_ref.clone()));
        if !seen {
            self.record(
                by,
                Event::Paid {
                    station: station.clone(),
                    payment: payment.clone(),
                    at: self.now(),
                },
            )?;
        }
        let (Some(receipts), Some(transaction)) = (&self.receipts, &payment.transaction) else {
            return Ok(None);
        };
        let key = (station, transaction.clone());
        let known = self.with_state(|state| {
            state.authorized.contains_key(&key)
                || state.inflight.contains_key(&key)
                || state.receipt_of.contains_key(&key)
        });
        Ok((payment.is_settled() && known).then(|| receipts.url(&key)))
    }

    /// Hold an answer to the station's reservation, and journal it once per
    /// transaction.
    async fn decide(
        &self,
        by: &Actor,
        identity: &Identity,
        transaction: Option<String>,
        uid: &str,
        asking: impl Future<Output = Answer>,
    ) -> Result<Answer, CallError> {
        let key = transaction
            .as_ref()
            .map(|tx| (identity.to_string(), tx.clone()));
        if let Some(first) = key
            .as_ref()
            .and_then(|key| prior_authorization(lock(&self.folded).state(), key, uid))
        {
            return Ok(first);
        }
        let answer = self.held(by, identity, transaction.is_some(), asking.await)?;
        if answer.status != Status::Accepted {
            tracing::info!(station = %identity, status = ?answer.status, reason = %answer.reason, "a token was turned away");
        }
        let mut folded = lock(&self.folded);
        // Another request can finish while this request waits on the provider.
        if let Some(first) = key
            .as_ref()
            .and_then(|key| prior_authorization(folded.state(), key, uid))
        {
            return Ok(first);
        }
        folded
            .record(
                by,
                Event::Authorized {
                    at: self.now(),
                    station: identity.to_string(),
                    transaction,
                    plug_and_charge: answer
                        .contract
                        .as_ref()
                        .filter(|_| answer.is_accepted())
                        .map(|contract| contract.generation),
                    answer: crate::journal::answered(answer.clone()),
                },
            )
            .map_err(|error| {
                CallError::internal(format!("could not record authorization: {error}"))
            })?;
        Ok(answer)
    }

    /// Route one billable event into its transaction, settling it when the station says the
    /// transaction is over.
    ///
    /// `seq` is the message's `seqNo`. A message the journal holds already opens no transaction,
    /// appends to none and closes none, also after a restart. The one exception is an end whose
    /// settlement was cut off: sending it again settles it.
    ///
    /// Every accepted event is journalled before the station hears back, so an open transaction
    /// survives a restart, and a message the journal refused is new when the station sends it
    /// again.
    fn accept(
        &self,
        by: &Actor,
        ctx: &Ctx,
        transaction_id: &str,
        event: TransactionEvent,
        seq: Option<i32>,
    ) -> Result<(), CallError> {
        let identity = ctx.identity();
        let closing = event.kind == emob_ocpp::EventKind::Ended;

        // A transaction the station did not name. The record it would settle is
        // one nothing can be traced back to.
        if transaction_id.parse::<emob_core::SessionId>().is_err() {
            return self.record(
                by,
                Event::Noted {
                    at: self.now(),
                    closes: None,
                    outcome: Outcome::Refused {
                        identity: identity.to_string(),
                        transaction: transaction_id.to_owned(),
                        reasons: vec![
                        "the station sent a transaction event with no transaction id: a record \
                         settled under a substitute id could not be traced back to the session \
                         it billed"
                            .to_owned(),
                    ],
                        findings: Vec::new(),
                    },
                },
            );
        }

        let key: Key = (identity.to_string(), transaction_id.to_owned());
        // A start the provider refused opened no transaction, and nothing the
        // station sends under its id afterwards is billed.
        if lock(&self.folded).state().refused.contains_key(&key) {
            return Ok(());
        }

        let (arrival, evse) = self.with_state(|state| {
            (
                state.arrival(&key, seq, &event),
                state
                    .inflight
                    .get(&key)
                    .map(|open| open.transaction.evse_id.clone())
                    .or_else(|| Some(state.registry.get(&key.0)?.evse.clone())),
            )
        });
        match arrival {
            journal::Arrival::Repeated => {
                let Some(open) = self.with_state(|state| state.inflight.get(&key).cloned()) else {
                    return Ok(());
                };
                self.record(
                    by,
                    Event::Retried {
                        station: key.0.clone(),
                        transaction: key.1.clone(),
                    },
                )?;
                return if closing {
                    self.close(by, ctx, &key, &open)
                } else {
                    Ok(())
                };
            }
            journal::Arrival::AfterEnd => {
                return self.record(
                    by,
                    Event::Noted {
                        at: self.now(),
                        closes: None,
                        outcome: Outcome::AfterTheEnd {
                            identity: identity.to_string(),
                            transaction: transaction_id.to_owned(),
                        },
                    },
                );
            }
            journal::Arrival::New => {}
        }
        // The registry says which point this is. A station that is not in it was
        // retired while its last messages were on the way.
        let Some(evse) = evse else {
            return Ok(());
        };
        self.record(
            by,
            Event::Observed {
                station: key.0.clone(),
                transaction: key.1.clone(),
                evse,
                event,
                seq,
            },
        )?;
        // Before the settlement below takes the transaction out of the fold.
        self.session_changed(by, &key, closing)?;
        if closing && let Some(open) = self.with_state(|state| state.inflight.get(&key).cloned()) {
            self.close(by, ctx, &key, &open)?;
        }
        Ok(())
    }

    /// Settle a transaction the station has ended, and show its receipt.
    fn close(&self, by: &Actor, ctx: &Ctx, key: &Key, open: &Open) -> Result<(), CallError> {
        // The point as it was when the transaction opened: the tariff the driver
        // was shown is the one that rates `[AFIR Art. 5(4)]`.
        let Some(point) = open
            .station
            .as_deref()
            .and_then(|station| registry::charge_point(station, &self.tariffs))
        else {
            return self.record(
                by,
                Event::Noted {
                    at: self.now(),
                    closes: Some(key.clone()),
                    outcome: Outcome::Refused {
                        identity: key.0.clone(),
                        transaction: key.1.clone(),
                        reasons: vec![
                            "the station's tariff is not one this estate publishes".to_owned(),
                        ],
                        findings: Vec::new(),
                    },
                },
            );
        };
        // What the car fed back first: the draw's fact closes the transaction.
        if let Some(event) = self.fed_back(ctx.identity(), key, &point, open) {
            self.record(by, event)?;
        }
        let settled = self.settle(ctx.identity(), &key.1, &point, open);
        let receipted = settled
            .iter()
            .any(|event| matches!(event, Event::Receipted { .. }));
        for event in settled {
            self.record(by, event)?;
        }
        // After the receipt and the verdict are journalled, and never waited
        // for.
        if receipted {
            self.show_receipt(key);
        }
        Ok(())
    }

    /// The chain: assemble, verify, price, accept. Returned as the facts to record.
    fn settle(
        &self,
        identity: &Identity,
        transaction_id: &str,
        point: &ChargePoint,
        open: &Open,
    ) -> Vec<Event> {
        let key: Key = (identity.to_string(), transaction_id.to_owned());
        let transaction = &open.transaction;
        let at = self.now();
        let refuse = |reasons: Vec<String>, findings: Vec<emob_eichrecht::Finding>| Event::Noted {
            at,
            closes: Some(key.clone()),
            outcome: Outcome::Refused {
                identity: identity.to_string(),
                transaction: transaction_id.to_owned(),
                reasons,
                findings,
            },
        };

        // The CDR and receipt both use a station-scoped transaction ID.
        // In particular a prior refusal has no CDR for the ledger to detect.
        if self.with_state(|state| state.closed_refused(&key)) {
            return vec![refuse(vec!["the station reused the ID of a closed refused transaction; a new charge needs a fresh transaction ID".to_owned()], Vec::new())];
        }

        let assembled = match transaction.assemble(Direction::Import) {
            Ok(assembled) => assembled,
            Err(error) => {
                let receipt = self.receipted(&key, point, None, Vec::new());
                return receipt
                    .into_iter()
                    .chain([refuse(vec![error.to_string()], Vec::new())])
                    .collect();
            }
        };

        // The version in force when the session started is the one the driver was shown, so it is
        // the one that rates `[AFIR Art. 5(4)]`. A tariff the point may not offer is refused before
        // it prices anything.
        let started = assembled.session.started_at;
        let Some(tariff) = point.tariff.in_force_at(started) else {
            let receipt = self.receipted(&key, point, None, Vec::new());
            return receipt
                .into_iter()
                .chain([refuse(
                    vec![format!(
                        "no version of tariff {} was in force when the session started",
                        point.tariff.id()
                    )],
                    Vec::new(),
                )])
                .collect();
        };
        let conformance = emob_tariff::check_afir(tariff, point.rated_power_kw);
        if !conformance.is_lawful() {
            let receipt = self.receipted(&key, point, None, Vec::new());
            return receipt
                .into_iter()
                .chain([refuse(conformance.reasons().collect(), Vec::new())])
                .collect();
        }

        // The receipt first: the verdict fact that follows completes it, and a
        // settlement the station retries files the same receipt again.
        let mut facts: Vec<Event> = self
            .receipted(
                &key,
                point,
                Some(assembled.session.started_at),
                assembled
                    .records
                    .iter()
                    .map(|record| record.as_str().to_owned())
                    .collect(),
            )
            .into_iter()
            .collect();
        if let Some(finding) = self.check_claimed_keys(identity, transaction, &assembled) {
            facts.push(Event::Noted {
                at,
                closes: None,
                outcome: finding,
            });
        }

        // Against the registry, never against the key the station sent
        // beside the record.
        let borrowed: Vec<ocmf::Record<'_>> = assembled
            .records
            .iter()
            .filter_map(|r| r.record().ok())
            .collect();
        let evidence = Evidence::assemble_for(
            &borrowed,
            &self.registry,
            assembled.session.started_at,
            Direction::Import,
        );

        // The record's identity is the station's and the transaction's, and it
        // has to stay unique.
        let Ok(id) = record_id(identity.as_str(), transaction_id).parse() else {
            facts.push(refuse(
                vec![
                    "neither the station identity nor the transaction id names anything, so this \
                 record has no id that would be unique in the ledger"
                        .to_owned(),
                ],
                Vec::new(),
            ));
            return facts;
        };
        let cdr =
            CdrBuilder::from_session(&assembled.session, Direction::Import).and_then(|builder| {
                builder
                    .key(self.party.clone(), id)
                    .evidence(EvidenceRef::from_evidence(&evidence, "OCMF"))
                    .rated_with(tariff)
                    .build()
            });

        let cdr = match cdr {
            Ok(cdr) => cdr,
            Err(error) => {
                let mut reasons = vec![error.to_string()];
                reasons.extend(evidence.reasons());
                facts.push(refuse(reasons, evidence.findings()));
                return facts;
            }
        };

        let energy = cdr.total_energy.to_string();
        let record_key = cdr.key.to_string();
        let retries = assembled.duplicates_dropped + open.retried_messages;
        // What the ledger would answer — read here, decided by the fold, and
        // the same answer both times because the ledger is a function of the
        // facts before this one.
        let acceptance = {
            let folded = lock(&self.folded);
            folded
                .state()
                .cdrs
                .get(&cdr.key)
                .map_or(Acceptance::Stored, |held| {
                    let mut probe = CdrLedger::new();
                    let _ = probe.accept(held.clone());
                    probe.accept(cdr.clone())
                })
        };
        let outcome = outcome_of(
            &acceptance,
            Accepted {
                key: &record_key,
                energy: &energy,
                retries,
                gap: &open.missing_messages,
                identity: &identity.to_string(),
                transaction: transaction_id,
            },
        );

        // What the meter signed about itself, from a record that just
        // billed — so its signature verified against the registry — and only
        // when it differs from what the fold holds for this point.
        if matches!(acceptance, Acceptance::Stored)
            && let Some(record) = borrowed.first()
            && let Some(mut meter) = station::MeterIdentity::of(record.payload())
        {
            meter.component = self.registry.component_for_record(record).ok();
            let evse = point.evse_id.to_string();
            let known = lock(&self.folded)
                .state()
                .stations
                .get(identity.as_str())
                .and_then(|known| known.meters.get(&evse))
                .map(|(held, _)| held.clone());
            if known.as_ref() != Some(&meter) {
                facts.push(Event::Metered {
                    station: identity.to_string(),
                    evse,
                    meter,
                    at,
                });
            }
        }

        // Owed to the invoice and to the partner — when somebody pays, and
        // only the first time the record is stored.
        let deliveries = match (&acceptance, self.payer_for(&key)) {
            (Acceptance::Stored, Some((token, retail))) => {
                let data = CdrDelivery {
                    cdr: &cdr,
                    token: &token,
                    retail: None,
                    feed_back: None,
                    signed: assembled
                        .records
                        .iter()
                        .map(|record| record.as_str().to_owned())
                        .collect(),
                    station: &key.0,
                    point: open.station.as_deref().map(CdrPoint::of),
                };
                match self.issue(data, retail.as_ref()) {
                    Ok(deliveries) => deliveries,
                    Err(error) => {
                        facts.push(refuse(
                            vec![format!(
                                "could not encode the settled record for delivery: {error}"
                            )],
                            Vec::new(),
                        ));
                        return facts;
                    }
                }
            }
            (Acceptance::Stored, None) => {
                tracing::warn!(
                    key = %record_key,
                    "settled with no provider named, so nobody is owed this record"
                );
                Vec::new()
            }
            _ => Vec::new(),
        };

        facts.push(Event::Settled {
            at,
            station: key.0.clone(),
            transaction: key.1.clone(),
            cdr: Box::new(cdr),
            outcome,
            deliveries,
        });
        facts
    }

    /// A record as the deliveries it owes.
    pub(crate) fn issue<'a>(
        &self,
        data: CdrDelivery<'a>,
        retail: Option<&'a RetailAuthorization>,
    ) -> Result<Vec<Delivery>, String> {
        let key = data.cdr.key.to_string();
        let by = emob_service::Actor::station(data.station).unwrap_or(emob_service::Actor::Timer);
        let cause = emob_events::envelope::Cause::by(&by);
        let event = self
            .emitter
            .event(
                key.clone(),
                &emob_events::cdr::ISSUED,
                format!("session/{key}"),
                &cause,
                self.now(),
                data,
            )
            .map_err(|error| error.to_string())?
            .about(format!("cdr/{key}"));
        encode_deliveries(event, retail, &self.subscribers).map_err(|error| error.to_string())
    }

    /// Read both identities from the transaction's recorded authorization.
    fn payer_for(&self, key: &Key) -> Option<(Presented, Option<RetailAuthorization>)> {
        let folded = lock(&self.folded);
        let answer = folded.state().authorized.get(key)?;
        Some((
            answer.token.clone()?,
            answer
                .retail
                .as_ref()
                .map(|scope| &scope.authorization)
                .filter(|binding| binding.is_well_formed())
                .cloned(),
        ))
    }

    /// Compare every claimed key against the registry, and report a mismatch.
    ///
    /// A station sends its own public key beside each signed value `[OCA SMV §3.2.2]`, and the
    /// binding that counts travels out of band `[OCMF §Relation of Serial Numbers]`, so the claim
    /// decides nothing. A difference names a meter that was swapped without the registry being
    /// told.
    fn check_claimed_keys(
        &self,
        identity: &Identity,
        transaction: &Transaction,
        assembled: &emob_ocpp::Assembled,
    ) -> Option<Outcome> {
        let Some(Ok(record)) = assembled.records.first().map(ocmf::RecordBuf::record) else {
            return None;
        };
        let registered = self
            .registry
            .key_for_record(&record, assembled.session.started_at)
            .ok()
            .map(|key| key.key.clone());

        for event in &transaction.events {
            for reading in &event.signed {
                let claimed = match reading.value.public_key() {
                    Some(Ok(claimed)) => claimed,
                    // The station sent no key, as most stations do.
                    None => continue,
                    Some(Err(error)) => {
                        return Some(Outcome::UnreadableClaimedKey {
                            identity: identity.to_string(),
                            detail: error.to_string(),
                        });
                    }
                };
                // Compared as keys, not as bytes. The same point can arrive as a bare SEC1
                // encoding, in a `SubjectPublicKeyInfo`, or inside the OCA's `oca:base16:asn1:`
                // envelope.
                let claimed = match ocmf::PublicKey::from_bytes(
                    &claimed.bytes,
                    registered.as_ref().map(ocmf::PublicKey::curve),
                ) {
                    Ok(claimed) => claimed,
                    Err(error) => {
                        return Some(Outcome::UnreadableClaimedKey {
                            identity: identity.to_string(),
                            detail: error.to_string(),
                        });
                    }
                };
                if registered.as_ref() == Some(&claimed) {
                    continue;
                }
                return Some(Outcome::KeyMismatch {
                    identity: identity.to_string(),
                    claimed: hex_of(claimed.sec1_bytes()),
                });
            }
        }
        None
    }

    /// The billing half, for all three versions at once: [`observe_v16`], [`observe_v201`] and
    /// [`observe_v21`] produce the same [`Observed`], and `emob-ocpp` reads the billable event out
    /// of it.
    ///
    /// A [`WarningKind::UnreadableSignedData`] is refused first: a station that declares
    /// `format: SignedData` and sends an unreadable document otherwise looks like one that sends no
    /// signed data. The message is still answered, because an error would only make the station
    /// retry.
    fn bill(
        &self,
        by: &Actor,
        ctx: &Ctx,
        transaction: &str,
        observed: &Observed,
    ) -> Result<(), CallError> {
        let identity = ctx.identity();
        let unreadable: Vec<String> = observed
            .warnings
            .iter()
            .filter(|warning| warning.kind == WarningKind::UnreadableSignedData)
            .map(ToString::to_string)
            .collect();
        if !unreadable.is_empty() {
            self.record(
                by,
                Event::Noted {
                    at: self.now(),
                    closes: None,
                    outcome: Outcome::Refused {
                        identity: identity.to_string(),
                        transaction: transaction.to_owned(),
                        reasons: unreadable,
                        findings: Vec::new(),
                    },
                },
            )?;
        }

        self.hear_soc(identity.as_str(), transaction, &observed.event);
        if let Some(event) = emob_ocpp::kit::event_from(&observed.event) {
            let seq = observed.event.transaction().and_then(|said| said.seq_no);
            self.accept(by, ctx, transaction, event, seq)?;
        }
        Ok(())
    }

    /// What a 1.6 `StatusNotification` says about the charge under way: the
    /// vehicle or the point suspended it, or it goes on `[OCPP 1.6 §4.9]`. The
    /// occupancy fee `[AFIR Art. 5(4)]` needs it, and 1.6 says it nowhere else.
    fn said_1_6(
        &self,
        by: &Actor,
        ctx: &Ctx,
        note: &v1_6::StatusNotificationRequest,
    ) -> Result<(), CallError> {
        let status = v1_6::CsRequest::StatusNotification(note.clone());
        let observed = observe_v16(&status).event;
        let Some(activity) = observed
            .charging_state()
            .and_then(emob_ocpp::kit::activity_from)
        else {
            return Ok(());
        };
        let at = note
            .timestamp
            .map_or_else(|| self.now(), emob_ocpp::kit::instant);
        let transaction = self.with_state(|state| {
            let (key, open) = state
                .open_at(ctx.identity().as_str())
                .find(|(_, open)| open.superseded.is_none())?;
            let events = &open.transaction.events;
            let said = events.iter().rev().find_map(|event| event.activity);
            let since = events.first()?.at;
            (at >= since && said.unwrap_or(emob_core::Activity::Charging) != activity)
                .then(|| key.1.clone())
        });
        let Some(transaction) = transaction else {
            return Ok(());
        };
        let mut event = TransactionEvent::updated(at, Vec::new());
        event.activity = Some(activity);
        self.accept(by, ctx, &transaction, event, None)
    }

    /// The next transaction id for a 1.6 station, journalled before it is handed out, so that no id
    /// is given twice. A start the station sends again, because the answer never reached it, gets
    /// the id it was given.
    fn allocate_1_6_transaction(
        &self,
        by: &Actor,
        station: &str,
        start: journal::Start,
    ) -> Result<i32, CallError> {
        let mut folded = lock(&self.folded);
        if let Some(id) = folded.state().allocated(station, &start) {
            return Ok(id);
        }
        let id = folded.state().next_1_6;
        if id == i32::MAX {
            return Err(CallError::internal("the transaction ID range is exhausted"));
        }
        folded
            .record(
                by,
                Event::Allocated {
                    id,
                    station: station.to_owned(),
                    start,
                },
            )
            .map_err(|error| {
                CallError::internal(format!("could not allocate a transaction ID: {error}"))
            })?;
        Ok(id)
    }
}

/// Serialize private retail attribution only for the estate's billing receiver.
fn encode_deliveries<'a>(
    mut event: CloudEvent<CdrDelivery<'a>>,
    retail: Option<&'a RetailAuthorization>,
    subscribers: &[String],
) -> Result<Vec<Delivery>, serde_json::Error> {
    event.data.retail = None;
    // A partner's bill has no place for energy fed back
    // `[OCPI 2.3.0 mod_cdrs_cdrdimensiontype_enum]`.
    let fed_back = event.data.feed_back.is_some();
    let common = serde_json::to_string(&event)?;
    let billing = if retail.is_some() {
        event.data.retail = retail;
        Some(serde_json::to_string(&event)?)
    } else {
        None
    };
    Ok(Target::ESTATE
        .into_iter()
        .filter(|to| !fed_back || *to == Target::Billd)
        .chain(subscribers.iter().cloned().map(Target::Subscriber))
        .map(|to| Delivery {
            id: event.id.clone(),
            kind: emob_events::cdr::ISSUED.kind.to_owned(),
            body: if to == Target::Billd {
                billing.as_ref().unwrap_or(&common)
            } else {
                &common
            }
            .clone(),
            to,
        })
        .collect())
}

/// The most characters a normal (non-credit) OCPI CDR id carries
/// `[OCPI 2.3.0 §mod_cdrs_cdr_object]`: the field takes 39, and the three
/// beyond 36 are kept for a credit's suffix.
const OCPI_CDR_ID: usize = 36;

/// A record's id: `<station>-<transaction>`, unique because a station never reuses a
/// transaction id. When that is longer than an OCPI CDR id may be, it is `R` and the first 35
/// hex digits of its SHA-256. An OCPP 2.x UUID transaction id alone has 36 characters.
#[must_use]
pub fn record_id(identity: &str, transaction: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let id = format!("{identity}-{transaction}");
    if id.chars().count() <= OCPI_CDR_ID {
        return id;
    }
    let digest = hex::encode(Sha256::digest(id.as_bytes()));
    format!("R{}", &digest[..OCPI_CDR_ID - 1])
}

/// Everything an accepted record was identified by, for [`outcome_of`].
struct Accepted<'a> {
    key: &'a str,
    energy: &'a str,
    retries: usize,
    gap: &'a [[i32; 2]],
    identity: &'a str,
    transaction: &'a str,
}

/// What the ledger's answer means for the operator queue.
///
/// A duplicate is a retry of a record that has settled. It is not a refusal, and counting it as
/// settled again would count its energy twice.
fn outcome_of(acceptance: &Acceptance, record: Accepted<'_>) -> Outcome {
    let refused = |reason: String| Outcome::Refused {
        identity: record.identity.to_owned(),
        transaction: record.transaction.to_owned(),
        reasons: vec![reason],
        findings: Vec::new(),
    };
    match acceptance {
        Acceptance::Stored => Outcome::Settled {
            key: record.key.to_owned(),
            energy: record.energy.to_owned(),
            retries: record.retries,
            gap: record.gap.to_vec(),
        },
        Acceptance::Duplicate => Outcome::AlreadySettled {
            key: record.key.to_owned(),
            energy: record.energy.to_owned(),
        },
        Acceptance::Conflict { difference } => refused(format!(
            "a different record is already settled under {}: {difference}. A partner restating a \
             settled number needs a human, not an upsert",
            record.key
        )),
        // `Acceptance` is `#[non_exhaustive]`; an answer this build does not
        // know is not one it may read as success.
        other => refused(format!(
            "the ledger answered {other:?}, which this build cannot interpret"
        )),
    }
}

/// Lock a mutex, recovering from poisoning.
///
/// The poison flag says a thread died holding the lock and nothing about
/// whether the state still makes sense; the journal is what decides that.
pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The handler behind an `Arc`, so the state outlives the server and a test
/// can read it.
pub struct Shared<J: Journal>(pub Arc<Csmsd<J>>);

impl<J: Journal> Handler for Shared<J> {
    fn on_request(
        &self,
        ctx: Ctx,
        request: IncomingRequest,
    ) -> BoxFuture<'_, Result<Box<RawValue>, CallError>> {
        // Who every fact this message causes is journalled under: the identity the edge
        // authenticated the socket as, never a field of the message. One outside the actor alphabet
        // is refused; the estate already refuses such a station at start.
        let by = Actor::station(&ctx.identity().to_string());
        let span = match &by {
            Ok(actor) => tracing::info_span!("station", actor = %actor),
            Err(_) => tracing::info_span!("station"),
        };
        Box::pin(
            async move {
                let by = by.map_err(|error| CallError::security(error.to_string()))?;
                let queue = ctx
                    .session::<registry::Admitted>()
                    .map(|admitted| Arc::clone(&admitted.queue))
                    .filter(|_| request.action.as_str() != "Heartbeat");
                if let Some(queue) = &queue {
                    queue.heard(std::time::Instant::now());
                }
                self.0.heard(&by, ctx.identity())?;
                let answer = match ctx.version() {
                    Version::V1_6 => self.0.on_v1_6(&by, &ctx, &request).await,
                    Version::V2_0_1 => self.0.on_v2_0_1(&by, &ctx, &request).await,
                    _ => self.0.on_v2_1(&by, &ctx, &request).await,
                };
                if let Some(queue) = &queue {
                    queue.answered(answer.is_ok(), std::time::Instant::now());
                }
                self.0.sites.nudge();
                answer
            }
            .instrument(span),
        )
    }
}

impl<J: Journal> Csmsd<J> {
    async fn on_v1_6(
        &self,
        by: &Actor,
        ctx: &Ctx,
        request: &IncomingRequest,
    ) -> Result<Box<RawValue>, CallError> {
        let action = v1_6::Action::from_wire(&request.action)
            .ok_or_else(|| CallError::not_implemented(&request.action))?;
        let typed = v1_6::CsRequest::decode(action, &request.payload, ctx.decode_options())?;
        match &typed {
            v1_6::CsRequest::StatusNotification(note) if note.connector_id == 1 => {
                self.connector_report(
                    by,
                    ctx.identity(),
                    station::word(&note.status),
                    Some(station::word(&note.error_code)).filter(|code| code != "NoError"),
                    note.timestamp
                        .map(emob_ocpp::kit::instant)
                        .or_else(|| self.undated(ctx)),
                )?;
                self.said_1_6(by, ctx, note)?;
                return ctx.reply(&v1_6::StatusNotificationResponse::new());
            }
            v1_6::CsRequest::BootNotification(boot) => {
                self.booted(
                    by,
                    ctx.identity(),
                    "PowerUp".to_owned(),
                    station::of_v1_6(boot),
                )?;
            }
            v1_6::CsRequest::SignCertificate(asked) => {
                let signed = self.sign_certificate(
                    by,
                    ctx.identity(),
                    &request.action,
                    &asked.csr,
                    certificates::Reply::V1_6,
                )?;
                return ctx.reply(&v1_6::SignCertificateResponse::new(if signed {
                    v1_6::GenericStatus::Accepted
                } else {
                    v1_6::GenericStatus::Rejected
                }));
            }
            v1_6::CsRequest::FirmwareStatusNotification(note) => {
                self.reported(
                    by,
                    ctx.identity(),
                    station::Report::Firmware {
                        status: station::word(&note.status),
                    },
                )?;
                return ctx.reply(&v1_6::FirmwareStatusNotificationResponse::new());
            }
            v1_6::CsRequest::SecurityEventNotification(note) => {
                self.reported(
                    by,
                    ctx.identity(),
                    station::security(&note.r#type, note.tech_info.as_ref()),
                )?;
                return ctx.reply(&v1_6::SecurityEventNotificationResponse::new());
            }
            v1_6::CsRequest::DiagnosticsStatusNotification(_) => {
                return ctx.reply(&v1_6::DiagnosticsStatusNotificationResponse::new());
            }
            v1_6::CsRequest::LogStatusNotification(_) => {
                return ctx.reply(&v1_6::LogStatusNotificationResponse::new());
            }
            _ => {}
        }

        // The provider is asked before anything is billed or allocated an
        // answer: `Authorize`, and again at `StartTransaction`, which carries
        // the idTag the transaction bills against.
        match &typed {
            v1_6::CsRequest::Authorize(authorize) => {
                let answer = self
                    .authorize(by, ctx.identity(), None, &authorize.id_tag)
                    .await?;
                return ctx.reply(&v1_6::AuthorizeResponse::new(v1_6::IdTagInfo::new(
                    authorize::v1_6(answer.status),
                )));
            }
            v1_6::CsRequest::StartTransaction(start) => {
                // 1.6 assigns the id in the *response*, so the CSMS owns it.
                let id = self.allocate_1_6_transaction(
                    by,
                    ctx.identity().as_str(),
                    journal::Start::new(
                        start.connector_id,
                        i64::from(start.meter_start),
                        emob_ocpp::kit::instant(start.timestamp),
                        &start.id_tag,
                    ),
                )?;
                let answer = self
                    .authorize(by, ctx.identity(), Some(id.to_string()), &start.id_tag)
                    .await?;
                if answer.is_accepted() {
                    let observed = observe_v16(&typed);
                    self.bill(by, ctx, &id.to_string(), &observed)?;
                }
                return ctx.reply(&v1_6::StartTransactionResponse::new(
                    v1_6::IdTagInfo::new(authorize::v1_6(answer.status)),
                    id,
                ));
            }
            _ => {}
        }

        let observed = observe_v16(&typed);
        let transaction_id = match &typed {
            v1_6::CsRequest::MeterValues(values) => values.transaction_id,
            v1_6::CsRequest::StopTransaction(stop) => Some(stop.transaction_id),
            _ => None,
        };
        if let Some(id) = transaction_id {
            self.bill(by, ctx, &id.to_string(), &observed)?;
        }
        answer_v1_6(ctx, &typed, self.now())
    }

    async fn on_v2_0_1(
        &self,
        by: &Actor,
        ctx: &Ctx,
        request: &IncomingRequest,
    ) -> Result<Box<RawValue>, CallError> {
        let action = v2_0_1::Action::from_wire(&request.action)
            .ok_or_else(|| CallError::not_implemented(&request.action))?;
        let typed = v2_0_1::CsRequest::decode(action, &request.payload, ctx.decode_options())?;
        match &typed {
            v2_0_1::CsRequest::StatusNotification(note)
                if note.connector_id == 1 && note.evse_id == 1 =>
            {
                self.connector_report(
                    by,
                    ctx.identity(),
                    station::word(&note.connector_status),
                    None,
                    Some(emob_ocpp::kit::instant(note.timestamp)),
                )?;
                ctx.reply(&v2_0_1::StatusNotificationResponse::new())
            }
            v2_0_1::CsRequest::BootNotification(boot) => {
                self.booted(
                    by,
                    ctx.identity(),
                    station::word(&boot.reason),
                    station::of_v2_0_1(boot),
                )?;
                self.show_price(ctx.identity());
                answer_v2_0_1(ctx, &typed, self.now())
            }
            // Only the station's own certificate: a vehicle's or a V2G one
            // comes from its Plug & Charge pool.
            v2_0_1::CsRequest::SignCertificate(asked)
                if asked.certificate_type.as_ref().is_none_or(|kind| {
                    *kind == v2_0_1::CertificateSigningUse::ChargingStationCertificate
                }) =>
            {
                let signed = self.sign_certificate(
                    by,
                    ctx.identity(),
                    &request.action,
                    &asked.csr,
                    certificates::Reply::V2_0_1,
                )?;
                ctx.reply(&v2_0_1::SignCertificateResponse::new(if signed {
                    v2_0_1::GenericStatus::Accepted
                } else {
                    v2_0_1::GenericStatus::Rejected
                }))
            }
            v2_0_1::CsRequest::FirmwareStatusNotification(note) => {
                self.reported(
                    by,
                    ctx.identity(),
                    station::Report::Firmware {
                        status: station::word(&note.status),
                    },
                )?;
                ctx.reply(&v2_0_1::FirmwareStatusNotificationResponse::new())
            }
            v2_0_1::CsRequest::SecurityEventNotification(note) => {
                self.reported(
                    by,
                    ctx.identity(),
                    station::security(&note.r#type, note.tech_info.as_ref()),
                )?;
                ctx.reply(&v2_0_1::SecurityEventNotificationResponse::new())
            }
            v2_0_1::CsRequest::LogStatusNotification(_) => {
                ctx.reply(&v2_0_1::LogStatusNotificationResponse::new())
            }
            v2_0_1::CsRequest::ReservationStatusUpdate(update) => {
                self.reservation_updated(
                    by,
                    ctx.identity(),
                    update.reservation_id,
                    &display::wire(&update.reservation_update_status),
                )?;
                ctx.reply(&v2_0_1::ReservationStatusUpdateResponse::new())
            }
            v2_0_1::CsRequest::Authorize(authorize) => {
                let token = Token {
                    uid: &authorize.id_token.id_token,
                    kind: authorize.id_token.r#type.as_str(),
                    certificate: authorize.certificate.as_deref(),
                };
                let (answer, certificate) = self
                    .authorize_token(by, ctx.identity(), None, token)
                    .await?;
                let mut response = v2_0_1::AuthorizeResponse::new(v2_0_1::IdTokenInfo::new(
                    authorize::v2_0_1(answer.status),
                ));
                if let Some(status) = certificate {
                    response = response.with_certificate_status(status.v2_0_1());
                }
                ctx.reply(&response)
            }
            v2_0_1::CsRequest::TransactionEvent(event) => {
                let transaction = event.transaction_info.transaction_id.clone();
                let asked = match &event.id_token {
                    Some(token)
                        if event.event_type == v2_0_1::TransactionEventEnum::Started
                            || (event.event_type == v2_0_1::TransactionEventEnum::Updated
                                && event.trigger_reason == v2_0_1::TriggerReason::Authorized) =>
                    {
                        let token = Token {
                            uid: &token.id_token,
                            kind: token.r#type.as_str(),
                            certificate: None,
                        };
                        Some(
                            self.authorize_token(
                                by,
                                ctx.identity(),
                                Some(transaction.clone()),
                                token,
                            )
                            .await?
                            .0,
                        )
                    }
                    _ => None,
                };
                let observed = observe_v201(&typed);
                self.bill(by, ctx, &transaction, &observed)?;
                let mut response = v2_0_1::TransactionEventResponse::new();
                if let Some(answer) = asked {
                    response = response.with_id_token_info(v2_0_1::IdTokenInfo::new(
                        authorize::v2_0_1(answer.status),
                    ));
                }
                ctx.reply(&response)
            }
            v2_0_1::CsRequest::GetCertificateStatus(request) => {
                let data = &request.ocsp_request_data;
                let response = match self
                    .certificate_status(
                        ctx.identity(),
                        ocsp::Request {
                            responder: &data.responder_url,
                            hash: data.hash_algorithm.as_str(),
                            issuer_name_hash: &data.issuer_name_hash,
                            issuer_key_hash: &data.issuer_key_hash,
                            serial: &data.serial_number,
                        },
                        5500,
                    )
                    .await
                {
                    Ok(result) => v2_0_1::GetCertificateStatusResponse::new(
                        v2_0_1::GetCertificateStatusEnum::Accepted,
                    )
                    .with_ocsp_result(result),
                    Err(failure) => v2_0_1::GetCertificateStatusResponse::new(
                        v2_0_1::GetCertificateStatusEnum::Failed,
                    )
                    .with_status_info(
                        v2_0_1::StatusInfo::new(failure.code).with_additional_info(failure.reason),
                    ),
                };
                ctx.reply(&response)
            }
            other => answer_v2_0_1(ctx, other, self.now()),
        }
    }

    async fn on_v2_1(
        &self,
        by: &Actor,
        ctx: &Ctx,
        request: &IncomingRequest,
    ) -> Result<Box<RawValue>, CallError> {
        let action = v2_1::Action::from_wire(&request.action)
            .ok_or_else(|| CallError::not_implemented(&request.action))?;
        let typed = v2_1::CsRequest::decode(action, &request.payload, ctx.decode_options())?;
        match &typed {
            v2_1::CsRequest::StatusNotification(note)
                if note.connector_id == 1 && note.evse_id == 1 =>
            {
                self.connector_report(
                    by,
                    ctx.identity(),
                    station::word(&note.connector_status),
                    None,
                    Some(emob_ocpp::kit::instant(note.timestamp)),
                )?;
                ctx.reply(&v2_1::StatusNotificationResponse::new())
            }
            v2_1::CsRequest::BootNotification(boot) => {
                self.booted(
                    by,
                    ctx.identity(),
                    station::word(&boot.reason),
                    station::of_v2_1(boot),
                )?;
                self.show_price(ctx.identity());
                answer_v2_1(ctx, &typed, self.now())
            }
            // Only the station's own certificate: a vehicle's or a V2G one
            // comes from its Plug & Charge pool.
            v2_1::CsRequest::SignCertificate(asked)
                if asked.certificate_type.as_ref().is_none_or(|kind| {
                    *kind == v2_1::CertificateSigningUse::ChargingStationCertificate
                }) =>
            {
                let signed = self.sign_certificate(
                    by,
                    ctx.identity(),
                    &request.action,
                    &asked.csr,
                    certificates::Reply::V2_1(asked.request_id),
                )?;
                ctx.reply(&v2_1::SignCertificateResponse::new(if signed {
                    v2_1::GenericStatus::Accepted
                } else {
                    v2_1::GenericStatus::Rejected
                }))
            }
            v2_1::CsRequest::FirmwareStatusNotification(note) => {
                self.reported(
                    by,
                    ctx.identity(),
                    station::Report::Firmware {
                        status: station::word(&note.status),
                    },
                )?;
                ctx.reply(&v2_1::FirmwareStatusNotificationResponse::new())
            }
            v2_1::CsRequest::SecurityEventNotification(note) => {
                self.reported(
                    by,
                    ctx.identity(),
                    station::security(&note.r#type, note.tech_info.as_ref()),
                )?;
                ctx.reply(&v2_1::SecurityEventNotificationResponse::new())
            }
            v2_1::CsRequest::LogStatusNotification(_) => {
                ctx.reply(&v2_1::LogStatusNotificationResponse::new())
            }
            v2_1::CsRequest::ReservationStatusUpdate(update) => {
                self.reservation_updated(
                    by,
                    ctx.identity(),
                    update.reservation_id,
                    &display::wire(&update.reservation_update_status),
                )?;
                ctx.reply(&v2_1::ReservationStatusUpdateResponse::new())
            }
            v2_1::CsRequest::Authorize(authorize) => {
                let token = Token {
                    uid: &authorize.id_token.id_token,
                    kind: authorize.id_token.r#type.as_str(),
                    certificate: authorize.certificate.as_deref(),
                };
                let (answer, certificate) = self
                    .authorize_token(by, ctx.identity(), None, token)
                    .await?;
                let mut response = v2_1::AuthorizeResponse::new(v2_1::IdTokenInfo::new(
                    authorize::v2_1(answer.status),
                ));
                if self.feed_back.at(ctx.identity().as_str()).is_some() {
                    response = response
                        .with_allowed_energy_transfer(emob_ocpp::feed_back::allowed_transfer());
                }
                if let Some(status) = certificate {
                    response = response.with_certificate_status(status.v2_1());
                }
                ctx.reply(&response)
            }
            v2_1::CsRequest::NotifyEVChargingNeeds(note) => {
                self.car_needs(by, ctx.identity().as_str(), &note.charging_needs)?;
                // The car charges as it likes; an order to feed back comes when
                // somebody planned one.
                ctx.reply(&v2_1::NotifyEVChargingNeedsResponse::new(
                    v2_1::NotifyEVChargingNeedsStatus::NoChargingProfile,
                ))
            }
            v2_1::CsRequest::NotifySettlement(note) => {
                let receipt = self.payment(by, ctx.identity(), note)?;
                let mut response = v2_1::NotifySettlementResponse::new();
                if let Some(url) = receipt {
                    response = response.with_receipt_url(url);
                }
                ctx.reply(&response)
            }
            v2_1::CsRequest::TransactionEvent(event) => {
                let transaction = event.transaction_info.transaction_id.clone();
                let asked = match &event.id_token {
                    Some(token)
                        if event.event_type == v2_1::TransactionEventEnum::Started
                            || (event.event_type == v2_1::TransactionEventEnum::Updated
                                && event.trigger_reason == v2_1::TriggerReason::Authorized) =>
                    {
                        let token = Token {
                            uid: &token.id_token,
                            kind: token.r#type.as_str(),
                            certificate: None,
                        };
                        Some(
                            self.authorize_token(
                                by,
                                ctx.identity(),
                                Some(transaction.clone()),
                                token,
                            )
                            .await?
                            .0,
                        )
                    }
                    _ => None,
                };
                let observed = observe_v21(&typed);
                self.bill(by, ctx, &transaction, &observed)?;
                let mut response = v2_1::TransactionEventResponse::new();
                if let Some(answer) = asked {
                    response = response
                        .with_id_token_info(v2_1::IdTokenInfo::new(authorize::v2_1(answer.status)));
                }
                ctx.reply(&response)
            }
            v2_1::CsRequest::GetCertificateStatus(request) => {
                let data = &request.ocsp_request_data;
                let response = match self
                    .certificate_status(
                        ctx.identity(),
                        ocsp::Request {
                            responder: &data.responder_url,
                            hash: data.hash_algorithm.as_str(),
                            issuer_name_hash: &data.issuer_name_hash,
                            issuer_key_hash: &data.issuer_key_hash,
                            serial: &data.serial_number,
                        },
                        18000,
                    )
                    .await
                {
                    Ok(result) => v2_1::GetCertificateStatusResponse::new(
                        v2_1::GetCertificateStatusEnum::Accepted,
                    )
                    .with_ocsp_result(result),
                    Err(failure) => v2_1::GetCertificateStatusResponse::new(
                        v2_1::GetCertificateStatusEnum::Failed,
                    )
                    .with_status_info(
                        v2_1::StatusInfo::new(failure.code).with_additional_info(failure.reason),
                    ),
                };
                ctx.reply(&response)
            }
            other => answer_v2_1(ctx, other, self.now()),
        }
    }
}

/// Holds a station's place in [`Csmsd::reserving`] until the reservation is a
/// fact or a refusal.
struct Reserving<'a> {
    asked: &'a Mutex<std::collections::BTreeSet<String>>,
    station: String,
}

impl<'a> Reserving<'a> {
    fn of<J: Journal>(csmsd: &'a Csmsd<J>, station: &str) -> Option<Self> {
        lock(&csmsd.reserving)
            .insert(station.to_owned())
            .then(|| Self {
                asked: &csmsd.reserving,
                station: station.to_owned(),
            })
    }
}

impl Drop for Reserving<'_> {
    fn drop(&mut self) {
        lock(self.asked).remove(&self.station);
    }
}

/// An OCPP 2.x token as the station presented it.
#[derive(Clone, Copy)]
struct Token<'a> {
    uid: &'a str,
    kind: &'a str,
    certificate: Option<&'a str>,
}

/// A protocol retry uses the first decision this station recorded for the transaction.
fn prior_authorization(state: &State, key: &Key, uid: &str) -> Option<Answer> {
    if let Some(first) = state.authorized.get(key) {
        if first.paid_at_station {
            return Some(first.clone());
        }
        let same = first.token.as_ref().is_some_and(|token| {
            token.uid == uid || (first.retail.is_some() && token.uid.eq_ignore_ascii_case(uid))
        });
        return Some(if same {
            first.clone()
        } else {
            Answer::invalid("the transaction already has a charging identity")
        });
    }
    if let Some(position) = state.refused.get(key) {
        let first = &state.answers[*position].1;
        // Nobody answered: that refused this message, not the card.
        return (!first.unanswered).then(|| first.clone());
    }
    state
        .investigations
        .has_decision(key)
        .then(|| Answer::invalid("the transaction is already closed"))
}

/// A key as hex, for an operator comparing it against a cabinet.
fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// The instant a station is told in `BootNotification` and `Heartbeat`: this CSMS's clock. A
/// station sets its own clock from it, and its transactions and meter values are dated by that.
fn current_time(now: time::OffsetDateTime) -> DateTime {
    now.to_offset(time::UtcOffset::UTC)
        .replace_nanosecond(0)
        .ok()
        .and_then(|instant| {
            instant
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .and_then(|text| DateTime::parse(&text).ok())
        .unwrap_or(DateTime::UNIX_EPOCH)
}

/// The 1.6 replies that need no decision.
fn answer_v1_6(
    ctx: &Ctx,
    request: &v1_6::CsRequest,
    now: time::OffsetDateTime,
) -> Result<Box<RawValue>, CallError> {
    match request {
        v1_6::CsRequest::BootNotification(_) => ctx.reply(&v1_6::BootNotificationResponse::new(
            v1_6::RegistrationStatus::Accepted,
            current_time(now),
            HEARTBEAT_SECS,
        )),
        v1_6::CsRequest::Heartbeat(_) => {
            ctx.reply(&v1_6::HeartbeatResponse::new(current_time(now)))
        }
        v1_6::CsRequest::StatusNotification(_) => {
            ctx.reply(&v1_6::StatusNotificationResponse::new())
        }
        v1_6::CsRequest::MeterValues(_) => ctx.reply(&v1_6::MeterValuesResponse::new()),
        v1_6::CsRequest::StopTransaction(_) => ctx.reply(&v1_6::StopTransactionResponse::new()),
        other => Err(CallError::not_supported(other.action().as_str())),
    }
}

/// The 2.0.1 replies that need no decision.
fn answer_v2_0_1(
    ctx: &Ctx,
    request: &v2_0_1::CsRequest,
    now: time::OffsetDateTime,
) -> Result<Box<RawValue>, CallError> {
    match request {
        v2_0_1::CsRequest::BootNotification(_) => {
            ctx.reply(&v2_0_1::BootNotificationResponse::new(
                current_time(now),
                HEARTBEAT_SECS,
                v2_0_1::RegistrationStatus::Accepted,
            ))
        }
        v2_0_1::CsRequest::Heartbeat(_) => {
            ctx.reply(&v2_0_1::HeartbeatResponse::new(current_time(now)))
        }
        v2_0_1::CsRequest::StatusNotification(_) => {
            ctx.reply(&v2_0_1::StatusNotificationResponse::new())
        }
        // A reading outside a transaction bills nothing — a transaction's
        // readings arrive in `TransactionEvent` — but the station is owed its
        // answer `[OCPP 2.0.1 Part 2 §J01]`, or it retries the message.
        v2_0_1::CsRequest::MeterValues(_) => ctx.reply(&v2_0_1::MeterValuesResponse::new()),
        // A defined `Failed`, not a protocol error, so the station
        // falls back to what it holds.
        v2_0_1::CsRequest::Get15118EVCertificate(_) => ctx.reply(
            &v2_0_1::Get15118EVCertificateResponse::new(
                v2_0_1::Iso15118EVCertificateStatus::Failed,
                "",
            )
            .with_status_info(
                v2_0_1::StatusInfo::new("NoContractService")
                    .with_additional_info("this CSMS installs no contract certificates"),
            ),
        ),
        other => Err(CallError::not_supported(other.action().as_str())),
    }
}

/// The 2.1 replies that need no decision.
fn answer_v2_1(
    ctx: &Ctx,
    request: &v2_1::CsRequest,
    now: time::OffsetDateTime,
) -> Result<Box<RawValue>, CallError> {
    match request {
        v2_1::CsRequest::BootNotification(_) => ctx.reply(&v2_1::BootNotificationResponse::new(
            current_time(now),
            HEARTBEAT_SECS,
            v2_1::RegistrationStatus::Accepted,
        )),
        v2_1::CsRequest::Heartbeat(_) => {
            ctx.reply(&v2_1::HeartbeatResponse::new(current_time(now)))
        }
        v2_1::CsRequest::StatusNotification(_) => {
            ctx.reply(&v2_1::StatusNotificationResponse::new())
        }
        // A reading outside a transaction bills nothing — a transaction's
        // readings arrive in `TransactionEvent` — but the station is owed its
        // answer `[OCPP 2.0.1 Part 2 §J01]`, or it retries the message.
        v2_1::CsRequest::MeterValues(_) => ctx.reply(&v2_1::MeterValuesResponse::new()),
        // A defined `Failed`, not a protocol error, so the station
        // falls back to what it holds.
        v2_1::CsRequest::Get15118EVCertificate(_) => ctx.reply(
            &v2_1::Get15118EVCertificateResponse::new(
                v2_1::Iso15118EVCertificateStatus::Failed,
                "",
            )
            .with_status_info(
                v2_1::StatusInfo::new("NoContractService")
                    .with_additional_info("this CSMS installs no contract certificates"),
            ),
        ),
        other => Err(CallError::not_supported(other.action().as_str())),
    }
}

/// What a display call came to, as one word for the log line.
fn display_status(
    outcome: Result<Result<String, ocpp_kit::engine::CallFailure>, tokio::time::error::Elapsed>,
) -> String {
    match outcome {
        Ok(Ok(status)) => status,
        Ok(Err(failure)) => display::failure_name(&failure).to_owned(),
        Err(_) => "no answer".to_owned(),
    }
}

impl<J: Journal> edge::Registry for Csmsd<J> {
    fn admit(&self, identity: &str) -> Option<(ChargePoint, emob_service::estate::Station)> {
        let station = self.registered(identity)?;
        let point = registry::charge_point(&station, &self.tariffs)?;
        Some((point, station))
    }

    fn presented(&self, identity: &str, certificate: certificates::StationCertificate) {
        if self
            .with_state(|state| state.stations.get(identity)?.certificate.clone())
            .is_some_and(|(last, _)| last == certificate)
        {
            return;
        }
        // The handshake holds, whether or not the journal takes the note.
        if let Err(error) = Actor::station(identity)
            .map_err(|error| error.to_string())
            .and_then(|by| {
                self.record(
                    &by,
                    Event::CertificatePresented {
                        station: identity.to_owned(),
                        certificate,
                        at: self.now(),
                    },
                )
                .map_err(|error| error.to_string())
            })
        {
            tracing::error!(station = identity, %error, "a station's certificate is not recorded");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record<'a>() -> Accepted<'a> {
        Accepted {
            key: "DE*ABC/CP-1-42",
            energy: "0.636 kWh",
            retries: 2,
            gap: &[],
            identity: "CP-1",
            transaction: "42",
        }
    }

    #[test]
    fn a_record_id_fits_an_ocpi_cdr_and_a_short_one_is_unchanged() {
        assert_eq!(record_id("CP-1", "17"), "CP-1-17");
        let uuid = "3fa85f64-5717-4562-b3fc-2c963f66afa6";
        let long = record_id("ET-ROAM-4F8DBA", uuid);
        assert_eq!(long.len(), 36);
        assert!(long.starts_with('R'));
        assert_eq!(long, record_id("ET-ROAM-4F8DBA", uuid), "deterministic");
        assert_ne!(
            long,
            record_id("ET-ROAM-4F8DBB", uuid),
            "one id per session"
        );
    }

    #[test]
    fn a_retry_is_a_settled_record_rather_than_a_refused_session() {
        // A record the ledger already holds is a retry on a flaky link, not a refusal.
        let outcome = outcome_of(&Acceptance::Duplicate, record());
        assert!(
            matches!(
                outcome,
                Outcome::AlreadySettled { ref key, ref energy }
                    if key == "DE*ABC/CP-1-42" && energy == "0.636 kWh"
            ),
            "{outcome:?}"
        );
    }

    #[test]
    fn a_first_offer_settles_and_carries_what_the_link_cost() {
        let outcome = outcome_of(&Acceptance::Stored, record());
        assert!(
            matches!(outcome, Outcome::Settled { retries: 2, .. }),
            "{outcome:?}"
        );
    }

    /// A lost message is reported, and the record still settles.
    ///
    /// The energy is the signed register's; a gap that swallowed a signed value breaks the chain's
    /// pagination. A lost `SuspendedEV` is occupancy this side never knew about `[AFIR Art. 5(4)]`,
    /// so the gap travels with the record.
    #[test]
    fn a_transaction_with_a_hole_in_it_still_settles_and_says_where_the_hole_is() {
        let outcome = outcome_of(
            &Acceptance::Stored,
            Accepted {
                gap: &[[7, 8]],
                ..record()
            },
        );
        let Outcome::Settled { gap, energy, .. } = &outcome else {
            panic!("a gap is not a refusal: the event in hand is real: {outcome:?}");
        };
        assert_eq!(
            gap,
            &[[7, 8]],
            "the seqNos that never arrived travel with it"
        );
        assert_eq!(
            energy, "0.636 kWh",
            "and the energy is unchanged, because it was never the ledger's to begin with"
        );
    }

    #[test]
    fn a_restated_number_is_the_one_answer_that_needs_a_human() {
        let outcome = outcome_of(
            &Acceptance::Conflict {
                difference: "total_energy 0.636 kWh vs 1.200 kWh".to_owned(),
            },
            record(),
        );
        let Outcome::Refused { reasons, .. } = outcome else {
            panic!("a conflict is the refusal: {outcome:?}");
        };
        assert!(reasons[0].contains("needs a human"), "{reasons:?}");
        assert!(reasons[0].contains("0.636 kWh vs 1.200 kWh"), "{reasons:?}");
    }
}

/// What a station's token type and forwarded certificate decide.
#[cfg(test)]
mod afir_2027 {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use emob_pnc::fixtures::{self, iso20};
    use emob_pnc::{Pool, PoolRegistry, TrustAnchor};
    use emob_service::journal::Memory;

    use super::*;
    use crate::pnc::CertificateStatus;

    const AT: time::OffsetDateTime = time::macros::datetime!(2027-01-04 08:00 UTC);

    /// A provider that accepts every contract, blocks `blocked`, and counts
    /// how often it was asked.
    struct Provider(AtomicUsize);

    impl Authorize for Provider {
        fn ask<'a>(
            &'a self,
            uid: &'a str,
            _evse: Option<&'a emob_core::EvseId>,
        ) -> std::pin::Pin<Box<dyn Future<Output = Answer> + Send + 'a>> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                if uid == "DE8AACA2B3C4D5L-blocked" {
                    return Answer {
                        status: Status::Blocked,
                        ..Answer::invalid("blocked")
                    };
                }
                Answer {
                    status: Status::Accepted,
                    reason: "a contract in force".to_owned(),
                    token: Some(Presented {
                        issuer: PartyId::new("DE", "8AA").unwrap(),
                        uid: uid.to_owned(),
                        token_type: emob_roam::TokenType::AppUser,
                        contract_id: "DE-8AA-CA2B3C4D5-L".parse().unwrap(),
                    }),
                    reference: None,
                    retail: None,
                    authorization_reference: None,
                    // A provider cannot claim either; `from_provider` drops them.
                    contract: None,
                    paid_at_station: true,
                    unanswered: false,
                }
            })
        }
    }

    fn open(pools: PoolRegistry) -> (Arc<Csmsd<Memory>>, Arc<Provider>) {
        let provider = Arc::new(Provider(AtomicUsize::new(0)));
        let csmsd = Csmsd::open(
            PartyId::new("DE", "ABC").unwrap(),
            KeyRegistry::new(),
            Arc::clone(&provider) as Arc<dyn Authorize>,
            Memory::new(),
            emob_core::TimeZone::utc(),
            emob_service::cloudevent::Emitter::new(
                &emob_service::estate::Deployment::new("http://localhost", "test").unwrap(),
                "csmsd",
            ),
        )
        .unwrap()
        .with_clock(Arc::new(|| AT))
        .trusting(pools);
        (Arc::new(csmsd), provider)
    }

    fn pools() -> PoolRegistry {
        PoolRegistry::new()
            .with(
                "v2g",
                Pool::new().with(TrustAnchor::unbounded(
                    fixtures::der(fixtures::ROOT),
                    "test",
                )),
            )
            .with(
                "hubject-20",
                Pool::new().with(TrustAnchor::unbounded(
                    fixtures::der(iso20::HUBJECT_ROOT),
                    "test",
                )),
            )
    }

    fn pem(bodies: &[&str]) -> String {
        bodies
            .iter()
            .map(|b| format!("-----BEGIN CERTIFICATE-----\n{b}\n-----END CERTIFICATE-----\n"))
            .collect()
    }

    async fn ask(
        csmsd: &Csmsd<Memory>,
        transaction: Option<&str>,
        uid: &str,
        kind: &str,
        certificate: Option<&str>,
    ) -> (Answer, Option<CertificateStatus>) {
        let by = Actor::station("CP-1").unwrap();
        let identity = Identity::new("CP-1").unwrap();
        csmsd
            .authorize_token(
                &by,
                &identity,
                transaction.map(str::to_owned),
                Token {
                    uid,
                    kind,
                    certificate,
                },
            )
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_card_paid_at_the_station_starts_ad_hoc_without_asking_a_provider() {
        let (csmsd, provider) = open(PoolRegistry::new());
        for kind in ["DirectPayment", "NoAuthorization"] {
            let transaction = format!("tx-{kind}");
            let (answer, certificate) =
                ask(&csmsd, Some(&transaction), "PSP-4711", kind, None).await;
            assert!(answer.is_accepted(), "{}", answer.reason);
            assert!(answer.authorization().is_ad_hoc());
            assert_eq!(certificate, None);
            // The station repeats the start: the first decision stands.
            let (again, _) = ask(&csmsd, Some(&transaction), "PSP-4711", kind, None).await;
            assert_eq!(again, answer);
        }
        assert_eq!(
            provider.0.load(Ordering::SeqCst),
            0,
            "no provider was asked"
        );
    }

    // 053-afir-2027-at-the-station/SR-403
    #[tokio::test]
    async fn a_contract_of_either_generation_authorises_plug_and_charge() {
        let (csmsd, provider) = open(pools());
        for chain in [
            pem(&[
                fixtures::CONTRACT,
                fixtures::MO_SUB_CA_2,
                fixtures::MO_SUB_CA_1,
            ]),
            pem(&[iso20::HUBJECT_CONTRACT, iso20::HUBJECT_MO_SUB_CA]),
        ] {
            let (answer, certificate) =
                ask(&csmsd, None, "DE8AACA2B3C4D5L", "eMAID", Some(&chain)).await;
            assert_eq!(
                certificate,
                Some(CertificateStatus::Accepted),
                "{}",
                answer.reason
            );
            assert!(
                !answer.paid_at_station,
                "a provider cannot claim a card payment"
            );
            let authorization = answer.authorization();
            assert_eq!(authorization.path, emob_session::AuthPath::PlugAndCharge);
        }
        let generations: Vec<_> = csmsd.with_state(|state| {
            state
                .answers
                .iter()
                .filter_map(|(_, answer)| answer.contract.as_ref().map(|c| c.generation))
                .collect()
        });
        assert_eq!(
            generations,
            [emob_pnc::Generation::Iso2, emob_pnc::Generation::Iso20],
            "the journal says which rules each contract was judged under"
        );
        assert_eq!(provider.0.load(Ordering::SeqCst), 2);
    }

    // 053-afir-2027-at-the-station/SR-401
    // 053-afir-2027-at-the-station/SR-402
    #[tokio::test]
    async fn a_refused_certificate_never_reaches_the_provider() {
        let (csmsd, provider) = open(pools());
        let chain = pem(&[
            fixtures::CONTRACT,
            fixtures::MO_SUB_CA_2,
            fixtures::MO_SUB_CA_1,
        ]);
        let (answer, certificate) =
            ask(&csmsd, None, "DE8AAOTHERC0NTRACT", "eMAID", Some(&chain)).await;
        assert_eq!(answer.status, Status::Invalid);
        assert_eq!(certificate, Some(CertificateStatus::CertChainError));
        assert!(
            answer.reason.contains("DE8AACA2B3C4D5L"),
            "{}",
            answer.reason
        );

        let (none, _) = open(PoolRegistry::new());
        let (answer, certificate) =
            ask(&none, None, "DE8AACA2B3C4D5L", "eMAID", Some(&chain)).await;
        assert_eq!(certificate, Some(CertificateStatus::CertChainError));
        assert!(answer.reason.contains("trusts no Plug & Charge pool"));
        assert_eq!(provider.0.load(Ordering::SeqCst), 0);
    }

    // 053-afir-2027-at-the-station/SR-404
    #[test]
    fn a_settled_payment_is_found_by_its_transaction_once() {
        let mut state = State::new(emob_core::TimeZone::utc());
        let payment = journal::Payment {
            psp_ref: "PSP-1".into(),
            status: "Settled".into(),
            amount: rust_decimal::Decimal::new(1234, 2),
            settled_at: AT,
            transaction: Some("tx".into()),
        };
        for _ in 0..2 {
            journal::apply(
                &mut state,
                Event::Paid {
                    station: "CP-1".into(),
                    payment: payment.clone(),
                    at: AT,
                },
            );
        }
        assert_eq!(state.payments.len(), 1);
        assert_eq!(
            state.paid_for(&("CP-1".into(), "tx".into())),
            Some(&payment)
        );
        assert_eq!(state.paid_for(&("CP-2".into(), "tx".into())), None);
    }
}
