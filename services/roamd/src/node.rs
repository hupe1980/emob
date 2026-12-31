//! The consignment ledger, kept in the journal.
//!
//! [`Roamd::consign`] refuses to send an accepted record again `[OCPI 2.3.0 §mod_cdrs]`
//! by reading a delivery this node recorded, and a record that arrives twice is one
//! record. Both have to survive a restart.
//!
//! What is journalled is the **ledger** and the **outbox**: which record went to whom,
//! over which wire, as which document, and what came back. The partner registry is not;
//! it is configuration and read fresh.

use emob_cdr::{Cdr, CdrKey};
use std::sync::Arc;

use emob_service::Actor;
use emob_service::journal::{Folded, Journal, JournalError, Kinded, Personal};
use emob_service::vault::{DataKey, Digest, KeyId};

use crate::{Answer, Consignment, Delivery, DispatchError, Roamd, Verdict};

/// One fact this node decided.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "fact", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    /// A record was addressed to a partner, and the document it is.
    Consigned {
        /// Who it went to, over what, and where it had got to when it was
        /// written down.
        consignment: Box<Consignment>,
        /// The OCPI 2.3.0 document, rendered once at this moment. It carries
        /// the card's UID: kept in the spool for the record's retention,
        /// erased after.
        document: Option<Personal<Box<ocpi_kit::v2_3_0::Cdr>>>,
        /// What `to_ocpi` lost, by JSON Pointer into that document.
        notes: Vec<emob_roam::Note>,
    },
    /// A record is about to leave as these bytes: appended before they do, once per key
    /// and digest.
    Sent {
        /// Which record.
        key: CdrKey,
        /// The OCPI version the body is written in.
        version: ocpi_kit::VersionNumber,
        /// The SHA-256 of the bytes, in hex.
        digest: String,
        /// What the crossings lost.
        loss: Vec<emob_roam::Note>,
    },
    /// A receiver answered.
    Delivered {
        /// Which record.
        key: CdrKey,
        /// What the receiver said.
        delivery: Delivery,
        /// The digest of the body it answered; `None` for an answer recorded
        /// without a send.
        digest: Option<String>,
    },
    /// A bootstrap token was handed to a platform out of band.
    ///
    /// `CREDENTIALS_TOKEN_A`, which reaches `versions` and `credentials` and nothing
    /// else. Kept as a keyed digest, so a journal copy is not the invitation.
    Offered {
        /// The platform it was handed to.
        peer_id: String,
        /// The token's digest.
        token: Digest,
    },
    /// A platform completed the credentials handshake.
    Registered {
        /// What this node now holds for it.
        registration: Box<crate::peering::Registration>,
    },
    /// A platform unregistered, or was unregistered.
    Unregistered {
        /// Which platform.
        peer_id: String,
    },
    /// A partner's station reported a session's state (OCPI Sessions); the
    /// latest of each is kept, its token in the spool.
    SessionReceived {
        /// The CPO it runs under.
        owner: emob_core::PartyId,
        /// The session as the partner sent it.
        session: Personal<Box<ocpi_kit::v2_3_0::sessions::Session>>,
    },
    /// A partner eMSP's card is held, as it pushed or listed it. The card names a person:
    /// it is in the spool.
    CardHeld {
        /// The platform that sent it.
        peer_id: String,
        /// The card.
        card: Personal<Box<ocpi_kit::v2_3_0::tokens::Token>>,
    },
    /// A partner's card list was read up to this instant.
    CardsPulled {
        /// The platform.
        peer_id: String,
        /// Where the next pull starts (`date_from`).
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A partner sent a command, and it passed the gate.
    Commanded {
        /// What, for whom, where.
        command: Personal<Box<crate::cpo::Commanded>>,
    },
    /// What came of a command.
    CommandAnswered {
        /// The command's reference.
        reference: String,
        /// `ACCEPTED`, `REJECTED`, `FAILED`, …
        outcome: String,
    },
    /// A session at an emob point, owed to its card's issuer until a
    /// [`Self::SessionDelivered`] follows.
    SessionSent {
        /// The issuer.
        issuer: emob_core::PartyId,
        /// The station and its transaction, for a stop.
        station: String,
        /// The transaction.
        transaction: String,
        /// The session, in the spool.
        session: Personal<Box<ocpi_kit::v2_3_0::sessions::Session>>,
    },
    /// The issuer answered the last [`Self::SessionSent`] of this session.
    SessionDelivered {
        /// The station.
        station: String,
        /// The transaction.
        transaction: String,
        /// The clause it refused it with; `None` when it took it.
        refused: Option<String>,
    },
    /// A second partner holds a valid card of a uid.
    CollisionRaised {
        /// The keyed digest of the uid.
        card: String,
        /// The uid, in the spool.
        uid: Personal<String>,
        /// Every partner that holds it.
        holders: Vec<emob_core::PartyId>,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A shared uid was tapped, and what came of asking its holders.
    CollisionTapped {
        /// The keyed digest of the uid.
        card: String,
        /// The holders that were asked.
        asked: Vec<emob_core::PartyId>,
        /// Those that answered `ALLOWED` before the deadline.
        allowed: Vec<emob_core::PartyId>,
        /// Whether it may charge.
        outcome: crate::cpo::TapOutcome,
        /// The partner whose card it was, when accepted.
        party: Option<emob_core::PartyId>,
        /// The reason `csmsd` was given.
        reason: String,
        /// Whether one holder's command settled it, and nobody was asked.
        commanded: bool,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// Fewer than two partners hold a valid card of the uid.
    CollisionEnded {
        /// The keyed digest of the uid.
        card: String,
        /// When.
        #[serde(with = "time::serde::rfc3339")]
        at: time::OffsetDateTime,
    },
    /// A partner's record was accepted into this node's inbound ledger.
    Received {
        /// The record, as this side re-built it.
        cdr: Box<Cdr>,
        /// …and the document it arrived as, kept so a sender can `GET` back
        /// what it sent rather than a rebuild of it — in the spool, for the
        /// record's retention, because it carries the card's UID.
        document: Personal<Box<ocpi_kit::v2_3_0::Cdr>>,
        /// What reading it out of the partner's OCPI version lost or assumed.
        loss: Vec<emob_roam::Note>,
        /// For a charge by this provider's driver, the signed `de.emob.cdr.received` owed
        /// to billing, in the same fact, so no restart separates the record from its
        /// handoff.
        #[serde(default)]
        owed: Option<Personal<String>>,
    },
    /// Billing took a record's handoff.
    HandedOver {
        /// Which record.
        key: CdrKey,
    },
}

impl Kinded for Event {
    fn kind(&self) -> &'static str {
        match self {
            Self::Consigned { .. } => "consigned",
            Self::Sent { .. } => "sent",
            Self::Delivered { .. } => "delivered",
            Self::Offered { .. } => "offered",
            Self::Registered { .. } => "registered",
            Self::Unregistered { .. } => "unregistered",
            Self::Received { .. } => "received",
            Self::HandedOver { .. } => "handed_over",
            Self::SessionReceived { .. } => "session_received",
            Self::CardHeld { .. } => "card_held",
            Self::CardsPulled { .. } => "cards_pulled",
            Self::Commanded { .. } => "commanded",
            Self::CommandAnswered { .. } => "command_answered",
            Self::SessionSent { .. } => "session_sent",
            Self::SessionDelivered { .. } => "session_delivered",
            Self::CollisionRaised { .. } => "collision_raised",
            Self::CollisionTapped { .. } => "collision_tapped",
            Self::CollisionEnded { .. } => "collision_ended",
        }
    }
}

/// What went wrong that was not about a record.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum NodeError {
    /// The dispatch itself was refused.
    #[error(transparent)]
    Dispatch(Box<DispatchError>),

    /// The journal could not take the record.
    #[error("the journal refused the record for {key}: {source}")]
    Journal {
        /// Which record the node had just decided on.
        key: String,
        /// Why.
        source: JournalError,
    },

    /// The node has stopped, because its ledger is ahead of its journal.
    ///
    /// Fatal rather than retryable: a node whose journal misses an acceptance would,
    /// after the next restart, send again a record the partner has billed
    /// `[OCPI 2.3.0 §mod_cdrs]`.
    #[error(
        "roamd has halted: {why} — the node recorded a delivery its journal could not take, so \
         the seal a CDR carries once it has been sent would not survive a restart. Restarting \
         rebuilds from the journal, which is the only ledger this node can account for"
    )]
    Halted {
        /// What the journal said when it refused.
        why: String,
    },

    /// The journal does not fold.
    #[error(transparent)]
    Fold(#[from] JournalError),

    /// The journal holds tokens under another data key.
    #[error(
        "roamd's journal holds credentials under data key {found}, and ROAMD_DATA_KEY is {held}: \
         with another key no partner's token would authenticate and no record could be pushed, \
         so roamd does not start — restore the key the journal was written under"
    )]
    ForeignKey {
        /// The key id the journal names.
        found: KeyId,
        /// The key id configured.
        held: KeyId,
    },
}

impl From<DispatchError> for NodeError {
    fn from(source: DispatchError) -> Self {
        Self::Dispatch(Box::new(source))
    }
}

/// [`Roamd`], folded from its journal and extended by appending to it.
pub struct Node<J: Journal> {
    folded: Folded<Roamd, Event, J>,
    halted: Option<String>,
    key: Arc<DataKey>,
}

impl<J: Journal> core::fmt::Debug for Node<J> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Node")
            .field("halted", &self.halted)
            .finish_non_exhaustive()
    }
}

impl<J: Journal> Node<J> {
    /// Rebuild the node from its journal, around a registry loaded fresh,
    /// under the data key its tokens are digested and sealed with.
    ///
    /// # Errors
    ///
    /// [`NodeError::Fold`] when the journal does not chain or holds a fact this
    /// build cannot read, and [`NodeError::ForeignKey`] when it was written
    /// under another key.
    pub fn open(empty: Roamd, journal: J, key: impl Into<Arc<DataKey>>) -> Result<Self, NodeError> {
        let key = key.into();
        let folded = Folded::open(empty, journal, Roamd::apply)?;
        if let Some(found) = folded.state().peers().foreign_key(&key) {
            return Err(NodeError::ForeignKey {
                found,
                held: key.id().clone(),
            });
        }
        Ok(Self {
            folded,
            halted: None,
            key,
        })
    }

    /// The data key tokens are digested and sealed under.
    #[must_use]
    pub fn key(&self) -> Arc<DataKey> {
        Arc::clone(&self.key)
    }

    /// The folded node, for every question that does not change it.
    #[must_use]
    pub const fn state(&self) -> &Roamd {
        self.folded.state()
    }

    /// The journal under it.
    #[must_use]
    pub const fn journal(&self) -> &J {
        self.folded.journal()
    }

    /// Whether the node has stopped deciding.
    #[must_use]
    pub fn is_halted(&self) -> bool {
        self.halted.is_some()
    }

    fn guard(&self) -> Result<(), NodeError> {
        match &self.halted {
            None => Ok(()),
            Some(why) => Err(NodeError::Halted { why: why.clone() }),
        }
    }

    fn commit(&mut self, by: &Actor, event: &Event, key: &str) -> Result<(), NodeError> {
        match self.folded.note(by, event) {
            Ok(_) => Ok(()),
            Err(source) => {
                self.halted = Some(source.to_string());
                Err(NodeError::Journal {
                    key: key.to_owned(),
                    source,
                })
            }
        }
    }

    /// Address a record to the card's issuer, the partner that allowed the charge.
    ///
    /// # Errors
    ///
    /// [`NodeError::Dispatch`] for every reason [`Roamd::consign`] gives, and
    /// [`NodeError::Journal`] where the decision could not be recorded.
    pub fn consign(
        &mut self,
        by: &Actor,
        cdr: &Cdr,
        token: &emob_roam::RoamingToken,
        context: Option<&emob_roam::ocpi::cdr::Context<'_>>,
    ) -> Result<CdrKey, NodeError> {
        self.guard()?;
        let known = self.folded.state().consignment(&cdr.key).is_some();
        let consignment = self.folded.state_mut().consign(cdr, token)?.clone();
        let key = consignment.key.clone();

        // Rendered **after** the routing and **before** the record of it, so the journal
        // holds the document. A record whose document cannot be built here is routed and
        // carries none, which the drain loop reports by name.
        let (document, notes) = match context {
            None => (None, Vec::new()),
            Some(context) => {
                // A document that cannot be built takes the routing back with
                // it: a consignment in memory and not in the journal would sit
                // in the queue with nothing to send until the next restart.
                let rendered = match self.folded.state().prepare(&key, cdr, context) {
                    Ok(crossing) => crossing,
                    Err(error) => {
                        if !known {
                            self.folded.state_mut().unfile(&key);
                        }
                        return Err(NodeError::from(error));
                    }
                };
                // Into the outbox now as well as into the record: this type mutates in
                // one call and *then* journals, so a fact only `apply` wrote would exist
                // after a restart and not before.
                self.folded
                    .state_mut()
                    .hold_document(&key, rendered.clone());
                let notes = rendered.notes().to_vec();
                (
                    Some(Personal::new(key.to_string(), Box::new(rendered.value))),
                    notes,
                )
            }
        };
        self.commit(
            by,
            &Event::Consigned {
                consignment: Box::new(consignment),
                document,
                notes,
            },
            &key.to_string(),
        )?;
        Ok(key)
    }

    /// Record that a receiver took a record, which seals it.
    ///
    /// # Errors
    ///
    /// [`NodeError::Dispatch`] for a record nobody addressed, and [`NodeError::Journal`]
    /// where the acceptance could not be recorded.
    pub fn accepted(
        &mut self,
        by: &Actor,
        key: &CdrKey,
        at: time::OffsetDateTime,
        location: Option<String>,
    ) -> Result<(), NodeError> {
        self.delivered(by, key, Delivery::Accepted { at, location }, None)
    }

    fn delivered(
        &mut self,
        by: &Actor,
        key: &CdrKey,
        delivery: Delivery,
        digest: Option<&str>,
    ) -> Result<(), NodeError> {
        self.guard()?;
        match delivery.clone() {
            Delivery::Accepted { at, location } => {
                self.folded.state_mut().accepted(key, at, location)?;
            }
            Delivery::Refused { at, reason } => {
                self.folded.state_mut().refused(key, at, reason)?;
            }
            Delivery::Pending => {}
        }
        self.commit(
            by,
            &Event::Delivered {
                key: key.clone(),
                delivery,
                digest: digest.map(ToOwned::to_owned),
            },
            &key.to_string(),
        )
    }

    /// Record the bytes a record is about to leave as, before they leave: the
    /// version, their digest and what the crossings lost. A digest already
    /// recorded for the record appends nothing.
    ///
    /// # Errors
    ///
    /// [`NodeError::Dispatch`] for a record nobody addressed, and
    /// [`NodeError::Journal`] where it could not be recorded, after which
    /// nothing is sent.
    pub fn sending(
        &mut self,
        by: &Actor,
        key: &CdrKey,
        sent: crate::Sent,
    ) -> Result<(), NodeError> {
        self.guard()?;
        if self.folded.state().consignment(key).is_none() {
            return Err(NodeError::from(DispatchError::NotConsigned {
                key: key.to_string(),
            }));
        }
        if self
            .folded
            .state()
            .sent(key)
            .iter()
            .any(|earlier| earlier.digest == sent.digest)
        {
            return Ok(());
        }
        let event = Event::Sent {
            key: key.clone(),
            version: sent.version,
            digest: sent.digest,
            loss: sent.loss,
        };
        self.commit(by, &event, &key.to_string())?;
        self.folded.state_mut().apply(event);
        Ok(())
    }

    /// Record that a receiver refused one, and what it said.
    ///
    /// # Errors
    ///
    /// [`NodeError::Dispatch`] for a record nobody addressed or one already
    /// accepted, and [`NodeError::Journal`] otherwise.
    pub fn refused(
        &mut self,
        by: &Actor,
        key: &CdrKey,
        at: time::OffsetDateTime,
        reason: impl Into<String>,
    ) -> Result<(), NodeError> {
        let reason = reason.into();
        self.delivered(by, key, Delivery::Refused { at, reason }, None)
    }

    /// Hand a bootstrap token to a platform, out of band.
    ///
    /// # Errors
    ///
    /// [`NodeError::Journal`] where the offer could not be recorded.
    pub fn offer(&mut self, by: &Actor, peer_id: &str, token: &str) -> Result<(), NodeError> {
        self.guard()?;
        let digest = self.key.digest(crate::peering::INCOMING, token.as_bytes());
        self.folded
            .state_mut()
            .peers_mut()
            .offer(peer_id, digest.clone());
        self.commit(
            by,
            &Event::Offered {
                peer_id: peer_id.to_owned(),
                token: digest,
            },
            peer_id,
        )
    }

    /// Record a completed handshake.
    ///
    /// # Errors
    ///
    /// [`NodeError::Journal`] where the registration could not be recorded. The node
    /// halts then, because it has issued a token it would not know after a restart.
    pub fn register(
        &mut self,
        by: &Actor,
        registration: crate::peering::Registration,
    ) -> Result<(), NodeError> {
        self.guard()?;
        let peer_id = registration.peer_id.clone();
        let event = Event::Registered {
            registration: Box::new(registration),
        };
        self.commit(by, &event, &peer_id)?;
        self.folded.state_mut().apply(event);
        Ok(())
    }

    /// Record the latest state of a partner's session.
    ///
    /// # Errors
    ///
    /// [`NodeError::Journal`] where it could not be recorded.
    pub fn receive_session(
        &mut self,
        by: &Actor,
        owner: &emob_core::PartyId,
        session: ocpi_kit::v2_3_0::sessions::Session,
    ) -> Result<(), NodeError> {
        self.guard()?;
        let id = session.id.as_str().to_owned();
        let event = Event::SessionReceived {
            owner: owner.clone(),
            session: Personal::new(format!("{owner}/{id}"), Box::new(session)),
        };
        self.commit(by, &event, &id)?;
        self.folded.state_mut().apply(event);
        Ok(())
    }

    /// Append a fact this node decided and fold it in: the CPO side's facts, which change
    /// nothing a record depends on.
    ///
    /// # Errors
    ///
    /// [`NodeError::Journal`] where it could not be recorded.
    pub fn note(&mut self, by: &Actor, event: Event) -> Result<(), NodeError> {
        self.guard()?;
        self.commit(by, &event, event.kind())?;
        self.folded.state_mut().apply(event);
        Ok(())
    }

    /// Forget a platform.
    ///
    /// # Errors
    ///
    /// [`NodeError::Journal`] where the removal could not be recorded.
    pub fn unregister(&mut self, by: &Actor, peer_id: &str) -> Result<(), NodeError> {
        self.guard()?;
        let event = Event::Unregistered {
            peer_id: peer_id.to_owned(),
        };
        self.commit(by, &event, peer_id)?;
        self.folded.state_mut().apply(event);
        Ok(())
    }

    /// Record what a partner said about a record this node sent. Call it after the answer
    /// came back, never before the `POST`.
    ///
    /// `digest` is that of the body the answer is to, as [`Self::sending`] recorded it.
    ///
    /// [`Answer::Deferred`] and [`Answer::Unreached`] record **nothing**: neither is a
    /// verdict, and this node still owes the record.
    ///
    /// # Errors
    ///
    /// [`NodeError::Dispatch`] for a record nobody addressed, and [`NodeError::Journal`]
    /// where the answer could not be recorded.
    pub fn answered(
        &mut self,
        by: &Actor,
        key: &CdrKey,
        answer: &Answer,
        at: time::OffsetDateTime,
        digest: &str,
    ) -> Result<(), NodeError> {
        let delivery = match answer {
            Answer::Accepted { location } => Delivery::Accepted {
                at,
                location: location.clone(),
            },
            Answer::Refused { reason } => Delivery::Refused {
                at,
                reason: reason.clone(),
            },
            Answer::Deferred { .. } | Answer::Unreached { .. } => return Ok(()),
        };
        self.delivered(by, key, delivery, Some(digest))
    }

    /// Take a partner's record, and write down that it was taken.
    ///
    /// An accepted record is journalled, so the retry a partner sends tomorrow is still a
    /// retry after a restart. `document` comes with what its version's crossing lost or
    /// assumed, and billing is owed what `handoff` makes of an accepted record: `None`
    /// for one that is not this provider's driver's. A refused document journals nothing.
    ///
    /// # Errors
    ///
    /// [`NodeError::Journal`] where the acceptance could not be recorded, after which the
    /// node is halted.
    pub fn receive(
        &mut self,
        by: &Actor,
        from: &emob_service::Principal,
        document: &emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>,
        evidence: Option<emob_cdr::EvidenceRef>,
        handoff: impl FnOnce(&emob_roam::ocpi::inbound::Inbound) -> Option<String>,
    ) -> Result<Verdict, NodeError> {
        self.guard()?;
        let verdict = self
            .state()
            .evaluate_received(from, &document.value, evidence);
        if let Verdict::Accepted(inbound) = &verdict {
            let key = inbound.cdr.key.to_string();
            let event = Event::Received {
                cdr: Box::new(inbound.cdr.clone()),
                document: Personal::new(key.clone(), Box::new(document.value.clone())),
                loss: document.notes().to_vec(),
                owed: handoff(inbound).map(|body| Personal::new(key, body)),
            };
            self.commit(by, &event, &inbound.cdr.key.to_string())?;
            self.folded.state_mut().apply(event);
        }
        Ok(verdict)
    }
}

impl Roamd {
    /// Fold one recorded fact back in.
    #[allow(clippy::too_many_lines)] // One arm per event.
    pub(crate) fn apply(&mut self, event: Event) {
        match event {
            Event::Consigned {
                consignment,
                document,
                notes,
            } => {
                if let Some(document) = document.and_then(Personal::into_value) {
                    let mut crossing = emob_roam::Crossing::lossless(*document);
                    crossing.absorb_notes("", notes);
                    self.hold_document(&consignment.key, crossing);
                }
                let key = consignment.key.clone();
                self.outbound.insert(key.clone(), *consignment);
                self.reindex(&key);
            }
            Event::Sent {
                key,
                version,
                digest,
                loss,
            } => self.hold_sent(
                &key,
                crate::Sent {
                    version,
                    digest,
                    loss,
                },
            ),
            Event::Delivered { key, delivery, .. } => {
                if let Some(consignment) = self.outbound.get_mut(&key) {
                    consignment.delivery = delivery;
                }
                self.reindex(&key);
            }
            Event::Offered { peer_id, token } => self.peers.offer(peer_id, token),
            Event::Registered { registration } => {
                // An eMSP party it no longer declares takes its cards with it.
                self.cpo
                    .keep_cards(&registration.peer_id, |issuer| registration.issues(issuer));
                self.peers.register(*registration);
            }
            Event::Unregistered { peer_id } => {
                // A partner that leaves takes its cards with it.
                self.cpo.keep_cards(&peer_id, |_| false);
                self.peers.unregister(&peer_id);
            }
            Event::CardHeld { peer_id, card } => {
                if let Some(card) = card.into_value() {
                    self.cpo.hold(peer_id, *card);
                }
            }
            Event::CardsPulled { peer_id, at } => {
                self.cpo.pulled.insert(peer_id, at);
            }
            Event::Commanded { command } => {
                if let Some(command) = command.into_value() {
                    self.cpo.command(*command);
                }
            }
            Event::CommandAnswered { reference, outcome } => {
                self.cpo.answered(&reference, outcome);
            }
            Event::SessionSent {
                issuer,
                station,
                transaction,
                session,
            } => {
                if let Some(session) = session.into_value() {
                    self.cpo.sent(issuer, station, transaction, *session);
                }
            }
            Event::SessionDelivered {
                station,
                transaction,
                ..
            } => self.cpo.delivered(station, transaction),
            Event::CollisionRaised {
                card,
                uid,
                holders,
                at,
            } => {
                if let Some(uid) = uid.into_value() {
                    self.cpo.collision_raised(card, uid, holders, at);
                }
            }
            Event::CollisionTapped {
                card,
                outcome,
                party,
                at,
                ..
            } => self
                .cpo
                .collision_tapped(&card, crate::cpo::Tap { outcome, party, at }),
            Event::CollisionEnded { card, .. } => self.cpo.collision_ended(&card),
            Event::SessionReceived { owner, session } => {
                if let Some(session) = session.into_value() {
                    self.sessions
                        .insert((owner, session.id.as_str().to_owned()), *session);
                }
            }
            Event::Received {
                cdr,
                document,
                owed,
                ..
            } => {
                if let Some(document) = document.into_value() {
                    self.received
                        .insert(crate::inbound::receipt_key(&cdr.key), document);
                }
                if let Some(body) = owed.and_then(Personal::into_value) {
                    self.owed.insert(cdr.key.clone(), body);
                }
                let _ = self.inbound.accept(*cdr);
            }
            Event::HandedOver { key } => {
                self.owed.remove(&key);
            }
        }
    }
}
