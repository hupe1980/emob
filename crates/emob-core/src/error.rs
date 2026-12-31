//! The errors the domain model can produce.
//!
//! Every variant names what was wrong and, where it is not obvious, the right shape. An
//! identifier error names the section and the position, never the identifier: an eMAID
//! names a person's contract.

use core::fmt;

/// An identifier that does not fit the grammar it claims.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    /// The value was blank.
    #[error("{kind} must not be empty")]
    Empty {
        /// Which identifier kind was being parsed.
        kind: &'static str,
    },

    /// The value is shorter than the grammar's minimum.
    #[error("{kind} must be at least {min} characters")]
    TooShort {
        /// Which identifier kind was being parsed.
        kind: &'static str,
        /// The grammar's minimum length.
        min: usize,
    },

    /// The first two characters are not an ISO 3166-1 alpha-2 country code.
    #[error("the first two characters must be an ISO 3166-1 alpha-2 country code")]
    BadCountry,

    /// The operator/party section is not three alphanumerics.
    #[error("the operator id must be three alphanumeric characters")]
    BadOperator,

    /// The provider section of a contract id is not three alphanumerics.
    #[error("the provider id must be three alphanumeric characters")]
    BadProvider,

    /// A separator stands where the grammar has none. A contract id separates only at its
    /// section boundaries: after the country, after the provider, and before a check
    /// digit. An EVSE id allows one `*` after the country, one after the operator, and
    /// any inside the outlet [ISO 15118-2 Annex H]; `N*LTNM*E1` is not one.
    #[error("not an {kind}: the separator at position {position} stands where none may")]
    BadSeparator {
        /// Which identifier kind was being parsed.
        kind: &'static str,
        /// The separator's zero-based position, in characters.
        position: usize,
    },

    /// A contract id uses two kinds of separator, or separates some section
    /// boundaries but not all [ISO 15118-2 Annex H].
    #[error("an eMAID has the same separator at every section boundary, or none")]
    SeparatorLayout,

    /// The instance section of a contract id contains something else.
    #[error("the contract instance must be alphanumeric")]
    BadInstance,

    /// The power-outlet section is longer than 30 characters as written, or
    /// holds something other than letters, digits and `*`.
    #[error("the power outlet id is at most 30 characters as written: letters, digits and '*'")]
    BadOutlet,

    /// The power-outlet section, after the `E`, has no letter or digit:
    /// `NL*TNM*E` or `DEAB7E***` names no outlet.
    #[error("the power outlet id after the 'E' has no letter or digit")]
    EmptyOutlet,

    /// The `E` that marks an EVSE id is missing.
    #[error("not an EVSE id: the outlet section must start with 'E' (a contract id has no 'E')")]
    NotAnEvse,

    /// A contract id fits none of the three grammars' lengths.
    #[error(
        "a contract id is 11 or 12 characters (DIN SPEC 91286) or 14 or 15 (ISO 15118-1 / EMI3), got {len}"
    )]
    BadContractLength {
        /// The length that was actually seen.
        len: usize,
    },

    /// The check digit does not match the one the grammar computes: a transcription
    /// error, which would route the session to another contract.
    #[error(
        "the {grammar} check digit is {computed}, not {given}: this contract id has a transcription error and would bill the wrong contract"
    )]
    BadCheckDigit {
        /// Which grammar's algorithm was applied.
        grammar: &'static str,
        /// What the identifier claimed.
        given: char,
        /// What the algorithm says it should be.
        computed: char,
    },

    /// The identifier parsed as a different grammar than the caller required.
    #[error("expected a {expected} contract id, got a {found} one")]
    WrongContractGrammar {
        /// The grammar the caller asked for.
        expected: &'static str,
        /// The grammar the identifier actually fits.
        found: &'static str,
    },

    /// An ISO/EMI3 contract id carries no DIN SPEC 91286 identifier inside it.
    #[error(
        "this contract id carries no DIN SPEC 91286 identifier: only an EMI3 instance beginning 'C0' does, and inventing one would mint a contract nobody issued"
    )]
    NotConvertibleToDin,
}

/// A quantity that cannot mean what it claims.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum QuantityError {
    /// Energy that is billed must not be negative; direction is a separate
    /// field, so a negative magnitude is a sign error rather than an export.
    #[error("{what} must not be negative, got {value}")]
    Negative {
        /// Which quantity.
        what: &'static str,
        /// The value that was rejected.
        value: String,
    },

    /// Two money amounts in different currencies were combined.
    #[error("cannot combine {left} with {right}: different currencies")]
    CurrencyMismatch {
        /// The left-hand currency.
        left: String,
        /// The right-hand currency.
        right: String,
    },

    /// A magnitude no meter states, or two figures whose sum or difference no decimal
    /// holds.
    ///
    /// `Decimal` panics on overflow, and every quantity here is multiplied later, so a
    /// peer's value near `Decimal::MAX` is refused on arrival.
    #[error(
        "{what} is past what this workspace carries ({limit}), got {value}: a figure that cannot \
         be multiplied or added is not one anything here can bill"
    )]
    Unbillable {
        /// Which quantity.
        what: &'static str,
        /// The value that was rejected.
        value: String,
        /// The bound it passed.
        limit: String,
    },

    /// A currency code that is not three letters.
    #[error("a currency code is three letters (ISO 4217), got {0:?}")]
    BadCurrency(String),
}

/// A convenient result alias for this crate.
pub type Result<T, E = CoreError> = core::result::Result<T, E>;

/// Anything `emob-core` can refuse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CoreError {
    /// An identifier failed to parse.
    #[error(transparent)]
    Id(#[from] IdError),

    /// A quantity was inconsistent.
    #[error(transparent)]
    Quantity(#[from] QuantityError),

    /// A vehicle-communication generation this side does not recognise.
    ///
    /// A bare `iso15118` is refused: `[DATEX-II-Profil Tab. A.130]` defines that literal
    /// as -20 and has none for -2, and guessing could claim the duty of
    /// `[DA-656 Anh. 2.1.2]` for firmware that does not meet it.
    #[error(
        "{given} is not a vehicle-communication generation this side names: din70121, \
         iso15118-2 or iso15118-20, each saying which generation it means"
    )]
    UnknownV2gProtocol {
        /// What arrived.
        given: String,
    },
}

impl fmt::Display for crate::ids::Spelling {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Separated => f.write_str("separated"),
            Self::Packed => f.write_str("packed"),
        }
    }
}
