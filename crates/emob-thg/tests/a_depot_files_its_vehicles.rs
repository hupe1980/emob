//! `[38k §7]`: a depot's own buses and the vehicles it represents.

use emob_thg::form::{vehicles_cover, vehicles_csv};
use emob_thg::{
    Certificate, EmissionValues, Estimates, ThgError, Vehicle, VehicleClaimBuilder, VehicleClass,
    VehicleGap,
};
use rust_decimal::Decimal;
use time::Date;
use time::macros::date;

const ON: Date = date!(2027 - 10 - 01);

fn vehicle(reference: &str, class: VehicleClass, vin: &str) -> Vehicle {
    Vehicle {
        reference: reference.to_owned(),
        class,
        registered_on: date!(2026 - 05 - 04),
        copy_on: date!(2027 - 01 - 10),
        designated_on: None,
        certificate: Some(
            Certificate {
                holder: "Stadtwerke Musterstadt GmbH".to_owned(),
                vin: vin.to_owned(),
                check_digit: "7".to_owned(),
            }
            .checked()
            .unwrap(),
        ),
    }
}

fn builder() -> VehicleClaimBuilder {
    VehicleClaimBuilder::new(
        EmissionValues::for_year(2027, &[]).unwrap(),
        Estimates::for_year(2027, &[]).unwrap(),
        ON,
    )
    .unwrap()
}

#[test]
fn a_mixed_fleet_is_counted_by_class_and_becomes_the_forms_rows() {
    let mut claim = builder();
    claim
        .vehicle(vehicle("Bus 12", VehicleClass::M3, "wdb 9066 3313 456789"))
        .unwrap();
    let mut represented = vehicle("Fahrer 7", VehicleClass::M1, "WVWZZZE1ZMP012345");
    represented.designated_on = Some(date!(2027 - 02 - 01));
    claim.vehicle(represented).unwrap();
    let claim = claim.build().unwrap();

    assert_eq!(claim.megawatt_hours(), Decimal::from(74));
    // The bus counts four times from 2027, the car three.
    assert_eq!(claim.counted_megawatt_hours(), Decimal::from(294));
    // 294 × 3.6 × 113 × 0.4
    assert_eq!(claim.emissions_kg_co2e().to_string(), "47839.68");
    assert_eq!(claim.deadline(), date!(2027 - 11 - 15));

    let csv = vehicles_csv(&claim);
    let rows: Vec<&str> = csv.split("\r\n").collect();
    assert_eq!(
        rows[1..3],
        [
            "1;Stadtwerke Musterstadt GmbH;04.05.2026;WDB90663313456789;7;ja;Bus (M3);;",
            "2;Stadtwerke Musterstadt GmbH;04.05.2026;WVWZZZE1ZMP012345;7;ja;PKW (M1);01.02.2027;",
        ]
    );
    let cover: Vec<_> = vehicles_cover(&claim)
        .into_iter()
        .map(|line| (line.what, line.count, line.mwh.to_string()))
        .collect();
    assert_eq!(
        cover,
        [
            ("PKW (M1)".to_owned(), 1, "2".to_owned()),
            ("Bus (M3)".to_owned(), 1, "72".to_owned()),
            ("Gesamt".to_owned(), 2, "74".to_owned()),
        ]
    );
}

#[test]
fn a_vehicle_counts_once_by_reference_and_by_number() {
    let mut claim = builder();
    let bus = vehicle("Bus 12", VehicleClass::M3, "WDB90663313456789");
    claim.vehicle(bus.clone()).unwrap();
    let mut renamed = bus.clone();
    renamed.reference = "Bus 13".to_owned();
    for twice in [bus, renamed] {
        assert!(matches!(
            claim.vehicle(twice).unwrap_err(),
            ThgError::VehicleTwice { .. }
        ));
    }
}

/// `[38k §7(2) S. 3]`: after a year a copy of the current certificate.
#[test]
fn a_copy_serves_for_one_year_and_a_later_registration_for_the_next() {
    let mut bus = vehicle("Bus 12", VehicleClass::M3, "WDB90663313456789");
    bus.copy_on = date!(2026 - 10 - 01);
    assert_eq!(bus.gaps(2027, ON), []);
    assert_eq!(
        bus.gaps(2027, date!(2027 - 10 - 02)),
        [VehicleGap::CopyOutdated]
    );
    bus.copy_on = ON;
    bus.registered_on = date!(2028 - 01 - 02);
    bus.certificate = None;
    assert_eq!(
        bus.gaps(2027, ON),
        [VehicleGap::RegisteredLater, VehicleGap::Erased]
    );
}

#[test]
fn a_number_that_is_none_is_refused_and_no_debug_output_names_anybody() {
    let certificate = |vin: &str, digit: &str| Certificate {
        holder: "Erika Mustermann".to_owned(),
        vin: vin.to_owned(),
        check_digit: digit.to_owned(),
    };
    for vin in ["M-AB 123E", "WVWZZZE1ZMP01234O", "WVWZZZE1ZMP0123456"] {
        assert_eq!(certificate(vin, "1").checked(), Err(ThgError::NotAVin));
    }
    for digit in ["", "12", "a"] {
        assert_eq!(
            certificate("WVWZZZE1ZMP012345", digit).checked(),
            Err(ThgError::NotACheckDigit)
        );
    }
    let debug = format!("{:?}", certificate("WVWZZZE1ZMP012345", "1"));
    assert!(!debug.contains("Erika") && !debug.contains("WVW"));
}

#[test]
fn estimates_announced_for_a_later_year_do_not_serve_an_earlier_one() {
    let error = VehicleClaimBuilder::new(
        EmissionValues::for_year(2026, &[]).unwrap(),
        Estimates::known(),
        date!(2026 - 11 - 01),
    )
    .unwrap_err();
    assert!(error.to_string().contains("2026"), "{error}");
}
