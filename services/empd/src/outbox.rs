//! Handing `empd`'s events to the subscribers that take them, until each has
//! them.
//!
//! The outbox is part of the journal. The fact that decides an event, such as
//! an erasure or a received request, also owes its deliveries, and a
//! [`Event::Settled`](crate::Event::Settled) fact ends each one. No restart can
//! leave an erasure decided and owed nowhere (SR-113). Bodies are sealed under
//! the provider's data key and kept in the journal's spool under the erasure
//! they belong to; once the last delivery of it is settled, the bodies are
//! erased — an answer that names a person does not outlive its delivery.
//!
//! The answer rules are `csmsd`'s:
//!
//! | Answer | Recorded | Why |
//! |---|---|---|
//! | `2xx` | settled | the receiver has it |
//! | `401`, `408`, `429`, `5xx`, no answer | nothing; retried | a receiver starting, down or rotating its secret |
//! | any other `4xx` | settled as refused, with the body | the receiver read it and said no; a person reads why |

use std::collections::BTreeMap;

use emob_service::Actor;
use emob_service::estate::Subscription;
use emob_service::journal::{Journal, Personal};
use emob_service::vault::{DataKey, Sealed};
use emob_service::webhook::transport::{self, Disposition};

use crate::Book;

const PURPOSE: &str = "empd/outbox/v1";

/// The most of a refusal's body kept as its reason.
const REASON_LIMIT: usize = 512;

/// One delivery owed: an encoded `CloudEvent`, sealed, for one subscriber.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Owed {
    /// The event id, which is also the `webhook-id`.
    pub id: String,
    /// The subscriber's name.
    pub to: String,
    /// The encoded event, sealed under the provider's key, in the spool under
    /// the erasure it belongs to.
    pub body: Personal<Sealed>,
}

impl Owed {
    /// An event about `about` (an erasure, `erasure/<sender>/<id>`, or an
    /// announcement, `customer/<operation>`) owed to `to`, sealed under `key`.
    pub(crate) fn seal(key: &DataKey, about: &str, id: String, to: String, body: &str) -> Self {
        Self {
            body: Personal::new(about, key.seal_str(PURPOSE, body)),
            id,
            to,
        }
    }
}

/// What is still owed, by `(id, subscriber)`: the body and what it is about.
#[derive(Debug, Default, Clone)]
pub(crate) struct Outbox {
    pending: BTreeMap<(String, String), (String, Sealed)>,
}

impl Outbox {
    pub(crate) fn owe(&mut self, owed: Vec<Owed>) {
        for owed in owed {
            let Personal::Held { subject, value, .. } = owed.body else {
                continue; // erased: settled long ago
            };
            self.pending.insert((owed.id, owed.to), (subject, value));
        }
    }

    /// Settle one delivery, and return what it was about when nothing else
    /// about it is owed.
    pub(crate) fn settle(&mut self, id: &str, to: &str) -> Option<String> {
        let (about, _) = self.pending.remove(&(id.to_owned(), to.to_owned()))?;
        (!self.pending.values().any(|(other, _)| *other == about)).then_some(about)
    }

    /// How many deliveries are owed.
    pub(crate) fn len(&self) -> usize {
        self.pending.len()
    }
}

/// Where `empd`'s events go and the secrets they are signed with.
pub struct Dispatcher {
    client: transport::Client,
    subscribers: Vec<Subscription>,
}

impl core::fmt::Debug for Dispatcher {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_list()
            .entries(self.subscribers.iter().map(|s| &s.name))
            .finish()
    }
}

impl Dispatcher {
    /// A dispatcher to these subscribers.
    ///
    /// # Errors
    ///
    /// The HTTP client could not be built.
    pub fn new(
        subscribers: Vec<Subscription>,
        timeout: std::time::Duration,
    ) -> Result<Self, reqwest::Error> {
        Ok(Self {
            client: transport::Client::new(timeout)?,
            subscribers,
        })
    }

    /// Send every owed delivery once, and record each answer that ends one.
    /// Returns how many were settled.
    pub async fn drain<J: Journal>(&self, book: &std::sync::Mutex<Book<J>>) -> usize {
        let owed: Vec<(String, String, Option<String>)> = {
            let book = book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let key = &book.state().key;
            book.state()
                .outbox
                .pending
                .iter()
                .map(|((id, to), (_, body))| {
                    (id.clone(), to.clone(), key.open_str(PURPOSE, body).ok())
                })
                .collect()
        };
        emob_service::metrics::owed("empd", owed.len());
        let mut settled = 0;
        for (id, to, body) in owed {
            let Some(body) = body else {
                tracing::error!(%id, %to, "an owed event cannot be opened with the current data key");
                continue;
            };
            let Some(subscriber) = self.subscribers.iter().find(|s| s.name == to) else {
                continue; // no longer in the estate: stays owed until it returns
            };
            let at = time::OffsetDateTime::now_utc();
            let refused = match self
                .client
                .post(&subscriber.url, &subscriber.secret, &id, body, at)
                .await
            {
                Ok(reply) => match reply.disposition() {
                    Disposition::Accepted => None,
                    Disposition::Refused => {
                        let reason: String = format!("{}: {}", reply.status, reply.text)
                            .chars()
                            .take(REASON_LIMIT)
                            .collect();
                        tracing::error!(%id, %to, %reason, "a subscriber refused an event");
                        Some(reason)
                    }
                    Disposition::Retry => {
                        tracing::warn!(%id, %to, status = %reply.status, "not delivered yet");
                        continue;
                    }
                },
                Err(error) => {
                    tracing::warn!(%id, %to, %error, "not delivered yet");
                    continue;
                }
            };
            let Ok(by) = Actor::subscriber(&to) else {
                continue;
            };
            let mut book = book
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Err(error) = book.record_fact(
                &by,
                crate::Event::Settled {
                    id: id.clone(),
                    to: to.clone(),
                    refused,
                },
            ) {
                tracing::error!(%error, %id, "the answer could not be recorded");
            } else {
                settled += 1;
                if let Err(error) = book.forget(&by) {
                    tracing::error!(%error, %id, "a settled erasure could not be erased");
                }
            }
        }
        settled
    }
}
