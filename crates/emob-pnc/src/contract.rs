//! The contracts this platform holds: which vehicle, which provider, which ecosystem.
//!
//! `[OPCP]` splits the ecosystem into four services, all outside this crate:
//!
//! | Service | Holds |
//! |---|---|
//! | Root Certificate Pool | the roots — *"the mutual trust store"* |
//! | Provisioning Certificate Pool | one certificate per **vehicle**, by PCID |
//! | Certificate Provisioning Service | signs contract data for a Mobility Operator |
//! | Contract Certificate Pool | the signed contract data, *"assigned to their respective PCID"* |
//!
//! # A vehicle can hold several contracts
//!
//! `[OPCP §Contract Certificate Pool]`: *"The CCP also enables Multiple contracts storing
//! for each PCID."* So [`ContractBook`] is keyed by **(pool, eMAID)** and carries the
//! PCID as a field. A re-issued contract replaces the one with the same eMAID.
//!
//! # What deletes a contract
//!
//! Deleting a vehicle's provisioning certificate *"triggers a deletion of all existing
//! Contract Certificates linked to this Provisioning Certificate"*
//! `[OPCP §Provisioning Certificate Pool]`; [`ContractBook::retire_vehicle`] does that. A
//! withdrawn root deletes nothing `[OPCP §Root Certificate Pool]`.

use std::collections::BTreeMap;

use emob_core::Emaid;

use crate::{Pcid, PoolId, VerifiedContract, VerifiedProvisioning};

/// One contract this platform holds, as it was last verified.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Contract {
    /// The contract identifier, read off the certificate that carried it.
    pub emaid: Emaid,
    /// The ecosystem that vouched for it.
    pub pool: PoolId,
    /// The vehicle it was installed against, where this platform did the installation.
    /// `None` for a contract a car only presented at a charge point.
    pub vehicle: Option<Pcid>,
    /// The last instant the certificate itself is valid.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub valid_until: time::OffsetDateTime,
    /// The root the path reached, by name.
    pub anchor: String,
}

impl Contract {
    /// The contract a verification established, with no vehicle: a contract certificate
    /// does not name one.
    #[must_use]
    pub fn presented(verified: &VerifiedContract) -> Self {
        Self {
            emaid: verified.emaid.clone(),
            pool: verified.pool.clone(),
            vehicle: None,
            valid_until: verified.valid_until,
            anchor: verified.anchor.clone(),
        }
    }

    /// The contract a Mobility Operator installed for a vehicle it checked.
    ///
    /// Takes both verified chains, so a contract cannot be linked to a vehicle the caller
    /// only named.
    #[must_use]
    pub fn installed(verified: &VerifiedContract, vehicle: &VerifiedProvisioning) -> Self {
        Self {
            emaid: verified.emaid.clone(),
            pool: verified.pool.clone(),
            vehicle: Some(vehicle.pcid.clone()),
            valid_until: verified.valid_until,
            anchor: verified.anchor.clone(),
        }
    }

    /// Whether the certificate is still inside its own validity at an instant.
    #[must_use]
    pub fn is_valid_at(&self, at: time::OffsetDateTime) -> bool {
        at <= self.valid_until
    }
}

/// The contracts this platform holds, keyed by **(pool, eMAID)**; see the module
/// documentation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ContractBook {
    contracts: BTreeMap<(String, String), Contract>,
}

impl ContractBook {
    /// A platform holding nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a contract, replacing one with the same identifier in the same pool: *"the
    /// update process overwrites the existing Contract Certificate with the same EMAID"*
    /// `[OPCP §Contract Certificate Pool]`.
    ///
    /// Returns the replaced contract, which tells a renewal from a first installation.
    pub fn install(&mut self, contract: Contract) -> Option<Contract> {
        self.contracts.insert(
            (
                contract.pool.as_str().to_owned(),
                contract.emaid.canonical(),
            ),
            contract,
        )
    }

    /// One contract, by the pool that issued it and the identifier it carries.
    #[must_use]
    pub fn get(&self, pool: &PoolId, emaid: &Emaid) -> Option<&Contract> {
        self.contracts
            .get(&(pool.as_str().to_owned(), emaid.canonical()))
    }

    /// Every contract, in a stable order.
    pub fn contracts(&self) -> impl Iterator<Item = &Contract> {
        self.contracts.values()
    }

    /// Every contract written against one vehicle, across every pool. There may be
    /// several `[OPCP §Contract Certificate Pool]`.
    pub fn for_vehicle<'a>(&'a self, pcid: &'a Pcid) -> impl Iterator<Item = &'a Contract> {
        self.contracts
            .values()
            .filter(move |c| c.vehicle.as_ref() == Some(pcid))
    }

    /// Contracts due for renewal at an instant, within the operator's window. See
    /// [`VerifiedContract::renewal_due`].
    pub fn renewals_due(
        &self,
        at: time::OffsetDateTime,
        within: time::Duration,
    ) -> impl Iterator<Item = &Contract> {
        self.contracts
            .values()
            .filter(move |c| c.valid_until - at <= within)
    }

    /// Remove every contract written against one vehicle, and say how many
    /// `[OPCP §Provisioning Certificate Pool]`.
    ///
    /// There is no counterpart for a withdrawn root: the operator *"should not delete all
    /// its certificates, and their contract data"* `[OPCP §Root Certificate Pool]`. A
    /// revoked root only refuses validations; see [`crate::revocation`].
    pub fn retire_vehicle(&mut self, pcid: &Pcid) -> usize {
        let before = self.contracts.len();
        self.contracts
            .retain(|_, c| c.vehicle.as_ref() != Some(pcid));
        before - self.contracts.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn contract(pool: &str, emaid: &str, vehicle: Option<&str>, until: i64) -> Contract {
        Contract {
            emaid: Emaid::parse(emaid).expect("a valid EMAID"),
            pool: PoolId::new(pool),
            vehicle: vehicle.map(|v| Pcid::new(v).expect("a valid PCID")),
            valid_until: datetime!(2026-01-01 00:00 UTC) + time::Duration::days(until),
            anchor: "V2G Root".to_owned(),
        }
    }

    #[test]
    fn one_vehicle_holds_several_contracts_and_the_book_says_so() {
        // `[OPCP §Contract Certificate Pool]`: *"The CCP also enables Multiple contracts
        // storing for each PCID."* One car, a lease contract and a private one from two
        // providers.
        let mut book = ContractBook::new();
        book.install(contract(
            "hubject-ccp",
            "DE-8AA-CA2B3C4D5-L",
            Some("hubjectopenpnc0008"),
            365,
        ));
        book.install(contract(
            "hubject-ccp",
            "DE-8BB-CA2B3C4D5-M",
            Some("hubjectopenpnc0008"),
            200,
        ));
        let pcid = Pcid::new("hubjectopenpnc0008").expect("a valid PCID");
        assert_eq!(book.for_vehicle(&pcid).count(), 2);
    }

    #[test]
    fn a_renewal_replaces_the_contract_it_renews_rather_than_joining_it() {
        let mut book = ContractBook::new();
        assert!(
            book.install(contract("hubject-ccp", "DE-8AA-CA2B3C4D5-L", None, 30))
                .is_none(),
            "the first installation replaces nothing"
        );
        let replaced = book
            .install(contract("hubject-ccp", "DE-8AA-CA2B3C4D5-L", None, 400))
            .expect("the renewal replaces the contract it renews");
        assert_eq!(replaced.valid_until, datetime!(2026-01-31 00:00 UTC));
        assert_eq!(book.contracts().count(), 1, "not two");
    }

    #[test]
    fn one_identifier_in_two_pools_is_two_contracts() {
        // The other half of R10. The same eMAID minted in two ecosystems is two
        // relationships, and a book keyed on the identifier alone would hold
        // one of them — silently, and whichever was written last.
        let mut book = ContractBook::new();
        book.install(contract("hubject-ccp", "DE-8AA-CA2B3C4D5-L", None, 30));
        book.install(contract("another-scheme", "DE-8AA-CA2B3C4D5-L", None, 90));
        assert_eq!(book.contracts().count(), 2);
        let emaid = Emaid::parse("DE-8AA-CA2B3C4D5-L").expect("a valid EMAID");
        assert_eq!(
            book.get(&PoolId::new("hubject-ccp"), &emaid)
                .expect("the one in that pool")
                .valid_until,
            datetime!(2026-01-31 00:00 UTC)
        );
    }

    #[test]
    fn retiring_a_vehicle_takes_its_contracts_and_nothing_else() {
        let mut book = ContractBook::new();
        book.install(contract(
            "hubject-ccp",
            "DE-8AA-CA2B3C4D5-L",
            Some("hubjectopenpnc0008"),
            365,
        ));
        book.install(contract(
            "hubject-ccp",
            "DE-8BB-CA2B3C4D5-M",
            Some("hubjectopenpnc0009"),
            365,
        ));
        // …and one presented at a point by a car this platform never
        // provisioned, which no cascade may reach.
        book.install(contract("hubject-ccp", "DE-8CC-CA2B3C4D5-Q", None, 365));

        let retired = book.retire_vehicle(&Pcid::new("hubjectopenpnc0008").expect("a valid PCID"));
        assert_eq!(retired, 1);
        assert_eq!(book.contracts().count(), 2);
    }

    #[test]
    fn renewals_are_due_against_a_window_the_operator_states() {
        let mut book = ContractBook::new();
        book.install(contract("hubject-ccp", "DE-8AA-CA2B3C4D5-L", None, 10));
        book.install(contract("hubject-ccp", "DE-8BB-CA2B3C4D5-M", None, 300));
        let at = datetime!(2026-01-01 00:00 UTC);
        assert_eq!(book.renewals_due(at, time::Duration::days(30)).count(), 1);
        assert_eq!(book.renewals_due(at, time::Duration::days(365)).count(), 2);
    }
}
