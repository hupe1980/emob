//! The Plug & Charge pools this platform is connected to, and the trust anchors each
//! publishes.
//!
//! A platform can be in several ecosystems, and `[V2G2-925]` ties a certificate to the
//! right one:
//!
//! > \[a leaf\] shall be treated as invalid, if the trust anchor at the end of
//! > the chain does not match the specific root certificate required for a
//! > certain use.
//!
//! So there is no global anchor set. [`PoolRegistry::validate_in`] takes the pool by name
//! and reads only that pool's anchors.
//!
//! # The anchors carry windows
//!
//! An anchor's window says when this side trusted that root, which a later dispute asks.
//! A window that covers no instant is refused. It is separate from the certificate's own
//! `notBefore` and `notAfter`, which the path validation checks for every certificate on
//! the path.

use std::collections::BTreeMap;

use iso15118::pnc::pki::{Certificate, Curve, Policy, Profile, Validated};

use crate::verify::Curves;
use crate::{PncError, RevocationList, Standing};

/// The name of a Plug & Charge ecosystem this platform is connected to, such as
/// `hubject-ccp`. A string, because the set is the operator's.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(transparent))]
pub struct PoolId(String);

impl PoolId {
    /// Name a pool.
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl core::fmt::Display for PoolId {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for PoolId {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

/// Which ISO 15118 generation's rules a chain is judged under.
///
/// The caller names it from the protocol the session negotiated (OCPP 2.x sends
/// `iso15118SchemaVersion` beside the chain). Do not infer it from the leaf: whoever
/// minted the leaf could then choose the weaker rules. A Plug & Charge point supports
/// both from 01.01.2027 `[DA-656 Anh. 2.1.2]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Generation {
    /// ISO 15118-2: secp256r1 throughout `[V2G2-007]`.
    Iso2,
    /// ISO 15118-20 with Amd 1: secp521r1 with `ecdsa-with-SHA512` or Ed448
    /// (`iso15118`'s `Rules::Iso20`), Annex B's extensions only, every certificate inside its
    /// issuer's validity.
    Iso20,
}

impl Generation {
    /// The kit's policy for a profile under this generation.
    const fn policy(self, profile: Profile) -> Policy {
        match self {
            Self::Iso2 => Policy::iso2(profile),
            Self::Iso20 => Policy::iso20(profile),
        }
    }
}

impl core::fmt::Display for Generation {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Iso2 => "ISO 15118-2",
            Self::Iso20 => "ISO 15118-20",
        })
    }
}

/// One root this side has decided to trust, and when it decided.
///
/// The window is private, so that [`Self::between`] can refuse one that covers no
/// instant.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct TrustAnchor {
    /// The certificate, DER.
    pub der: Vec<u8>,
    /// How this side came by it. `[OPCP §Root Certificate Pool]` delivers a root by
    /// *"signed email, SFTP, OFTP2 or similar"*; say which.
    pub provenance: String,
    /// The first instant this side accepts it. `None` for *"as long as this
    /// registry has existed"*.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339::option"))]
    from: Option<time::OffsetDateTime>,
    /// The instant from which it is no longer accepted. `None` for open.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339::option"))]
    until: Option<time::OffsetDateTime>,
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for TrustAnchor {
    /// Through [`TrustAnchor::between`], which refuses an empty window.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        struct Wire {
            der: Vec<u8>,
            provenance: String,
            #[serde(with = "time::serde::rfc3339::option")]
            from: Option<time::OffsetDateTime>,
            #[serde(with = "time::serde::rfc3339::option")]
            until: Option<time::OffsetDateTime>,
        }
        let wire = Wire::deserialize(deserializer)?;
        Self::between(wire.der, wire.provenance, wire.from, wire.until)
            .map_err(serde::de::Error::custom)
    }
}

impl TrustAnchor {
    /// An anchor this side trusts for as long as the registry holds it.
    #[must_use]
    pub fn unbounded(der: impl Into<Vec<u8>>, provenance: impl Into<String>) -> Self {
        Self {
            der: der.into(),
            from: None,
            until: None,
            provenance: provenance.into(),
        }
    }

    /// The same, inside a half-open window.
    ///
    /// # Errors
    ///
    /// [`PncError::EmptyAnchorWindow`] where the window covers no instant.
    pub fn between(
        der: impl Into<Vec<u8>>,
        provenance: impl Into<String>,
        from: Option<time::OffsetDateTime>,
        until: Option<time::OffsetDateTime>,
    ) -> Result<Self, PncError> {
        if let (Some(from), Some(until)) = (from, until)
            && from >= until
        {
            return Err(PncError::EmptyAnchorWindow { from, until });
        }
        Ok(Self {
            der: der.into(),
            from,
            until,
            provenance: provenance.into(),
        })
    }

    /// The first instant this side accepts it, where there is one.
    #[must_use]
    pub const fn from(&self) -> Option<time::OffsetDateTime> {
        self.from
    }

    /// The instant from which it is no longer accepted, where there is one.
    #[must_use]
    pub const fn until(&self) -> Option<time::OffsetDateTime> {
        self.until
    }

    /// Whether this side trusted the anchor at an instant.
    #[must_use]
    pub fn trusted_at(&self, at: time::OffsetDateTime) -> bool {
        self.from.is_none_or(|from| at >= from) && self.until.is_none_or(|until| at < until)
    }
}

/// One Plug & Charge ecosystem, and the roots it publishes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Pool {
    anchors: Vec<TrustAnchor>,
}

impl Pool {
    /// A pool with no anchors yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a root this pool publishes.
    #[must_use]
    pub fn with(mut self, anchor: TrustAnchor) -> Self {
        self.anchors.push(anchor);
        self
    }

    /// The anchors this side trusted at an instant.
    pub fn anchors_at(&self, at: time::OffsetDateTime) -> impl Iterator<Item = &TrustAnchor> {
        self.anchors.iter().filter(move |a| a.trusted_at(at))
    }

    /// Every anchor, whether or not its window is open.
    #[must_use]
    pub fn anchors(&self) -> &[TrustAnchor] {
        &self.anchors
    }
}

/// Every pool this platform is connected to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PoolRegistry {
    pools: BTreeMap<String, Pool>,
}

impl PoolRegistry {
    /// A registry connected to nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Connect a pool.
    #[must_use]
    pub fn with(mut self, id: impl Into<PoolId>, pool: Pool) -> Self {
        self.pools.insert(id.into().0, pool);
        self
    }

    /// One pool, by name.
    #[must_use]
    pub fn pool(&self, id: &PoolId) -> Option<&Pool> {
        self.pools.get(&id.0)
    }

    /// The pools this platform is connected to, in a stable order.
    pub fn pools(&self) -> impl Iterator<Item = PoolId> {
        self.pools.keys().map(|name| PoolId(name.clone()))
    }

    /// Validate a certificate chain inside one pool.
    ///
    /// `chain` is DER, leaf first, then its intermediates: the order of a
    /// `CertificateChainType`. `generation` is the protocol the session negotiated (see
    /// [`Generation`]). `at` is the instant to judge against.
    ///
    /// It establishes an unbroken path of signatures to a root this pool publishes and
    /// this side trusted at `at`, with every certificate inside its validity and meeting
    /// its Annex F profile, and none of them revoked according to `revocations`; see
    /// [`crate::revocation`].
    ///
    /// # Errors
    ///
    /// [`PncError::UnknownPool`] for a pool that is not connected.
    /// [`PncError::NoTrustedAnchor`] where the pool publishes roots and this side trusted
    /// none of them at `at`: a configuration fault. [`PncError::UnsupportedAlgorithm`]
    /// for a leaf on a curve this build or this generation does not take: Ed448 always,
    /// anything but secp256r1 under -2. [`PncError::Chain`] for everything the path
    /// validation refuses, and [`PncError::Revoked`] where the supplied status does not
    /// say good.
    pub fn validate_in<'a>(
        &'a self,
        pool: &PoolId,
        chain: &[&'a [u8]],
        profile: Profile,
        generation: Generation,
        at: time::OffsetDateTime,
        revocations: &RevocationList,
    ) -> Result<Validated<'a>, PncError> {
        let connected = self.pool(pool).ok_or_else(|| PncError::UnknownPool {
            pool: pool.clone(),
            connected: self.pools().map(|p| p.0).collect(),
        })?;

        // Public anchors: an OPCP pool roots the public V2G PKI. For contract and OEM
        // provisioning chains the kit requires no revocation status ([V2G2-693]), so it
        // gets no evidence, and the check below decides.
        let anchors: Vec<iso15118::pnc::pki::TrustAnchor<'a>> = connected
            .anchors_at(at)
            .map(|anchor| iso15118::pnc::pki::TrustAnchor::public(&anchor.der, &anchor.provenance))
            .collect();
        if anchors.is_empty() {
            return Err(PncError::NoTrustedAnchor {
                pool: pool.clone(),
                at,
                held: connected.anchors.len(),
            });
        }

        refuse_algorithm(pool, chain, generation)?;

        let validated = iso15118::pnc::pki::validate(
            chain,
            &iso15118::pnc::pki::TrustAnchors::new(&anchors),
            generation.policy(profile),
            &iso15118::pnc::pki::Evidence::none(),
            at.unix_timestamp(),
            &Curves,
        )
        .map_err(|refusal| PncError::Chain {
            pool: pool.clone(),
            refusal,
        })?;

        // The whole path, leaf and intermediates: *"verifies the certificate status of
        // each delivered certificate (leaf and chain) from it's OCSP responder or CRL"*
        // `[OPCP §Provisioning Certificate Pool]`. A withdrawn sub-CA withdraws every
        // contract under it.
        let path = core::iter::once(&validated.leaf).chain(validated.intermediates.iter());
        for certificate in path {
            match revocations.standing_of(certificate, at) {
                Standing::Good { .. } => {}
                other => {
                    return Err(PncError::Revoked {
                        subject: subject_of(certificate),
                        standing: Box::new(other),
                    });
                }
            }
        }
        Ok(validated)
    }
}

/// The curves this build verifies, judged on the leaf before the kit runs.
///
/// The kit refuses a -2 or mixed-curve chain under -20 rules itself. Two refusals are
/// this side's:
///
/// - **Ed448**, under either generation. The kit admits it under -20, but this
///   workspace's `RustCrypto` generation has no verifier, and the chain would come back
///   as a bad signature.
/// - **Anything but secp256r1 under -2** `[V2G2-007]`. A secp521r1 chain judged as -2 is
///   a -20 chain escaping -20's rules.
///
/// A leaf that does not parse is left to the kit, which names it.
fn refuse_algorithm(
    pool: &PoolId,
    chain: &[&[u8]],
    generation: Generation,
) -> Result<(), PncError> {
    let Some(curve) = chain
        .first()
        .and_then(|leaf| Certificate::parse(leaf).ok())
        .map(|leaf| leaf.curve)
    else {
        return Ok(());
    };
    let refusal = match (curve, generation) {
        (Curve::Ed448, _) => {
            Some("this build verifies no Ed448 signature: refused rather than skipped")
        }
        (Curve::P256, _) | (_, Generation::Iso20) => None,
        (_, Generation::Iso2) => Some("ISO 15118-2 has secp256r1 only [V2G2-007]"),
    };
    match refusal {
        None => Ok(()),
        Some(reason) => Err(PncError::UnsupportedAlgorithm {
            pool: pool.clone(),
            generation,
            curve: format!("{curve:?}"),
            reason,
        }),
    }
}

/// A certificate's subject, for a message a person reads.
fn subject_of(certificate: &Certificate<'_>) -> String {
    certificate
        .subject
        .common_name
        .unwrap_or("a certificate with no Common Name")
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    #[test]
    fn an_anchor_window_that_covers_no_instant_is_refused_at_construction() {
        // A window that covers no instant is refused.
        let error = TrustAnchor::between(
            vec![0x30],
            "signed email, 2026-01",
            Some(datetime!(2026-06-01 00:00 UTC)),
            Some(datetime!(2026-01-01 00:00 UTC)),
        )
        .expect_err("a reversed window");
        assert!(
            matches!(error, PncError::EmptyAnchorWindow { .. }),
            "{error}"
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn nothing_reaches_an_anchor_window_past_its_own_constructor() {
        // `Deserialize` refuses an empty window as `between` does.
        let good = r#"{"der":[48],"provenance":"OFTP2","from":"2026-01-01T00:00:00Z","until":"2027-01-01T00:00:00Z"}"#;
        let anchor: TrustAnchor = serde_json::from_str(good).expect("a window with an inside");
        assert_eq!(anchor.from(), Some(datetime!(2026-01-01 00:00 UTC)));

        let reversed = r#"{"der":[48],"provenance":"OFTP2","from":"2027-01-01T00:00:00Z","until":"2026-01-01T00:00:00Z"}"#;
        assert!(
            serde_json::from_str::<TrustAnchor>(reversed).is_err(),
            "a derive would have restored this one"
        );
    }

    #[test]
    fn an_anchor_is_trusted_inside_its_own_window_and_not_outside_it() {
        let anchor = TrustAnchor::between(
            vec![0x30],
            "OFTP2, 2026-01",
            Some(datetime!(2026-01-01 00:00 UTC)),
            Some(datetime!(2027-01-01 00:00 UTC)),
        )
        .expect("a window with an inside");
        assert!(!anchor.trusted_at(datetime!(2025-12-31 23:59 UTC)));
        assert!(anchor.trusted_at(datetime!(2026-06-01 00:00 UTC)));
        // Half-open at the far end: the first instant outside is outside.
        assert!(!anchor.trusted_at(datetime!(2027-01-01 00:00 UTC)));
    }

    #[test]
    fn a_pool_nobody_connected_names_the_ones_that_are() {
        let registry = PoolRegistry::new().with("hubject-ccp", Pool::new());
        let error = registry
            .validate_in(
                &PoolId::new("some-other-ecosystem"),
                &[&[0x30][..]],
                Profile::ContractCertificate,
                Generation::Iso2,
                datetime!(2026-06-01 00:00 UTC),
                &RevocationList::default(),
            )
            .expect_err("no such pool");
        assert!(
            matches!(&error, PncError::UnknownPool { connected, .. } if connected == &["hubject-ccp".to_owned()]),
            "{error}"
        );
    }

    #[test]
    fn a_pool_whose_anchors_are_all_outside_their_windows_is_a_configuration_fault() {
        // Distinguished from a bad certificate on purpose: the remedy is to
        // load a root, not to go and ask a driver for another card.
        let pool = Pool::new().with(
            TrustAnchor::between(
                vec![0x30],
                "expired trust decision",
                None,
                Some(datetime!(2026-01-01 00:00 UTC)),
            )
            .expect("a window with an inside"),
        );
        let registry = PoolRegistry::new().with("hubject-ccp", pool);
        let error = registry
            .validate_in(
                &PoolId::new("hubject-ccp"),
                &[&[0x30][..]],
                Profile::ContractCertificate,
                Generation::Iso2,
                datetime!(2026-06-01 00:00 UTC),
                &RevocationList::default(),
            )
            .expect_err("no anchor is trusted at that instant");
        assert!(
            matches!(error, PncError::NoTrustedAnchor { held: 1, .. }),
            "{error}"
        );
    }
}
