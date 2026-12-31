//! What the roaming edge refuses, and why.
//!
//! A crossing that loses something, such as a rounded quantity, adds a [`Note`](crate::Note)
//! that travels with the value. One that would produce an untrue document is an error.

use emob_core::{Direction, PartyId};

/// A crossing that cannot be made.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum RoamError {
    /// The record has not been priced, and OCPI has nowhere to say so.
    ///
    /// `total_cost` is required, and "A `total_cost` of 0.00 means free of charge"
    /// `[OCPI 2.3.0 §mod_cdrs_cdr_object]`.
    #[error(
        "this CDR has not been rated, and OCPI's `total_cost` is required with 0.00 meaning \
         free of charge [OCPI 2.3.0 §mod_cdrs_cdr_object] — rate it before it crosses, or the \
         partner settles it at nothing"
    )]
    NotRated,

    /// The session was recognised by its MAC address, and OICP's only vehicle-borne identification
    /// names ISO 15118.
    ///
    /// `PlugAndChargeIdentification` means a contract certificate that was verified. `AutoCharge`
    /// is a MAC address, neither standardised nor authenticated and easy to forge, so that field
    /// would be false. OCPI's `AUTH_REQUEST` names neither, so there the crossing only adds a note.
    #[error(
        "this session was recognised by MAC address (AutoCharge) and OICP's only vehicle-borne \
         identification is `PlugAndChargeIdentification`, which names ISO 15118: sending it there \
         would assert a contract certificate that was never presented. Settle it as the RFID or \
         remote session it actually was, or not over OICP"
    )]
    AutoChargeNotExpressible,

    /// A signed meter record does not fit the field OICP gives it.
    ///
    /// OICP 2.3 bounds `SignedMeteringValue` at 3000 characters; an OCMF record with a reading
    /// every two minutes can exceed it. It is never shortened, because the signature covers the
    /// bytes as written.
    #[error(
        "a signed meter record is {length} characters and OICP 2.3 bounds `SignedMeteringValue` \
         at {limit}: send it whole or not at all, because a truncated signature verifies as \
         tampered and `[MessEG §33]` is what it was carried for"
    )]
    SignedValueTooLong {
        /// How long the record is.
        length: usize,
        /// What the wire allows.
        limit: usize,
    },

    /// The register readings and the record's own total disagree.
    ///
    /// OICP defines `ConsumedEnergy` as `MeterValueEnd − MeterValueStart`, and Hubject refuses a
    /// record where that does not hold.
    #[error(
        "the register moved {metered} and the record claims {total}: OICP defines \
         `ConsumedEnergy` as `MeterValueEnd - MeterValueStart`, so a record where the two differ \
         is one the broker refuses"
    )]
    RegisterDisagrees {
        /// What the two readings imply.
        metered: String,
        /// What the record states.
        total: String,
    },

    /// The energy went the other way, and an OCPI CDR cannot say so.
    ///
    /// `ENERGY_EXPORT` is *Session Only* `[OCPI 2.3.0 §mod_cdrs_cdrdimensiontype_enum]` and
    /// `total_energy` has no sign. The record would arrive as an ordinary draw, and the provider
    /// would pay for energy the driver supplied.
    #[error(
        "an export CDR cannot be expressed in OCPI: ENERGY_EXPORT is Session-only \
         [OCPI 2.3.0 §mod_cdrs_cdrdimensiontype_enum] and `total_energy` has no sign, so the \
         partner would read {energy} as a draw and pay the wrong way round — settle a V2G \
         discharge on a contract that has terms for it"
    )]
    ExportNotExpressible {
        /// The energy the record measured, in the direction it measured it.
        energy: String,
        /// The direction the signed register stated.
        direction: Direction,
    },

    /// The contract identifier fails its check digit. It would still parse and route, and bill the
    /// session to somebody else's contract.
    #[error(
        "the contract id `{id}` fails its own check digit, and it is what routes the money — \
         a transcribed id bills this session to a contract nobody holds"
    )]
    ContractCheckDigit {
        /// The identifier as it was presented.
        id: String,
    },

    /// A value OCPI bounds is longer than the bound.
    ///
    /// Truncating would produce a document that validates and names a
    /// different object.
    #[error(
        "{field} is {len} characters and OCPI bounds it at {max} \
         [OCPI 2.3.0 §mod_cdrs_cdr_object] — truncating it would name a different object"
    )]
    TooLong {
        /// Which member.
        field: &'static str,
        /// How long the value is.
        len: usize,
        /// What the specification allows.
        max: usize,
    },

    /// The record has no charging periods. OCPI requires at least one, and without any the receiver
    /// cannot check the total.
    #[error(
        "a CDR crossing to OCPI needs at least one charging period \
         [OCPI 2.3.0 §mod_cdrs_cdr_object]: a total with nothing behind it cannot be re-rated"
    )]
    NoPeriods,

    /// The periods do not sum to the total.
    ///
    /// Checked on the way in, where the record was built by somebody
    /// else's code. On the way out it is an invariant of [`emob_cdr::Cdr`].
    #[error(
        "the charging periods sum to {sum} and `total_energy` says {total}: one of the two is \
         wrong and this side cannot say which"
    )]
    DoesNotConserve {
        /// What the periods add up to.
        sum: String,
        /// What the record claims.
        total: String,
    },

    /// A tariff element carries a restriction this build cannot evaluate, and the crossing would
    /// drop it.
    ///
    /// Without the restriction the element would match at the partner in more conditions, and the
    /// price would apply where the operator never meant it to.
    #[error(
        "tariff element {element} restricts on `{restriction}`, which this build cannot \
         evaluate — publishing the element without it makes the element match at the partner \
         in conditions nobody checked, which is a wider price than the tariff states"
    )]
    UnevaluableRestriction {
        /// Which element, by index.
        element: usize,
        /// The restriction, as the partner spelled it.
        restriction: String,
    },

    /// A restriction this build *can* evaluate does not fit the field OCPI carries it in.
    ///
    /// OCPI's `LocalTime` and `LocalDate` are narrower than the types here. A dropped bound would
    /// widen the element at the partner; one replaced by midnight would publish a night tariff as
    /// an all-day one.
    #[error(
        "tariff element {element} restricts on `{field}`, which OCPI cannot carry as written \
         ({detail}) — dropping it widens the element at the partner and defaulting it moves it,          so neither is a translation of this tariff"
    )]
    RestrictionNotExpressible {
        /// Which element, by index.
        element: usize,
        /// Which restriction.
        field: &'static str,
        /// What the wire type said.
        detail: String,
    },

    /// A gross tariff's price bound has no pre-tax figure to publish.
    ///
    /// OCPI requires `before_taxes` on a `min_price` or `max_price` `[OCPI 2.3.0 §Tariff]`. The
    /// gross figure is converted at the rate the tariff's components carry; with more than one rate
    /// there is no answer.
    #[error(
        "this tariff's prices are gross and its components carry more than one VAT rate, so \
         `{field}` has no pre-tax figure: OCPI's bound constrains the cost before taxes, and \
         publishing the gross amount there is a bound a partner enforces a VAT rate too high. \
         State the bound on a tariff with one rate, or price the tariff net"
    )]
    NoRateForPriceLimit {
        /// Which bound — `min_price` or `max_price`.
        field: String,
    },

    /// A gross bound carries a VAT rate no taxable amount can be recovered from.
    ///
    /// A gross amount is `net × (1 + rate/100)`, so at −100 % no net corresponds to it. The rate
    /// itself has to be corrected, unlike in [`Self::NoRateForPriceLimit`].
    #[error(
        "`{field}` is a gross bound and this tariff carries a VAT rate of {rate} %, at which no \
         net amount grosses up to it: the pre-tax figure OCPI requires does not exist. Correct \
         the rate"
    )]
    ImpossibleVatRateForPriceLimit {
        /// Which bound — `min_price` or `max_price`.
        field: String,
        /// The rate that arrived.
        rate: rust_decimal::Decimal,
    },

    /// A field of a partner's document is one this side's types refuse. It is not repaired:
    /// somebody will be invoiced for the value.
    #[error("`{field}` cannot be read into the canonical model: {detail}")]
    UnreadableField {
        /// Which field, by its OCPI name.
        field: String,
        /// Why this side's type refused it.
        detail: String,
    },

    /// Nothing in the registry can receive this record.
    #[error(
        "no partner routes a card issued by {issuer}: a CDR sent to the wrong party is \
         settlement money leaving for a company that never had the driver"
    )]
    NoRoute {
        /// The party that issued the card.
        issuer: String,
    },

    /// The partner requires signed metering data and this record has none attached.
    ///
    /// A partner settling German sessions has to require it: a measured value may be billed only
    /// where the affected party can check it `[MessEG §33]`.
    #[error(
        "{partner} settles on signed metering data and this CDR carries none — under \
         [MessEG §33] a value the customer cannot check is not one they can be billed for"
    )]
    SignedDataRequired {
        /// The partner that asked for it.
        partner: PartyId,
    },

    /// A string OCPI constrains carries a character it does not allow.
    #[error("{field}: {source}")]
    InvalidString {
        /// Which member.
        field: &'static str,
        /// What the kit said about it.
        #[source]
        source: ocpi_kit::types::InvalidString,
    },

    /// A canonical value does not fit the shape a wire bounds it to. It is not shortened or
    /// changed.
    #[error("`{field}` cannot be carried onto the wire: {detail} ({value:?})")]
    NotOnTheWire {
        /// Which member.
        field: &'static str,
        /// The value that did not fit.
        value: String,
        /// What the wire said about it.
        detail: String,
    },

    /// The finished document does not satisfy the wire's own schema.
    ///
    /// Checked with the protocol kit before anything is sent, because a broker rejects the document
    /// after the driver has gone.
    #[error("the finished document does not satisfy OICP 2.3: {violations}")]
    NotConformant {
        /// Every violation, by JSON Pointer into the document.
        violations: String,
    },

    /// The document is a Credit CDR: a reversal, not a session.
    ///
    /// Only its `total_cost` is negated; energy and periods are the original's
    /// `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. Read as a session it would count the same energy twice.
    /// The receiving service applies it to the record it names.
    #[error(
        "this is a Credit CDR reversing {credit_reference_id} [OCPI 2.3.0 §mod_cdrs_cdr_object]: \
         it repeats the original's energy with `total_cost` negated and is not a session to \
         settle — apply it to the ledger as the reversal of the record it names, and read the \
         replacement that follows it as the new record"
    )]
    CreditCdr {
        /// The id of the record it reverses, as the document states it.
        credit_reference_id: String,
    },

    /// A connector this build cannot name in OCPI's vocabulary. The nearest plug would route a
    /// driver to a socket that is not there.
    #[error(
        "the register calls this connector `{kind}` and OCPI has no name for it \
         [OCPI 2.3.0 §mod_locations_connectortype_enum] — publishing the nearest plug routes \
         drivers to a socket that is not there"
    )]
    UnmappedConnector {
        /// The register's own spelling.
        kind: String,
    },
}
