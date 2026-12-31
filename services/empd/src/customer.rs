//! Who a customer is, by the identity provider's access token, and the
//! journalled access of that person to agreements or billing accounts.
pub(crate) mod erasure;
pub(crate) mod invitation;
pub mod request;

use std::collections::BTreeMap;

use axum::extract::{DefaultBodyLimit, State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode, header};
use axum::{Extension, Json, Router, routing::post};
use emob_service::journal::Journal;
use emob_service::vault::{DataKey, Digest, Sealed};
use emob_service::{Actor, Operators};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::http::{Shared, lock, payload};
use crate::{Book, Event};

const PURPOSE: &str = "empd/customer-grant/v2";
const MAX_GRANTS: usize = 256;

/// What a grant opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// One charging agreement.
    Agreement,
    /// One billing account.
    Account,
}

/// A revocation: the desk takes a grant away; an invitation gives one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Revoke {
    subject: String,
    kind: Kind,
    reference: String,
    revision: u64,
}

#[derive(Serialize, Deserialize)]
struct Change {
    subject: String,
    kind: Kind,
    reference: String,
    granted: bool,
    profile: Option<Digest>,
}

#[derive(Clone, Default)]
struct Assignment {
    revision: u64,
    targets: BTreeMap<(Kind, String), Option<Digest>>,
}

#[derive(Default, Clone)]
pub(crate) struct Grants {
    subjects: BTreeMap<String, Assignment>,
    witnessed: std::collections::BTreeSet<String>,
    unreadable: bool,
}

impl core::fmt::Debug for Grants {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Grants").finish_non_exhaustive()
    }
}

impl Grants {
    pub(crate) const fn readable(&self) -> bool {
        !self.unreadable
    }

    pub(crate) fn reject_custody(&mut self) {
        self.unreadable = true;
    }

    pub(crate) fn forget(&mut self, subject: &str) {
        self.subjects.remove(subject);
    }

    fn apply(&mut self, change: Change) {
        let assignment = self.subjects.entry(change.subject).or_default();
        let target = (change.kind, change.reference);
        if change.granted {
            assignment.targets.insert(target, change.profile);
        } else {
            assignment.targets.remove(&target);
        }
        assignment.revision += 1;
    }

    fn view(&self, subject: String) -> Access {
        let mut access = Access {
            subject,
            accounts: Vec::new(),
            agreements: Vec::new(),
            revision: 0,
        };
        if let Some(assignment) = self.subjects.get(&access.subject) {
            access.revision = assignment.revision;
            for (kind, id) in assignment.targets.keys() {
                match kind {
                    Kind::Account => &mut access.accounts,
                    Kind::Agreement => &mut access.agreements,
                }
                .push(id.clone());
            }
        }
        access
    }
}

#[derive(Serialize)]
struct Access {
    subject: String,
    accounts: Vec<String>,
    agreements: Vec<String>,
    revision: u64,
}

#[derive(Serialize)]
struct CustomerView {
    subject: String,
    accounts: Vec<String>,
    agreements: Vec<AgreementView>,
}

#[derive(Serialize)]
struct AgreementView {
    agreement: String,
    emaid: emob_core::ContractId,
    point: emob_core::EvseId,
    plan: String,
    reference: String,
    #[serde(with = "time::serde::rfc3339::option")]
    ended_at: Option<OffsetDateTime>,
    #[serde(skip_serializing_if = "Option::is_none")]
    withdrawal_status: Option<crate::withdrawal::Stage>,
}

/// The blinded name of a subject's custody key. An erasure ends a generation:
/// what the person is granted afterwards is sealed under the next one.
fn tag_at(master: &DataKey, subject: &str, generation: u32) -> String {
    master
        .digest(
            "empd/customer-subject/v2",
            format!("{generation}:{subject}").as_bytes(),
        )
        .hex()
        .to_owned()
}

/// A subject's tags in custody.
pub(crate) struct Generations {
    /// The last erased generation, with its receipt.
    pub(crate) erased: Option<(String, erasure::Receipt)>,
    /// The generation grants are sealed under now.
    pub(crate) current: String,
}

impl crate::Empd {
    pub(crate) fn generations(&self, subject: &str) -> anyhow::Result<Generations> {
        let mut erased = None;
        let mut generation = 0;
        loop {
            let tag = tag_at(&self.key, subject, generation);
            match self.custody.receipt(&tag)? {
                Some(receipt) => erased = Some((tag, receipt)),
                None => {
                    return Ok(Generations {
                        erased,
                        current: tag,
                    });
                }
            }
            generation += 1;
        }
    }

    fn apply_customer_grant(&mut self, tag: &str, sealed: &Sealed) {
        let key = match self.custody.key(tag) {
            Ok(Some(key)) => key,
            Ok(None) => return, // Current custody carries a durable erasure receipt.
            Err(_) => return self.grants.unreadable = true,
        };
        let change = key
            .open(PURPOSE, sealed)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Change>(&bytes).ok())
            .filter(|change| {
                self.generations(&change.subject)
                    .is_ok_and(|generations| generations.current == tag)
            });
        match change {
            Some(change) => self.grants.apply(change),
            None => self.grants.unreadable = true,
        }
    }

    /// A grant changes; an invitation opens; a redemption spends it and applies its grant.
    pub(crate) fn apply_customer_access(&mut self, event: Event) {
        match event {
            Event::CustomerGrant {
                subject_tag,
                change,
            } => self.apply_customer_grant(&subject_tag, &change),
            Event::Invited {
                hash,
                kind,
                reference,
                expires_at,
            } => self.invitations.invited(hash, kind, reference, expires_at),
            Event::InvitationRedeemed {
                hash,
                subject_tag,
                change,
                ..
            } => {
                self.invitations.redeemed(&hash);
                self.apply_customer_grant(&subject_tag, &change);
            }
            _ => {}
        }
    }

    pub(crate) fn apply_erasure_witness(
        &mut self,
        tag: String,
        operation: &str,
        invitations: &[String],
    ) {
        match self.custody.receipt(&tag) {
            Ok(Some(receipt)) if receipt.operation == operation => {
                self.grants.witnessed.insert(tag);
                for hash in invitations {
                    self.invitations.redeemed(hash);
                }
            }
            _ => self.grants.reject_custody(),
        }
    }
}

impl<J: Journal> Book<J> {
    fn customer_ready(&self) -> Result<(), StatusCode> {
        if self.is_halted() || !self.state().grants.readable() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        Ok(())
    }

    fn generations(&self, subject: &str) -> Result<Generations, StatusCode> {
        self.state()
            .generations(subject)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
    }

    /// Seal one change of a subject's access and journal it with `event`.
    fn seal_grant(&self, change: &Change) -> Result<(String, Sealed), StatusCode> {
        let bytes = serde_json::to_vec(change).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let tag = self.generations(&change.subject)?.current;
        let key = self
            .state()
            .custody
            .ensure_key(&tag)
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let sealed = key.seal(PURPOSE, &bytes);
        Ok((tag, sealed))
    }

    fn revoke(&mut self, actor: &Actor, revoke: Revoke) -> Result<Access, StatusCode> {
        self.customer_ready()?;
        let grants = &self.state().grants;
        let current = grants
            .subjects
            .get(&revoke.subject)
            .ok_or(StatusCode::NOT_FOUND)?;
        let target = (revoke.kind, revoke.reference);
        if revoke.revision > current.revision {
            return Err(StatusCode::CONFLICT);
        }
        if !current.targets.contains_key(&target) {
            return Ok(grants.view(revoke.subject));
        }
        if revoke.revision != current.revision {
            return Err(StatusCode::CONFLICT);
        }
        let (subject_tag, change) = self.seal_grant(&Change {
            subject: revoke.subject.clone(),
            kind: target.0,
            reference: target.1,
            granted: false,
            profile: None,
        })?;
        self.record_fact(
            actor,
            Event::CustomerGrant {
                subject_tag,
                change,
            },
        )
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        self.customer_ready()?;
        Ok(self.state().grants.view(revoke.subject))
    }

    fn customer_view(
        &self,
        catalog: &crate::enrol::Catalog,
        subject: String,
    ) -> Result<CustomerView, StatusCode> {
        // An erased person still signs in, and sees nothing.
        self.customer_ready()?;
        let mut view = CustomerView {
            subject,
            accounts: Vec::new(),
            agreements: Vec::new(),
        };
        let Some(assignment) = self.state().grants.subjects.get(&view.subject) else {
            return Ok(view);
        };
        for ((kind, id), pin) in &assignment.targets {
            match kind {
                Kind::Account => {
                    if let Ok(account) = catalog.account(id)
                        && self
                            .profile_digest(account)
                            .is_ok_and(|digest| Some(&digest) == pin.as_ref())
                    {
                        view.accounts.push(id.clone());
                    }
                }
                Kind::Agreement => {
                    let agreement = self.receipt(id)?.ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
                    view.agreements.push(AgreementView {
                        agreement: id.clone(),
                        emaid: agreement.emaid,
                        point: agreement.offer.terms.point,
                        plan: agreement.offer.terms.code,
                        reference: agreement.offer.reference,
                        ended_at: self.state().ended_at(id),
                        withdrawal_status: self.state().withdrawals.stage(id),
                    });
                }
            }
        }
        Ok(view)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    subject: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

/// The longest `Authorization` value read: an access token is a few hundred bytes.
const MAX_BEARER: usize = 8 * 1024;

fn bearer(headers: &HeaderMap) -> Result<&str, StatusCode> {
    headers
        .get(header::AUTHORIZATION)
        .filter(|h| h.len() <= MAX_BEARER)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .ok_or(StatusCode::UNAUTHORIZED)
}

/// The person the request's access token names: type, signature, issuer,
/// audience and expiry are checked on every request [RFC 9068 §4].
pub(crate) async fn person<J: Journal>(
    shared: &Shared<J>,
    headers: &HeaderMap,
) -> Result<String, StatusCode> {
    let token = bearer(headers)?;
    let provider = shared.provider.as_ref().ok_or(StatusCode::UNAUTHORIZED)?;
    // A token expires by the real time, whatever clock the contracts run on.
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    match provider.access(token, now).await {
        Ok(person) => Ok(person.subject),
        Err(emob_service::oidc::Refused::Token(_)) => Err(StatusCode::UNAUTHORIZED),
        Err(refused) => {
            tracing::warn!("customer access: {refused}");
            Err(StatusCode::SERVICE_UNAVAILABLE)
        }
    }
}

async fn me<J: Journal>(
    State(shared): State<Shared<J>>,
    headers: HeaderMap,
    input: Result<Json<Empty>, JsonRejection>,
) -> Result<Json<CustomerView>, StatusCode> {
    payload(input)?;
    let subject = person(&shared, &headers).await?;
    lock(&shared.book)
        .customer_view(&shared.catalog, subject)
        .map(Json)
}

async fn access<J: Journal>(
    State(shared): State<Shared<J>>,
    input: Result<Json<Subject>, JsonRejection>,
) -> Result<Json<Access>, StatusCode> {
    let input = payload(input)?;
    let book = lock(&shared.book);
    book.customer_ready()?;
    if !book.state().grants.subjects.contains_key(&input.subject) {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(Json(book.state().grants.view(input.subject)))
}

async fn revoke<J: Journal>(
    State(shared): State<Shared<J>>,
    Extension(actor): Extension<Actor>,
    input: Result<Json<Revoke>, JsonRejection>,
) -> Result<Json<Access>, StatusCode> {
    let input = payload(input)?;
    lock(&shared.book).revoke(&actor, input).map(Json)
}

pub(crate) fn routes<J: Journal>(shared: Shared<J>, operators: Operators) -> Router {
    let staff = Router::new()
        .route("/v1/empd/customer/grants", post(revoke::<J>))
        .route("/v1/empd/customer/access", post(access::<J>))
        .route(
            "/v1/empd/customer/invitations",
            post(invitation::invite::<J>),
        )
        .with_state(shared.clone());
    Router::new()
        .route("/v1/empd/customer/me", post(me::<J>))
        .route(
            "/v1/empd/customer/invitations/redeem",
            post(invitation::redeem::<J>),
        )
        .with_state(shared.clone())
        .merge(erasure::routes(shared, operators.clone()))
        .merge(emob_service::serve::operator_write(staff, operators))
        .layer(DefaultBodyLimit::max(2048))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bearer_longer_than_eight_kibibytes_is_not_read() {
        let with = |length: usize| {
            let value = format!("Bearer {}", "A".repeat(length - "Bearer ".len()));
            let mut headers = HeaderMap::new();
            headers.insert(header::AUTHORIZATION, value.parse().unwrap());
            headers
        };
        assert_eq!(bearer(&with(MAX_BEARER)).map(str::len), Ok(MAX_BEARER - 7));
        assert_eq!(bearer(&with(MAX_BEARER + 1)), Err(StatusCode::UNAUTHORIZED));
    }
}
