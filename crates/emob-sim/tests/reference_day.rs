//! 100 virtual stations charge, and the ledger reconciles to the watt-second.
//!
//! Every session is signed with a real key and passes the real verifier, split,
//! rating engine and ledger; only the hardware is simulated.

use emob_core::Energy;
use emob_sim::{Fault, FaultPlan, Rate, ReferenceDay};

/// A watt-second as a fraction of a kilowatt-hour: 1 / 3 600 000. The
/// arithmetic is exact, so the residual is zero and not merely below it.
fn one_watt_second() -> rust_decimal::Decimal {
    rust_decimal::Decimal::ONE / rust_decimal::Decimal::from(3_600_000)
}

#[test]
fn a_hundred_stations_charge_and_the_ledger_reconciles() {
    let day = ReferenceDay::builder()
        .stations(100)
        .sessions_per_station(4)
        .faults(FaultPlan::everything(Rate::one_in(9)))
        .build();

    assert_eq!(day.stations(), 100);
    assert_eq!(day.planned_sessions(), 400);

    let outcome = day.run();
    println!("{}", outcome.summary());

    // Every kilowatt-hour a meter moved was settled or refused with a reason.
    assert!(outcome.reconciles(), "{}", outcome.summary());
    let residual = (outcome.billed().kwh() + outcome.unbilled().kwh()) - outcome.metered.kwh();
    assert!(
        residual.abs() < one_watt_second(),
        "residual {residual} kWh is not below a watt-second"
    );
    assert_eq!(
        residual,
        rust_decimal::Decimal::ZERO,
        "…and is in fact zero"
    );

    assert_eq!(outcome.attempted, 400);
    assert!(outcome.every_session_is_accounted_for());
    assert!(outcome.every_refusal_has_a_reason());

    assert!(outcome.every_record_conserves());
    let ledger_energy: Energy = outcome.ledger.iter().map(|c| c.total_energy).sum();
    assert_eq!(ledger_energy, outcome.billed());
    assert_eq!(outcome.ledger.len(), outcome.settled.len());

    // Both outcomes occur.
    assert!(!outcome.settled.is_empty(), "nothing settled");
    assert!(!outcome.refused.is_empty(), "nothing was refused");
}

#[test]
fn every_fault_in_the_catalogue_is_actually_exercised() {
    // Each fault of the catalogue has to reach a refusal.
    let outcome = ReferenceDay::builder()
        .stations(60)
        .sessions_per_station(4)
        .faults(FaultPlan::everything(Rate::one_in(4)))
        .build()
        .run();

    for (fault, seen) in outcome.faults_seen() {
        // `UnsynchronisedClock` leaves the energy billable, so it refuses only
        // where the tariff prices a duration.
        assert!(
            seen > 0,
            "{fault} was never exercised: {}",
            outcome.summary()
        );
    }

    // The energy-only posts bill through the clock fault.
    let clock_refusals = outcome
        .refused
        .iter()
        .filter(|r| r.faults == vec![Fault::UnsynchronisedClock])
        .count();
    assert!(
        clock_refusals < outcome.refused.len(),
        "an unsynchronised clock must not be the only reason anything is refused"
    );

    // It does refuse alone where the post prices occupancy and the wait before
    // the charge is long enough for the clock to resolve: the fee would rest on
    // a duration the signed records do not vouch for.
    assert!(
        clock_refusals > 0,
        "the clock fault never stood alone: {}",
        outcome.summary()
    );
    for refusal in outcome
        .refused
        .iter()
        .filter(|r| r.faults == vec![Fault::UnsynchronisedClock])
    {
        assert!(
            refusal.reasons.iter().any(|r| r.contains("duration")),
            "{:?}",
            refusal.reasons
        );
    }
}

#[test]
fn a_tariff_a_post_may_not_offer_is_refused_before_it_prices_anything() {
    // The energy is measured and every signature holds, but `[AFIR Art. 5(4)]`
    // forbids this tariff at a 150 kW charger.
    let outcome = ReferenceDay::builder()
        .seed(0xAF14)
        .stations(40)
        .sessions_per_station(3)
        .faults(FaultPlan::none().with(Fault::UnlawfulTariff, Rate::ALWAYS))
        .build()
        .run();

    // The other half are 22 kW posts, where the same tariff is lawful.
    assert_eq!(outcome.refused.len() * 2, outcome.attempted as usize);
    assert!(!outcome.settled.is_empty(), "the AC posts bill straight on");
    assert!(outcome.reconciles(), "{}", outcome.summary());

    for refusal in &outcome.refused {
        assert!(
            refusal.reasons.iter().any(|r| r.contains("price per kWh")),
            "a refusal has to name the rule: {:?}",
            refusal.reasons
        );
    }
}

#[test]
fn every_settled_kilowatt_hour_came_through_the_ocpp_seam_and_was_signed() {
    // Every reading behind a settled record is signed, and its total is the
    // difference of two of them: the sessions are assembled from OCPP events,
    // whose type here has no numeric meter value.
    let outcome = ReferenceDay::builder()
        .stations(40)
        .sessions_per_station(3)
        .faults(FaultPlan::everything(Rate::one_in(5)))
        .build()
        .run();

    assert!(!outcome.settled.is_empty());
    for cdr in &outcome.settled {
        let evidence = cdr
            .evidence
            .as_ref()
            .expect("every settled record carries its evidence");
        assert!(
            evidence.energy_billable,
            "{}: a settled record whose own evidence refuses its energy",
            cdr.key
        );
        assert!(
            !evidence.payload_digests.is_empty(),
            "{}: a settled record with no signed payload behind it",
            cdr.key
        );
        assert!(cdr.conserves());
    }
    assert!(outcome.reconciles(), "{}", outcome.summary());
}

#[test]
fn a_clock_aligned_reading_still_measures_its_slot_after_the_seam() {
    // Only the protocol says that a reading is `Sample.Clock`, which makes a
    // settlement slot measured and not interpolated. Four stations in five
    // report aligned readings.
    let outcome = ReferenceDay::builder()
        .stations(20)
        .sessions_per_station(3)
        .build()
        .run();

    let fully_measured = outcome
        .settled
        .iter()
        .filter(|cdr| cdr.fully_measured())
        .count();
    assert!(
        fully_measured * 2 > outcome.settled.len(),
        "only {fully_measured} of {} sessions measured their own slots: the OCPP \
         reading context is not reaching the split",
        outcome.settled.len()
    );

    // The others stay interpolated.
    assert!(
        fully_measured < outcome.settled.len(),
        "every session measured: the interpolated case is not being exercised"
    );
}

#[test]
fn a_transaction_with_no_signed_value_never_reaches_a_price() {
    // OCPP's numeric fields (`meterStart`, `meterStop`, `SampledValue.value`)
    // are telemetry: a station that sends only those has produced nothing
    // billable `[MessEG §33]`.
    use emob_core::Direction;
    use emob_ocpp::{Transaction, TransactionEvent};
    use emob_session::{Authorization, EndReason};

    let at = time::macros::datetime!(2026-01-02 10:00 +1);
    let unsigned = Transaction::new(
        "t-1".parse().unwrap(),
        "DE*SIM*E00001".parse().unwrap(),
        Authorization::ad_hoc(),
    )
    .with(TransactionEvent::started(at, vec![]))
    .with(TransactionEvent::ended(
        at + time::Duration::minutes(30),
        vec![],
        EndReason::Local,
    ));

    let error = unsigned.assemble(Direction::Import).unwrap_err();
    assert!(error.to_string().contains("telemetry"), "{error}");
}

#[test]
fn a_clean_fleet_bills_every_kilowatt_hour_it_measured() {
    // Without faults the residual is empty.
    let outcome = ReferenceDay::builder()
        .stations(100)
        .sessions_per_station(2)
        .build()
        .run();

    assert_eq!(outcome.refused.len(), 0, "{}", outcome.summary());
    assert_eq!(outcome.billed(), outcome.metered);
    assert_eq!(outcome.unbilled(), Energy::ZERO);
    assert!(outcome.reconciles());
}

#[test]
fn the_whole_day_replays_from_its_seed() {
    // The same seed gives the same day.
    let day = || {
        ReferenceDay::builder()
            .seed(0x5EED)
            .stations(40)
            .sessions_per_station(3)
            .faults(FaultPlan::everything(Rate::one_in(7)))
            .build()
            .run()
    };
    let (first, second) = (day(), day());

    assert_eq!(first.summary(), second.summary());
    assert_eq!(first.billed(), second.billed());
    assert_eq!(first.settled.len(), second.settled.len());
    for (a, b) in first.settled.iter().zip(&second.settled) {
        assert_eq!(a, b, "the same seed must produce the same records");
    }
}

#[test]
fn a_refusal_says_what_a_human_would_need_to_act_on_it() {
    let outcome = ReferenceDay::builder()
        .seed(0x1234)
        .stations(30)
        .sessions_per_station(3)
        .faults(FaultPlan::everything(Rate::one_in(3)))
        .build()
        .run();

    for refusal in outcome.refused.iter().take(5) {
        println!(
            "{} ({}): {}",
            refusal.session_id,
            refusal
                .faults
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", "),
            refusal.reasons.join(" | ")
        );
    }

    // Every refusal names its session, its energy and a reason long enough to
    // act on.
    for refusal in &outcome.refused {
        assert!(!refusal.reasons.is_empty(), "{}", refusal.session_id);
        assert!(
            refusal.reasons.iter().any(|r| r.len() > 20),
            "{}: {:?}",
            refusal.session_id,
            refusal.reasons
        );
    }
}

#[test]
fn the_fleet_prices_against_more_than_one_tariff_element() {
    // Both fleet tariffs carry a night rate, so the element matching runs
    // across a boundary. No period spans one, because the boundaries lie on the
    // quarter-hour grid `[PTB-A 50.7 §3.1.7.2]`.
    let outcome = ReferenceDay::builder()
        .stations(100)
        .sessions_per_station(4)
        .faults(FaultPlan::everything(Rate::one_in(9)))
        .build()
        .run();

    let multi_priced: Vec<&emob_cdr::Cdr> = outcome
        .settled
        .iter()
        .filter(|cdr| {
            cdr.cost.as_ref().is_some_and(|cost| {
                cost.rated
                    .lines
                    .iter()
                    .filter(|line| line.dimension == emob_tariff::Dimension::Energy)
                    .count()
                    > 1
            })
        })
        .collect();

    assert!(
        !multi_priced.is_empty(),
        "no settled session was priced across the night boundary, so the fleet \
         still offers what is effectively one tariff element"
    );

    for cdr in &multi_priced {
        assert!(
            cdr.conserves(),
            "{} lost energy across the boundary",
            cdr.key
        );
        let cost = cdr.cost.as_ref().expect("filtered on having one");
        assert_eq!(
            cost.rated.quantity_for(emob_tariff::Dimension::Energy),
            cdr.total_energy.kwh(),
            "{} priced a different quantity than it metered",
            cdr.key
        );
    }

    assert!(outcome.reconciles(), "{}", outcome.summary());
}
