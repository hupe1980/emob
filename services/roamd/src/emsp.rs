//! What a CPO partner's platform asks of emob as its eMSP: the cards it may
//! let charge (OCPI Tokens, sender interface) and the sessions running at its
//! stations (OCPI Sessions, receiver interface).
//!
//! `empd` is the card authority: the token list and every real-time
//! authorisation are read from it at the moment they are asked, so a card
//! blocked or suspended a second ago is not on offer. Only a registered
//! partner holding the CPO role is answered (SR-150), and authorisation is
//! limited per partner (SR-154).

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ocpi_kit::server::{Created, Handled, RequestContext, SessionsReceiver, TokensSender};
use ocpi_kit::transport::{OcpiError, Page, PageMeta, PageQuery, Patch};
use ocpi_kit::types::PartyRef;
use ocpi_kit::v2_3_0::sessions::{Session, SessionStatus};
use ocpi_kit::v2_3_0::tokens::{AuthorizationInfo, LocationReferences, Token, TokenType};
use serde_json::{Value, json};

use crate::node::Node;

/// The most authorisations one partner gets a second.
const AUTHORIZE_PER_SECOND: u32 = 20;

/// The Tokens sender, over `empd`.
pub struct Tokens<J: emob_service::journal::Journal> {
    node: Arc<Mutex<Node<J>>>,
    client: reqwest::Client,
    empd: String,
    service_token: String,
    provider: emob_core::PartyId,
    budget: Arc<Mutex<BTreeMap<String, (Instant, u32)>>>,
    /// Partner points by the OCPI `evse_uid` their CPO names them by, to the
    /// EVSE id an agreement covers (spec 043).
    points: BTreeMap<String, String>,
}

/// One budget for every version the sender is mounted under.
impl<J: emob_service::journal::Journal> Clone for Tokens<J> {
    fn clone(&self) -> Self {
        Self {
            node: Arc::clone(&self.node),
            client: self.client.clone(),
            empd: self.empd.clone(),
            service_token: self.service_token.clone(),
            provider: self.provider.clone(),
            budget: Arc::clone(&self.budget),
            points: self.points.clone(),
        }
    }
}

impl<J: emob_service::journal::Journal> Tokens<J> {
    /// Tokens of `provider`, read from `empd` with the estate's service token.
    #[must_use]
    pub fn new(
        node: Arc<Mutex<Node<J>>>,
        empd: &str,
        service_token: String,
        provider: emob_core::PartyId,
    ) -> Self {
        Self {
            node,
            client: reqwest::Client::new(),
            empd: empd.trim_end_matches('/').to_owned(),
            service_token,
            provider,
            budget: Arc::new(Mutex::new(BTreeMap::new())),
            points: BTreeMap::new(),
        }
    }

    /// Name these partner points by the EVSE id an agreement covers when a
    /// partner asks about one by its `evse_uid` (spec 043).
    #[must_use]
    pub fn at_points(mut self, points: &[emob_service::estate::ExternalPoint]) -> Self {
        self.points = points
            .iter()
            .map(|point| (point.uid(), point.evse.to_string()))
            .collect();
        self
    }

    fn admit(&self, context: &RequestContext) -> Result<(), OcpiError> {
        let node = lock(&self.node);
        if is_cpo(node.state(), context) {
            Ok(())
        } else {
            Err(OcpiError::Unauthorized(
                "only a registered CPO partner reads this provider's tokens".into(),
            ))
        }
    }

    fn token(&self, row: &Value) -> Option<Token> {
        serde_json::from_value(json!({
            "country_code": self.provider.country_code(),
            "party_id": self.provider.party_id(),
            "uid": row["uid"],
            "type": row["token_type"],
            "contract_id": row["contract_id"],
            "issuer": self.provider.to_string(),
            "valid": row["valid"],
            "whitelist": row["whitelist"],
            "last_updated": row["last_updated"],
        }))
        .ok()
    }

    async fn page(&self, offset: u64, limit: u64) -> Result<(u64, Vec<Value>), OcpiError> {
        let unavailable = |_| OcpiError::Remote {
            status_code: ocpi_kit::transport::StatusCode::new(3000),
            status_message: Some("the card authority is not reachable".into()),
        };
        let answer: Value = self
            .client
            .get(format!(
                "{}/v1/empd/tokens?offset={offset}&limit={limit}",
                self.empd
            ))
            .bearer_auth(&self.service_token)
            .send()
            .await
            .map_err(unavailable)?
            .error_for_status()
            .map_err(unavailable)?
            .json()
            .await
            .map_err(unavailable)?;
        let total = answer["total"].as_u64().unwrap_or_default();
        let rows = answer["tokens"].as_array().cloned().unwrap_or_default();
        Ok((total, rows))
    }

    fn within_budget(&self, peer: &str) -> bool {
        let mut budget = lock(&self.budget);
        let now = Instant::now();
        let (since, used) = budget.entry(peer.to_owned()).or_insert((now, 0));
        if now.duration_since(*since).as_secs() >= 1 {
            *since = now;
            *used = 0;
        }
        *used += 1;
        *used <= AUTHORIZE_PER_SECOND
    }
}

impl<J: emob_service::journal::Journal> TokensSender for Tokens<J> {
    async fn list(&self, query: PageQuery, context: RequestContext) -> Handled<Page<Token>> {
        self.admit(&context)?;
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(100);
        let (total, rows) = self.page(offset, limit).await?;
        let items: Vec<Token> = rows.iter().filter_map(|row| self.token(row)).collect();
        Ok(Page {
            items,
            meta: PageMeta {
                next: None,
                total_count: Some(total),
                limit: Some(limit),
            },
        })
    }

    async fn authorize(
        &self,
        token_uid: String,
        _token_type: Option<TokenType>,
        location: Option<LocationReferences>,
        context: RequestContext,
    ) -> Handled<AuthorizationInfo> {
        self.admit(&context)?;
        if !self.within_budget(&context.peer.peer_id) {
            tracing::info!(peer = %context.peer.peer_id, allowed = "LIMITED", "real-time authorisation");
            // HTTP 429 with `Retry-After`: "not now", which a client retries,
            // never a judgement on the card (SR-154).
            return Err(OcpiError::TooManyRequests {
                retry_after: Some(std::time::Duration::from_secs(1)),
            });
        }
        // An OCPI EVSE uid is the CPO's own handle; an agreement covers an
        // EVSE id. The estate names each partner point by both (spec 043); a
        // uid it does not name is asked about as no point, which a card bound
        // to a point is refused at.
        let evse = location
            .as_ref()
            .and_then(|l| l.evse_uids.first())
            .and_then(|uid| self.points.get(uid.as_str()).cloned());
        let answer: Value = self
            .client
            .post(format!("{}/v1/authorize", self.empd))
            .bearer_auth(&self.service_token)
            .json(&json!({ "uid": token_uid, "evse": evse }))
            .send()
            .await
            .ok()
            .and_then(|r| r.error_for_status().ok())
            .ok_or_else(|| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3000),
                status_message: Some("the card authority is not reachable".into()),
            })?
            .json()
            .await
            .map_err(|_| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3000),
                status_message: Some("the card authority answered something else".into()),
            })?;
        let allowed = match answer["status"].as_str() {
            Some("Accepted") => "ALLOWED",
            Some("Blocked") => "BLOCKED",
            Some("Expired") => "EXPIRED",
            Some("Unknown" | "Invalid") | None => {
                tracing::info!(peer = %context.peer.peer_id, allowed = "UNKNOWN", "real-time authorisation");
                return Err(OcpiError::Remote {
                    status_code: ocpi_kit::transport::StatusCode::new(2004),
                    status_message: Some("unknown token".into()),
                });
            }
            _ => "NOT_ALLOWED",
        };
        tracing::info!(peer = %context.peer.peer_id, allowed, "real-time authorisation");
        let contract = answer["token"]["contract_id"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let token = self
            .token(&json!({
                "uid": token_uid,
                "token_type": "RFID",
                "contract_id": contract,
                "valid": allowed == "ALLOWED",
                "whitelist": "ALLOWED",
                "last_updated": time::OffsetDateTime::now_utc()
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap_or_default(),
            }))
            .ok_or_else(|| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(2004),
                status_message: Some("unknown token".into()),
            })?;
        // The reference the partner echoes in its session and record, so the
        // charge reaches the agreement's frozen offer and payer (spec 043),
        // and the point it was asked about.
        let reference = answer["authorization_reference"]
            .as_str()
            .filter(|_| allowed == "ALLOWED");
        serde_json::from_value(json!({
            "allowed": allowed,
            "token": token,
            "authorization_reference": reference,
            "location": location,
        }))
        .map_err(|_| OcpiError::Remote {
            status_code: ocpi_kit::transport::StatusCode::new(3000),
            status_message: Some("the answer could not be written".into()),
        })
    }
}

/// Whether the caller is a registered partner holding the CPO role.
fn is_cpo(state: &crate::Roamd, context: &RequestContext) -> bool {
    context.peer.role == ocpi_kit::transport::TokenRole::C
        && state
            .peers()
            .registered()
            .find(|r| r.peer_id == context.peer.peer_id)
            .is_some_and(|r| {
                r.roles
                    .iter()
                    .any(|(_, role)| *role == emob_core::Role::Cpo)
            })
}

/// The Sessions receiver: the latest of each session a partner's stations run.
pub struct Sessions<J: emob_service::journal::Journal> {
    node: Arc<Mutex<Node<J>>>,
}

impl<J: emob_service::journal::Journal> Clone for Sessions<J> {
    fn clone(&self) -> Self {
        Self {
            node: Arc::clone(&self.node),
        }
    }
}

impl<J: emob_service::journal::Journal> Sessions<J> {
    /// Over `node`, which journals every session it is told.
    #[must_use]
    pub const fn new(node: Arc<Mutex<Node<J>>>) -> Self {
        Self { node }
    }

    /// The owner the partner may speak for, by its registration (SR-153).
    fn owner(
        &self,
        context: &RequestContext,
        owner: &PartyRef,
    ) -> Result<emob_core::PartyId, OcpiError> {
        let refused = || OcpiError::Remote {
            status_code: ocpi_kit::transport::StatusCode::new(2001),
            status_message: Some("this partner did not declare that CPO".into()),
        };
        let party = emob_core::PartyId::new(owner.country_code.as_str(), owner.party_id.as_str())
            .map_err(|_| refused())?;
        let node = lock(&self.node);
        let declared = is_cpo(node.state(), context)
            && node
                .state()
                .peers()
                .registered()
                .find(|r| r.peer_id == context.peer.peer_id)
                .is_some_and(|r| r.roles.contains(&(party.clone(), emob_core::Role::Cpo)));
        declared.then_some(party).ok_or_else(refused)
    }
}

impl<J: emob_service::journal::Journal> SessionsReceiver for Sessions<J> {
    async fn session(
        &self,
        owner: PartyRef,
        session_id: String,
        context: RequestContext,
    ) -> Handled<Session> {
        let party = self.owner(&context, &owner)?;
        lock(&self.node)
            .state()
            .session(&party, &session_id)
            .cloned()
            .ok_or_else(|| OcpiError::NotFound("unknown session".into()))
    }

    async fn put_session(
        &self,
        owner: PartyRef,
        session: Session,
        context: RequestContext,
    ) -> Handled<Created> {
        let party = self.owner(&context, &owner)?;
        let by = emob_service::Actor::partner(&party);
        let mut node = lock(&self.node);
        let current = node.state().session(&party, session.id.as_str());
        let created = current.is_none();
        if let Some(current) = current {
            moves_forward(&current.status, &session.status)?;
        }
        node.receive_session(&by, &party, session)
            .map_err(|error| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3000),
                status_message: Some(error.to_string()),
            })?;
        Ok(Created::from(created))
    }

    async fn patch_session(
        &self,
        owner: PartyRef,
        session_id: String,
        patch: Patch<Session>,
        context: RequestContext,
    ) -> Handled<()> {
        let party = self.owner(&context, &owner)?;
        let by = emob_service::Actor::partner(&party);
        let mut node = lock(&self.node);
        let current = node
            .state()
            .session(&party, &session_id)
            .cloned()
            .ok_or_else(|| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(2003),
                status_message: Some("a session must be PUT before it is patched".into()),
            })?;
        let patched = patch.apply(&current).map_err(|error| OcpiError::Remote {
            status_code: ocpi_kit::transport::StatusCode::new(2001),
            status_message: Some(error.to_string()),
        })?;
        names(&patched, &party, &session_id)?;
        moves_forward(&current.status, &patched.status)?;
        node.receive_session(&by, &party, patched)
            .map_err(|error| OcpiError::Remote {
                status_code: ocpi_kit::transport::StatusCode::new(3000),
                status_message: Some(error.to_string()),
            })
    }
}

/// A patched session must still be the one its URL names (N72). The kit holds
/// a PUT's body to its URL; a patch is applied here, so a patch renaming the
/// party would put another CPO's name on a session it never reported, and one
/// renaming the id would overwrite another session.
fn names(session: &Session, owner: &emob_core::PartyId, id: &str) -> Result<(), OcpiError> {
    let same = session.id.as_str() == id
        && session
            .country_code
            .as_str()
            .eq_ignore_ascii_case(owner.country_code())
        && session
            .party_id
            .as_str()
            .eq_ignore_ascii_case(owner.party_id());
    if same {
        Ok(())
    } else {
        Err(OcpiError::Remote {
            status_code: ocpi_kit::transport::StatusCode::new(2001),
            status_message: Some(format!(
                "the patched session is {}*{} {}, the URL names {owner} {id}",
                session.country_code.as_str(),
                session.party_id.as_str(),
                session.id.as_str()
            )),
        })
    }
}

/// Refuse a session that would go back: a `COMPLETED` or `INVALID` one is
/// final — "no more modifications will be made" — and one that started does
/// not return to `PENDING` or `RESERVATION`
/// `[OCPI 2.3.0 §mod_sessions_sessionstatus_enum]`. Stored, a partner's
/// `ACTIVE` after `COMPLETED` would show a finished charge as running.
fn moves_forward(before: &SessionStatus, after: &SessionStatus) -> Result<(), OcpiError> {
    let started = |status: &SessionStatus| {
        !matches!(status, SessionStatus::Pending | SessionStatus::Reservation)
    };
    let forward =
        before == after || (!before.is_terminal() && (started(after) || !started(before)));
    if forward {
        return Ok(());
    }
    Err(OcpiError::Remote {
        status_code: ocpi_kit::transport::StatusCode::new(2001),
        status_message: Some(format!(
            "a {} session cannot become {}",
            status_word(before),
            status_word(after)
        )),
    })
}

fn status_word(status: &SessionStatus) -> String {
    serde_json::to_value(status)
        .ok()
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .unwrap_or_default()
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use SessionStatus::{Active, Completed, Invalid, Pending, Reservation};

    #[test]
    fn a_session_moves_forward_and_a_finished_one_stays_finished() {
        for (before, after) in [
            (Pending, Reservation),
            (Reservation, Active),
            (Pending, Active),
            (Active, Active),
            (Active, Completed),
            (Active, Invalid),
            (Pending, Invalid),
            (Completed, Completed),
        ] {
            assert!(
                moves_forward(&before, &after).is_ok(),
                "{before:?} → {after:?}"
            );
        }
        for (before, after) in [
            (Completed, Active),
            (Completed, Reservation),
            (Completed, Invalid),
            (Invalid, Active),
            (Invalid, Completed),
            (Active, Pending),
            (Active, Reservation),
        ] {
            assert!(
                moves_forward(&before, &after).is_err(),
                "{before:?} → {after:?}"
            );
        }
    }
}
