//! Who this node peers with, and which of them a record is for.
//!
//! # A record goes to the party whose card it was
//!
//! The token names its issuer: `(country_code, party_id, uid)` is what
//! identifies it `[OCPI 2.3.0 §mod_tokens_token_object]`, and the issuer is the
//! partner that allowed the charge. [`PartnerRegistry::reach`] routes by that
//! party. The contract id's prefix does not decide it: *"The `party_id` and
//! `country_code` given here have no direct link with the eMSP that issued
//! the contract"*, and two partners may hold one uid.
//!
//! A partner that issues under a namespace it does not peer under says so in
//! [`Partner::issues`].
//!
//! # A hub is not a peer with more addresses
//!
//! Sending to a hub is sending to *whoever the hub decides*, which is a real
//! choice with a real cost — the hub sees the record, and the CPO gives up
//! knowing which provider settled it. So a hub is a distinct
//! [`Reach`](Reach::Hub) rather than a partner that happens to match
//! everything, and [`PartnerRegistry::reach`] prefers a direct peer wherever
//! it has one.

use emob_core::{PartyId, Role};

/// The settlement window a partner is assumed to have agreed to until it says
/// otherwise.
///
/// A day: short enough that a queue nobody is draining is noticed, and short
/// enough that it is obviously not a figure anybody negotiated. See
/// [`Partner::settles_within`].
pub const DEFAULT_SETTLEMENT_WINDOW: time::Duration = time::Duration::days(1);

/// Which roaming protocol a partner is reached on.
///
/// Not derivable from the role, which is why it is a field. Hubject is a hub
/// **and** speaks OICP; GIREVE is a hub and speaks eMIP and OCPI; an ordinary
/// peer is neither a hub nor on OICP. A service that inferred the wire from
/// `Role::Hub` would send an OCPI document to a broker that parses none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Wire {
    /// Peer to peer, or to a hub that speaks it.
    #[default]
    Ocpi,
    /// Hubject, over mutual TLS — where the record carries no money and the
    /// price crosses separately as a pricing product.
    Oicp,
}

impl Wire {
    /// The name the protocol goes by.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ocpi => "OCPI",
            Self::Oicp => "OICP",
        }
    }
}

impl core::fmt::Display for Wire {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a record reaches the party that will pay it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Reach {
    /// Straight to the provider that holds the contract.
    Direct(PartyId),
    /// Through a hub, which decides the rest.
    ///
    /// The second field is the card's issuer, kept because the CPO still has
    /// to be able to answer *"who settled this"* even where it did not choose
    /// the recipient.
    Hub {
        /// The hub the record is handed to.
        hub: PartyId,
        /// The party that issued the card.
        issuer: PartyId,
    },
}

impl Reach {
    /// The party the document is actually sent to.
    #[must_use]
    pub const fn recipient(&self) -> &PartyId {
        match self {
            Self::Direct(party) | Self::Hub { hub: party, .. } => party,
        }
    }
}

/// One party this node peers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partner {
    /// Its OCPI identity.
    pub party: PartyId,
    /// What it does.
    pub roles: Vec<Role>,
    /// CPO parties the operator permits this platform to represent for CDR intake.
    pub cdr_owners: Vec<PartyId>,
    /// Which roaming protocol it is reached on.
    pub wire: Wire,
    /// How long after a session this partner has agreed to be sent its record.
    ///
    /// # Why this is contractual and not a constant
    ///
    /// `[OCPI 2.3.0 §mod_cdrs]` is explicit that the cadence is an agreement
    /// rather than a protocol rule: *"there is no requirement to send CDRs in
    /// (semi-) realtime, it is seen as good practice to send them as soon as
    /// possible. But if there is an agreement between parties to send them, for
    /// example, once a month, that is also allowed by OCPI."*
    ///
    /// So a record that has not been accepted is only **late** against the
    /// window this peer agreed to, and a node peering with a partner on monthly
    /// settlement and one on same-day settlement has two answers to one
    /// question. A single constant would report the first in breach every day.
    ///
    /// The default is a day: short enough that a stuck queue is noticed, and
    /// nothing anybody agreed to.
    pub settles_within: time::Duration,
    /// The contract namespaces it issues under, where they differ from its own
    /// `party_id`.
    ///
    /// Empty is the ordinary case and means "the ones matching my own id".
    pub issues: Vec<PartyId>,
    /// Whether this partner settles on signed metering data.
    ///
    /// A partner billing German sessions does `[MessEG §33]`, and a CDR
    /// reaching it without the records is one it cannot put in front of a
    /// driver who disputes the number. Set here rather than assumed, because
    /// the same node peers with parties in jurisdictions that do not ask.
    pub requires_signed_data: bool,
}

impl Partner {
    /// A provider that issues under its own namespace.
    #[must_use]
    pub fn emsp(party: PartyId) -> Self {
        Self {
            party,
            cdr_owners: Vec::new(),
            roles: vec![Role::Emsp],
            wire: Wire::Ocpi,
            settles_within: DEFAULT_SETTLEMENT_WINDOW,
            issues: Vec::new(),
            requires_signed_data: false,
        }
    }

    /// A hub.
    #[must_use]
    pub fn hub(party: PartyId) -> Self {
        Self {
            party,
            cdr_owners: Vec::new(),
            roles: vec![Role::Hub],
            wire: Wire::Ocpi,
            settles_within: DEFAULT_SETTLEMENT_WINDOW,
            issues: Vec::new(),
            requires_signed_data: false,
        }
    }

    /// Whether the bilateral agreement grants this party and business role.
    #[must_use]
    pub fn permits_role(&self, party: &PartyId, role: Role) -> bool {
        (&self.party == party && self.roles.contains(&role))
            || (role == Role::Cpo && self.cdr_owners.contains(party))
    }

    /// Declare that this partner also issues contracts under another namespace.
    #[must_use]
    pub fn issuing(mut self, namespace: PartyId) -> Self {
        self.issues.push(namespace);
        self
    }

    /// Declare that this partner settles on signed metering data.
    #[must_use]
    pub const fn on_signed_data(mut self) -> Self {
        self.requires_signed_data = true;
        self
    }

    /// Reach this partner on a wire other than OCPI.
    #[must_use]
    pub const fn over(mut self, wire: Wire) -> Self {
        self.wire = wire;
        self
    }

    /// The window this partner agreed a record would reach it in.
    ///
    /// See [`Self::settles_within`]: `[OCPI 2.3.0 §mod_cdrs]` makes the cadence
    /// an agreement between the two parties, so it is stated per partner rather
    /// than assumed once.
    #[must_use]
    pub const fn settling_within(mut self, window: time::Duration) -> Self {
        self.settles_within = window;
        self
    }

    /// Whether this partner holds a role.
    #[must_use]
    pub fn has_role(&self, role: Role) -> bool {
        self.roles.contains(&role)
    }

    /// Whether this partner claims the contracts of a namespace.
    #[must_use]
    pub fn issues_for(&self, issuer: &PartyId) -> bool {
        if self.issues.is_empty() {
            &self.party == issuer
        } else {
            self.issues.contains(issuer)
        }
    }
}

/// The parties this node can send to, and itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartnerRegistry {
    me: PartyId,
    partners: Vec<Partner>,
}

impl PartnerRegistry {
    /// An empty registry that knows only who it is.
    ///
    /// Knowing that is not bookkeeping. A session between this operator's own
    /// EMP and its own CPO — the German normal case, where one company wears
    /// both hats — is **self-roaming**, and the point of routing it through
    /// the same path as a partner's is that going multi-party later changes
    /// the transport and nothing about the arithmetic.
    #[must_use]
    pub const fn new(me: PartyId) -> Self {
        Self {
            me,
            partners: Vec::new(),
        }
    }

    /// Add a partner.
    #[must_use]
    pub fn with(mut self, partner: Partner) -> Self {
        self.partners.push(partner);
        self
    }

    /// This node's own party.
    #[must_use]
    pub const fn me(&self) -> &PartyId {
        &self.me
    }

    /// Every partner, in the order they were added.
    #[must_use]
    pub fn partners(&self) -> &[Partner] {
        &self.partners
    }

    /// A partner by its identity.
    #[must_use]
    pub fn get(&self, party: &PartyId) -> Option<&Partner> {
        self.partners.iter().find(|p| &p.party == party)
    }

    /// Who receives a CDR of a card `issuer` issued.
    ///
    /// A direct peer claiming the issuer wins; failing that, a hub; failing
    /// that, nothing — which is [`RoamError::NoRoute`], because a record sent
    /// to a party that never had the driver is settlement money leaving for
    /// the wrong company.
    ///
    /// [`RoamError::NoRoute`]: crate::RoamError::NoRoute
    #[must_use]
    pub fn reach(&self, issuer: &PartyId) -> Option<Reach> {
        if let Some(direct) = self
            .partners
            .iter()
            .find(|p| p.has_role(Role::Emsp) && p.issues_for(issuer))
        {
            return Some(Reach::Direct(direct.party.clone()));
        }

        self.partners
            .iter()
            .find(|p| p.has_role(Role::Hub))
            .map(|hub| Reach::Hub {
                hub: hub.party.clone(),
                issuer: issuer.clone(),
            })
    }

    /// Whether a party is this node itself.
    #[must_use]
    pub fn is_me(&self, party: &PartyId) -> bool {
        &self.me == party
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(code: &str, id: &str) -> PartyId {
        PartyId::new(code, id).expect("a valid party")
    }

    #[test]
    fn a_direct_peer_beats_a_hub() {
        let registry = PartnerRegistry::new(party("DE", "CPO"))
            .with(Partner::hub(party("DE", "HUB")))
            .with(Partner::emsp(party("DE", "ABC")));

        assert_eq!(
            registry.reach(&party("DE", "ABC")),
            Some(Reach::Direct(party("DE", "ABC"))),
            "a hub sees the record and decides the recipient; a direct peer is \
             strictly less to give up"
        );
    }

    #[test]
    fn a_hub_carries_what_no_peer_claims_and_the_issuer_survives() {
        let registry = PartnerRegistry::new(party("DE", "CPO"))
            .with(Partner::hub(party("DE", "HUB")))
            .with(Partner::emsp(party("DE", "ABC")));

        // A provider this node does not peer with directly.
        let reach = registry.reach(&party("NL", "TNM")).unwrap();
        assert_eq!(
            reach,
            Reach::Hub {
                hub: party("DE", "HUB"),
                issuer: party("NL", "TNM"),
            },
            "the CPO still has to answer `who settled this` even where the hub chose"
        );
        assert_eq!(reach.recipient(), &party("DE", "HUB"));
    }

    #[test]
    fn a_partner_that_issues_under_another_namespace_says_so() {
        // The acquisition case, which OCPI explicitly warns about: the id's
        // prefix and the peering party are not the same fact.
        let registry = PartnerRegistry::new(party("DE", "CPO"))
            .with(Partner::emsp(party("DE", "NEW")).issuing(party("DE", "OLD")));

        assert_eq!(
            registry.reach(&party("DE", "OLD")),
            Some(Reach::Direct(party("DE", "NEW")))
        );
        assert_eq!(
            registry.reach(&party("DE", "NEW")),
            None,
            "an explicit issuer list replaces the default rather than adding to it: \
             a partner that has told us which namespaces it holds has told us all of them"
        );
    }

    #[test]
    fn nothing_routes_where_there_is_no_peer_and_no_hub() {
        let registry = PartnerRegistry::new(party("DE", "CPO"));
        assert_eq!(registry.reach(&party("DE", "ABC")), None);
    }

    #[test]
    fn a_cpo_is_not_somewhere_to_send_a_cdr() {
        let mut cpo = Partner::emsp(party("DE", "ABC"));
        cpo.roles = vec![Role::Cpo];
        let registry = PartnerRegistry::new(party("DE", "CPO")).with(cpo);

        assert_eq!(
            registry.reach(&party("DE", "ABC")),
            None,
            "a party that operates points does not hold the driver's contract"
        );
    }

    #[test]
    fn self_roaming_is_a_party_this_node_recognises_as_itself() {
        let registry = PartnerRegistry::new(party("DE", "CPO"));
        assert!(registry.is_me(&party("DE", "CPO")));
        assert!(!registry.is_me(&party("DE", "ABC")));
    }
}
