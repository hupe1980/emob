//! Asking `empd` whether a token may charge, and what silence means.
//!
//! `[OCPP 1.6 §4.2]` and `[OCPP 2.0.1 C01]` leave the answer to the CSMS. When `empd` does not
//! answer in time, answers something other than `200`, or cannot be reached, the answer is
//! `Invalid`, with the failure as the reason in the journal. A station's own local
//! authorisation list stays the station's decision.

use core::future::Future;
use core::pin::Pin;
use std::time::Duration;

use emob_service::config::Secret;
use serde::{Deserialize, Serialize};

use crate::journal::Presented;

/// What `empd` answered, in the four words a station understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    /// Charge.
    Accepted,
    /// The token is blocked.
    Blocked,
    /// The contract is not in force.
    Expired,
    /// Anything else, including no answer.
    Invalid,
    /// The asked provider never issued the card: another may have.
    /// A station hears `Invalid`.
    Unknown,
}

/// A native agreement requires a live match at this point before use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetailScope {
    /// Sole point covered by this agreement.
    pub point: emob_core::EvseId,
    /// Provider that issued the agreement.
    pub provider: emob_core::PartyId,
    /// Published plan code.
    pub plan: String,
    /// Provider agreement and accepted price retained with this transaction.
    #[serde(flatten)]
    pub authorization: emob_events::cdr::RetailAuthorization,
}

/// The answer, its reason, and — when it is `Accepted` — whom the session
/// bills.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// The status.
    pub status: Status,
    /// Why, in words an operator can act on.
    pub reason: String,
    /// The token as the provider presents it, on `Accepted`.
    pub token: Option<Presented>,
    /// The provider's keyed digest of the uid — what a session may hold.
    pub reference: Option<String>,
    /// Published terms against which the CSMS must check a native agreement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retail: Option<RetailScope>,
    /// A roaming partner's reference for this authorisation, which its
    /// session and record carry back `[OCPI 2.3.0 §mod_tokens_authorizationinfo_object]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorization_reference: Option<String>,
    /// The contract certificate the session rests on, when the station
    /// forwarded one and it held. Set by `csmsd`, never taken from
    /// a provider's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contract: Option<crate::pnc::Contract>,
    /// The station's own terminal took the payment: no provider was asked
    /// `[AFIR Art. 5(1)]`. Set by `csmsd`, never taken from a provider's answer.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub paid_at_station: bool,
    /// Nobody could be asked: the refusal stands for this message only, and the
    /// station may ask again. Set by `csmsd`.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub unanswered: bool,
}

/// Whether an `idToken` type says the station took payment itself, or needs
/// no authorisation, so no provider is asked.
#[must_use]
pub fn paid_at_station(kind: &str) -> bool {
    matches!(kind, "DirectPayment" | "NoAuthorization")
}

impl Answer {
    /// A refusal for a reason this side found.
    #[must_use]
    pub fn invalid(reason: impl Into<String>) -> Self {
        Self {
            status: Status::Invalid,
            reason: reason.into(),
            token: None,
            reference: None,
            retail: None,
            authorization_reference: None,
            contract: None,
            paid_at_station: false,
            unanswered: false,
        }
    }

    /// Refused because no authority answered, for `reason`.
    #[must_use]
    pub fn unanswered(reason: impl Into<String>) -> Self {
        Self {
            unanswered: true,
            ..Self::invalid(reason)
        }
    }

    /// The station's terminal took the payment, or the point needs none: the
    /// session is ad hoc and no provider is asked `[AFIR Art. 5(1)]`.
    #[must_use]
    pub fn paid_at_station() -> Self {
        Self {
            status: Status::Accepted,
            reason: "paid at the station".to_owned(),
            paid_at_station: true,
            ..Self::invalid("")
        }
    }

    /// What `csmsd` may keep of a provider's answer: the fields only `csmsd`
    /// sets are dropped, so a provider cannot claim a contract certificate or
    /// a card payment it did not see.
    #[must_use]
    pub fn from_provider(mut self) -> Self {
        self.contract = None;
        self.paid_at_station = false;
        self
    }

    /// Whether the session may start.
    #[must_use]
    pub fn is_accepted(&self) -> bool {
        self.status == Status::Accepted && (self.token.is_some() || self.paid_at_station)
    }

    /// The authorisation a session started under this answer carries.
    ///
    /// A backend `Authorize` — `OCPP_AUTH_TLS`, `CENTRAL` `[OCMF Tab. 14]` —
    /// graded as a roaming authorisation, whose ceiling is `CERTIFIED`.
    #[must_use]
    pub fn authorization(&self) -> emob_session::Authorization {
        let Some(token) = &self.token else {
            return emob_session::Authorization::ad_hoc();
        };
        // A contract certificate that held, and a provider that accepted the
        // contract it names `[OCMF Tab. 14]` `ISO15118_PNC`.
        if let Some(emaid) = self
            .contract
            .as_ref()
            .and_then(|contract| emob_core::Emaid::parse(&contract.emaid).ok())
        {
            return emob_session::Authorization::plug_and_charge(token.contract_id.clone(), emaid);
        }
        emob_session::Authorization {
            path: emob_session::AuthPath::Roaming,
            subject: emob_session::Subject::Contract {
                id: token.contract_id.clone(),
                emaid: emob_core::Emaid::parse(token.contract_id.as_str()).ok(),
            },
            token_ref: self
                .reference
                .as_deref()
                .and_then(|reference| emob_session::TokenRef::new(reference).ok()),
            authorization_reference: self.authorization_reference.clone(),
        }
    }
}

/// Who answers. A trait so a test can stand in for `empd` without a socket.
pub trait Authorize: Send + Sync {
    /// Ask about one uid.
    fn ask<'a>(
        &'a self,
        uid: &'a str,
        evse: Option<&'a emob_core::EvseId>,
    ) -> Pin<Box<dyn Future<Output = Answer> + Send + 'a>>;
}

/// One authority over HTTP: `empd`, or `roamd` for a roaming partner's card.
/// Both answer the same contract (`schemas/openapi/authorize-answer.json`).
pub struct Backend {
    name: &'static str,
    client: reqwest::Client,
    url: String,
    token: Secret,
    /// Whether the ask says how long the answer may take (`within_ms`).
    budgeted: bool,
}

impl core::fmt::Debug for Backend {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Backend")
            .field("name", &self.name)
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl Backend {
    /// `empd` at `base`: `POST /v1/authorize`.
    ///
    /// # Errors
    ///
    /// The client could not be built.
    pub fn empd(base: &str, token: Secret) -> Result<Self, reqwest::Error> {
        Self::new(
            "empd",
            format!("{}/v1/authorize", base.trim_end_matches('/')),
            token,
            false,
        )
    }

    /// `roamd` at `base`: `POST /v1/roamd/authorize`, which answers for the cards roaming partners
    /// issued. It is told what is left of the budget, so it stops asking a partner before the
    /// station stops waiting.
    ///
    /// # Errors
    ///
    /// The client could not be built.
    pub fn roamd(base: &str, token: Secret) -> Result<Self, reqwest::Error> {
        Self::new(
            "roamd",
            format!("{}/v1/roamd/authorize", base.trim_end_matches('/')),
            token,
            true,
        )
    }

    fn new(
        name: &'static str,
        url: String,
        token: Secret,
        budgeted: bool,
    ) -> Result<Self, reqwest::Error> {
        Ok(Self {
            name,
            client: reqwest::Client::builder().build()?,
            url,
            token,
            budgeted,
        })
    }

    async fn call(&self, uid: &str, evse: Option<&emob_core::EvseId>, within: Duration) -> Answer {
        let name = self.name;
        if within.is_zero() {
            return Answer::unanswered(format!(
                "no time was left to ask {name}, so the token is refused rather than waved through"
            ));
        }
        let mut ask = serde_json::json!({ "uid": uid, "evse": evse });
        if self.budgeted {
            ask["within_ms"] = u64::try_from(within.as_millis()).unwrap_or(u64::MAX).into();
        }
        let response = self
            .client
            .post(&self.url)
            .timeout(within)
            .bearer_auth(self.token.expose())
            .json(&ask)
            .send()
            .await;
        let response = match response {
            Ok(response) => response,
            Err(error) if error.is_timeout() => {
                return Answer::unanswered(format!(
                    "{name} did not answer within the configured timeout, so the token is refused \
                     rather than waved through: {error}"
                ));
            }
            Err(error) => {
                return Answer::unanswered(format!(
                    "{name} could not be reached, so the token is refused rather than waved \
                     through: {error}"
                ));
            }
        };
        let status = response.status();
        if !status.is_success() {
            return Answer::unanswered(format!(
                "{name} answered {status}, so the token is refused rather than waved through"
            ));
        }
        response.json::<Answer>().await.unwrap_or_else(|error| {
            Answer::unanswered(format!("{name}'s answer could not be read: {error}"))
        })
    }
}

/// `empd` first; `roamd` only when `empd` never issued the card, inside what
/// is left of one budget.
///
/// `empd` stays the authority for this provider's own cards: a blocked emob
/// card is `Blocked`, and no partner is asked about it. A card `empd` answers
/// `Unknown` may be a roaming partner's, so `roamd` is asked; whatever it says
/// is the answer, and its own `Unknown` reaches the station as `Invalid`.
#[derive(Debug)]
pub struct Ordered {
    provider: Backend,
    roaming: Option<Backend>,
    budget: Duration,
}

impl Ordered {
    /// `provider`, then `roaming`, both within `budget`.
    #[must_use]
    pub const fn new(provider: Backend, roaming: Option<Backend>, budget: Duration) -> Self {
        Self {
            provider,
            roaming,
            budget,
        }
    }

    async fn call(&self, uid: &str, evse: Option<&emob_core::EvseId>) -> Answer {
        let started = std::time::Instant::now();
        let first = self.provider.call(uid, evse, self.budget).await;
        let (Status::Unknown, Some(roaming)) = (first.status, &self.roaming) else {
            return first;
        };
        let left = self.budget.saturating_sub(started.elapsed());
        roaming.call(uid, evse, left).await
    }
}

impl Authorize for Ordered {
    fn ask<'a>(
        &'a self,
        uid: &'a str,
        evse: Option<&'a emob_core::EvseId>,
    ) -> Pin<Box<dyn Future<Output = Answer> + Send + 'a>> {
        Box::pin(self.call(uid, evse))
    }
}

/// Map a status onto 1.6's vocabulary.
#[must_use]
pub const fn v1_6(status: Status) -> ocpp_kit::v1_6::AuthorizationStatus {
    use ocpp_kit::v1_6::AuthorizationStatus as S;
    match status {
        Status::Accepted => S::Accepted,
        Status::Blocked => S::Blocked,
        Status::Expired => S::Expired,
        Status::Invalid | Status::Unknown => S::Invalid,
    }
}

/// Map a status onto 2.0.1's vocabulary.
#[must_use]
pub const fn v2_0_1(status: Status) -> ocpp_kit::v2_0_1::AuthorizationStatus {
    use ocpp_kit::v2_0_1::AuthorizationStatus as S;
    match status {
        Status::Accepted => S::Accepted,
        Status::Blocked => S::Blocked,
        Status::Expired => S::Expired,
        Status::Invalid | Status::Unknown => S::Invalid,
    }
}

/// Map a status onto 2.1's vocabulary.
#[must_use]
pub const fn v2_1(status: Status) -> ocpp_kit::v2_1::AuthorizationStatus {
    use ocpp_kit::v2_1::AuthorizationStatus as S;
    match status {
        Status::Accepted => S::Accepted,
        Status::Blocked => S::Blocked,
        Status::Expired => S::Expired,
        Status::Invalid | Status::Unknown => S::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn sr_032_an_empd_nobody_can_reach_is_an_invalid_with_the_reason() {
        // A port nothing listens on: bind, read the address, drop the socket.
        let addr = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let empd = Ordered::new(
            Backend::empd(&format!("http://{addr}"), Secret::new("t")).unwrap(),
            None,
            Duration::from_millis(500),
        );
        let answer = empd.ask("04A1B2C3D4E5F6", None).await;
        assert_eq!(answer.status, Status::Invalid);
        assert!(
            answer.reason.contains("refused rather than waved through"),
            "{answer:?}"
        );
        assert!(!answer.is_accepted());
    }

    /// An authority on loopback that answers `answer` after `delay`, counting
    /// the calls it gets.
    async fn authority(
        answer: serde_json::Value,
        delay: Duration,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&calls);
        let app = axum::Router::new().fallback(move || {
            let answer = answer.clone();
            let counted = std::sync::Arc::clone(&counted);
            async move {
                counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(delay).await;
                axum::Json(answer)
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{addr}"), calls)
    }

    fn says(status: &str) -> serde_json::Value {
        serde_json::json!({ "status": status, "reason": "stub" })
    }

    fn partner_card() -> serde_json::Value {
        serde_json::json!({
            "status": "Accepted",
            "reason": "the issuer allows it",
            "token": { "issuer": "DE*EMT", "uid": "04C0FFEE000001", "token_type": "Rfid",
                       "contract_id": "DE-EMT-C12345678-X" },
            "reference": "ab".repeat(32),
        })
    }

    // 051-ocpi-cpo-side/SR-391
    #[tokio::test]
    async fn sr_391_roamd_is_asked_only_about_a_card_empd_never_issued() {
        let (roamd, asked) = authority(partner_card(), Duration::ZERO).await;
        for (empd_says, want, partner_asked) in [
            ("Blocked", Status::Blocked, 0),
            ("Expired", Status::Expired, 0),
            ("Invalid", Status::Invalid, 0),
            ("Unknown", Status::Accepted, 1),
        ] {
            asked.store(0, std::sync::atomic::Ordering::SeqCst);
            let (empd, _) = authority(says(empd_says), Duration::ZERO).await;
            let ordered = Ordered::new(
                Backend::empd(&empd, Secret::new("t")).unwrap(),
                Some(Backend::roamd(&roamd, Secret::new("t")).unwrap()),
                Duration::from_secs(2),
            );
            let answer = ordered.ask("04C0FFEE000001", None).await;
            assert_eq!(answer.status, want, "empd said {empd_says}");
            assert_eq!(
                asked.load(std::sync::atomic::Ordering::SeqCst),
                partner_asked,
                "empd said {empd_says}"
            );
        }
        // Nobody holds the card: roamd's own Unknown reaches the station as Invalid.
        let (empd, _) = authority(says("Unknown"), Duration::ZERO).await;
        let (nobody, _) = authority(says("Unknown"), Duration::ZERO).await;
        let answer = Ordered::new(
            Backend::empd(&empd, Secret::new("t")).unwrap(),
            Some(Backend::roamd(&nobody, Secret::new("t")).unwrap()),
            Duration::from_secs(2),
        )
        .ask("04FFFFFFFFFFFF", None)
        .await;
        assert_eq!(
            v2_0_1(answer.status),
            ocpp_kit::v2_0_1::AuthorizationStatus::Invalid
        );
    }

    // 051-ocpi-cpo-side/SR-392
    #[tokio::test]
    async fn sr_392_empd_and_roamd_share_one_budget() {
        let (empd, _) = authority(says("Unknown"), Duration::from_millis(400)).await;
        let (roamd, _) = authority(partner_card(), Duration::from_secs(5)).await;
        let ordered = Ordered::new(
            Backend::empd(&empd, Secret::new("t")).unwrap(),
            Some(Backend::roamd(&roamd, Secret::new("t")).unwrap()),
            Duration::from_millis(800),
        );
        let started = std::time::Instant::now();
        let answer = ordered.ask("04C0FFEE000001", None).await;
        let took = started.elapsed();
        assert_eq!(answer.status, Status::Invalid, "{answer:?}");
        assert!(answer.reason.contains("roamd"), "{answer:?}");
        assert!(
            took < Duration::from_millis(1100),
            "the budget held: {took:?}"
        );
    }

    // 064-the-estate-among-others/SR-449
    #[tokio::test]
    async fn sr_449_roamd_is_told_what_is_left_of_the_budget() {
        let (empd, _) = authority(says("Unknown"), Duration::from_millis(700)).await;
        let asks = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let seen = std::sync::Arc::clone(&asks);
        let app =
            axum::Router::new().fallback(move |axum::Json(ask): axum::Json<serde_json::Value>| {
                seen.lock().unwrap().push(ask);
                async { axum::Json(partner_card()) }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let roamd = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let ordered = Ordered::new(
            Backend::empd(&empd, Secret::new("t")).unwrap(),
            Some(Backend::roamd(&roamd, Secret::new("t")).unwrap()),
            Duration::from_secs(2),
        );
        let answer = ordered.ask("04C0FFEE000001", None).await;

        let asks = asks.lock().unwrap();
        let [ask] = asks.as_slice() else {
            panic!("roamd is asked once: {asks:?}");
        };
        let within = ask["within_ms"]
            .as_u64()
            .expect("the ask says what is left");
        assert!(
            (1..=1300).contains(&within),
            "empd took 700 ms of 2000: {within}"
        );
        // The station hears what roamd answered.
        assert_eq!(answer.status, Status::Accepted, "{answer:?}");
        assert_eq!(answer.reason, "the issuer allows it");
        assert!(answer.is_accepted());
    }

    // 064-the-estate-among-others/SR-449
    #[tokio::test]
    async fn sr_449_empd_is_not_told_a_budget_it_would_refuse() {
        let asks = std::sync::Arc::new(std::sync::Mutex::new(Vec::<serde_json::Value>::new()));
        let seen = std::sync::Arc::clone(&asks);
        let app =
            axum::Router::new().fallback(move |axum::Json(ask): axum::Json<serde_json::Value>| {
                seen.lock().unwrap().push(ask);
                async { axum::Json(says("Blocked")) }
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let empd = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });

        let ordered = Ordered::new(
            Backend::empd(&empd, Secret::new("t")).unwrap(),
            None,
            Duration::from_secs(2),
        );
        assert_eq!(
            ordered.ask("04C0FFEE000001", None).await.status,
            Status::Blocked
        );
        assert_eq!(
            asks.lock().unwrap().as_slice(),
            [serde_json::json!({ "uid": "04C0FFEE000001", "evse": null })]
        );
    }

    #[test]
    fn an_accepted_answer_without_a_token_does_not_open_a_session() {
        // Nobody to bill is not a session that may start.
        let answer = Answer {
            status: Status::Accepted,
            reason: String::new(),
            token: None,
            reference: None,
            retail: None,
            authorization_reference: None,
            contract: None,
            paid_at_station: false,
            unanswered: false,
        };
        assert!(!answer.is_accepted());
    }
}
