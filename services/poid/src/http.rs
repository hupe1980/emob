//! The estate's stations as the sites `poid` publishes, and `GET /v1/poid`.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::routing::get;
use emob_poi::site::Site;
use emob_service::Operators;
use emob_service::estate::{EstateError, Parties, Staff, Station};
use serde::{Deserialize, Serialize};

use crate::Accepted;

/// What `poid` reads of the estate.
#[derive(Debug, Clone, Deserialize)]
pub struct Estate {
    /// The operator the stations are published under.
    pub parties: Parties,
    /// The operator credential reference.
    pub desk: emob_service::estate::Desk,
    /// Where `csmsd` is.
    pub services: emob_service::estate::Services,
    /// The stations.
    pub stations: Vec<Station>,
    /// Where the staff sign in, and what each role lets them do.
    #[serde(default)]
    pub staff: Option<Staff>,
    /// The tariffs the stations name: the feed's prices.
    #[serde(default)]
    pub tariffs: Vec<emob_service::estate::TariffSpec>,
    /// Where the table is posted; absent, nothing is sent.
    #[serde(default)]
    pub mobilithek: Option<emob_service::estate::Mobilithek>,
}

/// The estate's stations, one site per `location.id`.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `stations[index].location.time_zone`.
pub fn sites(estate: &Estate) -> Result<Vec<Site>, EstateError> {
    let points: Vec<_> = estate
        .stations
        .iter()
        .filter(|s| s.publicly_accessible)
        .map(|s| emob_service::publication::PublicPoint {
            fully_renewable: s.fully_renewable,
            identity: s.identity.clone(),
            evse: s.evse.clone(),
            location: s.location.clone(),
            connector: s.connector,
            rated_power_kw: s.rated_power_kw,
            tariff: s.tariff.clone(),
            version: 1,
            site_version: 1,
            changed_at: time::OffsetDateTime::UNIX_EPOCH,
            status_changed_at: None,
            observation: None,
        })
        .collect();
    emob_service::publication::sites(&estate.parties, &points)
}

/// One published point.
#[derive(Debug, Clone, Serialize)]
pub struct PointView {
    /// The EVSE.
    pub evse: String,
    /// The site it stands at.
    pub location: String,
}

/// The read model.
#[derive(Debug, Clone, Serialize)]
pub struct View {
    /// The points the feed publishes.
    pub points: Vec<PointView>,
    /// What the access point last accepted, if anything.
    pub last_accepted: Option<Accepted>,
    /// Last dynamic delivery, source latency and any blocking condition.
    pub dynamic: crate::live::DeliveryState,
}

impl View {
    /// The view of these sites and that acceptance.
    #[must_use]
    pub fn of(sites: &[Site], last_accepted: Option<Accepted>) -> Self {
        Self {
            points: sites
                .iter()
                .flat_map(|site| {
                    site.points().map(|point| PointView {
                        evse: point.evse_id.to_string(),
                        location: site.facility.id.clone(),
                    })
                })
                .collect(),
            last_accepted,
            dynamic: crate::live::DeliveryState::default(),
        }
    }
}

/// The read model as the publish loop keeps it current.
pub type Shared = Arc<std::sync::RwLock<View>>;

/// `GET /v1/poid`, behind the operators.
pub fn router(view: Shared, operators: Operators) -> axum::Router {
    let routes = axum::Router::new()
        .route(
            "/v1/poid",
            get(|State(view): State<Shared>| async move {
                Json(
                    view.read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone(),
                )
            }),
        )
        .route(
            "/v1/poid/dynamic",
            get(|State(view): State<Shared>| async move {
                Json(
                    view.read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .dynamic
                        .clone(),
                )
            }),
        )
        .with_state(view);
    emob_service::serve::operator_only(routes, operators)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_demo_estates_station_is_one_published_point() {
        let estate: Estate =
            emob_service::estate::from_str(include_str!("../../../deploy/estate.example.toml"))
                .unwrap();
        let sites = sites(&estate).unwrap();
        let view = View::of(&sites, None);
        assert_eq!(view.points.len(), 1);
        assert_eq!(view.points[0].evse, "DE*ABC*E00001");
        assert_eq!(view.points[0].location, "LOC-1");
    }
}
