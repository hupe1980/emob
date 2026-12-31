//! What an OCPI crossing cost.
//!
//! The type is [`emob_core::Crossing`], shared with the other wires. This module adds the
//! losses `ocpi-kit` reports when it downgrades a 2.3.0 object to 2.2.1: [`Lossy`] names each
//! one by JSON Pointer, and [`AbsorbLossy::absorb`] adds them to the same account.
//!
//! `ocpi-kit`'s pointers address its source object, because a lost field has no place in the
//! target. They are therefore prefixed with the object they came from.

pub use emob_core::crossing::{Crossing, Note};
use ocpi_kit::convert::Lossy;

/// Folding `ocpi-kit`'s version-downgrade account into a [`Crossing`]'s. An extension trait,
/// because [`Crossing`] is shared by all wires and [`Lossy`] belongs to one.
pub trait AbsorbLossy {
    /// Fold in what a version crossing cost, as `ocpi-kit` reported it.
    ///
    /// `prefix` is prepended to each pointer and says which object the loss was in. Without it, a
    /// page of twenty CDRs would give twenty notes on `/total_cost`.
    fn absorb(&mut self, prefix: &str, lossy: &Lossy);
}

impl<T> AbsorbLossy for Crossing<T> {
    fn absorb(&mut self, prefix: &str, lossy: &Lossy) {
        self.absorb_notes(
            prefix,
            lossy
                .into_iter()
                .map(|loss| Note::new(loss.pointer.clone(), loss.reason.clone())),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_crossings_account_merges_into_this_one() {
        // A 2.2.1 partner gets one report, not two half-reports.
        let mut multi = ocpi_kit::v2_3_0::Price::new("5.00".parse().unwrap());
        multi
            .taxes
            .push(ocpi_kit::v2_3_0::TaxAmount::new("GST", None, "0.25".parse().unwrap()).unwrap());
        multi
            .taxes
            .push(ocpi_kit::v2_3_0::TaxAmount::new("QST", None, "0.50".parse().unwrap()).unwrap());
        let downgraded = ocpi_kit::convert::Downgrade::<ocpi_kit::v2_2_1::Price>::downgrade(multi);
        assert!(!downgraded.lossy.is_empty());

        let mut crossing = Crossing::lossless(());
        crossing.absorb("/total_cost", &downgraded.lossy);
        assert!(!crossing.is_lossless());
        assert!(
            crossing.notes()[0].pointer.starts_with("/total_cost"),
            "a merged note has to say which object it came from: {}",
            crossing.notes()[0]
        );
    }
}
