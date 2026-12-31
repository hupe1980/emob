//! `empd`: the provider side of a contract.
//!
//! It holds the contracts and the token store, and answers whether a contract authorises
//! a session on a given day.
//!
//! [`emob_session::Authorization`] refuses to store an RFID UID, because a UID identifies
//! a person's card for life. OCPI requires that UID on every outgoing CDR. The mapping
//! lives here, sealed, and the UID reaches only the records that are leaving
//! ([`RoamingToken`]).
//!
//! The whitelist is a **two-sided** rule. A token published as `ALWAYS` may not be asked
//! about in real time; one published as `NEVER` may not be started from a list.
//!
//! The decisions take their date and instant as arguments.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

mod actions;
mod announce;
pub use actions::CardChange;
pub mod book;
mod cards;
pub mod custody;
mod customer;
mod enrol;
mod lifecycle;
pub mod order;
pub mod outbox;
pub mod roles;
mod withdrawal;
pub use enrol::{Agreement, RetailBinding};
pub use lifecycle::{AgreementChange, ChangeKind};
pub mod daemon;
pub mod http;
pub mod seed;

pub use book::{Book, BookError, Event};

use std::sync::Arc;

use emob_service::vault::{DataKey, KeyId, Sealed};

/// The purpose a uid is sealed for.
const UID: &str = "empd/uid";
/// The purpose a token reference is derived for.
const REFERENCE: &str = "empd/token-ref";

use std::collections::{BTreeMap, BTreeSet};

use emob_core::{ContractId, PartyId};
use emob_roam::{RoamingToken, TokenType};
use emob_session::TokenRef;

/// How a token is treated by an operator that holds it in a list
/// `[OCPI 2.3.0 §mod_tokens_whitelisttype_enum]`.
///
/// `Always` tells the operator never to ask and `Never` always to ask; each has a
/// matching refusal on this side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Whitelist {
    /// Start the session from the list; never ask.
    Always,
    /// The list may be used, and a real-time request is also fine.
    Allowed,
    /// The list may be used only while the operator cannot reach us.
    AllowedOffline,
    /// Always ask; the list may not be used.
    Never,
}

impl Whitelist {
    /// The wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Always => "ALWAYS",
            Self::Allowed => "ALLOWED",
            Self::AllowedOffline => "ALLOWED_OFFLINE",
            Self::Never => "NEVER",
        }
    }
}

/// One driver's contract with this provider.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Contract {
    /// The contract identifier a CDR routes on.
    pub id: ContractId,
    /// The day it takes effect.
    #[serde(with = "emob_core::wire::date")]
    pub from: time::Date,
    /// …and the day after which it does not, when it has one.
    #[serde(with = "emob_core::wire::date::option")]
    pub until: Option<time::Date>,
}

impl Contract {
    /// A contract with no end.
    #[must_use]
    pub const fn new(id: ContractId, from: time::Date) -> Self {
        Self {
            id,
            from,
            until: None,
        }
    }

    /// …that ends.
    #[must_use]
    pub const fn until(mut self, until: time::Date) -> Self {
        self.until = Some(until);
        self
    }

    /// Whether the contract is in force on a given day, inclusive at both ends.
    #[must_use]
    pub fn is_in_force(&self, on: time::Date) -> bool {
        on >= self.from && self.until.is_none_or(|until| on <= until)
    }
}

/// A token this provider issued, and how the operator may treat it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Token {
    /// The contract it bills against.
    pub contract: ContractId,
    /// The uid OCPI requires, sealed under `EMPD_DATA_KEY`, so the journal never holds it
    /// in clear and destroying the key erases it.
    pub uid: Sealed,
    /// Keyed exact-match index of the optional identifier printed on the card.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visual_digest: Option<String>,
    /// What the driver holds up.
    pub token_type: TokenType,
    /// How an operator holding it in a list may treat it.
    pub whitelist: Whitelist,
    /// Whether the provider has blocked it — a lost card, a chargeback.
    pub blocked: bool,
    #[serde(skip)]
    revision: u64,
}

/// The answer to `[OCPI 2.3.0 §mod_tokens]`'s real-time question.
///
/// OCPI's own `AllowedType`, less the one this provider never gives
/// (`NO_CREDIT`: it keeps no credit limit). `Blocked` stops the driver, and
/// `NotAllowed` is *this* point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allowed {
    /// Start the session.
    Allowed,
    /// The token is blocked.
    Blocked,
    /// The contract is not in force.
    Expired,
    /// Not at this location.
    NotAllowed,
}

impl Allowed {
    /// The wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Allowed => "ALLOWED",
            Self::Blocked => "BLOCKED",
            Self::Expired => "EXPIRED",
            Self::NotAllowed => "NOT_ALLOWED",
        }
    }

    /// Whether a session may start.
    #[must_use]
    pub const fn is_allowed(self) -> bool {
        matches!(self, Self::Allowed)
    }
}

/// Why a request could not be answered.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ProviderError {
    /// A token was issued against a contract this provider does not hold.
    #[error("no contract {contract} to issue a token against")]
    NoContract {
        /// Which one.
        contract: String,
    },

    /// A token whose uid was sealed under a data key this provider no longer holds:
    /// erased, by destroying the key.
    #[error(
        "token {token} was erased: its uid is sealed under a key this provider no longer holds"
    )]
    Erased {
        /// Its reference.
        token: String,
    },

    /// A token was presented that this provider never issued.
    #[error("token {token} was not issued by this provider")]
    UnknownToken {
        /// Its reference, which is a digest rather than the uid.
        token: String,
    },

    /// An operator asked in real time about a token published as `ALWAYS`.
    ///
    /// `ALWAYS` tells the operator to start from its own list and never ask, so one that
    /// asks has a stale list, and may be starting cards this provider has since blocked.
    #[error(
        "token {token} is published as ALWAYS, which tells an operator to start from its list and \
         never ask: a real-time request for it means the list it is starting other sessions from \
         is stale"
    )]
    AskedAboutAlways {
        /// Its reference.
        token: String,
    },

    /// A session was started from a list for a token published as `NEVER`.
    #[error(
        "token {token} is published as NEVER, so a session started from a list was never \
         authorised by this provider: the CDR for it arrives with nobody to bill"
    )]
    StartedFromListWhenNever {
        /// Its reference.
        token: String,
    },

    /// A token was issued against a contract identifier that does not check. Refused at
    /// issue: the same check at the crossing would come after the session.
    #[error(transparent)]
    Contract(#[from] emob_roam::RoamError),
}

/// The provider: contracts and the tokens inside them.
#[derive(Debug, Clone)]
pub struct Empd {
    me: PartyId,
    contracts: BTreeMap<String, Contract>,
    account_ids: BTreeSet<emob_core::Emaid>,
    tokens: BTreeMap<String, Token>,
    cards: cards::Index,
    agreements: enrol::Agreements,
    changes: lifecycle::Changes,
    withdrawals: withdrawal::Cases,
    grants: customer::Grants,
    invitations: customer::invitation::Invitations,
    requests: customer::request::Requests,
    outbox: outbox::Outbox,
    /// What every delivery is settled for and may now be erased from the spool.
    forgettable: Vec<String>,
    orders: order::Orders,
    custody: custody::Custody,
    issued_rfids: BTreeSet<TokenRef>,
    foreign_uid_key: bool,
    card_history: BTreeMap<TokenRef, std::collections::VecDeque<CardChange>>,
    /// The key token references are derived under and UIDs sealed under.
    key: Arc<DataKey>,
}

impl Empd {
    /// Attach the independent customer custody used for this book's entire lifetime.
    #[must_use]
    pub(crate) fn with_custody(mut self, custody: custody::Custody) -> Self {
        self.custody = custody;
        self
    }

    /// A provider with an empty book.
    ///
    /// `key` is the one the token references are derived under. It is a secret: whoever
    /// holds it can confirm a UID by guessing.
    #[must_use]
    pub fn new(me: PartyId, key: DataKey) -> Self {
        Self {
            me,
            contracts: BTreeMap::new(),
            account_ids: BTreeSet::new(),
            tokens: BTreeMap::new(),
            cards: cards::Index::default(),
            agreements: enrol::Agreements::default(),
            changes: lifecycle::Changes::default(),
            withdrawals: withdrawal::Cases::default(),
            grants: customer::Grants::default(),
            invitations: customer::invitation::Invitations::default(),
            requests: customer::request::Requests::default(),
            outbox: outbox::Outbox::default(),
            forgettable: Vec::new(),
            orders: order::Orders::default(),
            custody: custody::Custody::memory(),
            issued_rfids: BTreeSet::new(),
            foreign_uid_key: false,
            card_history: BTreeMap::new(),
            key: Arc::new(key),
        }
    }

    /// Who this is.
    #[must_use]
    pub const fn party(&self) -> &PartyId {
        &self.me
    }

    /// Take on a contract.
    #[must_use]
    pub fn with(mut self, contract: Contract) -> Self {
        self.hold(contract);
        self
    }

    /// One contract.
    #[must_use]
    pub fn contract(&self, id: &ContractId) -> Option<&Contract> {
        self.contracts.get(&id.to_string())
    }

    /// Every contract, in identifier order.
    pub fn contracts(&self) -> impl Iterator<Item = &Contract> {
        self.contracts.values()
    }

    /// Issue a token against a contract, and get back the reference a session may hold:
    /// the keyed digest [`emob_session::Authorization`] carries. The uid stays here.
    ///
    /// # Errors
    ///
    /// [`ProviderError::NoContract`] for a contract this provider does not hold.
    pub fn issue_token(
        &mut self,
        contract: &ContractId,
        uid: impl Into<String>,
        token_type: TokenType,
        whitelist: Whitelist,
    ) -> Result<TokenRef, ProviderError> {
        if !self.contracts.contains_key(&contract.to_string()) {
            return Err(ProviderError::NoContract {
                contract: contract.to_string(),
            });
        }
        let uid = uid.into();
        let reference = self.reference_for(&uid);
        let card = self.prepare_card(contract, &uid, token_type, whitelist)?;
        self.store_card(&reference, card);
        Ok(reference)
    }

    fn prepare_card(
        &self,
        contract: &ContractId,
        uid: &str,
        token_type: TokenType,
        whitelist: Whitelist,
    ) -> Result<Token, ProviderError> {
        RoamingToken::new(self.me.clone(), uid, token_type, contract.clone())?;
        let reference = self.reference_for(uid);
        Ok(Token {
            contract: contract.clone(),
            uid: self.key.seal_str(UID, uid),
            visual_digest: None,
            token_type,
            whitelist,
            blocked: self.token(&reference).is_some_and(|card| card.blocked),
            revision: 0,
        })
    }

    /// Block a token: a lost card, a chargeback.
    ///
    /// # Errors
    ///
    /// [`ProviderError::UnknownToken`] for one this provider never issued.
    pub fn block(&mut self, token: &TokenRef) -> Result<(), ProviderError> {
        let stored =
            self.tokens
                .get_mut(token.as_str())
                .ok_or_else(|| ProviderError::UnknownToken {
                    token: token.as_str().to_owned(),
                })?;
        stored.blocked = true;
        stored.revision = stored.revision.saturating_add(1);
        Ok(())
    }

    /// One token, by the reference a session holds.
    #[must_use]
    pub fn token(&self, token: &TokenRef) -> Option<&Token> {
        self.tokens.get(token.as_str())
    }

    /// Present a token to a crossing: the uid OCPI requires, for a record that is
    /// leaving.
    ///
    /// # Errors
    ///
    /// [`ProviderError::UnknownToken`] for a reference this provider did not issue, and
    /// whatever [`RoamingToken::new`] says about the contract identifier's check digit.
    pub fn present(&self, token: &TokenRef) -> Result<RoamingToken, ProviderError> {
        let stored =
            self.tokens
                .get(token.as_str())
                .ok_or_else(|| ProviderError::UnknownToken {
                    token: token.as_str().to_owned(),
                })?;
        // A uid sealed under a key this provider no longer holds was erased on
        // purpose: the token exists in the history and cannot be presented.
        let uid = self
            .key
            .open_str(UID, &stored.uid)
            .map_err(|_| ProviderError::Erased {
                token: token.as_str().to_owned(),
            })?;
        Ok(RoamingToken::new(
            self.me.clone(),
            uid,
            stored.token_type,
            stored.contract.clone(),
        )?)
    }

    /// Answer `[OCPI 2.3.0 §mod_tokens]`'s real-time question.
    ///
    /// Blocked first, because a blocked token is a stop whatever else is true; then the
    /// contract's own window.
    ///
    /// # Errors
    ///
    /// [`ProviderError::UnknownToken`], and [`ProviderError::AskedAboutAlways`] for a
    /// token this provider published as `ALWAYS`.
    pub fn authorize(&self, token: &TokenRef, on: time::Date) -> Result<Allowed, ProviderError> {
        self.authorize_at(token, on.midnight().assume_utc(), None)
    }

    fn authorize_at(
        &self,
        token: &TokenRef,
        at: time::OffsetDateTime,
        evse: Option<&emob_core::EvseId>,
    ) -> Result<Allowed, ProviderError> {
        let stored =
            self.tokens
                .get(token.as_str())
                .ok_or_else(|| ProviderError::UnknownToken {
                    token: token.as_str().to_owned(),
                })?;
        if stored.whitelist == Whitelist::Always {
            return Err(ProviderError::AskedAboutAlways {
                token: token.as_str().to_owned(),
            });
        }
        if self.changes.retired(token) {
            return Ok(Allowed::Blocked);
        }
        // An account system suspended the agreement (order@1 `suspend`).
        if self
            .agreements
            .for_card(token)
            .is_some_and(|agreement| self.orders.is_suspended(&agreement.agreement))
        {
            return Ok(Allowed::Blocked);
        }
        let standing = self.decide(stored, at.date());
        if standing.is_allowed()
            && let Some(agreement) = self.agreements.for_card(token)
            && !agreement.covers(evse, at)
        {
            return Ok(Allowed::NotAllowed);
        }
        Ok(standing)
    }

    /// Every token as the OCPI Tokens module sends it to a roaming partner:
    /// the UID opened, `valid` false for a blocked, retired, suspended or
    /// ended card. Ordered by reference, one page of `limit` after `offset`.
    #[must_use]
    pub fn roaming_tokens(&self, offset: usize, limit: usize) -> (usize, Vec<OcpiToken>) {
        let total = self.tokens.len();
        let page = self
            .tokens
            .iter()
            .skip(offset)
            .take(limit)
            .filter_map(|(reference, token)| {
                let uid = self.key.open_str(UID, &token.uid).ok()?;
                let reference = TokenRef::new(reference.as_str()).ok()?;
                let agreement = self.agreements.for_card(&reference);
                let suspended = agreement.is_some_and(|a| self.orders.is_suspended(&a.agreement));
                let ended = agreement.is_some_and(|a| self.changes.active(a).is_err());
                Some(OcpiToken {
                    uid,
                    token_type: token.token_type.as_str().to_owned(),
                    contract_id: token.contract.to_string(),
                    whitelist: token.whitelist.as_str(),
                    valid: !token.blocked
                        && !self.changes.retired(&reference)
                        && !suspended
                        && !ended,
                    last_updated: agreement.map_or(time::OffsetDateTime::UNIX_EPOCH, |a| a.at),
                })
            })
            .collect();
        (total, page)
    }

    /// Answer for a session an operator started from its own list. A token published as
    /// `NEVER` may not be started this way.
    ///
    /// # Errors
    ///
    /// [`ProviderError::UnknownToken`], and [`ProviderError::StartedFromListWhenNever`].
    pub fn started_from_list(
        &self,
        token: &TokenRef,
        on: time::Date,
    ) -> Result<Allowed, ProviderError> {
        let stored =
            self.tokens
                .get(token.as_str())
                .ok_or_else(|| ProviderError::UnknownToken {
                    token: token.as_str().to_owned(),
                })?;
        if stored.whitelist == Whitelist::Never {
            return Err(ProviderError::StartedFromListWhenNever {
                token: token.as_str().to_owned(),
            });
        }
        Ok(self.decide(stored, on))
    }

    /// The answers that do not depend on how the operator asked.
    fn decide(&self, token: &Token, on: time::Date) -> Allowed {
        if token.blocked {
            return Allowed::Blocked;
        }
        let Some(contract) = self.contracts.get(&token.contract.to_string()) else {
            return Allowed::Expired;
        };
        if !contract.is_in_force(on) {
            return Allowed::Expired;
        }
        Allowed::Allowed
    }

    /// Every token this provider issued, by the reference a session holds.
    pub fn tokens(&self) -> impl Iterator<Item = (&str, &Token)> {
        self.tokens
            .iter()
            .map(|(reference, token)| (reference.as_str(), token))
    }

    /// The keyed digest a session holds in place of a uid: HMAC-SHA256 under the data
    /// key's digest subkey, whose id [`Self::key_id`] names.
    #[must_use]
    pub fn reference_for(&self, uid: &str) -> TokenRef {
        TokenRef::new(self.key.digest(REFERENCE, uid.as_bytes()).hex())
            .unwrap_or_else(|_| unreachable!("an HMAC-SHA256 is 64 lowercase hex characters"))
    }

    // An RFID UID is bytes. Readers can differ on the case of its hex spelling.
    // Native inventory is canonical uppercase. Preserve existing seeded token spellings.
    fn presented_reference(&self, uid: &str) -> TokenRef {
        let reference = self.reference_for(uid);
        if self.token(&reference).is_none()
            && matches!(uid.len(), 8 | 14 | 20)
            && uid.bytes().all(|b| b.is_ascii_hexdigit())
        {
            let canonical = self.reference_for(&uid.to_ascii_uppercase());
            if self.agreements.for_card(&canonical).is_some() {
                return canonical;
            }
        }
        reference
    }

    /// The id of the key references are derived and UIDs sealed under.
    #[must_use]
    pub fn key_id(&self) -> &KeyId {
        self.key.id()
    }
}

/// Evaluate the public pass-through terms also used by the point's provider-price page.
pub use emob_tariff::retail::{Fees as PublicPlanFees, public_retail_tariff};

/// A token as the OCPI Tokens module sends it.
#[derive(Debug, Clone, serde::Serialize)]
pub struct OcpiToken {
    /// The UID the card carries.
    pub uid: String,
    /// What it is: `RFID`, `APP_USER`, `AD_HOC_USER`, `OTHER`.
    pub token_type: String,
    /// The contract it bills against.
    pub contract_id: String,
    /// `ALWAYS`, `ALLOWED`, `ALLOWED_OFFLINE` or `NEVER`.
    pub whitelist: &'static str,
    /// Whether it may charge.
    pub valid: bool,
    /// When it last changed.
    #[serde(with = "time::serde::rfc3339")]
    pub last_updated: time::OffsetDateTime,
}
