//! `[[feed_back]]`: the points where a car may feed energy back, and what the
//! operator has declared about them.
//!
//! `csmsd` steers and settles these points, `billd` hands the credits over.
//! Both read the section through [`feed_back`], so a price neither may pay stops
//! both.

use std::collections::BTreeMap;

use emob_core::{EvseId, Formelsatz};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use time::Date;

use super::site::checked_id;
use super::{EnvRef, EstateError, Ocpp, Station, TariffSpec};

/// `[[feed_back]]`: bidirectional points behind one grid connection.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct FeedBackSpec {
    /// Its short name: lowercase letters, digits and `-`, 1 to 32.
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = "^[a-z0-9][a-z0-9-]{0,31}$"))
    )]
    pub id: String,
    /// What people call it.
    pub name: String,
    /// The OCPP identities of its bidirectional stations. Each speaks OCPP 2.1:
    /// the versions before it cannot ask a car to feed back.
    pub stations: Vec<String>,
    /// The metering concept the grid operator approved. Without one the energy
    /// is recorded and shown, and nobody is paid for it.
    #[serde(default)]
    pub metering_concept: Option<MeteringConcept>,
    /// The variable holding the token of an energy management system that sets
    /// this site's plan. Without one only the staff set it.
    #[serde(default)]
    pub plan_token_env: Option<EnvRef>,
}

/// What the operator declares about a site's meters `[MiSpeL]`.
///
/// A declaration, not a finding: which quantities the grid operator accepts at
/// this connection is decided by its approval.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MeteringConcept {
    /// The grid operator's reference of the approval.
    pub reference: String,
    /// The day it was approved. A car that fed back before is not paid.
    #[serde(with = "emob_core::wire::date")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^\d{4}-\d{2}-\d{2}$"))
    )]
    pub approved_on: Date,
    /// `A2`: a meter behind the points beside the grid meter. `A11`: the grid
    /// meter alone, where nothing else generates `[MiSpeL A1 4.1.2, 10.3.1]`.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^(A2|A11)$"))
    )]
    pub formelsatz: Formelsatz,
    /// The first day the installation is assigned on this basis
    /// `[MiSpeL Tenor 5]`.
    #[serde(with = "emob_core::wire::date")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^\d{4}-\d{2}-\d{2}$"))
    )]
    pub assigned_from: Date,
    /// Whether that is the first assignment of a new installation, the only one
    /// that may start inside a month `[MiSpeL A1 11]`.
    #[serde(default)]
    pub first_assignment: bool,
    /// Whether the grid and metering operators consented, which the rules need
    /// until 30.09.2027 `[MiSpeL Tenor 9]`.
    #[serde(default)]
    pub operator_consent: bool,
}

/// `[billing] feed_back_vat`: how energy a private person feeds back is taxed.
///
/// No default: whether the person acts as an entrepreneur is for a tax adviser.
/// A driver who is one is owed a credit note of their own (Gutschrift)
/// `[UStG §14(2)]`, which emob does not issue, so there is no word for it here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FeedBackVat {
    /// The drivers act outside a business: no VAT on what they are paid
    /// `[UStG §1(1) Nr. 1, §2(1)]`.
    NotSubject,
}

/// A feed-back site that fits its estate.
#[derive(Debug, Clone)]
pub struct FeedBackSite {
    /// The estate's words for it.
    pub spec: FeedBackSpec,
    /// Its points, each with the station it belongs to.
    pub points: Vec<(String, EvseId)>,
    /// The place they stand at. Any other point there sits behind the same
    /// connection as far as the estate knows.
    pub location: String,
}

impl FeedBackSite {
    /// Whether the station belongs to it.
    #[must_use]
    pub fn holds(&self, identity: &str) -> bool {
        self.points.iter().any(|(station, _)| station == identity)
    }

    /// The approved metering concept on `day`.
    #[must_use]
    pub fn approved(&self, day: Date) -> Option<&MeteringConcept> {
        self.spec
            .metering_concept
            .as_ref()
            .filter(|concept| concept.approved_on <= day)
    }
}

fn invalid(key: String, reason: impl Into<String>) -> EstateError {
    EstateError::Invalid {
        key,
        reason: reason.into(),
    }
}

/// Every feed-back site, each checked against its stations.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `feed_back[index].<field>`: a station the
/// estate does not list, that is at two sites or that speaks a version before
/// OCPP 2.1, stations at two places, a site id or token variable used twice, or
/// a metering concept without its reference.
pub fn feed_back(
    specs: &[FeedBackSpec],
    stations: &[Station],
) -> Result<Vec<FeedBackSite>, EstateError> {
    let mut placed: BTreeMap<&str, &str> = BTreeMap::new();
    let mut sites: Vec<FeedBackSite> = Vec::new();
    for (index, spec) in specs.iter().enumerate() {
        let key = |field: &str| format!("feed_back[{index}].{field}");
        checked_id(&spec.id).map_err(|reason| invalid(key("id"), reason))?;
        for other in &sites {
            if other.spec.id == spec.id {
                return Err(invalid(key("id"), format!("{} is listed twice", spec.id)));
            }
            if let (Some(theirs), Some(ours)) = (&other.spec.plan_token_env, &spec.plan_token_env)
                && theirs.variable() == ours.variable()
            {
                return Err(invalid(
                    key("plan_token_env"),
                    format!(
                        "{} is already the token of site {}: a token opens one site",
                        ours.variable(),
                        other.spec.id
                    ),
                ));
            }
        }
        if let Some(concept) = &spec.metering_concept
            && concept.reference.trim().is_empty()
        {
            return Err(invalid(
                key("metering_concept.reference"),
                "name the grid operator's approval: without one nobody may be paid",
            ));
        }
        let mut points = Vec::with_capacity(spec.stations.len());
        let mut location: Option<&str> = None;
        for (position, identity) in spec.stations.iter().enumerate() {
            let field = || format!("feed_back[{index}].stations[{position}]");
            let station = stations
                .iter()
                .find(|station| station.identity == *identity)
                .ok_or_else(|| {
                    invalid(field(), format!("{identity} is not a [[stations]] entry"))
                })?;
            if station.ocpp != Ocpp::V2_1 {
                return Err(invalid(
                    field(),
                    format!(
                        "{identity} speaks OCPP {}, and only OCPP 2.1 can ask a car to feed back",
                        match station.ocpp {
                            Ocpp::V1_6 => "1.6",
                            _ => "2.0.1",
                        }
                    ),
                ));
            }
            if let Some(other) = placed.insert(identity, &spec.id) {
                return Err(invalid(
                    field(),
                    format!("{identity} is already at site {other}"),
                ));
            }
            let place = station.location.id.as_str();
            if location.is_some_and(|location| location != place) {
                return Err(invalid(
                    field(),
                    format!("{identity} stands at another place: a site is behind one connection"),
                ));
            }
            location = Some(place);
            points.push((identity.clone(), station.evse.clone()));
        }
        let Some(location) = location.map(str::to_owned) else {
            return Err(invalid(key("stations"), "a site has at least one station"));
        };
        sites.push(FeedBackSite {
            spec: spec.clone(),
            points,
            location,
        });
    }
    Ok(sites)
}

/// Refuse a tariff that pays for feed-back where the estate cannot pay.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `billing.feed_back_vat` where no tax
/// treatment is stated, and `tariffs[index].feed_back` for a price that is not
/// positive or that stands beside a price per minute of charging, which would
/// charge the driver for the minutes they deliver in.
pub fn check_feed_back_price(
    tariffs: &[TariffSpec],
    vat: Option<FeedBackVat>,
) -> Result<(), EstateError> {
    for (index, spec) in tariffs.iter().enumerate() {
        let Some(price) = spec.feed_back else {
            continue;
        };
        let field = format!("tariffs[{index}].feed_back");
        if price <= Decimal::ZERO {
            return Err(invalid(
                field,
                "a price for energy fed back is positive; leave it out to pay nothing",
            ));
        }
        if spec.per_minute.is_some() {
            return Err(invalid(
                field,
                "this tariff also charges per minute, which would charge the driver for the minutes the car feeds back in",
            ));
        }
        if vat.is_none() {
            return Err(invalid(
                "billing.feed_back_vat".to_owned(),
                format!(
                    "tariff {} pays drivers for energy, and how that is taxed is not stated: ask your tax adviser, then write \"not_subject\" if your drivers act privately. A driver who sells as a business needs a credit note of their own, which emob does not issue",
                    spec.id
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Estate {
        stations: Vec<Station>,
        #[serde(default)]
        feed_back: Vec<FeedBackSpec>,
    }

    fn station(identity: &str, ocpp: &str, place: &str) -> String {
        format!(
            r#"
[[stations]]
identity = "{identity}"
security_profile = 2
password_hash = "x"
ocpp = "{ocpp}"
evse = "DE*ABC*E{identity}"
rated_power_kw = "11"
tariff = "t"
connector = "iec62196_t2"
location = {{ id = "{place}", name = "Depot", street = "Am Hof", house_number = "1", postal_code = "10115", city = "Berlin", country = "DE", latitude = "52.5", longitude = "13.4", time_zone = "Europe/Berlin" }}
"#
        )
    }

    fn site(id: &str, stations: &str, more: &str) -> String {
        format!("[[feed_back]]\nid = \"{id}\"\nname = \"Depot\"\nstations = [{stations}]\n{more}\n")
    }

    fn judged(text: &str) -> Result<Vec<FeedBackSite>, String> {
        let text = [
            station("V1", "2.1", "d"),
            station("V2", "2.1", "d"),
            station("V3", "2.1", "elsewhere"),
            station("OLD", "1.6", "d"),
            station("MID", "2.0.1", "d"),
            text.to_owned(),
        ]
        .concat();
        let estate: Estate = crate::estate::from_str(&text).map_err(|e| e.to_string())?;
        feed_back(&estate.feed_back, &estate.stations).map_err(|error| error.to_string())
    }

    const CONCEPT: &str = "metering_concept = { reference = \"NB-1\", approved_on = \"2026-11-01\", formelsatz = \"A11\", assigned_from = \"2026-11-01\" }";

    #[test]
    fn a_site_pays_from_the_day_its_metering_concept_was_approved() {
        let sites = judged(&site("depot", r#""V1", "V2""#, CONCEPT)).expect("it fits");
        assert!(sites[0].holds("V2") && !sites[0].holds("V3"));
        assert_eq!(sites[0].approved(time::macros::date!(2026 - 10 - 31)), None);
        let concept = sites[0]
            .approved(time::macros::date!(2026 - 11 - 01))
            .unwrap();
        assert_eq!(concept.formelsatz, Formelsatz::A11);
        assert!(!concept.operator_consent, "consent is never assumed");
    }

    #[test]
    fn a_site_that_does_not_fit_its_estate_is_refused_by_name() {
        for (text, field, why) in [
            (
                site("a", r#""OLD""#, ""),
                "feed_back[0].stations[0]",
                "OCPP 1.6",
            ),
            (
                site("a", r#""MID""#, ""),
                "feed_back[0].stations[0]",
                "OCPP 2.0.1",
            ),
            (
                site("a", r#""V9""#, ""),
                "feed_back[0].stations[0]",
                "V9 is not",
            ),
            (site("a", "", ""), "feed_back[0].stations", "at least one"),
            (
                site("a", r#""V1", "V3""#, ""),
                "feed_back[0].stations[1]",
                "one connection",
            ),
            (
                [site("a", r#""V1""#, ""), site("b", r#""V1""#, "")].concat(),
                "feed_back[1].stations[0]",
                "already at site a",
            ),
            (
                site("a", r#""V1""#, &CONCEPT.replace("NB-1", " ")),
                "feed_back[0].metering_concept.reference",
                "approval",
            ),
            (
                [
                    site("a", r#""V1""#, "plan_token_env = \"T\""),
                    site("b", r#""V2""#, "plan_token_env = \"T\""),
                ]
                .concat(),
                "feed_back[1].plan_token_env",
                "opens one site",
            ),
        ] {
            let refused = judged(&text).expect_err(field);
            assert!(
                refused.contains(field) && refused.contains(why),
                "{refused}"
            );
        }
    }

    fn tariff(more: &str) -> TariffSpec {
        crate::estate::from_str(&format!(
            "id = \"t\"\ncurrency = \"EUR\"\ntime_zone = \"Europe/Berlin\"\nenergy = \"0.49\"\nvat = \"19\"\n{more}"
        ))
        .expect("a tariff")
    }

    #[test]
    fn sr_519_a_price_for_feed_back_needs_a_stated_tax_treatment() {
        let paying = [tariff("feed_back = \"0.18\"")];
        let refused = check_feed_back_price(&paying, None)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("billing.feed_back_vat"), "{refused}");
        check_feed_back_price(&paying, Some(FeedBackVat::NotSubject)).expect("stated");
        check_feed_back_price(&[tariff("")], None).expect("nothing is paid");
        for (more, why) in [
            ("feed_back = \"0\"", "positive"),
            ("feed_back = \"0.18\"\nper_minute = \"0.05\"", "per minute"),
        ] {
            let refused = check_feed_back_price(&[tariff(more)], Some(FeedBackVat::NotSubject))
                .unwrap_err()
                .to_string();
            assert!(refused.contains(why), "{refused}");
        }
    }
}
