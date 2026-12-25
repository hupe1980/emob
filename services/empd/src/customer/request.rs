//! Another platform's `erasure@1`: matched, answered at once, and answered
//! for good when a privacy operator has confirmed.
//!
//! A sender in `[[senders]]` posts the event signed with its own key. `empd`
//! looks the person up by every reference it can hold: the `sub` at this
//! estate's identity provider (`party` with scheme `oidc`), an agreement by id or eMAID (`contract`), a bill-to
//! account (`account`). It answers in the same request:
//!
//! | Found | First answer | Then |
//! |---|---|---|
//! | nothing | `none-held` | — |
//! | agreements or accounts, no portal access | `retained`: vouchers the law keeps | — |
//! | only subjects already erased | `erased` | — |
//! | portal access | `pending`, due one month later `[DSGVO Art. 12(3)]` | the review list in the desk; the final answer when the last matched subject is erased |
//!
//! A person confirms every erasure of portal access: an automated erasure on a
//! peer's word would let any sender lock a driver out (SR-106). The answer goes
//! only to the subscriber of the sender's own name, never to `confirm_to`
//! (SR-107). The request is journalled sealed and its subjects blinded, so the
//! journal never holds a sign-in subject in clear (SR-109).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::roles;
use crate::roles::Sending;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use emob_events as events;
use emob_events::envelope::Cause;
use emob_service::Actor;
use emob_service::cloudevent::Emitter;
use emob_service::journal::Journal;
use emob_service::journal::Personal;
use emob_service::vault::{DataKey, Sealed};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::{Date, OffsetDateTime};

use super::Kind;
use crate::Book;
use crate::http::{Shared, lock};
use crate::outbox::Owed;

const PURPOSE: &str = "empd/erasure-request/v1";

time::serde::format_description!(iso_date, Date, "[year]-[month]-[day]");

/// The largest request body (SR-110).
pub(crate) const BODY_LIMIT: usize = 64 * 1024;

/// The most references one request may name (SR-110).
const MAX_REFERENCES: usize = 64;

/// The most unanswered requests one sender may have open (SR-110).
const MAX_OPEN: usize = 1_000;

/// How old a signature may be.
const TOLERANCE: time::Duration = time::Duration::minutes(5);

/// What this system calls itself in an answer.
const CONSUMER: &str = "emob";

/// Accounting vouchers and invoices are kept eight years from the end of the
/// year they were made in `[AO §147(1) Nr. 4]` `[UStG §14b(1)]`; erasing the
/// person does not end that duty `[DSGVO Art. 17(3)(b)]`.
const RETENTION_YEARS: i32 = 8;

/// A reference as `erasure@1` writes it. Read openly: a minor version of the
/// profile may add fields, and the schema decides what is closed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Reference {
    pub(crate) kind: String,
    pub(crate) id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) scheme: Option<String>,
}

/// The part of an `erasure@1` document `empd` acts on. The whole document
/// is validated against the profile first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Erasure {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) client_reference: Option<String>,
    pub(crate) subject: Reference,
    #[serde(default)]
    pub(crate) also_known_as: Vec<Reference>,
    pub(crate) basis: String,
}

/// An answer's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Outcome {
    NoneHeld,
    Retained,
    Erased,
    Pending,
}

/// One request as the journal holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recorded {
    sender: String,
    erasure: String,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    #[serde(with = "iso_date")]
    expected_by: Date,
    /// The sender's [`Erasure`], sealed under the provider's key, in the
    /// spool until the answer for good has been delivered.
    request: Personal<Sealed>,
    /// Blinded sign-in subjects a privacy operator must review.
    tags: BTreeSet<String>,
    /// Whether agreements or accounts it names are vouchers emob keeps.
    vouchers: bool,
    /// The first answer.
    outcome: Outcome,
    /// The inbound event's `correlationid`, or its id when it had none.
    #[serde(default)]
    correlation: String,
}

/// What everything about one request is filed under in the journal's spool.
fn about(sender: &str, erasure: &str) -> String {
    format!("erasure/{sender}/{erasure}")
}

impl Recorded {
    pub(crate) fn about(&self) -> String {
        about(&self.sender, &self.erasure)
    }
}

/// A request answered for good by an erasure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answered {
    sender: String,
    erasure: String,
    outcome: Outcome,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

#[derive(Debug, Clone)]
struct Entry {
    recorded: Recorded,
    last: Option<Answered>,
}

/// Every request received, by `(sender, erasure)`.
#[derive(Debug, Default, Clone)]
pub(crate) struct Requests {
    entries: BTreeMap<(String, String), Entry>,
}

impl Requests {
    pub(crate) fn record(&mut self, recorded: Recorded) {
        let key = (recorded.sender.clone(), recorded.erasure.clone());
        self.entries.insert(
            key,
            Entry {
                recorded,
                last: None,
            },
        );
    }

    pub(crate) fn answer(&mut self, answered: &[Answered]) {
        for answer in answered {
            if let Some(entry) = self
                .entries
                .get_mut(&(answer.sender.clone(), answer.erasure.clone()))
            {
                entry.last = Some(answer.clone());
            }
        }
    }

    /// Whether the request `about` names has its answer for good: given at
    /// once, or after the review.
    pub(crate) fn answered_for_good(&self, about: &str) -> bool {
        self.entries.values().any(|entry| {
            entry.recorded.about() == about
                && (entry.last.is_some() || entry.recorded.outcome != Outcome::Pending)
        })
    }

    fn open(&self) -> impl Iterator<Item = &Recorded> {
        self.entries
            .values()
            .filter(|e| e.recorded.outcome == Outcome::Pending && e.last.is_none())
            .map(|e| &e.recorded)
    }

    fn open_for(&self, sender: &str) -> usize {
        self.open().filter(|r| r.sender == sender).count()
    }
}

/// The retention emob states for vouchers it keeps after an erasure at `at`.
fn retained(at: OffsetDateTime) -> serde_json::Value {
    let until = format!("{}-12-31", at.year() + RETENTION_YEARS);
    serde_json::json!([
        {
            "category": "invoices",
            "basis": "Art. 17(3)(b) GDPR with § 14b Abs. 1 UStG",
            "until": until,
        },
        {
            "category": "charge records and meter evidence billed on them",
            "basis": "Art. 17(3)(b) GDPR with § 147 Abs. 1 Nr. 4 AO",
            "until": until,
        },
    ])
}

/// One calendar month after `day`, on the month's last day where it is shorter.
fn one_month_after(day: Date) -> Date {
    let (year, month) = if day.month() == time::Month::December {
        (day.year() + 1, time::Month::January)
    } else {
        (day.year(), day.month().next())
    };
    let last = time::util::days_in_month(month, year);
    Date::from_calendar_date(year, month, day.day().min(last)).unwrap_or(day)
}

/// The `erasure@1` confirmation document.
fn confirmation(
    subject: &Reference,
    erasure: &str,
    outcome: Outcome,
    at: OffsetDateTime,
    expected_by: Date,
) -> serde_json::Value {
    let mut document = serde_json::json!({
        "profile": "erasure@1",
        "subject": subject,
        "erasure": erasure,
        "consumer": CONSUMER,
        "done_at": at.format(&time::format_description::well_known::Rfc3339).unwrap_or_default(),
        "outcome": outcome,
    });
    match outcome {
        Outcome::Retained => document["retained"] = retained(at),
        Outcome::Pending => document["expected_by"] = serde_json::json!(expected_by.to_string()),
        Outcome::NoneHeld | Outcome::Erased => {}
    }
    document
}

/// What one request matched.
#[derive(Debug, Default)]
struct Match {
    tags: BTreeSet<String>,
    vouchers: bool,
    erased: bool,
}

impl crate::Empd {
    /// Every reference this provider can hold, looked up.
    fn lookup(&self, references: &[&Reference], issuer: Option<&str>) -> anyhow::Result<Match> {
        let mut found = Match::default();
        let mut agreements = BTreeSet::new();
        let mut accounts = BTreeSet::new();
        for reference in references {
            match reference.kind.as_str() {
                // A person is named by the `sub` of this estate's identity
                // provider: `erasure@1` has no room for an issuer, so the
                // scheme `oidc` means the one customers sign in at. Any
                // other party is nobody here.
                "party" => {
                    let (Some(issuer), Some("oidc")) = (issuer, reference.scheme.as_deref()) else {
                        continue;
                    };
                    let subject = emob_service::oidc::subject(issuer, &reference.id);
                    let generations = self.generations(&subject)?;
                    if generations
                        .erased
                        .is_some_and(|(tag, _)| self.grants.witnessed.contains(&tag))
                    {
                        found.erased = true;
                    }
                    if self.grants.subjects.contains_key(&subject) {
                        found.tags.insert(generations.current);
                    }
                }
                "contract" => {
                    for agreement in self.agreements.all() {
                        if agreement.agreement == reference.id
                            || agreement.emaid.as_str() == reference.id
                        {
                            agreements.insert(agreement.agreement.clone());
                        }
                    }
                    found.vouchers |= self.contracts.contains_key(&reference.id);
                }
                "account" => {
                    found.vouchers |= self.agreements.all().any(|a| a.account == reference.id);
                    accounts.insert(reference.id.clone());
                }
                _ => {}
            }
        }
        found.vouchers |= !agreements.is_empty();
        for (subject, assignment) in &self.grants.subjects {
            let bound = assignment.targets.keys().any(|(kind, id)| match kind {
                Kind::Agreement => agreements.contains(id),
                Kind::Account => accounts.contains(id),
            });
            if bound {
                found.tags.insert(self.generations(subject)?.current);
            }
        }
        Ok(found)
    }

    /// The blinded tags no erasure has reached yet, of those given.
    fn unerased<'a>(&self, tags: impl Iterator<Item = &'a String>, erasing: &str) -> usize {
        tags.filter(|t| *t != erasing && !self.grants.witnessed.contains(*t))
            .count()
    }
}

/// The answer id for a request's first or final answer: keyed, so it says
/// nothing about the request, and fixed, so a retry is the same event.
fn answer_id(key: &DataKey, sender: &str, erasure: &str, stage: &str) -> String {
    key.digest(
        "empd/erasure-answer/v1",
        format!("{sender}\n{erasure}\n{stage}").as_bytes(),
    )
    .hex()
    .to_owned()
}

/// What an erasure the privacy operator confirmed owes and answers.
pub(crate) struct Settlement {
    pub(crate) owed: Vec<Owed>,
    pub(crate) answered: Vec<Answered>,
}

/// One event, encoded: its id and its body. `subject` is also the aggregate
/// its partition key names (CE-5); `cause` the actor and the chain (CE-7, CE-10).
fn encode(
    emitter: &Emitter,
    id: String,
    entry: &'static events::EventType,
    data: serde_json::Value,
    subject: String,
    at: OffsetDateTime,
    cause: &Cause<'_>,
) -> Result<(String, String), StatusCode> {
    let event = emitter
        .event(id, entry, subject.clone(), cause, at, data)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .about(subject);
    let body = serde_json::to_string(&event).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok((event.id, body))
}

impl crate::Empd {
    /// The `erasure@1` that announces `subject`'s erasure: the references
    /// consumers hold, never the sign-in subject (SR-109). A customer with
    /// nothing bound is held by nobody else and announces nothing.
    fn announcement(
        &self,
        subject: &str,
        cause: Option<&Erasure>,
        at: OffsetDateTime,
    ) -> Result<Option<(Reference, serde_json::Value)>, StatusCode> {
        let targets: Vec<(Kind, String)> = self
            .grants
            .subjects
            .get(subject)
            .map(|a| a.targets.keys().cloned().collect())
            .unwrap_or_default();
        let reference = |kind: &str, id: &str| Reference {
            kind: kind.to_owned(),
            id: id.to_owned(),
            scheme: Some("emob".to_owned()),
        };
        let accounts = targets.iter().filter(|(k, _)| *k == Kind::Account);
        let agreements = targets.iter().filter(|(k, _)| *k == Kind::Agreement);
        let mut references: Vec<Reference> = accounts
            .map(|(_, id)| reference("account", id))
            .chain(agreements.clone().map(|(_, id)| reference("contract", id)))
            .chain(
                agreements
                    .filter_map(|(_, id)| self.agreements.receipt(id))
                    .map(|a| reference("contract", a.emaid.as_str())),
            )
            .collect();
        if references.is_empty() {
            return Ok(None);
        }
        let first = references.remove(0);
        let mut document = serde_json::json!({
            "profile": "erasure@1",
            "subject": first,
            "basis": cause.map_or("request", |e| e.basis.as_str()),
            "erased_at": at.format(&time::format_description::well_known::Rfc3339)
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?,
        });
        let keeps = targets.iter().any(|(kind, id)| {
            *kind == Kind::Agreement || self.agreements.all().any(|a| &a.account == id)
        });
        if keeps {
            document["retained"] = retained(at);
        }
        if !references.is_empty() {
            document["also_known_as"] = serde_json::json!(references);
        }
        if let Some(reference) = cause.and_then(|e| e.client_reference.as_ref()) {
            document["client_reference"] = serde_json::json!(reference);
        }
        Ok(Some((first, document)))
    }
}

impl<J: Journal> Book<J> {
    /// The deliveries an erasure of `tag` owes: the `erasure@1` it announces
    /// to `announce`, and the final answer to every request it completes.
    pub(crate) fn settle_erasure(
        &self,
        actor: &Actor,
        notify: &super::erasure::Notify,
        subject: &str,
        tag: &str,
        operation: &str,
        at: OffsetDateTime,
    ) -> Result<Settlement, StatusCode> {
        let state = self.state();
        let key = &state.key;
        let requested: Vec<(&Recorded, Erasure)> = state
            .requests
            .open()
            .filter(|r| r.tags.contains(tag))
            .filter_map(|r| {
                let bytes = key.open(PURPOSE, r.request.value()?).ok()?;
                Some((r, serde_json::from_slice(&bytes).ok()?))
            })
            .collect();
        let (emitter, announce) = (&notify.emitter, &notify.announce);
        let mut owed = Vec::new();
        if !announce.is_empty()
            && let Some((first, document)) =
                state.announcement(subject, requested.first().map(|(_, e)| e), at)?
        {
            let cause = requested.first().map(|(r, _)| *r);
            let (id, body) = encode(
                emitter,
                operation.to_owned(),
                &roles::customer::ERASED,
                document,
                format!("{}/{}", first.kind, first.id),
                at,
                &match cause {
                    Some(r) => Cause::by(actor)
                        .after(&r.erasure)
                        .correlated(Some(&r.correlation)),
                    None => Cause::by(actor),
                },
            )?;
            let about = format!("customer/{operation}");
            for to in announce {
                owed.push(Owed::seal(key, &about, id.clone(), to.clone(), &body));
            }
        }
        let mut answered = Vec::new();
        for (recorded, request) in &requested {
            if state.unerased(recorded.tags.iter(), tag) > 0 {
                continue;
            }
            let outcome = if recorded.vouchers {
                Outcome::Retained
            } else {
                Outcome::Erased
            };
            let document = confirmation(
                &request.subject,
                &recorded.erasure,
                outcome,
                at,
                recorded.expected_by,
            );
            let (id, body) = encode(
                emitter,
                answer_id(key, &recorded.sender, &recorded.erasure, "final"),
                &roles::erasure::ANSWERED,
                document,
                format!("erasure/{}", recorded.erasure),
                at,
                &Cause::by(actor)
                    .after(&recorded.erasure)
                    .correlated(Some(&recorded.correlation)),
            )?;
            owed.push(Owed::seal(
                key,
                &recorded.about(),
                id,
                recorded.sender.clone(),
                &body,
            ));
            answered.push(Answered {
                sender: recorded.sender.clone(),
                erasure: recorded.erasure.clone(),
                outcome,
                at,
            });
        }
        Ok(Settlement { owed, answered })
    }

    /// Record a request and its first answer, or return the answer it already has.
    #[expect(
        clippy::too_many_arguments,
        reason = "one delivery: its envelope, its sender and the instant"
    )]
    fn receive_erasure(
        &mut self,
        emitter: &Emitter,
        sender: &str,
        erasure: &str,
        correlation: &str,
        request: &Erasure,
        issuer: Option<&str>,
        now: OffsetDateTime,
    ) -> Result<(StatusCode, serde_json::Value), Refused> {
        if self.is_halted() || !self.state().grants.readable() {
            return Err(Refused::Unavailable);
        }
        let state = self.state();
        if let Some(entry) = state
            .requests
            .entries
            .get(&(sender.to_owned(), erasure.to_owned()))
        {
            let r = &entry.recorded;
            let answer = entry.last.as_ref().map_or_else(
                || {
                    confirmation(
                        &request.subject,
                        erasure,
                        r.outcome,
                        r.received_at,
                        r.expected_by,
                    )
                },
                |last| {
                    confirmation(
                        &request.subject,
                        erasure,
                        last.outcome,
                        last.at,
                        r.expected_by,
                    )
                },
            );
            return Ok((StatusCode::OK, answer));
        }
        if state.requests.open_for(sender) >= MAX_OPEN {
            return Err(Refused::Busy);
        }
        let references: Vec<&Reference> = std::iter::once(&request.subject)
            .chain(&request.also_known_as)
            .collect();
        let found = state
            .lookup(&references, issuer)
            .map_err(|_| Refused::Unavailable)?;
        let outcome = if !found.tags.is_empty() {
            Outcome::Pending
        } else if found.vouchers {
            Outcome::Retained
        } else if found.erased {
            Outcome::Erased
        } else {
            Outcome::NoneHeld
        };
        let expected_by = one_month_after(now.date());
        let answer = confirmation(&request.subject, erasure, outcome, now, expected_by);
        let (id, body) = encode(
            emitter,
            answer_id(&state.key, sender, erasure, "first"),
            &roles::erasure::ANSWERED,
            answer.clone(),
            format!("erasure/{erasure}"),
            now,
            &Cause::by(&Actor::Service("empd".to_owned()))
                .after(erasure)
                .correlated(Some(correlation)),
        )
        .map_err(|_| Refused::Unavailable)?;
        let sealed = serde_json::to_vec(request).map_err(|_| Refused::Unavailable)?;
        let recorded = Recorded {
            sender: sender.to_owned(),
            erasure: erasure.to_owned(),
            received_at: now,
            expected_by,
            request: Personal::new(about(sender, erasure), state.key.seal(PURPOSE, &sealed)),
            tags: found.tags,
            vouchers: found.vouchers,
            outcome,
            correlation: correlation.to_owned(),
        };
        let owed = Owed::seal(
            &state.key,
            &about(sender, erasure),
            id,
            sender.to_owned(),
            &body,
        );
        let by = Actor::subscriber(sender).map_err(|_| Refused::Unavailable)?;
        self.record_fact(
            &by,
            crate::Event::ErasureRequested {
                request: Box::new(recorded),
                owed,
            },
        )
        .map_err(|_| Refused::Unavailable)?;
        Ok((StatusCode::ACCEPTED, answer))
    }

    /// Open requests for the privacy operator, due first.
    fn open_requests(&self, today: Date) -> Vec<OpenRequest> {
        let state = self.state();
        let mut list: Vec<OpenRequest> = state
            .requests
            .open()
            .map(|r| {
                let request: Option<Erasure> = r
                    .request
                    .value()
                    .and_then(|sealed| state.key.open(PURPOSE, sealed).ok())
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok());
                let subjects = state
                    .grants
                    .subjects
                    .keys()
                    .filter(|s| {
                        state
                            .generations(s)
                            .is_ok_and(|generations| r.tags.contains(&generations.current))
                    })
                    .cloned()
                    .collect();
                OpenRequest {
                    sender: r.sender.clone(),
                    erasure: r.erasure.clone(),
                    client_reference: request.as_ref().and_then(|e| e.client_reference.clone()),
                    reference: request.map(|e| e.subject),
                    received_at: r.received_at,
                    expected_by: r.expected_by,
                    days_left: (r.expected_by - today).whole_days(),
                    remaining: state.unerased(r.tags.iter(), ""),
                    subjects,
                }
            })
            .collect();
        list.sort_by(|a, b| {
            a.expected_by
                .cmp(&b.expected_by)
                .then(a.erasure.cmp(&b.erasure))
        });
        list
    }
}

/// One open request, as the desk shows it.
#[derive(Debug, Serialize)]
pub(crate) struct OpenRequest {
    sender: String,
    erasure: String,
    client_reference: Option<String>,
    reference: Option<Reference>,
    #[serde(with = "time::serde::rfc3339")]
    received_at: OffsetDateTime,
    #[serde(with = "iso_date")]
    expected_by: Date,
    days_left: i64,
    /// Matched sign-in subjects not yet erased.
    remaining: usize,
    /// Those subjects, for the review.
    subjects: Vec<String>,
}

enum Refused {
    Unavailable,
    Busy,
}

fn refuse(status: StatusCode, reason: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({ "reason": reason.into() }))).into_response()
}

fn validator() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| roles::validator(roles::ERASURE))
}

/// `POST /v1/empd/erasures`: a sender's signed `erasure@1`.
pub(crate) async fn intake<J: Journal>(
    State(shared): State<Shared<J>>,
    request: axum::extract::Request,
) -> Response {
    let Ok((headers, body)) = emob_service::serve::read_bounded(request, BODY_LIMIT).await else {
        return refuse(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("an erasure is at most {BODY_LIMIT} bytes"),
        );
    };
    let now = (shared.clock)();
    let Some((sender, id)) = shared.senders.iter().find_map(|sender| {
        emob_service::webhook::receive(
            &headers,
            &body,
            std::slice::from_ref(&sender.secret),
            now,
            TOLERANCE,
        )
        .ok()
        .map(|id| (sender, id))
    }) else {
        return refuse(
            StatusCode::UNAUTHORIZED,
            "no configured sender's key verifies this body",
        );
    };
    match decide(&shared, sender, &id, &body, now) {
        Ok((status, answer)) => {
            shared.owed.notify_one();
            (status, Json(answer)).into_response()
        }
        Err(response) => *response,
    }
}

fn decide<J: Journal>(
    shared: &Shared<J>,
    sender: &Sending,
    id: &str,
    body: &[u8],
    now: OffsetDateTime,
) -> Result<(StatusCode, serde_json::Value), Box<Response>> {
    let unprocessable = |reason: String| Box::new(refuse(StatusCode::UNPROCESSABLE_ENTITY, reason));
    if !sender.dataschemas.iter().any(|s| s == roles::ERASURE) {
        return Err(Box::new(refuse(
            StatusCode::FORBIDDEN,
            format!("{} may not send erasure@1", sender.name),
        )));
    }
    let event = emob_events::envelope::open::<serde_json::Value>(body, roles::ERASURE)
        .map_err(|refusal| unprocessable(refusal.to_string()))?;
    if event.id != id {
        return Err(unprocessable("webhook-id is not the event id".to_owned()));
    }
    if event
        .classification()
        .map_err(|refusal| unprocessable(refusal.to_string()))?
        .personal
        .is_none()
    {
        return Err(unprocessable(
            "an erasure names a person: dataregulation GDPR and datacategory are required"
                .to_owned(),
        ));
    }
    let errors: Vec<String> = validator()
        .iter_errors(&event.data)
        .take(3)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect();
    if !errors.is_empty() {
        return Err(unprocessable(format!(
            "not an erasure@1 document: {}",
            errors.join("; ")
        )));
    }
    let correlation = event
        .extensions
        .get("correlationid")
        .and_then(Value::as_str)
        .filter(|c| !c.is_empty() && c.len() <= 256)
        .unwrap_or(&event.id)
        .to_owned();
    let request: Erasure = serde_json::from_value(event.data)
        .map_err(|error| unprocessable(format!("not an erasure@1 document: {error}")))?;
    if request.also_known_as.len() + 1 > MAX_REFERENCES {
        return Err(unprocessable(format!(
            "an erasure names at most {MAX_REFERENCES} references"
        )));
    }
    let mut book = lock(&shared.book);
    match book.receive_erasure(
        &shared.emitter,
        &sender.name,
        id,
        &correlation,
        &request,
        shared
            .provider
            .as_deref()
            .map(emob_service::oidc::Provider::issuer),
        now,
    ) {
        Ok(answer) => Ok(answer),
        Err(Refused::Busy) => Err(Box::new(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            format!("{} has {MAX_OPEN} erasures awaiting review", sender.name),
        ))),
        Err(Refused::Unavailable) => Err(Box::new(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "the provider cannot record an erasure now",
        ))),
    }
}

/// `POST /v1/empd/customer/erasure/requests`: the open requests (privacy only).
pub(crate) async fn requests<J: Journal>(
    State(shared): State<Shared<J>>,
) -> Result<Json<Vec<OpenRequest>>, StatusCode> {
    let today = (shared.clock)().date();
    let book = lock(&shared.book);
    if book.is_halted() || !book.state().grants.readable() {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    Ok(Json(book.open_requests(today)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::{date, datetime};

    #[test]
    fn a_month_ends_on_the_shorter_months_last_day() {
        assert_eq!(
            one_month_after(date!(2026 - 01 - 31)),
            date!(2026 - 02 - 28)
        );
        assert_eq!(
            one_month_after(date!(2026 - 12 - 15)),
            date!(2027 - 01 - 15)
        );
        assert_eq!(
            one_month_after(date!(2028 - 01 - 30)),
            date!(2028 - 02 - 29)
        );
    }

    #[test]
    fn every_answer_conforms_to_the_profile() {
        let subject = Reference {
            kind: "account".to_owned(),
            id: "A-1".to_owned(),
            scheme: Some("konto".to_owned()),
        };
        let at = datetime!(2026-11-30 10:00 UTC);
        for outcome in [
            Outcome::NoneHeld,
            Outcome::Retained,
            Outcome::Erased,
            Outcome::Pending,
        ] {
            let document = confirmation(&subject, "e-1", outcome, at, date!(2026 - 12 - 30));
            let errors = roles::errors(roles::ERASURE_CONFIRMATION, &document);
            assert!(errors.is_empty(), "{outcome:?}: {errors:?}");
        }
        assert_eq!(retained(at)[0]["until"], "2034-12-31");
    }
}
