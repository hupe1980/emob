//! Plug & Charge at `Authorize`: the contract chain a station forwards,
//! checked against the pools this estate trusts (spec 053).
//!
//! # Both generations, every pool
//!
//! `[DA-656 Anh. 2.1.2]` makes a Plug & Charge point support ISO 15118-2 and
//! ISO 15118-20 from 1 January 2027, and OCPP's `Authorize` does not say which
//! one the vehicle spoke. So the chain is tried under -20's rules and then
//! -2's, in every pool. The rules differ by curve, so a chain cannot pass
//! under the weaker set by accident. The root must be one the pool publishes
//! `[V2G2-925]`: a contract from an ecosystem this estate is not connected to
//! is refused, even though its signatures check.
//!
//! # The eMAID comes off the certificate
//!
//! `emob_pnc::verify_contract` reads it from the leaf `[V2G2-108]`. The token
//! the station sent beside the chain must name the same contract. If it does
//! not, the request is refused and the reason names both, so a station
//! cannot put one driver's token on another driver's certificate.
//!
//! # Who vouches for the standing
//!
//! `emob_pnc` will not treat "no revocation status" as good. `csmsd` fetches
//! no OCSP or CRL. Every certificate on a contract path below the root is the
//! Mobility Operator's own, so the operator that issued the contract is asked
//! right after the path check, as every token's provider is. Its answer is the
//! contract's standing. A path that passes here and that the provider then
//! refuses is refused. The journal records the provider as the source of the
//! standing, not an OCSP responder.

use emob_pnc::{
    Generation, PncError, PoolId, PoolRegistry, RevocationList, VerifiedContract, Withdrawals,
};
use iso15118::pnc::pki::{Certificate, ChainError};
use serde::{Deserialize, Serialize};

/// The most certificates a forwarded chain may hold: the leaf, two sub-CAs
/// and a root the station sent along `[V2G2-009]`.
pub const MAX_CHAIN: usize = 4;

/// What the station hears about the certificate, as OCPP spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CertificateStatus {
    /// The path holds, and the provider accepted the contract.
    Accepted,
    /// A signature on the path does not verify.
    SignatureError,
    /// A certificate on the path is outside its validity.
    CertificateExpired,
    /// A certificate on the path is withdrawn.
    CertificateRevoked,
    /// The path does not reach a root a pool publishes, or does not parse.
    CertChainError,
    /// The path holds, and the provider says the contract is blocked or ended.
    ContractCancelled,
}

impl CertificateStatus {
    /// The OCPP 2.0.1 value.
    #[must_use]
    pub fn v2_0_1(self) -> ocpp_kit::v2_0_1::AuthorizeCertificateStatus {
        use ocpp_kit::v2_0_1::AuthorizeCertificateStatus as S;
        match self {
            Self::Accepted => S::Accepted,
            Self::SignatureError => S::SignatureError,
            Self::CertificateExpired => S::CertificateExpired,
            Self::CertificateRevoked => S::CertificateRevoked,
            Self::CertChainError => S::CertChainError,
            Self::ContractCancelled => S::ContractCancelled,
        }
    }

    /// The OCPP 2.1 value.
    #[must_use]
    pub fn v2_1(self) -> ocpp_kit::v2_1::AuthorizeCertificateStatus {
        use ocpp_kit::v2_1::AuthorizeCertificateStatus as S;
        match self {
            Self::Accepted => S::Accepted,
            Self::SignatureError => S::SignatureError,
            Self::CertificateExpired => S::CertificateExpired,
            Self::CertificateRevoked => S::CertificateRevoked,
            Self::CertChainError => S::CertChainError,
            Self::ContractCancelled => S::ContractCancelled,
        }
    }
}

/// A presented contract this side would not accept, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// What the station hears.
    pub status: CertificateStatus,
    /// Why, in words an operator can act on.
    pub reason: String,
}

impl Refusal {
    fn chain(reason: impl Into<String>) -> Self {
        Self {
            status: CertificateStatus::CertChainError,
            reason: reason.into(),
        }
    }
}

/// The contract a session rests on, kept with the authorisation: which pool,
/// under which generation's rules, to which root, valid until when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Contract {
    /// The eMAID, read off the leaf.
    pub emaid: String,
    /// The pool whose root the path reached.
    pub pool: String,
    /// The rules it was judged under.
    pub generation: Generation,
    /// The root's Common Name.
    pub anchor: String,
    /// The leaf's `notAfter`.
    #[serde(with = "time::serde::rfc3339")]
    pub valid_until: time::OffsetDateTime,
}

impl From<&VerifiedContract> for Contract {
    fn from(verified: &VerifiedContract) -> Self {
        Self {
            emaid: verified.emaid.canonical(),
            pool: verified.pool.to_string(),
            generation: verified.generation,
            anchor: verified.anchor.clone(),
            valid_until: verified.valid_until,
        }
    }
}

/// The DER certificates of a PEM chain, in the order given.
///
/// # Errors
///
/// No certificate at all, a block that is not base64, or more than
/// [`MAX_CHAIN`] certificates.
pub fn pem_chain(pem: &str) -> Result<Vec<Vec<u8>>, String> {
    use base64::Engine as _;
    const BEGIN: &str = "-----BEGIN CERTIFICATE-----";
    const END: &str = "-----END CERTIFICATE-----";
    let mut chain = Vec::new();
    let mut rest = pem;
    while let Some(start) = rest.find(BEGIN) {
        let body = &rest[start + BEGIN.len()..];
        let end = body
            .find(END)
            .ok_or("a certificate block has no END line")?;
        let text: String = body[..end].split_whitespace().collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(text)
            .map_err(|error| format!("certificate {} is not base64: {error}", chain.len() + 1))?;
        chain.push(der);
        if chain.len() > MAX_CHAIN {
            return Err(format!(
                "the chain holds more than {MAX_CHAIN} certificates [V2G2-009]"
            ));
        }
        rest = &body[end + END.len()..];
    }
    if chain.is_empty() {
        return Err("the certificate field holds no PEM certificate".to_owned());
    }
    Ok(chain)
}

/// Check the chain a station forwarded for the token `token`, at `at`.
///
/// # Errors
///
/// A [`Refusal`] carrying the status the station hears: no pool configured,
/// no PEM, a path that holds in no pool under either generation, or an eMAID
/// that is not the token's.
pub fn verify(
    pools: &PoolRegistry,
    pem: &str,
    token: &str,
    at: time::OffsetDateTime,
) -> Result<VerifiedContract, Refusal> {
    let ids: Vec<PoolId> = pools.pools().collect();
    if ids.is_empty() {
        return Err(Refusal::chain(
            "the station sent a contract certificate and this CSMS trusts no Plug & Charge \
             pool ([[csms.plug_and_charge]] in the estate)",
        ));
    }
    let chain = pem_chain(pem).map_err(Refusal::chain)?;
    let refs: Vec<&[u8]> = chain.iter().map(Vec::as_slice).collect();
    let standing = vouched(&refs, at);

    let mut closest: Option<(u8, PncError)> = None;
    for pool in &ids {
        for generation in [Generation::Iso20, Generation::Iso2] {
            match emob_pnc::verify_contract(pools, pool, generation, &refs, &standing, at, None) {
                Ok(contract) => return same_contract(contract, token),
                Err(error) => {
                    let rank = rank(&error);
                    if closest.as_ref().is_none_or(|(best, _)| rank > *best) {
                        closest = Some((rank, error));
                    }
                }
            }
        }
    }
    let (_, error) = closest.expect("at least one pool was tried");
    Err(Refusal {
        status: status_of(&error),
        reason: format!("the contract certificate was refused: {error}"),
    })
}

fn same_contract(contract: VerifiedContract, token: &str) -> Result<VerifiedContract, Refusal> {
    let same = emob_core::Emaid::parse(token)
        .is_ok_and(|presented| presented.canonical() == contract.emaid.canonical());
    if same {
        Ok(contract)
    } else {
        Err(Refusal::chain(format!(
            "the certificate is contract {} and the station's token names {token:?} [V2G2-108]",
            contract.emaid.canonical()
        )))
    }
}

/// Every certificate on the presented path stands good as of `at`, because
/// the provider is asked next and its answer is the standing (see the module
/// documentation). A certificate that does not parse is left out, and the
/// path check refuses it.
fn vouched(chain: &[&[u8]], at: time::OffsetDateTime) -> RevocationList {
    chain
        .iter()
        .filter_map(|der| Certificate::parse(der).ok())
        .fold(RevocationList::new(), |list, certificate| {
            list.with(
                certificate.issuer.encoded.to_vec(),
                Withdrawals::none_at(at),
            )
        })
}

/// How far a refusal got: the one that got furthest explains best. Another
/// pool's root, or the other generation's curve, says only that this was the
/// wrong place to look.
const fn rank(error: &PncError) -> u8 {
    match error {
        PncError::Chain {
            refusal: ChainError::NoTrustAnchor | ChainError::AlgorithmNotAllowed { .. },
            ..
        }
        | PncError::UnsupportedAlgorithm { .. } => 0,
        PncError::Chain { .. } => 1,
        _ => 2,
    }
}

const fn status_of(error: &PncError) -> CertificateStatus {
    match error {
        PncError::Chain {
            refusal: ChainError::Expired { .. } | ChainError::NotYetValid { .. },
            ..
        } => CertificateStatus::CertificateExpired,
        PncError::Chain {
            refusal: ChainError::Revoked { .. },
            ..
        }
        | PncError::Revoked { .. } => CertificateStatus::CertificateRevoked,
        PncError::Chain {
            refusal: ChainError::BadSignature { .. },
            ..
        } => CertificateStatus::SignatureError,
        _ => CertificateStatus::CertChainError,
    }
}

#[cfg(test)]
mod tests {
    use emob_pnc::fixtures::{self, iso20};
    use emob_pnc::{Pool, TrustAnchor};
    use time::macros::datetime;

    use super::*;

    const AT: time::OffsetDateTime = datetime!(2027-01-04 08:00 UTC);

    fn pem(bodies: &[&str]) -> String {
        bodies
            .iter()
            .map(|body| format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n"))
            .collect()
    }

    fn pools() -> PoolRegistry {
        PoolRegistry::new()
            .with(
                "v2g",
                Pool::new().with(TrustAnchor::unbounded(
                    fixtures::der(fixtures::ROOT),
                    "test",
                )),
            )
            .with(
                "v2g-20",
                Pool::new().with(TrustAnchor::unbounded(
                    fixtures::der(iso20::HUBJECT_ROOT),
                    "test",
                )),
            )
    }

    #[test]
    fn a_15118_2_contract_verifies_and_names_its_pool() {
        let chain = pem(&[
            fixtures::CONTRACT,
            fixtures::MO_SUB_CA_2,
            fixtures::MO_SUB_CA_1,
        ]);
        let contract = verify(&pools(), &chain, "DE-8AA-CA2B3C4D5-L", AT).unwrap();
        assert_eq!(contract.emaid.canonical(), "DE8AACA2B3C4D5L");
        assert_eq!(contract.generation, Generation::Iso2);
        assert_eq!(contract.pool.as_str(), "v2g");
    }

    #[test]
    fn a_15118_20_contract_verifies_under_the_20_rules() {
        let chain = pem(&[iso20::HUBJECT_CONTRACT, iso20::HUBJECT_MO_SUB_CA]);
        let contract = verify(&pools(), &chain, "DE8AACA2B3C4D5L", AT).unwrap();
        assert_eq!(contract.generation, Generation::Iso20);
        assert_eq!(contract.pool.as_str(), "v2g-20");
    }

    // 053-afir-2027-at-the-station/SR-402
    #[test]
    fn a_token_that_is_not_the_certificates_contract_is_refused_naming_both() {
        let chain = pem(&[
            fixtures::CONTRACT,
            fixtures::MO_SUB_CA_2,
            fixtures::MO_SUB_CA_1,
        ]);
        let refused = verify(&pools(), &chain, "DE8AAOTHER0001", AT).unwrap_err();
        assert_eq!(refused.status, CertificateStatus::CertChainError);
        assert!(refused.reason.contains("DE8AACA2B3C4D5L") && refused.reason.contains("OTHER"));
    }

    #[test]
    fn an_expired_contract_says_expired() {
        let chain = pem(&[
            fixtures::CONTRACT,
            fixtures::MO_SUB_CA_2,
            fixtures::MO_SUB_CA_1,
        ]);
        let refused = verify(
            &pools(),
            &chain,
            "DE8AACA2B3C4D5L",
            datetime!(2051-01-01 0:00 UTC),
        )
        .unwrap_err();
        assert_eq!(
            refused.status,
            CertificateStatus::CertificateExpired,
            "{}",
            refused.reason
        );
    }

    // 053-afir-2027-at-the-station/SR-401
    #[test]
    fn a_root_no_pool_publishes_is_a_chain_error() {
        let only_20 = PoolRegistry::new().with(
            "v2g-20",
            Pool::new().with(TrustAnchor::unbounded(
                fixtures::der(iso20::HUBJECT_ROOT),
                "test",
            )),
        );
        let chain = pem(&[
            fixtures::CONTRACT,
            fixtures::MO_SUB_CA_2,
            fixtures::MO_SUB_CA_1,
        ]);
        let refused = verify(&only_20, &chain, "DE8AACA2B3C4D5L", AT).unwrap_err();
        assert_eq!(refused.status, CertificateStatus::CertChainError);
    }

    // 053-afir-2027-at-the-station/SR-401
    #[test]
    fn no_pool_and_no_pem_are_refused_by_name() {
        let chain = pem(&[fixtures::CONTRACT]);
        let refused = verify(&PoolRegistry::new(), &chain, "DE8AACA2B3C4D5L", AT).unwrap_err();
        assert!(refused.reason.contains("trusts no Plug & Charge pool"));
        let refused = verify(&pools(), "not a pem", "DE8AACA2B3C4D5L", AT).unwrap_err();
        assert!(refused.reason.contains("no PEM certificate"));
        let five = pem(&[fixtures::CONTRACT; 5]);
        assert!(pem_chain(&five).unwrap_err().contains("more than 4"));
    }
}
