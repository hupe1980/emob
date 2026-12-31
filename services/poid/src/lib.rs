//! `poid`: the service that publishes an operator's charge points.
//!
//! `[AFIR Art. 20(2)]` makes an operator's static and dynamic point data available free
//! of charge through the national access point, and `[AFIR Art. 20(3)]` makes the API
//! registered there free and unrestricted. In Germany the format is the **DATEX II
//! Recharging profile**, mandatory from 14.04.2026 `[DATEX-II-Profil]`.
//!
//! The documents are [`emob_poi`]'s. This service decides *when* a snapshot goes out,
//! *which* dynamic updates have accumulated since the last one, and records *whether the
//! access point took it*.
//!
//! - **[`Poid::snapshot`]** builds the table and first asks [`Feed::check`]. It refuses a
//!   station whose power claim contradicts its own points, and a rate published at a site
//!   on a different clock: a `22:00` night price written in `Europe/Berlin` starts an
//!   hour late in `Europe/Lisbon`.
//! - **[`Poid::status`]** builds a change. It addresses a facility at the version the
//!   table published it at, and a consumer silently drops a reference to a version it
//!   never received `[DATEX-II-Profil]`. So it resolves against the snapshot the access
//!   point **took**, and refuses without one, or when the estate has changed since:
//!   publish the table first.
//! - **[`Poid::accepted`]** records a push the access point took, and keeps what that
//!   document put on the record ([`emob_poi::datex::Published`]). A push that failed
//!   leaves the feed unconfirmed, and [`Poid::stale`] reports it.
//!
//! Nothing here opens a socket; the daemon sends the documents.

#![forbid(unsafe_code)]
#![warn(missing_docs, clippy::pedantic)]

pub mod http;
pub mod live;
pub mod push;
pub mod record;

pub use record::{Event, Ledger};

use emob_poi::datex::{
    InformationStatus, PointUpdate, Published, Publisher, StatusPublication, TablePublication,
};
use emob_poi::site::{ChargingPoint, Facility, Site};
use emob_poi::{Feed, PoiError, Rate};

/// What a national access point was last told, and when.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Accepted {
    /// When the publication this service built was written, read off the document.
    #[serde(with = "time::serde::rfc3339")]
    pub published_at: time::OffsetDateTime,
    /// When the access point accepted it.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// What that publication put on the record — the facility versions and rate
    /// names a status message may address.
    pub published: Published,
}

/// Why a publication could not be produced.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PublishError {
    /// The inventory contradicts itself, or a price is published on the wrong
    /// clock.
    #[error(transparent)]
    Feed(#[from] PoiError),

    /// A dynamic update was asked for before any snapshot was accepted.
    ///
    /// A status message addresses a facility at the version the **table** published it
    /// at; a consumer without that table drops the message in silence
    /// `[DATEX-II-Profil]`.
    #[error(
        "no snapshot has been accepted yet, so a status message would reference facility versions \
         no consumer has: publish the table first [DATEX-II-Profil]"
    )]
    NoSnapshotYet,
}

/// A feed that is in force and that the access point has not been told about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stale {
    /// When the last accepted snapshot was written, if there has ever been one.
    pub last_accepted: Option<time::OffsetDateTime>,
    /// How long the feed has gone unconfirmed.
    pub overdue_by: time::Duration,
}

impl core::fmt::Display for Stale {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.last_accepted {
            Some(at) => write!(
                f,
                "the national access point last accepted a snapshot at {at}, {} minutes ago: \
                 `[AFIR Art. 20(2)]` makes this data an operator's duty to publish, and a feed \
                 nobody refreshed is one route planners are reading as current",
                self.overdue_by.whole_minutes()
            ),
            None => write!(
                f,
                "the national access point has never accepted a snapshot: every point this \
                 operator runs is absent from the feed `[AFIR Art. 20(2)]`, and no dynamic update \
                 can reference a facility version nobody has published"
            ),
        }
    }
}

/// The service: an operator's inventory, the prices its points publish, and
/// what the national access point has taken.
pub struct Poid<'a> {
    /// Who publishes, and under what national identifier.
    pub publisher: Publisher,
    /// Whether this describes reality. A production feed published as `test` is
    /// invisible; a test feed published as `real` sends drivers to a fiction.
    pub information_status: InformationStatus,
    /// The table's own identity, which every status message references.
    pub table: Facility,
    /// A name for it, when the operator groups its estate.
    pub table_name: Option<String>,
    /// The infrastructure.
    pub sites: Vec<Site>,
    /// The published rate for a point, when it has one.
    ///
    /// A closure rather than a field on the point, because prices change without the
    /// point changing, and a point may have different rates at different access points.
    pub rate_for: &'a (dyn Fn(&ChargingPoint) -> Option<Rate> + Sync),
    /// What the access point last accepted.
    accepted: Option<Accepted>,
}

impl<'a> Poid<'a> {
    /// A service holding an inventory that has never been published.
    #[must_use]
    pub fn new(
        publisher: Publisher,
        table: Facility,
        sites: Vec<Site>,
        rate_for: &'a (dyn Fn(&ChargingPoint) -> Option<Rate> + Sync),
    ) -> Self {
        Self {
            publisher,
            information_status: InformationStatus::Real,
            table,
            table_name: None,
            sites,
            rate_for,
            accepted: None,
        }
    }

    /// The feed this service publishes, assembled from its own inventory, so the
    /// references in a status message are the table's.
    fn feed(&self) -> Feed<'_> {
        Feed {
            publisher: self.publisher.clone(),
            information_status: self.information_status,
            table: self.table.clone(),
            table_name: self.table_name.clone(),
            sites: self.sites.clone(),
            rate_for: self.rate_for,
        }
    }

    /// The static publication `[AFIR Art. 20(2)(a)–(b)]`.
    ///
    /// `published_at` is an argument, so a replayed snapshot produces the same bytes.
    ///
    /// # Errors
    ///
    /// [`PublishError::Feed`] when the inventory contradicts itself, or a rate is
    /// published at a site on a different clock.
    pub fn snapshot(
        &self,
        published_at: time::OffsetDateTime,
    ) -> Result<TablePublication, PublishError> {
        Ok(self.feed().table(published_at)?)
    }

    /// The dynamic publication `[AFIR Art. 20(2)(f)]`.
    ///
    /// # Errors
    ///
    /// [`PublishError::NoSnapshotYet`] before any table has been accepted, and
    /// [`PublishError::Feed`] when an update addresses something the accepted table does
    /// not carry at that version.
    pub fn status(
        &self,
        delivery: emob_poi::datex::Delivery,
        updates: &[PointUpdate],
        published_at: time::OffsetDateTime,
    ) -> Result<StatusPublication, PublishError> {
        let Some(accepted) = &self.accepted else {
            return Err(PublishError::NoSnapshotYet);
        };
        Ok(self
            .feed()
            .status(&accepted.published, delivery, updates, published_at)?)
    }

    /// Record a snapshot the access point **took**. Call it after the push, never before.
    ///
    /// It takes the **publication**, because what a status message may address is the set
    /// of facility versions and rate names that document carried.
    pub fn accepted(&mut self, publication: &TablePublication, at: time::OffsetDateTime) {
        self.accepted = Some(Accepted {
            published_at: publication.published_at(),
            at,
            published: publication.published().clone(),
        });
    }

    /// Put back what the journal says the access point took: [`crate::Ledger`]'s half of
    /// [`Self::accepted`].
    pub fn restore(&mut self, accepted: Accepted) {
        self.accepted = Some(accepted);
    }

    /// What the access point last took.
    #[must_use]
    pub const fn last_accepted(&self) -> Option<&Accepted> {
        self.accepted.as_ref()
    }

    /// Whether the feed has gone unrefreshed for longer than `within`; `None` while it is
    /// current.
    #[must_use]
    pub fn stale(&self, now: time::OffsetDateTime, within: time::Duration) -> Option<Stale> {
        match &self.accepted {
            None => Some(Stale {
                last_accepted: None,
                overdue_by: time::Duration::ZERO,
            }),
            Some(accepted) => {
                let age = now - accepted.at;
                (age > within).then_some(Stale {
                    last_accepted: Some(accepted.published_at),
                    overdue_by: age - within,
                })
            }
        }
    }
}

/// `tariff` as the feed can state it, or why it cannot.
///
/// A price with a restriction the profile has no field for would read as
/// unconditional, and one with a fraction of a cent has no `AmountOfMoney`
/// `[DATEX-II-Profil]`. Neither is rounded or trimmed: the point goes out
/// without a price.
pub(crate) fn statable(tariff: &emob_tariff::Tariff, id: String) -> Result<Rate, String> {
    let (rate, notes) = emob_poi::rate::publish(tariff, id);
    if let Some(note) = notes.iter().find(|note| {
        !matches!(
            note,
            emob_poi::rate::RateNote::OccupancyFeeHasNoPriceType { .. }
        )
    }) {
        return Err(note.to_string());
    }
    rate.in_cents().map_err(|error| error.to_string())?;
    Ok(rate)
}

/// The tariffs in force at `at` whose price the feed leaves out, by id, each
/// with the reason.
///
/// # Errors
///
/// [`emob_service::estate::EstateError`] for tariffs that do not build into a
/// history.
pub fn unpublishable(
    tariffs: &[emob_service::estate::TariffSpec],
    at: time::OffsetDateTime,
) -> Result<std::collections::BTreeMap<String, String>, emob_service::estate::EstateError> {
    Ok(emob_service::estate::histories(tariffs)?
        .into_iter()
        .filter_map(|(id, history)| {
            let reason = statable(history.in_force_at(at)?, id.clone()).err()?;
            Some((id, reason))
        })
        .collect())
}

/// Each point's price at `at`: the version of its station's tariff in force then, as the
/// feed publishes it, named `<tariff>-<Preisstand>`, the code the price page, the display
/// and the receipt show. A point whose price the feed cannot state is absent
/// ([`unpublishable`]).
///
/// # Errors
///
/// [`emob_service::estate::EstateError`] for tariffs that do not build into a history.
pub fn rates(
    estate: &http::Estate,
    at: time::OffsetDateTime,
) -> Result<std::collections::BTreeMap<emob_core::EvseId, Rate>, emob_service::estate::EstateError>
{
    let histories = emob_service::estate::histories(&estate.tariffs)?;
    Ok(estate
        .stations
        .iter()
        .filter_map(|station| {
            let tariff = histories.get(&station.tariff)?.in_force_at(at)?;
            let id = format!("{}-{}", station.tariff, tariff.fingerprint().code());
            Some((station.evse.clone(), statable(tariff, id).ok()?))
        })
        .collect())
}
