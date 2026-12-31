//! The socket the consignment ledger is for.
//!
//! The outbox holds a record as OCPI 2.3.0. [`Dispatcher::render`] writes it in the
//! version its partner is registered in when it is sent, and returns the bytes, their
//! SHA-256 and what both crossings lost. The journal takes that before the bytes leave,
//! and exactly those bytes are sent.
//!
//! [`Answer::Refused`] is the partner's judgement on the record
//! (`2001 Invalid parameters`): it is not sent again. An outage, a `502`, a `429`, an
//! OCPI `3xxx` or a timeout judges nothing, and the record is still owed. Delivery is
//! therefore at least once: OCPI keys a CDR by `(country_code, party_id, id)`, and a
//! receiver treats a second copy as the first.

use std::collections::BTreeMap;
use std::sync::Mutex;

use emob_cdr::CdrKey;
use emob_core::PartyId;
use emob_roam::crossing::AbsorbLossy as _;

use crate::peering::Registration;
use crate::reach::ReachBack;
use ocpi_kit::client::{OcpiClient, OcpiRequest};
use ocpi_kit::convert::{legacy::Parties, wire::ObjectKind};
use ocpi_kit::transport::{OcpiError, RoutingHeaders, header_str, headers};
use ocpi_kit::types::{PartyRef, Url};
use ocpi_kit::{ModuleId, VersionNumber};

/// What a partner said, or did not say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The receiver took it, and said where it now lives.
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]` makes the `Location` header mandatory on the response, so
    /// the sender can `GET` back what it sent. `None` where a peer omits it.
    Accepted {
        /// The URL the receiver returned.
        location: Option<String>,
    },

    /// The receiver judged the record and would not take it. It is not retried; a person
    /// looks at the reason.
    Refused {
        /// What the receiver said, as near to verbatim as the wire allows.
        reason: String,
    },

    /// The partner answered and judged nothing: a `5xx`, a `408`, an OCPI
    /// `3xxx`. The record stays pending, and the next one is still tried — it
    /// may be this record its platform fails on.
    Deferred {
        /// What the partner said.
        why: String,
    },

    /// The partner takes nothing now: nobody answered, the token is refused, or it asked
    /// for fewer requests.
    ///
    /// The partner may hold the record already. The consignment stays pending and a later
    /// drain sends it again.
    Unreached {
        /// What went wrong.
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
    client: OcpiClient,
}

/// Why a node could not even attempt a delivery.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum DispatchSetupError {
    /// This node's own party could not be expressed as an OCPI party.
    #[error("{party} is not a party an OCPI routing header can carry: {source}")]
    Party {
        /// Which party.
        party: String,
        /// Why.
        source: ocpi_kit::types::InvalidString,
    },
}

/// What a failed request settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Failure {
    /// The partner read the object and will not have it.
    Judged,
    /// The partner judged nothing; another object may go through.
    NotNow,
    /// The partner takes nothing now, so a pass over what it is owed ends.
    Closed,
}

impl Failure {
    /// The question is not *what went wrong* but **was the object judged**: a
    /// judged one waits for a person, every other is still owed.
    pub(crate) fn of(error: &OcpiError) -> Self {
        match error {
            // About the connection. The receiver judged no object, so all of
            // them are owed until it opens again.
            OcpiError::Transport(_)
            | OcpiError::Timeout(_)
            | OcpiError::Unauthorized(_)
            | OcpiError::TokenAOutOfScope
            | OcpiError::TooManyRequests { .. } => Self::Closed,
            // The kit counts every 4xx as a judgement; a 408 is none.
            OcpiError::Status { code: 408, .. } => Self::NotNow,
            error if error.is_transient() || !error.was_answered() => Self::NotNow,
            _ => Self::Judged,
        }
    }
}

fn classify(error: &OcpiError) -> Answer {
    let said = error.to_string();
    match Failure::of(error) {
        Failure::Judged => Answer::Refused { reason: said },
        Failure::NotNow => Answer::Deferred { why: said },
        Failure::Closed => Answer::Unreached { why: said },
    }
}

/// `items`, sorted by key, beginning with the first `after` names. A pass ends
/// at the first object nobody answers for, and the next one begins behind it,
/// so an object a platform hangs on does not stand in front of the others.
pub(crate) fn resuming<T>(mut items: Vec<T>, after: impl Fn(&T) -> bool) -> Vec<T> {
    let first = items.partition_point(|item| !after(item));
    items.rotate_left(first);
    items
}

/// The node's outbound half: an HTTP client, and this node's own party.
///
/// It holds **no peer list**: whom this node can reach is the registrations in its
/// journal.
#[derive(Debug)]
pub struct Dispatcher {
    reach: ReachBack,
    me: PartyRef,
    /// The record each partner last went silent on.
    silent_on: Mutex<BTreeMap<PartyId, CdrKey>>,
}

impl Dispatcher {
    /// A dispatcher speaking as this party, to where `reach` allows.
    ///
    /// # Errors
    ///
    /// [`DispatchSetupError`] when this node's own party is not one an OCPI
    /// routing header can carry.
    pub fn new(me: &PartyId, reach: ReachBack) -> Result<Self, DispatchSetupError> {
        let party = PartyRef::new(me.country_code(), me.party_id()).map_err(|source| {
            DispatchSetupError::Party {
                party: me.to_string(),
                source,
            }
        })?;
        Ok(Self {
            reach,
            me: party,
            silent_on: Mutex::default(),
        })
    }

    /// What `to` is owed, beginning behind the record it last went silent on.
    pub(crate) fn resuming(
        &self,
        to: &PartyId,
        owed: Vec<crate::Consignment>,
    ) -> Vec<crate::Consignment> {
        let silent_on = self.silent_on().remove(to);
        resuming(owed, |consignment| {
            silent_on.as_ref().is_none_or(|key| consignment.key > *key)
        })
    }

    pub(crate) fn went_silent(&self, to: &PartyId, on: &CdrKey) {
        self.silent_on().insert(to.clone(), on.clone());
    }

    fn silent_on(&self) -> std::sync::MutexGuard<'_, BTreeMap<PartyId, CdrKey>> {
        self.silent_on
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    /// Where a record for `to` goes, as whom and by which client, or why it
    /// cannot go: settled before the journal says it left.
    ///
    /// # Errors
    ///
    /// The sentence to log; the record stays queued.
    pub async fn route(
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
            client: self.reach.to(endpoint).await?.clone(),
        })
    }

    /// `POST` one record to the platform that registered for it.
    ///
    /// The body is the one [`Self::render`] hashed.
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

        let answered = route
            .client
            .transport()
            .send_with_headers::<serde_json::Value>(&request, peer.token(), peer.quirks())
            .await;
        match answered {
            Err(error) => classify(&error),
            Ok((response, headers_in)) if response.is_success() => Answer::Accepted {
                location: header_str(&headers_in, &headers::LOCATION).map(ToOwned::to_owned),
            },
            // The envelope says no: whether to the record or only to now is in
            // its status code.
            Ok((response, _)) => response.into_result().err().map_or_else(
                || Answer::Refused {
                    reason: "the receiver refused it".to_owned(),
                },
                |error| classify(&error),
            ),
        }
    }
}
