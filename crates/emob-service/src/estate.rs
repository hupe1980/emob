//! The estate: one file every daemon reads its own sections of.
//!
//! A daemon declares a struct of the sections it reads, made of the types below, and
//! [`load`] deserialises the text into it. A section the daemon does not name is not
//! read, so a malformed tariff does not stop `empd`; one it names is read with
//! `deny_unknown_fields`, so a typo in a key is refused.
//!
//! # Refusals
//!
//! A refusal carries the line, the column and the key. Identifiers deserialise through
//! their validating constructors (`PartyId`, `EvseId`), so `evse = "nonsense"` is refused
//! at its line. Checks that need a domain crate (a meter key's curve, a tariff's shape)
//! name `section[index].field`.
//!
//! # Secrets
//!
//! Every field for a credential ends in `_env` and holds the name of an environment
//! variable ([`EnvRef`]). Never write a secret into the file: it is reviewed, copied and
//! put into images.

use core::fmt;
use std::path::{Path, PathBuf};

use emob_core::{ContractId, EvseId, PartyId};
use rust_decimal::Decimal;
use serde::Deserialize;

use crate::config::Secret;

/// The environment variable naming the estate file.
pub const PATH_VARIABLE: &str = "EMOB_ESTATE";

/// Where the estate is: `EMOB_ESTATE`, or `estate.toml` in the working
/// directory.
#[must_use]
pub fn path() -> PathBuf {
    std::env::var_os(PATH_VARIABLE).map_or_else(|| PathBuf::from("estate.toml"), PathBuf::from)
}

/// Why an estate could not be read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum EstateError {
    /// The file could not be read.
    #[error(
        "the estate at {path} could not be read ({source}); set {PATH_VARIABLE} to the estate file"
    )]
    Unreadable {
        /// Which file.
        path: String,
        /// Why.
        #[source]
        source: std::io::Error,
    },
    /// A section this daemon reads does not parse.
    #[error("the estate at {path} is not one this daemon can run on:\n{detail}")]
    Malformed {
        /// Which file.
        path: String,
        /// The refusal as `rustc` would print it: what, where, and what
        /// would be valid ([`report::render`]).
        detail: String,
    },
    /// A value parsed and is not acceptable.
    #[error("the estate's {key} is refused: {reason}")]
    Invalid {
        /// The key, as `section[index].field`.
        key: String,
        /// Why.
        reason: String,
    },
    /// A secret the estate names is not set in the environment.
    #[error(
        "the estate's {key} names the environment variable {variable}, which is not set: a \
         secret is never written into the estate, so the deployment has to supply it"
    )]
    Unset {
        /// The variable.
        variable: String,
        /// The key that named it.
        key: String,
    },
}

/// Read the sections `T` declares from the estate at `path`.
///
/// # Errors
///
/// [`EstateError::Unreadable`] and [`EstateError::Malformed`].
pub fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, EstateError> {
    let display = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|source| EstateError::Unreadable {
        path: display.clone(),
        source,
    })?;
    parse(&text, &display)
}

/// [`load`] from text.
///
/// # Errors
///
/// [`EstateError::Malformed`].
pub fn from_str<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, EstateError> {
    parse(text, "<in memory>")
}

/// [`load`] from text read from `path`, so a refusal names the file.
///
/// # Errors
///
/// [`EstateError::Malformed`].
pub fn from_str_at<T: serde::de::DeserializeOwned>(
    text: &str,
    path: &str,
) -> Result<T, EstateError> {
    parse(text, path)
}

fn parse<T: serde::de::DeserializeOwned>(text: &str, path: &str) -> Result<T, EstateError> {
    toml::from_str(text).map_err(|error: toml::de::Error| EstateError::Malformed {
        path: path.to_owned(),
        detail: report::render(path, text, error.span(), error.message()),
    })
}

pub mod report;

/// The whole estate: every section any daemon reads.
///
/// `cargo xtask check` and the published JSON Schema describe this one; each daemon reads
/// a narrower view. A section no daemon reads is refused, so `[[subscriber]]` for
/// `[[subscribers]]` is an error.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Estate {
    /// Where this estate runs: every event's `source` names it.
    pub deployment: Deployment,
    /// Whom the platform acts as.
    pub parties: Parties,
    /// The fleet.
    #[serde(default)]
    pub stations: Vec<Station>,
    /// The grid operator's feeders: a limit over a set of stations (`csmsd`).
    #[serde(default)]
    pub feeders: Vec<FeederSpec>,
    /// The sites a grid operator may limit under § 14a `EnWG` (`sited`).
    #[serde(default)]
    pub sites: Vec<SiteSpec>,
    /// The points where a car may feed energy back (`csmsd`).
    #[serde(default)]
    pub feed_back: Vec<FeedBackSpec>,
    /// Whom to tell about a vulnerability in this deployment: every daemon the
    /// internet reaches answers `/.well-known/security.txt` with it.
    #[serde(default)]
    pub security: Option<Security>,
    /// The keys that make energy billable.
    #[serde(default)]
    pub meter_keys: Vec<MeterKey>,
    /// The tariffs stations name.
    #[serde(default)]
    pub tariffs: Vec<TariffSpec>,
    /// Explicitly approved public provider plans (AFIR Art. 5(5)).
    #[serde(default)]
    pub public_plans: Vec<PublicPlan>,
    /// Partner CPOs' points a provider plan may be offered at.
    #[serde(default)]
    pub external_points: Vec<ExternalPoint>,
    /// The roaming partners.
    #[serde(default)]
    pub partners: Vec<Partner>,
    /// How invoices are issued (`billd`).
    #[serde(default)]
    pub billing: Option<BillingSection>,
    /// The account system closed retail months are handed to (`billd`).
    #[serde(default)]
    pub account_system: Option<AccountSystem>,
    /// Driver contracts `empd` seeds.
    #[serde(default)]
    pub contracts: Vec<ContractSeed>,
    /// Private bill-to accounts available for native enrolment.
    #[serde(default)]
    pub retail_accounts: Vec<RetailAccount>,
    /// Unassigned provider RFID cards available for native enrolment.
    #[serde(default)]
    pub card_stock: Vec<CardStock>,
    /// Where the operator's staff sign in, and what their roles allow.
    #[serde(default)]
    pub staff: Option<Staff>,
    /// Agents that reach a station through `csmsd`'s gate.
    #[serde(default)]
    pub agents: Vec<Agent>,
    /// `agentd`, which runs the agents emob brings.
    #[serde(default)]
    pub agentd: Option<Agentd>,
    /// The OCPP listener.
    #[serde(default)]
    pub csms: Option<Csms>,
    /// The operator page.
    #[serde(default)]
    pub desk: Option<Desk>,
    /// Public origin of the customer portal.
    #[serde(default)]
    pub portal: Option<Portal>,
    /// Where receipt links point.
    #[serde(default)]
    pub receipts: Option<ReceiptSection>,
    /// Where the daemons are.
    #[serde(default)]
    pub services: Option<Services>,
    /// The roaming node.
    #[serde(default)]
    pub roaming: Option<Roaming>,
    /// The keys journal heads are signed under.
    #[serde(default)]
    pub witness: Witness,
    /// Systems outside the estate that receive events.
    #[serde(default)]
    pub subscribers: Vec<Subscriber>,
    /// Systems outside the estate that send events to it.
    #[serde(default)]
    pub senders: Vec<Sender>,
    /// Registered Mobilithek offers for the static DATEX II table and dynamic updates.
    #[serde(default)]
    pub mobilithek: Option<Mobilithek>,
    /// A shared store for the journals, where an instance can take over.
    #[serde(default)]
    pub journal: Option<JournalStore>,
    /// Announcements for the THG-Quote newer than this version knows (`csmsd`).
    #[serde(default)]
    pub quota: Quota,
}

/// `[quota]` — Bundesanzeiger announcements for the THG-Quote that are newer
/// than this version. A year stated here wins over the one shipped.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Quota {
    /// Emissions of electricity, one entry per obligation year.
    #[serde(default)]
    pub emissions: Vec<QuotaEmissions>,
    /// Estimates per vehicle, each from an obligation year on.
    #[serde(default)]
    pub estimates: Vec<QuotaEstimates>,
}

/// The emissions announced for one obligation year `[38k §5(4), §5(5)]`, in kg
/// of CO₂ equivalent per GJ.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct QuotaEmissions {
    /// The obligation year.
    pub year: i32,
    /// The German average.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub grid: Decimal,
    /// Photovoltaics.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub photovoltaics: Decimal,
    /// Wind on land.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub wind_onshore: Decimal,
    /// Wind at sea.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub wind_offshore: Decimal,
    /// The notice, like `BAnz AT 02.11.2026 B6`.
    pub notice: String,
}

/// The estimates per vehicle and year `[38k §7(3)]`, in kWh.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct QuotaEstimates {
    /// The first obligation year they apply to.
    pub from_year: i32,
    /// Passenger cars.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub m1: Decimal,
    /// Minibuses.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub m2: Decimal,
    /// Buses.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub m3: Decimal,
    /// Light goods vehicles.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub n1: Decimal,
    /// Medium goods vehicles.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub n2: Decimal,
    /// Heavy goods vehicles.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub n3: Decimal,
    /// Every other class.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub other: Decimal,
    /// The notice.
    pub notice: String,
}

/// A feeder the grid operator limits, and the stations on it.
///
/// A start at one of these stations is admitted only into the power free under
/// `rating_kw` less `margin_percent`, and waits a random delay of up to
/// `delay_seconds` (`emob_smart::Feeder`). List only stations that do smart charging: one
/// without it ignores the start's profile and still answers `Accepted`
/// `[OCPP 2.0.1 F01.FR.12]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct FeederSpec {
    /// The grid operator's name for it.
    pub id: String,
    /// What it may carry, in kW.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^\d+(\.\d+)?$"))
    )]
    pub rating_kw: Decimal,
    /// How much of the rating is kept free, 0 to 50 %.
    #[serde(default = "feeder_margin")]
    pub margin_percent: u32,
    /// The longest random delay before a start draws, at most 1800 s.
    #[serde(default = "feeder_delay")]
    pub delay_seconds: u32,
    /// The OCPP identities of its stations.
    pub stations: Vec<String>,
}

const fn feeder_margin() -> u32 {
    10
}

const fn feeder_delay() -> u32 {
    600
}

/// Where the journals live when more than one instance can reach them.
///
/// `csmsd` runs on it with a standby: one instance writes and renews a lease
/// beside its journal; another waits, and takes over by claiming the next
/// segment once the lease is older than `lease_seconds`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct JournalStore {
    /// `s3://bucket/prefix` (credentials from the standard `AWS_*`
    /// variables) or `file:///path`; each daemon's journal is under it.
    pub store: String,
    /// How long the lease may go unrenewed before a standby takes over.
    #[serde(default = "lease_seconds")]
    pub lease_seconds: u64,
}

const fn lease_seconds() -> u64 {
    15
}

/// The origin on which customers use their portal.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Portal {
    /// External HTTPS origin, or an HTTP loopback origin for a local deployment.
    pub public_url: String,
    /// The operator's imprint, which every portal page links [DDG § 5]: an
    /// HTTPS URL. Without it `/readyz` says so.
    #[serde(default)]
    pub imprint_url: Option<String>,
    /// The operator's privacy notice, which every portal page links: an HTTPS
    /// URL. Without it `/readyz` says so.
    #[serde(default)]
    pub privacy_url: Option<String>,
    /// The identity provider customers sign in at.
    pub sign_in: SignIn,
}

/// `[mobilithek]` configures the separate static and dynamic offers that
/// `poid` delivers to the national access point. See `[AFIR Art. 20(2)]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Mobilithek {
    /// Maximum age of a connector report before the feed marks availability unknown.
    #[serde(default = "default_status_max_age_secs")]
    pub status_max_age_secs: u32,
    /// Push URL of the separately registered dynamic offer, linked to the static offer.
    pub dynamic_url: String,
    /// The publication's push address the Mobilithek issued — `https://`,
    /// or `http://` on loopback for a mock.
    pub url: String,
    /// The client certificate (PEM) the Mobilithek authenticates the
    /// operator by; required for `https://`.
    #[serde(default)]
    pub client_cert: Option<String>,
    /// Its private key (PEM).
    #[serde(default)]
    pub client_key: Option<String>,
}

const fn default_status_max_age_secs() -> u32 {
    86_400
}

/// `[receipts]` — read by `csmsd`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ReceiptSection {
    /// The origin a driver reaches the shell at; links are
    /// `<public_url>/r/<token>`.
    pub public_url: String,
}

/// The JSON Schema of [`Estate`], as `schemas/estate.schema.json` holds it.
#[cfg(feature = "schema")]
#[must_use]
pub fn json_schema() -> serde_json::Value {
    let mut schema =
        serde_json::to_value(schemars::schema_for!(Estate)).unwrap_or(serde_json::Value::Null);
    if let Some(object) = schema.as_object_mut() {
        object.insert(
            "$id".to_owned(),
            "https://hupe1980.github.io/emob/schemas/estate.schema.json".into(),
        );
        object.insert("title".to_owned(), "emob estate".into());
    }
    schema
}

#[cfg(feature = "schema")]
mod schema {
    //! Schemas for the section fields whose type is not this crate's.

    use schemars::{Schema, SchemaGenerator, json_schema};

    /// `[[stations]] connector`, in the spelling the estate accepts.
    pub fn connector(_: &mut SchemaGenerator) -> Schema {
        use emob_core::ConnectorType as C;
        let names: Vec<serde_json::Value> = [
            C::Iec62196T2,
            C::Iec62196T2Combo,
            C::Iec62196T1,
            C::Iec62196T1Combo,
            C::Chademo,
            C::Iec62196T3A,
            C::DomesticF,
            C::Cee5,
        ]
        .iter()
        .filter_map(|c| serde_json::to_value(c).ok())
        .collect();
        json_schema!({ "type": "string", "enum": names })
    }

    /// `[[sites]] stations.control`, in the spelling the estate accepts.
    pub fn control(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "string", "enum": ["ems", "direct"] })
    }

    /// `[[stations]] security_profile`: OCPP security profile 1, 2 or 3.
    pub fn security_profile(_: &mut SchemaGenerator) -> Schema {
        json_schema!({ "type": "integer", "minimum": 1, "maximum": 3 })
    }
}

/// Where secrets are looked up: the process environment in a daemon, a map in
/// a test that starts several daemons in one process.
pub type Env = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// The process environment.
#[must_use]
pub fn process_env() -> Env {
    std::sync::Arc::new(|name| std::env::var(name).ok())
}

/// The name of an environment variable that holds a secret.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct EnvRef(String);

impl EnvRef {
    /// A reference to `variable`.
    #[must_use]
    pub fn new(variable: impl Into<String>) -> Self {
        Self(variable.into())
    }

    /// The variable's name.
    #[must_use]
    pub fn variable(&self) -> &str {
        &self.0
    }

    /// Read the secret from the process environment.
    ///
    /// `key` is the estate key that named the variable, for the refusal.
    ///
    /// # Errors
    ///
    /// [`EstateError::Unset`] when the variable is absent or empty — an empty
    /// secret is a verifier that accepts a forger who also sends nothing.
    pub fn resolve(&self, key: &str) -> Result<Secret, EstateError> {
        self.resolve_from(key, |name| std::env::var(name).ok())
    }

    /// The same, in an [`Env`].
    ///
    /// # Errors
    ///
    /// [`EstateError::Unset`].
    pub fn resolve_in(&self, key: &str, env: &Env) -> Result<Secret, EstateError> {
        self.resolve_from(key, |name| env(name))
    }

    /// The same, against a lookup the caller supplies.
    ///
    /// # Errors
    ///
    /// [`EstateError::Unset`].
    pub fn resolve_from(
        &self,
        key: &str,
        lookup: impl FnOnce(&str) -> Option<String>,
    ) -> Result<Secret, EstateError> {
        match lookup(&self.0) {
            Some(value) if !value.is_empty() => Ok(Secret::new(value)),
            _ => Err(EstateError::Unset {
                variable: self.0.clone(),
                key: key.to_owned(),
            }),
        }
    }
}

impl fmt::Debug for EnvRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "${}", self.0)
    }
}

/// `[security]`: the deployment's own security.txt [RFC 9116].
///
/// The operator writes and signs the file; `file` names the signed result, which `csmsd`,
/// `billd` and `portald` serve as written. The other fields are the input of
/// `emob security-txt`, which drafts the file from them. Without `file` no daemon answers
/// `/.well-known/security.txt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Security {
    file: Option<PathBuf>,
    contact: Vec<String>,
    expires: Option<String>,
    encryption: Vec<String>,
    acknowledgments: Option<String>,
    policy: Option<String>,
    preferred_languages: Vec<String>,
    csaf: Vec<String>,
}

#[derive(Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct RawSecurity {
    /// The operator's signed security.txt, served as written.
    #[serde(default)]
    file: Option<PathBuf>,
    /// For the draft: `mailto:`, `https://` or `tel:` URIs, most preferred first.
    #[serde(default)]
    contact: Vec<String>,
    /// For the draft: when the file lapses, RFC 3339, under a year ahead.
    #[serde(default)]
    expires: Option<String>,
    /// For the draft: where the operator's encryption key is (`https://`,
    /// `openpgp4fpr:` or `dns:`).
    #[serde(default)]
    encryption: Vec<String>,
    /// For the draft: an `https://` page thanking reporters.
    #[serde(default)]
    acknowledgments: Option<String>,
    /// For the draft: an `https://` link to the disclosure policy.
    #[serde(default)]
    policy: Option<String>,
    /// For the draft: language tags a report may be written in (`de`, `en`).
    #[serde(default)]
    preferred_languages: Vec<String>,
    /// For the draft: `https://` links to the operator's CSAF provider metadata.
    #[serde(default)]
    csaf: Vec<String>,
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for Security {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Security".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        RawSecurity::json_schema(generator)
    }
}

impl<'de> Deserialize<'de> for Security {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        // Through `new`, so a value that could add a line to the draft is
        // refused wherever it comes from.
        let raw = RawSecurity::deserialize(deserializer)?;
        Self::new(SecurityFields {
            file: raw.file,
            contact: raw.contact,
            expires: raw.expires,
            encryption: raw.encryption,
            acknowledgments: raw.acknowledgments,
            policy: raw.policy,
            preferred_languages: raw.preferred_languages,
            csaf: raw.csaf,
        })
        .map_err(D::Error::custom)
    }
}

/// What [`Security::new`] is built from: the `[security]` section's fields.
#[derive(Debug, Clone, Default)]
pub struct SecurityFields {
    /// The operator's signed file.
    pub file: Option<PathBuf>,
    /// `Contact` URIs.
    pub contact: Vec<String>,
    /// `Expires`, RFC 3339.
    pub expires: Option<String>,
    /// `Encryption` URIs.
    pub encryption: Vec<String>,
    /// `Acknowledgments`.
    pub acknowledgments: Option<String>,
    /// `Policy`.
    pub policy: Option<String>,
    /// `Preferred-Languages`.
    pub preferred_languages: Vec<String>,
    /// `CSAF`.
    pub csaf: Vec<String>,
}

impl Security {
    /// The section, each value checked against the field it fills [RFC 9116 §2.5]:
    /// `Contact` a `mailto:`, `https://` or `tel:` URI; `Expires` RFC 3339;
    /// `Encryption` `https://`, `openpgp4fpr:` or `dns:`; the other links
    /// `https://`; a language a tag. No value may hold a space or a control
    /// character, so none can add a line.
    ///
    /// # Errors
    ///
    /// Names the first value that does not fit its field.
    pub fn new(fields: SecurityFields) -> Result<Self, String> {
        let line =
            |text: &str| !text.is_empty() && !text.chars().any(|c| c.is_control() || c == ' ');
        let check = |field: &str, values: &[&String], schemes: &[&str]| {
            values
                .iter()
                .find(|value| !line(value) || !schemes.iter().any(|s| value.starts_with(s)))
                .map_or(Ok(()), |bad| {
                    Err(format!(
                        "security.{field} {bad:?} is not a {} URI",
                        schemes.join(" or ")
                    ))
                })
        };
        check(
            "contact",
            &fields.contact.iter().collect::<Vec<_>>(),
            &["mailto:", "https://", "tel:"],
        )?;
        check(
            "encryption",
            &fields.encryption.iter().collect::<Vec<_>>(),
            &["https://", "openpgp4fpr:", "dns:"],
        )?;
        check(
            "acknowledgments",
            &fields.acknowledgments.iter().collect::<Vec<_>>(),
            &["https://"],
        )?;
        check(
            "policy",
            &fields.policy.iter().collect::<Vec<_>>(),
            &["https://"],
        )?;
        check(
            "csaf",
            &fields.csaf.iter().collect::<Vec<_>>(),
            &["https://"],
        )?;
        if let Some(bad) = fields.expires.as_ref().filter(|at| {
            time::OffsetDateTime::parse(at, &time::format_description::well_known::Rfc3339).is_err()
        }) {
            return Err(format!(
                "security.expires {bad:?} is not an RFC 3339 date-time"
            ));
        }
        if let Some(bad) = fields.preferred_languages.iter().find(|tag| {
            tag.is_empty() || !tag.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        }) {
            return Err(format!(
                "security.preferred_languages {bad:?} is not a language tag"
            ));
        }
        Ok(Self {
            file: fields.file,
            contact: fields.contact,
            expires: fields.expires,
            encryption: fields.encryption,
            acknowledgments: fields.acknowledgments,
            policy: fields.policy,
            preferred_languages: fields.preferred_languages,
            csaf: fields.csaf,
        })
    }

    /// The signed file the daemons serve.
    #[must_use]
    pub fn file(&self) -> Option<&Path> {
        self.file.as_deref()
    }

    /// `Contact` URIs for the draft.
    #[must_use]
    pub fn contact(&self) -> &[String] {
        &self.contact
    }

    /// `Expires` for the draft.
    #[must_use]
    pub fn expires(&self) -> Option<&str> {
        self.expires.as_deref()
    }

    /// `Encryption` URIs for the draft.
    #[must_use]
    pub fn encryption(&self) -> &[String] {
        &self.encryption
    }

    /// `Acknowledgments` for the draft.
    #[must_use]
    pub fn acknowledgments(&self) -> Option<&str> {
        self.acknowledgments.as_deref()
    }

    /// `Policy` for the draft.
    #[must_use]
    pub fn policy(&self) -> Option<&str> {
        self.policy.as_deref()
    }

    /// `Preferred-Languages` for the draft.
    #[must_use]
    pub fn preferred_languages(&self) -> &[String] {
        &self.preferred_languages
    }

    /// `CSAF` URIs for the draft.
    #[must_use]
    pub fn csaf(&self) -> &[String] {
        &self.csaf
    }

    /// The signed file `[security] file` names, a relative path taken from
    /// the estate file's directory `beside`, or `None` without one.
    #[must_use]
    pub fn path(&self, beside: &Path) -> Option<PathBuf> {
        self.file.as_ref().map(|file| beside.join(file))
    }
}

/// `[deployment]`: where this estate runs.
///
/// Every event's `source` is `<origin>/tenants/<tenant>/emob/<daemon>`, so two estates
/// feeding one consumer never share a `source`, and `source` plus `id` stays the unique
/// key consumers deduplicate on (`CloudEvents` §3.1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// The estate's public origin: `https://…`, or `http://` on loopback.
    origin: String,
    /// The tenant this estate serves: lowercase letters, digits and `-`.
    tenant: String,
}

#[derive(Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
struct RawDeployment {
    /// The estate's public origin: `https://…`, or `http://` on loopback. No path.
    #[cfg_attr(feature = "schema", schemars(regex(pattern = r"^https?://[^/]+/?$")))]
    origin: String,
    /// The tenant this estate serves: lowercase letters, digits and `-`.
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = r"^[a-z0-9][a-z0-9-]{0,62}$"))
    )]
    tenant: String,
}

impl<'de> Deserialize<'de> for Deployment {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;
        // Through `new`, so an origin with a path or a malformed tenant is
        // refused on the way in, wherever the value comes from.
        let raw = RawDeployment::deserialize(deserializer)?;
        Self::new(&raw.origin, &raw.tenant).map_err(D::Error::custom)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for Deployment {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Deployment".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        RawDeployment::json_schema(generator)
    }
}

impl Deployment {
    /// A deployment at `origin` for `tenant`.
    ///
    /// # Errors
    ///
    /// [`EstateError::Invalid`] for an origin that is not `https` (or `http`
    /// on loopback) or carries a path, and for a tenant outside
    /// `^[a-z0-9][a-z0-9-]{0,62}$`.
    pub fn new(origin: &str, tenant: &str) -> Result<Self, EstateError> {
        let origin = origin.trim_end_matches('/');
        let invalid = |field: &str, reason: String| EstateError::Invalid {
            key: format!("deployment.{field}"),
            reason,
        };
        let path = origin
            .split_once("://")
            .map_or("", |(_, rest)| rest.split_once('/').map_or("", |(_, p)| p));
        if !crate::webhook::secure_target(origin) || !path.is_empty() {
            return Err(invalid(
                "origin",
                format!(
                    "{origin} must be an https origin, or http on a loopback host, with no path"
                ),
            ));
        }
        let well_formed = !tenant.is_empty()
            && tenant.len() <= 63
            && tenant
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !tenant.starts_with('-');
        if !well_formed {
            return Err(invalid(
                "tenant",
                format!("{tenant:?} must be lowercase letters, digits and -, at most 63"),
            ));
        }
        Ok(Self {
            origin: origin.to_owned(),
            tenant: tenant.to_owned(),
        })
    }

    /// The `source` of every event `daemon` emits.
    #[must_use]
    pub fn source(&self, daemon: &str) -> String {
        format!("{}/tenants/{}/emob/{daemon}", self.origin, self.tenant)
    }

    /// Whether this deployment runs on a loopback host.
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.origin.starts_with("http://")
    }
}

/// `[parties]` — whom this estate acts as.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Parties {
    /// The charge point operator: the party the stations, CDRs and invoices are
    /// issued under.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^[A-Z]{2}\*?[A-Z0-9]{3}$"))
    )]
    pub operator: PartyId,
    /// The e-mobility provider `empd` runs: the party its tokens are issued by.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^[A-Z]{2}\*?[A-Z0-9]{3}$"))
    )]
    pub provider: PartyId,
}

/// The OCPP version a station speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub enum Ocpp {
    /// OCPP 1.6J.
    #[serde(rename = "1.6")]
    V1_6,
    /// OCPP 2.0.1.
    #[serde(rename = "2.0.1")]
    V2_0_1,
    /// OCPP 2.1.
    #[serde(rename = "2.1")]
    V2_1,
}

/// A partner CPO's charging point a provider plan may be offered at.
///
/// emob does not operate it, but its driver may charge there under an emob
/// agreement. The retail price passes through the partner's published ad-hoc
/// tariff, named in `[[tariffs]]`, and adds the plan's fees — its `roaming`
/// fee among them.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ExternalPoint {
    /// The EVSE id.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub evse: EvseId,
    /// The partner CPO that operates it.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^[A-Z]{2}\*?[A-Z0-9]{3}$"))
    )]
    pub operator: PartyId,
    /// The OCPI `evse_uid` the partner names it by, when it is not the EVSE id.
    #[serde(default)]
    pub uid: Option<String>,
    /// The partner's published ad-hoc tariff at this point, by `[[tariffs]]` id.
    pub tariff: String,
    /// Where it stands.
    pub location: Location,
}

impl ExternalPoint {
    /// The OCPI `evse_uid` the partner names this point by.
    #[must_use]
    pub fn uid(&self) -> String {
        self.uid.clone().unwrap_or_else(|| self.evse.to_string())
    }
}

/// Where a station stands, as a roaming partner and the national access point
/// are told it. Coordinates are exact decimals: they travel as decimal text in
/// OCPI and DATEX II and never become a float here.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Location {
    /// The location's id, unique per operator.
    pub id: String,
    /// What a driver sees.
    pub name: String,
    /// Street.
    pub street: String,
    /// House number.
    pub house_number: String,
    /// Postal code.
    pub postal_code: String,
    /// City.
    pub city: String,
    /// ISO 3166-1 alpha-2.
    pub country: String,
    /// WGS 84 latitude.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^-?\d+(\.\d+)?$"))
    )]
    pub latitude: Decimal,
    /// WGS 84 longitude.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^-?\d+(\.\d+)?$"))
    )]
    pub longitude: Decimal,
    /// The IANA zone the site's local time is read in.
    pub time_zone: String,
}

/// `[[stations]]` — one charging station and the point it is.
#[derive(Debug, Clone, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Station {
    /// Whether this point may appear in public price and infrastructure publications.
    #[serde(default)]
    pub publicly_accessible: bool,
    /// Operator declaration that the electricity supplied is 100% renewable.
    pub fully_renewable: Option<bool>,
    /// The OCPP identity it connects under.
    pub identity: String,
    /// The security profile it must connect with
    /// `[OCPP 2.0.1 Part 2 §A00]`: 1 (Basic over plain WebSocket),
    /// 2 (Basic over TLS) or 3 (TLS client certificate). There is no profile 0.
    #[cfg_attr(feature = "schema", schemars(schema_with = "schema::security_profile"))]
    pub security_profile: SecurityProfile,
    /// Profiles 1 and 2: its Basic password as an Argon2id PHC string
    /// (`csmsd hash-password` prints one). A hash is not a credential, so it is
    /// written here rather than named as an environment variable.
    pub password_hash: Option<String>,
    /// The version it speaks.
    pub ocpp: Ocpp,
    /// The EVSE its sessions are attributed to.
    #[cfg_attr(
        feature = "schema",
        schemars(
            with = "String",
            regex(pattern = r"^[A-Z]{2}\*?[A-Z0-9]{3}\*?E[A-Z0-9*]{1,30}$")
        )
    )]
    pub evse: EvseId,
    /// What it can deliver, in kW — the `[AFIR Art. 5(4)]` threshold reads it.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^-?\d+(\.\d+)?$"))
    )]
    pub rated_power_kw: Decimal,
    /// The id of the `[[tariffs]]` entry that rates its sessions.
    pub tariff: String,
    /// The connector it offers.
    #[cfg_attr(feature = "schema", schemars(schema_with = "schema::connector"))]
    pub connector: emob_core::ConnectorType,
    /// Where it stands.
    pub location: Location,
    /// How many minutes (1–15) the station's display shows the receipt link after a
    /// session, sent as `SetDisplayMessage` `[OCPP 2.0.1 Part 2 §O]`. Absent is off: the
    /// display is public, and the next person at it can read the link.
    #[serde(default)]
    pub receipt_display_minutes: Option<u8>,
    /// The day it went into service, `YYYY-MM-DD` — the asset card's age.
    #[serde(default)]
    pub commissioned: Option<String>,
    /// Its entry in the Bundesnetzagentur's register. Without it a public
    /// point's kilowatt-hours do not count towards the THG-Quote.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub register: Option<RegisterEntry>,
    /// Whether its display shows the price and the Preisstand, and on OCPP 2.1 the price
    /// page's code. `csmsd` sends one message per tariff version after every boot, over
    /// that version's window. OCPP 1.6 has no display message.
    #[serde(default, skip_serializing_if = "core::ops::Not::not")]
    pub show_price: bool,
}

/// A point's entry in the Bundesnetzagentur's register of charge points.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, serde::Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct RegisterEntry {
    /// The id the register gave it (Ladeeinrichtungs-ID).
    pub id: String,
    /// The day its commissioning was notified `[LSV26 §4(1)]`.
    #[serde(with = "emob_core::wire::date")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^\d{4}-\d{2}-\d{2}$"))
    )]
    pub notified: time::Date,
    /// Whether it is published there, or the operator consented to it
    /// `[38k §6(3) Nr. 1]`.
    #[serde(default)]
    pub published: bool,
}

/// The OCPP security profile a station is provisioned for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(try_from = "u8", into = "u8")]
pub enum SecurityProfile {
    /// 1 — HTTP Basic over a plain WebSocket: a trusted network only.
    Basic,
    /// 2 — HTTP Basic over TLS.
    TlsBasic,
    /// 3 — a TLS client certificate.
    TlsClientCertificate,
}

impl TryFrom<u8> for SecurityProfile {
    type Error = String;
    fn try_from(number: u8) -> Result<Self, String> {
        match number {
            1 => Ok(Self::Basic),
            2 => Ok(Self::TlsBasic),
            3 => Ok(Self::TlsClientCertificate),
            other => Err(format!(
                "security_profile {other} is not 1, 2 or 3: a station that authenticates with \
                 nothing is not one this CSMS admits"
            )),
        }
    }
}

impl From<SecurityProfile> for u8 {
    fn from(profile: SecurityProfile) -> Self {
        profile.number()
    }
}

impl SecurityProfile {
    /// The profile number.
    #[must_use]
    pub const fn number(self) -> u8 {
        match self {
            Self::Basic => 1,
            Self::TlsBasic => 2,
            Self::TlsClientCertificate => 3,
        }
    }
}

/// `[csms]` — how `csmsd`'s OCPP listener is exposed.
///
/// Every path is relative to the estate file (see [`Csms::path`]).
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Csms {
    /// The server certificate chain, PEM.
    pub tls_cert: Option<PathBuf>,
    /// Its private key, PEM.
    pub tls_key: Option<PathBuf>,
    /// The CA a profile-3 station's certificate must chain to, PEM.
    pub client_ca: Option<PathBuf>,
    /// The CA stations' certificate requests are signed with. Without it a
    /// station's `SignCertificate` is answered `NotSupported`.
    #[serde(default)]
    pub station_ca: Option<StationCaFiles>,
    /// Take P-384 alone, for the TLS handshake and for certificate requests:
    /// for a fleet that has left P-256 behind (OCA-SecAdv-2026-001).
    #[serde(default)]
    pub p384_only: bool,
    /// TLS is terminated in front of `csmsd` by a proxy the operator runs.
    #[serde(default)]
    pub tls_terminated_by_proxy: bool,
    /// The most simultaneous station sessions.
    #[serde(default = "default_max_connections")]
    pub max_connections: usize,
    /// The most messages one connection may send per minute.
    #[serde(default = "default_messages_per_minute")]
    pub messages_per_minute: u32,
    /// How long a session may stay silent before it is closed.
    #[serde(default = "default_idle_timeout_secs")]
    pub idle_timeout_secs: u64,
    /// The Plug & Charge ecosystems whose contracts `csmsd` accepts at
    /// `Authorize`. Empty: a forwarded contract certificate is refused.
    #[serde(default)]
    pub plug_and_charge: Vec<PlugAndChargePool>,
    /// The most actions agents may send one station in an hour.
    #[serde(default = "default_agent_actions_per_hour")]
    pub agent_actions_per_hour: u32,
    /// The most resets and unlocks agents may send in an hour, all stations
    /// together: an outage that looks like a hundred faults does not become a
    /// hundred resets.
    #[serde(default = "default_agent_interventions_per_hour")]
    pub agent_interventions_per_hour: u32,
    /// The directory the estate file is in, which relative paths are read
    /// against. Set by the daemon that loads the file; empty (the working
    /// directory) for an estate parsed from text.
    #[serde(skip)]
    pub dir: PathBuf,
}

impl Default for Csms {
    fn default() -> Self {
        Self {
            tls_cert: None,
            tls_key: None,
            client_ca: None,
            station_ca: None,
            p384_only: false,
            tls_terminated_by_proxy: false,
            max_connections: default_max_connections(),
            messages_per_minute: default_messages_per_minute(),
            idle_timeout_secs: default_idle_timeout_secs(),
            plug_and_charge: Vec::new(),
            agent_actions_per_hour: default_agent_actions_per_hour(),
            agent_interventions_per_hour: default_agent_interventions_per_hour(),
            dir: PathBuf::new(),
        }
    }
}

/// `[csms.station_ca]`: a CA below `client_ca`, kept for stations alone.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct StationCaFiles {
    /// Its certificate, PEM.
    pub cert: PathBuf,
    /// Its private key, PEM.
    pub key: PathBuf,
    /// How many days a station's certificate is valid; more than 30.
    #[serde(default = "default_certificate_days")]
    pub days: u16,
}

const fn default_certificate_days() -> u16 {
    365
}

/// `[[csms.plug_and_charge]]`: one Plug & Charge ecosystem (Hubject,
/// GIREVE, `CharIN`, …) and the roots it publishes. A contract must reach one
/// of *this* pool's roots `[V2G2-925]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PlugAndChargePool {
    /// The pool's name, as the journal and the desk show it.
    pub pool: String,
    /// The pool's V2G or Mobility Operator roots, PEM files, for ISO 15118-2
    /// and ISO 15118-20 alike.
    pub roots: Vec<PathBuf>,
    /// The pool's OCSP responders, `http` or `https` URLs. A station's
    /// `GetCertificateStatus` is relayed only to a responder some pool names.
    #[serde(default)]
    pub ocsp: Vec<String>,
}

impl Csms {
    /// A configured path, read against the estate's directory.
    #[must_use]
    pub fn path(&self, configured: &Path) -> PathBuf {
        if configured.is_absolute() {
            configured.to_owned()
        } else {
            self.dir.join(configured)
        }
    }
}

const fn default_max_connections() -> usize {
    1024
}

const fn default_messages_per_minute() -> u32 {
    120
}

const fn default_agent_interventions_per_hour() -> u32 {
    20
}

const fn default_agent_actions_per_hour() -> u32 {
    4
}

// Three missed heartbeats at the 300 s interval `csmsd` answers a boot with.
const fn default_idle_timeout_secs() -> u64 {
    900
}

/// `[[meter_keys]]` — a meter's public key, out of band, with where it came
/// from `[OCMF §Relation of Serial Numbers]`.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MeterKey {
    /// The meter serial (`MS`).
    pub meter: String,
    /// The gateway serial (`GS`), where the key is bound to the pair.
    pub gateway: Option<String>,
    /// The curve, as `[OCMF Tab. 22]` names it (`secp256r1`, …).
    pub curve: String,
    /// The public key, hex — SEC1 or `SubjectPublicKeyInfo`.
    pub key: String,
    /// From when the key is valid (RFC 3339); unbounded when absent.
    pub valid_from: Option<String>,
    /// Until when (RFC 3339, exclusive); unbounded when absent.
    pub valid_until: Option<String>,
    /// Where the key came from — a type approval, a cabinet reading.
    pub provenance: String,
}

/// `[[tariffs]]` — one flat ad-hoc energy tariff.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TariffSpec {
    /// Its id.
    pub id: String,
    /// ISO 4217.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^[A-Z]{3}$"))
    )]
    pub currency: emob_core::Currency,
    /// The IANA zone its times are read in.
    pub time_zone: String,
    /// Gross price per kWh, VAT included — the figure a driver is shown
    /// `[PAngV §3(1)]`; [`TariffSpec::vat`] is the rate inside it.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^-?\d+(\.\d+)?$"))
    )]
    pub energy: Decimal,
    /// The VAT rate inside every price of this version, in percent.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^-?\d+(\.\d+)?$"))
    )]
    pub vat: Decimal,
    /// Gross price per minute of charging, when the tariff has one.
    #[serde(default)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<String>", regex(pattern = r"^\d+(\.\d+)?$"))
    )]
    pub per_minute: Option<Decimal>,
    /// Gross fee per minute connected while the vehicle is not requesting energy.
    #[serde(default)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<String>", regex(pattern = r"^\d+(\.\d+)?$"))
    )]
    pub occupancy_per_minute: Option<Decimal>,
    /// Gross price per session, when the tariff has one.
    #[serde(default)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<String>", regex(pattern = r"^\d+(\.\d+)?$"))
    )]
    pub session_fee: Option<Decimal>,
    /// What the driver is paid per kWh the car feeds back, when the tariff pays
    /// for it. It needs `[billing] feed_back_vat`.
    #[serde(default)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<String>", regex(pattern = r"^\d+(\.\d+)?$"))
    )]
    pub feed_back: Option<Decimal>,
    /// From when this version is in force (RFC 3339, on a quarter hour).
    ///
    /// A tariff id may appear once per version. The version without `valid_from` has
    /// always been in force, and each version ends where the next begins.
    #[serde(default)]
    pub valid_from: Option<String>,
}

impl TariffSpec {
    /// The tariff `csmsd` prices with and `tariffd` publishes.
    ///
    /// # Errors
    ///
    /// [`EstateError::Invalid`] naming `tariffs[index].<field>`.
    pub fn to_tariff(&self, index: usize) -> Result<emob_tariff::Tariff, EstateError> {
        let at = |field: &str| format!("tariffs[{index}].{field}");
        let invalid = |field: &str, reason: String| EstateError::Invalid {
            key: at(field),
            reason,
        };
        let id = self
            .id
            .parse()
            .map_err(|e: emob_core::IdError| invalid("id", e.to_string()))?;
        let zone = emob_core::TimeZone::new(&self.time_zone)
            .map_err(|e| invalid("time_zone", e.to_string()))?;
        let mut components = vec![
            emob_tariff::PriceComponent::new(emob_tariff::Dimension::Energy, self.energy)
                .with_vat(self.vat),
        ];
        if let Some(per_minute) = self.per_minute {
            // Stored per hour, as OCPI carries it; shown per minute again by
            // the display, exactly.
            components.push(
                emob_tariff::PriceComponent::new(
                    emob_tariff::Dimension::Time,
                    per_minute * Decimal::from(60),
                )
                .with_vat(self.vat),
            );
        }
        if let Some(fee) = self.occupancy_per_minute {
            let component = emob_tariff::PriceComponent::occupancy_per_minute(fee)
                .ok_or_else(|| invalid("occupancy_per_minute", "supply a nonnegative rate that converts exactly to the hourly billing unit".into()))?;
            components.push(component.with_vat(self.vat));
        }
        if let Some(fee) = self.session_fee {
            components.push(
                emob_tariff::PriceComponent::new(emob_tariff::Dimension::Flat, fee)
                    .with_vat(self.vat),
            );
        }
        let mut tariff = emob_tariff::Tariff::simple(
            id,
            self.currency,
            emob_tariff::TariffKind::AdHoc,
            zone,
            components,
        );
        tariff.feed_back = self.feed_back;
        Ok(tariff)
    }

    fn valid_from(&self, index: usize) -> Result<Option<time::OffsetDateTime>, EstateError> {
        self.valid_from
            .as_deref()
            .map(|from| {
                time::OffsetDateTime::parse(from, &time::format_description::well_known::Rfc3339)
                    .map_err(|e| EstateError::Invalid {
                        key: format!("tariffs[{index}].valid_from"),
                        reason: format!(
                            "{from} is not RFC 3339 like 2027-01-01T00:00:00+01:00 ({e})"
                        ),
                    })
            })
            .transpose()
    }
}

/// Every tariff's history by id. `csmsd` prices with it and `tariffd` publishes from it,
/// so the version a driver is shown is the version a session is rated with.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `tariffs[index]` for a version that does not build,
/// two versions of one id without a `valid_from` between them, or a history `emob-tariff`
/// refuses (a change off the quarter-hour grid).
pub fn histories(
    specs: &[TariffSpec],
) -> Result<std::collections::BTreeMap<String, emob_tariff::TariffHistory>, EstateError> {
    use std::collections::BTreeMap;
    let mut by_id: BTreeMap<&str, Vec<(usize, Option<time::OffsetDateTime>)>> = BTreeMap::new();
    for (index, spec) in specs.iter().enumerate() {
        by_id
            .entry(spec.id.as_str())
            .or_default()
            .push((index, spec.valid_from(index)?));
    }
    let mut histories = BTreeMap::new();
    for (id, mut versions) in by_id {
        versions.sort_by_key(|(_, from)| *from);
        if let [(_, None), (second, None), ..] = versions[..] {
            return Err(EstateError::Invalid {
                key: format!("tariffs[{second}].valid_from"),
                reason: format!(
                    "{id} has two versions in force from the start; give the later one a valid_from"
                ),
            });
        }
        let mut built = Vec::with_capacity(versions.len());
        for (position, (index, from)) in versions.iter().enumerate() {
            let until = versions.get(position + 1).and_then(|(_, next)| *next);
            built.push(specs[*index].to_tariff(*index)?.valid_between(*from, until));
        }
        let first = versions[0].0;
        let history = emob_tariff::TariffHistory::new(built).map_err(|e| EstateError::Invalid {
            key: format!("tariffs[{first}]"),
            reason: e.to_string(),
        })?;
        histories.insert(id.to_owned(), history);
    }
    Ok(histories)
}

/// The party details an invoice needs.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Billing {
    /// Legal name.
    pub name: String,
    /// Street and number.
    pub street: Option<String>,
    /// Postal code.
    pub post_code: Option<String>,
    /// City.
    pub city: String,
    /// ISO 3166-1 alpha-2.
    pub country: String,
    /// VAT identifier.
    pub vat_id: String,
    /// The e-mail address an e-invoice is addressed to (BT-34 / BT-49,
    /// scheme `EM`), which `XRechnung` requires of both parties.
    #[serde(default)]
    pub electronic_address: Option<String>,
}

/// The EN 16931 specification a partner's invoices are written in (BT-24).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum InvoiceSpecification {
    /// EN 16931 itself — what `[UStG §14(1)]` names for a business recipient.
    #[default]
    En16931,
    /// `XRechnung` 3.0 — a German public buyer, or a partner that asks for it.
    Xrechnung,
}

/// A SEPA direct-debit mandate a partner signed (BT-89, BT-91).
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct MandateSeed {
    /// The mandate reference.
    pub reference: String,
    /// The account debited.
    pub iban: String,
}

/// The seller's contact on an invoice (BG-6), which `XRechnung` requires.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InvoiceContact {
    /// A name or department.
    pub name: String,
    /// A telephone number.
    pub phone: String,
    /// An e-mail address.
    pub email: String,
}

/// The syntax a delivered invoice is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum InvoiceSyntax {
    /// OASIS UBL 2.1.
    #[default]
    Ubl,
    /// UN/CEFACT CII D16B.
    Cii,
}

/// `[billing.delivery]`: the operator system (ERP, Peppol provider) every issued invoice
/// is handed to, signed.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct InvoiceDelivery {
    /// Where invoices are posted: `https://`, or `http://` on loopback only.
    pub url: String,
    /// The variable holding the Standard Webhooks secret (`whsec_…`).
    pub secret_env: EnvRef,
    /// The syntax posted.
    #[serde(default)]
    pub syntax: InvoiceSyntax,
}

impl InvoiceDelivery {
    /// Resolve the ERP credential, keeping it separate from subscriber and internal keys.
    ///
    /// # Errors
    /// An unset, malformed or shared key cannot identify the operator system.
    pub fn signing_key(
        &self,
        env: &Env,
        subscribers: &[Subscription],
        internal: Option<&crate::webhook::Secret>,
    ) -> Result<crate::webhook::Secret, EstateError> {
        let field = "billing.delivery.secret_env";
        let configured = self.secret_env.resolve_in(field, env)?;
        let invalid = |reason: String| EstateError::Invalid {
            key: field.into(),
            reason,
        };
        let key = crate::webhook::Secret::standard(configured.expose())
            .map_err(|e| invalid(e.to_string()))?;
        if internal == Some(&key) || subscribers.iter().any(|s| s.secret == key) {
            return Err(invalid(
                "the invoice receiver needs its own signing key".into(),
            ));
        }
        Ok(key)
    }
}

/// `[[senders]]`: a system outside the estate that sends it events.
///
/// Each sender signs with its own Standard Webhooks secret, and may send only the
/// `dataschemas` listed: the role contracts `empd` receives. `empd` checks them, because
/// only it reads this section.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Sender {
    /// Its name; the journal attributes what it sent to `subscriber:<name>`.
    pub name: String,
    /// The variable holding its Standard Webhooks secret (`whsec_…`).
    pub secret_env: EnvRef,
    /// The `dataschema` URIs it may send.
    pub dataschemas: Vec<String>,
}

/// Subscriptions that take personal data over plain `http`, among `every`
/// type the estate sends.
///
/// Loopback `http` is allowed for a local estate; for one with a public
/// origin it carries GDPR data unencrypted between processes, which
/// `cargo xtask check` reports.
#[must_use]
pub fn plain_personal(
    subscriptions: &[Subscription],
    deployment: &Deployment,
    every: &[&emob_events::EventType],
) -> Vec<String> {
    if deployment.is_local() {
        return Vec::new();
    }
    subscriptions
        .iter()
        .filter(|s| s.url.starts_with("http://"))
        .filter(|s| {
            every
                .iter()
                .any(|e| e.classification.personal.is_some() && s.takes(e.kind))
        })
        .map(|s| s.name.clone())
        .collect()
}

/// `[[subscribers]]`: a system outside the estate that receives events.
///
/// Each event a daemon emits whose type one of `types` admits ([`emob_events::matches`])
/// is posted to `url` as a structured-mode [`emob_events::envelope::CloudEvent`], signed
/// with this subscriber's own secret, and retried until it answers `2xx`. A subscriber
/// added later receives what is emitted from then on.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Subscriber {
    /// Its name; the journal records an answer as `subscriber:<name>`.
    pub name: String,
    /// Where events are posted: `https://`, or `http://` on loopback only.
    pub url: String,
    /// The variable holding its Standard Webhooks secret (`whsec_…`).
    pub secret_env: EnvRef,
    /// The types it takes: concrete types or `*`-terminated prefixes.
    pub types: Vec<String>,
}

/// A subscriber, checked and with its own secret.
#[derive(Debug, Clone)]
pub struct Subscription {
    /// Its name.
    pub name: String,
    /// Where events go.
    pub url: String,
    /// What they are signed with.
    pub secret: crate::webhook::Secret,
    /// What it takes.
    pub types: Vec<String>,
}

impl Subscription {
    /// Whether it takes this type.
    #[must_use]
    pub fn takes(&self, event_type: &str) -> bool {
        self.types
            .iter()
            .any(|pattern| emob_events::matches(pattern, event_type))
    }
}

/// Check every subscriber and resolve its secret.
///
/// # Errors
///
/// [`EstateError::Invalid`] for a name outside the actor alphabet, a name used twice, a
/// target that is not `https` (or `http` on loopback), no types, or a pattern that can
/// admit nothing: one outside `de.emob.`, or one naming an entity of the catalogue but
/// none of its types. A pattern for an entity only a role event has is checked by its
/// sender ([`check_types`]). [`EstateError::Unset`] for a missing secret.
pub fn subscriptions(
    subscribers: &[Subscriber],
    env: &Env,
) -> Result<Vec<Subscription>, EstateError> {
    let mut out: Vec<Subscription> = Vec::with_capacity(subscribers.len());
    for (index, subscriber) in subscribers.iter().enumerate() {
        let invalid = |field: &str, reason: String| EstateError::Invalid {
            key: format!("subscribers[{index}].{field}"),
            reason,
        };
        crate::Actor::subscriber(&subscriber.name)
            .map_err(|error| invalid("name", error.to_string()))?;
        if out.iter().any(|seen| seen.name == subscriber.name) {
            return Err(invalid(
                "name",
                format!("{} is named twice", subscriber.name),
            ));
        }
        if !crate::webhook::secure_target(&subscriber.url) {
            return Err(invalid(
                "url",
                format!(
                    "{} must be https, or http on a loopback host",
                    subscriber.url
                ),
            ));
        }
        if subscriber.types.is_empty() {
            return Err(invalid("types", "names no type".to_owned()));
        }
        for pattern in &subscriber.types {
            if admits_nothing(pattern, emob_events::ALL.iter().copied()) && !role_entity(pattern) {
                return Err(invalid(
                    "types",
                    unknown(pattern, emob_events::ALL.iter().copied()),
                ));
            }
        }
        let key = format!("subscribers[{index}].secret_env");
        let secret = subscriber.secret_env.resolve_in(&key, env)?;
        let secret = crate::webhook::Secret::standard(secret.expose()).map_err(|error| {
            EstateError::Invalid {
                key: key.clone(),
                reason: format!("{} holds {error}", subscriber.secret_env.variable()),
            }
        })?;
        if out.iter().any(|prior| prior.secret == secret) {
            return Err(invalid(
                "secret_env",
                "each subscriber needs its own signing key".to_owned(),
            ));
        }
        out.push(Subscription {
            name: subscriber.name.clone(),
            url: subscriber.url.clone(),
            secret,
            types: subscriber.types.clone(),
        });
    }
    Ok(out)
}

/// Refuse a pattern that admits none of `every`, naming its key.
///
/// The strict half of the check [`subscriptions`] makes: run it where every
/// type the estate sends is known, the catalogue and the role events its
/// daemons declare. `empd` does, with its own roles.
///
/// # Errors
///
/// [`EstateError::Invalid`] for the first such pattern, at
/// `subscribers[<index>].types`, listing every type.
pub fn check_types(
    subscriptions: &[Subscription],
    every: &[&emob_events::EventType],
) -> Result<(), EstateError> {
    for (index, subscription) in subscriptions.iter().enumerate() {
        if let Some(pattern) = subscription
            .types
            .iter()
            .find(|pattern| admits_nothing(pattern, every.iter().copied()))
        {
            return Err(EstateError::Invalid {
                key: format!("subscribers[{index}].types"),
                reason: unknown(pattern, every.iter().copied()),
            });
        }
    }
    Ok(())
}

fn admits_nothing<'a>(
    pattern: &str,
    types: impl IntoIterator<Item = &'a emob_events::EventType>,
) -> bool {
    !types
        .into_iter()
        .any(|entry| emob_events::matches(pattern, entry.kind))
}

/// Whether `pattern` is a well-formed `de.emob.<entity>…` whose entity no
/// catalogue type has: a role event's, which its sender checks.
fn role_entity(pattern: &str) -> bool {
    let concrete = pattern.strip_suffix(".*").unwrap_or(pattern);
    let Some(entity) = concrete
        .strip_prefix(emob_events::PREFIX)
        .and_then(|rest| rest.split('.').next())
    else {
        return false;
    };
    emob_events::segments_are_well_formed(concrete)
        && !emob_events::ALL.iter().any(|entry| {
            entry.kind[emob_events::PREFIX.len()..]
                .split('.')
                .next()
                .is_some_and(|known| known == entity)
        })
}

fn unknown<'a>(
    pattern: &str,
    types: impl IntoIterator<Item = &'a emob_events::EventType>,
) -> String {
    let known: Vec<&str> = types.into_iter().map(|e| e.kind).collect();
    format!("{pattern} admits no type emob emits ({})", known.join(", "))
}

/// Require a separate key for internal deliveries and every external principal.
///
/// # Errors
/// Returns the offending subscriber's name if its key also signs internal events.
pub fn separate_subscriber_keys(
    list: &[Subscription],
    internal: &crate::webhook::Secret,
) -> Result<(), EstateError> {
    if let Some(entry) = list.iter().find(|s| s.secret == *internal) {
        return Err(EstateError::Invalid {
            key: format!("subscribers.{}.secret_env", entry.name),
            reason: "a subscriber must have a different key from the estate delivery key"
                .to_owned(),
        });
    }
    Ok(())
}

/// `[[partners]]` — a provider this operator settles with.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Partner {
    /// Its party id; a contract whose issuer this is routes here.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^[A-Z]{2}\*?[A-Z0-9]{3}$"))
    )]
    pub party: PartyId,
    /// What the party itself is: `emsp` where nothing is said. A partner on
    /// OCPI 2.1.1 is one of the two, because that version carries one role.
    #[serde(default = "emsp_only")]
    pub roles: Vec<PartnerRole>,
    /// Further CPO parties this platform may represent when sending or reading charge records.
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(with = "Vec<String>"))]
    pub cdr_owners: Vec<PartyId>,
    /// The variable holding the Token A handed to it out of band
    /// `[OCPI 2.3.0 §credentials]`.
    pub token_a_env: EnvRef,
    /// Whether it requires the signed data on every CDR.
    #[serde(default)]
    pub signed_data: bool,
    /// The window it settles within, in days.
    pub settles_within_days: Option<i64>,
    /// Whom `billd` invoices.
    pub billing: Billing,
    /// The specification its invoices are written in.
    #[serde(default)]
    pub specification: InvoiceSpecification,
    /// BT-10 — its reference for our invoices (a Leitweg-ID for a public buyer).
    #[serde(default)]
    pub buyer_reference: Option<String>,
    /// Its direct-debit mandate; without one, it pays by transfer.
    #[serde(default)]
    pub mandate: Option<MandateSeed>,
    /// Where the account system keeps what it owes; without it, its invoices
    /// are not handed over.
    #[serde(default)]
    pub account_system: Option<PartnerAccount>,
    /// Register with it from this side: its versions URL and the Token A it
    /// handed over out of band. Without it, the partner registers with emob.
    #[serde(default)]
    pub register: Option<Registering>,
}

/// A partner's contract account at the account system.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct PartnerAccount {
    /// The contract account (Vertragskonto) that owes the invoices.
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 128)))]
    pub account: String,
    /// The contract they are owed under: `emob:partner/<id>`. The account
    /// system takes from emob only what is emob's own.
    #[cfg_attr(
        feature = "schema",
        schemars(length(max = 128), regex(pattern = r"^emob:[a-z][a-z0-9-]*/\S+$"))
    )]
    pub contract: String,
}

impl PartnerAccount {
    /// Check both references, as the account system does.
    ///
    /// # Errors
    ///
    /// An account that is empty, too long or has spaces, and a contract that
    /// is not one of emob's.
    pub fn validate(&self) -> Result<(), EstateError> {
        let plain = |text: &str| {
            !text.is_empty()
                && text.len() <= 128
                && !text.contains(|c: char| c.is_whitespace() || c.is_control())
        };
        let invalid = |field: &str, reason: &str| EstateError::Invalid {
            key: format!("partners.account_system.{field}"),
            reason: reason.to_owned(),
        };
        if !plain(&self.account) {
            return Err(invalid("account", "1 to 128 characters without spaces"));
        }
        let kind = self
            .contract
            .strip_prefix("emob:")
            .and_then(|rest| rest.split_once('/'))
            .filter(|(kind, id)| {
                kind.starts_with(|c: char| c.is_ascii_lowercase())
                    && kind
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    && !id.is_empty()
            });
        if kind.is_none() || !plain(&self.contract) {
            return Err(invalid(
                "contract",
                "expected a contract of emob's own, such as emob:partner/DE-MSP",
            ));
        }
        Ok(())
    }
}

/// A role a roaming partner holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum PartnerRole {
    /// It operates charge points and sends emob its records.
    Cpo,
    /// It holds the drivers' contracts and takes emob's records.
    Emsp,
}

fn emsp_only() -> Vec<PartnerRole> {
    vec![PartnerRole::Emsp]
}

/// `register` on a partner: where emob starts the OCPI registration.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Registering {
    /// The partner's versions endpoint.
    pub versions: String,
    /// The variable holding the Token A the partner handed over.
    pub token_env: EnvRef,
}

/// `[billing]` — the operator's own invoicing identity.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BillingSection {
    /// The invoice number series prefix.
    pub series: String,
    /// The time zone of months, invoice dates and the year in an invoice number.
    #[serde(default = "billing_zone")]
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub time_zone: emob_core::TimeZone,
    /// The CPO seller on partner invoices.
    pub seller: Billing,
    /// The mobility provider that sells to retail customers.
    pub retail_seller: Option<Billing>,
    /// The standard VAT rate, in percent, where the energy is supplied.
    #[cfg_attr(
        feature = "schema",
        schemars(with = "String", regex(pattern = r"^-?\d+(\.\d+)?$"))
    )]
    pub vat_rate: Decimal,
    /// How energy a private person feeds back is taxed. Needed as soon as a
    /// tariff pays for it, and never assumed.
    #[serde(default)]
    pub feed_back_vat: Option<FeedBackVat>,
    /// The operator's account, paid into by transfer (BT-84).
    #[serde(default)]
    pub iban: Option<String>,
    /// The operator's SEPA creditor identifier (BT-90), for a mandate.
    #[serde(default)]
    pub creditor_id: Option<String>,
    /// The seller's contact.
    #[serde(default)]
    pub contact: Option<InvoiceContact>,
    /// The origin `billd`'s invoice pages are reached at: `<public_url>/i/<token>`.
    #[serde(default)]
    pub public_url: Option<String>,
    /// The operator system invoices are handed to.
    #[serde(default)]
    pub delivery: Option<InvoiceDelivery>,
}

fn billing_zone() -> emob_core::TimeZone {
    emob_core::TimeZone::new("Europe/Berlin")
        .unwrap_or_else(|_| unreachable!("the zone database is compiled in"))
}

/// The printable number a driver reads from a card, trimmed for exact operator lookup.
#[must_use]
pub fn printed_card_number(number: &str) -> Option<&str> {
    let value = number.trim();
    (!value.is_empty() && number.chars().count() <= 64 && !number.chars().any(char::is_control))
        .then_some(value)
}

/// One token on a seeded contract.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct TokenSeed {
    /// Optional printed number for an operator's exact card lookup (1–64 characters).
    #[serde(default)]
    #[cfg_attr(feature = "schema", schemars(length(min = 1, max = 64)))]
    pub visual_number: Option<String>,
    /// The uid the card or app presents.
    pub uid: String,
    /// `RFID`, `APP_USER`, `AD_HOC_USER`, `OTHER`.
    #[serde(rename = "type")]
    pub token_type: String,
    /// `ALWAYS`, `ALLOWED`, `ALLOWED_OFFLINE`, `NEVER`.
    pub whitelist: String,
    /// Whether it is blocked.
    #[serde(default)]
    pub blocked: bool,
}

/// An unissued physical card. Staff enter the inventory code printed on its sleeve.
#[derive(Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct CardStock {
    /// Case-sensitive inventory code, unique within this estate.
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = "^[A-Z0-9][A-Z0-9-]{0,31}$"))
    )]
    pub code: String,
    /// Canonical uppercase hexadecimal RFID UID (4, 7 or 10 bytes).
    #[cfg_attr(
        feature = "schema",
        schemars(regex(pattern = "^([A-F0-9]{8}|[A-F0-9]{14}|[A-F0-9]{20})$"))
    )]
    pub uid: String,
}

impl core::fmt::Debug for CardStock {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("CardStock").finish_non_exhaustive()
    }
}

/// Check inventory shape and uniqueness before issuing against it.
///
/// # Errors
/// Names the conflicting inventory field without printing card identifiers.
pub fn validate_card_stock(
    stock: &[CardStock],
    contracts: &[ContractSeed],
) -> Result<(), EstateError> {
    use std::collections::BTreeSet;
    let mut codes = BTreeSet::new();
    let mut uids = BTreeSet::new();
    for token in contracts.iter().flat_map(|seed| &seed.tokens) {
        uids.insert(token.uid.to_ascii_uppercase());
        if let Some(number) = &token.visual_number {
            codes.insert(number.trim().to_ascii_uppercase());
        }
    }
    for (i, card) in stock.iter().enumerate() {
        let bad = |field, reason: &str| EstateError::Invalid {
            key: format!("card_stock[{i}].{field}"),
            reason: reason.to_owned(),
        };
        let valid = |c: u8| c.is_ascii_uppercase() || c.is_ascii_digit();
        if card.code.len() > 32
            || !card.code.bytes().next().is_some_and(valid)
            || !card.code.bytes().all(|c| valid(c) || c == b'-')
            || !codes.insert(card.code.clone())
        {
            return Err(bad(
                "code",
                "expected a distinct inventory code of 1–32 uppercase letters, digits or hyphens",
            ));
        }
        if !matches!(card.uid.len(), 8 | 14 | 20)
            || !card
                .uid
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
            || !uids.insert(card.uid.clone())
        {
            return Err(bad(
                "uid",
                "expected a distinct unissued uppercase hexadecimal RFID UID of 4, 7 or 10 bytes",
            ));
        }
    }
    Ok(())
}

/// `[[contracts]]` — a driver contract `empd` seeds once.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ContractSeed {
    /// The contract id (eMAID).
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub id: ContractId,
    /// The day it starts, `YYYY-MM-DD`.
    pub from: String,
    /// Its tokens.
    #[serde(default)]
    pub tokens: Vec<TokenSeed>,
}

/// `[services]` — where the daemons reach each other, and how.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Services {
    /// `billd`'s base URL.
    pub billd: String,
    /// `roamd`'s base URL.
    pub roamd: String,
    /// `empd`'s base URL.
    pub empd: String,
    /// `csmsd`'s shell base URL: its read model and service calls, not its
    /// OCPP socket.
    pub csmsd: String,
    /// `agentd`'s base URL, when the estate runs emob's agents: `csmsd` tells it
    /// of a point that changed and a session that was refused.
    #[serde(default)]
    pub agentd: Option<String>,
    /// The variable holding the Standard Webhooks secret (`whsec_…`).
    pub webhook_secret_env: EnvRef,
    /// The variable holding the token `csmsd` presents to `empd`.
    pub service_token_env: EnvRef,
    /// How long `csmsd` waits for `empd` before answering `Invalid`.
    #[serde(default = "default_authorize_timeout_ms")]
    pub authorize_timeout_ms: u64,
    /// How often an outbox or a roaming queue is retried.
    #[serde(default = "default_retry_secs")]
    pub retry_secs: u64,
}

const fn default_authorize_timeout_ms() -> u64 {
    2000
}

const fn default_retry_secs() -> u64 {
    5
}

/// `[witness]`: what the witness trusts.
///
/// `keys` names a daemon's head-verifier key (`emob/<daemon>+<8 hex>+<base64>`, what
/// `GET /v1/<daemon>/head` sends in `Emob-Verifier-Key`). A daemon not named is pinned
/// the first time the witness sees it (trust on first use), and Heute says so.
#[derive(Debug, Clone, Default, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Witness {
    /// Daemon name → verifier key.
    #[serde(default)]
    pub keys: std::collections::BTreeMap<String, String>,
}

/// `[desk]` — the operator's desk. The daemons it reads are reached at their
/// `[services]` addresses.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Desk {
    /// Optional POI publication service for the operator delivery view.
    pub poid: Option<String>,
    /// The IANA zone the page tells the time and "today" in.
    pub time_zone: String,
    /// Where stations reach the CSMS, as an installer types it
    /// (`wss://csms.example.com/ocpp`) — printed on the onboarding sheet.
    #[serde(default)]
    pub ocpp_url: Option<String>,
    /// The origin operators and their assistants reach the desk at
    /// (`https://desk.example.com`). The desk's MCP endpoint answers only requests for
    /// this host or loopback, against DNS rebinding.
    #[serde(default)]
    pub public_url: Option<String>,
}

/// `[roaming]` — `roamd`'s face to its partners.
#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct Roaming {
    /// Where partners reach this node's OCPI root (ending in `/ocpi`).
    pub public_url: String,
    /// Hosts the credentials reach-back may contact over `http` or at a
    /// private, loopback or link-local address. Empty in production.
    #[serde(default)]
    pub reach_back_allow: Vec<String>,
}

/// Resolve the webhook secret the estate names, in the Standard Webhooks
/// spelling (`whsec_<base64>`).
///
/// # Errors
///
/// [`EstateError::Unset`], or [`EstateError::Invalid`] for a value that is not
/// `whsec_<base64>`.
pub fn webhook_secret(
    services: &Services,
    env: &Env,
) -> Result<crate::webhook::Secret, EstateError> {
    let key = "services.webhook_secret_env";
    let secret = services.webhook_secret_env.resolve_in(key, env)?;
    crate::webhook::Secret::standard(secret.expose()).map_err(|error| EstateError::Invalid {
        key: key.to_owned(),
        reason: format!("{} holds {error}", services.webhook_secret_env.variable()),
    })
}

/// The token one daemon presents to another (`services.service_token_env`).
///
/// # Errors
///
/// [`EstateError::Unset`] when the variable is missing.
pub fn service_credential(services: &Services, env: &Env) -> Result<Secret, EstateError> {
    services
        .service_token_env
        .resolve_in("services.service_token_env", env)
}

#[cfg(feature = "meter-keys")]
fn invalid(key: String, reason: &impl ToString) -> EstateError {
    EstateError::Invalid {
        key,
        reason: reason.to_string(),
    }
}

#[cfg(feature = "meter-keys")]
/// The meter-key registry, each key with the provenance the estate states: what `csmsd`
/// verifies its stations' records against, and `roamd` a partner's.
///
/// # Errors
///
/// [`EstateError::Invalid`] naming `meter_keys[index].<field>` for a curve
/// `[OCMF Tab. 23]` does not name, a key that does not decode, a window that is not RFC
/// 3339, or two keys for one component whose windows overlap.
pub fn key_registry(keys: &[MeterKey]) -> Result<emob_eichrecht::KeyRegistry, EstateError> {
    use emob_eichrecht::registry::{ComponentRef, RegisteredKey};
    let mut registry = emob_eichrecht::KeyRegistry::new();
    for (index, entry) in keys.iter().enumerate() {
        let at = |field: &str| format!("meter_keys[{index}].{field}");
        let curve = ocmf::Curve::ALL
            .into_iter()
            .find(|curve| curve.name() == entry.curve)
            .ok_or_else(|| {
                invalid(
                    at("curve"),
                    &format!("{} is not an OCMF curve", entry.curve),
                )
            })?;
        let key = ocmf::PublicKey::from_text(&entry.key, Some(curve))
            .map_err(|e| invalid(at("key"), &e))?;
        let instant = |field: &str, value: Option<&String>| {
            value
                .map(|text| {
                    time::OffsetDateTime::parse(
                        text,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .map_err(|e| invalid(at(field), &e))
                })
                .transpose()
        };
        let registered = RegisteredKey {
            key,
            valid_from: instant("valid_from", entry.valid_from.as_ref())?,
            valid_until: instant("valid_until", entry.valid_until.as_ref())?,
            provenance: entry.provenance.clone(),
        };
        let component = entry.gateway.as_ref().map_or_else(
            || ComponentRef::Meter {
                serial: entry.meter.clone(),
            },
            |gateway| ComponentRef::GatewayAndMeter {
                gateway: gateway.clone(),
                meter: entry.meter.clone(),
            },
        );
        registry
            .insert(component, registered)
            .map_err(|e| invalid(at("key"), &e))?;
    }
    Ok(registry)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ESTATE: &str = r#"
[parties]
operator = "DE*ABC"
provider = "DE*MSP"

[[stations]]
identity = "CP-1"
ocpp = "1.6"
security_profile = 1
password_hash = "$argon2id$v=19$m=19456,t=2,p=1$q1iothavEHNDTeGVTzaU5A$FPoYufVFH6pj8V/ENPoPB3jm497gMXbSv9Y82oKyfYA"
evse = "DE*ABC*E00001"
rated_power_kw = "150"
tariff = "ad-hoc"
connector = "iec62196_t2_combo"
location = { id = "LOC-1", name = "Depot", street = "Hauptstr.", house_number = "1", city = "Berlin", postal_code = "10115", country = "DE", latitude = "52.520008", longitude = "13.404954", time_zone = "Europe/Berlin" }

[[tariffs]]
id = "ad-hoc"
currency = "EUR"
time_zone = "Europe/Berlin"
energy = "0.49"
vat = "19"

[services]
billd = "http://127.0.0.1:9584"
roamd = "http://127.0.0.1:9583"
empd = "http://127.0.0.1:9585"
csmsd = "http://127.0.0.1:9001"
webhook_secret_env = "EMOB_WEBHOOK_SECRET"
service_token_env = "EMOB_SERVICE_TOKEN"
"#;

    #[derive(Debug, Deserialize)]
    struct Csms {
        parties: Parties,
        stations: Vec<Station>,
        tariffs: Vec<TariffSpec>,
        services: Services,
    }

    #[derive(Debug, Deserialize)]
    struct OnlyParties {
        parties: Parties,
    }

    #[test]
    fn a_daemon_reads_the_sections_it_names() {
        let estate: Csms = from_str(ESTATE).unwrap();
        assert_eq!(estate.parties.operator.to_string(), "DE*ABC");
        assert_eq!(estate.stations[0].ocpp, Ocpp::V1_6);
        assert_eq!(estate.stations[0].rated_power_kw, Decimal::from(150));
        assert_eq!(estate.tariffs[0].energy.to_string(), "0.49");
        assert_eq!(estate.services.authorize_timeout_ms, 2000, "the default");
        assert_eq!(estate.services.retry_secs, 5);
    }

    #[test]
    fn a_section_a_daemon_does_not_read_cannot_stop_it() {
        // A broken tariff is csmsd's problem, not empd's.
        let broken = ESTATE.replace(r#"energy = "0.49""#, r#"energy = "cheap""#);
        assert!(from_str::<Csms>(&broken).is_err());
        let estate: OnlyParties = from_str(&broken).expect("parties alone still parse");
        assert_eq!(estate.parties.provider.to_string(), "DE*MSP");
    }

    #[test]
    fn sr_036_a_bad_identifier_is_refused_naming_its_key() {
        let broken = ESTATE.replace(r#"evse = "DE*ABC*E00001""#, r#"evse = "not an evse""#);
        let error = from_str::<Csms>(&broken).expect_err("an EVSE id that is not one");
        let text = error.to_string();
        assert!(text.contains("evse"), "{text}");
        assert!(
            text.contains(":11:8"),
            "the line and column are named too: {text}"
        );
    }

    #[test]
    fn sr_036_an_unknown_key_is_a_refusal_rather_than_a_default() {
        let broken = ESTATE.replace(
            r#"tariff = "ad-hoc""#,
            "tarif = \"ad-hoc\"\ntariff = \"ad-hoc\"",
        );
        let text = from_str::<Csms>(&broken).expect_err("a typo").to_string();
        assert!(text.contains("tarif"), "{text}");
    }

    #[test]
    fn sr_035_a_secret_is_a_variable_name_and_an_unset_one_refuses() {
        let estate: Csms = from_str(ESTATE).unwrap();
        let reference = &estate.services.webhook_secret_env;
        assert_eq!(reference.variable(), "EMOB_WEBHOOK_SECRET");

        let error = reference
            .resolve_from("services.webhook_secret_env", |_| None)
            .expect_err("unset");
        let text = error.to_string();
        assert!(text.contains("EMOB_WEBHOOK_SECRET"), "{text}");
        assert!(text.contains("services.webhook_secret_env"), "{text}");

        // An empty variable is not a secret either.
        assert!(
            reference
                .resolve_from("k", |_| Some(String::new()))
                .is_err()
        );

        let secret = reference
            .resolve_from("k", |_| Some("whsec_c2VjcmV0".to_owned()))
            .unwrap();
        assert_eq!(format!("{secret:?}"), "Secret(…)", "and it never prints");
    }

    #[test]
    fn unissued_inventory_has_unique_codes_and_canonical_unassigned_uids() {
        // native-driver-enrolment/SR-301
        let make = |code: &str, uid: &str| super::CardStock {
            code: code.into(),
            uid: uid.into(),
        };
        let estate: super::Estate =
            from_str(include_str!("../../../deploy/estate.example.toml")).unwrap();
        super::validate_card_stock(&estate.card_stock, &estate.contracts).unwrap();
        for bad in [
            make("A-7", "04A1B2C3D4E5F6"), // already seeded
            make("MOB-1001", "1234ABCD"),  // ambiguous printed label
            make("-CARD", "1234ABCD"),
            make("CARD", "1234abcd"),
            make("CARD", "1234"),
        ] {
            assert!(
                super::validate_card_stock(std::slice::from_ref(&bad), &estate.contracts).is_err()
            );
            assert!(!format!("{bad:?}").contains(&bad.uid));
        }
        let malformed = include_str!("../../../deploy/estate.example.toml")
            .replace("uid = \"04AB0000000004\"", "uid = 12345678");
        let diagnostic = from_str::<super::Estate>(&malformed)
            .unwrap_err()
            .to_string();
        assert!(
            diagnostic.contains("invalid card configuration") && !diagnostic.contains("12345678")
        );
        for conflicting in [make("A", "12345678"), make("B", "11111111")] {
            assert!(
                super::validate_card_stock(&[make("A", "11111111"), conflicting], &[]).is_err()
            );
        }
    }

    #[test]
    fn the_demo_estate_parses_for_every_reader() {
        #[derive(Debug, Deserialize)]
        #[allow(dead_code, reason = "parsed to prove it parses")]
        struct Everything {
            parties: Parties,
            stations: Vec<Station>,
            meter_keys: Vec<MeterKey>,
            tariffs: Vec<TariffSpec>,
            partners: Vec<Partner>,
            billing: BillingSection,
            contracts: Vec<ContractSeed>,
            staff: Staff,
            services: Services,
            roaming: Roaming,
            csms: super::Csms,
        }
        for text in [
            include_str!("../../../deploy/estate.example.toml"),
            include_str!("../../../deploy/estate.compose.toml"),
        ] {
            let estate: Everything =
                from_str(text).expect("the demo estate is one every daemon runs on");
            assert!(!estate.meter_keys.is_empty());
            estate.staff.validate().unwrap();
            // The demo runs with profile 2 and TLS on.
            assert_eq!(
                estate.stations[0].security_profile,
                SecurityProfile::TlsBasic
            );
            assert!(estate.csms.tls_cert.is_some() && !estate.csms.tls_terminated_by_proxy);
        }
    }

    #[test]
    fn sr_042_a_station_with_no_profile_or_profile_0_is_refused() {
        let missing = ESTATE.replace("security_profile = 1\n", "");
        let text = from_str::<Csms>(&missing)
            .expect_err("no profile")
            .to_string();
        assert!(text.contains("security_profile"), "{text}");
        let zero = ESTATE.replace("security_profile = 1", "security_profile = 0");
        let text = from_str::<Csms>(&zero).expect_err("profile 0").to_string();
        assert!(text.contains("not 1, 2 or 3"), "{text}");
    }

    #[test]
    fn a_subscriber_is_checked_before_anything_is_sent_to_it() {
        let env: Env = std::sync::Arc::new(|name| {
            (name == "SUB_SECRET").then(|| "whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw".to_owned())
        });
        let subscriber = |name: &str, url: &str, types: &[&str]| Subscriber {
            name: name.to_owned(),
            url: url.to_owned(),
            secret_env: EnvRef("SUB_SECRET".to_owned()),
            types: types.iter().map(|t| (*t).to_owned()).collect(),
        };
        let fine = subscriptions(
            &[subscriber(
                "warehouse",
                "https://dwh.example/in",
                &["de.emob.*"],
            )],
            &env,
        )
        .unwrap();
        assert!(fine[0].takes(emob_events::cdr::ISSUED.kind));
        assert!(fine[0].takes(emob_events::invoice::ISSUED.kind));

        // platform-interfaces/SR-030: distinct names cannot share authority.
        assert!(separate_subscriber_keys(&fine, &fine[0].secret).is_err());
        let delivery = InvoiceDelivery {
            url: "https://erp.example/invoices".into(),
            secret_env: EnvRef("SUB_SECRET".into()),
            syntax: InvoiceSyntax::Ubl,
        };
        assert!(delivery.signing_key(&env, &fine, None).is_err());
        assert!(
            delivery
                .signing_key(&env, &[], Some(&fine[0].secret))
                .is_err()
        );
        assert!(delivery.signing_key(&env, &[], None).is_ok());
        let shared_key = subscriptions(
            &[
                subscriber("billing", "https://billing.example", &["*"]),
                subscriber("warehouse", "https://warehouse.example", &["*"]),
            ],
            &env,
        )
        .unwrap_err();
        assert!(shared_key.to_string().contains("own signing key"));
        let refused = |s: Subscriber| subscriptions(&[s], &env).unwrap_err().to_string();
        assert!(
            refused(subscriber(
                "dwh",
                "https://dwh.example",
                &["de.emob.cdr.isued"]
            ))
            .contains("admits no type")
        );
        // SR-408: what the shell can know is wrong, it refuses; a role event's
        // entity it leaves to the daemon that declares it.
        for wrong in [
            "cdr.issued",
            "de.emob.cdr.isued",
            "de.emob.cdr.issued.*",
            "de.ems.site.erased",
        ] {
            assert!(
                refused(subscriber("dwh", "https://dwh.example", &[wrong]))
                    .contains("subscribers[0].types"),
                "{wrong}"
            );
        }
        for role in ["de.emob.customer.erased", "de.emob.order.*"] {
            assert!(
                subscriptions(&[subscriber("esales", "https://e.example", &[role])], &env).is_ok(),
                "{role}"
            );
        }
        assert!(refused(subscriber("dwh", "http://dwh.example", &["de.emob.*"])).contains("https"));
        assert!(refused(subscriber("dwh", "https://dwh.example", &[])).contains("no type"));
        assert!(refused(subscriber("d\nwh", "https://dwh.example", &["*"])).contains("name"));
        assert!(
            subscriptions(
                &[
                    subscriber("a", "https://a.example", &["*"]),
                    subscriber("a", "https://b.example", &["*"])
                ],
                &env
            )
            .unwrap_err()
            .to_string()
            .contains("named twice")
        );
    }

    #[derive(serde::Deserialize)]
    struct Tariffs {
        tariffs: Vec<TariffSpec>,
    }

    fn tariffs(text: &str) -> Vec<TariffSpec> {
        toml::from_str::<Tariffs>(text).unwrap().tariffs
    }

    const TWO_VERSIONS: &str = r#"
        [[tariffs]]
        id = "ad-hoc"
        currency = "EUR"
        time_zone = "Europe/Berlin"
        energy = "0.59"
        vat = "19"

        [[tariffs]]
        id = "ad-hoc"
        currency = "EUR"
        time_zone = "Europe/Berlin"
        energy = "0.52"
        vat = "19"
        session_fee = "0.50"
        valid_from = "2027-01-01T00:00:00+01:00"
    "#;

    #[test]
    fn a_tariff_has_versions_and_each_ends_where_the_next_begins() {
        let histories = histories(&tariffs(TWO_VERSIONS)).unwrap();
        let history = &histories["ad-hoc"];
        assert_eq!(history.versions().len(), 2);
        let new_year = time::macros::datetime!(2027-01-01 00:00 +1);
        assert_eq!(history.versions()[0].valid_until, Some(new_year));
        let before = history
            .in_force_at(new_year - time::Duration::seconds(1))
            .unwrap();
        let after = history.in_force_at(new_year).unwrap();
        assert_ne!(before.fingerprint(), after.fingerprint());
        assert_eq!(after.dimensions().len(), 2, "energy and a session fee");
    }

    #[test]
    fn a_version_off_the_quarter_hour_or_without_a_start_is_named() {
        for rate in ["-0.01", "79228162514264337593543950335"] {
            let supplied = format!("occupancy_per_minute = \"{rate}\"\n");
            let config = TWO_VERSIONS.replace("session_fee =", &(supplied + "session_fee ="));
            let error = histories(&tariffs(&config)).unwrap_err().to_string();
            assert!(error.contains("tariffs[1].occupancy_per_minute"), "{error}");
        }
        let off_grid = TWO_VERSIONS.replace("00:00:00+01:00", "00:07:00+01:00");
        let error = histories(&tariffs(&off_grid)).unwrap_err().to_string();
        assert!(error.contains("tariffs[0]"), "{error}");
        let no_start = TWO_VERSIONS.replace("valid_from = \"2027-01-01T00:00:00+01:00\"", "");
        let error = histories(&tariffs(&no_start)).unwrap_err().to_string();
        assert!(error.contains("tariffs[1].valid_from"), "{error}");
    }
}

mod public_plan;
mod retail_offer;
pub use public_plan::{
    PublicPlan, PublicSchedule, check_public_plans, validate_public_origin, validate_public_plans,
};
pub use retail_offer::{RetailOffer, RetailTerms, roaming_reference};

mod retail_account;
pub use retail_account::{
    Delivery, RetailAccount, RetailAccountKind, consents_are_past, valid_account_id,
    validate_retail_accounts,
};

mod account_system;
use account_system::names_a_variable;
pub use account_system::{AccountCredentials, AccountSystem, led_accounts};

mod sign_in;
mod staff;
pub use sign_in::SignIn;
pub use staff::{Roles, Staff};

mod agent;
pub use agent::{Agent, AgentCredential, Agentd, agents};

mod feed_back;
pub use feed_back::{
    FeedBackSite, FeedBackSpec, FeedBackVat, MeteringConcept, check_feed_back_price, feed_back,
};

mod site;
pub use site::{ControlledSite, Eebus, Point, SiteSpec, SiteStation, sites};
