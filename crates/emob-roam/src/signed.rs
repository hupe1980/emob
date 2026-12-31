//! The signed meter records, as a partner's verifier needs them.
//!
//! An [`EvidenceRef`](emob_cdr::EvidenceRef) names its records by digest. Both wires want the
//! records themselves, OCPI as `signed_data` and OICP as `SignedMeteringValues`, so the holder
//! of the evidence store supplies them for the records that leave. Both wires read this one
//! shape.

/// One signed meter record, on its way out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedPayload {
    /// What the record is: `Start`, `End`, or the OCMF pagination it carries.
    ///
    /// OCPI writes it into `signed_data.nature` unchanged. OICP maps it onto a three-valued
    /// `MeteringStatus` and notes what that loses.
    pub nature: String,
    /// The record verbatim, exactly as the meter signed it. A re-serialised payload does not
    /// verify.
    pub signed_data: String,
    /// The human-readable rendering that OCPI asks for. OICP has no field for it, and the crossing
    /// notes that.
    pub plain_data: String,
}
