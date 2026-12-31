//! The sections of `estate.toml` `csmsd` reads, and what they become.
//!
//! The stations, the meter keys and the tariffs are the three bindings a station
//! may not supply for itself; here they come from the estate and nowhere else.
//! A value a domain crate refuses is refused here naming `section[index].field`.

use std::collections::BTreeMap;

use emob_eichrecht::KeyRegistry;
use emob_service::estate::{
    Csms, EstateError, MeterKey, Ocpp, Parties, Services, Staff, Station, TariffSpec,
};
use ocpp_kit::Version;
use ocpp_kit::types::Identity;
use serde::Deserialize;

/// What `csmsd` reads of the estate.
#[derive(Debug, Clone, Deserialize)]
pub struct Estate {
    /// Whom to tell about a vulnerability: `/.well-known/security.txt`.
    #[serde(default)]
    pub security: Option<emob_service::estate::Security>,
    /// Where this estate runs: the `source` of every event.
    pub deployment: emob_service::estate::Deployment,
    /// Whom the CDRs are issued under.
    pub parties: Parties,
    /// The fleet.
    pub stations: Vec<Station>,
    /// The keys that make energy billable. Empty is allowed and keeps the
    /// daemon unready.
    #[serde(default)]
    pub meter_keys: Vec<MeterKey>,
    /// The tariffs stations name.
    pub tariffs: Vec<TariffSpec>,
    /// Explicitly approved public provider plans (AFIR Art. 5(5)).
    #[serde(default)]
    pub public_plans: Vec<emob_service::estate::PublicPlan>,
    /// Partner CPOs' points a plan may be offered at.
    #[serde(default)]
    pub external_points: Vec<emob_service::estate::ExternalPoint>,
    /// Where the staff sign in, and what each role lets them do.
    #[serde(default)]
    pub staff: Option<Staff>,
    /// Where `empd`, `billd` and `roamd` are.
    pub services: Services,
    /// How the OCPP listener is exposed; loopback without TLS when absent.
    #[serde(default)]
    pub csms: Csms,
    /// Agents that reach a station through the gate.
    #[serde(default)]
    pub agents: Vec<emob_service::estate::Agent>,
    /// Where receipt links point.
    pub receipts: ReceiptSection,
    /// The one key of the operator page's section `csmsd` reads.
    pub desk: DeskZone,
    /// The grid operator's feeders.
    #[serde(default)]
    pub feeders: Vec<emob_service::estate::FeederSpec>,
    /// The § 14a sites, whose `sited` limits their stations.
    #[serde(default)]
    pub sites: Vec<emob_service::estate::SiteSpec>,
    /// The points where a car may feed energy back.
    #[serde(default)]
    pub feed_back: Vec<emob_service::estate::FeedBackSpec>,
    /// Systems outside the estate that receive events.
    #[serde(default)]
    pub subscribers: Vec<emob_service::estate::Subscriber>,
    /// A shared journal store, for a standby instance.
    #[serde(default)]
    pub journal: Option<emob_service::estate::JournalStore>,
    /// The seller, whom the price page names as the operator.
    #[serde(default)]
    pub billing: Option<emob_service::estate::BillingSection>,
    /// Newer announcements for the THG-Quote.
    #[serde(default)]
    pub quota: emob_service::estate::Quota,
}

impl Estate {
    /// Who runs the points, as the price page names them: the seller on the
    /// invoices, else the operator's party id.
    #[must_use]
    pub fn operator(&self) -> crate::price::Operator {
        self.billing.as_ref().map_or_else(
            || crate::price::Operator {
                name: self.parties.operator.to_string(),
                contact: None,
            },
            |billing| crate::price::Operator {
                name: billing.seller.name.clone(),
                contact: billing
                    .contact
                    .as_ref()
                    .map(|contact| format!("{} · {}", contact.phone, contact.email))
                    .or_else(|| billing.seller.electronic_address.clone()),
            },
        )
    }
}

/// `[desk] time_zone` — the zone the operator page tells "today" in, which is
/// the zone an attempt is counted on its day in. The rest of
/// `[desk]` is `deskd`'s.
#[derive(Debug, Clone, Deserialize)]
pub struct DeskZone {
    /// The IANA zone.
    pub time_zone: String,
}

/// The estate's zone.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `desk.time_zone` for a zone the compiled-in
/// database does not know.
pub fn zone(estate: &Estate) -> Result<emob_core::TimeZone, EstateError> {
    emob_core::TimeZone::new(&estate.desk.time_zone)
        .map_err(|e| invalid("desk.time_zone".to_owned(), e))
}

pub use emob_service::estate::ReceiptSection;

fn invalid(key: String, reason: impl ToString) -> EstateError {
    EstateError::Invalid {
        key,
        reason: reason.to_string(),
    }
}

/// The OCPP version a station was provisioned for.
#[must_use]
pub const fn version(ocpp: Ocpp) -> Version {
    match ocpp {
        Ocpp::V1_6 => Version::V1_6,
        Ocpp::V2_0_1 => Version::V2_0_1,
        Ocpp::V2_1 => Version::V2_1,
    }
}

/// Every listed station, checked before one is seeded.
///
/// # Errors
///
/// [`EstateError::Invalid`] for an identity OCPP cannot carry, a tariff no
/// `[[tariffs]]` entry defines or the point may not offer, or a station listed twice.
pub fn fleet(estate: &Estate) -> Result<(), EstateError> {
    let tariffs = tariffs(estate)?;
    let mut listed = std::collections::BTreeSet::new();
    for (index, station) in estate.stations.iter().enumerate() {
        let key = || format!("stations[{index}].identity");
        Identity::new(&station.identity).map_err(|e| invalid(key(), e))?;
        // Every fact the station causes is journalled under its identity, so
        // one that is not an actor would be a station whose facts nobody can
        // attribute.
        emob_service::Actor::station(&station.identity).map_err(|e| invalid(key(), e))?;
        if !listed.insert(&station.identity) {
            return Err(invalid(
                key(),
                format!("{} is listed twice", station.identity),
            ));
        }
        let Some(tariff) = tariffs.get(&station.tariff) else {
            return Err(invalid(
                format!("stations[{index}].tariff"),
                format!("no [[tariffs]] entry has the id {:?}", station.tariff),
            ));
        };
        crate::registry::check_price(station, tariff, time::OffsetDateTime::now_utc())
            .map_err(|refusal| invalid(format!("stations[{index}].tariff"), refusal.reason))?;
    }
    Ok(())
}

/// The feeders, each with the stations on it.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `feeders[index].<field>` for a feeder `emob_smart`
/// refuses, a feeder id used twice, a station the estate does not list, or a station on
/// two feeders.
pub fn feeders(
    estate: &Estate,
) -> Result<Vec<(emob_smart::Feeder, std::collections::BTreeSet<String>)>, EstateError> {
    let known: std::collections::BTreeSet<&str> = estate
        .stations
        .iter()
        .map(|s| s.identity.as_str())
        .collect();
    let mut placed: BTreeMap<String, String> = BTreeMap::new();
    let mut feeders = Vec::new();
    for (index, spec) in estate.feeders.iter().enumerate() {
        let feeder = emob_smart::Feeder::new(
            &spec.id,
            spec.rating_kw,
            spec.margin_percent,
            spec.delay_seconds,
        )
        .map_err(|e| invalid(format!("feeders[{index}]"), e))?;
        if feeders
            .iter()
            .any(|(other, _): &(emob_smart::Feeder, _)| other.id() == feeder.id())
        {
            return Err(invalid(
                format!("feeders[{index}].id"),
                format!("{} is listed twice", feeder.id()),
            ));
        }
        let mut stations = std::collections::BTreeSet::new();
        for (at, identity) in spec.stations.iter().enumerate() {
            let field = format!("feeders[{index}].stations[{at}]");
            if !known.contains(identity.as_str()) {
                return Err(invalid(
                    field,
                    format!("{identity} is not a [[stations]] entry"),
                ));
            }
            if let Some(other) = placed.insert(identity.clone(), feeder.id().to_owned()) {
                return Err(invalid(
                    field,
                    format!("{identity} is already on feeder {other}"),
                ));
            }
            stations.insert(identity.clone());
        }
        feeders.push((feeder, stations));
    }
    Ok(feeders)
}

/// The estate's tariffs by id — what a station names and is priced with.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `tariffs[index]`.
pub fn tariffs(
    estate: &Estate,
) -> Result<BTreeMap<String, emob_tariff::TariffHistory>, EstateError> {
    emob_service::estate::histories(&estate.tariffs)
}

/// The feed-back sites, and whether what the tariffs pay for it may be paid.
///
/// # Errors
///
/// As [`emob_service::estate::feed_back`] and
/// [`emob_service::estate::check_feed_back_price`].
pub fn feed_back(estate: &Estate) -> Result<Vec<emob_service::estate::FeedBackSite>, EstateError> {
    let vat = estate
        .billing
        .as_ref()
        .and_then(|billing| billing.feed_back_vat);
    emob_service::estate::check_feed_back_price(&estate.tariffs, vat)?;
    emob_service::estate::feed_back(&estate.feed_back, &estate.stations)
}

/// The key registry, each key with the provenance the estate states.
///
/// # Errors
///
/// As [`emob_service::estate::key_registry`].
pub fn registry(keys: &[MeterKey]) -> Result<KeyRegistry, EstateError> {
    emob_service::estate::key_registry(keys)
}

/// The Plug & Charge pools `[[csms.plug_and_charge]]` names, read from their
/// PEM files. A pool with no root, a root that is not PEM, and
/// two pools with one name are refused, each with its key.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `csms.plug_and_charge[i]`.
pub fn plug_and_charge(csms: &Csms) -> Result<emob_pnc::PoolRegistry, EstateError> {
    let mut registry = emob_pnc::PoolRegistry::new();
    for (index, section) in csms.plug_and_charge.iter().enumerate() {
        let key = format!("csms.plug_and_charge[{index}]");
        let invalid = |field: &str, reason: String| EstateError::Invalid {
            key: format!("{key}.{field}"),
            reason,
        };
        if registry
            .pool(&emob_pnc::PoolId::new(&section.pool))
            .is_some()
        {
            return Err(invalid(
                "pool",
                format!("{:?} is named twice", section.pool),
            ));
        }
        if section.roots.is_empty() {
            return Err(invalid(
                "roots",
                "a pool with no root accepts no contract; name its root certificates".into(),
            ));
        }
        let mut pool = emob_pnc::Pool::new();
        for (r, root) in section.roots.iter().enumerate() {
            let path = csms.path(root);
            let pem = std::fs::read_to_string(&path).map_err(|error| {
                invalid(
                    &format!("roots[{r}]"),
                    format!("{}: {error}", path.display()),
                )
            })?;
            for der in crate::pnc::pem_chain(&pem).map_err(|error| {
                invalid(
                    &format!("roots[{r}]"),
                    format!("{}: {error}", path.display()),
                )
            })? {
                pool = pool.with(emob_pnc::TrustAnchor::unbounded(
                    der,
                    path.display().to_string(),
                ));
            }
        }
        registry = registry.with(section.pool.as_str(), pool);
    }
    Ok(registry)
}

/// The OCSP responders the `[[csms.plug_and_charge]]` pools name under
/// `ocsp`. A URL that is not `http` or `https` is refused with its
/// key.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `csms.plug_and_charge[i].ocsp[j]`.
pub fn ocsp_responders(csms: &Csms) -> Result<crate::ocsp::Responders, EstateError> {
    let mut allowed = Vec::new();
    for (index, section) in csms.plug_and_charge.iter().enumerate() {
        for (j, url) in section.ocsp.iter().enumerate() {
            let invalid = |reason: String| EstateError::Invalid {
                key: format!("csms.plug_and_charge[{index}].ocsp[{j}]"),
                reason,
            };
            let parsed =
                reqwest::Url::parse(url).map_err(|error| invalid(format!("{url:?}: {error}")))?;
            if !matches!(parsed.scheme(), "http" | "https") {
                return Err(invalid(format!("{url:?} is not an http or https URL")));
            }
            allowed.push(parsed);
        }
    }
    Ok(crate::ocsp::Responders::new(allowed))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn demo() -> Estate {
        emob_service::estate::from_str(include_str!("../../../deploy/estate.example.toml"))
            .expect("the demo estate")
    }

    #[test]
    fn the_demo_estate_provisions_its_station_with_its_tariff_and_key() {
        let estate = demo();
        fleet(&estate).unwrap();
        let point =
            crate::registry::charge_point(&estate.stations[0], &tariffs(&estate).unwrap()).unwrap();
        assert_eq!(point.evse_id.to_string(), "DE*ABC*E00001");
        assert_eq!(point.ocpp, Version::V1_6);
        assert_eq!(registry(&estate.meter_keys).unwrap().len(), 2);
    }

    #[test]
    fn sr_036_a_station_naming_a_tariff_nobody_defined_is_refused_by_key() {
        let mut estate = demo();
        estate.stations[0].tariff = "night".to_owned();
        let error = fleet(&estate).expect_err("no such tariff");
        assert!(error.to_string().contains("stations[0].tariff"), "{error}");
    }

    /// 068-audit-fixes/FR-005: before anybody charges, not at the settlement.
    #[test]
    fn a_price_a_point_may_not_offer_is_refused_with_its_rule() {
        let mut estate = demo();
        let point = &estate.stations[0];
        assert!(point.rated_power_kw >= rust_decimal::Decimal::from(50));
        let id = point.tariff.clone();
        for version in estate.tariffs.iter_mut().filter(|t| t.id == id) {
            version.per_minute = Some("0.10".parse().unwrap());
        }
        let error = fleet(&estate).expect_err("charging time priced at a fast point");
        assert!(error.to_string().contains("stations[0].tariff"), "{error}");
        assert!(error.to_string().contains("AFIR"), "{error}");
    }

    #[test]
    fn the_day_is_read_in_the_desk_zone_and_an_unknown_zone_is_refused_by_key() {
        let mut estate = demo();
        assert_eq!(zone(&estate).unwrap().name(), "Europe/Berlin");
        estate.desk.time_zone = "Europe/Atlantis".to_owned();
        let error = zone(&estate).expect_err("no such zone");
        assert!(error.to_string().contains("desk.time_zone"), "{error}");
    }

    #[test]
    fn sr_036_a_meter_key_that_does_not_decode_is_refused_by_key() {
        let mut estate = demo();
        estate.meter_keys[0].key = "04deadbeef".to_owned();
        let error = registry(&estate.meter_keys).expect_err("not a point");
        assert!(error.to_string().contains("meter_keys[0].key"), "{error}");

        estate.meter_keys[0].curve = "curve25519".to_owned();
        let error = registry(&estate.meter_keys).expect_err("not an OCMF curve");
        assert!(error.to_string().contains("meter_keys[0].curve"), "{error}");
    }

    /// A pool without a root, a root that is not PEM, and a name
    /// used twice are refused at start, each naming its key.
    // 053-afir-2027-at-the-station/SR-401
    #[test]
    fn a_plug_and_charge_pool_is_refused_without_a_readable_root() {
        let dir = std::env::temp_dir().join(format!("csmsd-pnc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("root.pem"),
            format!(
                "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n",
                emob_pnc::fixtures::ROOT
            ),
        )
        .unwrap();
        std::fs::write(dir.join("junk.pem"), "not a certificate").unwrap();
        let pool = |name: &str, roots: &[&str]| emob_service::estate::PlugAndChargePool {
            pool: name.to_owned(),
            roots: roots.iter().map(std::path::PathBuf::from).collect(),
            ocsp: Vec::new(),
        };
        let csms = |pools| Csms {
            plug_and_charge: pools,
            dir: dir.clone(),
            ..Csms::default()
        };

        let registry = plug_and_charge(&csms(vec![pool("v2g", &["root.pem"])])).unwrap();
        assert_eq!(registry.pools().count(), 1);
        for (pools, key) in [
            (vec![pool("v2g", &[])], "csms.plug_and_charge[0].roots"),
            (
                vec![pool("v2g", &["junk.pem"])],
                "csms.plug_and_charge[0].roots[0]",
            ),
            (
                vec![pool("v2g", &["root.pem"]), pool("v2g", &["root.pem"])],
                "csms.plug_and_charge[1].pool",
            ),
        ] {
            let refused = plug_and_charge(&csms(pools)).unwrap_err().to_string();
            assert!(refused.contains(key), "{refused}");
        }

        let with_ocsp = |urls: &[&str]| {
            let mut section = pool("v2g", &["root.pem"]);
            section.ocsp = urls.iter().map(|url| (*url).to_owned()).collect();
            csms(vec![section])
        };
        assert!(
            !ocsp_responders(&with_ocsp(&["http://ocsp.pool.example/"]))
                .unwrap()
                .is_empty()
        );
        for url in ["file:///etc/passwd", "not a url"] {
            let refused = ocsp_responders(&with_ocsp(&[url])).unwrap_err().to_string();
            assert!(
                refused.contains("csms.plug_and_charge[0].ocsp[0]"),
                "{refused}"
            );
        }
    }
}
