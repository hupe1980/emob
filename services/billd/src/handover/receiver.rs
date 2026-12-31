//! The one client that reaches the account system: one origin, no redirect
//! followed, no proxy, ten seconds, and a bounded answer.

use std::time::Duration;

use emob_service::estate::AccountCredentials;
use emob_service::webhook::{self, Delivery, ID_HEADER, SIGNATURE_HEADER, TIMESTAMP_HEADER};
use serde_json::Value;
use time::OffsetDateTime;

/// The most kept of an answer to a holder or a batch.
const ANSWER: usize = 16 * 1024;

/// The largest feed page read.
pub(crate) const PAGE: usize = 1024 * 1024;

pub(crate) struct Receiver {
    client: reqwest::Client,
    base: reqwest::Url,
    credentials: AccountCredentials,
}

/// An answer, cut at its bound.
pub(crate) struct Reply {
    pub status: u16,
    /// The answer named a time to come back.
    pub retry_after: bool,
    pub text: String,
    /// The body was longer than the bound.
    pub cut: bool,
}

impl Receiver {
    pub(crate) fn new(url: &str, credentials: AccountCredentials) -> anyhow::Result<Self> {
        let mut base = reqwest::Url::parse(url)?;
        anyhow::ensure!(
            webhook::secure_target(url) && base.query().is_none(),
            "account_system.url must be https, or http on a loopback host"
        );
        // Paths are appended: the base ends in a slash.
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        Ok(Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()?,
            base,
            credentials,
        })
    }

    fn url(&self, segments: &[&str]) -> reqwest::Url {
        let mut url = self.base.clone();
        if let Ok(mut path) = url.path_segments_mut() {
            path.pop_if_empty().extend(segments);
        }
        url
    }

    async fn read(
        response: Result<reqwest::Response, reqwest::Error>,
        most: usize,
    ) -> Option<Reply> {
        let mut response = response.ok()?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .contains_key(reqwest::header::RETRY_AFTER);
        let mut bytes = Vec::new();
        let mut cut = false;
        while let Ok(Some(chunk)) = response.chunk().await {
            let room = most - bytes.len();
            if chunk.len() > room {
                bytes.extend_from_slice(&chunk[..room]);
                cut = true;
                break;
            }
            bytes.extend_from_slice(&chunk);
        }
        Some(Reply {
            status,
            retry_after,
            text: String::from_utf8_lossy(&bytes).into_owned(),
            cut,
        })
    }

    /// `POST accounts/{account}/holder`. `None`: no answer.
    pub(crate) async fn holder(&self, account: &str, key: &str, body: &Value) -> Option<Reply> {
        let sent = self
            .client
            .post(self.url(&["accounts", account, "holder"]))
            .bearer_auth(self.credentials.token.expose())
            .header("idempotency-key", key)
            .json(body)
            .send()
            .await;
        Self::read(sent, ANSWER).await
    }

    /// `POST receivables`: the number in it is its key. `None`: no answer.
    pub(crate) async fn receivable(&self, body: &Value) -> Option<Reply> {
        let sent = self
            .client
            .post(self.url(&["receivables"]))
            .bearer_auth(self.credentials.token.expose())
            .json(body)
            .send()
            .await;
        Self::read(sent, ANSWER).await
    }

    /// `POST events`: one signed batch under `id`. `None`: no answer.
    pub(crate) async fn events(
        &self,
        id: &str,
        body: String,
        now: OffsetDateTime,
    ) -> Option<Reply> {
        let delivery = Delivery::new(id, now, body.as_bytes());
        let signature = webhook::sign(&delivery, &self.credentials.signing).ok()?;
        let sent = self
            .client
            .post(self.url(&["events"]))
            .header(ID_HEADER, id)
            .header(TIMESTAMP_HEADER, delivery.timestamp.to_string())
            .header(SIGNATURE_HEADER, signature)
            .header("content-type", "application/cloudevents-batch+json")
            .body(body)
            .send()
            .await;
        Self::read(sent, ANSWER).await
    }

    /// `GET feed?after=`: the holder changes and payment outcomes. `None`: no answer.
    pub(crate) async fn feed(&self, after: &str) -> Option<Reply> {
        let mut url = self.url(&["feed"]);
        url.query_pairs_mut().append_pair("after", after).append_pair(
            "filter",
            r#"[{"any":[{"exact":{"type":"de.konto.holder.changed"}},{"exact":{"type":"de.konto.payment.outcome"}}]}]"#,
        );
        let sent = self
            .client
            .get(url)
            .bearer_auth(self.credentials.token.expose())
            .send()
            .await;
        Self::read(sent, PAGE).await
    }
}
