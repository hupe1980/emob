//! Reading the bounded operator views, and remembering since when one has not answered.
//!
//! JSON views have a timeout and a body cap of 1 MiB; invoice downloads stream the XML from
//! `billd`. A failed read is described by its class only (no answer, refused, unreadable), so a
//! token can never reach the page or a log line through an error message.

use core::fmt::Write as _;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use emob_service::config::Secret;
use serde::de::DeserializeOwned;

/// How long one read may take.
pub const TIMEOUT: Duration = Duration::from_secs(2);

/// How long a change may take: `csmsd` waits ten seconds for a station.
pub const CHANGE_TIMEOUT: Duration = Duration::from_secs(15);

/// The most one view may weigh. Fifty refusals with their findings and the
/// silent stations of a large estate fit several times over; an endless body
/// does not.
pub const BODY_CAP: usize = 1024 * 1024;

/// The most a signed head may weigh.
pub const HEAD_CAP: usize = 4096;

/// Why a source did not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Nothing came back in time, or nothing listened.
    NoAnswer,
    /// It answered `401`/`403`: the token is not one it admits.
    Refused,
    /// It answered another status.
    Status(u16),
    /// It answered something that is not its read model.
    Unreadable,
}

/// One daemon's read model, or why it is missing and since when.
#[derive(Debug, Clone)]
pub enum Source<T> {
    /// It answered.
    Up(T),
    /// It did not.
    Down {
        /// The first failure since it last answered.
        since: time::OffsetDateTime,
        /// What went wrong.
        why: Why,
    },
}

impl<T> Source<T> {
    /// The read model, when there is one.
    pub const fn up(&self) -> Option<&T> {
        match self {
            Self::Up(value) => Some(value),
            Self::Down { .. } => None,
        }
    }
}

/// The daemons, asked with one token, and since when each has been down. A
/// restart forgets that, and says "since" the restart.
#[derive(Clone)]
pub struct Reader {
    client: reqwest::Client,
    token: Arc<Secret>,
    down: Arc<Mutex<BTreeMap<&'static str, time::OffsetDateTime>>>,
}

impl core::fmt::Debug for Reader {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Reader").finish_non_exhaustive()
    }
}

impl Reader {
    /// A reader presenting `token`.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn new(token: Secret) -> anyhow::Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            token: Arc::new(token),
            down: Arc::default(),
        })
    }

    /// The same daemons and the same memory, asked with another token.
    #[must_use]
    pub fn with(&self, token: Arc<Secret>) -> Self {
        Self {
            token,
            ..self.clone()
        }
    }

    /// Read `name`'s view at `base` + `/v1/<name>/today`, `limit` rows per list, each
    /// `(list, cursor)` passed on. The query is built from integers and fixed names only, so
    /// nothing a browser sent reaches the URL as text.
    pub async fn read<T: DeserializeOwned>(
        &self,
        name: &'static str,
        base: &str,
        limit: usize,
        cursors: &[(&'static str, Option<u64>)],
        now: time::OffsetDateTime,
    ) -> Source<T> {
        let mut url = format!(
            "{}/v1/{name}/today?limit={limit}",
            base.trim_end_matches('/')
        );
        for (list, cursor) in cursors {
            if let Some(cursor) = cursor {
                let _ = write!(url, "&{list}={cursor}");
            }
        }
        self.source(name, &url, now).await
    }

    /// Read the fixed-size dynamic delivery summary when this estate has a publisher.
    pub async fn publication(
        &self,
        base: Option<&str>,
        now: time::OffsetDateTime,
    ) -> Option<Source<crate::model::Publication>> {
        let url = format!("{}/v1/poid/dynamic", base?.trim_end_matches('/'));
        Some(self.source("poid", &url, now).await)
    }

    /// Read the view at `path`, which takes no page. `name` is what its silence
    /// is remembered under.
    pub async fn view<T: DeserializeOwned>(
        &self,
        name: &'static str,
        base: &str,
        path: &str,
        now: time::OffsetDateTime,
    ) -> Source<T> {
        self.source(name, &crate::api::at(base, path), now).await
    }

    async fn source<T: DeserializeOwned>(
        &self,
        name: &'static str,
        url: &str,
        now: time::OffsetDateTime,
    ) -> Source<T> {
        match self.fetch(url).await {
            Ok(value) => {
                self.down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(name);
                Source::Up(value)
            }
            Err(why) => {
                tracing::warn!(daemon = name, why = ?why, "a read model did not answer");
                let since = *self
                    .down
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .entry(name)
                    .or_insert(now);
                Source::Down { since, why }
            }
        }
    }

    /// `GET <base>/v1/<name>/head`: the signed note and the verifier key the daemon sends with it,
    /// for the witness. The cap is [`HEAD_CAP`], and a failure is reported by class only.
    ///
    /// # Errors
    ///
    /// Why it did not answer.
    pub async fn head(&self, base: &str, name: &str) -> Result<(String, Option<String>), Why> {
        let url = format!("{}/v1/{name}/head", base.trim_end_matches('/'));
        let (body, headers) = self.bytes(&url, true, HEAD_CAP).await?;
        let key = headers
            .get(emob_service::head::VERIFIER_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        String::from_utf8(body)
            .map(|note| (note, key))
            .map_err(|_| Why::Unreadable)
    }

    /// The daemon's name, from `GET <base>/about` (`"<name> <version>"`).
    ///
    /// # Errors
    ///
    /// Why it did not answer.
    pub async fn name(&self, base: &str) -> Result<String, Why> {
        let url = format!("{}/about", base.trim_end_matches('/'));
        let (body, _) = self.bytes(&url, false, HEAD_CAP).await?;
        let text = String::from_utf8(body).map_err(|_| Why::Unreadable)?;
        text.split_whitespace()
            .next()
            .filter(|name| name.bytes().all(|b| b.is_ascii_lowercase()))
            .map(str::to_owned)
            .ok_or(Why::Unreadable)
    }

    /// One station from `csmsd`: `None` when the estate does not
    /// list it. The identity is percent-encoded byte by byte, so nothing a
    /// browser sent can change the path.
    ///
    /// # Errors
    ///
    /// Why it did not answer.
    pub async fn station<T: DeserializeOwned>(
        &self,
        base: &str,
        identity: &str,
    ) -> Result<Option<T>, Why> {
        let url = format!(
            "{}/v1/csmsd/stations/{}",
            base.trim_end_matches('/'),
            crate::station::segment(identity)
        );
        match self.fetch(&url).await {
            Ok(page) => Ok(Some(page)),
            Err(Why::Status(404)) => Ok(None),
            Err(why) => Err(why),
        }
    }

    /// A write: `(status, body)`, the body JSON or null.
    ///
    /// # Errors
    ///
    /// When `csmsd` does not answer.
    pub async fn write(
        &self,
        method: reqwest::Method,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<(u16, serde_json::Value), Why> {
        self.write_if(method, url, body, None).await
    }

    /// [`Self::write`] on the version the operator read, sent as `If-Match`, so `csmsd` refuses the
    /// write when the record changed since.
    ///
    /// # Errors
    ///
    /// When `csmsd` does not answer.
    pub async fn write_if(
        &self,
        method: reqwest::Method,
        url: &str,
        body: &serde_json::Value,
        version: Option<&str>,
    ) -> Result<(u16, serde_json::Value), Why> {
        let mut request = self
            .client
            .request(method, url)
            .timeout(CHANGE_TIMEOUT)
            .bearer_auth(self.token.expose());
        if let Some(version) = version {
            request = request.header(reqwest::header::IF_MATCH, format!("\"{version}\""));
        }
        Self::written(request.json(body)).await
    }

    /// [`Self::write`] of a text file, with `PUT`.
    ///
    /// # Errors
    ///
    /// When `csmsd` does not answer.
    pub(crate) async fn put_text(
        &self,
        url: &str,
        text: String,
    ) -> Result<(u16, serde_json::Value), Why> {
        let request = self
            .client
            .put(url)
            .timeout(CHANGE_TIMEOUT)
            .bearer_auth(self.token.expose())
            .header(reqwest::header::CONTENT_TYPE, "text/csv; charset=utf-8")
            .body(text);
        Self::written(request).await
    }

    async fn written(request: reqwest::RequestBuilder) -> Result<(u16, serde_json::Value), Why> {
        let response = request.send().await.map_err(|_| Why::NoAnswer)?;
        let status = response.status().as_u16();
        let body = capped(response, BODY_CAP).await?;
        Ok((
            status,
            serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null),
        ))
    }

    /// One page of `csmsd`'s station search, inside `area` when given.
    ///
    /// # Errors
    ///
    /// When `csmsd` does not answer or refuses the read.
    pub async fn stations<T: DeserializeOwned>(
        &self,
        base: &str,
        query: &str,
        area: Option<&str>,
        offset: u64,
        limit: usize,
    ) -> Result<T, Why> {
        let mut url = format!(
            "{}/v1/csmsd/stations?limit={limit}&offset={offset}",
            base.trim_end_matches('/')
        );
        search(&mut url, query, area);
        self.fetch(&url).await
    }

    /// The map of the same search.
    ///
    /// # Errors
    ///
    /// When `csmsd` does not answer or refuses the read.
    pub async fn map<T: DeserializeOwned>(
        &self,
        base: &str,
        query: &str,
        area: Option<&str>,
    ) -> Result<T, Why> {
        let mut url = format!("{}/v1/csmsd/map?", base.trim_end_matches('/'));
        search(&mut url, query, area);
        self.fetch(&url).await
    }

    async fn bytes(
        &self,
        url: &str,
        token: bool,
        cap: usize,
    ) -> Result<(Vec<u8>, reqwest::header::HeaderMap), Why> {
        let mut request = self.client.get(url);
        if token {
            request = request.bearer_auth(self.token.expose());
        }
        let response = Self::response(request).await?;
        let headers = response.headers().clone();
        Ok((capped(response, cap).await?, headers))
    }

    pub(crate) async fn fetch<T: DeserializeOwned>(&self, url: &str) -> Result<T, Why> {
        self.fetch_request(self.client.get(url).bearer_auth(self.token.expose()))
            .await
    }

    /// A file, as the daemon made it, of at most `cap` bytes.
    pub(crate) async fn file(&self, url: &str, cap: usize) -> Result<Vec<u8>, Why> {
        let request = self
            .client
            .get(url)
            .timeout(CHANGE_TIMEOUT)
            .bearer_auth(self.token.expose());
        capped(Self::response(request).await?, cap).await
    }

    pub(crate) async fn lookup<T: DeserializeOwned>(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<T, Why> {
        self.fetch_request(
            self.client
                .post(url)
                .bearer_auth(self.token.expose())
                .json(body),
        )
        .await
    }

    /// A change, or a question whose answer takes as long as one.
    pub(crate) async fn act<T: DeserializeOwned>(
        &self,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<T, Why> {
        self.fetch_request(
            self.client
                .post(url)
                .timeout(CHANGE_TIMEOUT)
                .bearer_auth(self.token.expose())
                .json(body),
        )
        .await
    }

    /// A change that answers with a status alone.
    pub(crate) async fn command(&self, url: &str) -> Result<(), Why> {
        let request = self
            .client
            .post(url)
            .timeout(CHANGE_TIMEOUT)
            .bearer_auth(self.token.expose());
        match request
            .send()
            .await
            .map_err(|_| Why::NoAnswer)?
            .status()
            .as_u16()
        {
            200..=204 => Ok(()),
            401 | 403 => Err(Why::Refused),
            other => Err(Why::Status(other)),
        }
    }

    async fn fetch_request<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, Why> {
        let body = capped(Self::response(request).await?, BODY_CAP).await?;
        serde_json::from_slice(&body).map_err(|_| Why::Unreadable)
    }

    async fn response(request: reqwest::RequestBuilder) -> Result<reqwest::Response, Why> {
        let response = request.send().await.map_err(|_| Why::NoAnswer)?;
        match response.status().as_u16() {
            200 => Ok(response),
            401 | 403 => Err(Why::Refused),
            other => Err(Why::Status(other)),
        }
    }
}

/// A body of at most `cap` bytes.
async fn capped(mut response: reqwest::Response, cap: usize) -> Result<Vec<u8>, Why> {
    if response
        .content_length()
        .is_some_and(|length| length > cap as u64)
    {
        return Err(Why::Unreadable);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Why::NoAnswer)? {
        if chunk.len() > cap - body.len() {
            return Err(Why::Unreadable);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// `&q=…` and `&area=…`, percent-encoded byte by byte.
fn search(url: &mut String, query: &str, area: Option<&str>) {
    for (name, value) in [("q", Some(query)), ("area", area)] {
        let Some(value) = value else { continue };
        let _ = write!(url, "&{name}=");
        for byte in value.bytes() {
            if byte.is_ascii_alphanumeric() || b".-_~".contains(&byte) {
                url.push(char::from(byte));
            } else {
                let _ = write!(url, "%{byte:02X}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A daemon on loopback that answers every path with `body`, and keeps
    /// the URIs it was asked.
    async fn upstream(body: Arc<String>) -> (String, Arc<Mutex<Vec<String>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        let app = axum::Router::new().fallback(move |uri: axum::http::Uri| {
            let body = Arc::clone(&body);
            let seen = Arc::clone(&seen);
            async move {
                seen.lock().unwrap().push(uri.to_string());
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    body.as_str().to_owned(),
                )
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{addr}"), asked)
    }

    #[tokio::test]
    async fn sr_092_sr_095_only_the_bounded_view_is_read_and_a_body_past_a_mib_is_refused() {
        let reader = Reader::new(Secret::new("t".to_owned())).unwrap();
        let now = time::OffsetDateTime::UNIX_EPOCH;

        let (base, asked) = upstream(Arc::new("{}".to_owned())).await;
        let read: Source<serde_json::Value> = reader
            .read(
                "csmsd",
                &base,
                50,
                &[("refused", Some(7)), ("silent", None)],
                now,
            )
            .await;
        assert!(read.up().is_some());
        assert_eq!(
            asked.lock().unwrap().as_slice(),
            ["/v1/csmsd/today?limit=50&refused=7"]
        );

        let huge = format!("\"{}\"", "x".repeat(BODY_CAP));
        let (base, _) = upstream(Arc::new(huge)).await;
        let read: Source<serde_json::Value> = reader.read("billd", &base, 50, &[], now).await;
        assert!(
            matches!(
                read,
                Source::Down {
                    why: Why::Unreadable,
                    ..
                }
            ),
            "{read:?}"
        );
    }
}
