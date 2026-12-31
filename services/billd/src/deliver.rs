//! Handing each issued invoice to the operator system.
//!
//! `[UStG §14(1)]` makes the structured file the invoice. billd sends no e-mail
//! and is no Peppol access point: it posts every document whose submission is
//! still `Issued`, signed, to the operator's ERP or Peppol provider until that
//! system answers. What is pending follows from the fold; only the answer is
//! journalled, as `Submitted`.
//!
//! # What an answer means
//!
//! | Answer | Recorded | Why |
//! |---|---|---|
//! | `2xx` | accepted, with the optional `reference`; then booked | the recipient's platform took it |
//! | `401`, `408`, `429`, `5xx`, no answer | nothing; retried | a secret being rotated, a system starting, a system down |
//! | any other `4xx` | rejected, with the body as reason | the system read it and said no; the number stays spent |
//!
//! # What is sent
//!
//! A `de.emob.invoice.issued` `CloudEvent` ([`event`]) whose `data` is the
//! page's own file ([`crate::invoice_page::file`]) as `application/xml`, with
//! subject `invoice/<number>` and the page link in the `invoiceurl` extension.
//! It is signed under Standard Webhooks at the attempt's instant. `webhook-id`
//! is the invoice number, which the receiver can use as its idempotency key.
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

use crate::invoice_page::{Invoices, file};
use crate::{Books, Issued};

/// The extension attribute carrying the page's absolute link, where the
/// estate states one.
pub const PAGE_EXTENSION: &str = "invoiceurl";

/// The `de.emob.invoice.issued` event for one document, encoded.
///
/// Its `time` is the start of the document's issue date in the billing time
/// zone `[UStG §14(4) Nr. 3]`. No clock is read, because the event has to be
/// byte-identical on every retry.
///
/// # Errors
///
/// The envelope could not be encoded.
pub fn event(
    emitter: &Emitter,
    number: &str,
    issued_at: time::OffsetDateTime,
    file: &str,
    page: Option<&str>,
) -> Result<String, String> {
    let mut event = emitter
        .event(
            number,
            &emob_events::invoice::ISSUED,
            format!("invoice/{number}"),
            &emob_events::envelope::Cause::by(&emob_service::Actor::Timer),
            issued_at,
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

/// The start of a document's issue date, on the billing time zone's clocks.
#[must_use]
pub fn issued_at(zone: &emob_core::TimeZone, issued_on: time::Date) -> time::OffsetDateTime {
    let start = zone
        .instant_at(issued_on, time::Time::MIDNIGHT)
        .unwrap_or_else(|| issued_on.midnight().assume_utc());
    time::UtcOffset::from_whole_seconds(zone.local(start).offset_seconds)
        .map_or(start, |offset| start.to_offset(offset))
}

/// The most of a refusal's body kept as its reason, in characters.
pub const REASON_LIMIT: usize = 512;

/// The most of an accepting reference kept, in characters.
pub const REFERENCE_LIMIT: usize = 256;

/// Who answered: the operator system, which the estate configures.
const ANSWERED_BY: &str = "erp";

/// Why a delivery target is refused at start.
#[derive(Debug, thiserror::Error)]
#[error("billing.delivery.url {url:?} must be https, or http on a loopback host")]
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

/// Post what the operator system took and a crash left out of the accounts.
/// One that cannot be posted is logged and tried again on the next drain.
pub(crate) fn book_accepted<J: Journal>(books: &mut Books<J>) {
    match books.book_accepted(&Actor::service(ANSWERED_BY)) {
        Ok(0) => {}
        Ok(posted) => tracing::warn!(posted, "accepted invoices were not booked: posted now"),
        Err(error) => tracing::error!(%error, "an accepted invoice could not be booked"),
    }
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
        issued_at: time::OffsetDateTime,
        body: &str,
        page: Option<&str>,
        at: time::OffsetDateTime,
    ) -> Attempt {
        let body = match event(&self.emitter, number, issued_at, body, page) {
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
        let zone;
        let pending: Vec<String> = {
            let mut books = books.lock().unwrap_or_else(PoisonError::into_inner);
            book_accepted(&mut books);
            zone = books.state().zone().clone();
            books
                .state()
                .documents()
                .filter(|d| d.submission == crate::Submission::Issued)
                .map(|d| d.invoice.number.clone())
                .collect()
        };
        let mut recorded = 0;
        for number in pending {
            // Read now and not with the list: a cancellation goes once the
            // invoice it names was answered, which may have happened since.
            let Some(document) = ({
                let books = books.lock().unwrap_or_else(PoisonError::into_inner);
                let state = books.state();
                state
                    .issued(&number)
                    .filter(|d| state.may_be_sent(d))
                    .cloned()
            }) else {
                continue;
            };
            let issued_at = issued_at(&zone, document.invoice.issued_on);
            let body = match file(&document, document.delivery_syntax) {
                Ok(body) => body,
                Err(error) => {
                    tracing::error!(%number, %error, "an issued document could not be written");
                    continue;
                }
            };
            let now = time::OffsetDateTime::now_utc();
            let page = invoices.url(&number);
            let attempt = self
                .attempt(&number, issued_at, &body, page.as_deref(), now)
                .await;
            let by = Actor::service(ANSWERED_BY);
            let today = zone.local(now).date;
            let mut books = books.lock().unwrap_or_else(PoisonError::into_inner);
            let outcome = match attempt {
                Attempt::Accepted(reference) => books
                    .accepted(&by, &number, today, reference)
                    .and_then(|()| books.book_accepted(&by).map(|_| ())),
                Attempt::Refused(reason) => {
                    tracing::error!(%number, "the operator system refused an invoice — a person has to read why");
                    books.rejected(&by, &number, today, reason)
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
                let (zone, issued) = {
                    let books = books.lock().unwrap_or_else(PoisonError::into_inner);
                    let issued = books
                        .state()
                        .issued(number)
                        .filter(|d| d.owed_to.iter().any(|s| s == subscriber))
                        .cloned();
                    (books.state().zone().clone(), issued)
                };
                issued
                    .map(|d| {
                        let file = file(&d, d.delivery_syntax)
                            .map_err(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR)?;
                        event(
                            &emitter,
                            number,
                            issued_at(&zone, d.invoice.issued_on),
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
        let (zone, (count, owed)) = {
            let books = books.lock().unwrap_or_else(PoisonError::into_inner);
            (books.state().zone().clone(), self.owed(books.state()))
        };
        emob_service::metrics::owed("billd", count);
        let mut recorded = 0;
        for document in owed {
            // Written once, outside the lock, for every subscriber owed it.
            let number = &document.invoice.number;
            let body = file(&document, document.delivery_syntax)
                .map_err(|error| error.to_string())
                .and_then(|file| {
                    event(
                        &self.emitter,
                        number,
                        issued_at(&zone, document.invoice.issued_on),
                        &file,
                        invoices.url(number).as_deref(),
                    )
                });
            match body {
                Ok(body) => recorded += self.announce(books, &document, &body).await,
                Err(error) => {
                    tracing::error!(%number, %error, "an issued document could not be written");
                }
            }
        }
        recorded
    }

    /// How many events are owed, and the documents of those this estate can
    /// send: a document everybody answered for is not looked at again.
    fn owed(&self, state: &crate::Billd) -> (usize, Vec<Issued>) {
        let mut count = 0;
        let mut documents = Vec::new();
        for document in state.documents() {
            count += document.unannounced().count();
            if document
                .unannounced()
                .any(|to| self.list.iter().any(|s| s.name == to))
            {
                documents.push(document.clone());
            }
        }
        (count, documents)
    }

    /// Send one document's event to each subscriber still owed it.
    async fn announce<J: Journal>(
        &self,
        books: &Arc<Mutex<Books<J>>>,
        document: &Issued,
        body: &str,
    ) -> usize {
        let number = &document.invoice.number;
        let mut recorded = 0;
        for to in document.unannounced() {
            let Some(subscriber) = self.list.iter().find(|s| s.name == to) else {
                continue; // no longer in the estate: stays owed
            };
            // A cancellation goes once this subscriber answered for its invoice.
            if !books
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .state()
                .may_be_told(document, to)
            {
                continue;
            }
            let now = time::OffsetDateTime::now_utc();
            let reply = match self
                .client
                .post(
                    &subscriber.url,
                    &subscriber.secret,
                    number,
                    body.to_owned(),
                    now,
                )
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
            let Ok(by) = Actor::subscriber(to) else {
                continue;
            };
            let mut books = books.lock().unwrap_or_else(PoisonError::into_inner);
            match books.announced(&by, number, to, refused) {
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

    /// A document every subscriber answered for is counted, copied and written
    /// no more, and one owed only to a removed subscriber is counted.
    // 068-audit-fixes/FR-033
    #[test]
    fn only_documents_still_owed_are_taken_up() {
        use time::macros::date;
        let mut state = crate::Billd::new(
            "emob",
            emob_core::TimeZone::utc(),
            crate::Numbering::series("R"),
        );
        let party = |name| {
            emob_billing::Counterparty::new(
                name,
                "Musterstadt",
                emob_billing::TaxStatus::business("DE", "DE123456789"),
            )
        };
        for (period, to) in [("2026-05", "dwh"), ("2026-06", "dwh"), ("2026-07", "gone")] {
            let number = state
                .issue(period, date!(2026 - 07 - 01), |number| {
                    let june = (date!(2026 - 06 - 01), date!(2026 - 06 - 30));
                    let (seller, buyer) = (party("CPO"), party("MSP"));
                    let fee = emob_billing::Subscription::new("access", 5.into(), june.0, june.1);
                    let builder = emob_billing::InvoiceBuilder::new(
                        number,
                        date!(2026 - 07 - 01),
                        june,
                        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
                        seller,
                        buyer,
                    );
                    Ok(builder
                        .subscription_currency(emob_core::Currency::EUR)
                        .supplied_from("DE", 19.into())
                        .due_on(date!(2026 - 07 - 15))
                        .subscription(fee)
                        .build()?
                        .value)
                })
                .unwrap()
                .invoice
                .number
                .clone();
            state.owe(&number, &[to.to_owned()]);
        }
        state.answer("R-2026-0001", "dwh", None);

        let deployment =
            emob_service::estate::Deployment::new("http://127.0.0.1", "musterstadt").unwrap();
        let subscribers = Subscribers::new(
            vec![Subscription {
                name: "dwh".to_owned(),
                url: "http://127.0.0.1:9/in".to_owned(),
                secret: webhook::Secret::standard("whsec_c2VjcmV0LXNlY3JldC1zZWNyZXQ=").unwrap(),
                types: vec!["de.emob.invoice.*".to_owned()],
            }],
            Emitter::new(&deployment, "billd"),
            std::time::Duration::from_secs(1),
        )
        .unwrap();
        let (count, documents) = subscribers.owed(&state);
        assert_eq!(count, 2, "dwh's June and the removed subscriber's");
        let numbers: Vec<_> = documents.iter().map(|d| &d.invoice.number).collect();
        assert_eq!(numbers, ["R-2026-0002"]);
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
