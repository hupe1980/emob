//! `roamd`: the roaming node. It sends a record to the partner that pays it, tracks what
//! came back, and judges the records that arrive.
//!
//! The documents are `emob-roam`'s: [`emob_roam::ocpi::cdr::to_ocpi`] writes a record as
//! OCPI 2.3.0, [`dispatch::Dispatcher::render`] in the version its partner registered in,
//! and [`emob_roam::from_ocpi`] reads a partner's document, **unpriced**. This crate
//! keeps the ledger of what was sent to whom, and what came back:
//!
//! - [`Roamd::consign`] routes a record to the card's issuer, the partner that allowed
//!   the charge. A record a partner accepted is sealed `[OCPI 2.3.0 §mod_cdrs]`: *"it
//!   cannot be changed or replaced once sent to the eMSP. Changes are simply not allowed.
//!   Instead, a Credit CDR can be sent."* Consigning it again is refused, and so is a
//!   record that replaces it: this node sends no Credit CDR.
//! - [`Roamd::unsettled`] lists the late ones, each against the window *that partner*
//!   agreed to.
//! - [`Node::receive`] judges a record that arrives.
//!
//! # The verdict on a record that arrives
//!
//! [`emob_roam::preflight`] asks OCPI's questions of the **document**,
//! [`emob_roam::from_ocpi`] converts it, and [`emob_cdr::validate()`] asks this side's
//! questions of the **record**. The order matters: a conversion repairs, and the
//! pre-flight finds what it would repair.
//!
//! [`Verdict::Rejected`] means the document is wrong, and the sender can fix and re-send
//! it. [`Verdict::Disputed`] means the document is well formed and the claim does not
//! hold here, which two companies have to settle.
//!
//! # No I/O
//!
//! [`Roamd`] opens no socket and reads no clock. [`Roamd::prepare`] returns the document
//! and the daemon sends it; [`Roamd::accepted`] records a delivery that **succeeded**,
//! with the URL the receiver assigned it. A push that failed leaves the consignment
//! pending.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

use std::collections::BTreeMap;

pub mod cpo;
pub mod daemon;
pub mod dispatch;
pub mod emsp;
pub mod inbound;
pub mod node;
pub mod peering;
pub mod reach;
pub mod receive;

pub use dispatch::{Answer, Dispatcher};
pub use inbound::{Handshake, Inbox};
pub use node::{Event, Node, NodeError};
pub use peering::{Peers, Registration, Registry};

use emob_cdr::{Cdr, CdrKey, CdrLedger};
use emob_core::PartyId;
use emob_roam::{
    Inbound, Partner, PartnerRegistry, Reach, RoamError, RoamingToken, SignedDataPolicy, Wire,
};
use emob_service::caps;

/// Where a record has got to on its way to the party that will pay it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Queued and not yet answered: never sent, or sent and unacknowledged.
    Pending,
    /// The receiver took it.
    ///
    /// `location` is the URL it returned, mandatory in `[OCPI 2.3.0 §mod_cdrs]` so the
    /// sender can `GET` back what it sent. The OICP leg has none.
    Accepted {
        /// When it was taken.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
        /// Where it now lives in the receiver's system.
        location: Option<String>,
    },
    /// The receiver refused it, and said why.
    ///
    /// A refused record may be corrected and consigned again. An **accepted**
    /// one may not: see [`Roamd::consign`].
    Refused {
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
        /// What the receiver said.
        reason: String,
    },
}

impl Delivery {
    /// Whether the receiver has taken this record.
    #[must_use]
    pub const fn is_accepted(&self) -> bool {
        matches!(self, Self::Accepted { .. })
    }
}

/// One body a record left as.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Sent {
    /// The OCPI version it was written in.
    pub version: ocpi_kit::VersionNumber,
    /// The SHA-256 of the bytes, in hex.
    pub digest: String,
    /// What the crossings lost: `to_ocpi`'s notes, then the kit's for the
    /// version.
    pub loss: Vec<emob_roam::Note>,
}

/// One record on its way to one partner.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Consignment {
    /// Which record.
    pub key: CdrKey,
    /// Who it is addressed to, and whether a hub decides the rest.
    pub reach: Reach,
    /// Which wire it goes out on — a fact about the partner, not about the
    /// record.
    pub wire: Wire,
    /// When the session it records ended, which is when the settlement window
    /// starts running.
    #[serde(with = "time::serde::rfc3339")]
    pub ended_at: time::OffsetDateTime,
    /// Where it has got to.
    pub delivery: Delivery,
    /// The record this one supersedes, for the replacement half of a
    /// correction.
    pub supersedes: Option<CdrKey>,
}

impl Consignment {
    /// The party the document is actually sent to.
    #[must_use]
    pub const fn recipient(&self) -> &emob_core::PartyId {
        self.reach.recipient()
    }
}

/// Why a record could not be consigned to anybody.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DispatchError {
    /// The record names no contract this registry can route.
    #[error(transparent)]
    Roam(#[from] RoamError),

    /// A record already accepted by its partner was consigned again.
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]`: *"Because a CDR is for billing purposes, it cannot be
    /// changed or replaced once sent to the eMSP. Changes are simply not allowed.
    /// Instead, a Credit CDR can be sent."*
    #[error(
        "{key} was accepted by {recipient} at {at} and a CDR cannot be changed or replaced once \
         sent [OCPI 2.3.0 §mod_cdrs]: send the Credit CDR that reverses it, then the replacement"
    )]
    AlreadyAccepted {
        /// Which record.
        key: String,
        /// Who took it.
        recipient: String,
        /// When.
        at: time::OffsetDateTime,
    },

    /// A replacement was consigned for a record its partner has.
    ///
    /// *"the CPO has to send a Credit CDR for the first CDR … **After having sent the
    /// Credit CDR**, the CPO can send a new CDR with a new unique ID"*. This node sends
    /// no Credit CDR, so the partner would have two records for one session.
    #[error(
        "{key} supersedes {superseded}, which its partner has: [OCPI 2.3.0 §mod_cdrs] sends a \
         Credit CDR first, and this node sends none, so the partner would hold two records for one \
         session"
    )]
    NotReversed {
        /// The replacement.
        key: String,
        /// What it replaces.
        superseded: String,
    },

    /// The consignment is owed on the other wire.
    ///
    /// The protocol is a field of the partner, not read off its role: Hubject is a hub
    /// and speaks OICP, GIREVE is a hub and speaks OCPI.
    #[error("{recipient} is reached over {expected} and this is the {offered} document")]
    WrongWire {
        /// Who.
        recipient: String,
        /// The wire the registry records.
        expected: Wire,
        /// The one the caller reached for.
        offered: Wire,
    },

    /// The record was never consigned, so there is nothing to prepare or record
    /// a delivery against.
    #[error("{key} was never consigned to anybody")]
    NotConsigned {
        /// Which record.
        key: String,
    },
}

/// A record whose partner agreed to have it by now and does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsettled {
    /// Which record.
    pub key: CdrKey,
    /// Who is owed it.
    pub recipient: emob_core::PartyId,
    /// The window that partner agreed to.
    pub agreed: time::Duration,
    /// How far past it this record is.
    pub overdue_by: time::Duration,
    /// Whether it was refused, and what the receiver said.
    pub refused: Option<String>,
}

impl core::fmt::Display for Unsettled {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(
            f,
            "{} has not been accepted by {} and their agreed window of {} hours ran out {} hours \
             ago",
            self.key,
            self.recipient,
            self.agreed.whole_hours(),
            self.overdue_by.whole_hours(),
        )?;
        match &self.refused {
            Some(reason) => write!(
                f,
                ": they refused it — {reason}. A refused record may be corrected and sent again"
            ),
            None => write!(
                f,
                ". `[OCPI 2.3.0 §mod_cdrs]` leaves the cadence to the agreement between the two \
                 parties, and this one is past it: the session is delivered, settled on this side, \
                 and unbilled"
            ),
        }
    }
}

/// What is to be done with a record a partner sent.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Verdict {
    /// The document holds up and the record is new. Settle it.
    Accepted(Box<Inbound>),

    /// The document holds up and the **record** does not, on this side's rules: signed
    /// records that do not verify here, a price computed for a quantity the record does
    /// not state, minutes charged that its own periods do not account for.
    ///
    /// Not a retry, unlike [`Self::Rejected`]: two companies have to settle it.
    Disputed {
        /// Which record.
        key: CdrKey,
        /// Everything that does not hold, at once.
        reasons: Vec<String>,
    },

    /// A record with this key is already held, unchanged.
    ///
    /// Idempotent: a partner that re-sends after a timeout has not created a second
    /// session.
    Duplicate {
        /// Which record.
        key: CdrKey,
    },

    /// A record with this key is already held and this one says something different.
    ///
    /// **Never an upsert.** `[OCPI 2.3.0 §mod_cdrs]` does not permit a CDR to be changed
    /// or replaced, so the record already held stands and a person answers the
    /// difference.
    Conflicted {
        /// Which record.
        key: CdrKey,
    },

    /// The document does not answer OCPI's own questions about itself.
    ///
    /// The sender can fix it and send it again.
    Rejected {
        /// Everything wrong with it, at once — a partner integration is
        /// debugged by seeing all of it in one pass.
        reasons: Vec<String>,
    },

    /// The credential that sent it may not push this record here.
    ///
    /// Decided **before** the document is read: every other answer tells the caller
    /// something about a session it may have no business knowing exists.
    Unauthorised {
        /// Why.
        reasons: Vec<String>,
    },
}

/// The roaming node: who this peers with, what has gone out, and what has come
/// in.
#[derive(Debug)]
pub struct Roamd {
    registry: PartnerRegistry,
    /// One entry per record this node owes a partner, keyed the way a CDR is
    /// keyed: a party and an id, because OCPI makes an id unique per party and
    /// two CPOs may each have a CDR `1`.
    outbound: BTreeMap<CdrKey, Consignment>,
    /// The consignments no partner has accepted, by the position they were filed at: what
    /// the operator view pages. An accepted record leaves it for good.
    unaccepted: BTreeMap<u64, CdrKey>,
    /// …and each one's position, to remove it on acceptance.
    position_of: BTreeMap<CdrKey, u64>,
    /// The next position.
    filed: u64,
    /// The **document** for each of those: OCPI 2.3.0, with what `to_ocpi` lost, rendered
    /// once from the session and recorded with the decision.
    ///
    /// [`dispatch::Dispatcher::render`] writes it in the partner's version when it is
    /// sent.
    outbox: BTreeMap<CdrKey, emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>>,
    /// What left for each record: version, digest and loss, once per digest.
    sent: BTreeMap<CdrKey, Vec<Sent>>,
    /// The records partners have sent, for the idempotency a receiver owes.
    inbound: CdrLedger,
    /// The partners' original documents, by owner and case-folded OCPI CDR id.
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]` lets the sender `GET` back what it sent, which is its
    /// document and not this side's canonical model.
    received: BTreeMap<CdrKey, Box<ocpi_kit::v2_3_0::Cdr>>,
    /// The latest of each session a partner's stations run, by owner and id.
    pub(crate) sessions:
        BTreeMap<(emob_core::PartyId, String), ocpi_kit::v2_3_0::sessions::Session>,
    /// The CPO side: partner cards, commands, sessions sent.
    pub(crate) cpo: crate::cpo::Held,
    /// Partner records owed to billing, by key, as signed-event bodies.
    pub(crate) owed: BTreeMap<CdrKey, String>,
    /// The platforms registered with this node, and the bootstrap tokens it has handed
    /// out.
    ///
    /// Journalled state, not configuration: without it every partner ever onboarded would
    /// get a `401` after a restart.
    peers: crate::peering::Peers,
}

impl Roamd {
    /// A partner's session, as it last reported it.
    #[must_use]
    pub fn session(
        &self,
        owner: &emob_core::PartyId,
        id: &str,
    ) -> Option<&ocpi_kit::v2_3_0::sessions::Session> {
        self.sessions.get(&(owner.clone(), id.to_owned()))
    }

    /// The records this node sent, as OCPI 2.3.0 documents, each with the party it went
    /// to: what a partner reads back through the CDRs Sender.
    pub fn sent_records(&self) -> impl Iterator<Item = (&PartyId, &ocpi_kit::v2_3_0::Cdr)> {
        self.outbox.iter().filter_map(|(key, document)| {
            Some((self.outbound.get(key)?.recipient(), &document.value))
        })
    }

    /// Partner records owed to billing, by key.
    pub fn owed(&self) -> impl Iterator<Item = (&CdrKey, &String)> {
        self.owed.iter()
    }

    /// The CPO side: partner cards, commands, sessions sent.
    #[must_use]
    pub const fn cpo(&self) -> &crate::cpo::Held {
        &self.cpo
    }

    /// Every partner session, latest first by owner and id.
    pub fn sessions(
        &self,
    ) -> impl Iterator<Item = (&emob_core::PartyId, &ocpi_kit::v2_3_0::sessions::Session)> {
        self.sessions
            .iter()
            .map(|((owner, _), session)| (owner, session))
    }
}

impl Roamd {
    /// A node that peers with a registry and has sent and received nothing.
    #[must_use]
    pub fn new(registry: PartnerRegistry) -> Self {
        Self {
            registry,
            outbound: BTreeMap::new(),
            unaccepted: BTreeMap::new(),
            position_of: BTreeMap::new(),
            filed: 0,
            outbox: BTreeMap::new(),
            sent: BTreeMap::new(),
            peers: crate::peering::Peers::new(),
            inbound: CdrLedger::new(),
            received: BTreeMap::new(),
            sessions: BTreeMap::new(),
            cpo: crate::cpo::Held::default(),
            owed: BTreeMap::new(),
        }
    }

    /// Who this node peers with.
    #[must_use]
    pub const fn registry(&self) -> &PartnerRegistry {
        &self.registry
    }

    /// The records this node has taken from partners.
    #[must_use]
    pub const fn received(&self) -> &CdrLedger {
        &self.inbound
    }

    /// Address a record to the party that will pay it.
    ///
    /// Routed by the **token's issuer**, the partner that allowed the charge: a direct
    /// peer claiming that issuer wins, then a hub, else [`RoamError::NoRoute`].
    ///
    /// A record the partner **refused** may be corrected and consigned again. Its
    /// consignment stands with the refusal, which [`Self::unsettled`] reports beside the
    /// overdue window.
    ///
    /// # Errors
    ///
    /// [`RoamError::NoRoute`] where nobody claims the token's issuer,
    /// [`DispatchError::AlreadyAccepted`] for a record its partner has already taken,
    /// which is sealed `[OCPI 2.3.0 §mod_cdrs]`, and [`DispatchError::NotReversed`] for a
    /// replacement of such a record.
    pub fn consign(
        &mut self,
        cdr: &Cdr,
        token: &RoamingToken,
    ) -> Result<&Consignment, DispatchError> {
        if let Some(held) = self.outbound.get(&cdr.key)
            && let Delivery::Accepted { at, .. } = held.delivery
        {
            return Err(DispatchError::AlreadyAccepted {
                key: cdr.key.to_string(),
                recipient: held.recipient().to_string(),
                at,
            });
        }

        // Only where the partner **took** the original: for one they refused, or one that
        // never left, there is nothing to reverse.
        if let Some(superseded) = &cdr.supersedes
            && self.was_accepted(superseded)
        {
            return Err(DispatchError::NotReversed {
                key: cdr.key.to_string(),
                superseded: superseded.to_string(),
            });
        }

        // The card's issuer is the partner that allowed the charge: of two partners
        // holding one uid, only that one is sent the record.
        let Some(reach) = self.registry.reach(&token.issuer) else {
            return Err(RoamError::NoRoute {
                issuer: token.issuer.to_string(),
            }
            .into());
        };
        let wire = self
            .registry
            .get(reach.recipient())
            .map_or(Wire::Ocpi, |partner| partner.wire);

        let consignment = Consignment {
            key: cdr.key.clone(),
            reach,
            wire,
            ended_at: cdr.ended_at,
            delivery: Delivery::Pending,
            supersedes: cdr.supersedes.clone(),
        };
        Ok(self.file(consignment))
    }

    /// Build the OCPI 2.3.0 document for a consignment.
    ///
    /// # Errors
    ///
    /// [`DispatchError::NotConsigned`], [`DispatchError::WrongWire`] for a
    /// partner reached over OICP, and everything
    /// [`emob_roam::ocpi::cdr::to_ocpi`] refuses.
    pub fn prepare(
        &self,
        key: &CdrKey,
        cdr: &Cdr,
        context: &emob_roam::ocpi::cdr::Context<'_>,
    ) -> Result<emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>, DispatchError> {
        let partner = self.partner_for(key, Wire::Ocpi)?;
        Ok(emob_roam::ocpi::cdr::to_ocpi(cdr, partner, context)?)
    }

    /// Record that a receiver **took** a record. Call it after the push, never before.
    ///
    /// `location` is the URL the receiver returned `[OCPI 2.3.0 §mod_cdrs]`.
    ///
    /// # Errors
    ///
    /// [`DispatchError::NotConsigned`] for a record nobody addressed.
    pub fn accepted(
        &mut self,
        key: &CdrKey,
        at: time::OffsetDateTime,
        location: Option<String>,
    ) -> Result<(), DispatchError> {
        self.delivered(key, Delivery::Accepted { at, location })
    }

    /// Record that a receiver **refused** a record, and what it said.
    ///
    /// # Errors
    ///
    /// [`DispatchError::NotConsigned`] for a record nobody addressed.
    pub fn refused(
        &mut self,
        key: &CdrKey,
        at: time::OffsetDateTime,
        reason: impl Into<String>,
    ) -> Result<(), DispatchError> {
        self.delivered(
            key,
            Delivery::Refused {
                at,
                reason: reason.into(),
            },
        )
    }

    /// Keep the document a record will go out as.
    ///
    /// Not public: the only lawful moment to render one is when the record is routed, in
    /// `Node::consign`.
    pub(crate) fn hold_document(
        &mut self,
        key: &CdrKey,
        document: emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>,
    ) {
        self.outbox.insert(key.clone(), document);
    }

    /// What left for a record, oldest first: one entry per digest.
    #[must_use]
    pub fn sent(&self, key: &CdrKey) -> &[Sent] {
        self.sent.get(key).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn hold_sent(&mut self, key: &CdrKey, sent: Sent) {
        let held = self.sent.entry(key.clone()).or_default();
        if !held.iter().any(|earlier| earlier.digest == sent.digest) {
            held.push(sent);
        }
    }

    /// The complete accepted OCPI document under its owner and receiver identity.
    #[must_use]
    pub fn document_received(&self, key: &CdrKey) -> Option<&ocpi_kit::v2_3_0::Cdr> {
        self.received.get(key).map(Box::as_ref)
    }

    /// Whether the estate still names the issuer of `card` as an eMSP: a card
    /// handed over under a grant since withdrawn starts nothing.
    pub(crate) fn issues_here(&self, card: &crate::cpo::HeldCard) -> bool {
        card.issuer().is_some_and(|issuer| {
            self.registry
                .get(&issuer)
                .is_some_and(|grant| grant.has_role(emob_core::Role::Emsp))
        })
    }

    /// The platforms registered with this node.
    #[must_use]
    pub const fn peers(&self) -> &crate::peering::Peers {
        &self.peers
    }

    /// …and the same list, to change through `Node` and only through it.
    pub(crate) const fn peers_mut(&mut self) -> &mut crate::peering::Peers {
        &mut self.peers
    }

    /// The OCPI 2.3.0 document for a record, as it was rendered when the record was
    /// routed, with what that crossing lost.
    ///
    /// `None` for a record consigned without one, such as over OICP.
    #[must_use]
    pub fn document(&self, key: &CdrKey) -> Option<&emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>> {
        self.outbox.get(key)
    }

    /// Every consignment, whatever its delivery says.
    pub fn consignments(&self) -> impl Iterator<Item = &Consignment> {
        self.outbound.values()
    }

    /// Every consignment still waiting to be sent, in the order they were keyed.
    ///
    /// **Not** the same as "not accepted": a record the receiver *refused* waits for a
    /// person, not for a socket. [`Self::unsettled`] lists it.
    pub fn pending(&self) -> impl Iterator<Item = &Consignment> {
        self.outbound
            .values()
            .filter(|consignment| matches!(consignment.delivery, Delivery::Pending))
    }

    /// What one record's journey looks like.
    #[must_use]
    pub fn consignment(&self, key: &CdrKey) -> Option<&Consignment> {
        self.outbound.get(key)
    }

    /// The records whose partner agreed to have them by now and does not, the **refused**
    /// ones included: sessions nobody has been billed for.
    ///
    /// Judged against **each partner's own** window: `[OCPI 2.3.0 §mod_cdrs]` makes the
    /// cadence an agreement between the two parties.
    #[must_use]
    pub fn unsettled(&self, now: time::OffsetDateTime) -> Vec<Unsettled> {
        self.outbound
            .values()
            .filter(|consignment| !consignment.delivery.is_accepted())
            .filter_map(|consignment| {
                let agreed = self
                    .registry
                    .get(consignment.recipient())
                    .map_or(emob_roam::DEFAULT_SETTLEMENT_WINDOW, |p| p.settles_within);
                let age = now - consignment.ended_at;
                (age > agreed).then(|| Unsettled {
                    key: consignment.key.clone(),
                    recipient: consignment.recipient().clone(),
                    agreed,
                    overdue_by: age - agreed,
                    refused: match &consignment.delivery {
                        Delivery::Refused { reason, .. } => Some(reason.clone()),
                        Delivery::Pending | Delivery::Accepted { .. } => None,
                    },
                })
            })
            .collect()
    }

    /// Decide what to do with a record a partner sent, changing nothing.
    ///
    /// The credential is asked first, then the document, the conversion and the record
    /// ([`Verdict`]). A caller that may not push this record is answered before the
    /// document is read, because every other answer tells it about a session it may have
    /// no business knowing exists.
    ///
    /// `evidence` is the caller's: producing it means **verifying** the signed records
    /// against this node's own key registry. What to verify comes from
    /// `emob_roam::ocpi::cdr::inbound_payloads`.
    fn evaluate_received(
        &self,
        from: &emob_service::Principal,
        document: &ocpi_kit::v2_3_0::Cdr,
        evidence: Option<emob_cdr::EvidenceRef>,
    ) -> Verdict {
        // 0. The credential, against the party the **document** names: a hub pushes on
        //    behalf of the operators it brokers, and a peer may not push somebody else's
        //    record.
        let owner = match PartyId::new(document.country_code.as_str(), document.party_id.as_str()) {
            Ok(owner) => owner,
            Err(error) => {
                return Verdict::Unauthorised {
                    reasons: vec![format!(
                        "the document names no party this node can attribute it to: {error}"
                    )],
                };
            }
        };
        if !from.may_act_for(caps::CDR_WRITE, &owner) {
            return Verdict::Unauthorised {
                reasons: vec![format!(
                    "the credential's own grant does not reach {} on records owned by {owner}",
                    caps::CDR_WRITE
                )],
            };
        }

        // The kit decodes CiString leniently. Every accepted id must fit the
        // receiver's documented receipt format and printable ASCII alphabet.
        if let Err(error) = ocpi_kit::types::Validate::validate(&document.id) {
            return Verdict::Rejected {
                reasons: vec![error.to_string()],
            };
        }

        // 1. The document, asked OCPI's own questions **before** any conversion, because
        //    every conversion repairs something.
        let report = emob_roam::preflight(document, SignedDataPolicy::Optional);
        if !report.is_settleable() {
            return Verdict::Rejected {
                reasons: report.blocking().map(ToString::to_string).collect(),
            };
        }

        // 2. The conversion, which refuses rather than repairs.
        let inbound = match emob_roam::from_ocpi(document, evidence) {
            Ok(crossing) => crossing.into_value_discarding_notes(),
            Err(error) => {
                return Verdict::Rejected {
                    reasons: vec![error.to_string()],
                };
            }
        };

        // 3. This side's questions about the **record**.
        let verdict = emob_cdr::validate(&inbound.cdr);
        if !verdict.is_settleable() {
            return Verdict::Disputed {
                key: inbound.cdr.key.clone(),
                reasons: verdict.blocking().map(ToString::to_string).collect(),
            };
        }

        // …and only then the ledger, which is what makes a retry idempotent and
        // a restatement a conflict rather than an overwrite.
        let key = inbound.cdr.key.clone();
        let receipt = crate::inbound::receipt_key(&key);
        if let Some(original) = self.received.get(&receipt) {
            return if original.as_ref() == document {
                Verdict::Duplicate { key }
            } else {
                Verdict::Conflicted { key }
            };
        }
        match self.inbound.classify(&inbound.cdr) {
            emob_cdr::Acceptance::Stored => Verdict::Accepted(Box::new(inbound)),
            // `Acceptance` is `#[non_exhaustive]`. An outcome this build does not know is
            // never read as "stored": it goes to a person, as a conflict.
            _ => Verdict::Conflicted { key },
        }
    }

    /// The partner a consignment is addressed to, on the wire it is owed on.
    fn partner_for(&self, key: &CdrKey, offered: Wire) -> Result<&Partner, DispatchError> {
        let consignment = self
            .outbound
            .get(key)
            .ok_or_else(|| DispatchError::NotConsigned {
                key: key.to_string(),
            })?;
        if consignment.wire != offered {
            return Err(DispatchError::WrongWire {
                recipient: consignment.recipient().to_string(),
                expected: consignment.wire,
                offered,
            });
        }
        self.registry
            .get(consignment.recipient())
            .ok_or_else(|| DispatchError::NotConsigned {
                key: key.to_string(),
            })
    }

    /// Record one outcome against a consignment.
    ///
    /// An acceptance is terminal: `[OCPI 2.3.0 §mod_cdrs]` seals a record the moment the
    /// eMSP has it, and [`Self::consign`] reads the seal from this delivery. Recording
    /// the **same** outcome again is idempotent.
    fn delivered(&mut self, key: &CdrKey, delivery: Delivery) -> Result<(), DispatchError> {
        let Some(consignment) = self.outbound.get_mut(key) else {
            return Err(DispatchError::NotConsigned {
                key: key.to_string(),
            });
        };
        if let Delivery::Accepted { at, .. } = consignment.delivery
            && !delivery.is_accepted()
        {
            return Err(DispatchError::AlreadyAccepted {
                key: key.to_string(),
                recipient: consignment.recipient().to_string(),
                at,
            });
        }
        consignment.delivery = delivery;
        self.reindex(key);
        Ok(())
    }

    /// Keep a consignment, unless one for the record is already held — which
    /// stands, refusal and all.
    fn file(&mut self, consignment: Consignment) -> &Consignment {
        let key = consignment.key.clone();
        self.outbound.entry(key.clone()).or_insert(consignment);
        self.reindex(&key);
        &self.outbound[&key]
    }

    /// Take back a consignment that was filed and never journalled — its
    /// document could not be built — so memory and the journal agree.
    pub(crate) fn unfile(&mut self, key: &CdrKey) {
        self.outbound.remove(key);
        self.outbox.remove(key);
        if let Some(position) = self.position_of.remove(key) {
            self.unaccepted.remove(&position);
        }
    }

    /// Keep [`Self::unaccepted`] in step with one consignment.
    fn reindex(&mut self, key: &CdrKey) {
        let Some(consignment) = self.outbound.get(key) else {
            return;
        };
        if consignment.delivery.is_accepted() {
            if let Some(position) = self.position_of.remove(key) {
                self.unaccepted.remove(&position);
            }
        } else if !self.position_of.contains_key(key) {
            let position = self.filed;
            self.filed += 1;
            self.position_of.insert(key.clone(), position);
            self.unaccepted.insert(position, key.clone());
        }
    }

    /// The consignments no partner has accepted, with their positions in
    /// ascending order, strictly before `before`.
    #[must_use]
    pub fn unaccepted_before(
        &self,
        before: u64,
    ) -> impl DoubleEndedIterator<Item = (u64, &Consignment)> {
        self.unaccepted
            .range(..before)
            .filter_map(|(position, key)| Some((*position, self.outbound.get(key)?)))
    }

    /// How many consignments no partner has accepted.
    #[must_use]
    pub fn unaccepted_count(&self) -> usize {
        self.unaccepted.len()
    }

    /// Whether a partner has taken this record.
    fn was_accepted(&self, key: &CdrKey) -> bool {
        self.outbound
            .get(key)
            .is_some_and(|consignment| consignment.delivery.is_accepted())
    }
}
