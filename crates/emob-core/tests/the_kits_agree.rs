//! This crate and the protocol kits spell the same things the same way.
//!
//! `emob-core` has its own vocabulary and depends on no protocol implementation; the kits
//! are dev-dependencies of this test only.

use emob_core::station::V2gCommunication;

/// The generation names are the ones the `iso15118` crate uses.
///
/// `[DATEX-II-Profil Tab. A.130]` defines the bare literal `iso15118` as -20 and has none
/// for -2, so a -2 point published under it claims a duty it does not meet
/// `[DA-656 Anh. 2.1.2–2.1.3]`.
#[test]
fn the_generation_names_are_the_ones_the_protocol_crate_owns() {
    use iso15118::Protocol;

    let din = V2gCommunication::din_only();
    assert_eq!(
        din.protocol_names().collect::<Vec<_>>(),
        vec![Protocol::Din70121.as_str()]
    );

    let both = V2gCommunication::both_generations();
    assert_eq!(
        both.protocol_names().collect::<Vec<_>>(),
        vec![Protocol::Iso2.as_str(), Protocol::Iso20.as_str()],
        "in generation order, because that is the order the duties phase in"
    );

    // A point that speaks nothing high-level names nothing. PWM is IEC 61851
    // signalling and has no place in this list.
    assert_eq!(V2gCommunication::pwm_only().protocol_names().count(), 0);
}

/// Every name this crate can emit is one that crate can read back.
#[test]
fn every_name_round_trips_through_the_protocol_crate() {
    use iso15118::Protocol;

    let everything = V2gCommunication {
        pwm: true,
        din70121: true,
        iso15118_2: true,
        iso15118_20: true,
    };

    for name in everything.protocol_names() {
        let protocol: Protocol = name
            .parse()
            .unwrap_or_else(|_| panic!("`{name}` is not a name the protocol crate reads"));
        assert_eq!(protocol.as_str(), name);
    }
}

/// The bare literal is refused, by them, with an error that says what is missing. A
/// partner's form or the DATEX profile may send it.
#[test]
fn a_generation_omitted_is_refused_rather_than_guessed() {
    use iso15118::Protocol;

    let refused = "iso15118".parse::<Protocol>();
    assert!(
        refused.is_err(),
        "a bare `iso15118` names no generation, and guessing one is the failure \
         [DA-656 Anh. 2.1.2–2.1.3] turns on"
    );

    // …and neither side is silently permissive about the other's spelling.
    assert!("iso15118-2".parse::<Protocol>().is_ok());
    assert!("iso15118-20".parse::<Protocol>().is_ok());
}
