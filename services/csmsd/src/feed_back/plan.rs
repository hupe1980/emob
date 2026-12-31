//! When a car is asked to feed back, and when not.
//!
//! emob plans nothing itself. Somebody states windows and a power: the staff at
//! the desk, or the site's own energy management system with its token. This
//! module carries them out within what the driver, the car and the grid allow.
//!
//! # The limits, all of them
//!
//! - The car says it can feed back, how fast, and what its driver still needs
//!   before leaving `[OCPP 2.1 NotifyEVChargingNeeds]`. A window ends early
//!   enough to draw that again.
//! - The plan's own lowest state of charge. A car that does not say its state
//!   of charge is not asked.
//! - A § 14a limit is the station's own maximum and stays in force: an order
//!   here is a transaction profile below it ([`emob_ocpp::feed_back`]).
//!
//! # Ten minutes at a time
//!
//! An order lasts [`LEASE`] and is renewed while everything above still holds.
//! When this daemon, the link or the car's reports stop, so does the discharge.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use emob_core::Direction;
use emob_ocpp::feed_back::{Car, discharge_request, release_request};
use emob_service::Actor;
use emob_service::journal::Journal;
use ocpp_kit::csms::events::DomainEvent;
use ocpp_kit::v2_1;
use rust_decimal::Decimal;
use rust_decimal::prelude::ToPrimitive as _;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{Entry, Unrecorded};
use crate::display::{TIMEOUT, wire};
use crate::journal::{Event, Key};
use crate::{Csmsd, lock};

/// How long one order lasts.
pub const LEASE: time::Duration = time::Duration::minutes(10);
/// How long a reported state of charge counts.
const FRESH: time::Duration = time::Duration::minutes(20);
/// How often the orders are looked at when nothing happens.
const TICK: Duration = Duration::from_secs(30);
/// The most windows of one plan: a week of six a day, and some.
const WINDOWS: usize = 48;
/// The lowest state of charge a plan may ask for, in percent.
const LOWEST_SOC: u8 = 10;

/// One window of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    /// From when.
    #[serde(with = "time::serde::rfc3339")]
    pub from: OffsetDateTime,
    /// Until when.
    #[serde(with = "time::serde::rfc3339")]
    pub until: OffsetDateTime,
    /// What each car feeds back, in kW.
    pub kw: Decimal,
    /// One station of the site; every one when it is not given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station: Option<String>,
}

/// A site's plan as it is set. No windows takes the last one back.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Order {
    /// The windows.
    pub windows: Vec<Window>,
    /// No car is asked at or below this state of charge, in percent.
    pub min_soc: u8,
}

/// A site's plan as it stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    /// The windows, in time order.
    pub windows: Vec<Window>,
    /// The lowest state of charge, in percent.
    pub min_soc: u8,
    /// Who set it.
    pub by: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    pub at: OffsetDateTime,
}

/// Why a plan was refused; the desk words each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refused {
    /// The part that is wrong: `windows[2].kw`, `min_soc`.
    pub field: String,
    /// Why.
    pub why: Why,
}

/// What is wrong with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Why {
    /// More windows than a plan holds.
    TooMany,
    /// It ends before it begins, or has ended.
    Period,
    /// Not a power the station can carry.
    Power,
    /// Two windows of one station overlap.
    Overlap,
    /// Not a station of this site.
    Station,
    /// Not between 10 and 100 percent.
    MinSoc,
    /// No such site.
    Unknown,
    /// The journal took no fact.
    Journal,
}

impl From<Unrecorded> for Refused {
    fn from(_: Unrecorded) -> Self {
        Self {
            field: String::new(),
            why: Why::Journal,
        }
    }
}

/// Why a car is not feeding back now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "why", rename_all = "snake_case")]
pub enum Held {
    /// No window is open.
    NoWindow,
    /// The car has not said what it can do.
    CarUnknown,
    /// The car only charges.
    ChargesOnly,
    /// The car does not say its state of charge, or has not for a while.
    SocUnknown,
    /// The car is at the plan's lowest state of charge.
    SocReached {
        /// Its state of charge, in percent.
        soc: u8,
    },
    /// The driver leaves too soon to draw again what they need.
    Departure {
        /// When they leave.
        #[serde(with = "time::serde::rfc3339")]
        at: OffsetDateTime,
    },
    /// The station did not take the order.
    Station,
}

/// An order that is out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Out {
    /// The power, in kW.
    pub kw: Decimal,
    /// When it ends unless renewed.
    pub until: OffsetDateTime,
    /// The energy the orders of this transaction asked for so far, in kWh.
    asked_kwh: Decimal,
    /// When this one was sent.
    since: OffsetDateTime,
}

/// What a car may be asked for now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Allowed {
    kw: Decimal,
    until: OffsetDateTime,
}

/// What an order is decided on.
struct Moment<'a> {
    station: &'a str,
    /// The most the point carries either way, in kW.
    rated_kw: Decimal,
    /// What it may draw afterwards: the § 14a limit where there is one.
    recharge_kw: Decimal,
    car: Option<&'a Car>,
    soc: Option<(u8, OffsetDateTime)>,
    /// What the car drew and fed back since it said what it needs, in kWh.
    drawn_kwh: Decimal,
    fed_kwh: Decimal,
    now: OffsetDateTime,
}

fn hours(span: time::Duration) -> Decimal {
    Decimal::from(span.whole_seconds()) / Decimal::from(3600)
}

/// The order `plan` and the limits allow now.
fn decide(plan: &Plan, moment: &Moment<'_>) -> Result<Allowed, Held> {
    let now = moment.now;
    let window = plan
        .windows
        .iter()
        .find(|window| {
            window.from <= now
                && now < window.until
                && window
                    .station
                    .as_ref()
                    .is_none_or(|station| station == moment.station)
        })
        .ok_or(Held::NoWindow)?;
    let car = moment.car.ok_or(Held::CarUnknown)?;
    if !car.bidirectional {
        return Err(Held::ChargesOnly);
    }
    let soc = moment
        .soc
        .filter(|(_, at)| now - *at <= FRESH)
        .map(|(soc, _)| soc)
        .ok_or(Held::SocUnknown)?;
    if soc <= plan.min_soc {
        return Err(Held::SocReached { soc });
    }
    let kw = [Some(moment.rated_kw), car.feeds_kw]
        .into_iter()
        .flatten()
        .fold(window.kw, Decimal::min);
    let mut until = window.until.min(now + LEASE);
    if let Some(departure) = car.departure {
        let at = Held::Departure { at: departure };
        // What must be drawn again before leaving: what the driver still
        // needed, and everything fed back since.
        let owed = (car.wants_kwh.unwrap_or_default() - moment.drawn_kwh + moment.fed_kwh)
            .max(Decimal::ZERO);
        let draws = car
            .draws_kw
            .unwrap_or(moment.recharge_kw)
            .min(moment.recharge_kw);
        // Feeding back t hours costs kw * t more and leaves t hours less.
        let spare = draws * hours(departure - now) - owed;
        let most = spare / (kw + draws).max(Decimal::new(1, 3));
        let seconds = (most * Decimal::from(3600)).to_i64().unwrap_or_default();
        if seconds < 60 {
            return Err(at);
        }
        until = until.min(now.saturating_add(time::Duration::seconds(seconds)));
    }
    Ok(Allowed { kw, until })
}

/// Check a plan against its site and the clock.
fn checked(
    order: Order,
    site: &emob_service::estate::FeedBackSite,
    rated: &BTreeMap<String, Decimal>,
    (by, now): (&Actor, OffsetDateTime),
) -> Result<Plan, Refused> {
    let refuse = |field: String, why| Err(Refused { field, why });
    if order.windows.len() > WINDOWS {
        return refuse("windows".to_owned(), Why::TooMany);
    }
    if !(LOWEST_SOC..=100).contains(&order.min_soc) {
        return refuse("min_soc".to_owned(), Why::MinSoc);
    }
    for (index, window) in order.windows.iter().enumerate() {
        let at = |field: &str| format!("windows[{index}].{field}");
        if window.until <= window.from || window.until <= now {
            return refuse(at("until"), Why::Period);
        }
        if let Some(station) = &window.station
            && !site.holds(station)
        {
            return refuse(at("station"), Why::Station);
        }
        let most = match &window.station {
            Some(station) => rated.get(station).copied(),
            None => rated.values().copied().max(),
        };
        if window.kw <= Decimal::ZERO || most.is_none_or(|most| window.kw > most) {
            return refuse(at("kw"), Why::Power);
        }
        let overlaps = order.windows[..index].iter().any(|other| {
            window.from < other.until
                && other.from < window.until
                && (window.station.is_none()
                    || other.station.is_none()
                    || window.station == other.station)
        });
        if overlaps {
            return refuse(at("from"), Why::Overlap);
        }
    }
    let mut windows = order.windows;
    windows.sort_by_key(|window| window.from);
    Ok(Plan {
        windows,
        min_soc: order.min_soc,
        by: by.to_string(),
        at: now,
    })
}

impl<J: Journal> Csmsd<J> {
    /// Set a site's plan; it holds from the next order on.
    ///
    /// # Errors
    ///
    /// [`Refused`] naming the part that does not fit the site.
    pub fn plan_feed_back(&self, by: &Actor, id: &str, order: Order) -> Result<(), Refused> {
        let now = self.now();
        self.feed_back_entry::<_, Refused>(by, |state| {
            let site = self.feed_back.get(id).ok_or_else(|| Refused {
                field: "site".to_owned(),
                why: Why::Unknown,
            })?;
            let rated = site
                .points
                .iter()
                .filter_map(|(identity, _)| {
                    let station = state.registry.get(identity)?;
                    Some((identity.clone(), station.rated_power_kw))
                })
                .collect();
            let plan = checked(order, site, &rated, (by, now))?;
            let site = id.to_owned();
            Ok((Entry::Planned { site, plan }, ()))
        })?;
        self.feed_back.changed.notify_one();
        Ok(())
    }

    /// Keep what a car said about itself, when it stands at a feed-back point.
    pub(crate) fn car_needs(
        &self,
        by: &Actor,
        identity: &str,
        needs: &v2_1::ChargingNeeds,
    ) -> Result<(), ocpp_kit::rpc::CallError> {
        if self.feed_back.at(identity).is_none() {
            return Ok(());
        }
        let Some(key) = self.with_state(|state| {
            state
                .open_at(identity)
                .find(|(_, open)| open.superseded.is_none())
                .map(|(key, _)| key.clone())
        }) else {
            return Ok(());
        };
        let car = emob_ocpp::feed_back::car(needs);
        if let Some(soc) = car.soc {
            lock(&self.feed_back.soc).insert(key.clone(), (soc, self.now()));
        }
        self.record(
            by,
            Event::FeedBack {
                entry: Box::new(Entry::Car {
                    station: key.0,
                    transaction: key.1,
                    car,
                }),
            },
        )?;
        self.feed_back.changed.notify_one();
        Ok(())
    }

    /// Hear the state of charge a transaction reports.
    pub(crate) fn hear_soc(&self, identity: &str, transaction: &str, event: &DomainEvent) {
        if self.feed_back.at(identity).is_none() {
            return;
        }
        let DomainEvent::Transaction(report) = event else {
            return;
        };
        let soc = report
            .measurements
            .iter()
            .filter(|sample| sample.measurand == "SoC")
            .max_by_key(|sample| sample.timestamp)
            .and_then(|sample| {
                let percent = sample.value.to_string().parse::<Decimal>().ok()?;
                percent.floor().to_u8()
            });
        if let Some(soc) = soc {
            let key = (identity.to_owned(), transaction.to_owned());
            lock(&self.feed_back.soc).insert(key, (soc, self.now()));
            self.feed_back.changed.notify_one();
        }
    }

    /// Give, renew and take back the orders, for as long as it runs.
    pub async fn steer_feed_back(self: Arc<Self>) {
        if self.feed_back.sites.is_empty() {
            return;
        }
        loop {
            self.steer_once().await;
            tokio::select! {
                () = self.feed_back.changed.notified() => {}
                () = tokio::time::sleep(TICK) => {}
            }
        }
    }

    /// One look at every open transaction of the sites.
    pub async fn steer_once(self: &Arc<Self>) {
        let now = self.now();
        let mut open: Vec<(Key, Result<Allowed, Held>)> = Vec::new();
        for site in self.feed_back.all() {
            for (identity, _) in &site.points {
                open.extend(self.judged(&site.spec.id, identity, now));
            }
        }
        // A transaction that ended took its orders with it.
        lock(&self.feed_back.orders).retain(|key, _| open.iter().any(|(other, _)| other == key));
        lock(&self.feed_back.held).retain(|key, _| open.iter().any(|(other, _)| other == key));
        lock(&self.feed_back.soc).retain(|key, _| open.iter().any(|(other, _)| other == key));
        let mut work = tokio::task::JoinSet::new();
        for (key, judged) in open {
            let csmsd = Arc::clone(self);
            work.spawn(async move { csmsd.follow_order(key, judged, now).await });
        }
        while work.join_next().await.is_some() {}
    }

    fn judged(
        &self,
        site: &str,
        identity: &str,
        now: OffsetDateTime,
    ) -> Option<(Key, Result<Allowed, Held>)> {
        let asked = |key: &Key| {
            lock(&self.feed_back.orders)
                .get(key)
                .map_or(Decimal::ZERO, |out| out.asked(now))
        };
        let soc = |key: &Key| lock(&self.feed_back.soc).get(key).copied();
        self.with_state(|state| {
            let (key, open) = state
                .open_at(identity)
                .find(|(_, open)| open.superseded.is_none())?;
            let Some(plan) = state.feed_back.plans.get(site) else {
                return Some((key.clone(), Err(Held::NoWindow)));
            };
            let rated_kw = state.registry.get(identity)?.rated_power_kw;
            let signed = |direction| {
                open.transaction
                    .energy_so_far(direction)
                    .map_or(Decimal::ZERO, emob_core::Energy::kwh)
            };
            let judged = decide(
                plan,
                &Moment {
                    station: identity,
                    rated_kw,
                    recharge_kw: state
                        .standing
                        .get(identity)
                        .copied()
                        .unwrap_or(rated_kw)
                        .min(rated_kw),
                    car: state.feed_back.cars.get(key),
                    soc: soc(key),
                    drawn_kwh: signed(Direction::Import),
                    // The meter signs late; what was asked for counts at once.
                    fed_kwh: signed(Direction::Export).max(asked(key)),
                    now,
                },
            );
            Some((key.clone(), judged))
        })
    }

    async fn follow_order(&self, key: Key, judged: Result<Allowed, Held>, now: OffsetDateTime) {
        let out = lock(&self.feed_back.orders).get(&key).copied();
        let running = out.filter(|out| out.until > now);
        match judged {
            Ok(allowed) => {
                // Renewed at half its time; sooner only where it must be less.
                let stands = running.is_some_and(|out| {
                    out.kw == allowed.kw
                        && out.until <= allowed.until
                        && (out.until == allowed.until || out.until - now > LEASE / 2)
                });
                if stands {
                    return;
                }
                let seconds = u32::try_from((allowed.until - now).whole_seconds()).unwrap_or(0);
                let taken = match discharge_request(1, &key.1, allowed.kw, now, seconds) {
                    Some(request) => {
                        self.ask(&key.0, request, |answer| wire(&answer.status))
                            .await
                    }
                    None => false,
                };
                if taken {
                    lock(&self.feed_back.held).remove(&key);
                    lock(&self.feed_back.orders).insert(
                        key,
                        Out {
                            kw: allowed.kw,
                            until: allowed.until,
                            asked_kwh: out.map_or(Decimal::ZERO, |out| out.asked(now)),
                            since: now,
                        },
                    );
                } else {
                    lock(&self.feed_back.held).insert(key, Held::Station);
                }
            }
            Err(held) => {
                lock(&self.feed_back.held).insert(key.clone(), held);
                if let Some(out) = running
                    && self
                        .ask(&key.0, release_request(), |answer| wire(&answer.status))
                        .await
                {
                    lock(&self.feed_back.orders).insert(
                        key,
                        Out {
                            until: now,
                            asked_kwh: out.asked(now),
                            since: now,
                            ..out
                        },
                    );
                }
            }
        }
    }

    /// Ask a station, and whether it said `Accepted`.
    async fn ask<R: ocpp_kit::message::Request + ocpp_kit::message::Confirmed>(
        &self,
        identity: &str,
        request: R,
        status: impl FnOnce(&R::Response) -> String,
    ) -> bool {
        let Ok((_, target, handle)) = self.connected(identity) else {
            return false;
        };
        match tokio::time::timeout(TIMEOUT, handle.call(&target, request)).await {
            Ok(Ok(answer)) => {
                let said = status(&answer);
                if said != "Accepted" {
                    tracing::warn!(station = identity, %said, "an order to feed back was not taken");
                }
                said == "Accepted"
            }
            _ => false,
        }
    }
}

impl Out {
    /// The energy asked for until `now`, in kWh.
    fn asked(&self, now: OffsetDateTime) -> Decimal {
        let ran = now.min(self.until) - self.since;
        self.asked_kwh + self.kw * hours(ran.max(time::Duration::ZERO))
    }
}

#[cfg(test)]
mod tests {
    use time::macros::datetime;

    use super::*;

    const NOW: OffsetDateTime = datetime!(2026-11-20 17:00 UTC);

    fn d(text: &str) -> Decimal {
        text.parse().unwrap()
    }

    fn plan() -> Plan {
        Plan {
            windows: vec![Window {
                from: NOW - time::Duration::HOUR,
                until: NOW + time::Duration::hours(3),
                kw: d("10"),
                station: None,
            }],
            min_soc: 40,
            by: "timer".to_owned(),
            at: NOW,
        }
    }

    fn car() -> Car {
        Car {
            bidirectional: true,
            departure: None,
            wants_kwh: None,
            draws_kw: Some(d("11")),
            feeds_kw: Some(d("5")),
            soc: None,
        }
    }

    fn moment(car: &Car) -> Moment<'_> {
        Moment {
            station: "V1",
            rated_kw: d("11"),
            recharge_kw: d("11"),
            car: Some(car),
            soc: Some((80, NOW)),
            drawn_kwh: Decimal::ZERO,
            fed_kwh: Decimal::ZERO,
            now: NOW,
        }
    }

    #[test]
    fn an_order_is_the_least_of_window_car_and_point_and_lasts_ten_minutes() {
        let car = car();
        let allowed = decide(&plan(), &moment(&car)).unwrap();
        assert_eq!(allowed.kw, d("5"));
        assert_eq!(allowed.until, NOW + LEASE);
        let strong = Car {
            feeds_kw: None,
            ..car
        };
        let point = Moment {
            rated_kw: d("3.7"),
            ..moment(&strong)
        };
        assert_eq!(decide(&plan(), &point).unwrap().kw, d("3.7"));
    }

    #[test]
    fn nobody_asked_means_no_discharge() {
        let car = car();
        let late = Moment {
            now: NOW + time::Duration::hours(3),
            ..moment(&car)
        };
        assert_eq!(decide(&plan(), &late), Err(Held::NoWindow));
        let mut other = plan();
        other.windows[0].station = Some("V2".to_owned());
        assert_eq!(decide(&other, &moment(&car)), Err(Held::NoWindow));
    }

    #[test]
    fn sr_522_the_drivers_limits_are_kept() {
        let car = car();
        let held = |moment: Moment<'_>| decide(&plan(), &moment).unwrap_err();
        assert_eq!(
            held(Moment {
                car: None,
                ..moment(&car)
            }),
            Held::CarUnknown
        );
        let one_way = Car {
            bidirectional: false,
            ..car.clone()
        };
        assert_eq!(held(moment(&one_way)), Held::ChargesOnly);
        assert_eq!(
            held(Moment {
                soc: None,
                ..moment(&car)
            }),
            Held::SocUnknown
        );
        let old = Some((80, NOW - time::Duration::minutes(21)));
        assert_eq!(
            held(Moment {
                soc: old,
                ..moment(&car)
            }),
            Held::SocUnknown
        );
        assert_eq!(
            held(Moment {
                soc: Some((40, NOW)),
                ..moment(&car)
            }),
            Held::SocReached { soc: 40 }
        );

        // Leaves in two hours and needs 11 kWh, one of them: the other hour is
        // shared between feeding back and drawing it again.
        let leaving = Car {
            departure: Some(NOW + time::Duration::hours(2)),
            wants_kwh: Some(d("11")),
            ..car.clone()
        };
        let mut long = plan();
        long.windows[0].until = NOW + time::Duration::hours(3);
        assert!(decide(&long, &moment(&leaving)).is_ok());
        // Everything it can still draw is needed.
        let short = Moment {
            fed_kwh: d("11"),
            ..moment(&leaving)
        };
        assert!(matches!(decide(&long, &short), Err(Held::Departure { .. })));
        // A § 14a limit makes drawing it again slower, so it ends earlier.
        let limited = Moment {
            recharge_kw: d("4.2"),
            ..moment(&leaving)
        };
        assert!(matches!(
            decide(&long, &limited),
            Err(Held::Departure { .. })
        ));
    }

    // 074-feed-back-charging/FR-009
    #[test]
    fn a_window_ends_early_enough_to_draw_again_what_the_driver_needs() {
        // One hour left, 9 kWh needed at 11 kW: 2 kWh to spare, shared between
        // 5 kW out and 11 kW lost, is 7.5 minutes.
        let leaving = Car {
            departure: Some(NOW + time::Duration::HOUR),
            wants_kwh: Some(d("9")),
            ..car()
        };
        let allowed = decide(&plan(), &moment(&leaving)).unwrap();
        assert_eq!(allowed.until, NOW + time::Duration::seconds(450));
        let fed = allowed.kw * hours(allowed.until - NOW);
        let left = d("11") * hours(NOW + time::Duration::HOUR - allowed.until);
        assert!(left >= d("9") + fed, "{left} covers 9 and {fed}");
    }

    fn site() -> emob_service::estate::FeedBackSite {
        emob_service::estate::FeedBackSite {
            spec: emob_service::estate::from_str(
                "id = \"depot\"\nname = \"Depot\"\nstations = [\"V1\", \"V2\"]",
            )
            .unwrap(),
            points: ["V1", "V2"]
                .map(|id| (id.to_owned(), format!("DE*ABC*E{id}").parse().unwrap()))
                .into(),
            location: "d".to_owned(),
        }
    }

    // 074-feed-back-charging/FR-007
    #[test]
    fn a_plan_that_does_not_fit_its_site_is_refused_by_name() {
        let rated: BTreeMap<String, Decimal> =
            [("V1".to_owned(), d("11")), ("V2".to_owned(), d("22"))].into();
        let window = |from: i64, until: i64, kw: &str, station: Option<&str>| Window {
            from: NOW + time::Duration::hours(from),
            until: NOW + time::Duration::hours(until),
            kw: d(kw),
            station: station.map(str::to_owned),
        };
        let judge = |windows: Vec<Window>, min_soc| {
            checked(
                Order { windows, min_soc },
                &site(),
                &rated,
                (&Actor::Timer, NOW),
            )
        };
        let plan = judge(
            vec![
                window(4, 5, "20", Some("V2")),
                window(1, 2, "11", Some("V1")),
            ],
            30,
        )
        .unwrap();
        assert!(plan.windows[0].from < plan.windows[1].from, "in time order");
        for (windows, min_soc, field, why) in [
            (
                vec![window(2, 1, "5", None)],
                30,
                "windows[0].until",
                Why::Period,
            ),
            (
                vec![window(-2, -1, "5", None)],
                30,
                "windows[0].until",
                Why::Period,
            ),
            (
                vec![window(1, 2, "0", None)],
                30,
                "windows[0].kw",
                Why::Power,
            ),
            (
                vec![window(1, 2, "12", Some("V1"))],
                30,
                "windows[0].kw",
                Why::Power,
            ),
            (
                vec![window(1, 2, "5", Some("V9"))],
                30,
                "windows[0].station",
                Why::Station,
            ),
            (
                vec![window(1, 3, "5", None), window(2, 4, "5", Some("V1"))],
                30,
                "windows[1].from",
                Why::Overlap,
            ),
            (vec![window(1, 2, "5", None)], 5, "min_soc", Why::MinSoc),
            (
                vec![window(1, 2, "5", None); 49],
                30,
                "windows",
                Why::TooMany,
            ),
        ] {
            let refused = judge(windows, min_soc).unwrap_err();
            assert_eq!((refused.field.as_str(), refused.why), (field, why));
        }
    }
}
