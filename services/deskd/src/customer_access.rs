//! Named staff invite a customer to an agreement or account, and review a
//! person's access at its owner before taking a grant away.

use std::sync::Arc;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::Page;
use crate::api::{Answer, Body, Problem, Writer, at, valid_reference};
use crate::fetch::Why;
use crate::retail::valid_account;

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/customer-access/invite", post(invite))
        .route("/customer-access/open", post(open))
        .route("/customer-access/revoke", post(revoke))
}

/// What a grant opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum GrantKind {
    /// A billing account.
    Account,
    /// A driver agreement.
    Agreement,
}

impl GrantKind {
    fn takes(self, reference: &str) -> bool {
        match self {
            Self::Account => valid_account(reference),
            Self::Agreement => valid_reference(reference),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Invite {
    kind: GrantKind,
    reference: String,
}

/// The code `empd` made: it keeps the hash, so this answer is the only copy.
#[derive(Clone, Deserialize, Serialize, JsonSchema)]
pub struct Invitation {
    /// The code, shown once.
    pub code: String,
    /// Until when it can be redeemed.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires_at: time::OffsetDateTime,
}

async fn invite(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Invite>,
) -> Answer<Invitation> {
    if !asked.kind.takes(&asked.reference) {
        return Err(Problem::invalid().at("reference"));
    }
    desk.reader
        .operator_action(
            &at(&desk.empd, "/v1/empd/customer/invitations"),
            &operator.token,
            &json!(asked),
        )
        .await
        .map(Json)
        .map_err(|why| Problem::asked("empd", why))
}

/// What one person may see in the portal.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct CustomerAccess {
    /// The person, as the identity provider names them.
    pub subject: String,
    /// The version of this record.
    pub revision: u64,
    /// Billing accounts.
    pub accounts: Vec<String>,
    /// Agreements.
    pub agreements: Vec<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Subject {
    subject: String,
}

fn valid_subject(subject: &str) -> bool {
    !subject.is_empty() && subject.len() <= 64
}

async fn open(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Subject>,
) -> Answer<CustomerAccess> {
    if !valid_subject(&asked.subject) {
        return Err(Problem::invalid().at("subject"));
    }
    match desk
        .reader
        .operator_action::<CustomerAccess>(
            &at(&desk.empd, "/v1/empd/customer/access"),
            &operator.token,
            &json!(asked),
        )
        .await
    {
        Ok(access) if access.subject == asked.subject => Ok(Json(access)),
        Ok(_) => Err(Problem::unavailable("empd")),
        Err(why) => Err(Problem::asked("empd", why)),
    }
}

/// One grant taken away, on the version of the record it was read from.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Revoke {
    subject: String,
    revision: u64,
    kind: GrantKind,
    reference: String,
}

async fn revoke(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Revoke>,
) -> Answer<CustomerAccess> {
    if !asked.kind.takes(&asked.reference) || !valid_subject(&asked.subject) {
        return Err(Problem::invalid());
    }
    match desk
        .reader
        .operator_action::<CustomerAccess>(
            &at(&desk.empd, "/v1/empd/customer/grants"),
            &operator.token,
            &json!(asked),
        )
        .await
    {
        Ok(access) if access.subject == asked.subject => Ok(Json(access)),
        Ok(_) => Err(Problem::confirmed("empd", Why::Unreadable)),
        Err(why) => Err(Problem::confirmed("empd", why)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_invitation_names_an_account_or_an_agreement_and_not_one_as_the_other() {
        assert!(GrantKind::Account.takes("PAYER-1"));
        assert!(GrantKind::Agreement.takes(&"a".repeat(64)));
        assert!(!GrantKind::Agreement.takes("PAYER-1"));
        assert!(!valid_subject("") && !valid_subject(&"s".repeat(65)));
    }
}
