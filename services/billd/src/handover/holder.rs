//! `account-holder@1`: who an account's bills go to, composed at send time
//! from `[[retail_accounts]]` and what the payer last chose in the account
//! system's portal.

use std::sync::Arc;

use emob_billing::handover::contract;
use emob_service::estate::{RetailAccount, RetailAccountKind};
use emob_service::vault::DataKey;
use serde_json::{Value, json};
use time::OffsetDateTime;

use super::feed::DeliveryChange;
use super::{Due, Kind, Queue};

/// The accounts the estate leads, and the key their holders are digested under.
pub(crate) struct Holders {
    accounts: Vec<RetailAccount>,
    key: Arc<DataKey>,
}

/// A holder as it would be sent now.
pub(crate) struct Composed {
    /// The `account-holder@1` document.
    pub body: Value,
    /// Keyed, over everything but the reference: it names nobody.
    pub digest: String,
}

impl Composed {
    /// The handover that sends this holder.
    pub(crate) fn due(&self, account: &str, valid_from: String, at: OffsetDateTime) -> Due {
        Due {
            reference: self.body["client_reference"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            account: account.to_owned(),
            kind: Kind::Holder,
            period: None,
            revision: None,
            valid_from: Some(valid_from),
            holder_digest: Some(self.digest.clone()),
            receivable: None,
            at,
        }
    }
}

impl Holders {
    pub(crate) const fn new(accounts: Vec<RetailAccount>, key: Arc<DataKey>) -> Self {
        Self { accounts, key }
    }

    /// Whether the estate leads `account`.
    pub(crate) fn leads(&self, account: &str) -> bool {
        self.accounts.iter().any(|a| a.id == account)
    }

    /// The holder of `account` for `agreements`, applying from `valid_from`.
    /// Nothing for an account the estate does not name, or without a contract.
    pub(crate) fn compose(
        &self,
        account: &str,
        agreements: &[String],
        change: Option<&DeliveryChange>,
        valid_from: &str,
    ) -> Option<Composed> {
        let payer = self.accounts.iter().find(|a| a.id == account)?;
        if agreements.is_empty() || agreements.len() > 100 {
            return None;
        }
        let party = match payer.kind {
            RetailAccountKind::Private => json!({ "kind": "individual", "full_name": payer.name }),
            RetailAccountKind::Fleet => {
                let mut party = json!({ "kind": "organization", "name": payer.name });
                if let Some(vat_id) = &payer.vat_id {
                    party["vat_id"] = json!(vat_id);
                }
                party
            }
        };
        // The payer's own choice in the portal stands over the estate's.
        let email = match change {
            Some(change) => change.email(),
            None => payer.electronic_address.clone(),
        };
        let mut delivery = json!({
            "channel": change.map_or(payer.delivery.as_str(), |c| c.channel.as_str()),
        });
        let consented = match change {
            Some(change) => change.consented_on.clone(),
            None => payer.consented_on.map(|day| day.to_string()),
        };
        if let Some(day) = consented {
            delivery["consented_on"] = json!(day);
        }
        if change.is_none()
            && let Some(id) = &payer.peppol_id
        {
            delivery["peppol_id"] = json!(id);
        }
        let mut body = json!({
            "profile": "account-holder@1",
            "producer": "emob",
            "holder": format!("emob:holder/{account}"),
            "party": party,
            "contracts": agreements.iter().map(|id| contract(id)).collect::<Vec<_>>(),
            "postal_address": {
                "street": payer.street,
                "postal_code": payer.post_code,
                "city": payer.city,
                "country": payer.country,
            },
            "delivery": delivery,
            "language": payer.language,
            "valid_from": valid_from,
        });
        if let Some(email) = email {
            body["contact"] = json!({ "email": email });
        }
        let digest = self
            .key
            .digest("billd/holder/v1", body.to_string().as_bytes())
            .hex()
            .to_owned();
        body["client_reference"] = json!(format!("holder/{account}/{}", &digest[..16]));
        Some(Composed { body, digest })
    }

    /// The holder that is due now, if the one that stands is not who the
    /// holder is: before an account's first month, and after every change.
    pub(crate) fn due(
        &self,
        queue: &Queue,
        account: &str,
        agreements: &[String],
        today: time::Date,
        at: OffsetDateTime,
    ) -> Option<Due> {
        let change = queue.delivery(account);
        if let Some(stands) = queue.holder(account) {
            let since = stands.due.valid_from.as_deref().unwrap_or_default();
            let same = self
                .compose(account, agreements, change, since)
                .is_some_and(|now| Some(&now.digest) == stands.due.holder_digest.as_ref());
            if same {
                return None;
            }
        }
        let today = today.to_string();
        self.compose(account, agreements, change, &today)
            .map(|composed| composed.due(account, today, at))
    }
}
