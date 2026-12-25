//! A privacy operator reviews the portal bindings and confirms their destruction in independent custody.
use axum::{
    Extension, Json, Router,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
    routing::post,
};
use emob_service::{Actor, Operators, journal::Journal};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use time::OffsetDateTime;

use super::{Kind, Subject};
use crate::{
    Book,
    http::{Shared, lock, payload},
};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Policy {
    PortalAccessV1,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub(crate) struct Receipt {
    pub(crate) policy: Policy,
    pub(crate) operation: String,
    pub(crate) actor: Actor,
    #[serde(with = "time::serde::rfc3339")]
    pub(crate) erased_at: OffsetDateTime,
    pub(crate) revision: u64,
    pub(crate) accounts: usize,
    pub(crate) agreements: usize,
    /// The hashes of the open invitations to what the person held, withdrawn
    /// with it. Kept here so a confirmation interrupted before the journal
    /// witnessed it still withdraws them.
    pub(crate) invitations: Vec<String>,
}

/// Whom an erasure is announced to, and as what.
#[derive(Clone, Debug)]
pub(crate) struct Notify {
    /// This deployment's `empd`.
    pub(crate) emitter: emob_service::cloudevent::Emitter,
    /// The subscribers that take `de.emob.customer.erased`.
    pub(crate) announce: Vec<String>,
}

#[derive(Clone)]
pub(crate) struct Pending {
    tag: String,
    operation: String,
    revision: u64,
    created: Instant,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Outcome {
    Active {
        #[serde(flatten)]
        counts: Counts,
    },
    Ready {
        #[serde(flatten)]
        counts: Counts,
        operation: String,
    },
    Erased {
        #[serde(flatten)]
        receipt: Receipt,
    },
}

#[derive(Serialize)]
struct Report {
    subject: String,
    #[serde(flatten)]
    outcome: Outcome,
}

#[derive(Serialize)]
struct Counts {
    policy: Policy,
    revision: u64,
    accounts: usize,
    agreements: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    subject: String,
    operation: String,
}

impl<J: Journal> Book<J> {
    /// The erasure that answers for `subject` now, and the tag a new one
    /// would take. The last erasure answers until the person is granted
    /// something again, and always while the journal has not witnessed it.
    fn last_erasure(
        &self,
        subject: &str,
    ) -> Result<(Option<(String, Receipt)>, String), StatusCode> {
        let generations = self.generations(subject)?;
        let grants = &self.state().grants;
        let erased = generations.erased.filter(|(tag, _)| {
            !grants.subjects.contains_key(subject) || !grants.witnessed.contains(tag)
        });
        Ok((erased, generations.current))
    }

    fn erasure_counts(&self, subject: &str) -> Result<Counts, StatusCode> {
        let current = self.state().grants.subjects.get(subject);
        if current.is_none() {
            return Err(StatusCode::NOT_FOUND);
        }
        let agreements = current.map_or(0, |a| {
            a.targets
                .keys()
                .filter(|(kind, _)| *kind == Kind::Agreement)
                .count()
        });
        Ok(Counts {
            policy: Policy::PortalAccessV1,
            accounts: current.map_or(0, |a| a.targets.len()) - agreements,
            agreements,
            revision: current.map_or(0, |a| a.revision),
        })
    }

    fn erasure_status(
        &mut self,
        subject: String,
        reviewer: Option<&Actor>,
    ) -> Result<Report, StatusCode> {
        self.customer_ready()?;
        let (erased, tag) = self.last_erasure(&subject)?;
        let outcome = if let Some((_, receipt)) = erased {
            Outcome::Erased { receipt }
        } else {
            let counts = self.erasure_counts(&subject)?;
            if let Some(actor) = reviewer {
                let mut bytes = [0u8; 32];
                aws_lc_rs::rand::fill(&mut bytes).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
                let operation = hex::encode(bytes);
                self.erasure_reviews.insert(
                    actor.clone(),
                    Pending {
                        tag,
                        operation: operation.clone(),
                        revision: counts.revision,
                        created: Instant::now(),
                    },
                );
                Outcome::Ready { counts, operation }
            } else {
                Outcome::Active { counts }
            }
        };
        Ok(Report { subject, outcome })
    }

    fn erase_customer(
        &mut self,
        actor: &Actor,
        input: Confirmation,
        notify: &Notify,
        now: OffsetDateTime,
    ) -> Result<Report, StatusCode> {
        self.customer_ready()?;
        if !crate::enrol::handle_valid(&input.operation) {
            return Err(StatusCode::BAD_REQUEST);
        }
        let (erased, current) = self.last_erasure(&input.subject)?;
        let (tag, receipt) = if let Some((tag, saved)) = erased {
            if saved.actor != *actor || saved.operation != input.operation {
                return Err(StatusCode::CONFLICT);
            }
            (tag, saved)
        } else {
            let tag = current;
            let counts = self.erasure_counts(&input.subject)?;
            let valid = self.erasure_reviews.get(actor).is_some_and(|pending| {
                pending.tag == tag
                    && pending.operation == input.operation
                    && pending.revision == counts.revision
                    && pending.created.elapsed() < Duration::from_mins(5)
            });
            if !valid {
                return Err(StatusCode::CONFLICT);
            }
            let invitations = self
                .state()
                .grants
                .subjects
                .get(&input.subject)
                .map_or_else(Vec::new, |held| {
                    let targets = held.targets.keys().cloned().collect();
                    self.state().invitations.to(&targets).collect()
                });
            let receipt = Receipt {
                invitations,
                policy: counts.policy,
                actor: actor.clone(),
                operation: input.operation,
                revision: counts.revision,
                accounts: counts.accounts,
                agreements: counts.agreements,
                erased_at: now,
            };
            let receipt = self
                .state()
                .custody
                .erase(&tag, &receipt)
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            (tag, receipt)
        };
        let witnessed = self.state().grants.witnessed.contains(&tag);
        let settlement = if witnessed {
            None
        } else {
            Some(self.settle_erasure(
                actor,
                notify,
                &input.subject,
                &tag,
                &receipt.operation,
                receipt.erased_at,
            )?)
        };
        self.erasure_reviews.retain(|_, r| r.tag != tag);
        self.forget_customer_grants(&input.subject);
        if let Some(settlement) = settlement {
            self.record_fact(
                actor,
                crate::Event::CustomerErased {
                    subject_tag: tag.clone(),
                    operation: receipt.operation.clone(),
                    owed: settlement.owed,
                    answered: settlement.answered,
                    invitations: receipt.invitations.clone(),
                },
            )
            .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
            self.customer_ready()?;
        }
        Ok(Report {
            subject: input.subject,
            outcome: Outcome::Erased { receipt },
        })
    }
}

async fn status<J: Journal>(
    State(shared): State<Shared<J>>,
    input: Result<Json<Subject>, JsonRejection>,
) -> Result<Json<Report>, StatusCode> {
    let subject = payload(input)?.subject;
    lock(&shared.book).erasure_status(subject, None).map(Json)
}

async fn review<J: Journal>(
    State(shared): State<Shared<J>>,
    Extension(actor): Extension<Actor>,
    input: Result<Json<Subject>, JsonRejection>,
) -> Result<Json<Report>, StatusCode> {
    let subject = payload(input)?.subject;
    lock(&shared.book)
        .erasure_status(subject, Some(&actor))
        .map(Json)
}

async fn confirm<J: Journal>(
    State(shared): State<Shared<J>>,
    Extension(actor): Extension<Actor>,
    input: Result<Json<Confirmation>, JsonRejection>,
) -> Result<Json<Report>, StatusCode> {
    let input = payload(input)?;
    let mut book = lock(&shared.book);
    let report = book.erase_customer(&actor, input, &shared.notify, (shared.clock)());
    shared.owed.notify_one();
    report.map(Json)
}

pub(super) fn routes<J: Journal>(shared: Shared<J>, operators: Operators) -> Router {
    let router = Router::new()
        .route("/v1/empd/customer/erasure/status", post(status::<J>))
        .route("/v1/empd/customer/erasure/review", post(review::<J>))
        .route("/v1/empd/customer/erasure/confirm", post(confirm::<J>))
        .route(
            "/v1/empd/customer/erasure/requests",
            post(super::request::requests::<J>),
        )
        .with_state(shared);
    emob_service::serve::privacy_only(router, operators)
}
