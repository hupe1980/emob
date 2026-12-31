//! A site's month under the Abgrenzungsoption `[MiSpeL A1]`: the grid
//! operator's quarter-hour values taken in, the month settled once it is over,
//! and the file for the grid operator.
//!
//! `emob-session` holds the rules ([`emob_session::mispel`]); this module holds
//! what they need. Z1 is the file the grid operator sends. Z2 is this daemon's
//! own signed records of the covered points, in quarter hours. A month with a
//! session that has no record, or that still runs, is refused: its energy is in
//! Z1 and would be missing in Z2.
//!
//! Months and days are German time.

use std::collections::BTreeSet;

use emob_cdr::Cdr;
use emob_core::{Energy, EvseId, Formelsatz, QuarterHour, TimeZone};
use emob_service::Actor;
use emob_service::estate::{FeedBackSite, MeteringConcept};
use emob_service::journal::Journal;
use emob_session::mispel::{self, GridQuarter};
use emob_session::{SessionSplit, Slot};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use time::{Date, OffsetDateTime};

use super::{Entry, Unrecorded};
use crate::Csmsd;
use crate::journal::State;

/// A calendar month, `YYYY-MM`.
pub type Ym = emob_session::reliability::Month;

/// The largest file taken in: a month of quarter hours is a tenth of it.
pub const LARGEST: usize = 1024 * 1024;

/// How many closed months the desk is reminded of.
const REMINDED: usize = 12;

/// The grid meter's values of one month, whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grid {
    /// The site.
    pub site: String,
    /// The month.
    pub month: Ym,
    /// Who took them in.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The SHA-256 of the file.
    pub digest: String,
    /// The first quarter hour; the others follow without a gap.
    pub first: QuarterHour,
    /// Drawn from the grid, per quarter hour.
    pub draw: Vec<Energy>,
    /// Fed into the grid, per quarter hour.
    pub feed_in: Vec<Energy>,
}

impl Grid {
    fn quarters(&self) -> Vec<GridQuarter> {
        let start = self.first.start();
        (0_i64..)
            .zip(self.draw.iter().zip(&self.feed_in))
            .map(|(index, (draw, feed_in))| GridQuarter {
                quarter: QuarterHour::containing(
                    start + time::Duration::seconds(QuarterHour::SECONDS * index),
                ),
                draw: *draw,
                feed_in: *feed_in,
            })
            .collect()
    }
}

/// A settled month, with everything it rests on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settled {
    /// The site.
    pub site: String,
    /// The month.
    pub month: Ym,
    /// 1 for the first settlement, one more for each after new values.
    pub revision: usize,
    /// Who settled it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
    /// The points it covers.
    pub points: Vec<EvseId>,
    /// The metering concept it was settled under.
    pub concept: MeteringConcept,
    /// Every figure of the Festlegung.
    pub result: mispel::Month,
    /// The digest of the grid operator's file.
    pub grid: String,
    /// The records behind Z2.
    pub records: BTreeSet<String>,
}

/// Why a month is not settled, or a file not taken in; the desk words each with
/// what to do about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum Why {
    /// No such site.
    Unknown,
    /// The month is not over.
    MonthRunning,
    /// The site has no approved metering concept.
    NoMeteringConcept,
    /// The rules were not in force yet.
    BeforeTheRules,
    /// The installation was not assigned yet.
    BeforeTheAssignment {
        /// From when it is.
        #[serde(with = "emob_core::wire::date")]
        assigned_from: Date,
    },
    /// Not the first assignment, and not on the first of a month.
    MidMonthSwitch {
        /// The assignment date.
        #[serde(with = "emob_core::wire::date")]
        assigned_from: Date,
    },
    /// The grid and metering operators' consent is missing.
    NoConsent,
    /// No grid values were taken in.
    GridMissing,
    /// The file is not the one described: which line, and what is wrong there.
    GridLine {
        /// The line, from 1.
        line: usize,
        /// What it should be.
        wrong: LineFault,
    },
    /// The file does not hold the whole governed part of the month.
    GridIncomplete {
        /// Quarter hours needed.
        expected: usize,
        /// Quarter hours there.
        received: usize,
    },
    /// A car fed back at a point the metering concept does not cover.
    UncoveredDischarge {
        /// The point.
        point: String,
    },
    /// A quarter hour was estimated between two readings, not measured.
    NotMeasured {
        /// The point.
        point: String,
        /// The quarter hour.
        #[serde(with = "time::serde::rfc3339")]
        quarter: OffsetDateTime,
    },
    /// A session has no signed record, so its energy is unknown.
    SessionWithoutRecord {
        /// The station.
        station: String,
        /// The transaction.
        transaction: String,
    },
    /// A session that began in the month still runs.
    SessionRunning {
        /// The station.
        station: String,
    },
    /// Nothing has changed since the last settlement.
    Unchanged,
    /// The journal took no fact.
    Journal,
}

/// What is wrong with a line of the grid file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineFault {
    /// The first line is not `quarter_hour;draw_kwh;feed_in_kwh`.
    Header,
    /// Not three fields.
    Fields,
    /// Not the start of a quarter hour with its offset.
    QuarterHour,
    /// Not the quarter hour after the line before.
    Order,
    /// Not in this month.
    OutsideMonth,
    /// Not a quantity in kWh.
    Quantity,
}

impl From<Unrecorded> for Why {
    fn from(_: Unrecorded) -> Self {
        Self::Journal
    }
}

impl From<mispel::Refusal> for Why {
    fn from(refusal: mispel::Refusal) -> Self {
        use mispel::Refusal as R;
        match refusal {
            R::BeforeTheRules => Self::BeforeTheRules,
            R::BeforeTheAssignment { assigned_from } => Self::BeforeTheAssignment { assigned_from },
            R::MidMonthSwitch { assigned_from } => Self::MidMonthSwitch { assigned_from },
            R::NoConsent => Self::NoConsent,
            R::UncoveredDischarge { point, .. } => Self::UncoveredDischarge {
                point: point.to_string(),
            },
            R::NotMeasured { point, quarter } => Self::NotMeasured {
                point: point.to_string(),
                quarter: quarter.start(),
            },
            // The import is gapless, so the series can only be too short.
            R::GridDuplicate(_) => Self::GridMissing,
            R::GridIncomplete {
                expected, received, ..
            } => Self::GridIncomplete { expected, received },
        }
    }
}

fn germany() -> TimeZone {
    TimeZone::new("Europe/Berlin").unwrap_or_else(|_| TimeZone::utc())
}

/// The heading of the file.
pub const HEADING: &str = "quarter_hour;draw_kwh;feed_in_kwh";

/// A quantity as a German or an English spreadsheet writes it.
fn quantity(text: &str) -> Option<Energy> {
    let text = text.trim();
    // `1.234,5` would read as 1.2345 with its point kept: refused, not guessed.
    if text.contains(',') && text.contains('.') {
        return None;
    }
    let value = Decimal::from_str_exact(&text.replace(',', ".")).ok()?;
    Energy::from_kwh(value).ok()
}

/// Read the grid operator's quarter hours of `month`: one line each, in order,
/// named by its start with the offset, so the hour a clock change repeats is
/// two different ones.
fn read(text: &str, month: Ym) -> Result<(QuarterHour, Vec<Energy>, Vec<Energy>), Why> {
    let fault = |line: usize, wrong| Why::GridLine { line, wrong };
    let (from, to) = month.bounds(&germany());
    let mut lines = text
        .trim_start_matches('\u{feff}')
        .lines()
        .zip(1_usize..)
        .filter(|(line, _)| !line.trim().is_empty());
    if lines
        .next()
        .is_none_or(|(line, _)| line.trim().to_ascii_lowercase() != HEADING)
    {
        return Err(fault(1, LineFault::Header));
    }
    let mut first = None;
    let mut next: Option<OffsetDateTime> = None;
    let (mut draws, mut feed_ins) = (Vec::new(), Vec::new());
    for (line, number) in lines {
        let fields: Vec<&str> = line.split(';').collect();
        let [start, draw, feed_in] = fields[..] else {
            return Err(fault(number, LineFault::Fields));
        };
        let start =
            OffsetDateTime::parse(start.trim(), &time::format_description::well_known::Rfc3339)
                .ok()
                .filter(|at| QuarterHour::is_boundary(*at))
                .ok_or_else(|| fault(number, LineFault::QuarterHour))?;
        if start < from || start >= to {
            return Err(fault(number, LineFault::OutsideMonth));
        }
        if next.is_some_and(|next| next != start) {
            return Err(fault(number, LineFault::Order));
        }
        next = Some(start + time::Duration::seconds(QuarterHour::SECONDS));
        first.get_or_insert(QuarterHour::containing(start));
        let kwh = |text| quantity(text).ok_or_else(|| fault(number, LineFault::Quantity));
        draws.push(kwh(draw)?);
        feed_ins.push(kwh(feed_in)?);
    }
    let first = first.ok_or_else(|| fault(2, LineFault::Fields))?;
    Ok((first, draws, feed_ins))
}

/// The metering concept a month is settled under, and the governed window.
fn conditions(site: &FeedBackSite, month: Ym) -> Result<(MeteringConcept, mispel::Governed), Why> {
    let concept = site
        .approved(month.last())
        .cloned()
        .ok_or(Why::NoMeteringConcept)?;
    let governed = mispel::governed(&declared(&concept), month.first(), month.last())?;
    Ok((concept, governed))
}

const fn declared(concept: &MeteringConcept) -> mispel::Conditions {
    mispel::Conditions {
        assigned_from: concept.assigned_from,
        first_assignment: concept.first_assignment,
        operator_consent: concept.operator_consent,
    }
}

/// A record's periods as the quarter hours the rules read. A period without
/// energy says nothing to them, however it was arrived at.
fn split_of(cdr: &Cdr) -> SessionSplit {
    SessionSplit {
        slots: cdr
            .periods
            .iter()
            .filter(|period| !period.energy.is_zero())
            .map(|period| Slot {
                quarter_hour: period.quarter_hour,
                from: period.start,
                to: period.end,
                energy: period.energy,
                direction: cdr.direction,
                provenance: period.provenance,
            })
            .collect(),
        total: cdr.total_energy,
        direction: cdr.direction,
    }
}

/// Net `month` of `site` from what the state holds.
pub(super) fn settle(
    state: &State,
    site: &FeedBackSite,
    month: Ym,
    today: Date,
) -> Result<(MeteringConcept, mispel::Month, String, BTreeSet<String>), Why> {
    if today <= month.last() {
        return Err(Why::MonthRunning);
    }
    let (concept, governed) = conditions(site, month)?;
    let grid = state
        .feed_back
        .grids
        .get(&(site.spec.id.clone(), month))
        .ok_or(Why::GridMissing)?;

    let zone = germany();
    let midnight = |day: Date| {
        zone.instant_at(day, time::Time::MIDNIGHT)
            .unwrap_or_else(|| day.midnight().assume_utc())
    };
    let from = midnight(governed.first);
    let to = midnight(governed.last.next_day().unwrap_or(governed.last));
    let within = |start: OffsetDateTime, end: OffsetDateTime| start < to && end > from;
    let covered: BTreeSet<EvseId> = site.points.iter().map(|(_, evse)| evse.clone()).collect();

    // Z1 holds the energy of a session without a record; Z2 would not. A11 has
    // no Z2.
    let metered: &[(String, EvseId)] = match concept.formelsatz {
        Formelsatz::A2 => &site.points,
        Formelsatz::A11 => &[],
    };
    for (identity, _) in metered {
        if state
            .open_at(identity)
            .any(|(_, open)| open.transaction.events.iter().any(|event| event.at < to))
        {
            return Err(Why::SessionRunning {
                station: identity.clone(),
            });
        }
        if let Some(transaction) = state.closed_without_record(identity, from, to) {
            return Err(Why::SessionWithoutRecord {
                station: identity.clone(),
                transaction: transaction.to_owned(),
            });
        }
    }
    let here = |location: &Option<String>| location.as_ref() == Some(&site.location);
    if let Some(lost) = state
        .feed_back
        .lost
        .values()
        .find(|lost| here(&lost.location) && within(lost.from, lost.until))
    {
        return Err(Why::SessionWithoutRecord {
            station: lost.station.clone(),
            transaction: lost.transaction.clone(),
        });
    }

    let draws = state
        .cdrs
        .live()
        .filter(|cdr| covered.contains(&cdr.evse_id));
    let fed_back = state
        .feed_back
        .records
        .values()
        .filter(|record| here(&record.location) || covered.contains(&record.cdr.evse_id))
        .map(|record| &record.cdr);
    let sessions: Vec<&Cdr> = draws
        .chain(fed_back)
        .filter(|cdr| within(cdr.started_at, cdr.ended_at))
        .collect();
    let points: Vec<(EvseId, SessionSplit)> = sessions
        .iter()
        .map(|cdr| (cdr.evse_id.clone(), split_of(cdr)))
        .collect();
    let result = mispel::month(
        month.first().year(),
        month.first().month(),
        &mispel::Site {
            formelsatz: concept.formelsatz,
            covered,
        },
        &declared(&concept),
        &grid.quarters(),
        &points,
    )?;
    Ok((
        concept,
        result,
        grid.digest.clone(),
        sessions.iter().map(|cdr| cdr.key.to_string()).collect(),
    ))
}

impl Settled {
    fn same_as(&self, other: &Self) -> bool {
        self.result == other.result
            && self.grid == other.grid
            && self.records == other.records
            && self.concept == other.concept
            && self.points == other.points
    }

    /// The figures with their number in the Festlegung, in its order.
    #[must_use]
    pub fn figures(&self) -> Vec<Figure> {
        figures(&self.result)
    }

    /// The file for the grid operator: what was settled, on what, and every
    /// figure so that it can be derived again.
    #[must_use]
    pub fn file(&self, name: &str) -> String {
        let german = |value: Decimal| value.normalize().to_string().replace('.', ",");
        // A spreadsheet reads a leading `=`, `+`, `-` or `@` as a formula.
        let cell = |text: &str| {
            let text: String = text
                .chars()
                .filter(|c| !matches!(c, ';' | '"' | '\r' | '\n'))
                .collect();
            if text.starts_with(['=', '+', '-', '@']) {
                format!("'{text}")
            } else {
                text
            }
        };
        let points: Vec<String> = self.points.iter().map(ToString::to_string).collect();
        let mut out = String::from("\u{feff}Nr.;Größe;Wert;Einheit\r\n");
        let mut row = |number: &str, name: &str, value: &str, unit: &str| {
            out.push_str(&format!("{number};{name};{value};{unit}\r\n"));
        };
        row("", "Standort", &cell(name), "");
        row("", "Messkonzept", &cell(&self.concept.reference), "");
        row("", "Formelsatz", &self.result.formelsatz.to_string(), "");
        row("", "Ladepunkte", &points.join(" "), "");
        row(
            "",
            "Zeitraum von",
            &self.result.governed.first.to_string(),
            "",
        );
        row(
            "",
            "Zeitraum bis",
            &self.result.governed.last.to_string(),
            "",
        );
        row("", "Fassung", &self.revision.to_string(), "");
        row("", "Netzwerte (SHA-256)", &self.grid, "");
        for figure in self.figures() {
            let unit = if figure.number == "14" { "" } else { "kWh" };
            row(
                &format!("({})", figure.number),
                figure.name,
                &german(figure.value),
                unit,
            );
        }
        out
    }
}

/// One figure of a month.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Figure {
    /// Its number in Anlage 1.
    pub number: String,
    /// Its name there.
    #[serde(skip)]
    pub name: &'static str,
    /// In kWh; (14) is a factor.
    pub value: Decimal,
}

/// Every figure of a month, in the order of Anlage 1.
#[must_use]
pub fn figures(month: &mispel::Month) -> Vec<Figure> {
    let suffix = match month.formelsatz {
        Formelsatz::A2 => "",
        Formelsatz::A11 => "A11",
    };
    let figure = |number: &str, name, value| Figure {
        number: number.to_owned(),
        name,
        value,
    };
    let mut all = vec![
        figure("3", "Netzbezug", month.grid_draw),
        figure("4", "Netzeinspeisung", month.grid_feed_in),
    ];
    if let Some(a2) = &month.a2 {
        all.extend([
            figure("5", "Verbrauch der Ladepunkte", a2.device_consumption),
            figure("6", "Erzeugung der Ladepunkte", a2.device_generation),
            figure("9", "Netzbezug der Ladepunkte", a2.grid_charged),
            figure("10", "Bezug hinter dem Netzanschluss", a2.plant_charged),
            figure(
                "11",
                "Netzeinspeisung der Ladepunkte",
                a2.device_feed_in_base,
            ),
            figure("12", "Fremdtankstrom", a2.foreign_charge),
            figure(
                "13",
                "Berücksichtigungsfähige Netzeinspeisung der Ladepunkte",
                a2.device_feed_in_considered,
            ),
            figure("14", "Pauschaler Wirkungsgrad", a2.efficiency),
            figure(
                "15",
                "Nicht aus dem Netz stammende Einspeisung",
                a2.renewable_storage_output,
            ),
        ]);
    }
    all.extend([
        figure(
            &format!("16{suffix}"),
            "Saldierungsfähige Netzeinspeisung",
            month.settleable_feed_in,
        ),
        figure(
            &format!("20{suffix}"),
            "Umlageverringernde Strommenge",
            month.levy_reducing,
        ),
        figure(
            &format!("21{suffix}"),
            "Umlagebelasteter Netzbezug",
            month.levied_grid_draw,
        ),
    ]);
    all
}

/// Where a month stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Standing {
    /// The grid operator's values are missing.
    GridMissing,
    /// It can be settled.
    Ready,
    /// It is settled.
    Settled,
}

/// A site's closed months with the newest first, as far back as the rules reach
/// and no further than a year.
pub(super) fn closed(state: &State, site: &FeedBackSite, today: Date) -> Vec<(Ym, Standing)> {
    let mut month = Ym::of(today).previous();
    let mut months = Vec::new();
    while months.len() < REMINDED && conditions(site, month).is_ok() {
        let key = (site.spec.id.clone(), month);
        let standing = if state.feed_back.months.contains_key(&key) {
            Standing::Settled
        } else if state.feed_back.grids.contains_key(&key) {
            Standing::Ready
        } else {
            Standing::GridMissing
        };
        months.push((month, standing));
        month = month.previous();
    }
    months
}

/// A closed month that waits for somebody.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reminder {
    /// The site.
    pub site: String,
    /// What people call it.
    pub name: String,
    /// The oldest month that waits.
    pub month: Ym,
    /// What it waits for.
    pub standing: Standing,
    /// How many months wait there.
    pub waiting: usize,
}

/// Per site, the oldest month somebody has to act on.
#[must_use]
pub fn reminders<J: Journal>(csmsd: &Csmsd<J>, state: &State) -> Vec<Reminder> {
    let today = emob_thg::german_day(csmsd.now());
    csmsd
        .feed_back
        .all()
        .filter_map(|site| {
            let waiting: Vec<(Ym, Standing)> = closed(state, site, today)
                .into_iter()
                .filter(|(_, standing)| *standing != Standing::Settled)
                .collect();
            let (month, standing) = *waiting.last()?;
            Some(Reminder {
                site: site.spec.id.clone(),
                name: site.spec.name.clone(),
                month,
                standing,
                waiting: waiting.len(),
            })
        })
        .collect()
}

impl<J: Journal> Csmsd<J> {
    /// Take in the grid operator's values of a month, whole or not at all.
    ///
    /// # Errors
    ///
    /// [`Why`]: the line that is wrong, or a series that does not hold the
    /// governed part of the month.
    pub fn grid_values(&self, by: &Actor, id: &str, month: Ym, text: &str) -> Result<(), Why> {
        let at = self.now();
        self.feed_back_entry::<_, Why>(by, |_| {
            let site = self.feed_back.get(id).ok_or(Why::Unknown)?;
            let (_, governed) = conditions(site, month)?;
            let (first, draw, feed_in) = read(text, month)?;
            let grid = Grid {
                site: id.to_owned(),
                month,
                by: by.to_string(),
                at,
                digest: hex::encode(Sha256::digest(text.as_bytes())),
                first,
                draw,
                feed_in,
            };
            mispel::covers(&governed, &grid.quarters())?;
            Ok((Entry::Grid(Box::new(grid)), ()))
        })
    }

    /// Settle a closed month. After new grid values it is settled again, as the
    /// next revision; the ones before stay.
    ///
    /// # Errors
    ///
    /// [`Why`] it cannot be.
    pub fn settle_month(&self, by: &Actor, id: &str, month: Ym) -> Result<(), Why> {
        let at = self.now();
        self.feed_back_entry::<_, Why>(by, |state| {
            let site = self.feed_back.get(id).ok_or(Why::Unknown)?;
            let (concept, result, grid, records) =
                settle(state, site, month, emob_thg::german_day(at))?;
            let before = state.feed_back.months.get(&(id.to_owned(), month));
            let settled = Settled {
                site: id.to_owned(),
                month,
                revision: before.map_or(0, Vec::len) + 1,
                by: by.to_string(),
                at,
                points: site.points.iter().map(|(_, evse)| evse.clone()).collect(),
                concept,
                result,
                grid,
                records,
            };
            if before
                .and_then(|all| all.last())
                .is_some_and(|last| last.same_as(&settled))
            {
                return Err(Why::Unchanged);
            }
            Ok((Entry::Settled(Box::new(settled)), ()))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn november() -> Ym {
        "2026-11".parse().unwrap()
    }

    fn file(lines: &[&str]) -> String {
        std::iter::once(HEADING)
            .chain(lines.iter().copied())
            .collect::<Vec<_>>()
            .join("\r\n")
    }

    #[test]
    fn sr_523_a_grid_file_is_taken_in_whole_or_refused_at_its_line() {
        let good = file(&[
            "2026-11-01T00:00:00+01:00;1,5;0",
            "2026-10-31T23:15:00Z;0.25;0,125",
        ]);
        let (first, draw, feed_in) = read(&good, november()).unwrap();
        assert_eq!(first.start().unix_timestamp(), 1_793_487_600);
        assert_eq!(draw[0].to_string(), "1.5 kWh");
        assert_eq!(feed_in[1].to_string(), "0.125 kWh");

        for (text, line, wrong) in [
            ("a;b;c".to_owned(), 1, LineFault::Header),
            (file(&["2026-11-01T00:00:00+01:00;1"]), 2, LineFault::Fields),
            (
                file(&["2026-11-01T00:00:00;1;1"]),
                2,
                LineFault::QuarterHour,
            ),
            (
                file(&["2026-11-01T00:07:00+01:00;1;1"]),
                2,
                LineFault::QuarterHour,
            ),
            (
                file(&["2026-12-01T00:00:00+01:00;1;1"]),
                2,
                LineFault::OutsideMonth,
            ),
            (
                file(&["2026-11-01T00:00:00+01:00;-1;1"]),
                2,
                LineFault::Quantity,
            ),
            (
                file(&["2026-11-01T00:00:00+01:00;1.234,5;1"]),
                2,
                LineFault::Quantity,
            ),
            (
                file(&["2026-11-01T00:00:00+01:00;1e3;1"]),
                2,
                LineFault::Quantity,
            ),
            (
                file(&[
                    "2026-11-01T00:00:00+01:00;1;1",
                    "2026-11-01T00:30:00+01:00;1;1",
                ]),
                3,
                LineFault::Order,
            ),
            (
                file(&[
                    "2026-11-01T00:00:00+01:00;1;1",
                    "2026-11-01T00:00:00+01:00;1;1",
                ]),
                3,
                LineFault::Order,
            ),
        ] {
            assert_eq!(
                read(&text, november()),
                Err(Why::GridLine { line, wrong }),
                "{text}"
            );
        }
    }

    // 074-feed-back-charging/FR-011
    #[test]
    fn the_hour_a_clock_change_repeats_is_two_hours() {
        let october: Ym = "2026-10".parse().unwrap();
        let text = file(&[
            "2026-10-25T02:45:00+02:00;1;0",
            "2026-10-25T02:00:00+01:00;2;0",
        ]);
        assert_eq!(read(&text, october).unwrap().1.len(), 2);
    }
}
