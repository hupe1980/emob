//! The identifiers of the e-mobility market.
//!
//! Each identifier accepts more than one written form. An `EvseId` may be
//! `DE*AB7*E840*6487` or `DEAB7E8406487`; an [`Emaid`] may follow ISO 15118
//! (`NL-TNM-000122045-U`), EMI3 (`NL-TNM-C00122045-K`) or DIN SPEC 91286
//! (`NL-TNM-012204-5`).
//!
//! 1. **Equality is canonical.** The separated and packed spellings of one charge point
//!    compare equal and hash the same.
//! 2. **`Display` returns the text that arrived, byte for byte.** Do not normalise on
//!    ingest: Hubject compares an identifier with the TLS client certificate as text and
//!    answers a mismatch with `017 Unauthorized Access`.
//!
//! [`canonical`](EvseId::canonical) is the normalised form.
//!
//! [`Emaid`] verifies the check digit it was given and computes a missing one.
//!
//! `ocpi-kit` and `oicp-kit` have their own `EvseId`; the adapters at the edge convert to
//! and from these types.

use core::fmt;
use core::str::FromStr;

use crate::error::IdError;

/// How an identifier was spelled on the wire it arrived on.
///
/// Kept so [`fmt::Display`] can reproduce the input. Not part of equality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Spelling {
    /// Separators present, e.g. `DE*AB7*E840*6487` or `NL-TNM-000122045-U`.
    Separated,
    /// No separators, e.g. `DEAB7E8406487`.
    Packed,
}

/// Uppercase-and-strip helper shared by the identifier parsers.
fn canonicalise(raw: &str, separators: &[char]) -> String {
    raw.chars()
        .filter(|c| !separators.contains(c))
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// What a party does on an OCPI wire `[OCPI 2.3.0 §credentials]`.
///
/// `emob-roam` routes records by it, and `emob-service` decides by it which modules a
/// peer may call. It does not say whose records a peer may reach:
/// `emob_service::Principal` keeps that apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
#[non_exhaustive]
pub enum Role {
    /// Charge Point Operator. Operates points and sends CDRs.
    Cpo,
    /// e-Mobility Service Provider. Holds driver contracts, receives CDRs and
    /// pays against them.
    Emsp,
    /// A hub, which routes for others.
    Hub,
    /// National Access Point — the authority a country publishes through, and
    /// a party a German CPO genuinely peers with `[AFIR Art. 20(2)]`.
    Nap,
    /// Navigation Service Provider.
    Nsp,
    /// Smart Charging Service Provider.
    Scsp,
    /// Something the enumeration does not name.
    Other,
}

impl Role {
    /// The spelling OCPI uses on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cpo => "CPO",
            Self::Emsp => "EMSP",
            Self::Hub => "HUB",
            Self::Nap => "NAP",
            Self::Nsp => "NSP",
            Self::Scsp => "SCSP",
            Self::Other => "OTHER",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ── EvseId ──────────────────────────────────────────────────────────────────

/// An EVSE identifier: country, operator, and the charge point within it.
///
/// Grammar (ISO 15118-1 / eMI3, used by OICP and OCPI):
///
/// ```text
/// <country: 2 alpha> <operator: 3 alnum> "E" <power outlet: 1..=30 alnum or *>
/// ```
///
/// The separated form writes `*` between country, operator and outlet. The `E` is part of
/// the grammar: an id whose outlet does not start with it is refused, and is probably an
/// [`EvcoId`].
///
/// ```
/// use emob_core::ids::EvseId;
///
/// let separated: EvseId = "DE*AB7*E840*6487".parse()?;
/// let packed: EvseId = "DEAB7E8406487".parse()?;
///
/// assert_eq!(separated, packed);                       // the same charge point…
/// assert_eq!(separated.to_string(), "DE*AB7*E840*6487"); // …each written back as it arrived
/// assert_eq!(packed.to_string(), "DEAB7E8406487");
/// assert_eq!(separated.canonical(), packed.canonical());
/// assert_eq!(separated.operator_id(), "AB7");          // Hubject's own routing rule, for free
/// # Ok::<(), emob_core::error::IdError>(())
/// ```
#[derive(Debug, Clone, Eq)]
pub struct EvseId {
    /// Exactly as it arrived.
    raw: String,
    /// Uppercased, separators removed.
    canonical: String,
    spelling: Spelling,
}

impl EvseId {
    /// Parse an EVSE id in either spelling [ISO 15118-2 Annex H].
    ///
    /// # Errors
    ///
    /// [`IdError::BadSeparator`] with its position for a `*` inside the
    /// country or operator, or a second one before the `E`;
    /// [`IdError::BadCountry`], [`IdError::BadOperator`], [`IdError::NotAnEvse`]
    /// or [`IdError::BadOutlet`] for a malformed section;
    /// [`IdError::EmptyOutlet`] when nothing but `*` follows the `E`;
    /// [`IdError::TooShort`] when the id ends before the `E`.
    pub fn parse(raw: &str) -> Result<Self, IdError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(IdError::Empty { kind: "EvseId" });
        }
        let spelling = if trimmed.contains('*') {
            Spelling::Separated
        } else {
            Spelling::Packed
        };
        // [ISO 15118-2 Annex H]: `[A-Za-z]{2}\*?[A-Za-z0-9]{3}\*?E[A-Za-z0-9*]{1,30}`,
        // read on the spelling as it arrived. A `*` anywhere else is refused, not
        // stripped. ocpi-kit and oicp-kit read the same grammar.
        //
        // `-` is not a separator here, unlike in a contract id: dropping it would make
        // `DE-AB7-E840` equal to a real charge point.
        let bytes = trimmed.as_bytes();
        let misplaced = |at: usize| IdError::BadSeparator {
            kind: "EvseId",
            position: position(trimmed, at),
        };
        let short = IdError::TooShort {
            kind: "EvseId",
            min: 7,
        };
        let mut at = 0;
        for (len, valid, wrong) in [
            (
                2,
                u8::is_ascii_alphabetic as fn(&u8) -> bool,
                IdError::BadCountry,
            ),
            (3, u8::is_ascii_alphanumeric, IdError::BadOperator),
        ] {
            let section = bytes.get(at..at + len).ok_or_else(|| short.clone())?;
            if let Some(star) = section.iter().position(|c| *c == b'*') {
                return Err(misplaced(at + star));
            }
            if !section.iter().all(valid) {
                return Err(wrong);
            }
            at += len;
            if bytes.get(at) == Some(&b'*') {
                at += 1;
            }
        }
        match bytes.get(at) {
            None => return Err(short),
            Some(b'*') => return Err(misplaced(at)),
            Some(b'E' | b'e') => at += 1,
            Some(_) => return Err(IdError::NotAnEvse),
        }
        let outlet = &bytes[at..];
        if outlet.len() > 30
            || !outlet
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || *c == b'*')
        {
            return Err(IdError::BadOutlet);
        }
        // Empty, or separators only: a `*` carries no meaning, so no outlet is named.
        if outlet.iter().all(|c| *c == b'*') {
            return Err(IdError::EmptyOutlet);
        }
        let canonical = canonicalise(trimmed, &['*']);

        Ok(Self {
            raw: trimmed.to_owned(),
            canonical,
            spelling,
        })
    }

    /// The normalised form: uppercase, structural separators removed.
    #[must_use]
    pub fn canonical(&self) -> &str {
        &self.canonical
    }

    /// The ISO 3166-1 alpha-2 country code.
    #[must_use]
    pub fn country_code(&self) -> &str {
        &self.canonical[..2]
    }

    /// The operator identifier — what a hub routes on.
    #[must_use]
    pub fn operator_id(&self) -> &str {
        &self.canonical[2..5]
    }

    /// The power-outlet section, without its `E` prefix.
    #[must_use]
    pub fn power_outlet_id(&self) -> &str {
        &self.canonical[6..]
    }

    /// How this id was spelled where it came from.
    #[must_use]
    pub fn spelling(&self) -> Spelling {
        self.spelling
    }
}

impl PartialEq for EvseId {
    fn eq(&self, other: &Self) -> bool {
        self.canonical == other.canonical
    }
}

impl core::hash::Hash for EvseId {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.canonical.hash(state);
    }
}

impl PartialOrd for EvseId {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for EvseId {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.canonical.cmp(&other.canonical)
    }
}

impl fmt::Display for EvseId {
    /// The text that arrived, byte for byte.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for EvseId {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

// ── Emaid / EvcoId ──────────────────────────────────────────────────────────

/// Which grammar a contract identifier was written in.
///
/// | Grammar | Instance | Packed length | Example |
/// |---|---|---|---|
/// | [`Din91286`](ContractGrammar::Din91286) | 6 alphanumerics | 11, or 12 with the check digit | `NL-TNM-012204-5` |
/// | [`Iso15118`](ContractGrammar::Iso15118) | 9 alphanumerics | 14, or 15 with the check digit | `NL-TNM-000122045-U` |
/// | [`Emi3`](ContractGrammar::Emi3) | `C` + 8 alphanumerics | 14, or 15 with the check digit | `NL-TNM-C00122045-K` |
///
/// EMI3 is ISO's instance section with a leading `C`; only an EMI3 id converts to DIN.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum ContractGrammar {
    /// DIN SPEC 91286 — the EVCOID a German RFID card carries.
    Din91286,
    /// ISO 15118-1 — the EMAID a contract certificate carries.
    Iso15118,
    /// EMI3 — ISO's shape with a `C`-marked instance, which is what a DIN
    /// identifier becomes when it is lifted into the ISO world.
    Emi3,
}

impl ContractGrammar {
    /// How many characters the instance section has.
    #[must_use]
    pub const fn instance_len(self) -> usize {
        match self {
            Self::Din91286 => 6,
            Self::Iso15118 | Self::Emi3 => 9,
        }
    }

    /// The whole identifier's length, without the check digit.
    #[must_use]
    pub const fn body_len(self) -> usize {
        5 + self.instance_len()
    }

    /// Whether this grammar's check digit is the DIN one rather than the ISO
    /// one. They are different algorithms and they do not agree.
    #[must_use]
    pub const fn uses_din_check_digit(self) -> bool {
        matches!(self, Self::Din91286)
    }

    /// The name a diagnostic should call this grammar.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Din91286 => "DIN SPEC 91286",
            Self::Iso15118 => "ISO 15118-1",
            Self::Emi3 => "EMI3",
        }
    }
}

impl fmt::Display for ContractGrammar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A contract identifier: an EMAID (ISO 15118 / EMI3) or an EVCOID (DIN SPEC 91286).
///
/// Plug & Charge contracts, app authorisations and roaming `Authorize` calls key on it.
/// It remembers which grammar it was read in.
///
/// A supplied check digit is verified, and an omitted one is computed:
///
/// ```
/// use emob_core::ids::{ContractGrammar, Emaid};
///
/// let iso: Emaid = "NL-TNM-000122045-U".parse()?;
/// assert_eq!(iso.grammar(), ContractGrammar::Iso15118);
/// assert_eq!(iso.provider_id(), "TNM");
/// assert_eq!(iso.to_string(), "NL-TNM-000122045-U"); // written back as it arrived
///
/// // The same contract, spelled without separators and without the digit.
/// let packed: Emaid = "NLTNM000122045".parse()?;
/// assert_eq!(iso, packed);
/// assert_eq!(packed.check_digit(), 'U');             // …computed, not invented
///
/// // And one digit wrong is refused rather than routed.
/// assert!("NL-TNM-000122045-X".parse::<Emaid>().is_err());
/// # Ok::<(), emob_core::error::IdError>(())
/// ```
#[derive(Debug, Clone, Eq)]
pub struct Emaid {
    raw: String,
    /// Country, provider and instance: uppercase, separators removed, no check digit.
    /// This is the identity.
    body: String,
    check_digit: char,
    carried_check_digit: bool,
    grammar: ContractGrammar,
    spelling: Spelling,
}

impl Emaid {
    /// Parse a contract id in any of the three grammars and either spelling.
    ///
    /// The length decides the grammar: 11 or 12 characters is DIN SPEC 91286, 14 or 15 is
    /// ISO 15118-1, or EMI3 when the instance begins with `C`.
    ///
    /// # Errors
    ///
    /// [`IdError::BadContractLength`] when the length fits no grammar,
    /// [`IdError::BadSeparator`] or [`IdError::SeparatorLayout`] for a separator no
    /// grammar explains, [`IdError::BadCountry`], [`IdError::BadProvider`] or
    /// [`IdError::BadInstance`] for a malformed section, and [`IdError::BadCheckDigit`]
    /// when the supplied digit is not the one the grammar computes.
    pub fn parse(raw: &str) -> Result<Self, IdError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(IdError::Empty { kind: "Emaid" });
        }
        let spelling = if trimmed.contains('-') || trimmed.contains('*') {
            Spelling::Separated
        } else {
            Spelling::Packed
        };
        let canonical = canonicalise(trimmed, &['-', '*']);
        let cuts = separators(trimmed)?;
        // A cut that no grammar's boundary explains is reported where it
        // stands, before the length is: `DE-8AA-CA2B-C4D5` has a stray `-`, and
        // its length of 13 is only the consequence.
        let misplaced = |boundaries: &[usize]| {
            cuts.iter()
                .find(|(cut, _)| !boundaries.contains(cut))
                .map(|&(_, position)| IdError::BadSeparator {
                    kind: "Emaid",
                    position,
                })
        };
        if let Some(error) = misplaced(&[2, 5, canonical.len().saturating_sub(1)]) {
            return Err(error);
        }

        // 11/12 is DIN's six-character instance, 14/15 is ISO's nine, so the length
        // decides. A leading `C` in the longer pair marks EMI3.
        let (grammar, carried_check_digit) = match canonical.len() {
            11 => (ContractGrammar::Din91286, false),
            12 => (ContractGrammar::Din91286, true),
            14 | 15 => {
                let emi3 = canonical.as_bytes().get(5) == Some(&b'C');
                let grammar = if emi3 {
                    ContractGrammar::Emi3
                } else {
                    ContractGrammar::Iso15118
                };
                (grammar, canonical.len() == 15)
            }
            _ => {
                return Err(IdError::BadContractLength {
                    len: canonical.len(),
                });
            }
        };

        let bytes = canonical.as_bytes();
        if !bytes[..2].iter().all(u8::is_ascii_alphabetic) {
            return Err(IdError::BadCountry);
        }
        if !bytes[2..5].iter().all(u8::is_ascii_alphanumeric) {
            return Err(IdError::BadProvider);
        }
        if !bytes[5..].iter().all(u8::is_ascii_alphanumeric) {
            return Err(IdError::BadInstance);
        }

        // A separator is a section boundary, never decoration inside one
        // [DIN SPEC 91286], [IDACS eMI3 ID format], and one kind stands at every
        // boundary or at none [ISO 15118-2 Annex H].
        if !cuts.is_empty() {
            let boundaries: &[usize] = if carried_check_digit {
                &[2, 5, canonical.len() - 1]
            } else {
                &[2, 5]
            };
            if let Some(error) = misplaced(boundaries) {
                return Err(error);
            }
            if cuts.len() != boundaries.len() {
                return Err(IdError::SeparatorLayout);
            }
        }

        let (body, supplied) = canonical.split_at(grammar.body_len());
        let computed = compute_check_digit(grammar, body).ok_or(IdError::BadInstance)?;
        if let Some(given) = supplied.chars().next()
            && given != computed
        {
            return Err(IdError::BadCheckDigit {
                grammar: grammar.as_str(),
                given,
                computed,
            });
        }

        Ok(Self {
            raw: trimmed.to_owned(),
            body: body.to_owned(),
            check_digit: computed,
            carried_check_digit,
            grammar,
            spelling,
        })
    }

    /// Parse, and require one particular grammar.
    ///
    /// For a wire that speaks only one, such as an OICP `EvcoID` field or a DIN-only card
    /// reader.
    ///
    /// # Errors
    ///
    /// [`IdError::WrongContractGrammar`] when the id parses as something else, plus
    /// everything [`Self::parse`] can return.
    pub fn parse_as(raw: &str, grammar: ContractGrammar) -> Result<Self, IdError> {
        let id = Self::parse(raw)?;
        if id.grammar != grammar {
            return Err(IdError::WrongContractGrammar {
                expected: grammar.as_str(),
                found: id.grammar.as_str(),
            });
        }
        Ok(id)
    }

    /// The normalised form: uppercase, separators removed, check digit present.
    #[must_use]
    pub fn canonical(&self) -> String {
        let mut out = self.body.clone();
        out.push(self.check_digit);
        out
    }

    /// The identity: country, provider and instance, without the check digit. Equality
    /// and hashing are over this.
    #[must_use]
    pub fn body(&self) -> &str {
        &self.body
    }

    /// The ISO 3166-1 alpha-2 country code.
    #[must_use]
    pub fn country_code(&self) -> &str {
        &self.body[..2]
    }

    /// The mobility provider identifier.
    #[must_use]
    pub fn provider_id(&self) -> &str {
        &self.body[2..5]
    }

    /// The instance part — the contract itself, without the check digit.
    #[must_use]
    pub fn instance(&self) -> &str {
        &self.body[5..]
    }

    /// The check digit: the one that arrived, or the one the grammar computes.
    ///
    /// [`Self::carried_check_digit`] says whether it was written down.
    #[must_use]
    pub const fn check_digit(&self) -> char {
        self.check_digit
    }

    /// Whether the identifier as it arrived carried its check digit.
    #[must_use]
    pub const fn carried_check_digit(&self) -> bool {
        self.carried_check_digit
    }

    /// Which grammar this id was read as.
    #[must_use]
    pub const fn grammar(&self) -> ContractGrammar {
        self.grammar
    }

    /// How this id was spelled where it came from.
    #[must_use]
    pub const fn spelling(&self) -> Spelling {
        self.spelling
    }

    /// The same contract as an EMI3 identifier.
    ///
    /// A DIN identifier becomes its own EMI3 instance: `C0`, the six-character instance,
    /// then the DIN check digit, so `NL-TNM-012204-5` becomes `NL-TNM-C00122045-K`. An
    /// ISO or EMI3 identifier is returned as it is.
    ///
    /// # Errors
    ///
    /// [`IdError::BadInstance`] if the conversion cannot produce a valid identifier,
    /// which the grammars make unreachable.
    pub fn to_emi3(&self) -> Result<Self, IdError> {
        match self.grammar {
            ContractGrammar::Emi3 | ContractGrammar::Iso15118 => Ok(self.clone()),
            ContractGrammar::Din91286 => Self::parse(&format!(
                "{}{}C0{}{}",
                self.country_code(),
                self.provider_id(),
                self.instance(),
                self.check_digit,
            )),
        }
    }

    /// The same contract as a DIN SPEC 91286 identifier, when it has one.
    ///
    /// Only an EMI3 instance converts: it begins `C0`, and its last character is the DIN
    /// check digit of what precedes it.
    ///
    /// # Errors
    ///
    /// [`IdError::NotConvertibleToDin`] when the instance carries no DIN identifier,
    /// including when its embedded check digit is wrong.
    pub fn to_din(&self) -> Result<Self, IdError> {
        if self.grammar == ContractGrammar::Din91286 {
            return Ok(self.clone());
        }
        let instance = self.instance();
        if !instance.starts_with("C0") {
            return Err(IdError::NotConvertibleToDin);
        }
        Self::parse(&format!(
            "{}{}{}",
            self.country_code(),
            self.provider_id(),
            &instance[2..],
        ))
        .map_err(|_| IdError::NotConvertibleToDin)
    }
}

/// Where a contract id's separators cut it: for each, the number of section
/// characters before it and its own zero-based character position.
///
/// Refuses what no grammar explains, before the length is read: a leading,
/// trailing or doubled separator is [`IdError::BadSeparator`] at its position,
/// and a second kind is [`IdError::SeparatorLayout`].
fn separators(raw: &str) -> Result<Vec<(usize, usize)>, IdError> {
    let mut kind = None;
    let mut cuts: Vec<(usize, usize)> = Vec::new();
    let mut seen = 0;
    let chars = raw.chars().count();
    for (position, c) in raw.chars().enumerate() {
        if c != '-' && c != '*' {
            seen += 1;
            continue;
        }
        if *kind.get_or_insert(c) != c {
            return Err(IdError::SeparatorLayout);
        }
        let doubled = cuts.last().is_some_and(|&(at, _)| at == seen);
        if seen == 0 || doubled || position + 1 == chars {
            return Err(IdError::BadSeparator {
                kind: "Emaid",
                position,
            });
        }
        cuts.push((seen, position));
    }
    Ok(cuts)
}

/// The zero-based character position of byte `at` in `raw`, as a person
/// counts it.
fn position(raw: &str, at: usize) -> usize {
    raw.get(..at).map_or(at, |head| head.chars().count())
}

/// The check digit for a body, by the algorithm its grammar names.
fn compute_check_digit(grammar: ContractGrammar, body: &str) -> Option<char> {
    if grammar.uses_din_check_digit() {
        crate::check_digit::din(body)
    } else {
        crate::check_digit::iso(body)
    }
}

impl PartialEq for Emaid {
    /// Equal when country, provider and instance agree; the check digit is derived from
    /// them.
    ///
    /// A DIN identifier and its EMI3 form are not equal, because an ISO identifier that
    /// happens to start `C0` would then match a foreign DIN contract. Convert with
    /// [`Emaid::to_emi3`] to compare them.
    fn eq(&self, other: &Self) -> bool {
        self.body == other.body
    }
}

impl core::hash::Hash for Emaid {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.body.hash(state);
    }
}

impl PartialOrd for Emaid {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Emaid {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.body.cmp(&other.body)
    }
}

impl fmt::Display for Emaid {
    /// The text that arrived, byte for byte.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.raw)
    }
}

impl FromStr for Emaid {
    type Err = IdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// An EVCOID: the DIN SPEC 91286 name of a contract id.
///
/// An alias: one value carries all three grammars, [`Emaid::grammar`] says which, and
/// [`Emaid::parse_as`] requires one.
pub type EvcoId = Emaid;

// ── Serde ───────────────────────────────────────────────────────────────────
//
// Not derived: an id serialises as the text that arrived, and deserialising re-parses it.
// A derive would let a document set `canonical` to something `raw` does not mean.

#[cfg(feature = "serde")]
macro_rules! serde_via_string {
    ($name:ident, $expecting:literal) => {
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.raw)
            }
        }

        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Visitor;

                impl serde::de::Visitor<'_> for Visitor {
                    type Value = $name;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($expecting)
                    }

                    fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<$name, E> {
                        $name::parse(v).map_err(serde::de::Error::custom)
                    }
                }

                deserializer.deserialize_str(Visitor)
            }
        }
    };
}

#[cfg(feature = "serde")]
serde_via_string!(EvseId, "an EVSE id such as DE*AB7*E840*6487");
#[cfg(feature = "serde")]
serde_via_string!(Emaid, "a contract id such as NL-TNM-000122045-U");

// ── Party identity ──────────────────────────────────────────────────────────

/// An OCPI party: a country code and a three-character party id. The pair is the routing
/// key for every roaming message.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PartyId {
    country_code: String,
    party_id: String,
}

/// On the wire one string, `DE*ABC`, read back through [`FromStr`].
///
/// Not derived: a derive would skip [`PartyId::new`], which checks the shape and
/// upper-cases, so `de`/`abc` would compare unequal to `DE`/`ABC` and match no route.
#[cfg(feature = "serde")]
impl serde::Serialize for PartyId {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for PartyId {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        let raw = <std::borrow::Cow<'_, str> as serde::Deserialize>::deserialize(deserializer)?;
        raw.parse().map_err(D::Error::custom)
    }
}

impl PartyId {
    /// Build a party id from its two parts.
    ///
    /// # Errors
    ///
    /// [`IdError`] when the country code is not two letters or the party id is
    /// not three alphanumerics.
    pub fn new(country_code: &str, party_id: &str) -> Result<Self, IdError> {
        if country_code.len() != 2 || !country_code.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(IdError::BadCountry);
        }
        if party_id.len() != 3 || !party_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(IdError::BadOperator);
        }
        Ok(Self {
            country_code: country_code.to_ascii_uppercase(),
            party_id: party_id.to_ascii_uppercase(),
        })
    }

    /// The ISO 3166-1 alpha-2 country code.
    #[must_use]
    pub fn country_code(&self) -> &str {
        &self.country_code
    }

    /// The three-character party id.
    #[must_use]
    pub fn party_id(&self) -> &str {
        &self.party_id
    }
}

impl fmt::Display for PartyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}*{}", self.country_code, self.party_id)
    }
}

impl FromStr for PartyId {
    type Err = IdError;

    /// Read a party from the one string it is written as.
    ///
    /// Accepts the separators `*` (EVSE ids) and `-` (contract ids) and the packed
    /// spelling of a URL path. All are one party.
    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let canonical = canonicalise(raw.trim(), &['-', '*']);
        if canonical.len() != 5 || !canonical.is_ascii() {
            return Err(IdError::BadOperator);
        }
        Self::new(&canonical[..2], &canonical[2..])
    }
}

// ── Opaque ids ──────────────────────────────────────────────────────────────

macro_rules! opaque_id {
    ($(#[$meta:meta])* $name:ident, $label:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[cfg_attr(feature = "serde", derive(serde::Serialize))]
        #[cfg_attr(feature = "serde", serde(transparent))]
        pub struct $name(String);

        /// Read back through `new`, which refuses a blank id. An empty id would collide
        /// with every other empty one as a ledger key.
        #[cfg(feature = "serde")]
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Self, D::Error> {
                use serde::de::Error as _;
                let raw =
                    <std::borrow::Cow<'_, str> as serde::Deserialize>::deserialize(deserializer)?;
                Self::new(raw.into_owned()).map_err(D::Error::custom)
            }
        }

        impl $name {
            #[doc = concat!("Build a ", $label, " from a non-empty string.")]
            ///
            /// # Errors
            ///
            /// [`IdError::Empty`] when the value is blank.
            pub fn new(value: impl Into<String>) -> Result<Self, IdError> {
                let value = value.into();
                if value.trim().is_empty() {
                    return Err(IdError::Empty { kind: $label });
                }
                Ok(Self(value))
            }

            /// The value as it was given.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }
    };
}

opaque_id!(
    /// A charging station, as the CSMS knows it — OCPP's charge point identity.
    StationId,
    "StationId"
);
opaque_id!(
    /// One charging session, minted by whoever started it.
    SessionId,
    "SessionId"
);
opaque_id!(
    /// One charge detail record. Unique per CPO, and the idempotency key for
    /// every roaming exchange it appears in.
    CdrId,
    "CdrId"
);
opaque_id!(
    /// A location — a site with one or more stations at one address.
    LocationId,
    "LocationId"
);
opaque_id!(
    /// A tariff, as published by a CPO or an EMP.
    TariffId,
    "TariffId"
);
opaque_id!(
    /// A driver contract at an EMP.
    ContractId,
    "ContractId"
);

#[cfg(test)]
mod tests {

    #[test]
    fn a_separator_inside_a_section_is_not_an_emaid() {
        for word in [
            "loyalty-9931",
            "some-internal-id",
            "DE-8AA-CA2B3C4D5N",
            "DE8AA-CA2B3C4D5-N",
        ] {
            assert!(
                matches!(
                    Emaid::parse(word),
                    Err(IdError::BadSeparator { .. } | IdError::SeparatorLayout)
                ),
                "{word}"
            );
        }
        for spelled in [
            "DE-8AA-CA2B3C4D5-L",
            "DE*8AA*CA2B3C4D5*L",
            "DE-8AA-CA2B3C4D5",
            "DE8AACA2B3C4D5L",
        ] {
            assert_eq!(
                Emaid::parse(spelled).unwrap().canonical(),
                "DE8AACA2B3C4D5L",
                "{spelled}"
            );
        }
    }
    use super::*;

    #[test]
    fn evse_id_both_spellings_are_one_charge_point() {
        let separated: EvseId = "DE*AB7*E840*6487".parse().unwrap();
        let packed: EvseId = "DEAB7E8406487".parse().unwrap();

        assert_eq!(separated, packed);
        assert_eq!(separated.canonical(), packed.canonical());
        assert_eq!(separated.operator_id(), packed.operator_id());
    }

    #[test]
    fn evse_id_writes_back_what_arrived() {
        for raw in [
            "DE*AB7*E840*6487",
            "DEAB7E8406487",
            "DE*AB7*E8406487",
            "de*ab7*e840*6487",
        ] {
            let id: EvseId = raw.parse().unwrap();
            assert_eq!(id.to_string(), raw, "spelling must survive the round trip");
        }
    }

    #[test]
    fn evse_id_lowercase_still_compares_equal() {
        let lower: EvseId = "de*ab7*e840*6487".parse().unwrap();
        let upper: EvseId = "DE*AB7*E840*6487".parse().unwrap();
        assert_eq!(lower, upper);
        assert_eq!(lower.to_string(), "de*ab7*e840*6487");
    }

    #[test]
    fn evse_id_parts() {
        let id: EvseId = "DE*AB7*E840*6487".parse().unwrap();
        assert_eq!(id.country_code(), "DE");
        assert_eq!(id.operator_id(), "AB7");
        // The outlet is read without its separators, so it is the packed
        // remainder: the same string the packed spelling yields.
        assert_eq!(id.power_outlet_id(), "8406487");
        let packed: EvseId = "DEAB7E8406487".parse().unwrap();
        assert_eq!(id.power_outlet_id(), packed.power_outlet_id());
    }

    #[test]
    fn evse_id_agrees_with_the_roaming_kits_on_equality() {
        // `oicp-kit` documents `DE*ABC*E123 == deabce123`. emob-core meets it in
        // the translation layer, so the two must reach the same verdict.
        let a: EvseId = "DE*ABC*E123".parse().unwrap();
        let b: EvseId = "deabce123".parse().unwrap();
        assert_eq!(a, b);
    }

    #[test]
    fn evse_id_rejects_a_contract_id() {
        // No `E` marker: this is a contract id, and treating it as an EVSE id
        // is how a session gets billed to a charge point.
        assert!(matches!(
            EvseId::parse("NLTNM000122045U"),
            Err(IdError::NotAnEvse)
        ));
    }

    #[test]
    fn evse_id_rejects_malformed() {
        assert!(EvseId::parse("").is_err());
        assert!(EvseId::parse("D*AB7*E840").is_err());
        assert!(EvseId::parse("DE*AB7*E").is_err());
    }

    /// SR-410, SR-411: a misplaced separator is refused at its position.
    #[test]
    fn evse_id_refuses_a_separator_inside_a_section() {
        for (raw, position) in [
            ("N*LTNM*E1", 1),
            ("NLT*NM*E1", 3),
            ("***NLTNME1", 0),
            ("NL**TNM*E1", 3),
            ("NL*TNM**E1", 7),
            ("NLTNM**E1", 6),
        ] {
            let error = EvseId::parse(raw).unwrap_err();
            assert_eq!(
                error,
                IdError::BadSeparator {
                    kind: "EvseId",
                    position
                },
                "{raw}"
            );
            assert!(error.to_string().contains(&format!("position {position}")));
        }
        // Counted in characters, as a person reads them: the `*` is the fourth
        // character, though `Ü` takes two bytes.
        assert_eq!(
            EvseId::parse("NLÜ*NM*E1"),
            Err(IdError::BadSeparator {
                kind: "EvseId",
                position: 3
            })
        );
        for raw in [
            "NL*TNM*E",
            "NL*TNM*E*",
            "NL*TNM*E***",
            "NLTNME",
            "DEAB7E***",
        ] {
            assert_eq!(EvseId::parse(raw), Err(IdError::EmptyOutlet), "{raw}");
        }
        // 30 characters as written, separators included, and no more.
        let thirty = format!("NLTNME{}", "1*".repeat(15));
        assert!(EvseId::parse(&thirty).is_ok());
        assert_eq!(
            EvseId::parse(&format!("{thirty}1")),
            Err(IdError::BadOutlet)
        );
        assert_eq!(EvseId::parse("NLTNME1/2"), Err(IdError::BadOutlet));
        for raw in [
            "DE*AB7*E840*6487",
            "DEAB7E8406487",
            "NL*TNM*E1*",
            "nltnme1234",
            "NLTNM*E1",
        ] {
            assert!(EvseId::parse(raw).is_ok(), "{raw}");
        }
    }

    /// SR-412: one separator kind at every boundary or at none, and a stray
    /// one reported where it stands, before the length.
    #[test]
    fn emaid_separators_are_one_layout() {
        for raw in [
            "DE-8AA*CA2B3C4D5",
            "DE8AA-CA2B3C4D5",
            "DE-8AA-CA2B3C4D5L",
            "DE*8AA-CA2B3C4D5-L",
            "NL-TNM-000122045U",
        ] {
            assert_eq!(Emaid::parse(raw), Err(IdError::SeparatorLayout), "{raw}");
        }
        for (raw, position) in [
            ("DE-8AA-CA2B-C4D5", 11),
            ("DE-8AA-CA2B3C4D5--", 17),
            ("-DE8AACA2B3C4D5", 0),
            ("DE--8AA-CA2B3C4D5", 3),
            ("D-E8AA-CA2B3C4D5", 1),
            ("loyalty-9931", 7),
        ] {
            assert_eq!(
                Emaid::parse(raw),
                Err(IdError::BadSeparator {
                    kind: "Emaid",
                    position
                }),
                "{raw}"
            );
        }
        for raw in [
            "DE-8AA-CA2B3C4D5-L",
            "DE*8AA*CA2B3C4D5*L",
            "DE-8AA-CA2B3C4D5",
            "DE8AACA2B3C4D5L",
            "NL*TNM*000122045*U",
        ] {
            assert!(Emaid::parse(raw).is_ok(), "{raw}");
        }
    }

    /// SR-413: a refusal names the rule and where, never the identifier.
    #[test]
    fn no_id_error_repeats_the_id() {
        for raw in [
            "N*LTNM*E1",
            "NLTNME***",
            "NLTNME1/2",
            "DE-8AA*CA2B3C4D5",
            "DE-8AA-CA2B-C4D5",
            "DE-8AA-CA2B3C4D5-X",
            "DE8AA",
            "DE-8AA-CA2B3C4D5Q",
        ] {
            let evse = EvseId::parse(raw).err();
            let emaid = Emaid::parse(raw).err();
            for error in evse.into_iter().chain(emaid) {
                let message = error.to_string();
                let packed: String = raw.chars().filter(|c| *c != '-' && *c != '*').collect();
                assert!(
                    !message.contains(raw) && !message.contains(&packed[2..]),
                    "{raw}: {message}"
                );
            }
        }
        let iso = Emaid::parse("DE-8AA-0A2B3C4D5").unwrap_or_else(|e| panic!("{e}"));
        let message = iso.to_din().unwrap_err().to_string();
        assert!(!message.contains("0A2B3C4D5"), "{message}");
    }

    #[test]
    fn evse_id_does_not_eat_hyphens() {
        // The contract grammar separates with `-`; the EVSE grammar does not.
        // Stripping it here would make a hyphenated string that is not an EVSE
        // id parse as one — and compare equal to a real charge point.
        assert!(matches!(
            EvseId::parse("DE-AB7-E840-6487"),
            Err(IdError::BadOperator)
        ));
        // …and the `*` spelling of the same id still works.
        assert!(EvseId::parse("DE*AB7*E840*6487").is_ok());
    }

    #[test]
    fn emaid_spellings_agree_on_identity() {
        let separated: Emaid = "NL-TNM-000122045-U".parse().unwrap();
        let packed: Emaid = "NLTNM000122045U".parse().unwrap();
        let without_check: Emaid = "NLTNM000122045".parse().unwrap();

        assert_eq!(separated, packed);
        assert_eq!(
            separated, without_check,
            "the check digit is derived from the identity, not part of it"
        );
        assert_eq!(separated.provider_id(), "TNM");
        assert_eq!(separated.instance(), "000122045");
        assert_eq!(separated.check_digit(), 'U');
        assert!(separated.carried_check_digit());
        assert!(!without_check.carried_check_digit());
        assert_eq!(
            without_check.check_digit(),
            'U',
            "an omitted digit is computed rather than absent"
        );
        assert_eq!(without_check.canonical(), "NLTNM000122045U");
    }

    #[test]
    fn a_transcription_error_is_refused_rather_than_routed() {
        // An identifier that has lost a character still parses; only the digit catches
        // it.
        let err = Emaid::parse("NL-TNM-000122045-X").unwrap_err();
        assert!(
            matches!(
                err,
                IdError::BadCheckDigit {
                    given: 'X',
                    computed: 'U',
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(err.to_string().contains("bill the wrong contract"), "{err}");
    }

    #[test]
    fn the_three_grammars_are_told_apart_by_shape() {
        // Six-character instance or nine, and a `C` marker on the nine. The
        // lengths do not overlap, so nothing is guessed.
        let din: Emaid = "NL-TNM-012204-5".parse().unwrap();
        assert_eq!(din.grammar(), ContractGrammar::Din91286);
        assert_eq!(din.instance(), "012204");
        assert_eq!(din.check_digit(), '5');

        let iso: Emaid = "NL-TNM-000122045-U".parse().unwrap();
        assert_eq!(iso.grammar(), ContractGrammar::Iso15118);

        let emi3: Emaid = "NL-TNM-C00122045-K".parse().unwrap();
        assert_eq!(emi3.grammar(), ContractGrammar::Emi3);
        assert_eq!(emi3.instance(), "C00122045");

        // …and a caller that already knows which wire it is on can say so.
        assert!(Emaid::parse_as("NL-TNM-012204-5", ContractGrammar::Din91286).is_ok());
        assert!(matches!(
            Emaid::parse_as("NL-TNM-012204-5", ContractGrammar::Iso15118),
            Err(IdError::WrongContractGrammar { .. })
        ));
    }

    #[test]
    fn a_din_card_and_its_emi3_lift_are_one_contract_written_twice() {
        // The conversion a German RFID card needs to reach a 15118 world:
        // `C0`, the six-character instance, then the DIN check digit.
        let din: Emaid = "NL-TNM-012204-5".parse().unwrap();
        let emi3 = din.to_emi3().unwrap();

        assert_eq!(emi3.canonical(), "NLTNMC00122045K");
        assert_eq!(emi3.grammar(), ContractGrammar::Emi3);
        assert_eq!(emi3, "NL-TNM-C00122045-K".parse::<Emaid>().unwrap());

        // …and back again, losslessly.
        assert_eq!(emi3.to_din().unwrap(), din);
        assert_eq!(din.to_din().unwrap(), din);
        assert_eq!(emi3.to_emi3().unwrap(), emi3);
    }

    #[test]
    fn an_iso_contract_that_was_never_a_din_one_has_no_din_spelling() {
        // Minting one would invent a contract nobody issued.
        let iso: Emaid = "NL-TNM-000122045-U".parse().unwrap();
        assert!(matches!(iso.to_din(), Err(IdError::NotConvertibleToDin)));

        // Even a `C0` prefix is not enough: the embedded digit has to check
        // out as a DIN check digit, or the "conversion" is a guess.
        let looks_convertible: Emaid = "NLTNMC00122040".parse().unwrap();
        assert_eq!(looks_convertible.grammar(), ContractGrammar::Emi3);
        assert!(matches!(
            looks_convertible.to_din(),
            Err(IdError::NotConvertibleToDin)
        ));
    }

    #[test]
    fn emaid_writes_back_what_arrived() {
        for raw in [
            "NL-TNM-000122045-U",
            "NLTNM000122045U",
            "nl-tnm-000122045-u",
            "NL-TNM-012204-5",
        ] {
            let id: Emaid = raw.parse().unwrap();
            assert_eq!(id.to_string(), raw, "spelling must survive the round trip");
        }
    }

    #[test]
    fn emaid_rejects_wrong_length() {
        assert!(Emaid::parse("NLTNM").is_err());
        assert!(Emaid::parse("NLTNM0001220451234").is_err());
        // Thirteen characters is between the two grammars and belongs to
        // neither, which is a fact worth reporting rather than rounding to the
        // nearest.
        assert!(matches!(
            Emaid::parse("NLTNM00012204"),
            Err(IdError::BadContractLength { len: 13 })
        ));
    }

    #[test]
    fn party_id_normalises_but_stays_a_pair() {
        let party = PartyId::new("de", "abc").unwrap();
        assert_eq!(party.country_code(), "DE");
        assert_eq!(party.party_id(), "ABC");
        assert_eq!(party.to_string(), "DE*ABC");
        assert!(PartyId::new("DEU", "ABC").is_err());
        assert!(PartyId::new("DE", "ABCD").is_err());
    }

    #[test]
    fn a_party_survives_the_round_trip_it_is_written_for() {
        // A `Display` with no `FromStr` is a value that cannot be read back,
        // and every caller then splits the string its own way — which is how
        // `DE*ABC` and `DEABC` become two entries in one routing table.
        let party = PartyId::new("DE", "ABC").unwrap();
        assert_eq!(party.to_string().parse::<PartyId>().unwrap(), party);

        for spelling in ["DE*ABC", "DE-ABC", "DEABC", "de*abc", "  DE*ABC  "] {
            assert_eq!(spelling.parse::<PartyId>().unwrap(), party, "{spelling}");
        }
    }

    #[cfg(feature = "serde")]
    #[test]
    fn an_identifier_arrives_through_its_own_constructor() {
        // A lower-case party has to compare equal to the same party in upper case, and a
        // malformed one must not deserialise.
        let canonical = PartyId::new("DE", "ABC").unwrap();
        assert_eq!(serde_json::to_string(&canonical).unwrap(), "\"DE*ABC\"");
        for spelling in ["\"DE*ABC\"", "\"deabc\"", "\"DE-ABC\"", "\" de*abc \""] {
            assert_eq!(
                serde_json::from_str::<PartyId>(spelling).unwrap(),
                canonical,
                "{spelling}"
            );
        }
        assert!(serde_json::from_str::<PartyId>("\"Deutschland\"").is_err());
        assert!(
            serde_json::from_str::<PartyId>(r#"{"country_code":"DE","party_id":"ABC"}"#).is_err(),
            "the two-member form is not the string this id is written as"
        );

        // …and an opaque id refuses the blank its own constructor refuses.
        assert!(serde_json::from_str::<CdrId>("\"\"").is_err());
        assert!(serde_json::from_str::<SessionId>("\"   \"").is_err());
        assert_eq!(
            serde_json::from_str::<CdrId>("\"c-1\"").unwrap(),
            "c-1".parse::<CdrId>().unwrap()
        );
    }

    #[test]
    fn a_party_that_is_not_a_pair_is_refused_rather_than_padded() {
        for wrong in ["DE", "DE*ABCD", "D*ABC", "DE*AB", "", "DE**ABC*X", "DÉAB"] {
            assert!(wrong.parse::<PartyId>().is_err(), "{wrong}");
        }
    }

    #[test]
    fn opaque_ids_refuse_blanks() {
        assert!(SessionId::new("").is_err());
        assert!(SessionId::new("   ").is_err());
        assert_eq!(SessionId::new("s-1").unwrap().as_str(), "s-1");
    }
}
