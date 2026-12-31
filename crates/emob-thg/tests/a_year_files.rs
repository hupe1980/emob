//! A year of charging, filed: signed records, points that count, and the rows
//! of the authority's form.

use emob_cdr::{Cdr, CdrBuilder, EvidenceRef};
use emob_core::obligation::{ObligationId, Status, assess};
use emob_core::station::{
    Accessibility, ChargePointProfile, FurtherIdentifiers, QuotaPosture, RegisterPublication,
    Registration,
};
use emob_core::{Currency, Direction, Energy, PartyId};
use emob_eichrecht::registry::{ComponentRef, RegisteredKey};
use emob_eichrecht::{Evidence, KeyRegistry};
use emob_session::{
    Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
};
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
use emob_thg::form::{CoverLine, points_cover, points_csv};
use emob_thg::{
    Address, ClaimBuilder, DirectEvidence, DirectSupply, EmissionValues, Operator, Point, PointGap,
    RenewableSource, Route, ThgError, Withdrawals,
};
use ocmf::Curve;
use ocmf::PublicKey;
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{DerSignature, SigningKey};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};
use std::str::FromStr;
use time::OffsetDateTime;
use time::macros::{date, datetime};

const METER_SERIAL: &str = "BQ27400330016";
const EVSE: &str = "DE*AB7*E840*6487";

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn kwh(s: &str) -> Energy {
    Energy::from_kwh(dec(s)).unwrap()
}

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x42u8; 32].into()).unwrap()
}

fn signed_record(
    session: u64,
    pagination: u64,
    marker: &str,
    register: &str,
    at: OffsetDateTime,
) -> String {
    let payload = format!(
        r#"{{"FV":"1.4","GI":"ACME CS-1","GS":"GW-1","PG":"T{pagination}","MV":"Phoenix Contact","MM":"EEM-350-D-MCB","MS":"{METER_SERIAL}","IS":true,"IL":"TRUSTED","IF":["OCPP_AUTH_TLS"],"IT":"CENTRAL","ID":"s{session}","RD":[{{"TM":"{}-{:02}-{:02}T{:02}:{:02}:00,000{:+03}00 S","TX":"{marker}","RV":{register},"RI":"01-00:B2.08.00*FF","RU":"kWh","RT":"AC","EF":"","ST":"G"}}]}}"#,
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.offset().whole_hours(),
    );
    let digest = Sha256::digest(payload.as_bytes());
    let sig: DerSignature = signing_key().sign_prehash(&digest).unwrap();
    format!(
        "OCMF|{payload}|{{\"SD\":\"{}\"}}",
        hex::encode(sig.as_bytes())
    )
}

fn registry() -> KeyRegistry {
    let mut registry = KeyRegistry::new();
    registry
        .insert(
            ComponentRef::GatewayAndMeter {
                gateway: "GW-1".into(),
                meter: METER_SERIAL.into(),
            },
            RegisteredKey::unbounded(
                PublicKey::from_sec1(
                    Curve::Secp256r1,
                    signing_key()
                        .verifying_key()
                        .to_sec1_point(false)
                        .as_bytes(),
                )
                .expect("a well-formed SEC1 point"),
                "type approval 2026-01",
            ),
        )
        .unwrap();
    registry
}

/// A signed charge, and the evidence its records give.
fn session(n: u64, from: &str, to: &str, start: OffsetDateTime, end: OffsetDateTime) -> Cdr {
    let raw = [
        signed_record(n, 2 * n + 1, "B", from, start),
        signed_record(n, 2 * n + 2, "E", to, end),
    ];
    let records: Vec<_> = raw
        .iter()
        .map(|r| ocmf::Record::parse(r).unwrap())
        .collect();
    let evidence = Evidence::assemble(&records, &registry(), end);
    CdrBuilder::from_session(&open(n, from, to, start, end), Direction::Import)
        .unwrap()
        .key(
            PartyId::new("DE", "AB7").unwrap(),
            format!("cdr-{n}").parse().unwrap(),
        )
        .evidence(EvidenceRef::from_evidence(&evidence, "OCMF"))
        .rated_with(&tariff())
        .build()
        .unwrap()
}

fn open(n: u64, from: &str, to: &str, start: OffsetDateTime, end: OffsetDateTime) -> Session {
    let mut session = Session::open(
        format!("s-{n}").parse().unwrap(),
        EVSE.parse().unwrap(),
        Authorization::ad_hoc(),
        start,
    );
    session
        .transition_to(SessionState::Charging, start)
        .unwrap();
    let reading = |at, register, context| {
        MeterReading::new(at, kwh(register), Direction::Import, context).signed()
    };
    session
        .attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    reading(start, from, ReadingContext::TransactionBegin),
                    reading(end, to, ReadingContext::TransactionEnd),
                ],
            )
            .unwrap(),
        )
        .unwrap();
    session.end(end, EndReason::Local).unwrap();
    session
}

fn tariff() -> Tariff {
    Tariff::simple(
        "ad-hoc-2026".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        emob_core::TimeZone::new("Europe/Berlin").unwrap(),
        vec![PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
    )
}

/// Three charges on three June days, 63.333 kWh.
fn summer() -> Vec<Cdr> {
    let day = |n| datetime!(2026-06-01 10:00 +2) + time::Duration::days(n);
    [
        (1, "100.000", "129.500"),
        (2, "129.500", "150.000"),
        (3, "150.000", "163.333"),
    ]
    .into_iter()
    .zip(0..)
    .map(|((n, from, to), d)| session(n, from, to, day(d), day(d) + time::Duration::minutes(30)))
    .collect()
}

fn operator() -> Operator {
    Operator {
        party: PartyId::new("DE", "AB7").unwrap(),
        name: "Stadtwerke Musterstadt GmbH".to_owned(),
        designated_on: None,
    }
}

/// A point that meets every condition.
fn point() -> Point {
    let mut profile = ChargePointProfile::bare(EVSE.parse().unwrap(), date!(2025 - 03 - 01));
    profile.registration = Registration::notified_on(date!(2025 - 03 - 10));
    profile.rated_power_kw = dec("150");
    profile.quota = QuotaPosture {
        publication: RegisterPublication::Published,
        conformity_declared: true,
        operator_code_assigned: true,
        further_identifiers: FurtherIdentifiers::Present,
    };
    Point {
        profile,
        register_id: Some("1234567".to_owned()),
        address: Address {
            street: "Musterstraße".to_owned(),
            house_number: "1".to_owned(),
            postal_code: "01067".to_owned(),
            city: "Musterstadt".to_owned(),
        },
        direct: None,
    }
}

fn builder(year: i32) -> ClaimBuilder {
    ClaimBuilder::new(operator(), EmissionValues::for_year(year, &[]).unwrap()).unwrap()
}

fn gaps(point: &Point) -> Vec<PointGap> {
    let withdrawn = Withdrawals::of(&summer()).at(&point.profile.evse_id, 2026);
    match builder(2026).point(point, &withdrawn) {
        Ok(()) => Vec::new(),
        Err(ThgError::PointRefused { gaps, .. }) => gaps,
        Err(other) => panic!("{other}"),
    }
}

#[test]
fn a_signed_year_becomes_one_row_of_the_form() {
    let point = point();
    let withdrawn = Withdrawals::of(&summer());
    let mut claim = builder(2026);
    claim
        .point(&point, &withdrawn.at(&point.profile.evse_id, 2026))
        .unwrap();
    let filed = claim.build().unwrap();
    assert!(filed.is_lossless());
    let claim = &filed.value;

    // 29.500 + 20.500 + 13.333, to the watt-hour the meter stated.
    assert_eq!(claim.megawatt_hours(), dec("0.063333"));
    assert_eq!(claim.records[0].sessions, 3);
    // Three times for 2026, at 119 kg per GJ and Anlage 3's 0.4.
    assert_eq!(claim.counted_megawatt_hours(), dec("0.189999"));
    assert_eq!(claim.emissions_kg_co2e(), dec("32.55822864"));
    assert_eq!(claim.deadline(), date!(2027 - 02 - 28));

    // The form states the simple quantity: the authority multiplies.
    let csv = points_csv(claim);
    let rows: Vec<&str> = csv.split("\r\n").collect();
    assert_eq!(
        rows[1],
        "1;Stadtwerke Musterstadt GmbH;1234567;DE*AB7*E840*6487;Ja;150;Musterstraße;1;;01067;\
         Musterstadt;01.06.2026;03.06.2026;0,063333;;;;;"
    );
    assert_eq!(rows[0].split(';').count(), 19);
    assert_eq!(rows[1].split(';').count(), 19);
    assert_eq!(rows.len(), 3, "a heading, a point and the last line's end");
}

/// The obligation year is German time: 23:00 UTC on 31 December begins the
/// next one. Both turns, each half an hour either side.
#[test]
fn the_year_turns_at_midnight_in_germany() {
    let evse = EVSE.parse().unwrap();
    // 22:00–22:30 UTC on 31 December 2025 is still 2025; 23:00–23:30 is 2026.
    // The same twice a year later.
    let records = [
        session(
            1,
            "0.000",
            "1.000",
            datetime!(2025-12-31 23:00 +1),
            datetime!(2025-12-31 23:30 +1),
        ),
        session(
            2,
            "1.000",
            "3.000",
            datetime!(2026-01-01 00:00 +1),
            datetime!(2026-01-01 00:30 +1),
        ),
        session(
            3,
            "3.000",
            "7.000",
            datetime!(2026-12-31 23:00 +1),
            datetime!(2026-12-31 23:30 +1),
        ),
        session(
            4,
            "7.000",
            "15.000",
            datetime!(2027-01-01 00:00 +1),
            datetime!(2027-01-01 00:30 +1),
        ),
    ];
    let withdrawn = Withdrawals::of(&records);
    let year = |year| withdrawn.at(&evse, year);
    assert_eq!(year(2025).signed, kwh("1.000"));
    assert_eq!(year(2026).signed, kwh("6.000"));
    assert_eq!(year(2027).signed, kwh("8.000"));
    assert_eq!(
        year(2026).days(),
        Some((date!(2026 - 01 - 01), date!(2026 - 12 - 31)))
    );
}

#[test]
fn a_charge_across_midnight_counts_in_both_years_and_only_once() {
    let evse = EVSE.parse().unwrap();
    for turn in [
        datetime!(2026-01-01 00:00 +1),
        datetime!(2027-01-01 00:00 +1),
    ] {
        let quarter = time::Duration::minutes(15);
        let record = session(9, "200.000", "230.000", turn - quarter, turn + quarter);
        let withdrawn = Withdrawals::of(&[record]);
        let old = withdrawn.at(&evse, turn.year() - 1);
        let new = withdrawn.at(&evse, turn.year());
        assert_eq!((old.signed, new.signed), (kwh("15.000"), kwh("15.000")));
        // A quarter hour is half-open: the old year's window ends in it.
        let eve = date!(2025 - 12 - 31).replace_year(turn.year() - 1).unwrap();
        assert_eq!(old.days(), Some((eve, eve)));
        assert_eq!(new.days(), Some((turn.date(), turn.date())));
    }
}

/// Every posture a point can be in: the named gaps and the obligation calendar
/// agree on each.
#[test]
fn the_gaps_are_the_obligation_calendars_verdict() {
    for bits in 0..32_u8 {
        for publication in [
            RegisterPublication::Withheld,
            RegisterPublication::ConsentGiven,
            RegisterPublication::Published,
        ] {
            let on = |bit: u8| bits & (1 << bit) != 0;
            let mut point = point();
            if on(0) {
                point.profile.registration = Registration::default();
            }
            if on(1) {
                point.profile.accessibility = Accessibility::Private;
            }
            point.profile.quota = QuotaPosture {
                publication,
                conformity_declared: on(2),
                operator_code_assigned: on(3),
                further_identifiers: if on(4) {
                    FurtherIdentifiers::Missing
                } else {
                    FurtherIdentifiers::Present
                },
            };
            let verdict = assess(&point.profile, date!(2026 - 12 - 31))
                .status_of(ObligationId::ThgEligibility);
            assert_eq!(
                gaps(&point).is_empty(),
                verdict == Some(Status::Satisfied),
                "{point:?}"
            );
        }
    }
}

#[test]
fn a_refused_point_names_every_fix_at_once() {
    let mut refused = point();
    refused.profile.quota = QuotaPosture::default();
    refused.register_id = None;
    refused.address.house_number = " ".to_owned();
    assert_eq!(
        gaps(&refused),
        [
            PointGap::NotPublished,
            PointGap::NoConformityDeclaration,
            PointGap::NoOperatorCode,
            PointGap::NoRegisterId,
            PointGap::NoAddress,
        ]
    );
    let error = builder(2026)
        .point(&refused, &emob_thg::Withdrawn::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("consent to the publication"), "{error}");

    let mut private = point();
    private.profile.accessibility = Accessibility::Private;
    private.register_id = None;
    assert_eq!(gaps(&private), [PointGap::NotPublic]);

    let mut foreign = point();
    foreign.profile.evse_id = "FR*AB7*E840*6487".parse().unwrap();
    assert_eq!(gaps(&foreign), [PointGap::OutsideGermany]);

    let mut other = point();
    other.profile.evse_id = "DE*XYZ*E1".parse().unwrap();
    assert_eq!(gaps(&other), [PointGap::OtherOperator]);
}

/// Absent, failed and fed back: none of it counts, and the signed rest still
/// does.
#[test]
fn only_signed_energy_drawn_by_a_vehicle_counts() {
    let mut records = summer();
    let mut failed = records[0].clone();
    failed.evidence.as_mut().unwrap().energy_billable = false;
    let mut bare = records[1].clone();
    bare.evidence = None;
    let mut export = records[2].clone();
    export.direction = Direction::Export;
    records.extend([failed, bare, export]);

    let point = point();
    let withdrawn = Withdrawals::of(&records).at(&point.profile.evse_id, 2026);
    assert_eq!(withdrawn.signed, kwh("63.333"));
    assert_eq!(withdrawn.unsigned, kwh("50.000"));
    assert_eq!(withdrawn.fed_back, kwh("13.333"));

    let mut claim = builder(2026);
    claim.point(&point, &withdrawn).unwrap();
    let filed = claim.build().unwrap();
    assert_eq!(filed.value.megawatt_hours(), dec("0.063333"));
    assert_eq!(filed.notes().len(), 2);
}

fn supply(energy: &str) -> DirectSupply {
    DirectSupply {
        source: RenewableSource::WindOnshore,
        energy: kwh(energy),
        proof: "N-1".to_owned(),
        evidence: DirectEvidence {
            same_connection_point: true,
            quarter_hourly: true,
            duty_of_care: true,
        },
    }
}

#[test]
fn a_source_without_a_value_for_the_year_is_not_filed() {
    let mut point = point();
    point.direct = Some(DirectSupply {
        source: RenewableSource::Photovoltaics,
        ..supply("20.000")
    });
    let withdrawn = Withdrawals::of(&summer()).at(&point.profile.evse_id, 2026);
    let refused = builder(2026).point(&point, &withdrawn).unwrap_err();
    assert!(
        matches!(&refused, ThgError::PointRefused { gaps, .. } if *gaps == [PointGap::NoSourceValue]),
        "{refused}"
    );
}

#[test]
fn electricity_from_the_plant_counts_at_its_own_value() {
    let mut point = point();
    point.direct = Some(supply("20.000"));
    let withdrawn = Withdrawals::of(&summer()).at(&point.profile.evse_id, 2026);
    let mut claim = builder(2026);
    claim.point(&point, &withdrawn).unwrap();
    let claim = claim.build().unwrap().value;

    assert_eq!(claim.megawatt_hours(), dec("0.063333"));
    // 0.043333 MWh at 119 and 0.02 MWh at 4.9, × 3 × 3.6 × 0.4.
    assert_eq!(claim.emissions_kg_co2e(), dec("22.69998864"));
    let csv = points_csv(&claim);
    assert!(
        csv.contains(";0,043333;Wind an Land;0,02;N-1;;\r\n"),
        "{csv}"
    );
    let line = |what: &str, count, mwh: &str| CoverLine {
        what: what.to_owned(),
        count,
        mwh: dec(mwh),
    };
    assert_eq!(
        points_cover(&claim),
        [
            line("Stromnetz", 1, "0.043333"),
            line("Photovoltaik", 0, "0"),
            line("Wind an Land", 1, "0.02"),
            line("Wind auf See", 0, "0"),
            line("Gesamt", 1, "0.063333"),
        ]
    );
}

#[test]
fn without_its_evidence_it_counts_at_the_grid_value_and_the_claim_says_so() {
    let withdrawn = Withdrawals::of(&summer()).at(&EVSE.parse().unwrap(), 2026);
    let mut unproved = supply("20.000");
    unproved.evidence.quarter_hourly = false;
    let mut unnumbered = supply("20.000");
    unnumbered.proof = String::new();
    for direct in [unproved, unnumbered] {
        let mut point = point();
        point.direct = Some(direct);
        let mut claim = builder(2026);
        claim.point(&point, &withdrawn).unwrap();
        let filed = claim.build().unwrap();
        assert_eq!(filed.value.emissions_kg_co2e(), dec("32.55822864"));
        assert!(filed.reasons().any(|r| r.contains("grid value")));
    }

    let mut more = point();
    more.direct = Some(supply("63.334"));
    assert_eq!(gaps(&more), [PointGap::DirectExceedsMeasured]);
}

#[test]
fn a_point_without_energy_has_no_line_and_one_point_has_one() {
    let point = point();
    let mut claim = builder(2026);
    claim
        .point(&point, &emob_thg::Withdrawn::default())
        .unwrap();
    assert_eq!(claim.build().unwrap_err(), ThgError::NothingToReport);

    let withdrawn = Withdrawals::of(&summer()).at(&point.profile.evse_id, 2026);
    let mut claim = builder(2026);
    claim.point(&point, &withdrawn).unwrap();
    assert!(matches!(
        claim.point(&point, &withdrawn).unwrap_err(),
        ThgError::PointTwice { .. }
    ));
}

#[test]
fn a_third_party_states_when_it_was_designated() {
    let designated = Operator {
        designated_on: Some(date!(2026 - 02 - 15)),
        ..operator()
    };
    let withdrawn = Withdrawals::of(&summer()).at(&EVSE.parse().unwrap(), 2026);
    let mut claim =
        ClaimBuilder::new(designated, EmissionValues::for_year(2026, &[]).unwrap()).unwrap();
    claim.point(&point(), &withdrawn).unwrap();
    let csv = points_csv(&claim.build().unwrap().value);
    assert!(csv.contains(";0,063333;;;;15.02.2026;\r\n"), "{csv}");
}

#[test]
fn the_two_routes_have_two_deadlines_and_one_is_inside_its_own_year() {
    assert_eq!(Route::Points.deadline(2026), date!(2027 - 02 - 28));
    assert!(Route::Points.in_time(2026, date!(2027 - 02 - 28)));
    assert!(!Route::Points.in_time(2026, date!(2027 - 03 - 01)));
    // A day the Verordnung names: a leap year does not move it.
    assert_eq!(Route::Points.deadline(2027), date!(2028 - 02 - 28));
    assert_eq!(Route::Vehicles.deadline(2027), date!(2027 - 11 - 15));
    assert!(!Route::Vehicles.in_time(2027, date!(2027 - 11 - 16)));
}

#[test]
fn a_year_before_the_counting_factor_is_refused() {
    let mut values = EmissionValues::known().remove(0);
    values.year = 2023;
    assert!(matches!(
        ClaimBuilder::new(operator(), values).unwrap_err(),
        ThgError::YearNotCounted { year: 2023, .. }
    ));
}
