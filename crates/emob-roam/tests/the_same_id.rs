//! One identifier, one verdict, on every wire.
//!
//! emob-core, ocpi-kit and oicp-kit meet in the roaming layer: an EVSE id one
//! of them accepts and another refuses routes a session to nobody. Agreeing is
//! a test rather than a hope (D339), so this runs the same cases through all
//! three and compares the verdict, the position of a misplaced separator, and
//! an empty outlet (SR-414).
//!
//! The cases are the ones both kits took from emob's probe as their own tests,
//! plus the ones the grammar implies.

use emob_core::{Emaid, EvseId, IdError};
use ocpi_kit::types::{ContractIdParts, EvseIdParts, InvalidIdFormat};

/// EVSE ids, valid and not, in the ISO 15118-2 Annex H grammar.
const EVSE: &[&str] = &[
    "DE*AB7*E840*6487",
    "DEAB7E8406487",
    "deab7e1",
    "NL*TNM*E1*",
    "NLTNM*E1",
    "DE*AB7E1",
    "N*LTNM*E1",
    "NLT*NM*E1",
    "***NLTNME1",
    "NL**TNM*E1",
    "NL*TNM**E1",
    "NL*TNM*E",
    "NL*TNM*E*",
    "NL*TNM*E***",
    "NLTNME",
    "DEAB7E***",
    "DE-AB7-E840",
    "NLTNMX1",
    "NLTNM",
];

/// Contract ids in the eMI3 grammar both crates read; emob-core also reads
/// DIN SPEC 91286, which ocpi-kit does not, so no DIN id is here.
const EMAID: &[&str] = &[
    "DE-8AA-CA2B3C4D5-L",
    "DE8AACA2B3C4D5L",
    "DE-8AA-CA2B3C4D5",
    "DE*8AA*CA2B3C4D5*L",
    "DE-8AA*CA2B3C4D5",
    "DE8AA-CA2B3C4D5",
    "DE-8AA-CA2B3C4D5L",
    "DE-8AA-CA2B-C4D5",
    "DE-8AA-CA2B3C4D5--",
    "some-internal-id",
    "loyalty-99310000",
    "loyalty-9931",
    "DE8AA",
];

fn position(error: &IdError) -> Option<usize> {
    match error {
        IdError::BadSeparator { position, .. } => Some(*position),
        _ => None,
    }
}

fn kit_position(error: &InvalidIdFormat) -> Option<usize> {
    match error {
        InvalidIdFormat::Separator { position } => Some(*position),
        _ => None,
    }
}

#[test]
fn an_evse_id_gets_one_verdict_from_all_three_crates() {
    for raw in EVSE {
        let ours = EvseId::parse(raw);
        let ocpi = EvseIdParts::parse(raw);
        assert_eq!(ours.is_ok(), ocpi.is_ok(), "{raw}: {ours:?} vs {ocpi:?}");
        if let (Err(ours), Err(kit)) = (&ours, &ocpi) {
            assert_eq!(
                position(ours),
                kit_position(kit),
                "{raw}: {ours:?} vs {kit:?}"
            );
            assert_eq!(
                matches!(ours, IdError::EmptyOutlet),
                matches!(kit, InvalidIdFormat::EmptyOutlet),
                "{raw}: {ours:?} vs {kit:?}"
            );
        }
        if let (Ok(ours), Ok(kit)) = (&ours, &ocpi) {
            assert_eq!(ours.power_outlet_id(), kit.power_outlet_id(), "{raw}");
        }

        let oicp = raw.parse::<oicp_kit::types::EvseId>();
        assert_eq!(ours.is_ok(), oicp.is_ok(), "{raw}: {ours:?} vs {oicp:?}");
        if let (Err(ours), Err(kit)) = (&ours, &oicp) {
            if let Some(at) = position(ours) {
                assert_eq!(at, kit.position(), "{raw}: {}", kit.reason());
            }
            assert_eq!(
                matches!(ours, IdError::EmptyOutlet),
                kit.is_empty_instance(),
                "{raw}: {}",
                kit.reason()
            );
        }
    }
}

#[test]
fn a_contract_id_gets_one_verdict_from_both_crates() {
    for raw in EMAID {
        let ours = Emaid::parse(raw);
        let ocpi = ContractIdParts::parse(raw);
        assert_eq!(ours.is_ok(), ocpi.is_ok(), "{raw}: {ours:?} vs {ocpi:?}");
        if let (Err(ours), Err(kit)) = (&ours, &ocpi) {
            // ocpi-kit reads the layout from the length first, emob-core from
            // the cuts, so `some-internal-id` is a layout to one and a `-` at
            // position 4 to the other. Where both name a position, it is one.
            if let (Some(a), Some(b)) = (position(ours), kit_position(kit)) {
                assert_eq!(a, b, "{raw}");
            }
        }
    }
}
