//! What each point withdrew in each obligation year.

use std::collections::BTreeMap;

use emob_cdr::Cdr;
use emob_core::{Direction, Energy, EvseId};
use time::Date;

use crate::year::german_day;

/// One point's records in one obligation year.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Withdrawn {
    /// Energy a meter signed and this side verified.
    pub signed: Energy,
    /// The records it came from.
    pub sessions: u32,
    /// Energy without verified evidence. It never counts `[38k §6(3) Nr. 2]`.
    pub unsigned: Energy,
    /// The records it came from.
    pub unsigned_sessions: u32,
    /// Energy fed back from vehicles. It never counts `[38k §5(1)]`.
    pub fed_back: Energy,
    /// First and last day signed energy was withdrawn.
    days: Option<(Date, Date)>,
}

impl Withdrawn {
    /// The first and last day signed energy was withdrawn.
    #[must_use]
    pub const fn days(&self) -> Option<(Date, Date)> {
        self.days
    }
}

/// Every point's yearly energy, added up record by record.
///
/// A record that crosses the turn of the year counts in both, quarter hour by
/// quarter hour: the split conserves its total exactly.
#[derive(Debug, Clone, Default)]
pub struct Withdrawals(BTreeMap<(String, i32), Withdrawn>);

impl Withdrawals {
    /// The energy of `records`. Hand it [`emob_cdr::CdrLedger::live`], so a
    /// corrected record counts once.
    pub fn of<'a>(records: impl IntoIterator<Item = &'a Cdr>) -> Self {
        let mut all = Self::default();
        for record in records {
            all.add(record);
        }
        all
    }

    /// Add one record.
    pub fn add(&mut self, record: &Cdr) {
        let starts = || record.periods.iter().map(|p| p.quarter_hour.start());
        let (Some(first), Some(last)) = (starts().min(), starts().max()) else {
            return;
        };
        let point = record.evse_id.canonical().to_string();
        let (from, to) = (german_day(first), german_day(last));
        if from.year() == to.year() {
            let energy = record.periods.iter().map(|p| p.energy);
            self.count(&point, record, energy, (from, to));
            return;
        }
        for year in from.year()..=to.year() {
            let inside: Vec<_> = record
                .periods
                .iter()
                .map(|p| (german_day(p.quarter_hour.start()), p.energy))
                .filter(|(day, _)| day.year() == year)
                .collect();
            let days = inside.iter().map(|(day, _)| *day);
            if let (Some(from), Some(to)) = (days.clone().min(), days.max()) {
                self.count(&point, record, inside.iter().map(|(_, e)| *e), (from, to));
            }
        }
    }

    fn count(
        &mut self,
        point: &str,
        record: &Cdr,
        energy: impl Iterator<Item = Energy>,
        (from, to): (Date, Date),
    ) {
        let energy = energy.fold(Energy::ZERO, sum);
        if energy.is_zero() {
            return;
        }
        let entry = self.0.entry((point.to_owned(), from.year())).or_default();
        if record.direction != Direction::Import {
            entry.fed_back = sum(entry.fed_back, energy);
        } else if record.evidence.as_ref().is_some_and(|e| e.energy_billable) {
            // Present is not verified: a record whose chain failed carries
            // evidence too, and says so in `energy_billable`.
            entry.signed = sum(entry.signed, energy);
            entry.sessions += 1;
            entry.days = Some(
                entry
                    .days
                    .map_or((from, to), |(a, b)| (a.min(from), b.max(to))),
            );
        } else {
            entry.unsigned = sum(entry.unsigned, energy);
            entry.unsigned_sessions += 1;
        }
    }

    /// What `point` withdrew in `year`.
    #[must_use]
    pub fn at(&self, point: &EvseId, year: i32) -> Withdrawn {
        self.0
            .get(&(point.canonical().to_string(), year))
            .cloned()
            .unwrap_or_default()
    }
}

/// The sum of two non-negative energies is one.
pub(crate) fn sum(total: Energy, more: Energy) -> Energy {
    Energy::from_kwh(total.kwh() + more.kwh()).expect("non-negative")
}
