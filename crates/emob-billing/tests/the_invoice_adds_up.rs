//! Properties of an invoice built from rated records, over pseudo-random tariffs and
//! sessions:
//!
//! 1. The document adds up at every level the standard states one
//!    (`Invoice::reconciles`), with mixed VAT rates, a minimum and a maximum.
//! 2. The EN 16931 verdict is valid, by the standard's own business rules.
//! 3. The residual is the whole of what the document approximates: at most a minor unit
//!    per line, and it is [`Invoice::rounding_residual`].
//! 4. Every record billed is a record supplied, once.
//! 5. The document bills what the records say is owed.
//! 6. Every measured value that contains compensated loss says so `[REA 6-A §3.2]`.
//! 7. No VAT category states a negative taxable amount.
//! 8. A gross-priced month asks for what its receipts said: BT-115 is the sum of the
//!    records' `Cost::gross`, and any difference from BT-112 is BT-114 (`BR-CO-16`).
//!
//! The evidence on each record is stated rather than signed: a German invoice needs it
//! `[MessEG §33]`, and `a_month_closes.rs` exercises a real signature.

use emob_billing::{Counterparty, InvoiceBuilder, TaxStatus, en16931};
use emob_cdr::{Cdr, CdrBuilder, EvidenceRef};
use emob_core::{
    CdrId, Currency, Direction, Energy, IdentificationStrength, Money, PartyId, TimeZone,
};
use emob_session::{
    Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
};
use emob_tariff::{
    Dimension, PriceComponent, PriceLimit, Restrictions, Tariff, TariffElement, TariffKind,
    TaxIncluded,
};
use rust_decimal::Decimal;
use time::macros::{date, datetime};

/// SplitMix64.
struct Rng(u64);

impl Rng {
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

fn party() -> PartyId {
    PartyId::new("DE", "PRP").expect("a valid party id")
}

/// A tariff that prices energy, occupancy and a session fee, the last two at a
/// **different** VAT rate for part of the months.
fn tariff(rng: &mut Rng, basis: TaxIncluded) -> Tariff {
    let electricity = dec(19, 0);
    // A second VAT category on the service half, often: the bound, the breakdown and the
    // cap deeper than its category only get hard with two rates.
    let service = if rng.chance(40) {
        dec(7, 0)
    } else {
        electricity
    };

    let mut elements = Vec::new();
    if rng.chance(60) {
        // A first tier, so a session can be charged at two prices.
        elements.push(TariffElement {
            components: vec![
                PriceComponent::new(Dimension::Energy, dec(rng.between(20, 60), 2))
                    .with_vat(electricity),
            ],
            restrictions: Restrictions {
                max_kwh: Some(dec(rng.between(1, 30), 0)),
                ..Restrictions::default()
            },
        });
    }
    // A reservation element, before the unrestricted one: a record's *second* rating,
    // priced over a window that ran before any energy moved.
    if rng.chance(35) {
        elements.push(TariffElement {
            components: vec![
                PriceComponent::new(Dimension::Time, dec(rng.between(100, 900), 2))
                    .with_vat(service),
                PriceComponent::new(Dimension::Flat, dec(rng.between(0, 200), 2)).with_vat(service),
            ],
            restrictions: Restrictions {
                reservation: Some(emob_tariff::ReservationRestriction::Reservation),
                ..Restrictions::default()
            },
        });
    }
    // A promotional first tier (*the first n kWh are free*) `[OCPI 2.3.0 §Tariff]` and a
    // block size on the occupancy fee: the two lawful ways a billed quantity differs from
    // a measured one.
    let gives_away = rng.chance(25);
    if gives_away {
        elements.push(TariffElement {
            components: vec![
                PriceComponent::new(Dimension::Energy, dec(rng.between(20, 60), 2))
                    .with_vat(electricity),
            ],
            restrictions: Restrictions {
                min_kwh: Some(dec(rng.between(1, 20), 0)),
                ..Restrictions::default()
            },
        });
    }
    let mut fallback = vec![
        PriceComponent::new(Dimension::ParkingTime, dec(rng.between(100, 600), 2))
            .with_vat(service),
        PriceComponent::new(Dimension::Flat, dec(rng.between(0, 150), 2)).with_vat(service),
    ];
    if rng.chance(25) {
        fallback[0] = fallback[0].clone().with_step_size(60 * 15);
    }
    if !gives_away {
        fallback.insert(
            0,
            PriceComponent::new(Dimension::Energy, dec(rng.between(20, 60), 2))
                .with_vat(electricity),
        );
    }
    elements.push(TariffElement::unrestricted(fallback));

    Tariff {
        id: "prop".parse().expect("a valid tariff id"),
        currency: Currency::EUR,
        kind: TariffKind::Contract,
        time_zone: TimeZone::new("Europe/Berlin").expect("a bundled zone"),
        tax_included: basis,
        elements,
        // The two bounds that become a document level allowance or charge, and
        // the one that leaves an invoice with no priced line to adjust.
        min_price: {
            let take = rng.chance(30);
            let amount = dec(rng.between(0, 1500), 2);
            take.then(|| PriceLimit::net(amount))
        },
        // The ceiling reaches **below** what a session's non-energy lines come to (about
        // €13.50), so a cap can be deeper than the category it is attributed to.
        max_price: {
            let take = rng.chance(25);
            let amount = dec(rng.between(50, 6000), 2);
            take.then(|| PriceLimit::net(amount))
        },
        valid_from: None,
        valid_until: None,
        feed_back: None,
    }
}

/// When the nth generated session begins — a function of the ordinal alone, so
/// the reservation that precedes it can be placed without unpicking the session.
fn session_start(ordinal: u64) -> time::OffsetDateTime {
    datetime!(2026-06-01 09:00 +2)
        + time::Duration::days(i64::from(u32::try_from(ordinal).unwrap_or(0)))
}

/// A session that charged for a while and then sat there, at whole watt-hours.
fn session(rng: &mut Rng, ordinal: u64) -> Session {
    let start = session_start(ordinal);
    let charging_for = time::Duration::minutes(i64::try_from(rng.between(5, 240)).unwrap_or(30));
    let parked_for = time::Duration::minutes(i64::try_from(rng.between(0, 120)).unwrap_or(0));
    let stopped = start + charging_for;
    let end = stopped + parked_for;

    let register = dec(rng.between(1_000, 5_000_000), 3);
    let delivered = dec(rng.between(500, 80_000), 3);

    let mut session = Session::open(
        format!("s-{ordinal}").parse().expect("a valid session id"),
        "DE*PRP*E000001".parse().expect("a valid EVSE id"),
        Authorization::ad_hoc(),
        start,
    );
    session
        .transition_to(SessionState::Charging, start)
        .expect("a session begins charging");
    if parked_for > time::Duration::ZERO {
        session
            .transition_to(SessionState::SuspendedByVehicle, stopped)
            .expect("charging then suspended is a lawful transition");
    }

    let mut readings = vec![MeterReading::new(
        start,
        Energy::from_kwh(register).expect("non-negative"),
        Direction::Import,
        ReadingContext::TransactionBegin,
    )];
    if parked_for > time::Duration::ZERO {
        readings.push(MeterReading::new(
            stopped,
            Energy::from_kwh(register + delivered).expect("non-negative"),
            Direction::Import,
            ReadingContext::SamplePeriodic,
        ));
    }
    readings.push(MeterReading::new(
        end,
        Energy::from_kwh(register + delivered).expect("non-negative"),
        Direction::Import,
        ReadingContext::TransactionEnd,
    ));
    session
        .attach_series(
            MeterSeries::new(Direction::Import, readings).expect("ascending, non-decreasing"),
        )
        .expect("one series per direction");
    session
        .end(end, EndReason::Local)
        .expect("a session ends after it starts");
    session
}

fn record(rng: &mut Rng, ordinal: u64, tariff: &Tariff) -> Cdr {
    let session = session(rng, ordinal);
    let mut builder = CdrBuilder::from_session(&session, Direction::Import)
        .expect("an ended session with a series is a record")
        .key(
            party(),
            format!("c-{ordinal}").parse::<CdrId>().expect("a valid id"),
        )
        .evidence(signed(rng));
    // Held for a while before the cable went in, half the time. The window ends
    // where the session begins, which is what `RESERVATION` means.
    if rng.chance(50) {
        let held = time::Duration::minutes(i64::try_from(rng.between(1, 90)).unwrap_or(15));
        let began = session_start(ordinal);
        builder = builder.reserved(emob_tariff::Reservation::honoured(began - held, began));
    }
    builder.rated_with(tariff).build().expect("a rated record")
}

/// A record behind a record, so the document is one `[MessEG §33]` permits.
fn signed(rng: &mut Rng) -> EvidenceRef {
    EvidenceRef {
        encoding_method: "OCMF".into(),
        payload_digests: vec![[7u8; 32]],
        identification_strength: IdentificationStrength::Trusted,
        energy_billable: true,
        duration_billable: true,
        direction: Some(Direction::Import),
        // A DC station metering on the AC side of its rectifier, a fifth of the time
        // `[REA 6-A §3.2]`.
        compensated_loss: rng
            .chance(20)
            .then(|| Energy::from_kwh(dec(rng.between(1, 400), 3)).expect("non-negative")),
        tariff_changes: Vec::new(),
    }
}

fn cpo() -> Counterparty {
    Counterparty::new(
        "Stadtwerke Musterstadt GmbH",
        "Musterstadt",
        TaxStatus::business("DE", "DE123456789"),
    )
    .at("Hauptstraße 1", "12345")
    .reachable_at("de-cpo@example.org", "EM")
    .registered_as("HRB 12345", None)
    .contactable("Rechnungswesen", "+49 555 123456", "rechnung@example.org")
}

fn driver() -> Counterparty {
    Counterparty::new(
        "Erika Mustermann",
        "Beispielstadt",
        TaxStatus::consumer("DE"),
    )
    .at("Nebenweg 7", "54321")
}

/// A tariff whose cap is deeper than the category the bound lands in.
///
/// A € 20.00 session fee at 7 % beside energy at one cent a kilowatt-hour at
/// 19 %, capped at € 0.50 net. The fee is the largest line for every session
/// `record` can generate — at most 80 kWh, so at most € 0.80 of energy — so the
/// bound lands in the 7 % category whatever the seed, and it is deeper than the
/// € 20.00 that category holds.
fn tariff_whose_cap_outruns_its_category() -> Tariff {
    Tariff {
        id: "capped".parse().expect("a valid tariff id"),
        currency: Currency::EUR,
        kind: TariffKind::Contract,
        time_zone: TimeZone::new("Europe/Berlin").expect("a valid zone"),
        tax_included: TaxIncluded::No,
        elements: vec![TariffElement::unrestricted(vec![
            PriceComponent::new(Dimension::Energy, dec(1, 2)).with_vat(dec(19, 0)),
            PriceComponent::new(Dimension::Flat, dec(2000, 2)).with_vat(dec(7, 0)),
        ])],
        min_price: None,
        max_price: Some(emob_tariff::PriceLimit {
            before_taxes: Some(dec(50, 2)),
            after_taxes: None,
        }),
        valid_from: None,
        valid_until: None,
        feed_back: None,
    }
}

#[test]
fn a_bound_deeper_than_its_own_category_is_drawn_from_the_next() {
    // A cap deeper than its category is several allowances: one would state a negative
    // BT-116, which no rule of EN 16931 refuses. The price is solved against the same
    // split, so the tariff's gross ceiling is met.
    let mut rng = Rng(0xB111_1AB1_0000_0002);
    let t = tariff_whose_cap_outruns_its_category();
    let cdr = record(&mut rng, 1, &t);

    // The rating says the bound reached past its own category, and how far.
    let cost = cdr.cost.as_ref().expect("a rated record");
    let spread = cost
        .rated
        .notes
        .iter()
        .find_map(|note| match note {
            emob_tariff::RatingNote::AdjustmentSpread { categories, .. } => Some(*categories),
            _ => None,
        })
        .expect("the bound outran the 7 % category");
    assert_eq!(
        spread, 2,
        "drawn from the fee's category and then the energy's"
    );

    // …and the parts sum to the bound exactly, with none deeper than its own
    // category.
    let adjustment = cost.rated.adjustment.expect("a capped record");
    let parts = cost.rated.adjustment_parts();
    assert_eq!(
        parts.iter().map(|p| p.amount).sum::<Decimal>(),
        adjustment.amount,
        "a term of the total went missing in the split"
    );
    for part in &parts {
        let held: Decimal = cost
            .rated
            .lines
            .iter()
            .filter(|line| line.vat == part.vat)
            .map(|line| line.amount)
            .sum();
        assert!(
            (held + part.amount) >= Decimal::ZERO,
            "the {:?} category holds {held} and the part takes {}",
            part.vat,
            part.amount
        );
    }

    let invoice = InvoiceBuilder::new(
        "R-9001",
        date!(2026 - 07 - 01),
        (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        cpo(),
        driver(),
    )
    .supplied_from("DE", dec(19, 0))
    .due_on(date!(2026 - 07 - 15))
    .record(&cdr)
    .build()
    .expect("a bound drawn from two categories is two allowances")
    .value;

    // One allowance per category, and no category states a negative taxable amount.
    assert_eq!(invoice.adjustments.len(), 2, "{:#?}", invoice.adjustments);
    assert!(
        invoice.tax.iter().all(|t| !t.taxable.is_sign_negative()),
        "a category states a negative taxable amount: {:#?}",
        invoice.tax
    );
    assert!(invoice.reconciles(), "{:#?}", invoice.tax);

    let crossed = en16931::to_en16931(&invoice, en16931::Specification::Core)
        .expect("every figure fits an EN 16931 amount");
    assert!(
        crossed.value.is_valid(),
        "{:?}",
        crossed.value.reasons().collect::<Vec<_>>()
    );

    // The mirror: a cap the chosen category *can* hold is one allowance, as it
    // always was. The split changes nothing outside the case it exists for.
    let mut inside = tariff_whose_cap_outruns_its_category();
    inside.max_price = Some(emob_tariff::PriceLimit {
        before_taxes: Some(dec(1500, 2)),
        after_taxes: None,
    });
    let ordinary = record(&mut rng, 2, &inside);
    let one = ordinary
        .cost
        .as_ref()
        .expect("a rated record")
        .rated
        .adjustment_parts();
    assert_eq!(one.len(), 1, "one category had room for the whole bound");
}

#[test]
fn a_generated_month_is_a_document_that_adds_up_and_the_standard_accepts() {
    let mut rng = Rng(0xB111_1AB1_0000_0001);

    let mut built = 0usize;
    let mut with_reservation = 0usize;
    let mut disclosed = 0usize;
    let mut gave_energy_away = 0usize;
    let mut rounded_to_a_block = 0usize;
    let mut bound_spread = 0usize;
    let mut stated_rounding = 0usize;
    let mut anchored = 0usize;
    for case in 0..250 {
        let basis = if case % 2 == 0 {
            TaxIncluded::Yes
        } else {
            TaxIncluded::No
        };
        let t = tariff(&mut rng, basis);
        let records: Vec<Cdr> = (0..rng.between(1, 6))
            .map(|n| record(&mut rng, n, &t))
            .collect();
        assert!(!records.is_empty(), "case {case}: no record built at all");
        built += records.len();

        let mut builder = InvoiceBuilder::new(
            format!("R-{case:04}"),
            date!(2026 - 07 - 01),
            (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            cpo(),
            driver(),
        )
        .supplied_from("DE", dec(19, 0))
        .due_on(date!(2026 - 07 - 15));
        for cdr in &records {
            builder = builder.record(cdr);
        }
        let invoice = builder
            .build()
            .expect("rated records in one currency")
            .value;

        // 1. The document's own arithmetic, at every level the standard states
        //    one.
        assert!(
            invoice.reconciles(),
            "case {case}: the invoice does not add up: {:#?}",
            invoice.tax
        );
        assert_eq!(
            invoice.gross_total(),
            Money::new(
                invoice.taxable_total().amount() + invoice.tax_total().amount(),
                Currency::EUR
            ),
            "case {case}"
        );

        // 2. And the standard's own 317 rules agree.
        let crossed = en16931::to_en16931(&invoice, en16931::Specification::Core)
            .expect("every figure fits an EN 16931 amount");
        assert!(
            crossed.value.is_valid(),
            "case {case}: {:?}",
            crossed.value.reasons().collect::<Vec<_>>()
        );

        // 3. The residual is bounded by a minor unit per line and is stated
        //    rather than absorbed.
        let residual = invoice.rounding_residual().amount().abs();
        let bound = dec(1, 2) * Decimal::from(invoice.lines.len() + invoice.adjustments.len());
        assert!(
            residual <= bound,
            "case {case}: the document approximates {residual}, above {bound}"
        );
        assert_eq!(
            invoice.taxable_total().amount() - invoice.exact_taxable_total().amount(),
            invoice.rounding_residual().amount(),
            "case {case}"
        );

        // 4. Every record supplied is billed, once.
        assert_eq!(
            invoice.records().len(),
            records.len(),
            "case {case}: a record was billed twice or not at all"
        );

        // 5. The document bills what the records say is owed. The only slack is the
        //    rounding: each record's total rounds once per VAT category, and this
        //    document rounds once per line.
        let owed: Decimal = records
            .iter()
            .map(|cdr| cdr.total_cost().expect("a rated record").amount())
            .sum();
        let billed = invoice.gross_total().amount();
        assert!(
            (billed - owed).abs() <= bound,
            "case {case}: the records say {owed} is owed and the invoice bills {billed}"
        );

        // 8. A gross-priced month pays what its receipts said; a net-priced document
        //    states no rounding amount at all.
        let receipts: Decimal = records
            .iter()
            .map(|cdr| cdr.cost.as_ref().expect("a rated record").gross().amount())
            .sum();
        if basis == TaxIncluded::Yes {
            assert_eq!(
                invoice.payable_total().amount(),
                receipts,
                "case {case}: the receipts came to {receipts} and the invoice asks for {}",
                invoice.payable_total()
            );
            assert_eq!(
                invoice.payable_total().amount() - invoice.payable_rounding().amount(),
                invoice.gross_total().amount(),
                "case {case}: BR-CO-16"
            );
            assert!(
                invoice.payable_rounding().amount().abs() <= bound,
                "case {case}: a rounding amount of {} is not rounding",
                invoice.payable_rounding()
            );
            // One rate and no bound: the taxable amount is the net inside the
            //    receipts, so all BT-114 has left is the tax's own rounding.
            if invoice.adjustments.is_empty() && invoice.tax.len() == 1 {
                anchored += 1;
                assert!(
                    invoice.payable_rounding().amount().abs() <= dec(1, 2),
                    "case {case}: {} on a one-rate document",
                    invoice.payable_rounding()
                );
            }
            if !invoice.payable_rounding().is_zero() {
                stated_rounding += 1;
            }
        } else {
            assert!(invoice.payable_rounding().is_zero(), "case {case}");
        }

        if invoice
            .lines
            .iter()
            .any(|line| line.description.contains("reservation"))
        {
            with_reservation += 1;
        }

        for cdr in &records {
            let Some(cost) = &cdr.cost else { continue };
            if !cost
                .rated
                .unpriced_for(emob_tariff::Dimension::Energy)
                .is_zero()
            {
                gave_energy_away += 1;
            }
            if !cost
                .rated
                .block_surplus_for(emob_tariff::Dimension::ParkingTime)
                .is_zero()
            {
                rounded_to_a_block += 1;
            }
            if cost.rated.adjustment_parts().len() > 1 {
                bound_spread += 1;
            }
        }

        // 7. No VAT category states a negative taxable amount.
        for subtotal in &invoice.tax {
            assert!(
                !subtotal.taxable.is_sign_negative(),
                "case {case}: the {:?} category at {:?} states a taxable amount of {}",
                subtotal.category,
                subtotal.rate,
                subtotal.taxable
            );
        }

        // 6. Every measured value that contains compensated loss says so on the document
        //    `[REA 6-A §3.2]`.
        for (cdr, line) in records.iter().flat_map(|cdr| {
            invoice
                .lines
                .iter()
                .filter(move |line| line.cdr.as_ref() == Some(&cdr.key))
                .map(move |line| (cdr, line))
        }) {
            let stated = cdr
                .evidence
                .as_ref()
                .and_then(|evidence| evidence.compensated_loss);
            let expected = if line.dimension == emob_tariff::Dimension::Energy {
                stated
            } else {
                None
            };
            assert_eq!(
                line.compensated_loss, expected,
                "case {case}: line {} does not state what its measured value contains",
                line.id
            );
            if expected.is_some() {
                disclosed += 1;
            }
        }
    }
    assert!(built > 500, "only {built} records were built");
    assert!(
        anchored > 25,
        "only {anchored} gross documents had one rate and no bound"
    );
    assert!(
        stated_rounding > 10,
        "only {stated_rounding} gross documents stated a rounding amount"
    );
    // A generator that cannot reach a shape is a generator whose properties say
    // nothing about it, so the coverage is asserted rather than assumed.
    assert!(
        with_reservation > 25,
        "only {with_reservation} of 250 documents carried a reservation line"
    );
    assert!(
        disclosed > 25,
        "only {disclosed} lines disclosed what their measured value contains"
    );
    assert!(
        gave_energy_away > 25,
        "only {gave_energy_away} records were priced under a tariff that gives kilowatt-hours \
         away, which is the shape that blocked a lawful invoice outright (D258)"
    );
    assert!(
        rounded_to_a_block > 25,
        "only {rounded_to_a_block} records rounded a duration to a block, so the other lawful \
         difference between a billed quantity and a measured one never reached a document"
    );
    assert!(
        bound_spread > 5,
        "only {bound_spread} records had a bound deeper than the category it is attributed to, \
         so property 7 above was asserted over a space that cannot break it — the shape that \
         produced an invoice all 317 rules accept and no tax office does (D283)"
    );
}
