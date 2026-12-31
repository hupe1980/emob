//! Who is asking, what they may do, and whose records they may do it to.
//!
//! A roaming node holds several companies' sessions in one process, so a valid token is
//! not enough: a route also asks who owns the record.
//!
//! - A credential answers **who**: a [`Token`] compared in constant time, or an access
//!   token of the staff provider ([`Operators`], [`Agents`]).
//! - [`Capabilities`] answer **what** they may do.
//! - A [`PartyScope`] answers **whose** records they reach.
//!
//! A route asks through a named method: [`Principal::may`], [`Principal::may_reach`], or
//! [`Principal::may_act_for`], which asks both.
//!
//! A peer gets the one capability its route needs. A pattern is a name (`emob.cdr.read`)
//! or a prefix at a segment boundary (`emob.cdr.*`), nothing else. A party's [`Role`] is
//! what OCPI's `credentials` module exchanges; it is carried and is not the
//! authorisation.
//!
//! Agents are not principals here. They are named in `[[agents]]`, sign their calls, and
//! the service that owns the effect decides: see [`crate::agent`].

use core::fmt;
use std::collections::BTreeSet;

use emob_core::{PartyId, Role};

use emob_events::actor::Actor;

use crate::Clock;
use crate::estate::Staff;
use crate::oidc::{Access, Provider, Refused};

/// A set of dotted capability patterns.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Capabilities(BTreeSet<String>);

impl Capabilities {
    /// Everything.
    #[must_use]
    pub fn root() -> Self {
        Self(BTreeSet::from(["*".to_owned()]))
    }

    /// Nothing at all: permits no capability.
    #[must_use]
    pub const fn none() -> Self {
        Self(BTreeSet::new())
    }

    /// Build from patterns.
    pub fn of<I, S>(patterns: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self(patterns.into_iter().map(Into::into).collect())
    }

    /// Whether this set permits a concrete capability.
    ///
    /// `emob.cdr.read` is permitted by itself, by `emob.cdr.*`, by `emob.*` and by `*`. A
    /// pattern widens only at a segment boundary: `emob.cdr*` does not match
    /// `emob.cdrs.read`.
    #[must_use]
    pub fn permits(&self, capability: &str) -> bool {
        self.0.iter().any(|pattern| matches(pattern, capability))
    }

    /// The patterns, in a stable order.
    #[must_use]
    pub fn patterns(&self) -> Vec<&str> {
        self.0.iter().map(String::as_str).collect()
    }

    /// Whether this set permits nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Whether a pattern admits a concrete capability.
fn matches(pattern: &str, capability: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    // `emob.cdr.*` admits `emob.cdr.read` and `emob.cdr.a.b`, and does not admit
    // `emob.cdr` itself: a grant of the children is not a grant of the parent.
    pattern.strip_suffix(".*").map_or_else(
        || pattern == capability,
        |prefix| capability.starts_with(prefix) && capability[prefix.len()..].starts_with('.'),
    )
}

/// Whose records a credential reaches.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartyScope {
    /// Exactly these parties.
    These(BTreeSet<String>),
    /// Every party this deployment holds.
    ///
    /// Its own variant, so that an accidentally empty set does not mean "everything".
    Every,
}

impl PartyScope {
    /// A scope over one party.
    #[must_use]
    pub fn just(party: &PartyId) -> Self {
        Self::These(BTreeSet::from([party.to_string()]))
    }

    /// Whether this scope reaches a party's records.
    #[must_use]
    pub fn reaches(&self, party: &PartyId) -> bool {
        match self {
            Self::Every => true,
            Self::These(parties) => parties.contains(&party.to_string()),
        }
    }
}

/// A credential's bearer token, compared in constant time and never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(Vec<u8>);

impl Token {
    /// A token from its wire form.
    #[must_use]
    pub fn new(value: &str) -> Self {
        Self(value.as_bytes().to_vec())
    }

    /// Whether an offered token is this one.
    ///
    /// Constant time in the length of the shorter of the two.
    #[must_use]
    pub fn verify(&self, offered: &str) -> bool {
        use subtle::ConstantTimeEq as _;
        let offered = offered.as_bytes();
        // `ct_eq` on unequal lengths is a `false` this cannot avoid leaking —
        // and a token's *length* is not the secret.
        if offered.len() != self.0.len() {
            return false;
        }
        bool::from(self.0.ct_eq(offered))
    }
}

impl fmt::Debug for Token {
    /// Never the value.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(…)")
    }
}

/// Who is asking.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Principal {
    /// The party this credential belongs to.
    pub party: PartyId,
    /// The role it holds, as OCPI's `credentials` exchange stated it.
    pub role: Role,
    /// What it may do.
    pub capabilities: Capabilities,
    /// Whose records it reaches.
    pub scope: PartyScope,
}

impl Principal {
    /// A roaming peer: its own party, its own role, and reaching only its own records.
    #[must_use]
    pub fn peer(party: PartyId, role: Role, capabilities: Capabilities) -> Self {
        Self {
            scope: PartyScope::just(&party),
            party,
            role,
            capabilities,
        }
    }

    /// Whether this principal may perform a capability at all.
    #[must_use]
    pub fn may(&self, capability: &str) -> bool {
        self.capabilities.permits(capability)
    }

    /// Whether this principal may reach a record owned by a party.
    #[must_use]
    pub fn may_reach(&self, owner: &PartyId) -> bool {
        self.scope.reaches(owner)
    }

    /// Whether this principal has the capability and reaches `owner`'s records: what a
    /// route on a record asks.
    #[must_use]
    pub fn may_act_for(&self, capability: &str, owner: &PartyId) -> bool {
        self.may(capability) && self.may_reach(owner)
    }
}

/// The capabilities this workspace names.
pub mod caps {
    /// Read a charge detail record.
    pub const CDR_READ: &str = "emob.cdr.read";
    /// Accept a charge detail record into the ledger.
    pub const CDR_WRITE: &str = "emob.cdr.write";
    /// Read a tariff.
    pub const TARIFF_READ: &str = "emob.tariff.read";
    /// Publish a tariff version.
    pub const TARIFF_WRITE: &str = "emob.tariff.write";
    /// Read locations and their availability.
    pub const LOCATION_READ: &str = "emob.location.read";
    /// Publish locations.
    pub const LOCATION_WRITE: &str = "emob.location.write";
    /// Read a session in progress.
    pub const SESSION_READ: &str = "emob.session.read";
    /// Ask for an authorisation decision.
    pub const TOKEN_AUTHORIZE: &str = "emob.token.authorize";
    /// Read the signed meter records behind a record `[MessEG §33]`.
    ///
    /// Separate from [`CDR_READ`], so that a holder need not see the token that names the
    /// driver.
    pub const EVIDENCE_READ: &str = "emob.evidence.read";
    /// Read an invoice.
    pub const INVOICE_READ: &str = "emob.invoice.read";
    /// Issue or cancel an invoice.
    pub const INVOICE_WRITE: &str = "emob.invoice.write";

    /// Every capability this workspace names.
    pub const ALL: [&str; 11] = [
        CDR_READ,
        CDR_WRITE,
        TARIFF_READ,
        TARIFF_WRITE,
        LOCATION_READ,
        LOCATION_WRITE,
        SESSION_READ,
        TOKEN_AUTHORIZE,
        EVIDENCE_READ,
        INVOICE_READ,
        INVOICE_WRITE,
    ];
}

/// Access granted to one estate operator credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OperatorAccess {
    write: bool,
    finance: bool,
    privacy: bool,
}

impl OperatorAccess {
    /// Construct the independent permissions configured for this named credential.
    #[must_use]
    pub const fn new(write: bool, finance: bool, privacy: bool) -> Self {
        Self {
            write,
            finance,
            privacy,
        }
    }

    /// Whether this credential may submit an operator action.
    #[must_use]
    pub const fn can_write(self) -> bool {
        self.write
    }

    /// Whether this credential may read and correct what is billed.
    #[must_use]
    pub const fn can_finance(self) -> bool {
        self.finance
    }

    /// Whether this credential may review and confirm customer erasure.
    #[must_use]
    pub const fn can_privacy(self) -> bool {
        self.privacy
    }
}

/// Why a bearer token opens nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Denied {
    /// No token came, or the estate names no provider.
    #[error("no token")]
    Nobody,
    /// The provider did not issue it for this use, or it expired.
    #[error("the token is not valid here")]
    Token,
    /// It is genuine, and names no role — or no agent — the estate lists.
    #[error("no role here")]
    NoRole,
    /// The provider did not answer; nobody is let in on a guess.
    #[error("the identity provider is away")]
    Unavailable,
}

fn denied(refused: &Refused) -> Denied {
    // The reason names the failed check, never the token.
    match refused {
        Refused::Provider(_) => {
            tracing::warn!("staff sign-in: {refused}");
            Denied::Unavailable
        }
        Refused::Token(_) => {
            tracing::info!("staff sign-in: {refused}");
            Denied::Token
        }
    }
}

struct Gate {
    provider: Provider,
    staff: Staff,
    clock: Clock,
}

impl Gate {
    async fn check(&self, offered: Option<&str>) -> Result<Access, Denied> {
        let offered = offered.ok_or(Denied::Nobody)?;
        self.provider
            .access(offered, (self.clock)().unix_timestamp())
            .await
            .map_err(|refused| denied(&refused))
    }
}

/// The operator's staff: whoever the provider of the estate's `[staff]` section signs in
/// with a role the section lists.
///
/// Each daemon checks the access token itself [RFC 9068 §4]. A person is an
/// [`Actor::Operator`] named by the digest of `iss` and `sub` ([`crate::oidc::subject`]):
/// journal records and log lines hold that, never a name or the token.
///
/// Without a `[staff]` section it admits nobody.
#[derive(Clone, Default)]
pub struct Operators(Option<std::sync::Arc<Gate>>);

impl Operators {
    /// The staff of `[staff]`, judged by `clock`. The provider is first asked
    /// when somebody comes, so a daemon starts without it.
    ///
    /// # Errors
    ///
    /// What [`Staff::validate`] refuses.
    pub fn of(staff: Option<&Staff>, clock: Clock) -> Result<Self, crate::estate::EstateError> {
        let Some(staff) = staff else {
            return Ok(Self(None));
        };
        staff.validate()?;
        Ok(Self(Some(std::sync::Arc::new(Gate {
            provider: Provider::new(&staff.sign_in),
            staff: staff.clone(),
            clock,
        }))))
    }

    /// Who a bearer token is, and what they may do.
    ///
    /// # Errors
    ///
    /// [`Denied`], with the reason in the log.
    pub async fn admit(&self, offered: Option<&str>) -> Result<(Actor, OperatorAccess), Denied> {
        let gate = self.0.as_ref().ok_or(Denied::Nobody)?;
        let access = gate.check(offered).await?;
        let grant = gate
            .staff
            .grant(&access.values(&gate.staff.roles_claim))
            .ok_or(Denied::NoRole)?;
        let actor = Actor::operator(&access.subject).map_err(|_| Denied::Token)?;
        Ok((actor, grant))
    }
}

impl fmt::Debug for Operators {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Operators({})",
            self.0
                .as_ref()
                .map_or("nobody", |gate| gate.provider.issuer())
        )
    }
}

/// The agents the estate lists, known by the client they are at the staff
/// provider.
#[derive(Clone, Default)]
pub struct Agents(Option<std::sync::Arc<(Gate, std::collections::BTreeMap<String, Actor>)>>);

impl Agents {
    /// The agents `[[agents]]` lists, each `(client_id, actor)`, whose tokens
    /// are for `staff.agent_audience`.
    ///
    /// # Errors
    ///
    /// Agents without a `[staff]` section or its `agent_audience`.
    pub fn of(
        staff: Option<&Staff>,
        agents: impl IntoIterator<Item = (String, Actor)>,
        clock: Clock,
    ) -> Result<Self, crate::estate::EstateError> {
        let agents: std::collections::BTreeMap<_, _> = agents.into_iter().collect();
        if agents.is_empty() {
            return Ok(Self(None));
        }
        let invalid = |reason: &str| crate::estate::EstateError::Invalid {
            key: "staff.agent_audience".to_owned(),
            reason: reason.to_owned(),
        };
        let staff = staff.ok_or_else(|| invalid("the estate lists agents and no [staff]"))?;
        staff.validate()?;
        let audience = staff
            .agent_audience
            .clone()
            .ok_or_else(|| invalid("the estate lists agents: name the audience of their tokens"))?;
        let provider = Provider::new(&crate::estate::SignIn {
            audience,
            ..staff.sign_in.clone()
        });
        Ok(Self(Some(std::sync::Arc::new((
            Gate {
                provider,
                staff: staff.clone(),
                clock,
            },
            agents,
        )))))
    }

    /// Which agent a bearer token is.
    ///
    /// # Errors
    ///
    /// [`Denied`], with the reason in the log.
    pub async fn admit(&self, offered: Option<&str>) -> Result<Actor, Denied> {
        let (gate, agents) = &**self.0.as_ref().ok_or(Denied::Nobody)?;
        let access = gate.check(offered).await?;
        access
            .client
            .as_ref()
            .and_then(|client| agents.get(client))
            .cloned()
            .ok_or(Denied::NoRole)
    }
}

impl fmt::Debug for Agents {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Agents({})",
            self.0.as_ref().map_or(0, |gate| gate.1.len())
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(id: &str) -> PartyId {
        PartyId::new("DE", id).unwrap()
    }

    #[test]
    fn every_capability_this_workspace_names_is_in_the_list() {
        // One declared beside the list and not in it is one no test asks about.
        let declared: Vec<&str> = include_str!("authority.rs")
            .lines()
            .filter_map(|line| {
                let rest = line.trim().strip_prefix("pub const ")?;
                let (_, value) = rest.split_once(": &str = ")?;
                value.strip_prefix('"')?.strip_suffix("\";")
            })
            .collect();
        assert_eq!(declared, caps::ALL);
    }

    #[test]
    fn a_pattern_widens_at_a_segment_boundary_and_nowhere_else() {
        let caps = Capabilities::of(["emob.cdr.*"]);
        assert!(caps.permits("emob.cdr.read"));
        assert!(caps.permits("emob.cdr.a.b"));
        assert!(!caps.permits("emob.cdrs.read"));
        // …and a grant of the children is not a grant of the parent.
        assert!(!caps.permits("emob.cdr"));

        assert!(Capabilities::root().permits("anything.at.all"));
        assert!(!Capabilities::none().permits("emob.cdr.read"));
    }

    #[test]
    fn an_empty_set_permits_nothing_rather_than_everything() {
        let nothing = Capabilities::none();
        assert!(nothing.is_empty());
        for capability in [caps::CDR_READ, caps::INVOICE_WRITE, "*"] {
            assert!(!nothing.permits(capability), "{capability}");
        }
    }

    #[test]
    fn a_peer_reaches_its_own_records_and_no_others() {
        let theirs = party("XYZ");
        let peer = Principal::peer(
            theirs.clone(),
            Role::Emsp,
            Capabilities::of([caps::CDR_READ]),
        );

        assert!(peer.may_act_for(caps::CDR_READ, &theirs));
        assert!(!peer.may_act_for(caps::CDR_READ, &party("ABC")));
        // Holding the capability is not holding the record,
        assert!(peer.may(caps::CDR_READ));
        assert!(!peer.may_reach(&party("ABC")));
        // and reaching the record is not holding the capability.
        assert!(!peer.may_act_for(caps::CDR_WRITE, &theirs));
    }

    #[test]
    fn every_is_a_thing_a_deployment_says_rather_than_a_thing_it_forgets() {
        // An accidentally empty configuration must not mean "everything".
        let empty = PartyScope::These(BTreeSet::new());
        assert!(!empty.reaches(&party("ABC")));
        assert!(PartyScope::Every.reaches(&party("ABC")));
    }

    #[test]
    fn a_token_neither_prints_itself_nor_compares_in_variable_time() {
        let token = Token::new("s3cr3t-credentials-token-c");
        assert!(token.verify("s3cr3t-credentials-token-c"));
        assert!(!token.verify("s3cr3t-credentials-token-d"));
        assert!(!token.verify("s3cr3t"));
        assert!(!token.verify(""));
        assert_eq!(format!("{token:?}"), "Token(…)");
    }

    #[test]
    fn the_role_is_carried_and_is_not_the_authorisation() {
        // A CPO's token does not reach another CPO's records.
        let a = Principal::peer(party("AAA"), Role::Cpo, Capabilities::root());
        let b = party("BBB");
        assert_eq!(a.role, Role::Cpo);
        assert_eq!(Role::Cpo.as_str(), "CPO");
        assert!(a.may(caps::CDR_READ));
        assert!(!a.may_reach(&b));
    }
}
