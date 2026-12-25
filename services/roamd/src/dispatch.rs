//! The socket the consignment ledger is for.
//!
//! # The bytes that go out are the bytes the account describes
//!
//! The outbox holds a record as OCPI 2.3.0. [`Dispatcher::render`] writes it in
//! the version its partner is registered in **when it is sent**, through the
//! kit's conversions, and returns the bytes, their SHA-256 and what both crossings
//! lost. The journal takes that before the bytes leave, and [`Dispatcher`]
//! sends those bytes and no others, so a partner that registers again in
//! another version gets its next record, and a queued one, in that version.
//!
//! # A failure to reach a partner is not a refusal
//!
//! [`Answer`] has three values, and the third is the one a two-value type gets
//! wrong. A receiver that answers `2001 Invalid parameters` has **seen** the
//! record: that is a conversation between two companies, the record is not
//! coming back, and `Node::refused` records it. A connection that times out is
//! not an answer — the partner may hold the record, may not — and the only safe
//! reading is that this node still owes it.
//!
//! That is at-least-once delivery, which is why OCPI keys a CDR by
//! `(country_code, party_id, id)`: a receiver that gets the same record twice
//! is required to treat the second as the first.

use emob_core::PartyId;
use emob_roam::crossing::AbsorbLossy as _;

use crate::peering::Registration;
use ocpi_kit::client::{ClientConfig, OcpiClient, OcpiRequest};
use ocpi_kit::convert::{legacy::Parties, wire::ObjectKind};
use ocpi_kit::transport::{OcpiError, RoutingHeaders, header_str, headers};
use ocpi_kit::types::{PartyRef, Url};
use ocpi_kit::{ModuleId, VersionNumber};

/// What a partner said, or did not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The receiver took it, and said where it now lives.
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]` makes the `Location` header mandatory on the
    /// response precisely so the sender can `GET` back what it sent. `None`
    /// where a peer omits it, which is a quirk rather than a refusal.
    Accepted {
        /// The URL the receiver returned.
        location: Option<String>,
    },

    /// The receiver **saw** it and would not take it.
    ///
    /// A record the partner has judged. It is not coming back on a retry, and
    /// what happens next is a person looking at the reason.
    Refused {
        /// What the receiver said, as near to verbatim as the wire allows.
        reason: String,
    },

    /// Nobody answered, so nothing is known.
    ///
    /// Not a refusal: the partner may hold the record already. The consignment
    /// stays pending and the next drain sends it again, which is why a CDR is
    /// keyed and a receiver de-duplicates.
    Unreached {
        /// What went wrong on this side of the wire.
        why: String,
    },
}

/// A record as it leaves: the bytes, and the account the journal takes first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The request body.
    pub body: Vec<u8>,
    /// Its version, its digest and what the crossings lost.
    pub sent: crate::Sent,
}

/// Where a partner takes records, and the peer it takes them from.
#[derive(Debug)]
pub struct Route {
    endpoint: String,
    peer: ocpi_kit::client::Peer,
}

impl Route {
    /// The URL the partner published for its CDRs Receiver.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }
}

/// Why a node could not even attempt a delivery.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DispatchSetupError {
    /// The HTTP client could not be built — no usable TLS backend.
    ///
    /// Carried as text rather than as `reqwest::Error`: the client is
    /// `ocpi-kit`'s, its HTTP library is that crate's choice, and a daemon that
    /// named the type would pin a second copy of it into this graph the day the
    /// kit moved.
    #[error("the OCPI client could not be built: {0}")]
    Client(String),

    /// This node's own party could not be expressed as an OCPI party.
    #[error("{party} is not a party an OCPI routing header can carry: {source}")]
    Party {
        /// Which party.
        party: String,
        /// Why.
        source: ocpi_kit::types::InvalidString,
    },
}

/// Which of the two failures an error is.
///
/// The question is not *what went wrong* but **did the receiver see the
/// record**, because the answers are opposites: a record a partner judged is
/// out of the queue and waiting for a person, and a record nobody received is
/// still owed and goes again on the next tick.
///
/// `OcpiError::was_answered` is that question, and it is the kit's: it is
/// `false` only for a failure on this side of the wire — a dead socket, a
/// timeout, a URL the policy refused, a document this build could not encode.
///
/// A refused **token** is an answer about the connection: the receiver judged
/// no record, so the record stays owed until the credentials are right again.
fn classify(error: &OcpiError) -> Answer {
    if error.was_answered() && !matches!(error, OcpiError::Unauthorized(_)) {
        Answer::Refused {
            reason: error.to_string(),
        }
    } else {
        Answer::Unreached {
            why: error.to_string(),
        }
    }
}

/// The node's outbound half: an HTTP client, and this node's own party.
///
/// It holds **no peer list**. Who this node can reach is the set of platforms
/// that have registered with it, which is the node's own journalled state — and
/// a second map beside it would be a second answer to *where does a record go*,
/// out of date the moment a partner rotates a token. One inventory, two
/// audiences, which is the argument this workspace makes at every other seam
/// (D330).
#[derive(Debug)]
pub struct Dispatcher {
    client: OcpiClient,
    me: PartyRef,
}

impl Dispatcher {
    /// A dispatcher speaking as this party.
    ///
    /// # Errors
    ///
    /// [`DispatchSetupError`] when the HTTP client cannot be built or this
    /// node's own party is not one an OCPI routing header can carry.
    pub fn new(me: &PartyId, config: ClientConfig) -> Result<Self, DispatchSetupError> {
        let party = PartyRef::new(me.country_code(), me.party_id()).map_err(|source| {
            DispatchSetupError::Party {
                party: me.to_string(),
                source,
            }
        })?;
        Ok(Self {
            client: OcpiClient::with_config(config)
                .map_err(|source| DispatchSetupError::Client(source.to_string()))?,
            me: party,
        })
    }

    /// Write a record's 2.3.0 document in the version `to` is registered in.
    /// `place` is the Location it names, where this party publishes one: OCPI
    /// 2.1.1 embeds it and a record holds only part of it.
    ///
    /// # Errors
    ///
    /// The sentence to log for a document the version has no honest form for;
    /// the record stays queued.
    pub fn render(
        &self,
        document: &emob_roam::Crossing<ocpi_kit::v2_3_0::Cdr>,
        to: &Registration,
        place: Option<&ocpi_kit::v2_3_0::locations::Location>,
    ) -> Result<Rendered, String> {
        use sha2::Digest as _;

        let unencodable =
            |error: serde_json::Error| format!("the record could not be encoded: {error}");
        let mut account = emob_roam::Crossing::lossless(());
        account.absorb_notes("", document.notes().iter().cloned());
        let body = if to.version == VersionNumber::V2_3_0 {
            serde_json::to_vec(&document.value)
        } else {
            // A 2.1.1 record names neither party, so its crossing is told both.
            let mut parties = Parties::cpo(self.me.clone());
            if let Some(partner) = to.party_as(emob_core::Role::Emsp) {
                parties = parties.with_peer(partner);
            }
            if let Some(place) = place {
                parties = parties.at(place);
            }
            let older = ObjectKind::Cdr
                .bridge_with(
                    &VersionNumber::V2_3_0,
                    &to.version,
                    serde_json::to_value(&document.value).map_err(unencodable)?,
                    Some(&parties),
                )
                .map_err(|error| format!("OCPI {} cannot hold it: {error}", to.version))?;
            account.absorb("", &older.lossy);
            serde_json::to_vec(&older.value)
        }
        .map_err(unencodable)?;
        Ok(Rendered {
            sent: crate::Sent {
                version: to.version.clone(),
                digest: hex::encode(sha2::Sha256::digest(&body)),
                loss: account.notes().to_vec(),
            },
            body,
        })
    }

    /// Where a record for `to` goes and as whom, or why it cannot go: settled
    /// before the journal says it left.
    ///
    /// # Errors
    ///
    /// The sentence to log; the record stays queued.
    pub fn route(
        &self,
        to: &Registration,
        key: &emob_service::vault::DataKey,
    ) -> Result<Route, String> {
        let endpoint = to.endpoint("cdrs", "RECEIVER").ok_or_else(|| {
            format!(
                "{} published no Receiver interface for the CDRs module when it registered, \
                 so there is nowhere to push a record `[OCPI 2.3.0 §mod_cdrs]`",
                to.peer_id
            )
        })?;
        let peer = to
            .as_client_peer(key, &self.me)
            .map_err(|error| format!("{} cannot be described as a peer: {error}", to.peer_id))?;
        Ok(Route {
            endpoint: endpoint.to_owned(),
            peer,
        })
    }

    /// `POST` one record to the platform that registered for it.
    ///
    /// The body is the one [`Self::render`] hashed, and the answer is one of three
    /// things, never two.
    pub async fn deliver(&self, route: &Route, record: &Rendered) -> Answer {
        let peer = &route.peer;
        let mut request = OcpiRequest::new(
            http::Method::POST,
            Url::new_lenient(&route.endpoint),
            ModuleId::Cdrs,
        )
        .routed(RoutingHeaders {
            to: peer.default_party().cloned(),
            from: self.me.clone(),
        });
        request.body = Some(record.body.clone());

        match self
            .client
            .transport()
            .send_with_headers::<serde_json::Value>(&request, peer.token(), peer.quirks())
            .await
        {
            Err(error) => classify(&error),
            Ok((response, headers_in)) => {
                if response.is_success() {
                    Answer::Accepted {
                        location: header_str(&headers_in, &headers::LOCATION)
                            .map(ToOwned::to_owned),
                    }
                } else {
                    // The receiver answered. Whatever it said, it has seen the
                    // record — which is the whole difference between this arm
                    // and the one above.
                    Answer::Refused {
                        reason: response.into_result().err().map_or_else(
                            || "the receiver refused it".to_owned(),
                            |e| e.to_string(),
                        ),
                    }
                }
            }
        }
    }
}
