//! The first grant: the desk makes a one-time code, the signed-in person
//! redeems it. The journal holds the code's keyed hash and the grant sealed
//! under the person's key, never the code, the issuer or the `sub`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::extract::{State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode};
use axum::{Extension, Json};
use emob_service::Actor;
use emob_service::journal::Journal;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{Change, Kind, MAX_GRANTS};
use crate::http::{Shared, lock, payload};
use crate::{Book, Event};

/// An invitation is open for fourteen days.
const OPEN_FOR: time::Duration = time::Duration::days(14);
/// Failed redemptions a subject may make in a minute.
const TRIES: u8 = 5;
const WINDOW: Duration = Duration::from_mins(1);

/// What an open invitation grants.
#[derive(Debug, Clone)]
pub(crate) struct Invitation {
    kind: Kind,
    reference: String,
    expires_at: OffsetDateTime,
}

/// The open invitations, by the keyed hash of their code.
#[derive(Debug, Clone, Default)]
pub(crate) struct Invitations(BTreeMap<String, Invitation>);

impl Invitations {
    pub(crate) fn invited(
        &mut self,
        hash: String,
        kind: Kind,
        reference: String,
        expires_at: OffsetDateTime,
    ) {
        self.0.insert(
            hash,
            Invitation {
                kind,
                reference,
                expires_at,
            },
        );
    }

    pub(crate) fn redeemed(&mut self, hash: &str) {
        self.0.remove(hash);
    }

    /// The open invitations to any of `targets`, by hash.
    pub(crate) fn to<'a>(
        &'a self,
        targets: &'a std::collections::BTreeSet<(Kind, String)>,
    ) -> impl Iterator<Item = String> + 'a {
        self.0
            .iter()
            .filter(|(_, open)| targets.contains(&(open.kind, open.reference.clone())))
            .map(|(hash, _)| hash.clone())
    }
}

/// Failed redemptions per signed-in subject. An address is never counted:
/// behind the portal every customer has the same one.
#[derive(Default)]
pub(crate) struct Tries(BTreeMap<String, (Instant, u8)>);

impl Tries {
    fn spent(&mut self, subject: &str, now: Instant) -> bool {
        self.0
            .retain(|_, (since, _)| now.duration_since(*since) < WINDOW);
        self.0
            .get(subject)
            .is_some_and(|(_, tries)| *tries >= TRIES)
    }

    fn failed(&mut self, subject: &str, now: Instant) {
        self.0.entry(subject.to_owned()).or_insert((now, 0)).1 += 1;
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Invite {
    kind: Kind,
    reference: String,
}

#[derive(Serialize)]
pub(super) struct Invited {
    /// Shown once: only its hash is kept.
    code: String,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Redeem {
    code: String,
}

/// A code as it is hashed: its 32 hex digits, however it was typed.
fn canonical(code: &str) -> Option<String> {
    let digits: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    (digits.len() == 32 && digits.bytes().all(|b| b.is_ascii_hexdigit())).then_some(digits)
}

impl<J: Journal> Book<J> {
    fn code_hash(&self, code: &str) -> String {
        self.state()
            .key
            .digest("empd/customer-invitation/v1", code.as_bytes())
            .hex()
            .to_owned()
    }

    fn invite(
        &mut self,
        catalog: &crate::enrol::Catalog,
        actor: &Actor,
        invite: Invite,
        now: OffsetDateTime,
    ) -> Result<Invited, StatusCode> {
        self.customer_ready()?;
        match invite.kind {
            Kind::Account => {
                catalog.account(&invite.reference)?;
            }
            Kind::Agreement => {
                self.receipt(&invite.reference)?
                    .ok_or(StatusCode::NOT_FOUND)?;
            }
        }
        // 128 random bits, in four-digit groups a person can type.
        let mut bytes = [0_u8; 16];
        aws_lc_rs::rand::fill(&mut bytes).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        let digits = hex::encode_upper(bytes);
        let code = digits
            .as_bytes()
            .chunks(4)
            .map(|group| core::str::from_utf8(group).expect("hex digits"))
            .collect::<Vec<_>>()
            .join("-");
        let expires_at = now + OPEN_FOR;
        self.record_fact(
            actor,
            Event::Invited {
                hash: self.code_hash(&digits),
                kind: invite.kind,
                reference: invite.reference,
                expires_at,
            },
        )
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        Ok(Invited { code, expires_at })
    }

    /// Bind the invitation to `subject`: the grant and the redemption are one fact.
    fn redeem(
        &mut self,
        catalog: &crate::enrol::Catalog,
        subject: &str,
        code: &str,
        now: OffsetDateTime,
    ) -> Result<(), StatusCode> {
        self.customer_ready()?;
        let hash = canonical(code)
            .map(|digits| self.code_hash(&digits))
            .ok_or(StatusCode::NOT_FOUND)?;
        let open = self
            .state()
            .invitations
            .0
            .get(&hash)
            .filter(|invitation| now < invitation.expires_at)
            .cloned()
            .ok_or(StatusCode::NOT_FOUND)?;
        let held = self.state().grants.subjects.get(subject);
        if held.is_some_and(|a| a.targets.len() >= MAX_GRANTS) {
            return Err(StatusCode::CONFLICT);
        }
        let profile = match open.kind {
            Kind::Account => Some(self.profile_digest(catalog.account(&open.reference)?)?),
            Kind::Agreement => None,
        };
        let (subject_tag, change) = self.seal_grant(&Change {
            subject: subject.to_owned(),
            kind: open.kind,
            reference: open.reference,
            granted: true,
            profile,
        })?;
        self.record_fact(
            &Actor::service("portald"),
            Event::InvitationRedeemed {
                hash,
                at: now,
                subject_tag,
                change,
            },
        )
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
        self.customer_ready()
    }
}

/// `POST /v1/empd/customer/invitations`: a code for one agreement or account, shown once.
pub(super) async fn invite<J: Journal>(
    State(shared): State<Shared<J>>,
    Extension(actor): Extension<Actor>,
    input: Result<Json<Invite>, JsonRejection>,
) -> Result<Json<Invited>, StatusCode> {
    let input = payload(input)?;
    lock(&shared.book)
        .invite(&shared.catalog, &actor, input, (shared.clock)())
        .map(Json)
}

/// `POST /v1/empd/customer/invitations/redeem`: the person the access token names takes the grant.
pub(super) async fn redeem<J: Journal>(
    State(shared): State<Shared<J>>,
    headers: HeaderMap,
    input: Result<Json<Redeem>, JsonRejection>,
) -> Result<StatusCode, StatusCode> {
    let subject = super::person(&shared, &headers).await?;
    let input = payload(input)?;
    let now = Instant::now();
    // Held from the check to the count, so tries at once are counted one by one.
    let mut tries = lock(&shared.tries);
    if tries.spent(&subject, now) {
        return Err(StatusCode::TOO_MANY_REQUESTS);
    }
    let taken = lock(&shared.book).redeem(&shared.catalog, &subject, &input.code, (shared.clock)());
    match taken {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(StatusCode::NOT_FOUND) => {
            tries.failed(&subject, now);
            Err(StatusCode::NOT_FOUND)
        }
        Err(status) => Err(status),
    }
}
