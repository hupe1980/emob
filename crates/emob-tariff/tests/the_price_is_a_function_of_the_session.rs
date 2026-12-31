//! Three properties of [`rate`] over pseudo-random tariffs and sessions.
//!
//! 1. The price does not depend on how finely the session was sliced: one period per stretch,
//!    quarters and thirty-sevenths give one total.
//! 2. Every quantity is priced or named. The lines, the unpriced notes and the notes on the
//!    clock's resolution add up to the session.
//! 3. Every line reproduces its own amount, and the total is the lines plus at most one
//!    adjustment.
//!
//! Average power is not generated: a period does not say how its power varied, so a finer
//! slicing is a better measurement. [`RatingNote::PowerJudgedPerPeriod`] reports it.
//!
//! Quantities are compared to nine decimal places. `emob_core::apportion` quotes a
//! nanowatt-hour, so two slicings can differ by a few of them, which is below 10⁻¹² euro.

use emob_core::{Activity, Currency, Energy, TimeZone};
use emob_tariff::{
    Chargeable, Dimension, Period, PriceComponent, PriceLimit, Rated, RatingNote, Restrictions,
    Tariff, TariffElement, TariffKind, TaxIncluded, rate,
};
use rust_decimal::Decimal;
use time::macros::datetime;

/// How far apart two slicings of one session may state its exact total.
///
/// It is compared with the difference. Rounding both totals first would fail where they
/// straddle a half: `75.5570803125` and `75.557080312500000000000000002` round differently at
/// the ninth place.
const TOLERANCE: Decimal = Decimal::from_parts(1, 0, 0, false, 9);

/// Whether two exact totals agree to within [`TOLERANCE`].
fn agree(left: Decimal, right: Decimal) -> bool {
    (left - right).abs() <= TOLERANCE
}

/// SplitMix64: a seeded sequence, so the test can be replayed without a `rand` dependency.
struct Rng(u64);

impl Rng {
    /// SplitMix64.
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn between(&mut self, low: u64, high: u64) -> u64 {
        low + self.next() % (high - low + 1)
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.between(1, 100) <= percent
    }
}

fn dec(units: u64, scale: u32) -> Decimal {
    Decimal::new(i64::try_from(units).unwrap_or(i64::MAX), scale)
}

fn hour(rng: &mut Rng) -> time::Time {
    time::Time::from_hms(u8::try_from(rng.between(0, 23)).unwrap_or(0), 0, 0)
        .expect("a whole hour is a time")
}

/// A bound in the tariff's own (gross) basis, sometimes with the net figure too.
fn price_limit(rng: &mut Rng, gross: rust_decimal::Decimal) -> PriceLimit {
    if rng.chance(50) {
        // A plausible net figure below the gross one, so the pair does not
        // describe an impossible tariff.
        PriceLimit {
            before_taxes: Some(gross / rust_decimal::Decimal::from(2)),
            after_taxes: Some(gross),
        }
    } else {
        PriceLimit::gross(gross)
    }
}

fn tariff(rng: &mut Rng) -> Tariff {
    let mut elements: Vec<TariffElement> = Vec::new();

    if rng.chance(70) {
        elements.push(TariffElement {
            components: vec![PriceComponent::new(
                Dimension::Energy,
                dec(rng.between(10, 99), 2),
            )],
            restrictions: Restrictions {
                max_kwh: Some(dec(rng.between(1, 40), 0)),
                ..Restrictions::default()
            },
        });
    }
    if rng.chance(50) {
        elements.push(TariffElement {
            components: vec![PriceComponent::new(
                Dimension::ParkingTime,
                dec(rng.between(100, 900), 2),
            )],
            restrictions: Restrictions {
                min_duration_s: Some(rng.between(1, 60) * 60),
                ..Restrictions::default()
            },
        });
    }
    if rng.chance(50) {
        elements.push(TariffElement {
            components: vec![PriceComponent::new(
                Dimension::Energy,
                dec(rng.between(10, 99), 2),
            )],
            restrictions: Restrictions {
                start_time: Some(hour(rng)),
                end_time: Some(hour(rng)),
                ..Restrictions::default()
            },
        });
    }
    if rng.chance(40) {
        elements.push(TariffElement {
            components: vec![PriceComponent::new(
                Dimension::Time,
                dec(rng.between(100, 900), 2),
            )],
            restrictions: Restrictions {
                days_of_week: vec![time::Weekday::Saturday, time::Weekday::Sunday],
                ..Restrictions::default()
            },
        });
    }

    // A reservation element carries `TIME` and `FLAT` like an ordinary one but must price no
    // session, also in front of the unrestricted default.
    if rng.chance(35) {
        elements.push(TariffElement {
            components: vec![
                PriceComponent::new(Dimension::Time, dec(rng.between(100, 900), 2)),
                PriceComponent::new(Dimension::Flat, dec(rng.between(0, 200), 2)),
            ],
            restrictions: Restrictions {
                reservation: Some(if rng.chance(50) {
                    emob_tariff::ReservationRestriction::Reservation
                } else {
                    emob_tariff::ReservationRestriction::ReservationExpires
                }),
                ..Restrictions::default()
            },
        });
    }

    // One unrestricted default per dimension, last, as `[OCPI 2.3.0 §Tariff]` recommends.
    elements.push(TariffElement::unrestricted(vec![
        PriceComponent::new(Dimension::Energy, dec(rng.between(10, 99), 2)),
        PriceComponent::new(Dimension::Time, dec(rng.between(100, 900), 2)),
        PriceComponent::new(Dimension::ParkingTime, dec(rng.between(100, 900), 2)),
        PriceComponent::new(Dimension::Flat, dec(rng.between(0, 200), 2)),
    ]));

    Tariff {
        id: "prop".parse().expect("a valid tariff id"),
        currency: Currency::EUR,
        // Contract rather than ad-hoc: `check_afir` forbids some of these
        // shapes on a fast charger, and the arithmetic is the subject here.
        kind: TariffKind::Contract,
        time_zone: TimeZone::new("Europe/Berlin").expect("a bundled zone"),
        tax_included: TaxIncluded::Yes,
        elements,
        // Gross prices, so the tariff's own bound is the after-tax one. Half of the tariffs state
        // both figures, because both bind.
        min_price: {
            let take = rng.chance(20);
            let amount = dec(rng.between(0, 500), 2);
            take.then(|| price_limit(rng, amount))
        },
        max_price: {
            let take = rng.chance(20);
            let amount = dec(rng.between(1000, 9000), 2);
            take.then(|| price_limit(rng, amount))
        },
        valid_from: None,
        valid_until: None,
        feed_back: None,
    }
}

/// One physical session: a run of charging and idle stretches at second
/// resolution, described once and then sliced three ways.
struct Stretch {
    seconds: u64,
    energy: Decimal,
    charging: bool,
}

fn session(rng: &mut Rng) -> Vec<Stretch> {
    (0..rng.between(1, 6))
        .map(|_| {
            let charging = rng.chance(75);
            Stretch {
                seconds: rng.between(60, 5400),
                // Whole watt-hours, the resolution a meter states.
                energy: if charging {
                    dec(rng.between(0, 40_000), 3)
                } else {
                    Decimal::ZERO
                },
                charging,
            }
        })
        .collect()
}

/// The stretches as [`Chargeable`] periods, each cut into `pieces` equal slices.
///
/// The energy is divided by *cumulative difference*, so the pieces add up to the stretch
/// exactly, as in `emob_session::split`.
fn sliced(stretches: &[Stretch], start: time::OffsetDateTime, pieces: u64) -> Chargeable {
    let mut periods = Vec::new();
    let mut at = start;
    for stretch in stretches {
        // A stretch cannot be cut into more pieces than it has seconds.
        let pieces = pieces.clamp(1, stretch.seconds.max(1));
        let mut carried = Decimal::ZERO;
        for piece in 1..=pieces {
            let previous = stretch.seconds * (piece - 1) / pieces;
            let offset = stretch.seconds * piece / pieces;
            if offset <= previous {
                continue;
            }
            let cumulative =
                stretch.energy * Decimal::from(offset) / Decimal::from(stretch.seconds);
            periods.push(Period {
                start: at + time::Duration::seconds(i64::try_from(previous).expect("in range")),
                end: at + time::Duration::seconds(i64::try_from(offset).expect("in range")),
                energy: Energy::from_kwh(cumulative - carried).expect("non-negative"),
                activity: if stretch.charging {
                    Activity::Charging
                } else {
                    Activity::Parked
                },
            });
            carried = cumulative;
        }
        at += time::Duration::seconds(i64::try_from(stretch.seconds).expect("in range"));
    }
    Chargeable::new(periods).expect("the stretches are ordered and do not overlap")
}

/// What the session handed to [`rate`] did, in each dimension's base unit.
///
/// Read off the [`Chargeable`], which is the input the rating answers for. Compared to
/// [`TOLERANCE`]: the two sums group the same pieces differently, and `Decimal` rounds the last
/// of its places.
fn measured(session: &Chargeable) -> [(Dimension, Decimal); 3] {
    [
        (Dimension::Energy, session.total_energy().kwh()),
        (Dimension::Time, Decimal::from(session.charging_seconds())),
        (
            Dimension::ParkingTime,
            Decimal::from(session.parking_seconds()),
        ),
    ]
}

/// The base quantity a rating accounted for in one dimension: what it priced,
/// plus what it named as unpriced, plus what it named as unresolvable.
fn accounted_for(rated: &Rated, dimension: Dimension) -> Decimal {
    let named: Decimal = rated
        .notes
        .iter()
        .filter_map(|note| match note {
            RatingNote::Unpriced {
                dimension: d,
                base_quantity,
                ..
            } if *d == dimension => Some(*base_quantity),
            // A span the station's clock cannot resolve is dropped as a line
            // with its reason `[REA 6-A §3.1]`, and the reason carries it.
            RatingNote::DurationBelowResolution {
                dimension: d,
                measured_seconds,
                ..
            } if *d == dimension => Some(*measured_seconds),
            _ => None,
        })
        .sum();
    rated.base_quantity_for(dimension) + named
}

/// The instant the generated sessions are drawn around: a Saturday evening in the German
/// winter.
const ANCHOR: time::OffsetDateTime = datetime!(2026-01-03 21:30 +1);

/// A start instant for one case, drawn across the whole week and the whole clock.
///
/// A session runs at most about nine hours. With a fixed start the weekend restriction and most
/// time-of-day restrictions would never change inside one.
fn start_at(rng: &mut Rng) -> time::OffsetDateTime {
    let day = i64::try_from(rng.between(0, 6)).expect("in range");
    let minute = i64::try_from(rng.between(0, 24 * 60 - 1)).expect("in range");
    ANCHOR.replace_time(time::Time::MIDNIGHT)
        + time::Duration::days(day)
        + time::Duration::minutes(minute)
}

#[test]
fn the_total_does_not_depend_on_how_finely_the_session_was_sliced() {
    let mut rng = Rng(0x5EED_1234_ABCD_0001);

    // Counted, so that the sessions keep starting on several weekdays and the weekend restriction
    // is exercised.
    let mut weekdays_started_on: Vec<time::Weekday> = Vec::new();
    let mut crossed_the_weekend_edge = 0usize;
    let mut crossed_a_midnight = 0usize;

    for case in 0..2000 {
        let t = tariff(&mut rng);
        let stretches = session(&mut rng);
        let start = start_at(&mut rng);

        let coarse = rate(&t, &sliced(&stretches, start, 1)).exact_total();
        let quarterly = rate(&t, &sliced(&stretches, start, 4)).exact_total();
        let fine = rate(&t, &sliced(&stretches, start, 37)).exact_total();

        for other in [quarterly, fine] {
            assert!(
                agree(coarse.amount(), other.amount()),
                "case {case}: one session, two slicings, two prices ({coarse} vs {other})"
            );
        }

        let seconds: u64 = stretches.iter().map(|s| s.seconds).sum();
        let end = start + time::Duration::seconds(i64::try_from(seconds).expect("in range"));
        if !weekdays_started_on.contains(&start.weekday()) {
            weekdays_started_on.push(start.weekday());
        }
        if start.date() != end.date() {
            crossed_a_midnight += 1;
            let weekend = |d: time::OffsetDateTime| {
                matches!(d.weekday(), time::Weekday::Saturday | time::Weekday::Sunday)
            };
            if weekend(start) != weekend(end) {
                crossed_the_weekend_edge += 1;
            }
        }
    }

    assert_eq!(
        weekdays_started_on.len(),
        7,
        "the generator started sessions on {} of the seven weekdays",
        weekdays_started_on.len()
    );
    assert!(
        crossed_a_midnight > 100,
        "only {crossed_a_midnight} of 2000 sessions crossed a local midnight, so the cut D139 \
         added was placed on almost nothing"
    );
    assert!(
        crossed_the_weekend_edge > 25,
        "only {crossed_the_weekend_edge} sessions crossed **into or out of** the weekend, which \
         is the only arrangement in which the weekday restriction changes its answer mid-session \
         — the shape a fixed Saturday start made unreachable (D285)"
    );
}

#[test]
fn a_tier_boundary_inside_a_period_too_short_to_hold_it_still_tiers() {
    // A 350 kW charge delivers 0.1 kWh a second, so a two-second slice can carry the fourth
    // kilowatt-hour of "the first 4 kWh at 0.30, the rest at 0.42". The cut must be made although
    // no whole second names the instant.
    let t = Tariff {
        id: "tiered".parse().unwrap(),
        currency: Currency::EUR,
        kind: TariffKind::Contract,
        time_zone: TimeZone::new("Europe/Berlin").unwrap(),
        tax_included: TaxIncluded::Yes,
        elements: vec![
            TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec(30, 2))],
                restrictions: Restrictions {
                    max_kwh: Some(Decimal::from(4)),
                    ..Restrictions::default()
                },
            },
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec(42, 2))]),
        ],
        min_price: None,
        max_price: None,
        valid_from: None,
        valid_until: None,
        feed_back: None,
    };

    let kwh = |s: &str| Energy::from_kwh(s.parse::<Decimal>().unwrap()).unwrap();
    let at = |s: u64| ANCHOR + time::Duration::seconds(i64::try_from(s).unwrap());

    // Ten kilowatt-hours in a hundred seconds, as one period and as fifty
    // two-second slices of 0.2 kWh each. Four at 0.30 and six at 0.42 = 3.72.
    let one = Chargeable::new(vec![Period::charging(at(0), at(100), kwh("10.0"))]).unwrap();
    let fifty = Chargeable::new(
        (0..50)
            .map(|i| Period::charging(at(i * 2), at(i * 2 + 2), kwh("0.2")))
            .collect(),
    )
    .unwrap();

    assert_eq!(rate(&t, &one).exact_total().amount(), dec(372, 2));
    assert_eq!(
        rate(&t, &fifty).exact_total().amount(),
        dec(372, 2),
        "the fourth kilowatt-hour falls inside a two-second slice, and the tier still tiers"
    );
    // The boundary is exact: four kilowatt-hours at the first price.
    let fine = rate(&t, &fifty);
    assert_eq!(fine.lines.len(), 2, "{:?}", fine.lines);
    assert_eq!(fine.lines[0].base_quantity, Decimal::from(4));

    // A hundred one-second periods have no second inside them. The cut then opens a slice without
    // a duration and stays exact in kilowatt-hours.
    let hundred = Chargeable::new(
        (0..100)
            .map(|i| Period::charging(at(i), at(i + 1), kwh("0.1")))
            .collect(),
    )
    .unwrap();
    let second_by_second = rate(&t, &hundred);
    assert_eq!(second_by_second.exact_total().amount(), dec(372, 2));
    assert_eq!(
        second_by_second.base_quantity_for(Dimension::Energy),
        Decimal::from(10),
        "and the cut divides the session rather than changing it"
    );
}

#[test]
fn every_quantity_is_either_priced_or_named() {
    let mut rng = Rng(0x5EED_1234_ABCD_0002);

    for case in 0..2000 {
        let t = tariff(&mut rng);
        let chargeable = sliced(&session(&mut rng), start_at(&mut rng), 3);
        let rated = rate(&t, &chargeable);
        let priced = t.dimensions();

        for (dimension, actual) in measured(&chargeable) {
            // A dimension no element carries has "no costs for that Tariff Dimension"
            // `[OCPI 2.3.0 §Tariff]`, so the session cannot be short of it.
            if !priced.contains(&dimension) {
                continue;
            }
            let accounted = accounted_for(&rated, dimension);
            assert!(
                agree(accounted, actual),
                "case {case}: {dimension} was neither charged for nor named ({accounted} \
                 accounted for, {actual} measured)"
            );
        }
    }
}

#[test]
fn every_line_reproduces_its_own_amount() {
    let mut rng = Rng(0x5EED_1234_ABCD_0003);

    for case in 0..2000 {
        let t = tariff(&mut rng);
        let rated = rate(&t, &sliced(&session(&mut rng), start_at(&mut rng), 5));
        assert!(
            rated.lines_reconcile(),
            "case {case}: a line does not explain its own amount: {:?}",
            rated.lines
        );
        // Every term of the total is a line or the one adjustment.
        let lines: Decimal = rated.lines.iter().map(|l| l.amount).sum();
        assert_eq!(
            rated.exact_total().amount(),
            lines + rated.adjustment.map_or(Decimal::ZERO, |a| a.amount),
            "case {case}"
        );
    }
}
