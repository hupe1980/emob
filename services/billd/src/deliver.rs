//! Handing each issued invoice to the operator system (spec 010).
//!
//! `[UStG §14(1)]` makes the structured file the invoice; billd writes it and
//! does not transmit it — no SMTP, no Peppol access point. What it does is the
//! csmsd outbox's pattern pointed outward: every document whose submission is
//! still `Issued` is posted, signed, to the operator's ERP or Peppol provider,
//! until that system answers. The pending set is the fold's — nothing is
//! journalled to send — and the answer is the `Submitted` fact the books
//! already wait for.
//!
//! # What an answer means (SR-120)
//!
//! | Answer | Recorded | Why |
//! |---|---|---|
//! | `2xx` | accepted, with the optional `reference`; then booked | the recipient's platform took it |
//! | `401`, `408`, `429`, `5xx`, no answer | nothing — retried | a secret being rotated, a system starting, a system down |
//! | any other `4xx` | rejected, with the body as reason | the system read it and said no; the number stays spent |
//!
//! # What is sent (SR-119)
//!
//! A `de.emob.invoice.issued` `CloudEvent` ([`event`]) whose `data` is the
//! page's own file bytes ([`crate::invoice_page::file`]) as `application/xml`,
//! subject `invoice/<number>`, the page link as the `invoiceurl` extension —
//! signed under Standard Webhooks at the attempt's instant with `webhook-id` =
//! the invoice number, the receiver's idempotency key, because a number is
//! issued once.
//!
//! # Subscribers
//!
//! The same event goes to every `[[subscribers]]` entry that takes it
//! ([`Subscribers`]), each signed with its own secret. Whom a document is owed
//! to is fixed when it is issued; an answer is the `announced` fact. Only the
//! operator system's answer moves a document to accepted and booked.

use std::sync::{Arc, Mutex, PoisonError};

use emob_service::Actor;
use emob_service::cloudevent::Emitter;
use emob_service::estate::Subscription;
use emob_service::journal::Journal;
use emob_service::webhook::{self, transport};
use transport::Disposition;

use crate::Books;
use crate::invoice_page::{Invoices, file};

/// The extension attribute carrying the page's absolute link, where the
/// estate states one.
pub const PAGE_EXTENSION: &str = "invoiceurl";

/// The `de.emob.invoice.issued` event for one document, encoded.
///
/// Its `time` is the document's issue date at 00:00 UTC: an invoice's
/// occurrence is the date it states `[UStG §14(4) Nr. 3]`, and the event has
/// to be byte-identical on every retry and every recovery, so no clock is read.
///
/// # Errors
///
/// The envelope could not be encoded.
pub fn event(
    emitter: &Emitter,
    number: &str,
    issued_on: time::Date,
    file: &str,
    page: Option<&str>,
) -> Result<String, String> {
    let mut event = emitter
        .event(
            number,
            &emob_events::invoice::ISSUED,
            format!("invoice/{number}"),
            &emob_events::envelope::Cause::by(&emob_service::Actor::Timer),
            issued_on.midnight().assume_utc(),
            file.to_owned(),
        )
        .map_err(|error| error.to_string())?
        .about(format!("invoice/{number}"))
        .content_type("application/xml");
    if let Some(page) = page {
        event = event.with_extension(PAGE_EXTENSION, page);
    }
    serde_json::to_string(&event).map_err(|error| error.to_string())
}

/// The most of a refusal's body kept as its reason (SR-121).
pub const REASON_LIMIT: usize = 512;

/// The most of an accepting reference kept (SR-121).
pub const REFERENCE_LIMIT: usize = 256;

/// Who answered: the operator system, which the estate configures.
const ANSWERED_BY: &str = "erp";

/// Why a delivery target is refused at start.
#[derive(Debug, thiserror::Error)]
#[error("billing.delivery.url {url:?} must be https, or http on a loopback host (SR-121)")]
pub struct InsecureTarget {
    url: String,
}

/// Where invoices go, how, and with which secret.
pub struct Dispatcher {
    client: transport::Client,
    url: String,
    secret: webhook::Secret,
    emitter: Emitter,
}

impl core::fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Dispatcher")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// What one attempt came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attempt {
    /// Taken, with the reference the system returned.
    Accepted(Option<String>),
    /// Refused; why.
    Refused(String),
    /// Try again later; why not now.
    Again(String),
}

/// Whether a target may be posted to: `https`, or `http` on loopback.
#[must_use]
pub fn secure(url: &str) -> bool {
    webhook::secure_target(url)
}

fn bounded(text: &str, limit: usize) -> String {
    let mut out: String = text.chars().take(limit).collect();
    if text.chars().count() > limit {
        out.push('…');
    }
    out
}

impl Dispatcher {
    /// A dispatcher to one target.
    ///
    /// # Errors
    ///
    /// [`InsecureTarget`] for a URL that is neither `https` nor loopback
    /// `http`, or the HTTP client could not be built.
    pub fn new(
        url: &str,
        secret: webhook::Secret,
        emitter: Emitter,
        timeout: std::time::Duration,
    ) -> anyhow::Result<Self> {
        if !secure(url) {
            return Err(InsecureTarget {
                url: url.to_owned(),
            }
            .into());
        }
        Ok(Self {
            client: transport::Client::new(timeout)?,
            url: url.to_owned(),
            secret,
            emitter,
        })
    }

    /// Send one document once.
    pub async fn attempt(
        &self,
        number: &str,
        issued_on: time::Date,
        body: &str,
        page: Option<&str>,
        at: time::OffsetDateTime,
    ) -> Attempt {
        let body = match event(&self.emitter, number, issued_on, body, page) {
            Ok(body) => body,
            Err(error) => return Attempt::Again(error),
        };
        let response = match self
            .client
            .post(&self.url, &self.secret, number, body, at)
            .await
        {
            Ok(response) => response,
            Err(error) => return Attempt::Again(error.to_string()),
        };
        match response.disposition() {
            Disposition::Accepted => {
                let reference = serde_json::from_str::<serde_json::Value>(&response.text)
                    .ok()
                    .and_then(|v| v.get("reference")?.as_str().map(str::to_owned))
                    .filter(|r| !r.is_empty())
                    .map(|r| bounded(&r, REFERENCE_LIMIT));
                Attempt::Accepted(reference)
            }
            Disposition::Refused => Attempt::Refused(bounded(
                &format!("{}: {}", response.status, response.text),
                REASON_LIMIT,
            )),
            Disposition::Retry => Attempt::Again(response.status.to_string()),
        }
    }

    /// Send every document still waiting once, and record each answer that
    /// ends one. Returns how many were recorded.
    pub async fn drain<J: Journal>(
        &self,
        books: &Arc<Mutex<Books<J>>>,
        invoices: &Invoices,
    ) -> usize {
        let pending: Vec<(String, time::Date, Result<String, String>)> = {
            let books = books.lock().unwrap_or_else(PoisonError::into_inner);
            books
                .state()
                .documents()
                .filter(|d| d.submission == crate::Submission::Issued)
                .map(|d| {
                    (
                        d.invoice.number.clone(),
                        d.invoice.issued_on,
                        file(d, d.delivery_syntax).map_err(|e| e.to_string()),
                    )
                })
                .collect()
        };
        let mut recorded = 0;
        for (number, issued_on, body) in pending {
            let body = match body {
                Ok(body) => body,
                Err(error) => {
                    tracing::error!(%number, %error, "an issued document could not be written");
                    continue;
                }
            };
            let now = time::OffsetDateTime::now_utc();
            let page = invoices.url(&number);
            let attempt = self
                .attempt(&number, issued_on, &body, page.as_deref(), now)
                .await;
            let by = Actor::service(ANSWERED_BY);
            let mut books = books.lock().unwrap_or_else(PoisonError::into_inner);
            let outcome = match attempt {
                Attempt::Accepted(reference) => books
                    .accepted(&by, &number, now.date(), reference)
                    .and_then(|()| books.book(&by, &number).map(|_| ())),
                Attempt::Refused(reason) => {
                    tracing::error!(%number, "the operator system refused an invoice — a person has to read why");
                    books.rejected(&by, &number, now.date(), reason)
                }
                Attempt::Again(why) => {
                    tracing::warn!(%number, %why, "an invoice was not handed over yet");
                    continue;
                }
            };
            match outcome {
                Ok(()) => recorded += 1,
                Err(error) => tracing::error!(%number, %error, "the answer could not be recorded"),
            }
        }
        recorded
    }
}

/// The subscribers outside the estate that take `de.emob.invoice.issued`.
pub struct Subscribers {
    client: transport::Client,
    list: Vec<Subscription>,
    emitter: Emitter,
}

impl core::fmt::Debug for Subscribers {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.list.iter().map(|s| &s.name))
            .finish()
    }
}

impl Subscribers {
    /// The configured subscribers that take invoice events.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn new(
        subscriptions: Vec<Subscription>,
        emitter: Emitter,
        timeout: std::time::Duration,
    ) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: transport::Client::new(timeout)?,
            list: subscriptions
                .into_iter()
                .filter(|s| s.takes(emob_events::invoice::ISSUED.kind))
                .collect(),
            emitter,
        })
    }

    /// Retrieve a document by its original recipient and invoice number.
    pub fn recovery<J: Journal + 'static>(
        &self,
        books: Arc<Mutex<Books<J>>>,
        invoices: Arc<Invoices>,
    ) -> axum::Router {
        let emitter = self.emitter.clone();
        emob_service::recovery::router(
            self.list.clone(),
            emob_events::invoice::ISSUED.kind,
            move |subscriber, number| {
                let issued = {
                    let books = books.lock().unwrap_or_else(PoisonError::into_inner);
                    books
                        .state()
                        .issued(number)
                        .filter(|d| d.owed_to.iter().any(|s| s == subscriber))
                        .cloned()
                };
                issued
                    .map(|d| {
                        let file = file(&d, d.delivery_syntax)
                            .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
                        event(
                            &emitter,
                            number,
                            d.invoice.issued_on,
                            &file,
                            invoices.url(number).as_deref(),
                        )
                        .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)
                    })
                    .transpose()
            },
        )
    }

    /// Their names, which every document issued from now on is owed to.
    #[must_use]
    pub fn names(&self) -> Vec<String> {
        self.list.iter().map(|s| s.name.clone()).collect()
    }

    /// Send every event still owed once, and record each answer that ends
    /// one. Returns how many were recorded.
    pub async fn drain<J: Journal>(
        &self,
        books: &Arc<Mutex<Books<J>>>,
        invoices: &Invoices,
    ) -> usize {
        let owed: Vec<(String, time::Date, String, Result<String, String>)> = {
            let books = books.lock().unwrap_or_else(PoisonError::into_inner);
            books
                .state()
                .documents()
                .flat_map(|d| {
                    let file = file(d, d.delivery_syntax).map_err(|e| e.to_string());
                    d.unannounced()
                        .map(move |to| {
                            (
                                d.invoice.number.clone(),
                                d.invoice.issued_on,
                                to.to_owned(),
                                file.clone(),
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        };
        emob_service::metrics::owed("billd", owed.len());
        let mut recorded = 0;
        for (number, issued_on, to, file) in owed {
            let Some(subscriber) = self.list.iter().find(|s| s.name == to) else {
                continue; // no longer in the estate: stays owed
            };
            let body = match file.and_then(|file| {
                event(
                    &self.emitter,
                    &number,
                    issued_on,
                    &file,
                    invoices.url(&number).as_deref(),
                )
            }) {
                Ok(body) => body,
                Err(error) => {
                    tracing::error!(%number, %error, "an issued document could not be written");
                    continue;
                }
            };
            let now = time::OffsetDateTime::now_utc();
            let reply = match self
                .client
                .post(&subscriber.url, &subscriber.secret, &number, body, now)
                .await
            {
                Ok(reply) => reply,
                Err(why) => {
                    tracing::warn!(%number, %to, %why, "an invoice event was not taken yet");
                    continue;
                }
            };
            let refused = match reply.disposition() {
                Disposition::Accepted => None,
                Disposition::Retry => {
                    tracing::warn!(%number, %to, status = %reply.status, "an invoice event was not taken yet");
                    continue;
                }
                Disposition::Refused => {
                    tracing::error!(%number, %to, "a subscriber refused an invoice event");
                    Some(bounded(
                        &format!("{}: {}", reply.status, reply.text),
                        REASON_LIMIT,
                    ))
                }
            };
            let Ok(by) = Actor::subscriber(&to) else {
                continue;
            };
            let mut books = books.lock().unwrap_or_else(PoisonError::into_inner);
            match books.announced(&by, &number, &to, refused) {
                Ok(()) => recorded += 1,
                Err(error) => tracing::error!(%number, %error, "the answer could not be recorded"),
            }
        }
        recorded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sr_121_only_https_or_loopback_http_is_a_target() {
        assert!(secure("https://erp.example/invoices"));
        assert!(secure("http://127.0.0.1:9000/in"));
        assert!(secure("http://localhost/in"));
        assert!(secure("http://[::1]:8080/"));
        assert!(!secure("http://erp.example/in"));
        assert!(!secure("http://127.0.0.1.evil.example/"));
        assert!(!secure("ftp://erp.example/"));
    }

    #[test]
    fn sr_121_a_reason_is_bounded() {
        let long = "x".repeat(2000);
        assert_eq!(
            bounded(&long, REASON_LIMIT).chars().count(),
            REASON_LIMIT + 1
        );
        assert_eq!(bounded("short", REASON_LIMIT), "short");
    }
}
