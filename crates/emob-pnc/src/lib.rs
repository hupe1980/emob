//! ISO 15118 **Plug & Charge** for a platform: which ecosystem a contract belongs to,
//! whether it is withdrawn, and which vehicle it was installed for.
//!
//! It speaks to no vehicle. The EXI codec, the message sets, the session engines and the
//! TLS are `iso15118`'s. This crate adds what a backend has to decide:
//!
//! * which **ecosystem** a contract belongs to, when there is more than one ([`pool`]);
//! * whether anything on its path has been **withdrawn** ([`revocation`]);
//! * which **vehicle** a contract was installed against, and which contracts go when that
//!   vehicle does ([`contract`]);
//! * the two identifiers: [`emob_core::Emaid`] and [`Pcid`].
//!
//! # There is no global trust store
//!
//! `[V2G2-925]`:
//!
//! > \[a leaf\] shall be treated as invalid, if the trust anchor at the end of
//! > the chain does not match the specific root certificate required for a
//! > certain use.
//!
//! A contract from another ecosystem has a sound chain, but its driver has no
//! relationship with this platform. So anchors live inside a [`Pool`], the caller names
//! the pool, and [`PoolRegistry::validate_in`] reads only that pool's anchors.
//!
//! # The output
//!
//! A [`VerifiedContract`] authorises a session as `emob-session`'s
//! `AuthPath::PlugAndCharge`, whose strongest plausible level is `Secure`
//! (`[OCMF Tab. 15]`'s `ISO15118_PNC`). The signed meter record is checked against it.
//!
//! # No I/O, no clock
//!
//! The caller supplies the revocation status with the instant it was compiled at, and the
//! instant to judge against.
//!
//! ```
//! use emob_pnc::{Pcid, Pool, PoolId, PoolRegistry, RevocationList, TrustAnchor};
//!
//! // A vehicle names its manufacturer in its own identifier.
//! let vehicle: Pcid = "hubjectopenpnc0008".parse()?;
//! assert_eq!(vehicle.wmi(), "HUB");
//!
//! // …and a platform is connected to ecosystems, plural, from the first line.
//! let registry = PoolRegistry::new()
//!     .with(
//!         "hubject-ccp",
//!         Pool::new().with(TrustAnchor::unbounded(vec![0x30], "over OFTP2, 2026-01")),
//!     )
//!     .with("another-scheme", Pool::new());
//! assert_eq!(registry.pools().count(), 2);
//!
//! // A list that holds nothing says so, rather than saying everything is fine.
//! assert_eq!(RevocationList::new().issuers().count(), 0);
//! # let _ = PoolId::new("hubject-ccp");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

pub mod contract;
pub mod error;
pub mod fixtures;
pub mod id;
pub mod pool;
pub mod revocation;
pub mod verify;

pub use contract::{Contract, ContractBook};
pub use error::PncError;
pub use id::{Pcid, PcidError};
pub use pool::{Generation, Pool, PoolId, PoolRegistry, TrustAnchor};
pub use revocation::{DEFAULT_FRESHNESS, RevocationList, Standing, Withdrawals};
pub use verify::{
    Curves, VerifiedContract, VerifiedProvisioning, verify_contract, verify_provisioning,
};

/// Which manufacturers an account may publish provisioning certificates for:
///
/// > To achieve this, the client credentials of each OEM get white-listed for a
/// > list of World manufacturer identifier (WMI) codes (see ISO 3780).
///
/// The first control step of `[OPCP §Provisioning Certificate Pool]`.
///
/// # Errors
///
/// [`PncError::NotThisManufacturer`] where the vehicle's WMI is not one the account is
/// enrolled for. An empty list authorises nothing.
pub fn may_publish_for(pcid: &Pcid, authorized: &[&str]) -> Result<(), PncError> {
    if authorized
        .iter()
        .any(|wmi| wmi.eq_ignore_ascii_case(pcid.wmi()))
    {
        return Ok(());
    }
    Err(PncError::NotThisManufacturer {
        pcid: pcid.as_str().to_owned(),
        wmi: pcid.wmi().to_owned(),
        authorized: authorized.iter().map(|s| (*s).to_owned()).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_may_publish_only_for_the_manufacturers_it_is_enrolled_for() {
        let pcid: Pcid = "hubjectopenpnc0008".parse().expect("a valid PCID");
        assert!(may_publish_for(&pcid, &["HUB", "WVW"]).is_ok());
        assert!(
            may_publish_for(&pcid, &["hub"]).is_ok(),
            "an enrolment list is not case-sensitive; a PCID is normalised"
        );

        let refused = may_publish_for(&pcid, &["WVW"]).expect_err("not this account's WMI");
        assert!(
            matches!(&refused, PncError::NotThisManufacturer { wmi, .. } if wmi == "HUB"),
            "{refused}"
        );
    }

    #[test]
    fn an_empty_enrolment_authorises_nobody() {
        // An empty list authorises nothing until an operator configures it.
        let pcid: Pcid = "hubjectopenpnc0008".parse().expect("a valid PCID");
        assert!(may_publish_for(&pcid, &[]).is_err());
    }
}
