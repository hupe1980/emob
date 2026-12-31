//! The station registry: who may connect, and as what.
//!
//! A station is the estate's [`Station`] record, journalled as a fact (registered, updated,
//! retired) under whoever caused it. The estate's `[[stations]]` seed the registry at start; an
//! operator adds the rest. Every record is checked here by the same rules before anything is
//! journalled, and admission reads the registry on every connection.
//!
//! A password is minted here and leaves in exactly one response: the record holds its Argon2id
//! hash only.
//!
//! # What a station may not say itself
//!
//! - Identity to charge point. The `Identity` in a WebSocket URL is whatever the station was
//!   configured with. An unknown one is answered 404 `[OCPP 2.0.1 Part 4 §3.1.1]`: its sessions
//!   would belong to no point.
//! - Component to public key. The key "must be transmitted to the verification component by
//!   means other than this protocol (out-of-band)" `[OCMF §Relation of Serial Numbers]`. A
//!   station sends its own `publicKey` beside every signed value and offers a `MeterPublicKey`
//!   configuration key `[OCA SMV §3.3.1]`. Neither is trusted, because every record would then
//!   verify against its own key.
//!
//! Both bindings come from the operator's own data, never from the socket.

use std::collections::BTreeMap;

use emob_core::EvseId;
use emob_service::estate::{SecurityProfile, Station};
use emob_tariff::TariffHistory;
use ocpp_kit::types::Identity;
use serde::Serialize;

/// The field a stale `If-Match` is refused under: the handler answers it `412`.
pub const STALE: &str = "If-Match";

/// A record's version: the strong entity tag of its registration `[RFC 9110
/// § 8.8.3]`, 128 bits of the SHA-256 of the record as it is journalled. Any
/// change to the record changes it; the station's live state does not.
#[must_use]
pub fn version(station: &Station) -> String {
    use sha2::{Digest as _, Sha256};
    let record = serde_json::to_vec(station).unwrap_or_default();
    hex::encode(&Sha256::digest(&record)[..16])
}

/// Why a record cannot be registered — one field, one sentence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[error("{field}: {reason}")]
pub struct Refusal {
    /// The field, as the form and the estate name it.
    pub field: String,
    /// What is wrong, and what would be valid.
    pub reason: String,
}

fn refuse(field: &str, reason: impl Into<String>) -> Refusal {
    Refusal {
        field: field.to_owned(),
        reason: reason.into(),
    }
}

/// Refuse a tariff that may not be offered at this station: no price per kWh
/// where one is due `[AFIR Art. 5(4)]` `[PAngV §14(2)]`, or a price without
/// its VAT `[PAngV §3(1)]`. Versions that ended before `now` price nothing new.
///
/// # Errors
///
/// The [`Refusal`] of the `tariff`, with every breach.
pub fn check_price(
    station: &Station,
    tariff: &TariffHistory,
    now: time::OffsetDateTime,
) -> Result<(), Refusal> {
    let offered = tariff
        .versions()
        .iter()
        .filter(|version| version.valid_until.is_none_or(|until| until > now));
    for version in offered {
        let found =
            emob_tariff::check_at(version, station.rated_power_kw, &station.location.country);
        if !found.is_lawful() {
            let why: Vec<String> = found.breaches().map(ToString::to_string).collect();
            return Err(refuse(
                "tariff",
                format!(
                    "{:?} cannot be offered at this point [AFIR Art. 5(4), PAngV §14(2)]: {}",
                    station.tariff,
                    why.join("; ")
                ),
            ));
        }
    }
    Ok(())
}

/// Check a record against the registry, the points its stations are — EVSE id
/// to identity — and the tariffs it may name.
///
/// `replacing` is the identity an update replaces, which may keep its own.
///
/// # Errors
///
/// The first [`Refusal`].
pub fn check(
    station: &Station,
    registry: &BTreeMap<String, Station>,
    points: &BTreeMap<String, String>,
    tariffs: &BTreeMap<String, TariffHistory>,
    replacing: Option<&str>,
    now: time::OffsetDateTime,
) -> Result<(), Refusal> {
    Identity::new(&station.identity).map_err(|e| refuse("identity", e.to_string()))?;
    emob_service::Actor::station(&station.identity)
        .map_err(|e| refuse("identity", e.to_string()))?;
    if replacing != Some(station.identity.as_str()) && registry.contains_key(&station.identity) {
        return Err(refuse(
            "identity",
            format!("{} is already registered", station.identity),
        ));
    }
    if points
        .get(&station.evse.to_string())
        .is_some_and(|holder| replacing != Some(holder.as_str()))
    {
        return Err(refuse(
            "evse",
            format!("{} is already a registered station's point", station.evse),
        ));
    }
    let Some(tariff) = tariffs.get(&station.tariff) else {
        let known: Vec<&str> = tariffs.keys().map(String::as_str).collect();
        return Err(refuse(
            "tariff",
            format!(
                "no tariff has the id {:?}; the estate's tariffs are {}",
                station.tariff,
                known.join(", ")
            ),
        ));
    };
    let country = &station.location.country;
    if country.len() != 2 || !country.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(refuse(
            "location.country",
            format!("{country:?} is not an ISO 3166-1 alpha-2 code like DE"),
        ));
    }
    check_price(station, tariff, now)?;
    emob_core::TimeZone::new(&station.location.time_zone)
        .map_err(|e| refuse("location.time_zone", e.to_string()))?;
    if let Some(minutes) = station.receipt_display_minutes
        && !(1..=crate::display::MAX_MINUTES).contains(&minutes)
    {
        return Err(refuse(
            "receipt_display_minutes",
            format!("{minutes} is not 1–{}", crate::display::MAX_MINUTES),
        ));
    }
    if let Some(day) = &station.commissioned {
        time::Date::parse(day, &time::format_description::well_known::Iso8601::DATE).map_err(
            |_| {
                refuse(
                    "commissioned",
                    format!("{day} is not a date like 2024-05-02"),
                )
            },
        )?;
    }
    if let Some(entry) = &station.register {
        if entry.id.trim().is_empty() || entry.id.chars().count() > 40 {
            return Err(refuse(
                "register.id",
                "the register's id is 1 to 40 characters",
            ));
        }
        if entry.notified > emob_thg::german_day(now) {
            return Err(refuse(
                "register.notified",
                "the notice is dated in the future",
            ));
        }
    }
    match (station.security_profile, &station.password_hash) {
        (SecurityProfile::Basic | SecurityProfile::TlsBasic, None) => Err(refuse(
            "password_hash",
            "security profiles 1 and 2 authenticate with a password",
        )),
        (SecurityProfile::TlsClientCertificate, Some(_)) => Err(refuse(
            "password_hash",
            "security profile 3 authenticates with a certificate, not a password",
        )),
        _ => Ok(()),
    }
}

/// A fresh station password and its hash: 20 random bytes as 40 hex digits, valid as an OCPP
/// 1.6 `AuthorizationKey` and as a 2.x Basic password.
///
/// # Errors
///
/// When the system's random source or the hash fails.
pub fn mint(station: &Station) -> Result<(String, String), Refusal> {
    let mut bytes = [0_u8; 20];
    aws_lc_rs::rand::fill(&mut bytes).map_err(|_| refuse("password", "the system RNG failed"))?;
    let password: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let hash = crate::edge::hash_password(crate::estate::version(station.ocpp), &password)
        .map_err(|e| refuse("password", e))?;
    Ok((password, hash))
}

/// One provisioned charge point.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChargePoint {
    /// The point this station is.
    pub evse_id: EvseId,
    /// What it can deliver, in kW. At 50 kW and above the ad-hoc price must be based on a price per
    /// kWh, and only there may an occupancy fee be added `[AFIR Art. 5(4)]`.
    pub rated_power_kw: rust_decimal::Decimal,
    /// The tariff that rates its sessions, every version of it, from the estate entries `tariffd`
    /// publishes. A session is rated with the version in force when it started `[AFIR Art. 5(4)]`,
    /// not when its station connected.
    pub tariff: emob_tariff::TariffHistory,
    /// The OCPP version it was provisioned for; a station that does not offer
    /// it is not let in.
    pub ocpp: ocpp_kit::Version,
}

/// What a connection carries: the point behind it, and what it has sent.
#[derive(Debug)]
pub struct Admitted {
    /// The point.
    pub point: ChargePoint,
    /// Whether what it sends may be old.
    pub queue: std::sync::Arc<crate::queue::Queue>,
}

/// What admission and pricing need from a registered station.
#[must_use]
pub fn charge_point(
    station: &Station,
    tariffs: &BTreeMap<String, TariffHistory>,
) -> Option<ChargePoint> {
    Some(ChargePoint {
        evse_id: station.evse.clone(),
        rated_power_kw: station.rated_power_kw,
        tariff: tariffs.get(&station.tariff)?.clone(),
        ocpp: crate::estate::version(station.ocpp),
    })
}
