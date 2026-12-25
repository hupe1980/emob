//! A uid two partners hold: whose card the tap was.
//!
//! OCPI identifies a token by `(country_code, party_id, uid)`
//! `[OCPI 2.3.0 §mod_tokens_token_object]`, and a station reads the uid alone.
//! Where two partners hold the same uid, every holder is asked, and the tap is
//! the card of the one that allowed it: exactly one, or nobody charges. A guess
//! would bill a driver for a stranger's session.

use emob_core::PartyId;

/// Why a shared uid names no card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Unsettled {
    /// No holder allowed it.
    #[error("no holder allowed it")]
    Nobody,
    /// More than one holder allowed it.
    #[error("more than one holder allowed it")]
    Several,
}

/// The one holder that allowed the tap.
///
/// `answers` is every holder with whether it answered `ALLOWED` in time; a
/// silent holder is `false`.
///
/// # Errors
///
/// [`Unsettled`] when no holder allowed it, or more than one did.
pub fn settle<'a>(
    answers: impl IntoIterator<Item = (&'a PartyId, bool)>,
) -> Result<PartyId, Unsettled> {
    let mut allowed = answers
        .into_iter()
        .filter_map(|(party, allowed)| allowed.then_some(party));
    match (allowed.next(), allowed.next()) {
        (Some(party), None) => Ok(party.clone()),
        (Some(_), Some(_)) => Err(Unsettled::Several),
        (None, _) => Err(Unsettled::Nobody),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(id: &str) -> PartyId {
        PartyId::new("DE", id).expect("a valid party")
    }

    fn settled(answers: &[(&str, bool)]) -> Result<PartyId, Unsettled> {
        let answers: Vec<(PartyId, bool)> = answers
            .iter()
            .map(|(id, allowed)| (party(id), *allowed))
            .collect();
        settle(answers.iter().map(|(party, allowed)| (party, *allowed)))
    }

    // 064-the-estate-among-others/SR-448
    #[test]
    fn sr_448_the_one_holder_that_allowed_it_is_the_card() {
        assert_eq!(settled(&[("AAA", false), ("BBB", true)]), Ok(party("BBB")));
        assert_eq!(settled(&[("AAA", true), ("BBB", false)]), Ok(party("AAA")));
    }

    // 064-the-estate-among-others/SR-448
    #[test]
    fn sr_448_two_that_allowed_it_name_nobody() {
        assert_eq!(
            settled(&[("AAA", true), ("BBB", true)]),
            Err(Unsettled::Several)
        );
    }

    // 064-the-estate-among-others/SR-448
    #[test]
    fn sr_448_none_that_allowed_it_names_nobody() {
        assert_eq!(
            settled(&[("AAA", false), ("BBB", false)]),
            Err(Unsettled::Nobody)
        );
        assert_eq!(settled(&[]), Err(Unsettled::Nobody));
    }

    // 064-the-estate-among-others/SR-448
    #[test]
    fn sr_448_three_holders_settle_like_two() {
        assert_eq!(
            settled(&[("AAA", false), ("BBB", false), ("CCC", true)]),
            Ok(party("CCC"))
        );
        assert_eq!(
            settled(&[("AAA", true), ("BBB", false), ("CCC", true)]),
            Err(Unsettled::Several)
        );
        assert_eq!(
            settled(&[("AAA", false), ("BBB", false), ("CCC", false)]),
            Err(Unsettled::Nobody)
        );
    }
}
