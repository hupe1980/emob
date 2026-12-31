//! `[[sites]]`: a site a grid operator may limit under § 14a `EnWG`, and the one
//! `sited` that steers it.
//!
//! `sited` and `csmsd` both read this section through [`sites`], so the
//! controller and the CSMS that reaches its stations agree on what is behind
//! the connection, or neither starts.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

use emob_core::EvseId;
use emob_core::station::{Accessibility, ChargePointProfile, GridConnection, GridLevel};
use emob_smart::{Control, SteuVe};
use rust_decimal::Decimal;
use serde::Deserialize;

use super::{EnvRef, EstateError, Ocpp, Station};

/// `[[sites]]`: the stations behind one low-voltage connection, and the control
/// box that limits them.
///
/// One `sited` runs per site, at the site: it has the site's own certificate,
/// journal and token, so a box that is lost or fails concerns one site.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SiteSpec {
    /// Its short name: lowercase letters, digits and `-`, 1 to 32. `SITED_SITE`
    /// names it when the estate has more than one.
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = "^[a-z0-9][a-z0-9-]{0,31}$"))
    )]
    pub id: String,
    /// What people call it.
    pub name: String,
    /// What the whole site is connected at, in kW.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^\d+(\.\d+)?$"))
    )]
    pub connection_kw: Decimal,
    /// The power held while the control box is silent, in kW
    /// (`failsafeConsumptionActivePowerLimit` `[LPC-021]`). The site's
    /// Mindestleistung `[BK6-22-300 Ziff. 4.5]` when it is not given, and never
    /// less. The control box may write another.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<String>", regex(pattern = r"^\d+(\.\d+)?$"))
    )]
    #[serde(default)]
    pub failsafe_kw: Option<Decimal>,
    /// How long it is held before the site runs on its own again, 2 to 24 hours
    /// `[LPC-022]`.
    #[serde(default = "failsafe_hours")]
    #[cfg_attr(feature = "schema", schemars(range(min = 2, max = 24)))]
    pub failsafe_hours: u32,
    /// Its charge points, in the order they are served when power is short
    /// `[BK6-22-300 Ziff. 4.5.2]`.
    pub stations: Vec<SiteStation>,
    /// `sited`'s address, where the desk reads it.
    pub url: String,
    /// The variable holding the token this site's `sited` presents to `csmsd`.
    /// It opens this site's stations and nothing else, so every site has its
    /// own.
    pub token_env: EnvRef,
    /// The EEBUS side: this controller's identity and the control box.
    pub eebus: Eebus,
}

const fn failsafe_hours() -> u32 {
    2
}

/// One charge point of a site.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct SiteStation {
    /// The OCPP identity of a `[[stations]]` entry that is not publicly
    /// accessible.
    pub identity: String,
    /// How the grid operator reaches it `[BK6-22-300 Ziff. 4.4]`: `ems` through
    /// the site's one setpoint, `direct` with a setpoint of its own. It decides
    /// the Mindestleistung.
    #[cfg_attr(feature = "schema", schemars(schema_with = "super::schema::control"))]
    #[serde(default = "ems")]
    pub control: Control,
    /// On how many phases it is wired.
    #[serde(default = "three")]
    #[cfg_attr(feature = "schema", schemars(range(min = 1, max = 3)))]
    pub phases: u8,
    /// Whether it can change to one phase while charging, which takes its lowest
    /// power from 4.14 kW to 1.38 kW.
    #[serde(default)]
    pub switches_to_one_phase: bool,
}

const fn ems() -> Control {
    Control::Ems
}

const fn three() -> u8 {
    3
}

/// The EEBUS side of a site.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Eebus {
    /// Where the control box connects (SHIP, TCP).
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub listen: SocketAddr,
    /// This controller's certificate, PEM, relative to the estate file.
    /// `sited identity` writes it and prints its SKI for the installer.
    pub certificate: PathBuf,
    /// Its private key, PEM, readable by `sited` alone.
    pub key: PathBuf,
    /// The SKI printed on the control box: 40 hexadecimal digits, spaces
    /// allowed. No other peer is admitted.
    pub control_box_ski: String,
    /// Whether the controller announces itself on the local network, so that the
    /// control box finds it.
    #[serde(default = "yes")]
    pub announce: bool,
}

const fn yes() -> bool {
    true
}

/// One point of a [`ControlledSite`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Point {
    /// The station it belongs to.
    pub identity: String,
    /// The version the station speaks.
    pub ocpp: Ocpp,
    /// The point, as § 14a sees it.
    pub device: SteuVe,
    /// On how many phases it is wired.
    pub phases: u8,
}

/// A site that fits its estate.
#[derive(Debug, Clone)]
pub struct ControlledSite {
    /// The estate's words for it.
    pub spec: SiteSpec,
    /// Its connection and its points, in serving order.
    pub site: emob_smart::Site,
    /// The points, with the station each belongs to, in the same order.
    pub points: Vec<Point>,
    /// The power held while the control box is silent, in kW.
    pub failsafe_kw: Decimal,
}

impl ControlledSite {
    /// The point of the station `identity`.
    #[must_use]
    pub fn point(&self, identity: &str) -> Option<&Point> {
        self.points.iter().find(|point| point.identity == identity)
    }

    /// The point with this EVSE id.
    #[must_use]
    pub fn at(&self, evse: &EvseId) -> Option<&Point> {
        self.points
            .iter()
            .find(|point| point.device.evse_id() == evse)
    }
}

fn invalid(key: String, reason: impl Into<String>) -> EstateError {
    EstateError::Invalid {
        key,
        reason: reason.into(),
    }
}

/// Every site of the estate, each checked against its stations.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `sites[index].<field>`: a station the estate
/// does not list or that is at two sites, a point § 14a does not reach (a public
/// one, or one at 4.2 kW and below) `[BK6-22-300 Ziff. 2.4.1]`, a failsafe below
/// the site's Mindestleistung or above its connection, hours outside 2 to 24, an
/// SKI that is not one, or a site id, token variable or address used twice.
pub fn sites(specs: &[SiteSpec], stations: &[Station]) -> Result<Vec<ControlledSite>, EstateError> {
    let mut placed: BTreeMap<&str, &str> = BTreeMap::new();
    let mut sites: Vec<ControlledSite> = Vec::new();
    for (index, spec) in specs.iter().enumerate() {
        let key = |field: &str| format!("sites[{index}].{field}");
        checked_id(&spec.id).map_err(|reason| invalid(key("id"), reason))?;
        for other in &sites {
            if other.spec.id == spec.id {
                return Err(invalid(key("id"), format!("{} is listed twice", spec.id)));
            }
            if other.spec.token_env.variable() == spec.token_env.variable() {
                return Err(invalid(
                    key("token_env"),
                    format!(
                        "{} is already the token of site {}: a token opens one site",
                        spec.token_env.variable(),
                        other.spec.id
                    ),
                ));
            }
        }
        if spec.connection_kw <= Decimal::ZERO {
            return Err(invalid(key("connection_kw"), "a connection carries power"));
        }
        if !(2..=24).contains(&spec.failsafe_hours) {
            return Err(invalid(
                key("failsafe_hours"),
                format!("{} is not 2 to 24 hours [LPC-022]", spec.failsafe_hours),
            ));
        }
        let digits = spec
            .eebus
            .control_box_ski
            .chars()
            .filter(|c| !matches!(c, ' ' | ':' | '-'))
            .collect::<Vec<_>>();
        if digits.len() != 40 || !digits.iter().all(char::is_ascii_hexdigit) {
            return Err(invalid(
                key("eebus.control_box_ski"),
                "an SKI is 40 hexadecimal digits, as printed on the control box",
            ));
        }
        if spec.stations.is_empty() {
            return Err(invalid(key("stations"), "a site has at least one station"));
        }
        let mut points = Vec::with_capacity(spec.stations.len());
        for (position, listed) in spec.stations.iter().enumerate() {
            let field = format!("sites[{index}].stations[{position}]");
            let point =
                point_of(listed, stations).map_err(|reason| invalid(field.clone(), reason))?;
            if let Some(other) = placed.insert(&listed.identity, &spec.id) {
                return Err(invalid(
                    field,
                    format!("{} is already at site {other}", listed.identity),
                ));
            }
            if points
                .iter()
                .chain(sites.iter().flat_map(|site| &site.points))
                .any(|other: &Point| other.device.evse_id() == point.device.evse_id())
            {
                return Err(invalid(
                    field,
                    format!("{} is listed twice", point.device.evse_id()),
                ));
            }
            points.push(point);
        }
        let site = emob_smart::Site {
            connection_kw: spec.connection_kw,
            devices: points.iter().map(|point| point.device.clone()).collect(),
        };
        let minimum = site.minimum().kw;
        if minimum > spec.connection_kw {
            return Err(invalid(
                key("connection_kw"),
                format!(
                    "{} kW does not carry the site's own minimum of {minimum} kW [BK6-22-300 Ziff. 4.5]",
                    spec.connection_kw
                ),
            ));
        }
        let failsafe_kw = spec.failsafe_kw.unwrap_or(minimum);
        if failsafe_kw < minimum || failsafe_kw > spec.connection_kw {
            return Err(invalid(
                key("failsafe_kw"),
                format!(
                    "{failsafe_kw} kW is not between the site's minimum of {minimum} kW \
                     [BK6-22-300 Ziff. 4.5] and its connection of {} kW",
                    spec.connection_kw
                ),
            ));
        }
        sites.push(ControlledSite {
            spec: spec.clone(),
            site,
            points,
            failsafe_kw,
        });
    }
    Ok(sites)
}

pub(super) fn checked_id(id: &str) -> Result<(), String> {
    let lawful = (1..=32).contains(&id.len())
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    lawful.then_some(()).ok_or_else(|| {
        format!("{id:?} is not 1 to 32 lowercase letters, digits and \"-\", starting with a letter or digit")
    })
}

/// The point of a listed station, judged by the same three conditions as the
/// obligation calendar.
fn point_of(listed: &SiteStation, stations: &[Station]) -> Result<Point, String> {
    let station = stations
        .iter()
        .find(|station| station.identity == listed.identity)
        .ok_or_else(|| format!("{} is not a [[stations]] entry", listed.identity))?;
    if !(1..=3).contains(&listed.phases) {
        return Err(format!("{} phases are not one to three", listed.phases));
    }
    let mut profile = ChargePointProfile::bare(
        station.evse.clone(),
        time::OffsetDateTime::UNIX_EPOCH.date(),
    );
    profile.accessibility = if station.publicly_accessible {
        Accessibility::Public
    } else {
        Accessibility::Private
    };
    profile.rated_power_kw = station.rated_power_kw;
    profile.grid = GridConnection {
        level: GridLevel::LowVoltage,
        capacity_kw: station.rated_power_kw,
        always_controllable: true,
        grid_reduction_takes_priority: true,
    };
    let mut device = SteuVe::of(&profile, listed.control)
        .map_err(|why| format!("{}: {why}", listed.identity))?
        .on_phases(listed.phases);
    if listed.switches_to_one_phase {
        device = device.switching_to_single_phase();
    }
    Ok(Point {
        identity: listed.identity.clone(),
        ocpp: station.ocpp,
        device,
        phases: listed.phases,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Deserialize)]
    struct Estate {
        stations: Vec<Station>,
        sites: Vec<SiteSpec>,
    }

    fn station(identity: &str, evse: &str, public: bool, kw: &str) -> String {
        format!(
            r#"
[[stations]]
identity = "{identity}"
publicly_accessible = {public}
security_profile = 2
password_hash = "x"
ocpp = "2.0.1"
evse = "{evse}"
rated_power_kw = "{kw}"
tariff = "t"
connector = "iec62196_t2"
location = {{ id = "d", name = "Depot", street = "Am Hof", house_number = "1", postal_code = "10115", city = "Berlin", country = "DE", latitude = "52.5", longitude = "13.4", time_zone = "Europe/Berlin" }}
"#
        )
    }

    fn site(id: &str, stations: &str, more: &str) -> String {
        format!(
            r#"
[[sites]]
id = "{id}"
name = "Depot"
connection_kw = "40"
url = "http://127.0.0.1:9586"
token_env = "TOKEN_{id}"
stations = [{stations}]
{more}
[sites.eebus]
listen = "127.0.0.1:0"
certificate = "c.pem"
key = "k.pem"
control_box_ski = "5555 AAAA FFFF 1111 CCCC 3333 EEEE DDDD 9999 2222"
"#
        )
    }

    fn judged(sites_text: &str) -> Result<Vec<ControlledSite>, String> {
        let text = [
            station("CP-1", "DE*ABC*E00001", false, "11"),
            station("CP-2", "DE*ABC*E00002", false, "22"),
            station("CP-PUBLIC", "DE*ABC*E00003", true, "150"),
            station("CP-SMALL", "DE*ABC*E00004", false, "3.7"),
            sites_text.to_owned(),
        ]
        .concat();
        let estate: Estate = crate::estate::from_str(&text).map_err(|e| e.to_string())?;
        sites(&estate.sites, &estate.stations).map_err(|error| error.to_string())
    }

    const ONE: &str = r#"{ identity = "CP-1" }"#;
    const BOTH: &str = r#"{ identity = "CP-2" }, { identity = "CP-1", control = "direct" }"#;

    #[test]
    fn a_site_is_its_points_in_serving_order_held_at_its_minimum() {
        let sites = judged(&site("depot", BOTH, "")).expect("it fits");
        let depot = &sites[0];
        let order: Vec<&str> = depot.points.iter().map(|p| p.identity.as_str()).collect();
        assert_eq!(order, ["CP-2", "CP-1"]);
        // One direct point and one on the EMS: 4.2 kW each.
        assert_eq!(depot.failsafe_kw, Decimal::new(84, 1));
        assert_eq!(depot.spec.failsafe_hours, 2);
    }

    #[test]
    fn sr_503_a_site_that_does_not_fit_its_estate_is_refused_by_name() {
        let two = |second: &str| [site("a", ONE, ""), second.to_owned()].concat();
        for (text, field, why) in [
            (
                site("a", r#"{ identity = "CP-9" }"#, ""),
                "sites[0].stations[0]",
                "CP-9 is not a [[stations]] entry",
            ),
            (
                site("a", r#"{ identity = "CP-PUBLIC" }"#, ""),
                "sites[0].stations[0]",
                "publicly accessible",
            ),
            (
                site("a", r#"{ identity = "CP-SMALL" }"#, ""),
                "sites[0].stations[0]",
                "CP-SMALL",
            ),
            (
                two(&site("b", ONE, "")),
                "sites[1].stations[0]",
                "already at site a",
            ),
            (
                site("a", &[ONE, ONE].join(","), ""),
                "sites[0].stations[1]",
                "already at site a",
            ),
            (
                site("a", ONE, "failsafe_kw = \"4.1\""),
                "sites[0].failsafe_kw",
                "4.2 kW",
            ),
            (
                site("a", ONE, "failsafe_kw = \"41\""),
                "sites[0].failsafe_kw",
                "connection of 40 kW",
            ),
            (
                site("a", ONE, "failsafe_hours = 1"),
                "sites[0].failsafe_hours",
                "[LPC-022]",
            ),
            (site("a", "", ""), "sites[0].stations", "at least one"),
            (site("A b", ONE, ""), "sites[0].id", "lowercase"),
            (
                site("a", ONE, "").replace("5555 AAAA", "5555"),
                "sites[0].eebus.control_box_ski",
                "40 hexadecimal",
            ),
            (
                two(&site("b", r#"{ identity = "CP-2" }"#, "").replace("TOKEN_b", "TOKEN_a")),
                "sites[1].token_env",
                "opens one site",
            ),
        ] {
            let refused = judged(&text).expect_err(field);
            assert!(
                refused.contains(field) && refused.contains(why),
                "{field}: {refused}"
            );
        }
    }
}
