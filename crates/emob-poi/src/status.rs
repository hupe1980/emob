//! What a point is doing now, and what the register allows it to publish.
//!
//! Operational status and availability are dynamic data an operator publishes through the
//! national access point `[AFIR Art. 20(2)(f)]`.
//!
//! `[LSV26 §4(1)]` makes commissioning and decommissioning notifiable, so the register
//! knows each point's [`Lifecycle`]. `[DATEX-II-Profil Tab. B.45]` has `planned` for a
//! point before commissioning and `removed` for a discontinued one, and a point in one of
//! these states can publish nothing else.

use crate::error::{PoiError, Result};

/// Where a point is in the `[LSV26 §4]` register.
///
/// A change of operator is not a state, since the point keeps operating; it is a notice
/// in [`emob_core::Registration`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Lifecycle {
    /// Built, or being built, before commissioning. No notice is due:
    /// `[LSV26 §4(1) Nr. 1]` runs its deadline from commissioning.
    Planned,
    /// Commissioned and in service.
    #[default]
    Operating,
    /// Taken out of service `[LSV26 §4(1) Nr. 2]`.
    Decommissioned,
}

impl Lifecycle {
    /// A short stable name, for a log line or an error.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Planned => "planned",
            Self::Operating => "operating",
            Self::Decommissioned => "decommissioned",
        }
    }

    /// The only status a point in this state may publish, when there is one. `None` for
    /// `Operating`, whose status is a live fact.
    #[must_use]
    pub const fn forced_status(self) -> Option<PointStatus> {
        match self {
            Self::Planned => Some(PointStatus::Planned),
            Self::Operating => None,
            Self::Decommissioned => Some(PointStatus::Removed),
        }
    }
}

/// What a point is doing: the operational literals of `[DATEX-II-Profil Tab. B.45]`.
///
/// Keep all of them: a blocked bay reported as `outOfOrder` sends a technician to a
/// working charger.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PointStatus {
    /// No current authoritative status, including an offline source (profile table B.45).
    Unknown,
    /// Not occupied, energy available, usable.
    Available,
    /// Physically unreachable — a car parked across it.
    Blocked,
    /// In use, charging.
    Charging,
    /// Faulty.
    Faulted,
    /// Inactive or unavailable.
    Inoperative,
    /// In use; may or may not be charging.
    Occupied,
    /// Out of order.
    OutOfOrder,
    /// No energy available, short term.
    OutOfStock,
    /// Planned, will operate soon.
    Planned,
    /// Discontinued or removed.
    Removed,
    /// Reserved for a customer.
    Reserved,
    /// No energy available, longer term.
    Unavailable,
}

impl PointStatus {
    /// The spelling `[DATEX-II-Profil Tab. B.45]` uses.
    #[must_use]
    pub const fn as_profile_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Available => "available",
            Self::Blocked => "blocked",
            Self::Charging => "charging",
            Self::Faulted => "faulted",
            Self::Inoperative => "inoperative",
            Self::Occupied => "occupied",
            Self::OutOfOrder => "outOfOrder",
            Self::OutOfStock => "outOfStock",
            Self::Planned => "planned",
            Self::Removed => "removed",
            Self::Reserved => "reserved",
            Self::Unavailable => "unavailable",
        }
    }

    /// The status a station's OCPP connector word reports, in 1.6 and 2.x (`Available`,
    /// `Charging`, `Preparing`, `SuspendedEV`, `Faulted`, …). `None` for an unknown word,
    /// which a caller reads as [`PointStatus::Unknown`].
    #[must_use]
    pub fn from_ocpp(word: &str) -> Option<Self> {
        Some(match word {
            "Available" => Self::Available,
            "Charging" => Self::Charging,
            "Occupied" | "Preparing" | "Finishing" | "SuspendedEV" | "SuspendedEVSE" => {
                Self::Occupied
            }
            "Reserved" => Self::Reserved,
            "Faulted" => Self::Faulted,
            "Unavailable" => Self::Unavailable,
            _ => return None,
        })
    }

    /// The status [`as_profile_str`](Self::as_profile_str) spells `word` as.
    #[must_use]
    pub fn from_profile_str(word: &str) -> Option<Self> {
        [
            Self::Unknown,
            Self::Available,
            Self::Blocked,
            Self::Charging,
            Self::Faulted,
            Self::Inoperative,
            Self::Occupied,
            Self::OutOfOrder,
            Self::OutOfStock,
            Self::Planned,
            Self::Removed,
            Self::Reserved,
            Self::Unavailable,
        ]
        .into_iter()
        .find(|status| status.as_profile_str() == word)
    }

    /// Whether a route planner may send a driver here for a free socket.
    #[must_use]
    pub const fn invites_a_driver(self) -> bool {
        matches!(self, Self::Available)
    }
}

/// A [`PointStatus`] the register permits.
///
/// Only [`ChargingPoint::report`] builds one. It reads the lifecycle off the point, so a
/// caller cannot state one that fits the status.
///
/// [`ChargingPoint::report`]: crate::site::ChargingPoint::report
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    status: PointStatus,
}

impl Report {
    /// A status a point in this lifecycle state may publish. Crate-private: see the type.
    ///
    /// # Errors
    ///
    /// [`PoiError::StatusContradictsRegister`] when the register says the point is not
    /// operating and the status says otherwise. The profile's schema would accept the
    /// document.
    pub(crate) fn checked(point: &str, lifecycle: Lifecycle, status: PointStatus) -> Result<Self> {
        match lifecycle.forced_status() {
            Some(required) if required != status => Err(PoiError::StatusContradictsRegister {
                point: point.to_owned(),
                lifecycle: lifecycle.as_str(),
                status: status.as_profile_str(),
            }),
            _ => Ok(Self { status }),
        }
    }

    /// What the feed will say.
    #[must_use]
    pub const fn status(&self) -> PointStatus {
        self.status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::site::{ChargingPoint, Connector, ConnectorType, Facility};
    use emob_core::EvseId;
    use rust_decimal::Decimal;

    /// A point in the register, in one lifecycle state. The tests go through
    /// `ChargingPoint::report`, the path a published feed takes.
    fn point(lifecycle: Lifecycle) -> ChargingPoint {
        let mut point = ChargingPoint::new(
            Facility::new("DE*ABC*E00001"),
            EvseId::parse("DE*ABC*E00001").unwrap(),
            Connector::new(ConnectorType::Iec62196T2Combo, Decimal::from(150)),
        );
        point.lifecycle = lifecycle;
        point
    }

    #[test]
    fn an_ocpp_word_and_a_profile_word_name_one_status() {
        assert_eq!(
            PointStatus::from_ocpp("SuspendedEV"),
            Some(PointStatus::Occupied)
        );
        assert_eq!(PointStatus::from_ocpp("Bogus"), None);
        for word in ["available", "outOfOrder", "unknown", "reserved"] {
            let status = PointStatus::from_profile_str(word).unwrap();
            assert_eq!(status.as_profile_str(), word);
        }
        assert_eq!(PointStatus::from_profile_str("Available"), None);
    }

    #[test]
    fn a_decommissioned_point_cannot_be_published_as_available() {
        // A schema validator would accept this.
        let removed = point(Lifecycle::Decommissioned);
        assert!(matches!(
            removed.report(PointStatus::Available),
            Err(PoiError::StatusContradictsRegister { .. })
        ));

        // The register's own answer is admissible, and it is the only one.
        assert!(removed.report(PointStatus::Removed).is_ok());
    }

    #[test]
    fn a_planned_point_is_planned_and_not_merely_unavailable() {
        // `unavailable` and `outOfOrder` both read as "come back later" to a
        // route planner. `planned` reads as "this does not exist yet", which is
        // the true statement and the one a map should draw differently.
        let planned = point(Lifecycle::Planned);
        assert!(matches!(
            planned.report(PointStatus::Unavailable),
            Err(PoiError::StatusContradictsRegister { .. })
        ));
        assert!(planned.report(PointStatus::Planned).is_ok());
    }

    #[test]
    fn an_operating_point_may_say_anything_because_the_register_does_not_know() {
        let operating = point(Lifecycle::Operating);
        for status in [
            PointStatus::Available,
            PointStatus::Charging,
            PointStatus::Faulted,
            PointStatus::OutOfOrder,
            PointStatus::Reserved,
        ] {
            assert!(operating.report(status).is_ok(), "{status:?}");
        }
    }

    #[test]
    fn there_is_no_way_to_state_a_status_without_a_point_to_check_it_against() {
        // `Report` has no public constructor: the same status stops being publishable
        // when the point's register entry changes.
        let mut p = point(Lifecycle::Operating);
        assert!(p.report(PointStatus::Available).is_ok());
        p.lifecycle = Lifecycle::Decommissioned;
        assert!(
            p.report(PointStatus::Available).is_err(),
            "the status did not move; the register did"
        );
    }

    #[test]
    fn only_available_invites_a_driver() {
        // `occupied` and `charging` mean the point works and is busy; only `available`
        // promises a free socket.
        assert!(PointStatus::Available.invites_a_driver());
        for busy in [
            PointStatus::Charging,
            PointStatus::Occupied,
            PointStatus::Reserved,
            PointStatus::Blocked,
            PointStatus::Removed,
        ] {
            assert!(!busy.invites_a_driver(), "{busy:?}");
        }
    }
}
