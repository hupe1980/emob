//! Whether a certificate on a validated path has been withdrawn.
//!
//! `iso15118::pnc::pki::validate` fetches no OCSP response and no CRL, and requires none
//! for contract and OEM provisioning chains. `[OPCP §Provisioning Certificate Pool]`
//! does:
//!
//! > 3. Verifies the certificate status of each delivered certificate (leaf and
//! >    chain) from it's OCSP responder or CRL.
//!
//! So this crate checks the whole path against a [`RevocationList`] the caller fills. A
//! withdrawn sub-CA withdraws every driver under it.
//!
//! [`Standing`] has four answers, and only the first authorises:
//!
//! * [`Standing::Good`] — a responder said so, recently enough;
//! * [`Standing::Revoked`] — a responder said so;
//! * [`Standing::Unknown`] — this side holds no status for the issuer;
//! * [`Standing::Stale`] — this side holds one that is older than the operator accepts.
//!
//! A withdrawn root refuses the validation and deletes no contract; see
//! [`crate::contract`].

use std::collections::BTreeMap;

use iso15118::pnc::pki::Certificate;

/// What this side can say about one certificate's standing.
///
/// See the module documentation for why there are four of these and not two.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Standing {
    /// A status this side holds, fresh enough to act on, that does not list it.
    Good {
        /// When the status was compiled.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        as_of: time::OffsetDateTime,
    },
    /// A status this side holds lists it as withdrawn.
    Revoked {
        /// When the status was compiled.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        as_of: time::OffsetDateTime,
        /// What the responder gave as the reason, where it gave one.
        reason: Option<String>,
    },
    /// This side holds no status for the issuer at all. Not good.
    Unknown,
    /// This side holds a status that is older than the caller accepts, so it may miss a
    /// later withdrawal.
    Stale {
        /// When the status was compiled.
        #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
        as_of: time::OffsetDateTime,
        /// How far past the freshness bound it is.
        #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::duration_seconds"))]
        overdue_by: time::Duration,
    },
}

impl Standing {
    /// Whether this standing authorises anything. Only [`Self::Good`] does.
    #[must_use]
    pub const fn is_good(&self) -> bool {
        matches!(self, Self::Good { .. })
    }
}

impl core::fmt::Display for Standing {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Good { as_of } => write!(f, "not withdrawn, on a status compiled at {as_of}"),
            Self::Revoked {
                as_of,
                reason: Some(reason),
            } => write!(f, "withdrawn ({reason}), on a status compiled at {as_of}"),
            Self::Revoked {
                as_of,
                reason: None,
            } => {
                write!(f, "withdrawn, on a status compiled at {as_of}")
            }
            Self::Unknown => f.write_str(
                "no revocation status is held for its issuer at all: a certificate nobody can \
                 vouch for is not one to read as good [OPCP §Provisioning Certificate Pool]",
            ),
            Self::Stale { as_of, overdue_by } => write!(
                f,
                "the only status held for its issuer was compiled at {as_of}, {} minutes past \
                 what this side vouches for: a stale list is not evidence that a contract \
                 cancelled since is still good",
                overdue_by.whole_minutes()
            ),
        }
    }
}

/// The withdrawals one issuer has published, and when it published them.
///
/// Per issuer, because a serial number is unique only inside one issuer. Keyed on the
/// issuer's distinguished name as the certificate's DER, not on a rendering of it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Withdrawals {
    /// When this status was compiled — a status is a claim about an instant.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub as_of: time::OffsetDateTime,
    /// The serial numbers this issuer has withdrawn, as the certificates
    /// encode them, each with the reason where the responder gave one.
    pub revoked: BTreeMap<Vec<u8>, Option<String>>,
}

impl Withdrawals {
    /// A status compiled at an instant, listing nothing.
    #[must_use]
    pub fn none_at(as_of: time::OffsetDateTime) -> Self {
        Self {
            as_of,
            revoked: BTreeMap::new(),
        }
    }

    /// …and one serial it lists.
    #[must_use]
    pub fn and(mut self, serial: impl Into<Vec<u8>>, reason: Option<String>) -> Self {
        self.revoked.insert(serial.into(), reason);
        self
    }
}

/// Every issuer this side holds a status for, and how fresh a status has to be.
///
/// The default holds nothing, so every answer is [`Standing::Unknown`] and every
/// validation fails until a responder is connected.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct RevocationList {
    by_issuer: BTreeMap<Vec<u8>, Withdrawals>,
    /// How old a status may be and still be acted on.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::duration_seconds"))]
    fresh_for: time::Duration,
}

/// How old a status may be by default before it stops being evidence: 24 hours. A choice
/// of this crate, since `[OPCP]` states no number; set another with
/// [`RevocationList::fresh_for`].
pub const DEFAULT_FRESHNESS: time::Duration = time::Duration::hours(24);

impl Default for RevocationList {
    fn default() -> Self {
        Self {
            by_issuer: BTreeMap::new(),
            fresh_for: DEFAULT_FRESHNESS,
        }
    }
}

impl RevocationList {
    /// A list holding no status for anybody.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How old a status may be and still be acted on.
    #[must_use]
    pub const fn fresh_for(mut self, window: time::Duration) -> Self {
        self.fresh_for = window;
        self
    }

    /// Take on one issuer's published status.
    ///
    /// `issuer_dn` is the issuer's distinguished name as DER —
    /// `certificate.subject.encoded` of the issuing certificate, or
    /// `certificate.issuer.encoded` of one it issued, which are the same bytes.
    #[must_use]
    pub fn with(mut self, issuer_dn: impl Into<Vec<u8>>, withdrawals: Withdrawals) -> Self {
        self.by_issuer.insert(issuer_dn.into(), withdrawals);
        self
    }

    /// What this side can say about one certificate at an instant.
    ///
    /// A self-issued certificate is asked too: a root can be withdrawn
    /// `[OPCP §Root Certificate Pool]`.
    #[must_use]
    pub fn standing_of(&self, certificate: &Certificate<'_>, at: time::OffsetDateTime) -> Standing {
        let Some(status) = self.by_issuer.get(certificate.issuer.encoded) else {
            return Standing::Unknown;
        };
        let age = at - status.as_of;
        if age > self.fresh_for {
            return Standing::Stale {
                as_of: status.as_of,
                overdue_by: age - self.fresh_for,
            };
        }
        match status.revoked.get(certificate.serial) {
            Some(reason) => Standing::Revoked {
                as_of: status.as_of,
                reason: reason.clone(),
            },
            None => Standing::Good {
                as_of: status.as_of,
            },
        }
    }

    /// The issuers this side holds a status for, in a stable order.
    pub fn issuers(&self) -> impl Iterator<Item = &[u8]> {
        self.by_issuer.keys().map(Vec::as_slice)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::datetime;

    fn at(hours: i64) -> time::OffsetDateTime {
        datetime!(2026-06-01 00:00 UTC) + time::Duration::hours(hours)
    }

    // Which standings authorise, and what each one says. `standing_of` needs a parsed
    // `Certificate` and is tested in `tests/a_contract_is_installed.rs`.

    #[test]
    fn only_good_authorises() {
        // The whole reason there are four of these. A `bool` would have put the
        // two middle cases in whichever half the code was written by, and it is
        // always the half that lets the session start.
        assert!(Standing::Good { as_of: at(0) }.is_good());
        assert!(!Standing::Unknown.is_good());
        assert!(
            !Standing::Stale {
                as_of: at(0),
                overdue_by: time::Duration::hours(1),
            }
            .is_good()
        );
        assert!(
            !Standing::Revoked {
                as_of: at(0),
                reason: Some("keyCompromise".to_owned()),
            }
            .is_good()
        );
    }

    #[test]
    fn every_standing_says_what_it_means_in_a_sentence() {
        assert!(Standing::Unknown.to_string().contains("[OPCP"));
        assert!(
            Standing::Stale {
                as_of: at(0),
                overdue_by: time::Duration::minutes(90),
            }
            .to_string()
            .contains("90 minutes")
        );
        assert!(
            Standing::Revoked {
                as_of: at(0),
                reason: Some("keyCompromise".to_owned()),
            }
            .to_string()
            .contains("keyCompromise")
        );
    }

    #[test]
    fn the_freshness_window_is_the_operators_and_the_constant_is_only_a_default() {
        assert_eq!(
            RevocationList::new().fresh_for,
            DEFAULT_FRESHNESS,
            "a default rather than a rule: `[OPCP]` states no number"
        );
        assert_eq!(
            RevocationList::new()
                .fresh_for(time::Duration::minutes(15))
                .fresh_for,
            time::Duration::minutes(15)
        );
    }

    #[test]
    fn a_list_holding_nothing_is_the_default_and_it_authorises_nobody() {
        // The default knows no issuer, so nothing is authorised.
        assert_eq!(RevocationList::new().issuers().count(), 0);
    }

    #[test]
    fn a_status_is_scoped_to_one_issuer_because_a_serial_is() {
        let issuer = b"MO Sub CA 2 DN".to_vec();
        let list = RevocationList::new().with(
            issuer.clone(),
            Withdrawals::none_at(at(0))
                .and(vec![0x01, 0x02], Some("cessationOfOperation".to_owned())),
        );
        assert_eq!(list.issuers().collect::<Vec<_>>(), vec![issuer.as_slice()]);
    }
}
