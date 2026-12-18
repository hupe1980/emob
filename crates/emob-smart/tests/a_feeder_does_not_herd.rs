//! One feeder, every car on the same spot tariff: the herd, and the same night through
//! `Feeder::admit`.
//!
//! 100 cars at 11 kW are plugged in by evening and leave at 07:00. The tariff's cheap
//! window opens at 23:00 for all of them. A 400 kVA transformer at cos φ 0.95 carries
//! 380 kW. Starting on the price signal alone puts 1,100 kW on it in one second
//! (arXiv 2611.35944 measured the same effect across Swedish low-voltage grids).
//!
//! Through `admit`, a car asks at 23:00 and, while the feeder is full, again each minute.
//! The load is piecewise constant, so checking it at every change is checking it at every
//! second of the night.

use emob_smart::feeder::{Admission, Feeder, draw};
use rust_decimal::Decimal;

const CARS: usize = 100;
const CAR_KW: i64 = 11;
/// 400 kVA at cos φ 0.95.
const RATING_KW: i64 = 380;
/// 23:00, the start of the night, in seconds.
const CHEAP: u32 = 0;
/// 07:00, eight hours later.
const LEAVES: u32 = 8 * 3600;

/// What each car needs, 8 to 29 kWh, the same every run.
fn needed_kwh(car: usize) -> Decimal {
    Decimal::from(8 + (car * 7) % 22)
}

/// One car's draw: `kw` from `begin` until `end`, in seconds.
#[derive(Debug, Clone, Copy)]
struct Draw {
    begin: u32,
    end: u32,
    kw: Decimal,
}

/// The highest load at any second, from draws that are each constant.
fn peak(draws: &[Draw]) -> Decimal {
    let mut steps: Vec<(u32, Decimal)> = draws
        .iter()
        .flat_map(|d| [(d.begin, d.kw), (d.end, -d.kw)])
        .collect();
    // At one instant, ends before begins: a car that stops as another starts is not both.
    steps.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    let mut load = Decimal::ZERO;
    let mut highest = Decimal::ZERO;
    for (_, change) in steps {
        load += change;
        highest = highest.max(load);
    }
    highest
}

/// The most cars that begin drawing in one second.
fn steepest_edge(draws: &[Draw]) -> usize {
    let mut begins: std::collections::BTreeMap<u32, usize> = std::collections::BTreeMap::new();
    for d in draws {
        *begins.entry(d.begin).or_default() += 1;
    }
    begins.values().copied().max().unwrap_or(0)
}

/// Seconds to deliver `kwh` at `kw`, rounded up.
fn seconds_for(kwh: Decimal, kw: Decimal) -> u32 {
    u32::try_from((kwh * Decimal::from(3600) / kw).ceil().mantissa()).expect("a night")
}

/// The price signal alone: every car starts at the cheap hour, at full power.
fn price_only() -> Vec<Draw> {
    (0..CARS)
        .map(|car| {
            let kw = Decimal::from(CAR_KW);
            Draw {
                begin: CHEAP,
                end: CHEAP + seconds_for(needed_kwh(car), kw),
                kw,
            }
        })
        .collect()
}

struct Night {
    draws: Vec<Draw>,
    /// Each car that could not get its energy before 07:00, with what it missed.
    shortfalls: Vec<(usize, Decimal)>,
    delivered: Decimal,
}

/// The same night through `admit`.
fn through_admit(feeder: &Feeder, seed: &str) -> Night {
    let mut draws: Vec<(usize, Draw)> = Vec::new();
    let mut waiting: Vec<usize> = (0..CARS).collect();
    let mut now = CHEAP;
    while now < LEAVES && !waiting.is_empty() {
        let mut still = Vec::new();
        for car in waiting {
            // What the feeder holds now: every admitted car until its end, its delay included.
            let holding: Decimal = draws
                .iter()
                .filter(|(_, d)| d.end > now)
                .map(|(_, d)| d.kw)
                .sum();
            let pick = draw(&[seed, feeder.id(), &car.to_string()]);
            match feeder.admit(holding, Decimal::from(CAR_KW), 3, pick) {
                Admission::Start {
                    limit_kw,
                    delay_seconds,
                } => {
                    let begin = now + delay_seconds;
                    let end = (begin + seconds_for(needed_kwh(car), limit_kw)).min(LEAVES);
                    draws.push((
                        car,
                        Draw {
                            begin,
                            end,
                            kw: limit_kw,
                        },
                    ));
                }
                Admission::Full { .. } => still.push(car),
            }
        }
        waiting = still;
        now += 60;
    }
    let mut shortfalls = Vec::new();
    let mut delivered = Decimal::ZERO;
    for car in 0..CARS {
        let got = draws
            .iter()
            .filter(|(c, _)| *c == car)
            .map(|(_, d)| d.kw * Decimal::from(d.end.saturating_sub(d.begin)) / Decimal::from(3600))
            .sum::<Decimal>()
            // Whole watt-hours, as a meter registers them: kW × s / 3600 does not terminate.
            .round_dp_with_strategy(3, rust_decimal::RoundingStrategy::ToZero)
            .min(needed_kwh(car));
        delivered += got;
        if got < needed_kwh(car) {
            shortfalls.push((car, needed_kwh(car) - got));
        }
    }
    Night {
        draws: draws.into_iter().map(|(_, d)| d).collect(),
        shortfalls,
        delivered,
    }
}

fn feeder() -> Feeder {
    Feeder::new("F1", Decimal::from(RATING_KW), 10, 600).expect("a feeder")
}

#[test]
fn the_price_signal_alone_overloads_the_transformer() {
    let herd = price_only();
    assert_eq!(peak(&herd), Decimal::from(CARS as i64 * CAR_KW));
    assert!(peak(&herd) > Decimal::from(RATING_KW));
    assert_eq!(steepest_edge(&herd), CARS);
}

#[test]
fn through_admit_the_load_stays_below_the_rating_every_second() {
    let night = through_admit(&feeder(), "2026-12-18");
    let highest = peak(&night.draws);
    assert!(
        highest <= feeder().usable_kw(),
        "{highest} kW on a feeder that may hold {} kW",
        feeder().usable_kw()
    );
    assert!(highest <= Decimal::from(RATING_KW));
    // The herd's edge is gone: no more than two cars begin in any one second.
    assert!(
        steepest_edge(&night.draws) <= 2,
        "{}",
        steepest_edge(&night.draws)
    );
    // And the starts are spread over the window, not bunched at its edge.
    let first_wave: Vec<u32> = night
        .draws
        .iter()
        .map(|d| d.begin)
        .filter(|begin| *begin < 600)
        .collect();
    assert!(first_wave.iter().any(|begin| *begin < 120));
    assert!(first_wave.iter().any(|begin| *begin > 480));
}

#[test]
fn every_kilowatt_hour_is_delivered_or_named_as_missing() {
    let night = through_admit(&feeder(), "2026-12-18");
    let needed: Decimal = (0..CARS).map(needed_kwh).sum();
    let missing: Decimal = night.shortfalls.iter().map(|(_, kwh)| *kwh).sum();
    assert_eq!(night.delivered + missing, needed);
    // The night is long enough for this feeder: nobody is left short.
    assert!(night.shortfalls.is_empty(), "{:?}", night.shortfalls);

    // Cut the feeder to 150 kW and the same cars cannot all be served by 07:00. Each one
    // that is not is named with what it missed, and the load still holds.
    let narrow = Feeder::new("F1", Decimal::from(150), 10, 600).expect("a feeder");
    let short = through_admit(&narrow, "2026-12-18");
    assert!(peak(&short.draws) <= narrow.usable_kw());
    assert!(!short.shortfalls.is_empty());
    let missing: Decimal = short.shortfalls.iter().map(|(_, kwh)| *kwh).sum();
    assert_eq!(short.delivered + missing, needed);
}

#[test]
fn the_same_seed_gives_the_same_night() {
    let a = through_admit(&feeder(), "2026-12-18");
    let b = through_admit(&feeder(), "2026-12-18");
    let begins = |n: &Night| n.draws.iter().map(|d| (d.begin, d.end)).collect::<Vec<_>>();
    assert_eq!(begins(&a), begins(&b));
    let c = through_admit(&feeder(), "2026-12-19");
    assert_ne!(begins(&a), begins(&c));
}
