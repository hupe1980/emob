//! `tariffd`: the service that publishes a tariff version.
//!
//! Three audiences are owed a charge point's ad-hoc price:
//!
//! - the **driver at the point**, before they start `[AFIR Art. 5(4)]`, over OCPP 2.1's
//!   *Tariff and Cost* block ([`emob_ocpp::to_ocpp`]);
//! - the **roaming partner** that settles against it, over OCPI
//!   ([`emob_roam::ocpi::tariff::to_ocpi`]);
//! - the **national access point** `[AFIR Art. 20(2)(f)]`, over DATEX II
//!   ([`emob_poi::rate::publish`]).
//!
//! Each payload is built from the one [`Tariff`] that rates the CDR; this service decides
//! *when* a version goes out.
//!
//! # Ahead of time
//!
//! The version in force is decided by its own window ([`TariffHistory`]). The price has
//! to be known to end users **before they initiate** a session `[AFIR Art. 5(4)]`, so
//! [`Tariffd::due`] looks **forward** by a lead time.
//!
//! # All three audiences, or none
//!
//! [`Tariffd::prepare`] builds every payload before any of them is sent, and fails as a
//! whole. OCPP 2.1 **refuses** a tariff it cannot state without widening the price
//! against the driver, such as an hourly rate with no exact per-minute spelling.
//! Publishing the other two would quote a price the estate's own stations do not charge.
//!
//! Nothing here opens a socket: the daemons that hold them deliver the payloads.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

pub mod driver;
pub mod http;
use std::collections::BTreeMap;

use emob_core::{Crossing, Note, PartyId, TariffId};
use emob_tariff::{Tariff, TariffFingerprint, TariffHistory};

/// Who is owed a price, and under which duty.
///
/// A Hubject pricing product (`emob_roam::oicp::pricing::to_oicp_product`) is not among
/// them: it states a `MaximumProductChargingPower`, a fact about the estate, and goes to
/// Hubject over OICP.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Audience {
    /// The driver at the point, over OCPP 2.1's *Tariff and Cost* block —
    /// `[AFIR Art. 5(4)]`, the screen the article actually regulates.
    Station,
    /// The national access point, over DATEX II — `[AFIR Art. 20(2)(f)]`.
    NationalAccessPoint,
    /// The roaming partner that will settle against it, over OCPI.
    Partner,
}

impl Audience {
    /// Every audience a version is owed to.
    pub const ALL: [Self; 3] = [Self::Station, Self::NationalAccessPoint, Self::Partner];
}

impl core::fmt::Display for Audience {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Station => "the charge points",
            Self::NationalAccessPoint => "the national access point",
            Self::Partner => "the roaming partner",
        })
    }
}

/// Everything one version has to be sent as, built together.
///
/// Held rather than sent: this crate opens no socket.
#[derive(Debug, Clone)]
pub struct Publication {
    /// Which tariff.
    pub tariff_id: TariffId,
    /// Which version of it, by content — so a redeployment of the same numbers
    /// is the same publication and a silent edit is not.
    pub fingerprint: TariffFingerprint,
    /// The first instant this version is in force. `None` for a version that
    /// has always been.
    pub effective_at: Option<time::OffsetDateTime>,
    /// The structured tariff a 2.1 station displays and selects prices from.
    pub station: ocpp_kit::v2_1::Tariff,
    /// The rate the national access point feed publishes.
    pub national_access_point: emob_poi::Rate,
    /// The tariff a roaming partner re-rates against.
    pub partner: ocpi_kit::v2_3_0::Tariff,
    /// What every crossing could not carry exactly, in one account.
    pub notes: Vec<Note>,
}

/// Why a version could not be prepared for publication.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PublishError {
    /// The tariff is not one this service holds.
    #[error("no tariff {tariff_id} is published by this service")]
    UnknownTariff {
        /// Which one was asked for.
        tariff_id: String,
    },

    /// A charge point cannot be given this tariff without widening the price against the
    /// driver.
    ///
    /// Fatal to the **whole** publication: the other two audiences would quote a price
    /// the estate's own stations do not charge.
    #[error(
        "the charge points cannot be given this version ({0}), so no audience is: publishing the \
         other two would quote a price the estate does not charge"
    )]
    Station(#[source] emob_ocpp::SeamError),

    /// A roaming partner cannot be given this tariff.
    #[error("a roaming partner cannot be given this version ({0}), so no audience is")]
    Partner(#[source] emob_roam::RoamError),

    /// The tariff carries a known **id** and content no version of it has.
    ///
    /// Ids get reused, so a CDR records the fingerprint of what priced it
    /// (`emob_cdr::Cost::tariff_fingerprint`). An edited tariff that is not in the
    /// history is a price no session is ever billed at ([`TariffHistory::in_force_at`]).
    #[error(
        "tariff {tariff_id} is published by this service and no version of it has the \
         content {fingerprint}: publishing it would quote a price no session is rated at"
    )]
    NotAVersion {
        /// Which tariff.
        tariff_id: String,
        /// The content that is not in its history.
        fingerprint: String,
    },
}

/// The service: which tariffs it publishes.
#[derive(Debug, Default)]
pub struct Tariffd {
    histories: BTreeMap<TariffId, TariffHistory>,
}

impl Tariffd {
    /// A service publishing nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Take on a tariff's history.
    ///
    /// [`TariffHistory`] has already refused overlapping windows, an empty one, and a
    /// change that does not land on a settlement-period boundary `[PTB-A 50.7 §3.1.7.2]`.
    pub fn publish(&mut self, history: TariffHistory) {
        self.histories.insert(history.id().clone(), history);
    }

    /// The versions in force at `now` or taking effect within `lead` of it.
    ///
    /// Forward-looking, because the price has to be known to the driver *before* they
    /// initiate a session `[AFIR Art. 5(4)]`.
    #[must_use]
    pub fn due(&self, now: time::OffsetDateTime, lead: time::Duration) -> Vec<&Tariff> {
        let horizon = now + lead;
        self.histories
            .values()
            .flat_map(TariffHistory::versions)
            .filter(|version| {
                // Already over, so nobody is owed it any more.
                version.valid_until.is_none_or(|until| until > now)
                    // …and in force, or about to be.
                    && version.valid_from.is_none_or(|from| from <= horizon)
            })
            .collect()
    }

    /// Build every payload one version has to go out as.
    ///
    /// `at` is the instant the documents are written for: a tariff with time-of-day
    /// elements describes differently at different hours, so a station provisioned at
    /// 21:58 for a price that changes at 22:00 needs the caller to say which.
    ///
    /// # Errors
    ///
    /// [`PublishError::UnknownTariff`], and [`PublishError::Station`] or
    /// [`PublishError::Partner`] where a crossing refuses, which fails the **whole**
    /// publication.
    pub fn prepare(
        &self,
        tariff: &Tariff,
        party: &PartyId,
        at: time::OffsetDateTime,
    ) -> Result<Publication, PublishError> {
        let Some(history) = self.histories.get(&tariff.id) else {
            return Err(PublishError::UnknownTariff {
                tariff_id: tariff.id.to_string(),
            });
        };

        // The name is not the version: a version that is not in the history is a price
        // this estate would publish and never charge.
        let fingerprint = tariff.fingerprint();
        if !history
            .versions()
            .iter()
            .any(|version| version.fingerprint() == fingerprint)
        {
            return Err(PublishError::NotAVersion {
                tariff_id: tariff.id.to_string(),
                fingerprint: fingerprint.short(),
            });
        }

        // Every payload is the domain crate's. Nothing in this service reads a
        // price component, and there is therefore no second computation of a
        // number for the three audiences to disagree about.
        let mut account: Crossing<()> = Crossing::lossless(());

        let station = to_ocpp_payload(tariff, at, &mut account)?;
        let partner = to_partner_payload(tariff, party, at, &mut account)?;
        let (national_access_point, rate_notes) =
            emob_poi::rate::publish(tariff, tariff.id.as_str());
        for note in rate_notes {
            account.note("/nap", note.to_string());
        }

        Ok(Publication {
            tariff_id: tariff.id.clone(),
            fingerprint: tariff.fingerprint(),
            effective_at: tariff.valid_from,
            station,
            national_access_point,
            partner,
            notes: account.notes().to_vec(),
        })
    }

    /// The tariffs this service publishes.
    pub fn tariffs(&self) -> impl Iterator<Item = &TariffId> {
        self.histories.keys()
    }

    /// Every version of one tariff.
    #[must_use]
    pub fn history(&self, id: &str) -> Option<&TariffHistory> {
        self.histories
            .iter()
            .find(|(held, _)| held.as_str() == id)
            .map(|(_, history)| history)
    }
}

/// The station payload, with its account folded in.
fn to_ocpp_payload(
    tariff: &Tariff,
    at: time::OffsetDateTime,
    account: &mut Crossing<()>,
) -> Result<ocpp_kit::v2_1::Tariff, PublishError> {
    let crossed = emob_ocpp::to_ocpp(tariff, at).map_err(PublishError::Station)?;
    account.absorb_notes("/station", crossed.notes().to_vec());
    Ok(crossed.into_value_discarding_notes())
}

/// The partner payload, with its account folded in.
fn to_partner_payload(
    tariff: &Tariff,
    party: &PartyId,
    at: time::OffsetDateTime,
    account: &mut Crossing<()>,
) -> Result<ocpi_kit::v2_3_0::Tariff, PublishError> {
    let crossed =
        emob_roam::ocpi::tariff::to_ocpi(tariff, party, at).map_err(PublishError::Partner)?;
    account.absorb_notes("/partner", crossed.notes().to_vec());
    Ok(crossed.into_value_discarding_notes())
}
