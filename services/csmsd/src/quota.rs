//! The THG-Quote: one obligation year, from the signed records to
//! the rows of the authority's form.
//!
//! `csmsd` holds both halves already: the registry of points and the records
//! it signed off. The rest is what an operator states once a year or once a
//! vehicle, journalled here: the declaration, electricity taken directly from
//! a plant, the vehicles.
//!
//! # Made, then filed
//!
//! Making the file journals its exact rows. The operator pastes them into the
//! authority's form, sends it, and records the day: that names the file by its
//! digest and is final, because a point or a vehicle is notified once per year
//! `[38k §8(1) S. 3, §7(4) S. 2]`. A file made afterwards holds only what was
//! never filed.
//!
//! # People
//!
//! A vehicle's holder and number, and every row with them, are [`Personal`]:
//! kept for the three years `[38k §7(2) S. 4]` asks, then erased. No view shows
//! them; the file does, to those who may file.

use std::collections::{BTreeMap, BTreeSet};

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State as Extract};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use emob_cdr::CdrLedger;
use emob_core::station::{
    Accessibility, ChargePointProfile, FurtherIdentifiers, QuotaPosture, RegisterPublication,
    Registration,
};
use emob_core::{Energy, EvseId, PartyId};
use emob_service::Actor;
use emob_service::Operators;
use emob_service::estate::Station;
use emob_service::journal::{Journal, Personal};
use emob_service::page::Page;
use emob_thg::form::{self, CoverLine};
use emob_thg::{
    Address, Certificate, ClaimBuilder, DirectSupply, EmissionValues, Estimates,
    FURTHER_FILING_MWH, Operator, Point, PointGap, Route, ThgError, Vehicle, VehicleClaimBuilder,
    VehicleClass, VehicleGap, Withdrawals, Withdrawn, german_day,
};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::{Date, Month};

use crate::Csmsd;
use crate::journal::{Event, State};
use crate::read::Shared;

/// The most characters of a reference, a proof number or a name.
const TEXT: usize = 80;
/// Rows of a list when nothing is asked for.
const ROWS: usize = 50;

// ---------------------------------------------------------------- the facts

/// What the operator states for one obligation year.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Declaration {
    /// Its name as notified to the Bundesnetzagentur.
    pub operator_name: String,
    /// The day it signed the authority's declaration on calibrated metering
    /// `[38k §6(4)]`.
    #[serde(with = "emob_core::wire::date::option", default)]
    pub conformity_signed_on: Option<Date>,
    /// The ID registration organisation issued its operator id
    /// `[38k §6(3) Nr. 3]`.
    pub operator_code: bool,
    /// The one person it designated to notify for it `[38k §5(2)]`.
    #[serde(default)]
    pub third_party: Option<ThirdParty>,
}

/// A designated third party.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThirdParty {
    /// Its name.
    pub name: String,
    /// The date of the agreement in text form.
    #[serde(with = "emob_core::wire::date")]
    pub agreed_on: Date,
}

/// A vehicle as journalled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptVehicle {
    /// Field J.
    pub class: VehicleClass,
    /// Field I.
    #[serde(with = "emob_core::wire::date")]
    pub registered_on: Date,
    /// When the copy of the certificate was filed.
    #[serde(with = "emob_core::wire::date")]
    pub copy_on: Date,
    /// When the holder designated the operator; `None` for its own vehicle.
    #[serde(with = "emob_core::wire::date::option", default)]
    pub designated_on: Option<Date>,
    /// Holder, number and check digit.
    pub certificate: Personal<Certificate>,
}

/// What a notification adds up to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Totals {
    /// Points or vehicles.
    pub lines: usize,
    /// The energy the form states, in MWh.
    pub mwh: Decimal,
    /// The energy as it counts, in MWh.
    pub counted_mwh: Decimal,
    /// The emissions the certificate will state.
    pub kg_co2e: Decimal,
}

/// A file made for the authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    /// Points or vehicles.
    pub route: Route,
    /// The obligation year.
    pub year: i32,
    /// Who made it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// The SHA-256 of the file.
    pub digest: String,
    /// The EVSE-IDs, or the vehicles' references, that are in it.
    pub lines: BTreeSet<String>,
    /// Whether it holds a vehicle of somebody else.
    pub represented: bool,
    /// Its sums.
    pub totals: Totals,
    /// The cover sheet's lines.
    pub cover: Vec<CoverLine>,
    /// The announcements it was calculated with.
    pub notices: Vec<String>,
    /// The rows, for points.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<String>,
    /// The rows, for vehicles: each names a person.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vehicles: Vec<Personal<String>>,
}

impl Notification {
    /// The file: the rows still kept on `today`, under the form's headings.
    #[must_use]
    pub fn csv(&self, today: Date) -> String {
        let headings: &[&str] = match self.route {
            Route::Points => &form::POINT_COLUMNS,
            Route::Vehicles => &form::VEHICLE_COLUMNS,
        };
        let rows = self.points.iter();
        let kept = self.vehicles.iter().filter_map(|row| held(row, today));
        std::iter::once(format!("{}\r\n", headings.join(";")))
            .chain(rows.chain(kept).cloned())
            .collect()
    }
}

/// A notification sent to the authority. Final.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filed {
    /// What was sent.
    pub notification: Notification,
    /// The day it was sent.
    pub on: Date,
    /// The authority's reference, when there is one.
    pub reference: Option<String>,
    /// Who recorded it.
    pub by: String,
}

/// One fact about the quota.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "entry", rename_all = "snake_case")]
pub enum Entry {
    /// The year's declaration.
    Declared {
        /// The obligation year.
        year: i32,
        /// What was declared.
        declaration: Declaration,
    },
    /// Electricity a point took directly from a plant; `None` takes it back.
    Supplied {
        /// The obligation year.
        year: i32,
        /// The point.
        evse: EvseId,
        /// What came from where.
        supply: Option<DirectSupply>,
    },
    /// A vehicle was recorded, or its copy renewed.
    VehicleKept {
        /// The operator's own reference.
        reference: String,
        /// The vehicle.
        vehicle: KeptVehicle,
    },
    /// A vehicle left the list.
    VehicleRemoved {
        /// Which.
        reference: String,
    },
    /// A file was made.
    Made {
        /// The file.
        notification: Notification,
    },
    /// The file last made was sent.
    Filed {
        /// Points or vehicles.
        route: Route,
        /// The obligation year.
        year: i32,
        /// The day.
        #[serde(with = "emob_core::wire::date")]
        on: Date,
        /// The authority's reference.
        reference: Option<String>,
        /// Who recorded it.
        by: String,
    },
}

// ---------------------------------------------------------------- the fold

/// A point as the registry last held it. A retired one still files its year.
#[derive(Debug, Clone)]
struct Site {
    evse: EvseId,
    station: Option<String>,
    public: bool,
    /// The last day it changed between public and private.
    changed: Option<Date>,
    rated_power_kw: Decimal,
    commissioned: Option<Date>,
    register: Option<emob_service::estate::RegisterEntry>,
    address: Address,
}

/// The quota's part of the state.
#[derive(Debug, Clone, Default)]
pub struct Quota {
    withdrawn: Withdrawals,
    sites: BTreeMap<String, Site>,
    declarations: BTreeMap<i32, Declaration>,
    supplies: BTreeMap<(i32, String), DirectSupply>,
    vehicles: BTreeMap<String, KeptVehicle>,
    made: BTreeMap<(Route, i32), Notification>,
    filed: BTreeMap<(Route, i32), Vec<Filed>>,
}

impl Quota {
    /// Fold what a fact means for the quota, before the ledger takes it.
    pub(crate) fn hear(
        &mut self,
        event: &Event,
        ledger: &CdrLedger,
        feed_back: &crate::feed_back::FeedBack,
    ) {
        match event {
            Event::StationRegistered { station, at, .. }
            | Event::StationUpdated { station, at, .. } => self.keep(station, german_day(*at)),
            Event::StationRetired { identity, .. } => {
                for site in self.sites.values_mut() {
                    if site.station.as_ref() == Some(identity) {
                        site.station = None;
                    }
                }
            }
            Event::Settled { cdr, .. } if ledger.get(&cdr.key).is_none() => match &cdr.supersedes {
                None => self.withdrawn.add(cdr),
                Some(old) => {
                    let rest = ledger.live().filter(|record| record.key != *old);
                    let fed_back = feed_back.records.values().map(|record| &record.cdr);
                    self.withdrawn = Withdrawals::of(rest.chain([cdr.as_ref()]).chain(fed_back));
                }
            },
            // Counted once, like the draws: a second record of a session is none.
            Event::FeedBack { entry } => {
                if let crate::feed_back::Entry::Recorded(record) = entry.as_ref()
                    && !feed_back
                        .records
                        .contains_key(&(record.station.clone(), record.transaction.clone()))
                {
                    self.withdrawn.add(&record.cdr);
                }
            }
            Event::Quota { entry } => self.apply(entry.as_ref().clone()),
            _ => {}
        }
    }

    fn keep(&mut self, station: &Station, today: Date) {
        let key = station.evse.canonical().to_string();
        let was = self.sites.get(&key);
        let changed = match was {
            Some(was) if was.public != station.publicly_accessible => Some(today),
            Some(was) => was.changed,
            None => None,
        };
        // An identity that moved to another point is removed from the old one.
        for site in self.sites.values_mut() {
            if site.station.as_ref() == Some(&station.identity) {
                site.station = None;
            }
        }
        let place = &station.location;
        self.sites.insert(
            key,
            Site {
                evse: station.evse.clone(),
                station: Some(station.identity.clone()),
                public: station.publicly_accessible,
                changed,
                rated_power_kw: station.rated_power_kw,
                commissioned: station.commissioned.as_ref().and_then(|day| {
                    Date::parse(day, &time::format_description::well_known::Iso8601::DATE).ok()
                }),
                register: station.register.clone(),
                address: Address {
                    street: place.street.clone(),
                    house_number: place.house_number.clone(),
                    postal_code: place.postal_code.clone(),
                    city: place.city.clone(),
                },
            },
        );
    }

    fn apply(&mut self, entry: Entry) {
        match entry {
            Entry::Declared { year, declaration } => {
                self.declarations.insert(year, declaration);
            }
            Entry::Supplied { year, evse, supply } => {
                let key = (year, evse.canonical().to_string());
                match supply {
                    Some(supply) => self.supplies.insert(key, supply),
                    None => self.supplies.remove(&key),
                };
            }
            Entry::VehicleKept { reference, vehicle } => {
                self.vehicles.insert(reference, vehicle);
            }
            Entry::VehicleRemoved { reference } => {
                self.vehicles.remove(&reference);
            }
            Entry::Made { notification } => {
                self.made
                    .insert((notification.route, notification.year), notification);
            }
            Entry::Filed {
                route,
                year,
                on,
                reference,
                by,
            } => {
                if let Some(notification) = self.made.remove(&(route, year)) {
                    self.filed.entry((route, year)).or_default().push(Filed {
                        notification,
                        on,
                        reference,
                        by,
                    });
                }
            }
        }
    }

    fn filings(&self, route: Route, year: i32) -> &[Filed] {
        self.filed.get(&(route, year)).map_or(&[], Vec::as_slice)
    }

    fn is_filed(&self, route: Route, year: i32, line: &str) -> bool {
        self.filings(route, year)
            .iter()
            .any(|filed| filed.notification.lines.contains(line))
    }

    fn point(&self, key: &str, site: &Site, year: i32) -> Point {
        let declared = self.declarations.get(&year);
        let register = site.register.as_ref();
        let commissioned = site
            .commissioned
            .or(register.map(|entry| entry.notified))
            .unwrap_or(Date::MIN);
        let mut profile = ChargePointProfile::bare(site.evse.clone(), commissioned);
        profile.accessibility = if site.public {
            Accessibility::Public
        } else {
            Accessibility::Private
        };
        profile.rated_power_kw = site.rated_power_kw;
        if let Some(entry) = register {
            profile.registration = Registration::notified_on(entry.notified);
        }
        profile.quota = QuotaPosture {
            publication: if register.is_some_and(|entry| entry.published) {
                RegisterPublication::Published
            } else {
                RegisterPublication::Withheld
            },
            conformity_declared: declared.is_some_and(|d| d.conformity_signed_on.is_some()),
            operator_code_assigned: declared.is_some_and(|d| d.operator_code),
            // The authority announced the whole EVSE-ID [BAnz AT 30.06.2026 B9],
            // and no point is registered here without one.
            further_identifiers: FurtherIdentifiers::Present,
        };
        Point {
            profile,
            register_id: register.map(|entry| entry.id.clone()),
            address: site.address.clone(),
            direct: self.supplies.get(&(year, key.to_owned())).cloned(),
        }
    }

    fn vehicle(reference: &str, kept: &KeptVehicle, today: Date) -> Vehicle {
        Vehicle {
            reference: reference.to_owned(),
            class: kept.class,
            registered_on: kept.registered_on,
            copy_on: kept.copy_on,
            designated_on: kept.designated_on,
            certificate: held(&kept.certificate, today).cloned(),
        }
    }

    /// Whether this vehicle was filed for `year`, under whatever reference.
    fn vehicle_filed(&self, year: i32, reference: &str, kept: &KeptVehicle) -> bool {
        let vin = kept.certificate.value().map(|c| c.vin.as_str());
        self.is_filed(Route::Vehicles, year, reference)
            || self
                .filings(Route::Vehicles, year)
                .iter()
                .flat_map(|filed| &filed.notification.vehicles)
                .filter_map(Personal::value)
                .any(|row| vin.is_some_and(|vin| row.contains(vin)))
    }
}

/// A personal value on `today`. The journal sweeps it after its last day; the
/// copy folded in memory is not read after it either.
fn held<T>(value: &Personal<T>, today: Date) -> Option<&T> {
    match value {
        Personal::Held {
            until: Some(until), ..
        } if *until < today => None,
        _ => value.value(),
    }
}

/// The day three years after `day`.
fn three_years_after(day: Date) -> Date {
    day.replace_year(day.year() + 3)
        .unwrap_or(day + time::Duration::days(3 * 365 + 1))
}

// ---------------------------------------------------------------- the rules

/// The announcements beside the shipped ones, and the operator's name.
#[derive(Debug, Clone, Default)]
pub struct Terms {
    operator_name: String,
    emissions: Vec<EmissionValues>,
    estimates: Vec<Estimates>,
}

impl Terms {
    /// What the estate says.
    ///
    /// # Errors
    ///
    /// [`emob_service::estate::EstateError::Invalid`] for an announcement no
    /// authority can have made.
    pub fn of(estate: &crate::estate::Estate) -> Result<Self, emob_service::estate::EstateError> {
        let invalid = |key: String| {
            move |error: ThgError| emob_service::estate::EstateError::Invalid {
                key,
                reason: error.to_string(),
            }
        };
        let mut terms = Self {
            operator_name: estate.operator().name,
            ..Self::default()
        };
        for (index, stated) in estate.quota.emissions.iter().enumerate() {
            let values = EmissionValues {
                year: stated.year,
                grid: stated.grid,
                photovoltaics: Some(stated.photovoltaics),
                wind_onshore: Some(stated.wind_onshore),
                wind_offshore: Some(stated.wind_offshore),
                notice: stated.notice.clone(),
            };
            values
                .check()
                .map_err(invalid(format!("quota.emissions[{index}]")))?;
            terms.emissions.push(values);
        }
        for (index, stated) in estate.quota.estimates.iter().enumerate() {
            let estimates = Estimates {
                from_year: stated.from_year,
                m1: stated.m1,
                m2: stated.m2,
                m3: stated.m3,
                n1: stated.n1,
                n2: stated.n2,
                n3: stated.n3,
                other: stated.other,
                notice: stated.notice.clone(),
            };
            estimates
                .check()
                .map_err(invalid(format!("quota.estimates[{index}]")))?;
            terms.estimates.push(estimates);
        }
        Ok(terms)
    }
}

/// Why something about the quota was refused; the desk words each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// The obligation year is not over: a point is notified once per year.
    YearRunning,
    /// The obligation year has not begun.
    YearAhead,
    /// The deadline has passed.
    DeadlinePassed,
    /// No announcement is known for the year.
    NotAnnounced,
    /// Nothing countable is left to file.
    Nothing,
    /// The file was made anew since it was looked at.
    Stale,
    /// The previous notification held less than 500 MWh `[38k §8(1) S. 5]`.
    PreviousTooSmall,
    /// A date after today.
    InFuture,
    /// Before the file was made.
    BeforeMade,
    /// The designated third party is fixed once it notified `[38k §5(2)]`.
    ThirdPartyFixed,
    /// Already notified for the year.
    AlreadyFiled,
    /// Empty, or too long.
    Text,
    /// Not a number of kilowatt-hours above zero.
    Energy,
    /// A number plate names its keeper.
    Plate,
    /// `[38k §7]` counts battery-electric vehicles only.
    NotElectric,
    /// Not a vehicle identification number.
    Vin,
    /// Not a check digit.
    CheckDigit,
    /// The number belongs to a vehicle on the list.
    VinTaken,
    /// The copy is dated before the registration.
    CopyBeforeRegistration,
    /// The first recording needs holder, number and check digit.
    CertificateMissing,
    /// No such point or vehicle.
    Unknown,
    /// The journal did not take it.
    Journal,
}

/// A refusal, at the field it is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
    /// Why.
    pub why: Why,
    /// Where.
    pub field: Option<&'static str>,
}

impl Why {
    const fn at(self, field: &'static str) -> Refusal {
        Refusal {
            why: self,
            field: Some(field),
        }
    }
}

impl From<Why> for Refusal {
    fn from(why: Why) -> Self {
        Self { why, field: None }
    }
}

impl From<&ThgError> for Why {
    fn from(error: &ThgError) -> Self {
        match error {
            ThgError::NotAVin => Self::Vin,
            ThgError::NotACheckDigit => Self::CheckDigit,
            ThgError::NothingToReport => Self::Nothing,
            ThgError::Implausible { .. } => Self::Text,
            _ => Self::NotAnnounced,
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let status = match self.why {
            Why::Stale => StatusCode::CONFLICT,
            Why::Unknown => StatusCode::NOT_FOUND,
            Why::Journal => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::UNPROCESSABLE_ENTITY,
        };
        (status, Json(self)).into_response()
    }
}

/// `text`, trimmed, or a refusal at `field`.
fn text(value: &str, field: &'static str) -> Result<String, Refusal> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > TEXT || value.chars().any(char::is_control) {
        return Err(Why::Text.at(field));
    }
    Ok(value.to_owned())
}

/// Whether a reference reads like a German number plate: `AC-EM 123E`.
fn is_plate(reference: &str) -> bool {
    let upper = |part: &str, most: usize| {
        (1..=most).contains(&part.chars().count()) && part.chars().all(char::is_uppercase)
    };
    let number = |part: &str| {
        let digits = part.trim_end_matches(['E', 'H']);
        (1..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    };
    let parts: Vec<&str> = reference
        .split([' ', '-', '·'])
        .filter(|part| !part.is_empty())
        .collect();
    match parts[..] {
        [town, letters, rest] => upper(town, 3) && upper(letters, 2) && number(rest),
        [town, rest] => {
            let at = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(0);
            let (letters, digits) = rest.split_at(at);
            upper(town, 3) && upper(letters, 2) && number(digits)
        }
        _ => false,
    }
}

/// When a file for `year` can be made, seen from `today`.
fn may_make(route: Route, year: i32, today: Date) -> Result<(), Refusal> {
    if !route.in_time(year, today) {
        return Err(Why::DeadlinePassed.into());
    }
    match route {
        Route::Points if today.year() <= year => Err(Why::YearRunning.into()),
        Route::Vehicles if today.year() < year => Err(Why::YearAhead.into()),
        _ => Ok(()),
    }
}

/// The file `quota` gives for `route` and `year` now, without what was filed.
fn make(
    quota: &Quota,
    terms: &Terms,
    party: &PartyId,
    route: Route,
    year: i32,
    (by, at): (&str, time::OffsetDateTime),
) -> Result<Notification, Refusal> {
    let refused = |error: ThgError| Refusal::from(Why::from(&error));
    let values = EmissionValues::for_year(year, &terms.emissions).map_err(refused)?;
    let mut notices = vec![values.notice.clone()];
    let (lines, represented, totals, cover, csv) = match route {
        Route::Points => {
            let operator = operator_of(quota, terms, party, year);
            let mut claim = ClaimBuilder::new(operator, values).map_err(refused)?;
            for (key, site) in &quota.sites {
                if quota.is_filed(route, year, key) {
                    continue;
                }
                let withdrawn = quota.withdrawn.at(&site.evse, year);
                // A refused point is on the page with its fixes, not in here.
                let _ = claim.point(&quota.point(key, site, year), &withdrawn);
            }
            let claim = claim
                .build()
                .map_err(refused)?
                .into_value_discarding_notes();
            (
                claim
                    .records
                    .iter()
                    .map(|record| record.evse_id.canonical().to_string())
                    .collect::<BTreeSet<_>>(),
                false,
                Totals {
                    lines: claim.records.len(),
                    mwh: claim.megawatt_hours(),
                    counted_mwh: claim.counted_megawatt_hours(),
                    kg_co2e: claim.emissions_kg_co2e(),
                },
                form::points_cover(&claim),
                form::points_csv(&claim),
            )
        }
        Route::Vehicles => {
            let estimates = Estimates::for_year(year, &terms.estimates).map_err(refused)?;
            notices.push(estimates.notice.clone());
            let today = german_day(at);
            let mut claim = VehicleClaimBuilder::new(values, estimates, today).map_err(refused)?;
            for (reference, kept) in &quota.vehicles {
                if !quota.vehicle_filed(year, reference, kept) {
                    let _ = claim.vehicle(Quota::vehicle(reference, kept, today));
                }
            }
            let claim = claim.build().map_err(refused)?;
            (
                claim.vehicles.iter().map(|v| v.reference.clone()).collect(),
                claim.vehicles.iter().any(|v| v.designated_on.is_some()),
                Totals {
                    lines: claim.vehicles.len(),
                    mwh: claim.megawatt_hours(),
                    counted_mwh: claim.counted_megawatt_hours(),
                    kg_co2e: claim.emissions_kg_co2e(),
                },
                form::vehicles_cover(&claim),
                form::vehicles_csv(&claim),
            )
        }
    };
    let rows = csv.split_inclusive("\r\n").skip(1).map(str::to_owned);
    let (points, vehicles) = match route {
        Route::Points => (rows.collect(), Vec::new()),
        // The rows are in the order of the references.
        Route::Vehicles => {
            let until = three_years_after(route.deadline(year));
            let kept = rows
                .zip(&lines)
                .map(|(row, reference)| Personal::new(subject(reference), row).until(until));
            (Vec::new(), kept.collect())
        }
    };
    Ok(Notification {
        route,
        year,
        by: by.to_owned(),
        at,
        digest: hex::encode(Sha256::digest(csv.as_bytes())),
        lines,
        represented,
        totals,
        cover,
        notices,
        points,
        vehicles,
    })
}

/// Whom an erasure names for a vehicle.
fn subject(reference: &str) -> String {
    format!("vehicle/{reference}")
}

fn operator_of(quota: &Quota, terms: &Terms, party: &PartyId, year: i32) -> Operator {
    let declared = quota.declarations.get(&year);
    Operator {
        party: party.clone(),
        name: declared.map_or_else(
            || terms.operator_name.clone(),
            |declared| declared.operator_name.clone(),
        ),
        designated_on: declared
            .and_then(|declared| declared.third_party.as_ref())
            .map(|third| third.agreed_on),
    }
}

/// A vehicle as the desk sends it. Without a certificate the one on file stays.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleForm {
    /// Field J.
    pub class: VehicleClass,
    /// Field I.
    #[serde(with = "emob_core::wire::date")]
    pub registered_on: Date,
    /// When the copy was filed.
    #[serde(with = "emob_core::wire::date")]
    pub copy_on: Date,
    /// When the holder designated the operator.
    #[serde(with = "emob_core::wire::date::option", default)]
    pub designated_on: Option<Date>,
    /// Field 10 says 0004: battery-electric alone.
    pub battery_electric: bool,
    /// Holder, number and check digit.
    #[serde(default)]
    pub certificate: Option<Certificate>,
}

impl<J: Journal> Csmsd<J> {
    /// Decide one entry on the state it is about and journal it, in one step.
    fn quota_entry<T>(
        &self,
        by: &Actor,
        decide: impl FnOnce(&Quota, Date) -> Result<(Entry, T), Refusal>,
    ) -> Result<T, Refusal> {
        let today = german_day(self.now());
        let mut folded = crate::lock(&self.folded);
        let (entry, answer) = decide(&folded.state().quota, today)?;
        folded
            .record(
                by,
                Event::Quota {
                    entry: Box::new(entry),
                },
            )
            .map_err(|error| {
                tracing::error!(%error, "the journal refused a fact about the quota");
                Refusal::from(Why::Journal)
            })?;
        Ok(answer)
    }

    /// Record the year's declaration.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: a date ahead, no name, or another third party once a
    /// notification is out.
    pub fn declare(
        &self,
        by: &Actor,
        year: i32,
        mut declaration: Declaration,
    ) -> Result<(), Refusal> {
        self.quota_entry(by, |quota, today| {
            declaration.operator_name = text(&declaration.operator_name, "operator_name")?;
            if declaration
                .conformity_signed_on
                .is_some_and(|on| on > today)
            {
                return Err(Why::InFuture.at("conformity_signed_on"));
            }
            if let Some(third) = &mut declaration.third_party {
                third.name = text(&third.name, "third_party")?;
                if third.agreed_on > today {
                    return Err(Why::InFuture.at("agreed_on"));
                }
            }
            let before = quota.declarations.get(&year);
            if !quota.filings(Route::Points, year).is_empty()
                && before.and_then(|d| d.third_party.as_ref()) != declaration.third_party.as_ref()
            {
                return Err(Why::ThirdPartyFixed.at("third_party"));
            }
            Ok((Entry::Declared { year, declaration }, ()))
        })
    }

    /// Record what a point took directly from a plant, or take it back.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: an unknown or filed point, no energy, no text.
    pub fn supply(
        &self,
        by: &Actor,
        year: i32,
        evse: &EvseId,
        mut supply: Option<DirectSupply>,
    ) -> Result<(), Refusal> {
        self.quota_entry(by, |quota, _| {
            let key = evse.canonical().to_string();
            if !quota.sites.contains_key(&key) {
                return Err(Why::Unknown.into());
            }
            if quota.is_filed(Route::Points, year, &key) {
                return Err(Why::AlreadyFiled.into());
            }
            if let Some(supply) = &mut supply {
                if supply.energy.is_zero() {
                    return Err(Why::Energy.at("kwh"));
                }
                // Without a number it counts at the grid value, and the page
                // says so.
                if !supply.proof.trim().is_empty() {
                    supply.proof = text(&supply.proof, "proof")?;
                }
            }
            let evse = evse.clone();
            Ok((Entry::Supplied { year, evse, supply }, ()))
        })
    }

    /// Record a vehicle, or renew its copy.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] at the field it is about.
    pub fn keep_vehicle(
        &self,
        by: &Actor,
        reference: &str,
        form: VehicleForm,
    ) -> Result<(), Refusal> {
        self.quota_entry(by, |quota, today| {
            let reference = text(reference, "reference")?;
            if is_plate(&reference) {
                return Err(Why::Plate.at("reference"));
            }
            if !form.battery_electric {
                return Err(Why::NotElectric.at("battery_electric"));
            }
            for (field, day) in [
                ("registered_on", Some(form.registered_on)),
                ("copy_on", Some(form.copy_on)),
                ("designated_on", form.designated_on),
            ] {
                if day.is_some_and(|day| day > today) {
                    return Err(Why::InFuture.at(field));
                }
            }
            if form.copy_on < form.registered_on {
                return Err(Why::CopyBeforeRegistration.at("copy_on"));
            }
            let certificate = match form.certificate {
                Some(certificate) => certificate.checked().map_err(|error| {
                    let why = Why::from(&error);
                    why.at(match why {
                        Why::Vin => "vin",
                        Why::CheckDigit => "check_digit",
                        _ => "holder",
                    })
                })?,
                None => quota
                    .vehicles
                    .get(&reference)
                    .and_then(|kept| held(&kept.certificate, today).cloned())
                    .ok_or(Why::CertificateMissing.at("vin"))?,
            };
            if certificate.holder.chars().count() > TEXT {
                return Err(Why::Text.at("holder"));
            }
            let taken = quota.vehicles.iter().any(|(other, kept)| {
                *other != reference
                    && kept
                        .certificate
                        .value()
                        .is_some_and(|c| c.vin == certificate.vin)
            });
            if taken {
                return Err(Why::VinTaken.at("vin"));
            }
            let vehicle = KeptVehicle {
                class: form.class,
                registered_on: form.registered_on,
                copy_on: form.copy_on,
                designated_on: form.designated_on,
                // Kept as long as the copy itself [38k §7(2) S. 4].
                certificate: Personal::new(subject(&reference), certificate)
                    .until(three_years_after(form.copy_on)),
            };
            Ok((Entry::VehicleKept { reference, vehicle }, ()))
        })
    }

    /// Take a vehicle off the list. What was filed stays filed.
    ///
    /// # Errors
    ///
    /// [`Why::Unknown`].
    pub fn remove_vehicle(&self, by: &Actor, reference: &str) -> Result<(), Refusal> {
        self.quota_entry(by, |quota, _| {
            if !quota.vehicles.contains_key(reference) {
                return Err(Why::Unknown.into());
            }
            let reference = reference.to_owned();
            Ok((Entry::VehicleRemoved { reference }, ()))
        })
    }

    /// Make the file for the authority; its digest is the answer. It replaces
    /// one that was made and not filed.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: too early, too late, or nothing to file.
    pub fn make_notification(
        &self,
        by: &Actor,
        route: Route,
        year: i32,
    ) -> Result<String, Refusal> {
        let at = self.now();
        self.quota_entry(by, |quota, today| {
            may_make(route, year, today)?;
            let notification = make(
                quota,
                &self.quota,
                &self.party,
                route,
                year,
                (&by.to_string(), at),
            )?;
            let before = quota.filings(route, year).last();
            if notification.represented
                && before.is_some_and(|b| b.notification.totals.mwh < FURTHER_FILING_MWH)
            {
                return Err(Why::PreviousTooSmall.into());
            }
            let digest = notification.digest.clone();
            Ok((Entry::Made { notification }, digest))
        })
    }

    /// Record that the file with `digest` was sent on `on`. Final.
    ///
    /// # Errors
    ///
    /// A [`Refusal`]: another file, or a day before it was made, after today or
    /// after the deadline.
    pub fn file_notification(
        &self,
        by: &Actor,
        route: Route,
        year: i32,
        digest: &str,
        on: Date,
        reference: Option<&str>,
    ) -> Result<(), Refusal> {
        self.quota_entry(by, |quota, today| {
            let made = quota
                .made
                .get(&(route, year))
                .filter(|made| made.digest == digest)
                .ok_or(Why::Stale)?;
            if on > today {
                return Err(Why::InFuture.at("on"));
            }
            if on < german_day(made.at) {
                return Err(Why::BeforeMade.at("on"));
            }
            if !route.in_time(year, on) {
                return Err(Why::DeadlinePassed.at("on"));
            }
            if made
                .lines
                .iter()
                .any(|line| quota.is_filed(route, year, line))
            {
                return Err(Why::AlreadyFiled.into());
            }
            let reference = reference
                .filter(|reference| !reference.trim().is_empty())
                .map(|reference| text(reference, "reference"))
                .transpose()?;
            Ok((
                Entry::Filed {
                    route,
                    year,
                    on,
                    reference,
                    by: by.to_string(),
                },
                (),
            ))
        })
    }

    /// The file `route` and `year` last made or filed, by its digest.
    #[must_use]
    pub fn notification(&self, route: Route, year: i32, digest: &str) -> Option<Notification> {
        let guard = crate::lock(&self.folded);
        let quota = &guard.state().quota;
        let filed = quota.filings(route, year).iter().map(|f| &f.notification);
        quota
            .made
            .get(&(route, year))
            .into_iter()
            .chain(filed)
            .find(|notification| notification.digest == digest)
            .cloned()
    }
}

// ---------------------------------------------------------------- the views

/// How a point stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// It has energy or could have, and misses a condition.
    Refused,
    /// It is in the next file.
    Counted,
    /// It was notified.
    Filed,
    /// It meets the conditions and withdrew nothing.
    Idle,
    /// Not a public point of this operator in Germany.
    Outside,
}

/// A point's year.
#[derive(Debug, Clone, Serialize)]
pub struct PointLine {
    /// The point.
    pub evse: String,
    /// The station at it, unless it was retired.
    pub station: Option<String>,
    /// Street, number and city.
    pub place: String,
    /// How it stands.
    pub standing: Standing,
    /// Every condition it misses.
    pub gaps: Vec<PointGap>,
    /// Signed energy, in MWh.
    pub mwh: Decimal,
    /// The records it came from.
    pub sessions: u32,
    /// Energy no verified signature covers, in kWh.
    pub unsigned_kwh: Decimal,
    /// Energy fed back, in kWh.
    pub fed_back_kwh: Decimal,
    /// The day it changed between public and private, inside the year.
    #[serde(with = "emob_core::wire::date::option")]
    pub access_changed: Option<Date>,
    /// What came directly from a plant.
    pub direct: Option<DirectSupply>,
    /// Whether that counts at the plant's own value.
    pub direct_proved: bool,
}

/// A vehicle's year. No holder, no number.
#[derive(Debug, Clone, Serialize)]
pub struct VehicleLine {
    /// The operator's reference.
    pub reference: String,
    /// Its class.
    pub class: VehicleClass,
    /// Field I.
    #[serde(with = "emob_core::wire::date")]
    pub registered_on: Date,
    /// When the copy was filed.
    #[serde(with = "emob_core::wire::date")]
    pub copy_on: Date,
    /// When its holder designated the operator.
    #[serde(with = "emob_core::wire::date::option")]
    pub designated_on: Option<Date>,
    /// How it stands.
    pub standing: Standing,
    /// Every condition it misses.
    pub gaps: Vec<VehicleGap>,
}

/// A file, without its rows.
#[derive(Debug, Clone, Serialize)]
pub struct NotificationView {
    /// Its digest.
    pub digest: String,
    /// Who made it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: time::OffsetDateTime,
    /// Its sums.
    pub totals: Totals,
    /// The cover sheet's lines.
    pub cover: Vec<CoverLine>,
    /// The announcements behind it.
    pub notices: Vec<String>,
    /// Whether the "über 5 000" form is due.
    pub large_form: bool,
    /// Whether the figures changed after it was made.
    pub changed: bool,
    /// The day it was sent, once it was.
    #[serde(with = "emob_core::wire::date::option")]
    pub filed_on: Option<Date>,
    /// The authority's reference.
    pub reference: Option<String>,
}

impl NotificationView {
    fn of(notification: &Notification, now: Option<&Notification>, filed: Option<&Filed>) -> Self {
        Self {
            digest: notification.digest.clone(),
            by: notification.by.clone(),
            at: notification.at,
            totals: notification.totals.clone(),
            cover: notification.cover.clone(),
            notices: notification.notices.clone(),
            large_form: notification.totals.lines > form::SMALL_FORM,
            changed: filed.is_none() && now.is_none_or(|now| now.digest != notification.digest),
            filed_on: filed.map(|filed| filed.on),
            reference: filed.and_then(|filed| filed.reference.clone()),
        }
    }
}

/// One route's year.
#[derive(Debug, Serialize)]
pub struct RouteView<L> {
    /// The last day to file.
    #[serde(with = "emob_core::wire::date")]
    pub deadline: Date,
    /// Why no file can be made now.
    pub closed: Option<Why>,
    /// What a file made now would add up to.
    pub ready: Option<Totals>,
    /// The announcements behind that.
    pub notices: Vec<String>,
    /// The file made and not filed.
    pub made: Option<NotificationView>,
    /// The files sent, oldest first.
    pub filed: Vec<NotificationView>,
    /// The lines, those that need somebody first.
    pub lines: Page<L>,
}

/// What a condition costs: energy that is signed and does not count.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Forgone {
    /// Points.
    pub points: usize,
    /// Their signed energy, in MWh.
    pub mwh: Decimal,
}

/// `GET /v1/csmsd/quota/{year}`.
#[derive(Debug, Serialize)]
pub struct Year {
    /// The obligation year.
    pub year: i32,
    /// What the operator declared.
    pub declaration: Option<Declaration>,
    /// Its name, before it declared one.
    pub operator_name: String,
    /// The last day the declaration must be kept `[38k §6(4)]`.
    #[serde(with = "emob_core::wire::date")]
    pub declaration_until: Date,
    /// The points `[38k §6]`.
    pub points: RouteView<PointLine>,
    /// What they forgo.
    pub forgone: Forgone,
    /// The vehicles `[38k §7]`.
    pub vehicles: RouteView<VehicleLine>,
}

/// What needs somebody before a deadline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reminder {
    /// Points or vehicles.
    pub route: Route,
    /// The obligation year.
    pub year: i32,
    /// The last day to file.
    #[serde(with = "emob_core::wire::date")]
    pub deadline: Date,
    /// Days left, the deadline's own included.
    pub days_left: i64,
    /// Lines that count and are not filed.
    pub unfiled: usize,
    /// Whether a file was made and not marked as filed.
    pub made: bool,
    /// What points forgo.
    pub forgone: Forgone,
    /// The points that forgo the most, with every fix.
    pub examples: Vec<(String, Vec<PointGap>)>,
}

/// The points a reminder names.
const NAMED: usize = 3;

fn point_lines(quota: &Quota, terms: &Terms, operator: &Operator, year: i32) -> Vec<PointLine> {
    // A year without a notice has its own message.
    let values = EmissionValues::for_year(year, &terms.emissions).ok();
    let mut lines: Vec<PointLine> = quota
        .sites
        .iter()
        .map(|(key, site)| {
            let point = quota.point(key, site, year);
            let withdrawn: Withdrawn = quota.withdrawn.at(&site.evse, year);
            let gaps = point.gaps(operator, values.as_ref(), &withdrawn);
            let outside = gaps.iter().any(|gap| {
                matches!(
                    gap,
                    PointGap::NotPublic | PointGap::OutsideGermany | PointGap::OtherOperator
                )
            });
            let standing = if quota.is_filed(Route::Points, year, key) {
                Standing::Filed
            } else if outside {
                Standing::Outside
            } else if !gaps.is_empty() {
                Standing::Refused
            } else if withdrawn.signed.is_zero() {
                Standing::Idle
            } else {
                Standing::Counted
            };
            PointLine {
                evse: site.evse.to_string(),
                station: site.station.clone(),
                place: format!(
                    "{} {}, {}",
                    site.address.street, site.address.house_number, site.address.city
                ),
                standing,
                gaps,
                mwh: (withdrawn.signed.kwh() / Decimal::ONE_THOUSAND).normalize(),
                sessions: withdrawn.sessions,
                unsigned_kwh: withdrawn.unsigned.kwh(),
                fed_back_kwh: withdrawn.fed_back.kwh(),
                access_changed: site.changed.filter(|day| day.year() == year),
                direct_proved: point
                    .direct
                    .as_ref()
                    .is_some_and(|d| d.evidence.is_complete() && !d.proof.trim().is_empty()),
                direct: point.direct,
            }
        })
        .collect();
    lines.sort_by(|a, b| (a.standing, b.mwh, &a.evse).cmp(&(b.standing, a.mwh, &b.evse)));
    lines
}

fn forgone(lines: &[PointLine]) -> Forgone {
    let refused = lines
        .iter()
        .filter(|line| line.standing == Standing::Refused && !line.mwh.is_zero());
    refused.fold(Forgone::default(), |all, line| Forgone {
        points: all.points + 1,
        mwh: all.mwh + line.mwh,
    })
}

fn vehicle_lines(quota: &Quota, year: i32, today: Date) -> Vec<VehicleLine> {
    let mut lines: Vec<VehicleLine> = quota
        .vehicles
        .iter()
        .map(|(reference, kept)| {
            let gaps = Quota::vehicle(reference, kept, today).gaps(year, today);
            VehicleLine {
                standing: if quota.vehicle_filed(year, reference, kept) {
                    Standing::Filed
                } else if gaps.is_empty() {
                    Standing::Counted
                } else {
                    Standing::Refused
                },
                reference: reference.clone(),
                class: kept.class,
                registered_on: kept.registered_on,
                copy_on: kept.copy_on,
                designated_on: kept.designated_on,
                gaps,
            }
        })
        .collect();
    lines.sort_by(|a, b| (a.standing, &a.reference).cmp(&(b.standing, &b.reference)));
    lines
}

fn page<L>(lines: Vec<L>, offset: u64) -> Page<L> {
    let total = lines.len() as u64;
    Page::from_offset(lines.into_iter(), total, offset, ROWS)
}

impl<J: Journal> Csmsd<J> {
    /// One obligation year, a page of its points and of its vehicles.
    #[must_use]
    pub fn quota_year(&self, year: i32, points_from: u64, vehicles_from: u64) -> Year {
        let now = self.now();
        let today = german_day(now);
        let guard = crate::lock(&self.folded);
        let quota = &guard.state().quota;
        let operator = operator_of(quota, &self.quota, &self.party, year);
        let points = point_lines(quota, &self.quota, &operator, year);
        Year {
            year,
            declaration: quota.declarations.get(&year).cloned(),
            operator_name: operator.name.clone(),
            declaration_until: three_years_after(Route::Points.deadline(year)),
            forgone: forgone(&points),
            points: self.route_view(quota, Route::Points, year, now, page(points, points_from)),
            vehicles: self.route_view(
                quota,
                Route::Vehicles,
                year,
                now,
                page(vehicle_lines(quota, year, today), vehicles_from),
            ),
        }
    }

    fn route_view<L>(
        &self,
        quota: &Quota,
        route: Route,
        year: i32,
        now: time::OffsetDateTime,
        lines: Page<L>,
    ) -> RouteView<L> {
        let ready = make(quota, &self.quota, &self.party, route, year, ("", now));
        let closed = may_make(route, year, german_day(now))
            .err()
            .or_else(|| ready.as_ref().err().cloned())
            .map(|refusal| refusal.why);
        let ready = ready.ok();
        let filed = quota.filings(route, year).iter();
        RouteView {
            deadline: route.deadline(year),
            closed,
            made: quota
                .made
                .get(&(route, year))
                .map(|made| NotificationView::of(made, ready.as_ref(), None)),
            filed: filed
                .map(|filed| NotificationView::of(&filed.notification, None, Some(filed)))
                .collect(),
            notices: ready.as_ref().map_or_else(Vec::new, |r| r.notices.clone()),
            ready: ready.map(|ready| ready.totals),
            lines,
        }
    }
}

/// The route whose deadline is near on `today`, with its year: points from
/// 1 December, vehicles from 1 October.
fn due(today: Date) -> Option<(Route, i32)> {
    match today.month() {
        Month::December => Some((Route::Points, today.year())),
        Month::January | Month::February => Some((Route::Points, today.year() - 1)),
        Month::October | Month::November => Some((Route::Vehicles, today.year())),
        _ => None,
    }
    .filter(|(route, year)| route.in_time(*year, today))
}

/// What the operator page reminds of on `now`, `None` when nothing is open.
#[must_use]
pub fn reminder<J: Journal>(csmsd: &Csmsd<J>, state: &State) -> Option<Reminder> {
    let today = german_day(csmsd.now());
    let (route, year) = due(today)?;
    let quota = &state.quota;
    let deadline = route.deadline(year);
    let mut reminder = Reminder {
        route,
        year,
        deadline,
        days_left: (deadline - today).whole_days() + 1,
        unfiled: 0,
        made: quota.made.contains_key(&(route, year)),
        forgone: Forgone::default(),
        examples: Vec::new(),
    };
    match route {
        Route::Points => {
            let operator = operator_of(quota, &csmsd.quota, &csmsd.party, year);
            let lines = point_lines(quota, &csmsd.quota, &operator, year);
            reminder.unfiled = count(lines.iter().map(|line| line.standing));
            reminder.forgone = forgone(&lines);
            reminder.examples = lines
                .into_iter()
                .take_while(|line| line.standing == Standing::Refused && !line.mwh.is_zero())
                .take(NAMED)
                .map(|line| (line.evse, line.gaps))
                .collect();
        }
        Route::Vehicles => {
            // An outdated copy is work before the deadline too.
            let lines = vehicle_lines(quota, year, today);
            reminder.unfiled = lines
                .iter()
                .filter(|line| line.standing != Standing::Filed)
                .filter(|line| !line.gaps.contains(&VehicleGap::RegisteredLater))
                .count();
        }
    }
    (reminder.unfiled > 0 || reminder.forgone.points > 0).then_some(reminder)
}

fn count(standings: impl Iterator<Item = Standing>) -> usize {
    standings
        .filter(|standing| *standing == Standing::Counted)
        .count()
}

// ---------------------------------------------------------------- the routes

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursors {
    #[serde(default)]
    points: u64,
    #[serde(default)]
    vehicles: u64,
}

/// The obligation years a page exists for.
fn known_year(year: i32) -> Result<i32, StatusCode> {
    (emob_thg::FIRST_COUNTED_YEAR..=2100)
        .contains(&year)
        .then_some(year)
        .ok_or(StatusCode::NOT_FOUND)
}

/// The quota's routes: every member of staff reads, a finance user or a writer
/// files, and only they get the file that names people.
pub(crate) fn router<J: Journal>(shared: Shared<J>, operators: Operators) -> axum::Router {
    let reads = axum::Router::new()
        .route("/v1/csmsd/quota/{year}", get(show::<J>))
        .route(
            "/v1/csmsd/quota/{year}/points/{digest}/file",
            get(points_file::<J>),
        )
        .with_state(shared.clone());
    let files = axum::Router::new()
        .route(
            "/v1/csmsd/quota/{year}/vehicles/{digest}/file",
            get(vehicles_file::<J>),
        )
        .route("/v1/csmsd/quota/{year}/declaration", put(declare::<J>))
        .route("/v1/csmsd/quota/{year}/supplies/{evse}", put(supply::<J>))
        .route("/v1/csmsd/quota/{year}/{route}/make", post(make_file::<J>))
        .route(
            "/v1/csmsd/quota/{year}/{route}/filed",
            post(mark_filed::<J>),
        )
        .route(
            "/v1/csmsd/quota-vehicles/{reference}",
            put(keep_vehicle::<J>).delete(remove_vehicle::<J>),
        )
        .with_state(shared);
    emob_service::serve::operator_only(reads, operators.clone())
        .merge(emob_service::serve::finance_or_write(files, operators))
}

async fn show<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    Path(year): Path<i32>,
    Query(at): Query<Cursors>,
) -> Response {
    match known_year(year) {
        Ok(year) => Json(csmsd.quota_year(year, at.points, at.vehicles)).into_response(),
        Err(status) => status.into_response(),
    }
}

fn file<J: Journal>(csmsd: &Csmsd<J>, route: Route, year: i32, digest: &str) -> Response {
    let Some(notification) = csmsd.notification(route, year, digest) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let kind = HeaderValue::from_static("text/csv; charset=utf-8");
    // A spreadsheet reads UTF-8 by its byte order mark.
    let body = format!("\u{feff}{}", notification.csv(german_day(csmsd.now())));
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

async fn points_file<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    Path((year, digest)): Path<(i32, String)>,
) -> Response {
    file(&csmsd, Route::Points, year, &digest)
}

async fn vehicles_file<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    Path((year, digest)): Path<(i32, String)>,
) -> Response {
    file(&csmsd, Route::Vehicles, year, &digest)
}

/// What a write answers: nothing, or the refusal.
fn done(outcome: Result<(), Refusal>) -> Response {
    match outcome {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

async fn declare<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path(year): Path<i32>,
    body: Result<Json<Declaration>, JsonRejection>,
) -> Result<Response, Response> {
    let year = known_year(year).map_err(IntoResponse::into_response)?;
    let Json(declaration) = body.map_err(IntoResponse::into_response)?;
    Ok(done(csmsd.declare(&by, year, declaration)))
}

/// What a point took from a plant; `null` takes it back.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupplyForm {
    supply: Option<SupplyInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupplyInput {
    source: emob_thg::RenewableSource,
    kwh: String,
    #[serde(default)]
    proof: String,
    evidence: emob_thg::DirectEvidence,
}

async fn supply<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path((year, evse)): Path<(i32, String)>,
    body: Result<Json<SupplyForm>, JsonRejection>,
) -> Result<Response, Response> {
    let year = known_year(year).map_err(IntoResponse::into_response)?;
    let Json(form) = body.map_err(IntoResponse::into_response)?;
    let evse: EvseId = evse
        .parse()
        .map_err(|_| Refusal::from(Why::Unknown).into_response())?;
    let supply = form
        .supply
        .map(|input| {
            let energy = Decimal::from_str_exact(input.kwh.trim())
                .ok()
                .and_then(|kwh| Energy::from_kwh(kwh).ok())
                .ok_or(Why::Energy.at("kwh"))?;
            Ok(DirectSupply {
                source: input.source,
                energy,
                proof: input.proof.trim().to_owned(),
                evidence: input.evidence,
            })
        })
        .transpose()
        .map_err(|refusal: Refusal| refusal.into_response())?;
    Ok(done(csmsd.supply(&by, year, &evse, supply)))
}

async fn keep_vehicle<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path(reference): Path<String>,
    body: Result<Json<VehicleForm>, JsonRejection>,
) -> Response {
    match body {
        Ok(Json(form)) => done(csmsd.keep_vehicle(&by, &reference, form)),
        // The rejection's text may quote the body, which names a person.
        Err(_) => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
}

async fn remove_vehicle<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path(reference): Path<String>,
) -> Response {
    done(csmsd.remove_vehicle(&by, &reference))
}

async fn make_file<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path((year, route)): Path<(i32, Route)>,
) -> Response {
    if let Err(status) = known_year(year) {
        return status.into_response();
    }
    match csmsd.make_notification(&by, route, year) {
        Ok(digest) => Json(serde_json::json!({ "digest": digest })).into_response(),
        Err(refusal) => refusal.into_response(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FiledForm {
    digest: String,
    #[serde(with = "emob_core::wire::date")]
    on: Date,
    #[serde(default)]
    reference: Option<String>,
}

async fn mark_filed<J: Journal>(
    Extract((csmsd, _)): Extract<Shared<J>>,
    axum::Extension(by): axum::Extension<Actor>,
    Path((year, route)): Path<(i32, Route)>,
    body: Result<Json<FiledForm>, JsonRejection>,
) -> Response {
    let Ok(Json(form)) = body else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    done(csmsd.file_notification(
        &by,
        route,
        year,
        &form.digest,
        form.on,
        form.reference.as_deref(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    #[test]
    fn a_number_plate_is_no_reference() {
        for plate in ["AC-EM 123E", "M-AB 1", "HH AB123", "KÖ-X 9H", "B MW 2024"] {
            assert!(is_plate(plate), "{plate}");
        }
        for own in [
            "Bus 12",
            "BUS 12",
            "Fahrer 7",
            "F-0042",
            "W12-3",
            "Depot Nord 4",
        ] {
            assert!(!is_plate(own), "{own}");
        }
    }

    #[test]
    fn a_reminder_is_due_before_each_deadline_and_never_after() {
        assert_eq!(due(date!(2026 - 09 - 30)), None);
        assert_eq!(due(date!(2026 - 10 - 01)), Some((Route::Vehicles, 2026)));
        assert_eq!(due(date!(2026 - 11 - 15)), Some((Route::Vehicles, 2026)));
        assert_eq!(due(date!(2026 - 11 - 16)), None);
        assert_eq!(due(date!(2026 - 12 - 01)), Some((Route::Points, 2026)));
        assert_eq!(due(date!(2027 - 02 - 28)), Some((Route::Points, 2026)));
        assert_eq!(due(date!(2028 - 02 - 29)), None);
    }
}
