//! Why a Plug & Charge artefact does not establish what it claims to.
//!
//! Every variant names the certificate it is about and, where there is one, the remedy:
//! connect a pool, load a trust anchor, replace a certificate, or connect a revocation
//! responder.

use iso15118::pnc::pki::ChainError;

use crate::{Generation, PoolId, Standing};

/// Why a chain does not establish a contract, a vehicle, or anything else.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PncError {
    /// The chain was offered against a pool that is not connected. Another pool's anchors
    /// are never tried; see [`crate::pool`].
    #[error(
        "no pool {pool} is connected to this platform, and a certificate is never validated \
         against another one's anchors [V2G2-925]: connected pools are {connected:?}"
    )]
    UnknownPool {
        /// Which pool the caller named.
        pool: PoolId,
        /// The ones that are connected.
        connected: Vec<String>,
    },

    /// The pool is connected and this side trusted none of its roots at that instant. A
    /// configuration fault: load a root.
    #[error(
        "pool {pool} holds {held} root(s) and this side trusted none of them at {at}: a trust \
         decision that has expired, not a certificate that has"
    )]
    NoTrustedAnchor {
        /// Which pool.
        pool: PoolId,
        /// The instant the question was asked at.
        at: time::OffsetDateTime,
        /// How many roots the pool holds, inside their windows or not.
        held: usize,
    },

    /// An anchor window covers no instant, so the anchor could never be used.
    #[error(
        "a trust anchor's window runs from {from} to {until}, which contains no instant: an \
         anchor nobody can use reads exactly like an anchor nobody configured"
    )]
    EmptyAnchorWindow {
        /// The first instant.
        from: time::OffsetDateTime,
        /// The one that is not after it.
        until: time::OffsetDateTime,
    },

    /// The leaf is on a curve this build, or this generation, does not take: Ed448 under
    /// either generation (this workspace has no verifier for it), and anything but
    /// secp256r1 under -2 `[V2G2-007]`.
    ///
    /// Refused before any signature is checked, so it is not reported as a bad signature.
    #[error("the chain offered to pool {pool} under {generation} is on {curve}: {reason}")]
    UnsupportedAlgorithm {
        /// Which pool it was offered against.
        pool: PoolId,
        /// The rules the caller named.
        generation: Generation,
        /// The leaf's curve.
        curve: String,
        /// Why it is refused.
        reason: &'static str,
    },

    /// The path validation refused it.
    ///
    /// The field is `refusal`, not `source`, because `ChainError` does not implement
    /// `std::error::Error` and `thiserror` would try to chain a `source`.
    #[error("the chain offered to pool {pool} does not validate: {refusal:?}")]
    Chain {
        /// Which pool it was offered against.
        pool: PoolId,
        /// What ISO 15118's own Annex F path validation said.
        refusal: ChainError,
    },

    /// A certificate on the path is not in good standing. The whole path is asked: *"each
    /// delivered certificate (leaf and chain)"* `[OPCP §Provisioning Certificate Pool]`.
    #[error("{subject} is {standing}")]
    Revoked {
        /// Whose certificate.
        subject: String,
        /// What this side could say about it. Boxed because of its size.
        standing: Box<Standing>,
    },

    /// The leaf's Common Name is not a contract identifier. `[V2G2-108]` and Annex F
    /// Table F.4 make it the EMAID; no other source is used instead.
    #[error(
        "the leaf's Common Name {common_name:?} is not a contract identifier, and \
         [V2G2-108] makes it the EMAID: {detail}"
    )]
    CommonNameIsNotAnEmaid {
        /// What the certificate carried, where it carried anything.
        common_name: Option<String>,
        /// What reading it as an eMAID said.
        detail: String,
    },

    /// The leaf's Common Name is not a provisioning certificate identifier. `[V2G2-933]`
    /// makes it the `CertID`, which `[OPCP §Handling of IDs]` spells PCID.
    #[error(
        "the leaf's Common Name {common_name:?} is not a PCID, and [V2G2-933] makes it the \
         CertID: {detail}"
    )]
    CommonNameIsNotAPcid {
        /// What the certificate carried, where it carried anything.
        common_name: Option<String>,
        /// What reading it as a PCID said.
        detail: String,
    },

    /// A valid contract certificate of another Mobility Operator than the caller
    /// expected, by the provider section of its identifier.
    /// `[OPCP §Contract Certificate Pool]`: *"the defined access rules prevent
    /// unauthorized requests to others MOs contracts"*.
    #[error(
        "{emaid} is a contract of provider {provider} and this installation is for {expected}: a \
         chain that validates is not a chain that belongs to you \
         [OPCP §Contract Certificate Pool]"
    )]
    NotThisProvider {
        /// The identifier off the certificate.
        emaid: String,
        /// The provider its own grammar names.
        provider: String,
        /// The provider the caller asked about.
        expected: String,
    },

    /// A contract was installed against a vehicle whose WMI is not the OEM's. The
    /// Provisioning Certificate Pool *"Verifies the PCIDs world manufacturer identifier
    /// (WMI) against the OEM accounts authorized WMI list"*
    /// `[OPCP §Provisioning Certificate Pool]`.
    #[error(
        "{pcid} names manufacturer {wmi}, which is not one this account may publish for \
         ({authorized:?}) [OPCP §Provisioning Certificate Pool]"
    )]
    NotThisManufacturer {
        /// The vehicle identifier.
        pcid: String,
        /// The manufacturer its first three characters name.
        wmi: String,
        /// The manufacturers the account is enrolled for.
        authorized: Vec<String>,
    },
}
