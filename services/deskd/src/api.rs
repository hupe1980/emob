//! What `/api` answers: a typed view, or a typed refusal.
//!
//! The desk in the browser decides nothing. A handler reads the daemon that
//! owns the fact, checks that the answer is the one asked for, and returns it as
//! a view; an answer that fails a check is a [`Problem`], never half a view. A
//! refusal carries a code the desk has words for and, where the owner gave one,
//! its reason. It never carries a request, a header or a body (SR-053, SR-468).

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{FromRequest, FromRequestParts, Query, Request};
use axum::http::request::Parts;
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use emob_service::authority::OperatorAccess;
use emob_service::ui::Lang;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::fetch::Why;

/// A view or a refusal.
pub type Answer<T> = Result<Json<T>, Problem>;

/// One sentence in both languages of the desk.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
pub struct Text {
    /// German.
    pub de: String,
    /// English.
    pub en: String,
}

impl Text {
    /// The sentence `say` says in each language.
    pub fn of<S: Into<String>>(say: impl Fn(Lang) -> S) -> Self {
        Self {
            de: say(Lang::De).into(),
            en: say(Lang::En).into(),
        }
    }
}

/// Why the desk refused, as the code its words are kept under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// This account may not do that.
    ReadOnly,
    /// The request did not start on this desk.
    OtherOrigin,
    /// The input is not one the desk sends.
    Invalid,
    /// The owner refused the operator's own credential.
    Denied,
    /// The owner refused the desk's read credential.
    DeskDenied,
    /// Nothing under that reference.
    NotFound,
    /// The state changed since the review.
    Conflict,
    /// Somebody saved the record after it was opened.
    Changed,
    /// The owner refused, with its reason.
    Refused,
    /// The owner does not answer, or not readably.
    Unavailable,
    /// A confirmation went out and no answer came back: it may have happened.
    Unconfirmed,
}

/// A refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Problem {
    #[serde(skip)]
    status: StatusCode,
    /// The code the desk words.
    pub code: Code,
    /// The daemon that owns the answer.
    pub owner: Option<&'static str>,
    /// The field it is about.
    pub field: Option<String>,
    /// The owner's own reason.
    pub reason: Option<Text>,
}

impl Problem {
    /// A refusal of the desk itself.
    #[must_use]
    pub const fn new(status: StatusCode, code: Code) -> Self {
        Self {
            status,
            code,
            owner: None,
            field: None,
            reason: None,
        }
    }

    /// Input the desk does not send.
    #[must_use]
    pub const fn invalid() -> Self {
        Self::new(StatusCode::BAD_REQUEST, Code::Invalid)
    }

    /// Nothing under that reference.
    #[must_use]
    pub const fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, Code::NotFound)
    }

    /// `owner` refused with a reason in its own words.
    #[must_use]
    pub fn refused(owner: &'static str, field: Option<&str>, reason: Text) -> Self {
        Self {
            field: field.map(str::to_owned),
            reason: Some(reason),
            ..Self::new(StatusCode::UNPROCESSABLE_ENTITY, Code::Refused).from(owner)
        }
    }

    /// The field it is about.
    #[must_use]
    pub fn at(mut self, field: &str) -> Self {
        self.field = Some(field.to_owned());
        self
    }

    /// Somebody saved the record after this one was opened.
    #[must_use]
    pub const fn changed(owner: &'static str) -> Self {
        Self::new(StatusCode::CONFLICT, Code::Changed).from(owner)
    }

    const fn from(mut self, owner: &'static str) -> Self {
        self.owner = Some(owner);
        self
    }

    /// `owner` does not answer, or answers something else than what was asked.
    #[must_use]
    pub const fn unavailable(owner: &'static str) -> Self {
        Self::new(StatusCode::BAD_GATEWAY, Code::Unavailable).from(owner)
    }

    /// A read with the desk's own credential failed.
    #[must_use]
    pub const fn read(owner: &'static str, why: Why) -> Self {
        match why {
            Why::Refused => Self::new(StatusCode::BAD_GATEWAY, Code::DeskDenied).from(owner),
            other => Self::asked(owner, other),
        }
    }

    /// A call with the operator's own credential failed.
    #[must_use]
    pub const fn asked(owner: &'static str, why: Why) -> Self {
        match why {
            Why::Refused => Self::new(StatusCode::FORBIDDEN, Code::Denied).from(owner),
            Why::Status(404) => Self::not_found().from(owner),
            Why::Status(409 | 412 | 428) => {
                Self::new(StatusCode::CONFLICT, Code::Conflict).from(owner)
            }
            Why::Status(400 | 413 | 415 | 422) => Self::invalid().from(owner),
            Why::NoAnswer | Why::Unreadable | Why::Status(_) => Self::unavailable(owner),
        }
    }

    /// A confirmation failed: a clear refusal stays one, and anything else may
    /// have taken effect.
    #[must_use]
    pub fn confirmed(owner: &'static str, why: Why) -> Self {
        let problem = Self::asked(owner, why);
        match problem.code {
            Code::Unavailable => Self::new(StatusCode::BAD_GATEWAY, Code::Unconfirmed).from(owner),
            _ => problem,
        }
    }

    /// The code, for a handler that answers one of them differently.
    #[must_use]
    pub const fn status(&self) -> StatusCode {
        self.status
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        (self.status, Json(self)).into_response()
    }
}

/// A JSON body; anything else is [`Problem::invalid`] with the status it earned.
pub struct Body<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = Problem;

    async fn from_request(request: Request, state: &S) -> Result<Self, Problem> {
        Json::<T>::from_request(request, state)
            .await
            .map(|Json(body)| Self(body))
            .map_err(|rejection: JsonRejection| Problem::new(rejection.status(), Code::Invalid))
    }
}

/// The query, typed: a cursor is a number or the request is refused, and
/// nothing else of the address goes anywhere (SR-095).
pub struct Params<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Params<T> {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Problem> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(params)| Self(params))
            .map_err(|_| Problem::invalid())
    }
}

/// The signed-in operator, whose own credential a call is forwarded with
/// (SR-147): never the desk's read token.
pub struct Operator {
    /// What this credential may do.
    pub access: OperatorAccess,
    /// The credential.
    pub token: String,
}

fn operator(parts: &Parts, may: impl Fn(OperatorAccess) -> bool) -> Result<Operator, Problem> {
    let denied = Problem::new(StatusCode::FORBIDDEN, Code::ReadOnly);
    let access = parts
        .extensions
        .get::<OperatorAccess>()
        .copied()
        .unwrap_or_default();
    if !may(access) {
        return Err(denied);
    }
    crate::stations::operator_token(&parts.headers)
        .map(|token| Operator { access, token })
        .ok_or(denied)
}

macro_rules! grant {
    ($(#[$doc:meta])* $name:ident, $may:expr) => {
        $(#[$doc])*
        pub struct $name(pub Operator);

        impl<S: Send + Sync> FromRequestParts<S> for $name {
            type Rejection = Problem;

            async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Problem> {
                operator(parts, $may).map(Self)
            }
        }
    };
}

grant!(
    /// Any signed-in operator, for a read under their own name.
    Reader,
    |_| true
);
grant!(
    /// An operator with the write grant.
    Writer,
    OperatorAccess::can_write
);
grant!(
    /// An operator with the finance grant.
    Finance,
    OperatorAccess::can_finance
);
grant!(
    /// An operator with the write and the finance grant.
    FinanceWriter,
    |access| access.can_write() && access.can_finance()
);
grant!(
    /// An operator entrusted with erasure.
    Privacy,
    OperatorAccess::can_privacy
);

/// Every call that is not a read comes from this desk and carries JSON, so no
/// other site and no HTML form can start one (SR-148, SR-157, SR-469).
pub(crate) async fn guard(request: Request, next: Next) -> Response {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        if !crate::stations::same_origin(request.headers()) {
            return Problem::new(StatusCode::FORBIDDEN, Code::OtherOrigin).into_response();
        }
        let json = request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|kind| kind.to_str().ok())
            .is_some_and(|kind| {
                kind.split(';')
                    .next()
                    .is_some_and(|kind| kind.trim().eq_ignore_ascii_case("application/json"))
            });
        if !json {
            return Problem::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, Code::Invalid).into_response();
        }
    }
    next.run(request).await
}

/// An unknown path under `/api`.
pub(crate) async fn unknown() -> Problem {
    Problem::not_found()
}

/// The address of `path` at the service `base`.
#[must_use]
pub fn at(base: &str, path: &str) -> String {
    format!("{}{path}", base.trim_end_matches('/'))
}

/// A reference in lower-case hex, as every owner mints them.
#[must_use]
pub fn valid_reference(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Only the owner's receipt capability shape leaves the desk as a link.
#[must_use]
pub fn receipt_url(base: &str, path: &str) -> Option<String> {
    let token = path.strip_prefix("/r/")?;
    (!base.is_empty()
        && token.len() == 22
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)))
    .then(|| format!("{}{path}", base.trim_end_matches('/')))
}

#[cfg(test)]
mod tests {
    use super::*;
    use schemars::generate::SchemaSettings;

    /// The desk's types come from here: `npm run gen` in `web/desk` writes
    /// `src/api/schema.ts` from this file. `UPDATE_SCHEMAS=1` writes it anew.
    #[test]
    fn the_desk_is_typed_from_what_is_served() {
        let mut generator = SchemaSettings::draft2020_12()
            .for_serialize()
            .into_generator();
        macro_rules! roots {
            ($($root:ty),* $(,)?) => { $(let _ = generator.subschema_for::<$root>();)* };
        }
        roots![
            Problem,
            crate::Session,
            crate::heute::Today,
            crate::stations::StationList,
            crate::stations::Form,
            crate::stations::Sheet,
            crate::station::StationView,
            crate::investigation::SessionView,
            crate::investigation::Matches,
            crate::card::CardReview,
            crate::contracts::Enrolment,
            crate::contracts::EnrolmentReview,
            crate::contracts::Agreement,
            crate::contracts::lifecycle::ChangeReview,
            crate::contracts::withdrawal::WithdrawalFile,
            crate::contracts::withdrawal::WithdrawalReview,
            crate::retail::AccountList,
            crate::retail::MonthView,
            crate::finance::MonthLines,
            crate::finance::CreditDecision,
            crate::finance::HandoverList,
            crate::customer_access::Invitation,
            crate::customer_access::CustomerAccess,
            crate::customer_erasure::ErasureRequests,
            crate::customer_erasure::Erasure,
            crate::roaming::Roaming,
            crate::reliability::Reliability,
        ];
        let definitions = generator.take_definitions(true);
        let now = serde_json::to_string_pretty(&serde_json::json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "deskd /api",
            "$defs": definitions,
        }))
        .unwrap()
            + "\n";
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/desk-api.schema.json");
        if std::env::var_os("UPDATE_SCHEMAS").is_some() {
            std::fs::write(path, &now).unwrap();
        }
        assert_eq!(
            std::fs::read_to_string(path).unwrap_or_default(),
            now,
            "run UPDATE_SCHEMAS=1 cargo test -p deskd typed_from, then npm run gen in web/desk"
        );
    }

    #[test]
    fn a_lost_confirmation_is_unconfirmed_and_a_clear_refusal_is_not() {
        for why in [Why::NoAnswer, Why::Unreadable, Why::Status(500)] {
            assert_eq!(Problem::confirmed("empd", why).code, Code::Unconfirmed);
            assert_eq!(Problem::asked("empd", why).code, Code::Unavailable);
        }
        for (status, code) in [
            (404, Code::NotFound),
            (409, Code::Conflict),
            (422, Code::Invalid),
        ] {
            assert_eq!(Problem::confirmed("empd", Why::Status(status)).code, code);
        }
        assert_eq!(Problem::read("empd", Why::Refused).code, Code::DeskDenied);
        assert_eq!(Problem::asked("empd", Why::Refused).code, Code::Denied);
    }

    #[test]
    fn a_receipt_link_is_built_from_a_receipt_token_alone() {
        assert_eq!(
            receipt_url("https://example.test/", "/r/0123456789abcdefghij-_").as_deref(),
            Some("https://example.test/r/0123456789abcdefghij-_")
        );
        for path in [
            "//example.test/r/x",
            "/r/short",
            "/r/0123456789abcdefghij/.",
            "",
        ] {
            assert_eq!(receipt_url("https://example.test", path), None, "{path}");
        }
        assert_eq!(receipt_url("", "/r/0123456789abcdefghij-_"), None);
    }
}
