//! Which station is told what, and what one that does not answer may be
//! drawing.
//!
//! # A limit counts once it is confirmed
//!
//! `[BK6-22-300 Anlage 1 Ziff. 4.6]` has the operator make sure that a device is
//! always controllable, so a station is never assumed to obey. A [`Book`] keeps,
//! per station, every limit that may be in force there: its standing limit and
//! each lease that was sent and has not run out. The most of them is what it may
//! be drawing. While a station is out of reach that much is set aside, and the
//! others share the rest.
//!
//! # Down before up
//!
//! Power is taken from one station before it is given to another, and given only
//! once the first has confirmed. A station that does not confirm keeps its
//! share, and the plan is made again around it.
//!
//! # Idle points
//!
//! While the grid operator limits the site, a point nobody charges at is told
//! zero, so a car that is plugged in draws nothing until it has a share: that is
//! the time of one request. Without a limit an idle point is left at its
//! standing limit, and its memory is not written every two minutes.

use std::collections::BTreeMap;

use emob_core::EvseId;
use emob_smart::{Allocation, Demand, GridLimit, Site, allocate, allocate_around};
use rust_decimal::Decimal;
use time::{Duration, OffsetDateTime};

use crate::journal::Told;

/// How long a limit holds without a renewal, in seconds. A dead controller
/// leaves a station at its last power for at most this long.
pub const LEASE_SECONDS: u32 = 300;

/// How long before its end a lease is renewed: two renewals may be lost.
const RENEW_BEFORE: Duration = Duration::seconds(180);

/// How long after a refusal or a silence a station is asked again.
const ASK_AGAIN: Duration = Duration::seconds(15);

/// A limit that ends by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    /// The limit, in kW.
    pub kw: Decimal,
    /// When it ends.
    pub until: OffsetDateTime,
    /// Whether the station confirmed it.
    pub confirmed: bool,
}

/// What is known about one station.
#[derive(Debug, Clone)]
pub struct Book {
    /// The point it is.
    pub evse: EvseId,
    /// What it is connected at, in kW: its draw when nothing holds it.
    pub rating_kw: Decimal,
    /// The connection and boot it is on; `None` while it cannot be reached.
    pub link: Option<String>,
    /// Whether a car is charging there.
    pub charging: bool,
    /// The standing limit it last confirmed, in kW.
    pub standing_kw: Option<Decimal>,
    /// The link that was confirmed on.
    pub confirmed_on: Option<String>,
    /// Every lease that may be in force there.
    pub leases: Vec<Lease>,
    /// When it last refused or did not answer.
    pub failed_at: Option<OffsetDateTime>,
    /// What it was told last, and what it said.
    pub told: Option<(Told, OffsetDateTime)>,
}

impl Book {
    /// A station nothing is known about.
    #[must_use]
    pub const fn new(evse: EvseId, rating_kw: Decimal) -> Self {
        Self {
            evse,
            rating_kw,
            link: None,
            charging: false,
            standing_kw: None,
            confirmed_on: None,
            leases: Vec::new(),
            failed_at: None,
            told: None,
        }
    }

    /// A station as the journal last knew it. A lease sent before a restart may
    /// still be in force.
    #[must_use]
    pub fn restored(mut self, told: Told, at: OffsetDateTime, now: OffsetDateTime) -> Self {
        if told.confirmed {
            self.standing_kw = Some(told.standing_kw);
        }
        // The last renewal is not in the journal; it was before now.
        if let Some(kw) = told.now_kw {
            self.leases.push(Lease {
                kw,
                until: now + Duration::seconds(i64::from(LEASE_SECONDS)),
                confirmed: false,
            });
        }
        self.told = Some((told, at));
        self
    }

    /// What it may draw now, in kW: the lease it confirmed, and without one the
    /// most it may be drawing.
    #[must_use]
    pub fn allowed_kw(&self, now: OffsetDateTime) -> Decimal {
        let mut running = self.leases.iter().filter(|lease| lease.until > now);
        match (running.next(), running.next()) {
            (Some(lease), None) if lease.confirmed && self.standing_kw.is_some() => lease.kw,
            _ => self.worst_kw(now),
        }
    }

    /// The most it may be drawing until somebody steers it again, in kW.
    #[must_use]
    pub fn worst_kw(&self, now: OffsetDateTime) -> Decimal {
        self.standing_kw.map_or(self.rating_kw, |standing| {
            self.leases
                .iter()
                .filter(|lease| lease.until > now)
                .map(|lease| lease.kw)
                .fold(standing, Decimal::max)
        })
    }

    /// Whether it takes limits: it is connected, and confirmed its standing
    /// limit on this connection.
    #[must_use]
    pub fn controlled(&self, now: OffsetDateTime) -> bool {
        self.link.is_some() && self.confirmed_on == self.link && !self.failing(now)
    }

    fn failing(&self, now: OffsetDateTime) -> bool {
        self.failed_at
            .is_some_and(|at| (Duration::ZERO..ASK_AGAIN).contains(&(now - at)))
    }

    /// What to set aside for it, or `None` for a station the plan steers.
    fn reserved_kw(&self, now: OffsetDateTime) -> Option<Decimal> {
        match (&self.link, self.failing(now)) {
            (Some(_), false) => None,
            // Connected with nobody charging draws nothing, whatever it said.
            (Some(_), true) if !self.charging => Some(Decimal::ZERO),
            _ => Some(self.worst_kw(now)),
        }
    }

    /// Whether it has to be told, for `standing` and `now_kw` to be what it
    /// holds.
    fn due(&self, standing: Decimal, now_kw: Option<Decimal>, now: OffsetDateTime) -> bool {
        if self.link.is_none() || self.failing(now) {
            return false;
        }
        if self.confirmed_on != self.link || self.standing_kw != Some(standing) {
            return true;
        }
        now_kw.is_some_and(|kw| {
            !matches!(self.leases.as_slice(), [lease] if lease.kw == kw && lease.until - now > RENEW_BEFORE)
        })
    }

    /// When it is next due if nothing else happens.
    fn next_due(&self, now: OffsetDateTime) -> Option<OffsetDateTime> {
        if let Some(at) = self.failed_at.filter(|_| self.failing(now)) {
            return Some(at + ASK_AGAIN);
        }
        self.leases
            .iter()
            .filter(|lease| lease.until > now)
            .map(|lease| (lease.until - RENEW_BEFORE).max(now + Duration::seconds(1)))
            .min()
    }

    /// Before a limit is sent: it may take effect whether or not the answer
    /// arrives.
    pub fn sending(&mut self, standing: Decimal, now_kw: Option<Decimal>, now: OffsetDateTime) {
        self.leases.retain(|lease| lease.until > now);
        if self.standing_kw.is_some_and(|held| standing > held) {
            self.standing_kw = Some(standing);
        }
        if let Some(kw) = now_kw {
            self.leases.push(Lease {
                kw,
                until: now + Duration::seconds(i64::from(LEASE_SECONDS)),
                confirmed: false,
            });
        }
    }

    /// The station's answer. `standing_refused` is a station that said no to its
    /// standing limit, so nothing holds it.
    pub fn answered(
        &mut self,
        told: &Told,
        link: Option<&String>,
        standing_confirmed: bool,
        standing_refused: bool,
        now: OffsetDateTime,
    ) {
        if standing_confirmed {
            self.standing_kw = Some(told.standing_kw);
            self.confirmed_on = link.cloned();
        } else if standing_refused {
            self.standing_kw = None;
        }
        if told.confirmed {
            self.failed_at = None;
            // The new lease replaced every earlier one: they share an id.
            if told.now_kw.is_some()
                && let Some(newest) = self.leases.pop()
            {
                self.leases = vec![Lease {
                    confirmed: true,
                    ..newest
                }];
            }
        } else {
            self.failed_at = Some(now);
        }
    }
}

/// What each station of a site may draw when nobody steers it: the site's
/// failsafe power, shared as if every point wanted all it can take.
///
/// Together they are within the failsafe, which is what the grid operator is
/// told to expect when the site falls silent `[LPC-021]`.
#[must_use]
pub fn standing(site: &Site, failsafe_kw: Decimal) -> BTreeMap<EvseId, Decimal> {
    let all: Vec<Demand> = site
        .devices
        .iter()
        .map(|device| Demand {
            evse_id: device.evse_id().clone(),
            wanted_kw: device.connection_kw(),
        })
        .collect();
    let shares = allocate(
        site,
        &all,
        &GridLimit::Initializing {
            limit_kw: failsafe_kw,
        },
    );
    site.devices
        .iter()
        .map(|device| {
            let id = device.evse_id().clone();
            let kw = shares.for_point(&id);
            (id, kw)
        })
        .collect()
}

/// What one station has to be told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// Its OCPP identity.
    pub station: String,
    /// Its standing limit, in kW.
    pub standing_kw: Decimal,
    /// What it may draw now, in kW.
    pub now_kw: Option<Decimal>,
}

/// The site's plan at one instant.
#[derive(Debug, Clone)]
pub struct Plan {
    /// How the ceiling is shared.
    pub allocation: Allocation,
    /// Who has to be told first: these draw less afterwards, or are not yet
    /// known to hold anything.
    pub down: Vec<Step>,
    /// Who may be told once `down` is confirmed.
    pub up: Vec<Step>,
}

/// Plan the site under `limit`.
#[must_use]
pub fn plan(
    site: &Site,
    standing: &BTreeMap<EvseId, Decimal>,
    limit: &GridLimit,
    books: &BTreeMap<String, Book>,
    now: OffsetDateTime,
) -> Plan {
    let demand: Vec<Demand> = books
        .values()
        .filter(|book| book.charging)
        .map(|book| Demand {
            evse_id: book.evse.clone(),
            wanted_kw: book.rating_kw,
        })
        .collect();
    let out_of_reach: Vec<(EvseId, Decimal)> = books
        .values()
        .filter_map(|book| Some((book.evse.clone(), book.reserved_kw(now)?)))
        .collect();
    let allocation = allocate_around(site, &demand, limit, &out_of_reach);

    let limited = limit.stated_kw().is_some();
    let (mut down, mut up) = (Vec::new(), Vec::new());
    for (station, book) in books {
        let standing_kw = standing.get(&book.evse).copied().unwrap_or_default();
        let now_kw = (book.charging || limited).then(|| allocation.for_point(&book.evse));
        if !book.due(standing_kw, now_kw, now) {
            continue;
        }
        let step = Step {
            station: station.clone(),
            standing_kw,
            now_kw,
        };
        if now_kw.unwrap_or(standing_kw) <= book.allowed_kw(now) {
            down.push(step);
        } else {
            up.push(step);
        }
    }
    Plan {
        allocation,
        down,
        up,
    }
}

/// When the plan has to be made again although nothing happened: a lease to
/// renew, or a station to ask again.
#[must_use]
pub fn next(
    limit: &GridLimit,
    books: &BTreeMap<String, Book>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let limited = limit.stated_kw().is_some();
    books
        .values()
        .filter(|book| book.link.is_some() && (book.charging || limited || book.failing(now)))
        .filter_map(|book| book.next_due(now))
        .min()
}

#[cfg(test)]
mod tests {
    use emob_core::station::{Accessibility, ChargePointProfile};
    use emob_smart::{Control, SteuVe};
    use time::macros::{date, datetime};

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-06-01 18:00 UTC);

    fn kw(value: &str) -> Decimal {
        Decimal::from_str_exact(value).expect("a decimal")
    }

    fn site(points: usize) -> Site {
        Site {
            connection_kw: Decimal::from(33),
            devices: (1..=points)
                .map(|n| {
                    let mut point = ChargePointProfile::bare(evse(n), date!(2026 - 01 - 01));
                    point.accessibility = Accessibility::Private;
                    point.grid.capacity_kw = Decimal::from(11);
                    SteuVe::of(&point, Control::Ems).expect("a private 11 kW point")
                })
                .collect(),
        }
    }

    fn evse(n: usize) -> EvseId {
        format!("DE*ABC*E{n:05}").parse().expect("an EVSE id")
    }

    /// `n` connected, charging stations at 11 kW, each with its standing limit.
    fn charging(n: usize, standing: &BTreeMap<EvseId, Decimal>) -> BTreeMap<String, Book> {
        (1..=n)
            .map(|n| {
                let mut book = Book::new(evse(n), Decimal::from(11));
                book.link = Some("1".to_owned());
                book.confirmed_on = Some("1".to_owned());
                book.standing_kw = standing.get(&evse(n)).copied();
                book.charging = true;
                book.leases = vec![Lease {
                    kw: Decimal::from(11),
                    until: NOW + Duration::seconds(250),
                    confirmed: true,
                }];
                (format!("CP-{n}"), book)
            })
            .collect()
    }

    fn told(step: &Step, book: &Book, confirmed: bool) -> Told {
        Told {
            station: step.station.clone(),
            evse: book.evse.clone(),
            standing_kw: step.standing_kw,
            now_kw: step.now_kw,
            confirmed,
            said: String::new(),
        }
    }

    fn answer(books: &mut BTreeMap<String, Book>, step: &Step, confirmed: bool) {
        let book = books.get_mut(&step.station).expect("a known station");
        book.sending(step.standing_kw, step.now_kw, NOW);
        let told = told(step, book, confirmed);
        let link = book.link.clone();
        book.answered(&told, link.as_ref(), confirmed, false, NOW);
    }

    fn limited(value: &str) -> GridLimit {
        GridLimit::curtailed(kw(value), NOW)
    }

    #[test]
    fn sr_509_the_standing_limits_together_are_the_failsafe() {
        for points in 1..=9 {
            let site = site(points);
            let failsafe = site.minimum().kw.min(site.connection_kw);
            let total: Decimal = standing(&site, failsafe).values().copied().sum();
            assert!(total <= failsafe, "{points}: {total} > {failsafe}");
            assert!(total > Decimal::ZERO, "somebody may charge");
        }
    }

    #[test]
    fn a_limit_is_taken_from_everybody_at_once_and_given_afterwards() {
        let site = site(3);
        let standing = standing(&site, kw("10.5"));
        let mut books = charging(3, &standing);
        let plan = plan(&site, &standing, &limited("15"), &books, NOW);
        assert_eq!((plan.down.len(), plan.up.len()), (3, 0));
        for step in &plan.down {
            answer(&mut books, step, true);
        }
        assert!(
            super::plan(&site, &standing, &limited("15"), &books, NOW)
                .down
                .is_empty()
        );

        // CP-1 leaves: it gives up its 5 kW before the others are given them.
        books.get_mut("CP-1").expect("known").charging = false;
        let plan = super::plan(&site, &standing, &limited("15"), &books, NOW);
        assert_eq!(plan.down.len(), 1);
        assert_eq!(plan.down[0].now_kw, Some(Decimal::ZERO));
        assert_eq!(plan.up.len(), 2);
        assert_eq!(plan.up[0].now_kw, Some(kw("7.5")));
    }

    #[test]
    fn sr_510_a_station_that_does_not_confirm_is_counted_at_its_worst() {
        let site = site(3);
        let standing = standing(&site, kw("10.5"));
        let mut books = charging(3, &standing);
        let first = plan(&site, &standing, &limited("16"), &books, NOW);
        for step in &first.down {
            answer(&mut books, step, step.station != "CP-2");
        }
        // CP-2 may still draw the 11 kW it had: 5 kW are left, one point's worth.
        let around = plan(&site, &standing, &limited("16"), &books, NOW);
        assert_eq!(around.allocation.reserved_kw(), Decimal::from(11));
        assert!(around.allocation.total_kw() <= Decimal::from(5));
        assert!(!books["CP-2"].controlled(NOW));
        assert!(
            around.down.iter().all(|step| step.station != "CP-2"),
            "it is asked again later, not in a loop"
        );
        // Its lease runs out: it is at its standing limit, whatever it said.
        let later = NOW + Duration::seconds(301);
        assert_eq!(
            books["CP-2"].worst_kw(later),
            standing[&evse(2)],
            "a lease it never confirmed ends too"
        );
        let again = plan(&site, &standing, &limited("16"), &books, later);
        assert!(
            (again.down.iter().chain(&again.up)).any(|step| step.station == "CP-2"),
            "and it is asked again"
        );
    }

    #[test]
    fn sr_510_a_station_that_refuses_its_standing_limit_counts_with_all_it_can_draw() {
        let mut book = Book::new(evse(1), Decimal::from(11));
        assert_eq!(
            book.worst_kw(NOW),
            Decimal::from(11),
            "nothing is known yet"
        );
        book.link = Some("1".to_owned());
        let step = Step {
            station: "CP-1".to_owned(),
            standing_kw: kw("4.2"),
            now_kw: None,
        };
        book.sending(step.standing_kw, None, NOW);
        let said = told(&step, &book, false);
        let link = book.link.clone();
        book.answered(&said, link.as_ref(), false, true, NOW);
        assert_eq!(book.worst_kw(NOW), Decimal::from(11));
        assert!(!book.controlled(NOW));
    }

    #[test]
    fn an_offline_station_keeps_its_share_until_its_lease_ends() {
        let site = site(2);
        let standing = standing(&site, kw("7.56"));
        let mut books = charging(2, &standing);
        books.get_mut("CP-1").expect("known").link = None;
        let now = plan(&site, &standing, &limited("20"), &books, NOW);
        assert_eq!(now.allocation.reserved_kw(), Decimal::from(11));
        let later = NOW + Duration::seconds(251);
        let then = plan(&site, &standing, &limited("20"), &books, later);
        assert_eq!(then.allocation.reserved_kw(), standing[&evse(1)]);
    }

    #[test]
    fn a_new_link_is_told_everything_again() {
        let site = site(1);
        let standing = standing(&site, kw("4.2"));
        let mut books = charging(1, &standing);
        let free = GridLimit::InContact { heard_at: NOW };
        assert!(plan(&site, &standing, &free, &books, NOW).down.is_empty());
        books.get_mut("CP-1").expect("known").link = Some("2".to_owned());
        assert_eq!(plan(&site, &standing, &free, &books, NOW).down.len(), 1);
    }

    #[test]
    fn a_lease_is_renewed_with_time_to_spare_and_an_idle_point_is_left_alone() {
        let site = site(1);
        let standing = standing(&site, kw("4.2"));
        let mut books = charging(1, &standing);
        let free = GridLimit::InContact { heard_at: NOW };
        assert_eq!(
            next(&free, &books, NOW),
            Some(NOW + Duration::seconds(70)),
            "180 s before the end"
        );
        let due = NOW + Duration::seconds(71);
        assert_eq!(plan(&site, &standing, &free, &books, due).down.len(), 1);

        books.get_mut("CP-1").expect("known").charging = false;
        assert!(plan(&site, &standing, &free, &books, due).down.is_empty());
        assert_eq!(next(&free, &books, NOW), None);
        // Under a limit the idle point is told zero.
        let plan = plan(&site, &standing, &limited("4.2"), &books, NOW);
        assert_eq!(plan.down[0].now_kw, Some(Decimal::ZERO));
    }
}
