//! The CSMS, as this controller asks it: which of the site's stations are
//! connected and charging, and to tell one what it may draw.
//!
//! Every call carries the site's own token, which opens this site's stations
//! and nothing else.

use std::time::Duration;

use anyhow::{Context as _, Result};
use emob_core::EvseId;
use emob_service::config::Secret;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// How long the CSMS holds a view back while nothing changes, in seconds.
const WAIT: u64 = 20;

/// How long a view may take, its wait included.
const VIEW_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a station may take: up to four calls of ten seconds each.
const TELL_TIMEOUT: Duration = Duration::from_secs(45);

/// One station, as the CSMS sees it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Station {
    /// Its OCPP identity.
    pub identity: String,
    /// The point it is.
    pub evse: EvseId,
    /// The connection and boot it is on; `None` while it is not connected.
    pub link: Option<String>,
    /// Whether a transaction is open there.
    pub charging: bool,
}

/// The site's stations at one moment.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct View {
    /// Names this answer, to wait for the next.
    pub version: String,
    /// The stations.
    pub stations: Vec<Station>,
}

/// What a station is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Order {
    /// What it may draw when nobody steers it, in kW.
    pub standing_kw: Decimal,
    /// What it may draw now, in kW.
    pub now_kw: Option<Decimal>,
    /// How long that holds.
    pub lease_seconds: u32,
}

/// What a station made of one limit.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Answer {
    /// Whether it holds it.
    pub confirmed: bool,
    /// Its own word, or why there is none.
    pub said: String,
}

/// What a station made of an [`Order`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Obeyed {
    /// The link it was asked on.
    pub link: Option<String>,
    /// The standing limit.
    pub standing: Answer,
    /// The leased one.
    pub now: Option<Answer>,
}

/// The CSMS.
#[derive(Clone)]
pub struct Csms {
    client: reqwest::Client,
    base: String,
    token: std::sync::Arc<Secret>,
}

impl core::fmt::Debug for Csms {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Csms")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl Csms {
    /// The CSMS at `base`, asked for the site `site`.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn new(base: &str, site: &str, token: Secret) -> Result<Self> {
        Ok(Self {
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            base: format!("{}/v1/csmsd/sites/{site}", base.trim_end_matches('/')),
            token: std::sync::Arc::new(token),
        })
    }

    /// The site's stations, at once or as soon as they differ from `after`.
    ///
    /// # Errors
    ///
    /// No answer, or not one this controller reads.
    pub async fn view(&self, after: Option<&str>) -> Result<View> {
        let mut request = self
            .client
            .get(&self.base)
            .bearer_auth(self.token.expose())
            .timeout(VIEW_TIMEOUT);
        if let Some(after) = after {
            request = request.query(&[("after", after), ("wait", &WAIT.to_string())]);
        }
        let answer = request.send().await.map_err(reqwest::Error::without_url)?;
        anyhow::ensure!(
            answer.status().is_success(),
            "csmsd answered {}",
            answer.status()
        );
        answer
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("csmsd's view of the site")
    }

    /// Tell `station` what it may draw.
    ///
    /// # Errors
    ///
    /// No answer from the CSMS, or a refusal: the station may or may not have
    /// been told.
    pub async fn tell(&self, station: &str, order: &Order) -> Result<Obeyed> {
        let answer = self
            .client
            .put(format!("{}/stations/{station}/limit", self.base))
            .bearer_auth(self.token.expose())
            .timeout(TELL_TIMEOUT)
            .json(order)
            .send()
            .await
            .map_err(reqwest::Error::without_url)?;
        anyhow::ensure!(
            answer.status().is_success(),
            "csmsd answered {}",
            answer.status()
        );
        answer
            .json()
            .await
            .map_err(reqwest::Error::without_url)
            .context("csmsd's answer for a station")
    }
}
