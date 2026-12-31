//! How strongly a session was tied to a person, on an ordered scale.
//!
//! Two records make that claim: the session knows which mechanism authorised it, and the
//! signed meter record states how the user was identified `[OCMF Tab. 11]`. Both use this
//! scale, so they can be compared; when they disagree, believe the signed one.
//!
//! OCMF's error levels (`MISMATCH`, `INVALID`, `OUTDATED`, `UNKNOWN`) are not on the
//! scale: a rejected certificate is a failure, not a weak assignment. `emob-eichrecht`
//! reports them as findings.

/// How strongly a user was tied to a session, ordered weakest to strongest.
///
/// The levels of `[OCMF Tab. 11]` without the error states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum IdentificationStrength {
    /// No assignment: `IS: false`, or `IL: NONE`. The default.
    #[default]
    None,
    /// Unsecured — a bare RFID UID, a MAC address.
    Hearsay,
    /// A backend vouched for it.
    Trusted,
    /// The signature component verified it by special measures.
    Verified,
    /// A cryptographic signature certifies the assignment.
    Certified,
    /// A secure feature established it — a secure card, Plug & Charge.
    Secure,
}

impl core::fmt::Display for IdentificationStrength {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::None => "none",
            Self::Hearsay => "hearsay",
            Self::Trusted => "trusted",
            Self::Verified => "verified",
            Self::Certified => "certified",
            Self::Secure => "secure",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_is_ordered_and_none_is_the_floor() {
        assert!(IdentificationStrength::Secure > IdentificationStrength::Certified);
        assert!(IdentificationStrength::Certified > IdentificationStrength::Verified);
        assert!(IdentificationStrength::Verified > IdentificationStrength::Trusted);
        assert!(IdentificationStrength::Trusted > IdentificationStrength::Hearsay);
        assert!(IdentificationStrength::Hearsay > IdentificationStrength::None);
        assert_eq!(
            IdentificationStrength::default(),
            IdentificationStrength::None,
            "a claim nobody made is the weakest claim"
        );
    }

    #[test]
    fn strengths_render_as_prose() {
        assert_eq!(IdentificationStrength::Secure.to_string(), "secure");
        assert_eq!(IdentificationStrength::None.to_string(), "none");
    }
}
