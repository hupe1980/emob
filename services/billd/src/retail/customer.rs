//! Customer reads use current grants from the agreement owner on every request.
use std::sync::Arc;

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::{Json, Router, routing::post};
use base64::Engine as _;
use emob_core::{EvseId, PartyId};
use emob_service::journal::Journal;
use serde::{Deserialize, Serialize};

use super::http::Shared;

const PAGE_SIZE: usize = 25;

#[derive(Deserialize)]
struct Access {
    subject: String,
    agreements: Vec<AgreementGrant>,
}

#[derive(Deserialize)]
struct AgreementGrant {
    agreement: String,
    emaid: String,
    reference: String,
    point: EvseId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryRequest {
    #[serde(default)]
    page: u32,
}

#[derive(Serialize)]
struct History {
    receipts: Vec<ChargingSession>,
    next_page: Option<u32>,
}

#[derive(Serialize)]
struct ChargingSession {
    point: EvseId,
    kwh: String,
    #[serde(with = "time::serde::rfc3339")]
    ended_at: time::OffsetDateTime,
    agreement: String,
    source: String,
    /// For energy the car fed back: what it earned, in EUR. `kwh` is what was
    /// fed back then.
    #[serde(skip_serializing_if = "Option::is_none")]
    earned: Option<String>,
    /// The receipt link of a session at emob's own point.
    #[serde(skip_serializing_if = "Option::is_none")]
    receipt: Option<String>,
    /// The partner CPO whose point it was.
    #[serde(skip_serializing_if = "Option::is_none")]
    cpo: Option<String>,
    /// The partner's signed values that verified, for transparency software.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    signed_values: Vec<crate::SignedValue>,
}

fn trusted_receipt<'a>(url: &'a str, prefix: Option<&str>) -> Option<&'a str> {
    let token = url.strip_prefix(prefix?)?;
    if token.len() != 22 {
        return None;
    }
    let mut decoded = [0_u8; 16];
    (base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode_slice(token, &mut decoded)
        .ok()?
        == 16)
        .then_some(url)
}

fn page<T>(rows: impl Iterator<Item = T>, offset: usize) -> (Vec<T>, bool) {
    let mut rows = rows.skip(offset);
    let items = rows.by_ref().take(PAGE_SIZE).collect();
    (items, rows.next().is_some())
}

impl Access {
    fn history(
        &self,
        state: &crate::Billd,
        provider: &PartyId,
        prefix: Option<&str>,
        index: u32,
    ) -> History {
        let offset = (index as usize).saturating_mul(PAGE_SIZE);
        let ledger = &state.retail;
        let rows = self.agreements.iter().flat_map(|grant| {
            let own = ledger
                .agreement_receipts
                .get(&grant.agreement)
                .into_iter()
                .flatten();
            let reference = emob_service::estate::roaming_reference(&grant.agreement);
            let roamed = ledger.roamed_receipts.get(&reference).into_iter().flatten();
            let mut keys: Vec<_> = own.chain(roamed).collect();
            keys.sort_unstable_by(|a, b| b.cmp(a));
            keys.into_iter().filter_map(move |(_, key)| {
                let received = state.received.get(key)?;
                let binding = received.retail.as_ref()?;
                if &received.partner != provider || binding.emaid != grant.emaid {
                    return None;
                }
                let receipt = if received.roamed.is_some() {
                    // Named by the reference emob gave the partner for this
                    // agreement; the point is the partner's.
                    if received.cdr.authorization_reference.as_deref() != Some(reference.as_str()) {
                        return None;
                    }
                    None
                } else {
                    if binding.agreement != grant.agreement
                        || binding.reference != grant.reference
                        || received.cdr.evse_id != grant.point
                    {
                        return None;
                    }
                    let receipt = received
                        .receipt
                        .as_deref()
                        .and_then(|url| trusted_receipt(url, prefix));
                    // A discharge may be delivered before its session's receipt
                    // is filed; the row of the draw links it.
                    if receipt.is_none() && received.feed_back.is_none() {
                        return None;
                    }
                    receipt
                };
                Some((grant, key, receipt, received))
            })
        });
        let (rows, more_receipts) = page(rows, offset);
        let receipts = rows
            .into_iter()
            .map(|(grant, key, receipt, received)| ChargingSession {
                point: received.cdr.evse_id.clone(),
                kwh: received.cdr.total_energy.kwh().normalize().to_string(),
                ended_at: on_the_clock(state.zone(), received.cdr.ended_at),
                agreement: grant.agreement.clone(),
                source: key.clone(),
                earned: received
                    .feed_back
                    .as_ref()
                    .map(|credit| super::money(credit.amount.amount())),
                receipt: receipt.map(str::to_owned),
                cpo: received.roamed.as_ref().map(|r| r.cpo.to_string()),
                signed_values: received.signed_values.clone(),
            })
            .collect();
        History {
            receipts,
            next_page: more_receipts.then(|| index.saturating_add(1)),
        }
    }
}

/// The instant with the offset the billing time zone had.
fn on_the_clock(zone: &emob_core::TimeZone, at: time::OffsetDateTime) -> time::OffsetDateTime {
    time::UtcOffset::from_whole_seconds(zone.local(at).offset_seconds)
        .map_or(at, |offset| at.to_offset(offset))
}

async fn authorize<J: Journal>(
    owner: &Shared<J>,
    headers: &HeaderMap,
) -> Result<Access, StatusCode> {
    let mut access: Access = owner
        .provider_json(&owner.customer_url, headers, &serde_json::json!({}))
        .await
        .map_err(|status| {
            if status == StatusCode::UNAUTHORIZED {
                status
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            }
        })?;
    if access.subject.is_empty() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    access
        .agreements
        .sort_unstable_by(|a, b| a.agreement.cmp(&b.agreement));
    Ok(access)
}

async fn history<J: Journal>(
    State(owner): State<Arc<Shared<J>>>,
    headers: HeaderMap,
    Json(req): Json<HistoryRequest>,
) -> Result<Json<History>, StatusCode> {
    let access = authorize(&owner, &headers).await?;
    let books = owner.books();
    if books.is_halted() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Json(access.history(
        books.state(),
        &owner.provider,
        owner.receipt_prefix.as_deref(),
        req.page,
    )))
}

pub(super) fn routes<J: Journal>(owner: Arc<Shared<J>>) -> Router {
    Router::new()
        .route("/v1/billd/customer/history", post(history::<J>))
        .with_state(owner)
}
