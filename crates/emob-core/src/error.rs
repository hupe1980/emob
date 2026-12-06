//! The errors the domain model can produce.
//!
//! Every variant names the value that was wrong and, where it is not obvious,
//! what the right shape would have been. A message that says only "invalid" is
//! a support ticket; a message that says which section of which grammar failed
//! is a fix.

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

    /// A separated contract id does not put its separators at the section
    /// boundaries: after the country, after the provider, and before a check
    /// digit. `loyalty-9931` is a word with a hyphen, not an eMAID.
    #[error(
        "a separated contract id puts its separators between country, provider, instance and check digit, \
         and {raw:?} does not"
    )]
    BadSeparators {
        /// The id as given.
        raw: String,
    },

    /// The instance section of a contract id contains something else.
    #[error("the contract instance must be alphanumeric")]
    BadInstance,

    /// The power-outlet section is empty, too long, or has illegal characters.
    #[error(
        "the power outlet id must be 1 to 30 alphanumeric characters once its optional '*' separators are removed"
    )]
    BadOutlet,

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

    /// The check digit does not match the one the grammar computes.
    ///
    /// The digit exists to catch exactly this: a character read wrong, a digit
    /// lost in a form, a column shifted in an export. An identifier that has
    /// lost one still parses and still routes — to somebody else's contract.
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
        "the instance {instance:?} carries no DIN SPEC 91286 identifier: only an EMI3 instance beginning 'C0' does, and inventing one would mint a contract nobody issued"
    )]
    NotConvertibleToDin {
        /// The instance section that was offered.
        instance: String,
    },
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

    /// A magnitude no meter states and no arithmetic here survives, or two
    /// figures whose sum or difference no decimal holds.
    ///
    /// `Decimal` **panics** on overflow rather than saturating, and every
    /// quantity in this workspace is multiplied — by a price, by 1000 to reach
    /// watt-hours, by a VAT factor. A value near `Decimal::MAX` therefore does
    /// not produce a wrong invoice, it takes the process down, and it arrives
    /// from a peer's charge detail record (D305).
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
    /// A bare `iso15118` lands here, and deliberately.
    /// `[DATEX-II-Profil Tab. A.130]` defines that literal as **-20** and has
    /// no literal for -2 at all, so a reader takes it for whichever generation
    /// they had in mind. Guessing is how a point ends up claiming a duty from
    /// 01.01.2027 `[DA-656 Anh. 2.1.2]` that its firmware does not meet.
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
