//! What can be wrong at the seam. Every variant names the layer it failed at: transport
//! encoding, signed record, or session.

use emob_session::{MeterError, SessionError};

/// Something wrong between an OCPP transaction and a billable session.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum SeamError {
    /// The station encodes its signed values in a format this crate does not read, such as EDL. Its
    /// operator needs a different verifier.
    #[error(
        "signed meter values encoded as {encoding_method} need a verifier this crate does not have; it reads OCMF"
    )]
    UnknownEncodingMethod {
        /// What `encodingMethod` said.
        encoding_method: String,
    },

    /// `signedMeterData` decoded as neither base64 nor a bare record.
    #[error("the signed meter data did not decode: {detail}")]
    UndecodableSignedData {
        /// Which layer gave up.
        detail: String,
    },

    /// The record inside did not parse as OCMF.
    #[error("the signed data set did not parse: {detail}")]
    BadRecord {
        /// What the OCMF parser said.
        detail: String,
    },

    /// A transaction carried no signed meter value at all.
    ///
    /// OCPP's numeric fields (`meterStart`, `meterStop`, `SampledValue.value`) are telemetry and
    /// are never billed: in the OCA's own example `meterStop` is the meter's *lifetime* register.
    /// Whether a session without signed values can be billed at all depends on the jurisdiction
    /// `[MessEG §33]`.
    #[error(
        "transaction {transaction_id} carries no signed meter value: OCPP's own numeric fields are telemetry, and a kilowatt-hour nothing signed is not one this chain will bill [MessEG §33]"
    )]
    NoSignedValues {
        /// Which transaction.
        transaction_id: String,
    },

    /// A transaction with no events at all.
    #[error("a transaction needs at least one event")]
    NoEvents,

    /// The transaction never ended.
    ///
    /// A CDR for a session in progress is a claim about a number that is still
    /// changing, so the seam refuses to close one that the station has not.
    #[error("transaction {transaction_id} has no ending event: it is still running")]
    StillRunning {
        /// Which transaction.
        transaction_id: String,
    },

    /// The signed records do not form a coherent meter series.
    ///
    /// Separate from [`Self::Session`]: a register that ran backwards between two *signed* records
    /// is a fault of the meter, an illegal state transition one of the CSMS.
    #[error(transparent)]
    Meter(#[from] MeterError),

    /// The session could not be assembled from the events.
    #[error(transparent)]
    Session(#[from] SessionError),

    /// A tariff states something OCPP 2.1's tariff object cannot, and dropping it would widen the
    /// price at the station. A loss that changes no price, such as a block size or a version's
    /// expiry, is a note instead.
    #[error("this tariff does not cross onto OCPP 2.1 at {pointer}: {reason}")]
    TariffNotCarriedByOcpp {
        /// JSON Pointer into the OCPP tariff the station would have read.
        pointer: String,
        /// What could not be said, and why saying it wrong would be worse.
        reason: String,
    },

    /// A figure outside what OCPP-J's decimal can carry.
    ///
    /// `ocpp-kit`'s `Decimal` is a 64-bit mantissa at a scale of at most eighteen. A wider value is
    /// refused, because a truncated price is not the tariff's price.
    #[error("{value} is outside what an OCPP decimal can carry (field {pointer})")]
    UnrepresentableDecimal {
        /// JSON Pointer to the field it would have gone in.
        pointer: String,
        /// The figure.
        value: String,
    },
}
