use std::time::Duration;

use axum::http::StatusCode;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, RequestBuilder};
use serde::{Deserialize, de::DeserializeOwned};

use emob_service::Clock;
use emob_service::estate::Env;
use emob_service::session::{Sessions, Site};

use crate::{Estate, origin};

pub(crate) struct Owners {
    client: Client,
    empd: String,
    billd: String,
    /// The account system's portal: where the customer reads bills and balance.
    pub(crate) bills: Option<String>,
    receipt_origin: Option<String>,
    /// The provider's client, and everyone signed in.
    pub(crate) sign_in: std::sync::Arc<Sessions>,
    /// The operator's imprint and privacy notice, linked from every page.
    pub(crate) imprint: Option<String>,
    pub(crate) privacy: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct Customer {
    /// How the provider names this person; the desk finds them by it.
    pub subject: String,
    pub agreements: Vec<Agreement>,
    pub accounts: Vec<String>,
}

#[derive(Deserialize)]
pub(crate) struct Agreement {
    #[serde(rename = "agreement")]
    pub id: String,
    pub emaid: String,
    pub point: String,
    pub plan: String,
    pub reference: String,
    pub ended_at: Option<String>,
    pub withdrawal_status: Option<WithdrawalStatus>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum WithdrawalStatus {
    Received,
    Held,
    Approved,
    Declined,
}

#[derive(Deserialize)]
pub(crate) struct History {
    pub receipts: Vec<Receipt>,
    pub next_page: Option<u32>,
}

#[derive(Deserialize)]
pub(crate) struct Receipt {
    #[serde(with = "time::serde::rfc3339")]
    pub ended_at: time::OffsetDateTime,
    pub kwh: String,
    pub point: String,
    pub agreement: String,
    pub source: String,
    /// The car fed this energy back, and it earned this much, in EUR.
    #[serde(default)]
    pub earned: Option<String>,
    /// A session at emob's own point has a receipt link.
    #[serde(rename = "receipt", default)]
    pub link: Option<String>,
    /// A session at a partner's point names the partner.
    #[serde(default)]
    pub cpo: Option<String>,
    /// And carries the partner's signed values that verified.
    #[serde(default)]
    pub signed_values: Vec<SignedValue>,
}

#[derive(Deserialize)]
pub(crate) struct SignedValue {
    pub nature: String,
    pub signed_data: String,
}

/// 32 bytes in lower-case hex: an offer reference.
pub(crate) fn valid_reference(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

async fn send(request: RequestBuilder) -> Result<reqwest::Response, StatusCode> {
    let response = request
        .send()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    match response.status() {
        StatusCode::OK | StatusCode::NO_CONTENT => Ok(response),
        status @ (StatusCode::UNAUTHORIZED
        | StatusCode::CONFLICT
        | StatusCode::NOT_FOUND
        | StatusCode::TOO_MANY_REQUESTS) => Err(status),
        _ => Err(StatusCode::SERVICE_UNAVAILABLE),
    }
}

async fn json<T: DeserializeOwned>(request: RequestBuilder) -> Result<T, StatusCode> {
    const LIMIT: usize = 1024 * 1024;
    let mut response = send(request.timeout(Duration::from_secs(5))).await?;
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
    {
        if chunk.len() > LIMIT - bytes.len() {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| StatusCode::SERVICE_UNAVAILABLE)
}

impl Owners {
    pub(crate) fn new(estate: &Estate, env: &Env, clock: Clock) -> anyhow::Result<Self> {
        let origin = origin(&estate.portal.public_url)?
            .origin()
            .ascii_serialization();
        let section = &estate.portal.sign_in;
        let sign_in = Sessions::new(
            section,
            section.client_secret("portal.sign_in", env)?,
            Site {
                cookie: "__Host-emob_customer",
                origin,
                callback: "/customer/callback",
                home: "/customer/",
                signed_out: "/customer/",
            },
            clock,
        );
        Ok(Self {
            client: Client::builder()
                .connect_timeout(Duration::from_secs(2))
                .read_timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .build()?,
            empd: estate.services.empd.trim_end_matches('/').to_owned(),
            bills: estate
                .account_system
                .as_ref()
                .map(|system| system.portal_url.clone()),
            billd: estate.services.billd.trim_end_matches('/').to_owned(),
            receipt_origin: estate
                .receipts
                .as_ref()
                .map(|r| r.public_url.trim_end_matches('/').to_owned()),
            sign_in,
            imprint: estate.portal.imprint_url.clone(),
            privacy: estate.portal.privacy_url.clone(),
        })
    }

    pub(crate) async fn customer(&self, token: &str) -> Result<Customer, StatusCode> {
        json(
            self.client
                .post(format!("{}/v1/empd/customer/me", self.empd))
                .bearer_auth(token)
                .json(&serde_json::json!({})),
        )
        .await
    }

    pub(crate) async fn history(&self, token: &str, page: u32) -> Result<History, StatusCode> {
        json(
            self.client
                .post(format!("{}/v1/billd/customer/history", self.billd))
                .bearer_auth(token)
                .json(&serde_json::json!({ "page": page })),
        )
        .await
    }

    /// Redeem an invitation code for the person the access token names.
    pub(crate) async fn redeem(&self, token: &str, code: &str) -> Result<(), StatusCode> {
        send(
            self.client
                .post(format!("{}/v1/empd/customer/invitations/redeem", self.empd))
                .bearer_auth(token)
                .timeout(Duration::from_secs(5))
                .json(&serde_json::json!({ "code": code })),
        )
        .await?;
        Ok(())
    }

    pub(crate) fn terms(&self, reference: &str) -> Option<String> {
        let base = self.receipt_origin.as_deref()?;
        valid_reference(reference).then(|| format!("{base}/p/offers/{reference}"))
    }

    pub(crate) fn receipt_allowed(&self, link: &str) -> bool {
        self.receipt_origin
            .as_deref()
            .and_then(|base| link.strip_prefix(base))
            .and_then(|path| path.strip_prefix("/r/"))
            .is_some_and(|token| {
                token.len() == 22
                    && URL_SAFE_NO_PAD
                        .decode(token)
                        .is_ok_and(|bytes| bytes.len() == 16)
            })
    }
}
