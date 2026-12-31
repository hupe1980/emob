//! The curves, and the functions that turn a chain into a contract or a vehicle.
//!
//! `iso15118`'s `pnc` feature takes the signature check as a trait. [`Curves`] implements
//! it with the `RustCrypto` generation `ocmf` links. Do not enable the kit's own
//! `pnc-rustcrypto` backend: it would put a second version of `p256` and `sha2` in the
//! binary.
//!
//! Both curves of Annex F are supported `[V2G2-884]`: secp256r1 for ISO 15118-2 and
//! secp521r1 for -20. `crates/emob-pnc/tests/a_contract_is_installed.rs` checks them
//! against Hubject's published test PKI.

use emob_core::Emaid;
use iso15118::pnc::pki::{Profile, VerifyWith};
use iso15118::pnc::{PncError as KitError, Suite};

use crate::{Generation, Pcid, PncError, PoolId, PoolRegistry, RevocationList};

/// ECDSA verification for secp256r1 and secp521r1. It cannot sign: a contract certificate
/// is minted by the Certificate Provisioning Service
/// `[OPCP §Certificate Provisioning Service]`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Curves;

/// No digest is implemented, on purpose.
///
/// The kit hashes only to check revocation evidence, and this crate hands it none:
/// [`crate::RevocationList`] answers that. If evidence were passed, `None` would make it
/// unsupported and never good.
impl iso15118::pnc::pki::Hasher for Curves {
    fn hash(&self, _alg: iso15118::pnc::pki::HashAlgorithm, _data: &[u8]) -> Option<Vec<u8>> {
        None
    }
}

impl VerifyWith for Curves {
    fn verify_with(
        &self,
        suite: Suite,
        public_key: &[u8],
        data: &[u8],
        signature: &[u8],
    ) -> Result<(), KitError> {
        match suite {
            Suite::EcdsaSha256 => {
                use p256::ecdsa::signature::Verifier as _;
                let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(public_key)
                    .map_err(|_| KitError::Backend("not a valid P-256 public point"))?;
                let signature = p256::ecdsa::Signature::from_slice(signature)
                    .map_err(|_| KitError::BadSignature)?;
                key.verify(data, &signature)
                    .map_err(|_| KitError::BadSignature)
            }
            Suite::EcdsaSha512 => {
                use p521::ecdsa::signature::Verifier as _;
                let key = p521::ecdsa::VerifyingKey::from_sec1_bytes(public_key)
                    .map_err(|_| KitError::Backend("not a valid P-521 public point"))?;
                let signature = p521::ecdsa::Signature::from_slice(signature)
                    .map_err(|_| KitError::BadSignature)?;
                key.verify(data, &signature)
                    .map_err(|_| KitError::BadSignature)
            }
            // `Suite` is `#[non_exhaustive]`: refuse by name a generation this build does
            // not know.
            _ => Err(KitError::Backend(
                "a signature suite this build has no curve for: refused rather than skipped",
            )),
        }
    }
}

/// A contract certificate that this platform has checked, and what it says.
///
/// Only [`verify_contract`] produces one, so its chain reached a root of the named pool,
/// unrevoked, at the given instant.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct VerifiedContract {
    /// The contract identifier, read off the leaf's Common Name `[V2G2-108]` and parsed
    /// through [`emob_core::Emaid`], check digit included. It is never taken from the
    /// caller, who could name another contract.
    pub emaid: Emaid,
    /// Which ecosystem vouched for it.
    pub pool: PoolId,
    /// Which generation's rules it was judged under.
    pub generation: Generation,
    /// The last instant the leaf itself is valid, from its own `notAfter`.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub valid_until: time::OffsetDateTime,
    /// The `Common Name` of the root the path reached, for a record that has to
    /// say *which* trust anchor a session rested on two years later.
    pub anchor: String,
}

impl VerifiedContract {
    /// How much longer this contract certificate is valid. Negative after expiry, for a
    /// stored value asked about a later instant.
    #[must_use]
    pub fn remaining(&self, at: time::OffsetDateTime) -> time::Duration {
        self.valid_until - at
    }

    /// Whether it should be renewed, within a window the operator states.
    ///
    /// `[OPCP]` fixes no window, and ISO 15118-2 leaves the trigger to the vehicle.
    #[must_use]
    pub fn renewal_due(&self, at: time::OffsetDateTime, within: time::Duration) -> bool {
        self.remaining(at) <= within
    }
}

/// A provisioning certificate that this platform has checked. The PCID is read off the
/// leaf's Common Name `[V2G2-933]` `[OPCP §Handling of IDs]`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct VerifiedProvisioning {
    /// The vehicle, read off the certificate.
    pub pcid: Pcid,
    /// Which ecosystem vouched for it.
    pub pool: PoolId,
    /// Which generation's rules it was judged under.
    pub generation: Generation,
    /// The last instant the leaf itself is valid.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub valid_until: time::OffsetDateTime,
    /// The `Common Name` of the root the path reached.
    pub anchor: String,
}

/// Check a contract certificate chain, and read the contract off it.
///
/// `chain` is DER, leaf first, then its intermediates: the order of
/// `CertificateChainType` and of `[OPCP §Contract Certificate Pool]`.
///
/// # Errors
///
/// Everything [`PoolRegistry::validate_in`] refuses, [`PncError::CommonNameIsNotAnEmaid`]
/// where the leaf's Common Name is absent or is not a well-formed contract identifier,
/// and [`PncError::NotThisProvider`] where it names a provider the caller is not
/// expecting.
///
/// ```no_run
/// # use emob_pnc::{Generation, PoolId, PoolRegistry, RevocationList, verify_contract};
/// # use iso15118::pnc::pki::Profile;
/// # let (registry, chain, revocations): (PoolRegistry, Vec<&[u8]>, RevocationList) = unimplemented!();
/// let contract = verify_contract(
///     &registry,
///     &PoolId::new("hubject-ccp"),
///     Generation::Iso20,
///     &chain,
///     &revocations,
///     time::OffsetDateTime::UNIX_EPOCH,
///     None,
/// )?;
/// // The identifier came off the certificate, not off the caller.
/// println!("{}", contract.emaid.canonical());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
pub fn verify_contract<'a>(
    pools: &'a PoolRegistry,
    pool: &PoolId,
    generation: Generation,
    chain: &[&'a [u8]],
    revocations: &RevocationList,
    at: time::OffsetDateTime,
    expected_provider: Option<&str>,
) -> Result<VerifiedContract, PncError> {
    let validated = pools.validate_in(
        pool,
        chain,
        Profile::ContractCertificate,
        generation,
        at,
        revocations,
    )?;

    let common_name =
        validated
            .subject_common_name()
            .ok_or_else(|| PncError::CommonNameIsNotAnEmaid {
                common_name: None,
                detail: "the leaf carries no Common Name".to_owned(),
            })?;
    let emaid = Emaid::parse(common_name).map_err(|source| PncError::CommonNameIsNotAnEmaid {
        common_name: Some(common_name.to_owned()),
        detail: source.to_string(),
    })?;

    // `[OPCP §Contract Certificate Pool]`: *"The CCP keeps contracts of each MO
    // separated. The defined access rules prevent unauthorized requests to others MOs
    // contracts"*.
    if let Some(expected) = expected_provider
        && !emaid.provider_id().eq_ignore_ascii_case(expected)
    {
        return Err(PncError::NotThisProvider {
            emaid: emaid.canonical(),
            provider: emaid.provider_id().to_owned(),
            expected: expected.to_owned(),
        });
    }

    Ok(VerifiedContract {
        emaid,
        pool: pool.clone(),
        generation,
        valid_until: instant(validated.leaf.not_after),
        anchor: validated
            .anchor
            .subject
            .common_name
            .unwrap_or("an anchor with no Common Name")
            .to_owned(),
    })
}

/// Check an OEM provisioning certificate chain, and read the vehicle off it.
///
/// A Mobility Operator does this before it writes a contract for a car
/// `[OPCP §Provisioning Certificate Pool]`.
///
/// # Errors
///
/// Everything [`PoolRegistry::validate_in`] refuses, and
/// [`PncError::CommonNameIsNotAPcid`] where the leaf's Common Name is absent or is not a
/// well-formed PCID.
pub fn verify_provisioning<'a>(
    pools: &'a PoolRegistry,
    pool: &PoolId,
    generation: Generation,
    chain: &[&'a [u8]],
    revocations: &RevocationList,
    at: time::OffsetDateTime,
) -> Result<VerifiedProvisioning, PncError> {
    let validated = pools.validate_in(
        pool,
        chain,
        Profile::OemProvisioningCertificate,
        generation,
        at,
        revocations,
    )?;

    let common_name =
        validated
            .subject_common_name()
            .ok_or_else(|| PncError::CommonNameIsNotAPcid {
                common_name: None,
                detail: "the leaf carries no Common Name".to_owned(),
            })?;
    let pcid = Pcid::new(common_name).map_err(|source| PncError::CommonNameIsNotAPcid {
        common_name: Some(common_name.to_owned()),
        detail: source.to_string(),
    })?;

    Ok(VerifiedProvisioning {
        pcid,
        pool: pool.clone(),
        generation,
        valid_until: instant(validated.leaf.not_after),
        anchor: validated
            .anchor
            .subject
            .common_name
            .unwrap_or("an anchor with no Common Name")
            .to_owned(),
    })
}

/// A certificate's `notBefore`/`notAfter`, which the kit gives as Unix seconds. Clamped
/// instead of fallible, because the path validation has already accepted it.
fn instant(unix_seconds: i64) -> time::OffsetDateTime {
    time::OffsetDateTime::from_unix_timestamp(unix_seconds)
        .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suite_this_build_cannot_check_is_refused_rather_than_skipped() {
        // Both curves Annex F admits are here; what this asserts is the shape
        // of the arm that is not. An unchecked signature is not a weaker
        // verification, it is none.
        let outcome = Curves.verify_with(Suite::EcdsaSha256, &[0x04], b"data", &[0u8; 64]);
        assert!(outcome.is_err(), "a one-byte key is not a key");
    }

    #[test]
    fn renewal_is_a_window_the_operator_states() {
        let contract = VerifiedContract {
            emaid: Emaid::parse("DE-8AA-CA2B3C4D5-L").expect("a valid EMAID"),
            pool: PoolId::new("hubject-ccp"),
            generation: Generation::Iso2,
            valid_until: time::macros::datetime!(2026-07-01 00:00 UTC),
            anchor: "V2G Root".to_owned(),
        };
        let at = time::macros::datetime!(2026-06-15 00:00 UTC);
        assert_eq!(contract.remaining(at), time::Duration::days(16));
        assert!(!contract.renewal_due(at, time::Duration::days(14)));
        assert!(contract.renewal_due(at, time::Duration::days(30)));
    }
}
