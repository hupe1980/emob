//! The authority's forms: the rows to paste into them, and the cover's sums.
//!
//! The forms are mandatory `[BAnz AT 25.07.2025 B5]` and are spreadsheets the
//! authority supplies. [`points_csv`] has the columns of "Auflistung
//! Ladeeinrichtungen" (version 3.0, 17.06.2026), [`vehicles_csv`] those of
//! "Auflistung der Fahrzeuge" (version 1.6, 20.10.2026), each under one line of
//! headings. Semicolons, decimal commas and `tt.mm.jjjj`, as a German
//! spreadsheet reads them. No quantity is rounded: neither the form nor its
//! notes state a rule.

use rust_decimal::Decimal;
use time::Date;

use crate::announced::RenewableSource;
use crate::claim::Claim;
use crate::factors::VehicleClass;
use crate::vehicles::VehicleClaim;

/// The most lines the "bis 5 000" forms take; above it the "über 5 000" ones
/// are mandatory `[BAnz AT 25.07.2025 B5]`.
pub const SMALL_FORM: usize = 5_000;

/// Columns A to S.
pub const POINT_COLUMNS: [&str; 19] = [
    "Nummer",
    "Name des Betreibers",
    "Ladeeinrichtungs-ID",
    "EVSE-ID",
    "Eigenerklärung Mess- und Eichrecht",
    "Nennleistung (kW)",
    "Straße",
    "Hausnummer",
    "Adresszusatz",
    "Postleitzahl",
    "Ort",
    "Beginn der Entnahme",
    "Ende der Entnahme",
    "Aus dem Stromnetz (MWh)",
    "Eingesetzte erneuerbare Energie",
    "Direkt von EE-Anlage (MWh)",
    "Nachweisnummer",
    "Datum der Vereinbarung",
    "Anmerkungen",
];

/// Columns A to I. K calculates itself.
pub const VEHICLE_COLUMNS: [&str; 9] = [
    "Nummer",
    "Name des Inhabers der Zulassungsbescheinigung",
    "Datum der Zulassung",
    "Fahrzeug-Identifizierungsnummer",
    "Prüfziffer",
    "Antriebsart (Elektro)",
    "Fahrzeugklasse",
    "Datum der Vereinbarung",
    "Anmerkungen",
];

/// The rows of a `[38k §6]` notification.
#[must_use]
pub fn points_csv(claim: &Claim) -> String {
    let mut csv = line(&POINT_COLUMNS.map(str::to_owned));
    for (index, record) in claim.records.iter().enumerate() {
        let (source, direct, proof) =
            record
                .direct
                .as_ref()
                .map_or_else(Default::default, |direct| {
                    (
                        direct.source.form_word().to_owned(),
                        german_number(record.direct_mwh()),
                        text(&direct.proof),
                    )
                });
        csv.push_str(&line(&[
            (index + 1).to_string(),
            text(&claim.operator.name),
            text(&record.register_id),
            text(&record.evse_id.to_string()),
            "Ja".to_owned(),
            german_number(record.rated_power_kw),
            text(&record.address.street),
            text(&record.address.house_number),
            String::new(),
            text(&record.address.postal_code),
            text(&record.address.city),
            german_date(record.from),
            german_date(record.to),
            german_number(record.grid_mwh()),
            source,
            direct,
            proof,
            claim
                .operator
                .designated_on
                .map(german_date)
                .unwrap_or_default(),
            String::new(),
        ]));
    }
    csv
}

/// The rows of a `[38k §7]` notification. It names people: hand it to nobody
/// but the authority.
#[must_use]
pub fn vehicles_csv(claim: &VehicleClaim) -> String {
    let mut csv = line(&VEHICLE_COLUMNS.map(str::to_owned));
    let certified = claim
        .vehicles
        .iter()
        .filter_map(|v| v.certificate.as_ref().map(|c| (v, c)));
    for (index, (vehicle, certificate)) in certified.enumerate() {
        csv.push_str(&line(&[
            (index + 1).to_string(),
            text(&certificate.holder),
            german_date(vehicle.registered_on),
            text(&certificate.vin),
            certificate.check_digit.clone(),
            "ja".to_owned(),
            vehicle.class.form_word().to_owned(),
            vehicle.designated_on.map(german_date).unwrap_or_default(),
            String::new(),
        ]));
    }
    csv
}

/// One line of a cover sheet.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CoverLine {
    /// The form's word for it.
    pub what: String,
    /// How many points or vehicles.
    pub count: usize,
    /// Their energy, in `MWh`.
    pub mwh: Decimal,
}

/// The cover sheet's sums for points: grid, each renewable source, the total.
#[must_use]
pub fn points_cover(claim: &Claim) -> Vec<CoverLine> {
    let mut lines = vec![CoverLine {
        what: "Stromnetz".to_owned(),
        count: claim.records.len(),
        mwh: claim
            .records
            .iter()
            .map(super::claim::PointRecord::grid_mwh)
            .sum(),
    }];
    lines.extend(RenewableSource::ALL.map(|source| {
        let from: Vec<_> = claim
            .records
            .iter()
            .filter(|r| r.direct.as_ref().is_some_and(|d| d.source == source))
            .collect();
        CoverLine {
            what: source.form_word().to_owned(),
            count: from.len(),
            mwh: from.iter().map(|r| r.direct_mwh()).sum(),
        }
    }));
    lines.push(CoverLine {
        what: "Gesamt".to_owned(),
        count: claim.records.len(),
        mwh: claim.megawatt_hours(),
    });
    lines
}

/// The cover sheet's sums for vehicles: each class present, and the total.
#[must_use]
pub fn vehicles_cover(claim: &VehicleClaim) -> Vec<CoverLine> {
    let mut lines: Vec<CoverLine> = VehicleClass::ALL
        .into_iter()
        .filter_map(|class| {
            let count = claim.vehicles.iter().filter(|v| v.class == class).count();
            (count > 0).then(|| CoverLine {
                what: class.form_word().to_owned(),
                count,
                mwh: crate::claim::mwh(claim.estimates.of(class) * Decimal::from(count)),
            })
        })
        .collect();
    lines.push(CoverLine {
        what: "Gesamt".to_owned(),
        count: claim.vehicles.len(),
        mwh: claim.megawatt_hours(),
    });
    lines
}

fn line(cells: &[String]) -> String {
    let mut line = cells.join(";");
    line.push_str("\r\n");
    line
}

/// Text in a cell: quoted where it must be, and never a formula.
fn text(value: &str) -> String {
    let mut value: String = value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    value = value.trim().to_owned();
    if value.starts_with(['=', '+', '-', '@']) {
        value.insert(0, '\'');
    }
    if value.contains([';', '"']) {
        return format!("\"{}\"", value.replace('"', "\"\""));
    }
    value
}

/// `0,063333`: exact, a decimal comma, no grouping.
fn german_number(value: Decimal) -> String {
    value.normalize().to_string().replace('.', ",")
}

fn german_date(day: Date) -> String {
    format!(
        "{:02}.{:02}.{:04}",
        day.day(),
        u8::from(day.month()),
        day.year()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_is_never_a_formula_and_never_two_cells() {
        assert_eq!(text("=HYPERLINK(1)"), "'=HYPERLINK(1)");
        assert_eq!(text("\t@cmd"), "'@cmd");
        assert_eq!(text("Hof; \"Nord\""), "\"Hof; \"\"Nord\"\"\"");
        assert_eq!(text("Am\r\nHafen"), "Am  Hafen");
        assert_eq!(text("01067"), "01067");
    }

    #[test]
    fn a_number_is_written_as_a_german_spreadsheet_reads_it() {
        assert_eq!(german_number(Decimal::new(63_333_000, 9)), "0,063333");
        assert_eq!(german_number(Decimal::from(150)), "150");
        assert_eq!(german_number(Decimal::ZERO), "0");
    }
}
