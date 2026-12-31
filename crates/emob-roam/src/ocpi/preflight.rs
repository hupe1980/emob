//! What an eMSP checks before it pays a partner's record.
//!
//! It runs on the OCPI document as it arrived, before [`super::inbound::from_ocpi`] converts
//! it. `emob_cdr::validate` checks a canonical CDR, and a conversion has already decided what a
//! period's end or a missing dimension means.
//!
//! It verifies no signature. [`payloads`](super::cdr::inbound_payloads) returns the signed
//! records, and `emob-eichrecht` verifies them against the key in this side's registry, never
//! the key in the document.

use emob_core::Emaid;
use ocpi_kit::types::{Number, Validate};
use ocpi_kit::v2_3_0::cdrs::CdrDimensionType;
use rust_decimal::Decimal;

use super::cdr::exact_hours;

/// How bad a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    /// Worth knowing; settlement may proceed.
    Warning,
    /// Settlement must not proceed on this record.
    Blocking,
}

/// Something wrong with a record that arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Finding {
    /// The charging periods do not sum to `total_energy`, so the partner's price cannot be
    /// reproduced from its periods.
    DoesNotConserve {
        /// What the periods add up to.
        periods: Decimal,
        /// What the record claims.
        total: Decimal,
    },
    /// `charging_periods` is empty, which OCPI's cardinality `+` forbids.
    NoPeriods,
    /// The record ends before it starts.
    EndsBeforeItStarts,
    /// A period starts outside the window the record states.
    PeriodOutsideWindow {
        /// Which period, by index.
        index: usize,
    },
    /// The periods are not in time order.
    ///
    /// OCPI has no `end` on a period, so a reader takes the next one's start. Out of order, those
    /// spans are negative.
    PeriodsOutOfOrder {
        /// The first index that goes backwards.
        index: usize,
    },
    /// `total_time` disagrees with the record's own timestamps by more than rounding explains. See
    /// [`preflight`] for the tolerance.
    DurationDisagrees {
        /// What `total_time` says, in hours.
        stated: Decimal,
        /// What `end_date_time - start_date_time` says, in hours.
        implied: Decimal,
    },
    /// More of the session was spent not charging than the session lasted.
    ParkingExceedsTotal {
        /// `total_parking_time`.
        parking: Decimal,
        /// `total_time`.
        total: Decimal,
    },
    /// The per-dimension costs do not add up to `total_cost`.
    ///
    /// A warning: each part is rounded to the currency's minor unit and the whole is rounded once,
    /// so they can lawfully differ by a minor unit.
    CostsDoNotAddUp {
        /// What the parts come to.
        parts: Decimal,
        /// What `total_cost` says.
        total: Decimal,
    },
    /// The contract identifier fails its own check digit. It still parses, and can name another
    /// driver's contract.
    ContractCheckDigit {
        /// The identifier as it arrived.
        id: String,
    },
    /// The record carries no signed metering data.
    ///
    /// This blocks a German session: a measured value may be billed only where the affected party
    /// can check it `[MessEG §33]`. [`preflight`] takes the policy as an argument.
    NoSignedData,
    /// A signed value arrived with nothing in it.
    EmptySignedValue {
        /// Which one, by index.
        index: usize,
    },
    /// `total_energy` is negative. OCPI defines no sign on a CDR's total, so this is not a draw a
    /// provider should pay for.
    NegativeEnergy {
        /// The value that arrived.
        energy: Decimal,
    },
    /// A period reports energy fed back to the grid.
    ///
    /// `ENERGY_EXPORT` is "Session Only", and `total_energy` is "Total energy charged", so the
    /// volume has no place in the record. Adding it would net a discharge against a draw
    /// `[A6 §IV.1]`, and dropping it would settle a record that reports more than it bills. It
    /// blocks, as `RoamError::ExportNotExpressible` does on the way out.
    ExportEnergyInCdr {
        /// Which period, by index.
        index: usize,
        /// How much it reports.
        energy: Decimal,
    },
    /// A non-credit record whose id is longer than the specification allows.
    ///
    /// *"Normal (non-credit) CDRs SHALL only have an ID with a maximum length
    /// of 36"* — the extra three characters are room to append to a credit.
    IdTooLongForNonCredit {
        /// How long it is.
        len: usize,
    },
    /// The record does not satisfy OCPI's own schema rules. A warning, because `ocpi-kit` decodes
    /// permissively: one string that is too long must not make a page of CDRs unreadable.
    SchemaViolation {
        /// RFC 6901 pointer to the value.
        pointer: String,
        /// What is wrong with it.
        message: String,
    },
}

impl Finding {
    /// Whether this finding blocks settlement.
    #[must_use]
    pub const fn severity(&self) -> Severity {
        match self {
            Self::DoesNotConserve { .. }
            | Self::NoPeriods
            | Self::EndsBeforeItStarts
            | Self::PeriodsOutOfOrder { .. }
            | Self::PeriodOutsideWindow { .. }
            | Self::ContractCheckDigit { .. }
            | Self::NoSignedData
            | Self::NegativeEnergy { .. }
            | Self::ExportEnergyInCdr { .. } => Severity::Blocking,
            Self::DurationDisagrees { .. }
            | Self::ParkingExceedsTotal { .. }
            | Self::CostsDoNotAddUp { .. }
            | Self::EmptySignedValue { .. }
            | Self::IdTooLongForNonCredit { .. }
            | Self::SchemaViolation { .. } => Severity::Warning,
        }
    }
}

impl core::fmt::Display for Finding {
    #[allow(clippy::too_many_lines)]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::DoesNotConserve { periods, total } => write!(
                f,
                "the charging periods sum to {periods} kWh and `total_energy` says {total}: one \
                 of the two is wrong and this side cannot say which"
            ),
            Self::NoPeriods => f.write_str(
                "the record has no charging periods, which OCPI's cardinality `+` forbids — a \
                 total with nothing behind it cannot be re-rated",
            ),
            Self::EndsBeforeItStarts => f.write_str("`end_date_time` is before `start_date_time`"),
            Self::PeriodOutsideWindow { index } => write!(
                f,
                "charging period {index} starts outside the window the record itself states"
            ),
            Self::PeriodsOutOfOrder { index } => write!(
                f,
                "charging period {index} starts before the one before it. An OCPI period has no \
                 end, so every span is derived from the next period's start — out of order, \
                 every duration in this record is wrong and nothing in it is individually invalid"
            ),
            Self::DurationDisagrees { stated, implied } => write!(
                f,
                "`total_time` says {stated} h and the record's own timestamps say {implied} h. \
                 Both are in the document and they are the same fact"
            ),
            Self::ParkingExceedsTotal { parking, total } => write!(
                f,
                "`total_parking_time` is {parking} h and `total_time` is {total} h: more of the \
                 session was spent not charging than the session lasted"
            ),
            Self::CostsDoNotAddUp { parts, total } => write!(
                f,
                "the per-dimension costs come to {parts} and `total_cost` says {total}. A minor \
                 unit of difference is rounding; more than that is a breakdown that was not \
                 computed from this total"
            ),
            Self::ContractCheckDigit { id } => write!(
                f,
                "the contract id `{id}` fails its own check digit, and it is what decides which \
                 driver this is billed to"
            ),
            Self::NoSignedData => f.write_str(
                "the record carries no signed metering data, so nothing here can be put in front \
                 of a driver who disputes it [MessEG §33]",
            ),
            Self::EmptySignedValue { index } => {
                write!(f, "signed value {index} carries no data")
            }
            Self::NegativeEnergy { energy } => write!(
                f,
                "`total_energy` is {energy}, and OCPI puts no sign convention on it — this is \
                 either a discharge nobody agreed terms for or a fault, and neither is a draw to \
                 pay for"
            ),
            Self::ExportEnergyInCdr { index, energy } => write!(
                f,
                "period {index} reports {energy} kWh fed back to the grid, which `total_energy` \
                 cannot hold: adding it would net a discharge against a draw and dropping it \
                 would settle a record while ignoring energy the record reports"
            ),
            Self::IdTooLongForNonCredit { len } => write!(
                f,
                "this is not a credit CDR and its id is {len} characters: the specification \
                 allows 36, the extra three being room to append to a credit"
            ),
            Self::SchemaViolation { pointer, message } => write!(f, "{pointer}: {message}"),
        }
    }
}

/// Everything wrong with a record that arrived.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Every finding, in the order they were checked.
    pub findings: Vec<Finding>,
}

impl Report {
    /// The findings that block settlement.
    pub fn blocking(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|finding| finding.severity() == Severity::Blocking)
    }

    /// The findings that are merely worth knowing.
    pub fn warnings(&self) -> impl Iterator<Item = &Finding> {
        self.findings
            .iter()
            .filter(|finding| finding.severity() == Severity::Warning)
    }

    /// Whether this record may be paid.
    #[must_use]
    pub fn is_settleable(&self) -> bool {
        self.blocking().next().is_none()
    }

    /// One line per finding, for an operator queue.
    pub fn reasons(&self) -> impl Iterator<Item = String> + '_ {
        self.findings.iter().map(ToString::to_string)
    }
}

/// Whether this record has to carry signed metering data to be payable.
///
/// A German session's measured value may be billed only where the affected party can check it
/// `[MessEG §33]`. Partners in other countries may settle without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SignedDataPolicy {
    /// A record without signed metering data is not payable.
    Required,
    /// Its absence is not this check's business.
    #[default]
    Optional,
}

/// Every problem with a partner's CDR at once, separated into what blocks settlement and what
/// is worth knowing. Nothing is repaired.
///
/// `total_time` may differ from the timestamps by half a second when the duration has no exact
/// decimal in hours, and must match exactly when it has one.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn preflight(cdr: &ocpi_kit::v2_3_0::Cdr, signed_data: SignedDataPolicy) -> Report {
    let mut findings = Vec::new();

    // The arithmetic
    if cdr.charging_periods.is_empty() {
        findings.push(Finding::NoPeriods);
    }

    // Both spellings of *energy drawn*. `ENERGY_IMPORT` is not permitted in a CDR, and
    // `SchemaViolation` only warns about it, so its energy has to be in the sum.
    let summed: Decimal = cdr
        .charging_periods
        .iter()
        .filter_map(|period| {
            period
                .volume(CdrDimensionType::Energy)
                .or_else(|| period.volume(CdrDimensionType::EnergyImport))
        })
        .map(Number::get)
        .sum();
    if summed != cdr.total_energy.get() {
        findings.push(Finding::DoesNotConserve {
            periods: summed,
            total: cdr.total_energy.get(),
        });
    }

    // Energy in the other direction is never added to the sum above: `total_energy` is "Total
    // energy charged" `[A6 §IV.1]`.
    for (index, period) in cdr.charging_periods.iter().enumerate() {
        if let Some(exported) = period.volume(CdrDimensionType::EnergyExport)
            && !exported.get().is_zero()
        {
            findings.push(Finding::ExportEnergyInCdr {
                index,
                energy: exported.get(),
            });
        }
    }

    if cdr.total_energy.get().is_sign_negative() && !cdr.total_energy.get().is_zero() {
        findings.push(Finding::NegativeEnergy {
            energy: cdr.total_energy.get(),
        });
    }

    // The window, and the order inside it
    if cdr.end_date_time < cdr.start_date_time {
        findings.push(Finding::EndsBeforeItStarts);
    }

    let mut previous: Option<ocpi_kit::types::DateTime> = None;
    for (index, period) in cdr.charging_periods.iter().enumerate() {
        if period.start_date_time < cdr.start_date_time
            || period.start_date_time > cdr.end_date_time
        {
            findings.push(Finding::PeriodOutsideWindow { index });
        }
        if previous.is_some_and(|earlier| period.start_date_time < earlier) {
            findings.push(Finding::PeriodsOutOfOrder { index });
        }
        previous = Some(period.start_date_time);
    }

    // The durations, which are in the document twice
    if cdr.end_date_time >= cdr.start_date_time {
        let seconds = cdr.end_date_time.unix_timestamp() - cdr.start_date_time.unix_timestamp();
        let implied = Decimal::from(seconds) / Decimal::from(3600);
        let stated = cdr.total_time.get();

        // A duration with an exact decimal has to match exactly. Any other was rounded by the
        // sender, and OCPI gives the field no scale. Half a second is this crate's own choice: it
        // admits four decimal places (wrong by at most 0.18 s) and rejects two (up to 18 s).
        let tolerance = if exact_hours(seconds).is_some() {
            Decimal::ZERO
        } else {
            Decimal::ONE / Decimal::from(2 * 3600)
        };
        if (stated - implied).abs() > tolerance {
            findings.push(Finding::DurationDisagrees {
                stated,
                implied: implied.round_dp(6).normalize(),
            });
        }
    }

    if let Some(parking) = cdr.total_parking_time
        && parking.get() > cdr.total_time.get()
    {
        findings.push(Finding::ParkingExceedsTotal {
            parking: parking.get(),
            total: cdr.total_time.get(),
        });
    }

    // The money
    let parts: Decimal = [
        cdr.total_energy_cost.as_ref(),
        cdr.total_time_cost.as_ref(),
        cdr.total_parking_cost.as_ref(),
        cdr.total_fixed_cost.as_ref(),
        cdr.total_reservation_cost.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(|price| price.after_taxes().get())
    .sum();
    let total = cdr.total_cost.after_taxes().get();
    // Only where a breakdown was sent: `total_cost` alone is allowed.
    if !parts.is_zero() && parts != total {
        findings.push(Finding::CostsDoNotAddUp { parts, total });
    }

    // The identifier that decides which driver pays
    let contract = cdr.cdr_token.contract_id.as_str();
    if let Err(emob_core::IdError::BadCheckDigit { .. }) = Emaid::parse(contract) {
        findings.push(Finding::ContractCheckDigit {
            id: contract.to_owned(),
        });
    }

    // The evidence
    match &cdr.signed_data {
        None if signed_data == SignedDataPolicy::Required => findings.push(Finding::NoSignedData),
        Some(data) => {
            for (index, value) in data.signed_values.iter().enumerate() {
                if value.signed_data.as_str().trim().is_empty() {
                    findings.push(Finding::EmptySignedValue { index });
                }
            }
            if data.signed_values.is_empty() && signed_data == SignedDataPolicy::Required {
                findings.push(Finding::NoSignedData);
            }
        }
        None => {}
    }

    // The shape
    if !cdr.is_credit()
        && cdr.id.as_str().chars().count() > ocpi_kit::v2_3_0::cdrs::NON_CREDIT_ID_MAX_LEN
    {
        findings.push(Finding::IdTooLongForNonCredit {
            len: cdr.id.as_str().chars().count(),
        });
    }

    if let Err(violations) = cdr.validate() {
        for violation in &violations {
            findings.push(Finding::SchemaViolation {
                pointer: violation.pointer.clone(),
                message: violation.message.clone(),
            });
        }
    }

    Report { findings }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocpi_kit::types::{CiString, DateTime, OcpiString};
    use ocpi_kit::v2_3_0::Price;
    use ocpi_kit::v2_3_0::cdrs::{AuthMethod, CdrDimension, CdrLocation, CdrToken, ChargingPeriod};
    use ocpi_kit::v2_3_0::locations::{ConnectorFormat, ConnectorType, GeoLocation, PowerType};
    use std::str::FromStr;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str(text).unwrap()
    }

    fn at(text: &str) -> DateTime {
        text.parse().unwrap()
    }

    fn location() -> CdrLocation {
        CdrLocation::builder()
            .id(CiString::<36>::new("loc-1").unwrap())
            .address(OcpiString::<45>::new("Hauptstraße 12").unwrap())
            .city(OcpiString::<45>::new("Berlin").unwrap())
            .country(OcpiString::<3>::new("DEU").unwrap())
            .coordinates(GeoLocation::new("52.520008", "13.404954").unwrap())
            .evse_uid(CiString::<36>::new("evse-1").unwrap())
            .evse_id(CiString::<48>::new("DE*AB7*E840*6487").unwrap())
            .connector_id(CiString::<36>::new("1").unwrap())
            .connector_standard(ConnectorType::Iec62196T2Combo)
            .connector_format(ConnectorFormat::Socket)
            .connector_power_type(PowerType::Dc)
            .build()
    }

    fn token(contract: &str) -> CdrToken {
        CdrToken::builder()
            .country_code(CiString::<2>::new("NL").unwrap())
            .party_id(CiString::<3>::new("TNM").unwrap())
            .uid(CiString::<36>::new("045F2C").unwrap())
            .token_type(ocpi_kit::v2_3_0::tokens::TokenType::Rfid)
            .contract_id(CiString::<36>::new(contract).unwrap())
            .build()
    }

    fn period(start: &str, kwh: &str, hours: &str) -> ChargingPeriod {
        ChargingPeriod::builder()
            .start_date_time(at(start))
            .dimensions(vec![
                CdrDimension::new(CdrDimensionType::Energy, Number::new(dec(kwh))),
                CdrDimension::new(CdrDimensionType::Time, Number::new(dec(hours))),
            ])
            .build()
    }

    /// A well-formed half-hour, 18.000 kWh, €8.82 gross.
    fn arriving() -> ocpi_kit::v2_3_0::Cdr {
        ocpi_kit::v2_3_0::Cdr::builder()
            .country_code(CiString::<2>::new("DE").unwrap())
            .party_id(CiString::<3>::new("ABC").unwrap())
            .id(CiString::<39>::new("cdr-1").unwrap())
            .start_date_time(at("2026-01-02T10:00:00Z"))
            .end_date_time(at("2026-01-02T10:30:00Z"))
            .cdr_token(token("NL-TNM-C00122045-K"))
            .auth_method(AuthMethod::AuthRequest)
            .cdr_location(location())
            .currency(OcpiString::<3>::new("EUR").unwrap())
            .charging_periods(vec![
                period("2026-01-02T10:00:00Z", "10.000", "0.25"),
                period("2026-01-02T10:15:00Z", "8.000", "0.25"),
            ])
            .total_cost(Price::new(Number::new(dec("8.82"))))
            .total_energy(Number::new(dec("18.000")))
            .total_time(Number::new(dec("0.5")))
            .last_updated(at("2026-01-02T10:31:00Z"))
            .build()
    }

    /// The same periods, with their energy in a dimension OCPI forbids here.
    fn with_energy_dimension(kind: CdrDimensionType) -> ocpi_kit::v2_3_0::Cdr {
        let mut cdr = arriving();
        for (period, kwh) in cdr.charging_periods.iter_mut().zip(["10.000", "8.000"]) {
            period.dimensions = vec![CdrDimension::new(kind, Number::new(dec(kwh)))];
        }
        cdr
    }

    #[test]
    fn energy_in_the_import_dimension_still_reaches_the_conservation_check() {
        // `ENERGY_IMPORT` is "Session Only", which is a warning. Its energy still counts: otherwise
        // a partner could state `total_energy: 0` beside eighteen kilowatt-hours.
        let mut lying = with_energy_dimension(CdrDimensionType::EnergyImport);
        lying.total_energy = Number::new(dec("0"));

        let report = preflight(&lying, SignedDataPolicy::Optional);
        assert!(
            !report.is_settleable(),
            "a record claiming 0 kWh beside 18 kWh of periods was payable: {:?}",
            report.reasons().collect::<Vec<_>>()
        );
        assert!(matches!(
            report.blocking().next().unwrap(),
            Finding::DoesNotConserve { .. }
        ));

        // A record whose arithmetic is coherent settles, and the wrong spelling is a warning.
        let coherent = with_energy_dimension(CdrDimensionType::EnergyImport);
        let report = preflight(&coherent, SignedDataPolicy::Optional);
        assert!(report.is_settleable());
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::SchemaViolation { .. })),
            "the deviation has to reach somebody"
        );
    }

    #[test]
    fn energy_fed_back_to_the_grid_blocks_rather_than_being_netted_or_dropped() {
        // `total_energy` is "Total energy charged", so an export volume has no place in it
        // `[A6 §IV.1]`.
        let mut discharging = arriving();
        discharging.charging_periods[0]
            .dimensions
            .push(CdrDimension::new(
                CdrDimensionType::EnergyExport,
                Number::new(dec("4.000")),
            ));

        let report = preflight(&discharging, SignedDataPolicy::Optional);
        assert!(!report.is_settleable());
        assert!(
            report
                .blocking()
                .any(|f| matches!(f, Finding::ExportEnergyInCdr { index: 0, .. })),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );

        // The draw itself is untouched: the export is refused, never subtracted.
        assert!(
            !report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::DoesNotConserve { .. }))
        );
    }

    #[test]
    fn a_well_formed_record_is_payable() {
        let report = preflight(&arriving(), SignedDataPolicy::Optional);
        assert!(
            report.is_settleable(),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
        assert_eq!(report.findings.len(), 0);
    }

    #[test]
    fn periods_that_do_not_add_up_block_payment() {
        let mut wrong = arriving();
        wrong.total_energy = Number::new(dec("20.000"));

        let report = preflight(&wrong, SignedDataPolicy::Optional);
        assert!(!report.is_settleable());
        assert!(matches!(
            report.blocking().next().unwrap(),
            Finding::DoesNotConserve { .. }
        ));
    }

    #[test]
    fn periods_out_of_order_are_caught_although_nothing_in_them_is_invalid() {
        // An OCPI period has no end, so a reader takes the next period's start. Out of order, every
        // duration is wrong.
        let mut shuffled = arriving();
        shuffled.charging_periods.swap(0, 1);

        let report = preflight(&shuffled, SignedDataPolicy::Optional);
        assert!(
            report
                .blocking()
                .any(|f| matches!(f, Finding::PeriodsOutOfOrder { index: 1 })),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_duration_that_contradicts_the_timestamps_is_reported() {
        // Both facts are in the document, and they are the same fact.
        let mut wrong = arriving();
        wrong.total_time = Number::new(dec("2.0"));

        let report = preflight(&wrong, SignedDataPolicy::Optional);
        assert!(
            report
                .warnings()
                .any(|f| matches!(f, Finding::DurationDisagrees { .. })),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_partner_rounding_a_duration_too_coarsely_is_worth_a_warning() {
        // Two decimal places on a duration in hours lose up to 18 seconds. 22 minutes are 0.36666…
        // h; `0.37` is 12 s out.
        let mut coarse = arriving();
        coarse.end_date_time = at("2026-01-02T10:22:00Z");
        coarse.total_time = Number::new(dec("0.37"));
        coarse.charging_periods = vec![period("2026-01-02T10:00:00Z", "18.000", "0.37")];

        let report = preflight(&coarse, SignedDataPolicy::Optional);
        assert!(
            report
                .warnings()
                .any(|f| matches!(f, Finding::DurationDisagrees { .. })),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_duration_rounded_because_hours_cannot_hold_it_is_not_a_disagreement() {
        // Twenty minutes are a third of an hour, and `0.3333` is the best the field allows.
        let mut twenty = arriving();
        twenty.end_date_time = at("2026-01-02T10:20:00Z");
        twenty.total_time = Number::new(dec("0.3333"));
        twenty.charging_periods = vec![period("2026-01-02T10:00:00Z", "18.000", "0.3333")];

        let report = preflight(&twenty, SignedDataPolicy::Optional);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::DurationDisagrees { .. })),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_transcribed_contract_id_does_not_get_paid() {
        // A wrong check digit would apply this payment to somebody else's contract.
        let mut wrong = arriving();
        wrong.cdr_token = token("NL-TNM-C00122045-X");

        let report = preflight(&wrong, SignedDataPolicy::Optional);
        assert!(!report.is_settleable());
        assert!(
            report
                .blocking()
                .any(|f| matches!(f, Finding::ContractCheckDigit { .. }))
        );
    }

    #[test]
    fn a_provider_scheme_in_no_grammar_is_not_a_failed_check_digit() {
        let mut own = arriving();
        own.cdr_token = token("acct-9931-2026-fleet");

        let report = preflight(&own, SignedDataPolicy::Optional);
        assert!(
            report.is_settleable(),
            "an eMSP is free to use its own scheme: {:?}",
            report.reasons().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_german_session_without_signed_data_is_not_payable() {
        let report = preflight(&arriving(), SignedDataPolicy::Required);
        assert!(!report.is_settleable());
        assert_eq!(report.blocking().next().unwrap(), &Finding::NoSignedData);

        // Elsewhere it is simply not this check's business.
        assert!(preflight(&arriving(), SignedDataPolicy::Optional).is_settleable());
    }

    #[test]
    fn a_breakdown_that_was_not_computed_from_the_total_is_worth_knowing() {
        let mut wrong = arriving();
        wrong.total_energy_cost = Some(Price::new(Number::new(dec("5.00"))));

        let report = preflight(&wrong, SignedDataPolicy::Optional);
        assert!(
            report
                .warnings()
                .any(|f| matches!(f, Finding::CostsDoNotAddUp { .. })),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
        assert!(
            report.is_settleable(),
            "a minor unit of rounding is not a reason to refuse a payment"
        );
    }

    #[test]
    fn a_record_carrying_only_a_total_is_uninformative_rather_than_inconsistent() {
        let report = preflight(&arriving(), SignedDataPolicy::Optional);
        assert!(
            !report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::CostsDoNotAddUp { .. }))
        );
    }

    #[test]
    fn every_problem_is_reported_at_once_and_nothing_is_repaired() {
        // All faults are reported at once, and none is repaired.
        let mut broken = arriving();
        broken.total_energy = Number::new(dec("-1.000"));
        broken.cdr_token = token("NL-TNM-C00122045-X");
        broken.charging_periods.clear();

        let report = preflight(&broken, SignedDataPolicy::Required);
        assert!(!report.is_settleable());

        for expected in [
            Finding::NoPeriods,
            Finding::NegativeEnergy {
                energy: dec("-1.000"),
            },
            Finding::ContractCheckDigit {
                id: "NL-TNM-C00122045-X".to_owned(),
            },
            Finding::NoSignedData,
        ] {
            assert!(
                report.findings.contains(&expected),
                "{expected} was not reported: {:?}",
                report.reasons().collect::<Vec<_>>()
            );
        }

        // The record that arrived is untouched.
        assert_eq!(broken.total_energy.get(), dec("-1.000"));
        assert!(broken.charging_periods.is_empty());
    }

    #[test]
    fn ocpis_own_schema_rules_are_reported_rather_than_swallowed() {
        // `ocpi-kit` decodes permissively, so schema violations are reported here.
        let mut empty = arriving();
        empty.charging_periods.clear();

        let report = preflight(&empty, SignedDataPolicy::Optional);
        assert!(
            report
                .findings
                .iter()
                .any(|f| matches!(f, Finding::SchemaViolation { pointer, .. }
                    if pointer == "/charging_periods")),
            "{:?}",
            report.reasons().collect::<Vec<_>>()
        );
    }
}
