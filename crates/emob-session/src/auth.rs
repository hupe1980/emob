//! How a charging session was authorised.
//!
//! A publicly accessible point must offer at least one path without a contract
//! `[AFIR Art. 5(1)]`. The signed record states how strongly the user was
//! identified `[OCMF Tab. 11]`; [`AuthPath::strongest_plausible_level`] lets
//! the CDR layer refuse a record that claims more than its path can support. A
//! record that claims less is accepted, because a station may omit its
//! identification section.

use emob_core::{ContractId, Emaid, IdentificationStrength};

/// The mechanism that authorised a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum AuthPath {
    /// The station's own local authorisation list or cache decided.
    LocalList,
    /// An `Authorize` went to the e-mobility provider, directly or through a
    /// roaming hub, and came back affirmative.
    Roaming,
    /// No contract: a payment card at the point, or a web or QR flow.
    AdHoc,
    /// ISO 15118 Plug & Charge: the vehicle presented a contract certificate.
    PlugAndCharge,
    /// The vehicle was recognised by its MAC address, which is neither
    /// standardised nor authenticated. Kept apart from [`Self::PlugAndCharge`].
    AutoCharge,
    /// A backend command (`RemoteStartTransaction`, `StartSession`) began it.
    RemoteCommand,
}

impl AuthPath {
    /// Whether this path works without a contract `[AFIR Art. 5(1)]`.
    #[must_use]
    pub const fn is_contract_free(self) -> bool {
        matches!(self, Self::AdHoc)
    }

    /// Whether the driver was identified cryptographically.
    #[must_use]
    pub const fn is_cryptographic(self) -> bool {
        matches!(self, Self::PlugAndCharge)
    }

    /// The strongest OCMF identification level this path can support.
    ///
    /// A ceiling, not an expectation: a station may under-report. It follows
    /// from which identifications a mechanism can carry `[OCMF Tab. 13]`
    /// `[OCMF Tab. 14]`, not from who decided.
    #[must_use]
    #[allow(
        clippy::match_same_arms,
        reason = "the arms coincide today and hold for different reasons, and each reason \
                  is a different row of OCMF Tables 13–16 that a reviewer has to check; \
                  merging them would delete the argument and make the next change silent"
    )]
    pub const fn strongest_plausible_level(self) -> IdentificationStrength {
        match self {
            // A contract certificate verified by the station: `ISO15118_PNC`
            // `[OCMF Tab. 15]`.
            Self::PlugAndCharge => IdentificationStrength::Secure,
            // An RFID card read locally: `RFID_PLAIN` up to `RFID_PSK`
            // `[OCMF Tab. 13]`.
            Self::LocalList => IdentificationStrength::Secure,
            // At most `OCPP_CERTIFIED` `[OCMF Tab. 14]`: a backend certificate
            // confirms the user mapping, but no secure feature of the signature
            // component.
            Self::Roaming | Self::RemoteCommand => IdentificationStrength::Certified,
            // A payment instrument or a web flow: there is no contract to
            // certify.
            Self::AdHoc => IdentificationStrength::Trusted,
            // A MAC address, unauthenticated.
            Self::AutoCharge => IdentificationStrength::Hearsay,
        }
    }
}

impl core::fmt::Display for AuthPath {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::LocalList => "local authorisation list",
            Self::Roaming => "roaming authorisation",
            Self::AdHoc => "ad-hoc",
            Self::PlugAndCharge => "Plug & Charge",
            Self::AutoCharge => "AutoCharge",
            Self::RemoteCommand => "remote command",
        })
    }
}

/// Who the session is for.
///
/// An enum and not an `Option<ContractId>`: "no contract" and "contract not
/// recorded" are different facts, and only the first may be billed ad hoc.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Subject {
    /// A contract at an e-mobility provider.
    Contract {
        /// The provider-side contract.
        id: ContractId,
        /// The contract identifier the vehicle or token presented, when there
        /// is one.
        emaid: Option<Emaid>,
    },
    /// A driver with no contract, paying at the point.
    AdHoc,
}

impl Subject {
    /// The contract, if there is one.
    #[must_use]
    pub const fn contract_id(&self) -> Option<&ContractId> {
        match self {
            Self::Contract { id, .. } => Some(id),
            Self::AdHoc => None,
        }
    }
}

/// The complete authorisation of a session.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Authorization {
    /// Which mechanism.
    pub path: AuthPath,
    /// Who for.
    pub subject: Subject,
    /// A keyed hash of the token that was presented, never the RFID UID or the
    /// eMAID itself: either would allow a movement profile of the person.
    pub token_ref: Option<TokenRef>,
    /// The provider's authorisation reference, for a roaming session.
    pub authorization_reference: Option<String>,
}

impl Authorization {
    /// An ad-hoc authorisation: no contract, by construction.
    #[must_use]
    pub const fn ad_hoc() -> Self {
        Self {
            path: AuthPath::AdHoc,
            subject: Subject::AdHoc,
            token_ref: None,
            authorization_reference: None,
        }
    }

    /// A Plug & Charge authorisation from a verified contract certificate.
    ///
    /// `emaid` must be the one `emob_pnc::verify_contract` read from the
    /// certificate `[V2G2-108]`; `contract` is what it maps to in the caller's
    /// books. [`Self::token_ref`] stays empty, because the digest needs a key
    /// this crate does not have.
    #[must_use]
    pub const fn plug_and_charge(id: ContractId, emaid: Emaid) -> Self {
        Self {
            path: AuthPath::PlugAndCharge,
            subject: Subject::Contract {
                id,
                emaid: Some(emaid),
            },
            token_ref: None,
            authorization_reference: None,
        }
    }

    /// Whether this session may be billed at an ad-hoc tariff: the path is ad
    /// hoc and there is no contract.
    #[must_use]
    pub fn is_ad_hoc(&self) -> bool {
        self.path.is_contract_free() && matches!(self.subject, Subject::AdHoc)
    }
}

/// An opaque reference to a token, safe to store.
///
/// The caller hashes the token with a key the platform holds. The type refuses
/// anything that is not a digest, so a raw UID cannot be stored by mistake.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct TokenRef(String);

/// Reads through [`TokenRef::new`], so a stored or received raw UID is refused.
#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for TokenRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let raw = <std::borrow::Cow<'_, str> as serde::Deserialize>::deserialize(deserializer)?;
        Self::new(raw.into_owned()).map_err(D::Error::custom)
    }
}

impl TokenRef {
    /// The length of a reference: 64 lowercase hex characters, a 256-bit
    /// digest.
    pub const HEX_LEN: usize = 64;

    /// Wrap a keyed digest.
    ///
    /// # Errors
    ///
    /// [`AuthError::NotADigest`] unless the value is exactly 64 lowercase hex
    /// characters. RFID UIDs and eMAIDs are shorter.
    pub fn new(digest_hex: impl Into<String>) -> Result<Self, AuthError> {
        let value = digest_hex.into();
        if value.len() != Self::HEX_LEN
            || !value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(AuthError::NotADigest { len: value.len() });
        }
        Ok(Self(value))
    }

    /// The digest as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What can be wrong with an authorisation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AuthError {
    /// The value is not a 256-bit hex digest; it may be a raw token.
    #[error(
        "a token reference is {} lowercase hex characters (a keyed digest), got {len}; never store a raw UID or eMAID",
        TokenRef::HEX_LEN
    )]
    NotADigest {
        /// The length that was offered.
        len: usize,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "serde")]
    #[test]
    fn a_raw_uid_cannot_arrive_as_a_token_reference() {
        // A raw UID is refused on reading, too.
        assert!(serde_json::from_str::<TokenRef>("\"04A1B2C3D4E5F6\"").is_err());
        assert!(serde_json::from_str::<TokenRef>("\"DE-8AA-CA2E4XY9-4\"").is_err());
        let digest = "a".repeat(TokenRef::HEX_LEN);
        assert_eq!(
            serde_json::from_str::<TokenRef>(&format!("\"{digest}\""))
                .unwrap()
                .as_str(),
            digest
        );
    }

    #[test]
    fn only_ad_hoc_is_contract_free() {
        assert!(AuthPath::AdHoc.is_contract_free());
        for path in [
            AuthPath::LocalList,
            AuthPath::Roaming,
            AuthPath::PlugAndCharge,
            AuthPath::AutoCharge,
            AuthPath::RemoteCommand,
        ] {
            assert!(!path.is_contract_free());
        }
    }

    #[test]
    fn autocharge_is_not_plug_and_charge() {
        assert!(AuthPath::PlugAndCharge.is_cryptographic());
        assert!(!AuthPath::AutoCharge.is_cryptographic());
        assert!(
            AuthPath::AutoCharge.strongest_plausible_level() < IdentificationStrength::Trusted,
            "a MAC address is hearsay"
        );
    }

    #[test]
    fn the_ceiling_is_read_off_the_identification_tables_not_off_the_decision() {
        // `RFID_PSK` `[OCMF Tab. 13]` is a secured card and an example of
        // `SECURE` `[OCMF Tab. 11]`.
        assert_eq!(
            AuthPath::LocalList.strongest_plausible_level(),
            IdentificationStrength::Secure
        );

        // `OCPP_CERTIFIED` `[OCMF Tab. 14]` is `CERTIFIED`, not `SECURE`.
        for path in [AuthPath::Roaming, AuthPath::RemoteCommand] {
            assert_eq!(
                path.strongest_plausible_level(),
                IdentificationStrength::Certified,
                "{path}"
            );
        }

        // No contract was presented, so nothing can be certified.
        assert_eq!(
            AuthPath::AdHoc.strongest_plausible_level(),
            IdentificationStrength::Trusted
        );
        assert_eq!(
            AuthPath::AutoCharge.strongest_plausible_level(),
            IdentificationStrength::Hearsay
        );
    }

    #[test]
    fn paths_and_strengths_render_as_prose() {
        assert_eq!(AuthPath::AdHoc.to_string(), "ad-hoc");
        assert_eq!(AuthPath::PlugAndCharge.to_string(), "Plug & Charge");
    }

    #[test]
    fn an_ad_hoc_session_needs_both_halves() {
        let ad_hoc = Authorization::ad_hoc();
        assert!(ad_hoc.is_ad_hoc());

        // The ad-hoc path with a contract behind it is a contract session.
        let mixed = Authorization {
            path: AuthPath::AdHoc,
            subject: Subject::Contract {
                id: "c-1".parse().unwrap(),
                emaid: None,
            },
            token_ref: None,
            authorization_reference: None,
        };
        assert!(!mixed.is_ad_hoc());
    }

    #[test]
    fn a_token_ref_refuses_a_raw_identifier() {
        // An RFID UID.
        assert!(TokenRef::new("1F2D3A4F5506C7").is_err());
        // An eMAID.
        assert!(TokenRef::new("NLTNM000122045U").is_err());
        assert!(TokenRef::new("").is_err());
        assert!(
            TokenRef::new("A".repeat(64)).is_err(),
            "uppercase is not the canonical form"
        );

        let digest = "a".repeat(64);
        assert_eq!(TokenRef::new(digest.clone()).unwrap().as_str(), digest);
    }

    #[test]
    fn the_refusal_says_what_to_do_instead() {
        let err = TokenRef::new("1F2D3A4F5506C7").unwrap_err();
        assert!(err.to_string().contains("never store a raw UID"));
    }
}
