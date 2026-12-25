//! `roamd` — the roaming node: who a record goes to, when it is late, and what
//! to do with one that arrives.
//!
//! # What it decides, and what it must not
//!
//! Both crossings are built and proven. [`emob_roam::ocpi::cdr::to_ocpi`]
//! carries a canonical record onto OCPI 2.3.0, and [`dispatch::Dispatcher::render`]
//! onto the version its partner registered in; [`emob_roam::oicp::cdr::to_oicp`]
//! carries it onto Hubject's wire, where it carries no money at all; [`emob_roam::from_ocpi`] reads
//! a partner's document back, **unpriced**. None of that is here, and none of it
//! could be: a document is what a domain crate says it is.
//!
//! What is here is the half a domain crate cannot have — a **ledger of what was
//! sent to whom, and what came back** — and the four questions that need it:
//!
//! 1. **Who is owed this record?** [`Roamd::consign`], routed to the card's
//!    issuer, the partner that allowed the charge.
//! 2. **May it be sent at all?** A record a partner has already accepted is
//!    sealed: `[OCPI 2.3.0 §mod_cdrs]` says *"it cannot be changed or replaced
//!    once sent to the eMSP. Changes are simply not allowed. Instead, a Credit
//!    CDR can be sent."* Re-consigning one is refused **by name**, and the
//!    correction has an order — see [`Roamd::credit`].
//! 3. **Which of them are late?** [`Roamd::unsettled`], against the window
//!    *that partner* agreed to. Not a constant: the same paragraph makes the
//!    cadence a contract between the two parties, so a node peering with a
//!    monthly settler and a same-day settler has two answers to one question.
//! 4. **What is to be done with a record that arrives?**
//!    [`Roamd::receive`] — accept, dispute, or refuse, with the duplicate and
//!    the restatement told apart because a CDR is never an upsert.
//!
//! # The verdict is three gates, in the order that makes them mean something
//!
//! [`emob_roam::preflight`] asks OCPI's own questions of the **document**;
//! [`emob_roam::from_ocpi`] converts it; [`emob_cdr::validate()`] asks this side's
//! questions of the **record**. Running them in that order is not arrangement,
//! it is the whole design of the read-back: every conversion repairs something,
//! and the pre-flight exists to find what would have been repaired.
//!
//! So the two failures are different answers rather than one error.
//! [`Verdict::Rejected`] is *"your document is wrong"* — the sender can fix it
//! and re-send. [`Verdict::Disputed`] is *"your document is fine and your claim
//! does not hold on our side"*, which is a conversation between two companies
//! and not a retry.
//!
//! # No I/O
//!
//! Nothing here opens a socket or reads a clock. [`Roamd::prepare`] returns the
//! document and the daemon sends it; [`Roamd::accepted`] records a delivery that
//! **succeeded**, with the URL the receiver assigned it — `[OCPI 2.3.0
//! §mod_cdrs]` returns one in the `Location` header precisely so the sender can
//! fetch back what it sent. A push that failed leaves the consignment pending,
//! so it turns up in [`Roamd::unsettled`] rather than being forgotten, which is
//! the whole reason recording a delivery is a separate act from attempting one.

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
use emob_core::{Money, PartyId};
use emob_roam::{
    Inbound, Partner, PartnerRegistry, Reach, RoamError, RoamingToken, SignedDataPolicy, Wire,
};
use emob_service::caps;
use emob_service::policy::{Gate, PolicyError, Resource};

/// Where a record has got to on its way to the party that will pay it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Queued and not yet answered — never sent, or sent and unacknowledged.
    Pending,
    /// The receiver took it.
    ///
    /// `location` is the URL it returned, which `[OCPI 2.3.0 §mod_cdrs]` makes
    /// mandatory on the response precisely so the sender can `GET` back what it
    /// sent. Optional here because the OICP leg has no equivalent.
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

/// One body a record left as (SR-453).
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
    /// Whether this consignment is the **Credit CDR** that reverses another.
    pub credits: Option<CdrKey>,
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

    /// A gate between a record and a price refused it.
    #[error(transparent)]
    Cdr(#[from] emob_cdr::CdrError),

    /// Policies were offered to a node that holds no gate.
    ///
    /// A refusal rather than a quiet `with_policies`: a set loaded into a node
    /// that will not consult it is a grant nobody is enforcing, and the operator
    /// who wrote it has every reason to believe it is in force.
    #[error(
        "this node holds no policy gate, so a policy set loaded into it would decide nothing: \
         build it with `with_policies` first"
    )]
    NoPolicies,

    /// Operator-authored policies that do not hold.
    #[error(transparent)]
    Policy(#[from] PolicyError),

    /// A record already accepted by its partner was consigned again.
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]`: *"Because a CDR is for billing purposes, it
    /// cannot be changed or replaced once sent to the eMSP. Changes are simply
    /// not allowed. Instead, a Credit CDR can be sent."*
    ///
    /// This is the one rule in this service that is about a **ledger of what was
    /// sent** rather than about a document, which is why no crate can hold it:
    /// `emob_roam::ocpi::cdr::to_ocpi_credit` builds the reversal and
    /// `emob_cdr` refuses to bill both halves, and neither of them knows whether
    /// the original ever left the building.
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

    /// A replacement was consigned before the credit that reverses what it
    /// replaces was accepted.
    ///
    /// The order is the specification's: *"the CPO has to send a Credit CDR for
    /// the first CDR … **After having sent the Credit CDR**, the CPO can send a
    /// new CDR with a new unique ID"*. Sent the other way round, the partner
    /// holds two records for one session and settles both until somebody
    /// notices.
    #[error(
        "{key} supersedes {superseded}, and no Credit CDR reversing {superseded} has been accepted \
         yet: [OCPI 2.3.0 §mod_cdrs] sends the reversal first, or the partner holds two records \
         for one session"
    )]
    CreditNotAcceptedYet {
        /// The replacement.
        key: String,
        /// What it replaces.
        superseded: String,
    },

    /// The consignment is owed on the other wire.
    ///
    /// Which protocol a partner is reached on is a field rather than an
    /// inference — Hubject is a hub **and** speaks OICP, GIREVE is a hub and
    /// speaks OCPI — so a caller reaching for the wrong builder is refused here
    /// rather than sending a document the receiver parses none of.
    #[error("{recipient} is reached over {expected} and this is the {offered} document")]
    WrongWire {
        /// Who.
        recipient: String,
        /// The wire the registry records.
        expected: Wire,
        /// The one the caller reached for.
        offered: Wire,
    },

    /// A re-rating produced a record with no price on it.
    ///
    /// Unreachable through [`Roamd::settle`], which prices through
    /// [`Cdr::rerated_with`] — the one door a `Cost` is made through, and it
    /// always makes one. Stated as a refusal rather than defaulted to zero
    /// because the default would be a **number**: `[OCPI 2.3.0 §mod_cdrs]` gives
    /// the obvious placeholder its own meaning, *"0.00 means free of charge"*,
    /// and a settlement that quietly says a session was free is the answer
    /// nobody queries.
    #[error("re-rating {key} produced no price, and a price of zero is a statement")]
    NotRated {
        /// Which record.
        key: String,
    },

    /// The partner's record states no tax, as an OCPI 2.1.1 one cannot, so
    /// what it is owed gross is not in it.
    #[error("{key} states no tax, so what its CPO is owed gross is not known from it")]
    NoGross {
        /// Which record.
        key: String,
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

    /// The document holds up and the **record** does not, on this side's rules.
    ///
    /// Not a retry. The sender's document is well formed and its claim is one
    /// this side cannot settle — signed records that do not verify here, a
    /// price computed for a quantity the record does not state, minutes charged
    /// that its own periods do not account for. That is a conversation between
    /// two companies, and it is a different answer from
    /// [`Self::Rejected`] for exactly that reason.
    Disputed {
        /// Which record.
        key: CdrKey,
        /// Everything that does not hold, at once.
        reasons: Vec<String>,
    },

    /// A record with this key is already held, unchanged.
    ///
    /// Idempotent: a partner that re-sends after a timeout has not created a
    /// second session, and a receiver that treated the retry as one would bill
    /// the driver twice.
    Duplicate {
        /// Which record.
        key: CdrKey,
    },

    /// A record with this key is already held and this one says something
    /// different.
    ///
    /// **Never an upsert.** `[OCPI 2.3.0 §mod_cdrs]` does not permit a CDR to be
    /// changed or replaced, so a restatement under a held id is a partner doing
    /// something the protocol forbids, and the record already held is the one
    /// that stands. This is the event a human answers.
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
    /// # Why it is a sixth answer and why it comes first
    ///
    /// The other five are all things to say to a partner this node accepts
    /// records from: your document is malformed, your claim does not hold, we
    /// have it already. This one is said to a caller that is not that partner,
    /// or is that partner acting outside what an operator granted it — a trial
    /// that has ended, a party whose records this credential does not reach.
    ///
    /// And it is decided **before** the document is read, because the other five
    /// answers are information: telling an unauthorised caller which of its
    /// periods do not sum is telling it about a session it has no business
    /// knowing exists.
    Unauthorised {
        /// Why — the typed model's own sentence, or the policies that decided.
        reasons: Vec<String>,
    },
}

/// What a settled record is worth to each of the two parties.
///
/// # Two numbers, and the difference is the business
///
/// An eMSP owes the **CPO** what the CPO's own document states — that is the
/// claim it accepted — and owes its **driver** its own retail price, which has
/// nothing to do with the CPO's tariff. `emob_roam::from_ocpi` lands the record
/// unpriced for exactly this reason: rebuilding the CPO's price from totals with
/// no unit prices would make this side's validator check its own arithmetic.
///
/// So the pair is stated rather than reconciled, and neither is derived from the
/// other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settlement {
    /// Which record.
    pub key: CdrKey,
    /// What the partner's own document says the session came to, gross.
    pub owed_to_partner: Money,
    /// What this side's retail tariff makes of the same periods, gross.
    pub owed_by_driver: Money,
}

impl Settlement {
    /// What is left between the two, in the record's own currency.
    ///
    /// Negative where the retail price is below what the partner charged, which
    /// is a real and ordinary outcome — a capped consumer tariff over an
    /// expensive ad-hoc session — and not an error.
    ///
    /// # Errors
    ///
    /// [`emob_core::QuantityError`] where the two are not in one currency, which
    /// is a record this side re-rated in a currency the partner did not use.
    pub fn margin(&self) -> Result<Money, emob_core::QuantityError> {
        self.owed_by_driver.checked_sub(self.owed_to_partner)
    }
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
    /// The consignments no partner has accepted yet, by the position they were
    /// filed at — what the operator view pages without walking every record
    /// ever sent (spec 007). An accepted record leaves it for good.
    unaccepted: BTreeMap<u64, CdrKey>,
    /// …and each one's position, to remove it on acceptance.
    position_of: BTreeMap<CdrKey, u64>,
    /// The next position.
    filed: u64,
    /// The **document** for each of those: OCPI 2.3.0, with what `to_ocpi`
    /// lost.
    ///
    /// A transactional outbox holds the message, not a recipe for one: rendered
    /// once from the session, recorded with the decision, and never from a
    /// session that has since been re-rated. The partner's **version** is not
    /// part of it. That is whatever the partner is registered in when the
    /// record is sent, and [`dispatch::render`] writes those bytes then.
    outbox: BTreeMap<CdrKey, emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>>,
    /// What left for each record: version, digest and loss, once per digest.
    sent: BTreeMap<CdrKey, Vec<Sent>>,
    /// The records partners have sent, for the idempotency a receiver owes.
    inbound: CdrLedger,
    /// …and the original documents, indexed by owner and case-folded OCPI CDR id.
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]` makes a Receiver return a `Location` so the
    /// sender can `GET` back what it sent, and what it sent is the partner's
    /// document rather than this side's canonical model. Rebuilding one would
    /// answer a question about their arithmetic with a claim about ours — which
    /// is D324's rule pointed inward: an outbox holds the message, and so does
    /// an inbox.
    received: BTreeMap<CdrKey, Box<ocpi_kit::v2_3_0::Cdr>>,
    /// The latest of each session a partner's stations run, by owner and id.
    pub(crate) sessions:
        BTreeMap<(emob_core::PartyId, String), ocpi_kit::v2_3_0::sessions::Session>,
    /// The CPO side (spec 051): partner cards, commands, sessions sent.
    pub(crate) cpo: crate::cpo::Held,
    /// Partner records owed to billing, by key, as signed-event bodies (spec 043).
    pub(crate) owed: BTreeMap<CdrKey, String>,
    /// What every partner's document is asked about its signed metering data.
    signed_data: SignedDataPolicy,
    /// The platforms registered with this node, and the bootstrap tokens it has
    /// handed out.
    ///
    /// State rather than configuration, and the difference is the whole reason
    /// it is here: a partner registry says *who this node peers with*, which an
    /// operator edits, while a registration is *what this node issued* — a
    /// token a partner is presenting right now. Forgotten, every partner ever
    /// onboarded gets a `401`.
    peers: crate::peering::Peers,
    /// The operator's own policies, where there are any.
    ///
    /// `None` is not "no authorisation": [`Roamd::receive`] applies the typed
    /// ceiling either way, and that is the model every other daemon here uses.
    /// What a gate adds is the half a set of capability patterns cannot say — a
    /// grant that starts on a date, one that ends on one — and the ability to
    /// change it while the node runs.
    policies: Option<Gate>,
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

    /// The records this node sent, as OCPI 2.3.0 documents, each with the
    /// party it went to — what a partner reads back through the CDRs Sender
    /// (spec 051).
    pub fn sent_records(&self) -> impl Iterator<Item = (&PartyId, &ocpi_kit::v2_3_0::Cdr)> {
        self.outbox.iter().filter_map(|(key, document)| {
            Some((self.outbound.get(key)?.recipient(), &document.value))
        })
    }

    /// Partner records owed to billing, by key (spec 043).
    pub fn owed(&self) -> impl Iterator<Item = (&CdrKey, &String)> {
        self.owed.iter()
    }

    /// The CPO side (spec 051): partner cards, commands, sessions sent.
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
            signed_data: SignedDataPolicy::default(),
            policies: None,
        }
    }

    /// Onboard the operator's own policies over this node's peers.
    ///
    /// The half `[OCPI 2.3.0 §mod_credentials]` leaves to the two parties: a
    /// partner arrives while the node runs, and what an operator wants to say
    /// about one is *"charge detail records, until the trial ends"* rather than
    /// a set of dotted capability patterns. See [`emob_service::policy`].
    #[must_use]
    pub fn with_policies(mut self, gate: Gate) -> Self {
        self.policies = Some(gate);
        self
    }

    /// Replace them, without a deploy — which is the whole reason they are text.
    ///
    /// A set that does not validate is refused and the **old one keeps
    /// deciding**: default deny makes an empty policy set a total outage rather
    /// than a degraded state, so a failed reload must not be able to produce
    /// one.
    ///
    /// # Errors
    ///
    /// [`PolicyError`] for text that does not parse or does not hold against the
    /// schema, and [`DispatchError::NoPolicies`] for a node that was never given
    /// a gate — because loading policies into a node that will not consult them
    /// is a grant nobody is enforcing.
    pub fn reload_policies(&mut self, text: &str) -> Result<usize, DispatchError> {
        let gate = self.policies.as_mut().ok_or(DispatchError::NoPolicies)?;
        Ok(gate.reload(text)?)
    }

    /// Whether a credential may act on a record this node holds.
    ///
    /// The typed ceiling always, and the operator's policies as well where there
    /// are any. See [`Self::receive`] for the order and why it is that order.
    ///
    /// # Errors
    ///
    /// The reasons it may not — the typed model's own sentence, the policies
    /// that decided, or anything that could not be evaluated. A list rather than
    /// a boolean because an operator debugging *"why can this partner not push
    /// to us"* is answering a question about a policy set, and the policy that
    /// matched is the answer.
    pub fn may(
        &self,
        principal: &emob_service::Principal,
        capability: &str,
        owner: &PartyId,
        id: &str,
        at: time::OffsetDateTime,
    ) -> Result<(), Vec<String>> {
        let Some(gate) = &self.policies else {
            // The typed model alone, which is the model every other daemon here
            // uses and is not "no authorisation".
            return if principal.may_act_for(capability, owner) {
                Ok(())
            } else {
                Err(vec![format!(
                    "the credential's own grant does not reach {capability} on records owned by \
                     {owner}"
                )])
            };
        };
        let resource = match Resource::of(capability, id, owner.clone()) {
            Ok(resource) => resource,
            Err(error) => return Err(vec![error.to_string()]),
        };
        let verdict = gate.verdict(principal, capability, &resource, at);
        if verdict.allowed() {
            Ok(())
        } else {
            let mut reasons = verdict.reasons().to_vec();
            reasons.extend(verdict.errors().iter().cloned());
            if reasons.is_empty() {
                reasons.push(format!(
                    "no policy grants {capability} on records owned by {owner}"
                ));
            }
            Err(reasons)
        }
    }

    /// Require every inbound document to carry signed metering data.
    ///
    /// A node settling German sessions does `[MessEG §33]`; one peering into
    /// jurisdictions that do not ask should not refuse a lawful record over it.
    #[must_use]
    pub const fn requiring_signed_data(mut self) -> Self {
        self.signed_data = SignedDataPolicy::Required;
        self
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
    /// Routed by the **token's issuer**: the partner whose card it was, which
    /// is the one that allowed the charge. A direct peer claiming that issuer
    /// wins; failing that, a hub; failing that, this is [`RoamError::NoRoute`]
    /// — a record sent to a party that never had the driver is settlement
    /// money leaving for the wrong company.
    ///
    /// # Errors
    ///
    /// [`RoamError::NoRoute`] where nobody claims the token's issuer,
    /// [`DispatchError::AlreadyAccepted`] for a record
    /// its partner has already taken — which is sealed
    /// `[OCPI 2.3.0 §mod_cdrs]` — and [`DispatchError::CreditNotAcceptedYet`]
    /// for a replacement sent before the reversal it depends on.
    ///
    /// # Consigning again keeps what happened
    ///
    /// A record the partner **refused** may be corrected and consigned again —
    /// nothing was settled, so nothing is sealed — and the consignment it
    /// already has is the one that stands, refusal and all. That is deliberate:
    /// the refusal is what [`Self::unsettled`] reports beside the overdue
    /// window, and an operator reading *"past its window, and they said the
    /// total does not match the periods"* is reading one sentence rather than
    /// two records.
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

        // The replacement half of a correction may not overtake its own
        // reversal. `emob_cdr` refuses to bill both halves and `to_ocpi_credit`
        // builds the reversal; neither knows whether it left the building.
        //
        // …and a reversal is owed only where the partner **took** the original.
        // A Credit CDR reverses a record the eMSP has; for one they refused, or
        // one that never left, there is nothing to reverse and no credit will
        // ever be accepted — so requiring one deadlocked the correction of every
        // refused record, against this method's own documented rule that
        // *"nothing was settled, so nothing is sealed"* (D297).
        if let Some(superseded) = &cdr.supersedes
            && self.was_accepted(superseded)
            && !self.credit_accepted_for(superseded)
        {
            return Err(DispatchError::CreditNotAcceptedYet {
                key: cdr.key.to_string(),
                superseded: superseded.to_string(),
            });
        }

        // The card's issuer is the partner that allowed the charge: of two
        // partners holding one uid, only that one is sent the record (SR-448).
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
            credits: None,
        };
        Ok(self.file(consignment))
    }

    /// Address the **Credit CDR** that reverses a record already sent.
    ///
    /// `credit_key` is the reversal's own id, which the specification wants
    /// distinct from the original's — *"the id of the original CDR with
    /// something appended like for example `-C`"*.
    ///
    /// # Errors
    ///
    /// [`DispatchError::NotConsigned`] where the record being reversed was never
    /// sent to anybody, and [`RoamError::NoRoute`] where the reversal cannot be
    /// routed.
    pub fn credit(
        &mut self,
        original: &CdrKey,
        credit_key: CdrKey,
        ended_at: time::OffsetDateTime,
    ) -> Result<&Consignment, DispatchError> {
        let Some(sent) = self.outbound.get(original) else {
            return Err(DispatchError::NotConsigned {
                key: original.to_string(),
            });
        };
        let consignment = Consignment {
            key: credit_key,
            reach: sent.reach.clone(),
            wire: sent.wire,
            ended_at,
            delivery: Delivery::Pending,
            supersedes: None,
            credits: Some(original.clone()),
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

    /// Build the OICP document for a consignment reached through a broker.
    ///
    /// A separate entry point because the wire needs what OCPI does not: the
    /// session identifier **the broker** issued when it authorised the session.
    /// A record carrying an id Hubject never issued is refused with
    /// `SessionIsInvalid`, after the driver has gone.
    ///
    /// # Errors
    ///
    /// [`DispatchError::NotConsigned`], [`DispatchError::WrongWire`] for a
    /// partner reached over OCPI, and everything
    /// [`emob_roam::oicp::cdr::to_oicp`] refuses.
    pub fn prepare_for_broker(
        &self,
        key: &CdrKey,
        cdr: &Cdr,
        context: &emob_roam::oicp::cdr::Context<'_>,
    ) -> Result<emob_roam::Crossing<oicp_kit::cpo::ChargeDetailRecord>, DispatchError> {
        let partner = self.partner_for(key, Wire::Oicp)?;
        Ok(emob_roam::oicp::cdr::to_oicp(cdr, partner, context)?)
    }

    /// Record that a receiver **took** a record.
    ///
    /// Called after the push, never before it. `location` is the URL the
    /// receiver returned, which `[OCPI 2.3.0 §mod_cdrs]` makes mandatory on the
    /// response so that the sender can fetch back what it sent.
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
    /// Not public: the only lawful moment to render one is when the record is
    /// routed, and `Node::consign` is where that happens. A caller that could
    /// replace a document after the account was written would be replacing the
    /// thing the account is about.
    pub(crate) fn hold_document(
        &mut self,
        key: &CdrKey,
        document: emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>,
    ) {
        self.outbox.insert(key.clone(), document);
    }

    /// What left for a record, oldest first: one entry per digest (SR-453).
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

    /// The OCPI 2.3.0 document for a record, as it was rendered when the
    /// record was routed, with what that crossing lost.
    ///
    /// `None` for a record consigned without one, which is the OICP path and a
    /// test that is only about routing.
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
    /// **Not** the same as "not accepted". A record the receiver *refused* is
    /// not waiting for a socket, it is waiting for somebody to decide what was
    /// wrong with it — and a drain loop that re-sent it every tick would push
    /// the same rejected document at a partner until the queue was emptied by
    /// hand. It is still overdue, and [`Self::unsettled`] is where it says so.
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

    /// The records whose partner agreed to have them by now and does not.
    ///
    /// The sharp question, and a different one from [`Self::pending`]: that is
    /// what a socket is owed, this is a session that has been delivered, settled
    /// on this side and never billed to anybody. A record the partner **refused**
    /// is in this list and not in that one — it is overdue and it is not waiting
    /// for a retry. Judged against **each partner's
    /// own** agreed window, because `[OCPI 2.3.0 §mod_cdrs]` makes the cadence
    /// an agreement between the two parties rather than a rule of the protocol.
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

    /// Decide what to do with a record a partner sent.
    ///
    /// **Four** gates in the order that makes them mean something — the
    /// credential, the document, the conversion, the record — and **six**
    /// answers rather than one error: unauthorised, rejected, disputed,
    /// accepted, a duplicate and a conflict. See the module documentation.
    ///
    /// # The credential is asked first, and that is a security property
    ///
    /// The other five answers are *information*. Telling a caller which of its
    /// charging periods do not sum to its total is telling it about a session it
    /// may have no business knowing exists — so a credential that may not push
    /// this record here is answered before the document is read at all.
    ///
    /// The typed ceiling applies whether or not policies are loaded, and a gate
    /// adds the operator's own conditions on top of it. A policy may grant
    /// inside a delegation and may never widen one, which is what keeps a
    /// roaming peer reaching only its own records however the text is written.
    ///
    /// `at` is an argument for the reason every instant here is one: a grant an
    /// operator bounded by a date is a decision somebody will replay.
    ///
    /// `evidence` is the caller's because producing it means **verifying** the
    /// signed records against this node's own key registry, which is
    /// `emob-eichrecht`'s job and needs a registry this service has no business
    /// holding. `emob_roam::ocpi::cdr::inbound_payloads` hands over what to
    /// verify.
    #[must_use]
    pub fn receive(
        &mut self,
        from: &emob_service::Principal,
        document: &ocpi_kit::v2_3_0::Cdr,
        evidence: Option<emob_cdr::EvidenceRef>,
        at: time::OffsetDateTime,
    ) -> Verdict {
        let verdict = self.evaluate_received(from, document, evidence, at);
        if let Verdict::Accepted(inbound) = &verdict {
            self.apply(crate::node::Event::Received {
                cdr: Box::new(inbound.cdr.clone()),
                document: emob_service::journal::Personal::new(
                    inbound.cdr.key.to_string(),
                    Box::new(document.clone()),
                ),
                loss: Vec::new(),
                owed: None,
            });
        }
        verdict
    }

    fn evaluate_received(
        &self,
        from: &emob_service::Principal,
        document: &ocpi_kit::v2_3_0::Cdr,
        evidence: Option<emob_cdr::EvidenceRef>,
        at: time::OffsetDateTime,
    ) -> Verdict {
        // 0. The credential. Read off the document's own party rather than off
        //    the credential, because the question is whose records this is being
        //    pushed *for*: a hub pushes on behalf of the operators it brokers,
        //    and a peer pushing somebody else's record is the leak the whole
        //    authority model exists to prevent.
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
        if let Err(reasons) = self.may(from, caps::CDR_WRITE, &owner, document.id.as_str(), at) {
            return Verdict::Unauthorised { reasons };
        }

        // The kit decodes CiString leniently. Every accepted id must fit the
        // receiver's documented receipt format and printable ASCII alphabet.
        if let Err(error) = ocpi_kit::types::Validate::validate(&document.id) {
            return Verdict::Rejected {
                reasons: vec![error.to_string()],
            };
        }

        // 1. The document, asked OCPI's own questions — **before** any
        //    conversion, because every conversion repairs something.
        let report = emob_roam::preflight(document, self.signed_data);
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

        // 3. This side's questions about the **record**. A document that is
        //    well formed and a claim that does not hold are different answers.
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
            // …and everything else. `Acceptance` is `#[non_exhaustive]`, so an
            // outcome a later release adds arrives here — and it must not be
            // read as "stored", because a receiver that guessed would settle a
            // session it never took. A conflict is the answer a human already
            // reads, which is the right place for one nobody has classified.
            _ => Verdict::Conflicted { key },
        }
    }

    /// What an accepted record is worth to each of the two parties.
    ///
    /// Re-rated through [`Cdr::rerated_with`] — the same door the issuing side
    /// prices with — because reaching for the rating engine directly silently
    /// skips every gate the issuer applied: a retail tariff that was not in
    /// force when the session ran, a version the meter says was superseded
    /// mid-session, a duration the signed records do not vouch for, and the
    /// clock resolution `[REA 6-A §3.1]` puts under a per-minute fee.
    ///
    /// # Errors
    ///
    /// Every gate that door applies, and [`DispatchError::NotRated`] for the
    /// price it cannot produce — which it always can, and which is a refusal
    /// rather than a zero because a zero is a statement. And
    /// [`DispatchError::NoGross`] for a record that states no tax.
    pub fn settle(
        &self,
        inbound: &Inbound,
        retail: &emob_tariff::Tariff,
    ) -> Result<Settlement, DispatchError> {
        let ours = inbound
            .cdr
            .rerated_with(retail)
            .map_err(DispatchError::Cdr)?;
        let Some(owed_by_driver) = ours.total_cost() else {
            return Err(DispatchError::NotRated {
                key: inbound.cdr.key.to_string(),
            });
        };
        Ok(Settlement {
            key: inbound.cdr.key.clone(),
            owed_to_partner: inbound.stated_gross.ok_or_else(|| DispatchError::NoGross {
                key: inbound.cdr.key.to_string(),
            })?,
            owed_by_driver,
        })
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
    /// # An acceptance is terminal
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]` seals a record the moment the eMSP has it, and
    /// [`Self::consign`] is where that is enforced — by reading the delivery.
    /// Which made the seal exactly as durable as the field: one
    /// [`Self::refused`] after the fact overwrote the acceptance, and the same
    /// record could then be sent to the same partner again, who now holds two
    /// records for one session and settles both (D297).
    ///
    /// So an accepted consignment may not be moved to another outcome. Recording
    /// the **same** outcome again is idempotent, because a location that arrives
    /// late is a fact about one delivery rather than a second one.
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

    /// Whether a reversal of this record has been accepted by its partner.
    fn credit_accepted_for(&self, original: &CdrKey) -> bool {
        self.outbound.values().any(|consignment| {
            consignment.credits.as_ref() == Some(original) && consignment.delivery.is_accepted()
        })
    }
}
