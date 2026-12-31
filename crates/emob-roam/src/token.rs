//! The token OCPI requires and a canonical session does not hold.
//!
//! OCPI's `cdr_token.uid` is "the unique ID by which this Token can be identified", for an RFID
//! card the UID of its chip. [`emob_session::Authorization`] stores only a keyed hash, a
//! [`TokenRef`](emob_session::TokenRef), because a UID identifies a person's card for life. The
//! token store, `empd`, holds the mapping and passes a [`RoamingToken`] to the crossing, so the
//! UID appears only on the records that leave.
//!
//! [`RoamingToken::new`] verifies the contract id's check digit. `ocpi-kit` parses it without
//! verifying, so that a malformed id still decodes. An id with a wrong character would route
//! the session to somebody else's contract.

use emob_core::{ContractId, Emaid, PartyId};

use crate::error::RoamError;

/// What kind of credential the driver presented `[OCPI 2.3.0 §mod_tokens_tokentype_enum]`.
/// [`AuthPath`](emob_session::AuthPath) says *how the session was authorised*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TokenType {
    /// A one-time id generated for a driver with no contract.
    AdHocUser,
    /// An app user's id.
    AppUser,
    /// An EMAID, presented over ISO 15118.
    Emaid,
    /// An RFID card.
    Rfid,
    /// Something else.
    Other,
}

impl TokenType {
    /// The wire spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AdHocUser => "AD_HOC_USER",
            Self::AppUser => "APP_USER",
            Self::Emaid => "EMAID",
            Self::Rfid => "RFID",
            Self::Other => "OTHER",
        }
    }
}

impl From<TokenType> for ocpi_kit::v2_3_0::tokens::TokenType {
    fn from(value: TokenType) -> Self {
        match value {
            TokenType::AdHocUser => Self::AdHocUser,
            TokenType::AppUser => Self::AppUser,
            TokenType::Emaid => Self::Emaid,
            TokenType::Rfid => Self::Rfid,
            TokenType::Other => Self::Other,
        }
    }
}

/// The token a CDR names on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoamingToken {
    /// The party that issued the token — the eMSP, not the operator.
    pub issuer: PartyId,
    /// The token's own unique id.
    pub uid: String,
    /// What was presented.
    pub token_type: TokenType,
    /// The contract the session bills against.
    pub contract_id: ContractId,
}

impl RoamingToken {
    /// Present a token for a crossing, verifying the contract id that routes the money.
    ///
    /// An id is checked when its length and characters match a known grammar: 11 or 12 characters
    /// for DIN SPEC 91286, 14 or 15 for ISO 15118-1 or eMI3. Any other id is accepted, because an
    /// eMSP may use its own scheme. A provider's own id that looks like a DIN id is checked as one
    /// and can be refused. [`Self::canonical_contract`] returns `None` for an id nothing checked.
    ///
    /// # Errors
    ///
    /// [`RoamError::ContractCheckDigit`] when the check digit is not the one the grammar computes.
    pub fn new(
        issuer: PartyId,
        uid: impl Into<String>,
        token_type: TokenType,
        contract_id: ContractId,
    ) -> Result<Self, RoamError> {
        if let Err(emob_core::IdError::BadCheckDigit { .. }) = Emaid::parse(contract_id.as_str()) {
            return Err(RoamError::ContractCheckDigit {
                id: contract_id.as_str().to_owned(),
            });
        }
        Ok(Self {
            issuer,
            uid: uid.into(),
            token_type,
            contract_id,
        })
    }

    /// The contract in its canonical form, when it is in a known grammar.
    ///
    /// `NL-TNM-012204-5` on a German card and `NL-TNM-C00122045-K` in an ISO certificate are the
    /// same contract. `None` for a provider's own scheme means *not comparable*, not *no match*.
    #[must_use]
    pub fn canonical_contract(&self) -> Option<String> {
        Emaid::parse(self.contract_id.as_str())
            .ok()
            .map(|id| id.canonical())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(code: &str, id: &str) -> PartyId {
        PartyId::new(code, id).expect("a valid party")
    }

    fn contract(text: &str) -> ContractId {
        text.parse().expect("a valid contract id")
    }

    #[test]
    fn a_transcribed_contract_id_does_not_leave() {
        // `NL-TNM-000122045-U` is the ISO 15118-1 reference vector.
        let err = RoamingToken::new(
            party("NL", "TNM"),
            "045F2C",
            TokenType::Rfid,
            contract("NL-TNM-000122045-X"),
        )
        .unwrap_err();
        assert!(matches!(err, RoamError::ContractCheckDigit { .. }));
    }

    #[test]
    fn the_reference_vector_crosses() {
        let token = RoamingToken::new(
            party("NL", "TNM"),
            "045F2C",
            TokenType::Rfid,
            contract("NL-TNM-000122045-U"),
        )
        .unwrap();
        assert_eq!(token.canonical_contract().unwrap(), "NLTNM000122045U");
    }

    #[test]
    fn a_providers_own_scheme_is_not_comparable_rather_than_invalid() {
        // Refusing this would make this crate the reason an ordinary partner
        // cannot be settled with. Seventeen characters is no grammar's shape.
        let token = RoamingToken::new(
            party("DE", "XYZ"),
            "u-9931",
            TokenType::AppUser,
            contract("acct-9931-2026-fleet"),
        )
        .expect("a scheme whose shape matches no grammar is not an invalid one");
        assert_eq!(
            token.canonical_contract(),
            None,
            "nothing checked it, and a caller has to be able to find that out"
        );
    }

    #[test]
    fn a_scheme_that_borrows_a_grammars_shape_is_checked_as_that_grammar() {
        // `ACCT99312026` has the form of a DIN EVCOID with its check digit. Accepting it unchecked
        // would also accept a DIN card with one wrong character.
        let err = RoamingToken::new(
            party("DE", "XYZ"),
            "u-9931",
            TokenType::AppUser,
            contract("ACCT99312026"),
        )
        .unwrap_err();
        assert!(matches!(err, RoamError::ContractCheckDigit { .. }), "{err}");

        // Written `acct-9931-2026`, its hyphens sit inside sections, so it is
        // the partner's own scheme and nothing claims to check it.
        let own = RoamingToken::new(
            party("DE", "XYZ"),
            "u-9931",
            TokenType::AppUser,
            contract("acct-9931-2026"),
        )
        .expect("separators inside a section are not an eMAID's");
        assert_eq!(own.canonical_contract(), None);
    }

    #[test]
    fn two_spellings_of_one_contract_canonicalise_together() {
        // A German card and an ISO certificate, one driver. A partner keying a
        // whitelist on the text will not think so.
        let din = RoamingToken::new(
            party("NL", "TNM"),
            "a",
            TokenType::Rfid,
            contract("NL-TNM-012204-5"),
        )
        .unwrap();
        let emi3 = RoamingToken::new(
            party("NL", "TNM"),
            "b",
            TokenType::Emaid,
            contract("NL-TNM-C00122045-K"),
        )
        .unwrap();

        assert_ne!(din.contract_id, emi3.contract_id);
        assert_ne!(
            din.canonical_contract(),
            emi3.canonical_contract(),
            "the two grammars canonicalise within themselves; converting between them \
             is `Emaid::to_emi3` and is deliberately explicit"
        );
    }
}
