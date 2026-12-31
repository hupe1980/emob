//! Errors of finding the key for a signed record and checking against it.
//!
//! Reading a record and checking its ECDSA signature fail with [`ocmf::ParseError`] and
//! [`ocmf::VerifyError`]. The errors here are about which key belongs to this charge
//! point.

/// A record whose signing component could not be resolved to a key that was valid when
/// the record was signed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum KeyLookupError {
    /// No key is registered for the signing component the record names.
    #[error("no public key is registered for signing component {component}")]
    NoKeyForComponent {
        /// The component that was looked up.
        component: String,
    },

    /// A key is registered for the component, and none of its windows covers the instant
    /// the record was signed at.
    ///
    /// Usually a meter exchange whose new key was not registered.
    /// [`Self::NoKeyForComponent`] means nothing is registered at all.
    #[error(
        "a public key is registered for signing component {component} but none of its validity \
         windows covers {at}: {windows}"
    )]
    NoKeyValidAt {
        /// The component the record identifies.
        component: String,
        /// The instant the key was needed for.
        at: time::OffsetDateTime,
        /// The windows the registry does hold, so the gap is visible.
        windows: String,
    },

    /// The record names no signing component at all, so no key can be found.
    ///
    /// `[OCMF §Relation of Serial Numbers]` gives four: a gateway-and-meter pair, a meter
    /// serial, a gateway serial, or the charge point's own id.
    #[error(
        "the record names no signing component: none of a meter serial, a gateway serial or a \
         charge point id is present"
    )]
    NoSigningComponent,

    /// A record that could not be read at all, so there was nothing to look up.
    #[error("the record could not be read: {0}")]
    Unreadable(#[from] ocmf::ParseError),
}

/// Any failure on the path from finding the key to checking the signature.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EichrechtError {
    /// The key could not be found — see [`KeyLookupError`].
    #[error(transparent)]
    Key(#[from] KeyLookupError),

    /// The key was found and the signature did not check out, or could not be
    /// checked — see [`ocmf::VerifyError`].
    #[error(transparent)]
    Signature(#[from] ocmf::VerifyError),

    /// The record could not be read.
    #[error(transparent)]
    Parse(#[from] ocmf::ParseError),
}
