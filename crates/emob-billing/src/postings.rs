//! The invoice, as bookkeeping.
//!
//! [`postings_for`] produces [`Posting`]s addressed by [`Role`], not by account: which
//! account a role is, is the operator's chart (SKR03 and SKR04 already differ). The entry
//! balances by construction ([`Postings::balances`]).
//!
//! A service maps each [`Role`] onto its chart and posts to its own ledger. Refuse a role
//! the chart cannot place: a dropped posting leaves an entry that does not balance.

use emob_core::{Currency, Money};
use rust_decimal::Decimal;

use crate::invoice::Invoice;
use crate::tax::VatCategory;

/// What an account is *for*, on a charging invoice.
///
/// These are what issuing an invoice moves. A payment or a write-off moves others.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum Role {
    /// What the buyer now owes. Debited with the gross.
    Receivable,
    /// Revenue from delivered energy.
    EnergyRevenue,
    /// Revenue from time: a charging-time rate, an occupancy fee, a session fee, a
    /// minimum charge. Kept apart from energy, so an operator can see what each earned.
    ServiceRevenue,
    /// VAT owed to **one** tax authority, at one rate.
    ///
    /// The place of supply is part of the role because one document can owe VAT in two
    /// countries: a German provider's monthly fee to a private driver is taxed in Germany
    /// `[UStG §3a(1)]`, the electricity beside it where it was drawn. Two countries can
    /// have the same rate, so the rate alone does not tell them apart.
    VatPayable {
        /// The rate, as a percentage.
        rate: Decimal,
        /// The country whose VAT this is — the place of supply the treatment
        /// concluded.
        place_of_supply: String,
    },
}

impl core::fmt::Display for Role {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Receivable => f.write_str("receivable"),
            Self::EnergyRevenue => f.write_str("energy revenue"),
            Self::ServiceRevenue => f.write_str("service revenue"),
            Self::VatPayable {
                rate,
                place_of_supply,
            } => write!(f, "VAT payable in {place_of_supply} at {rate} %"),
        }
    }
}

/// Which way an amount moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Side {
    /// Left.
    Debit,
    /// Right.
    Credit,
}

/// One movement.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Posting {
    /// Which account, by what it is for.
    pub role: Role,
    /// Which side.
    pub side: Side,
    /// How much, in the invoice's currency.
    pub amount: Decimal,
}

/// The postings one invoice makes.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Postings {
    /// The invoice number these belong to.
    pub reference: String,
    /// The day they are booked — the invoice's own issue date.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub booked_on: time::Date,
    /// The currency.
    pub currency: Currency,
    /// The movements, receivable first.
    pub postings: Vec<Posting>,
}

impl Postings {
    /// The sum of the debits.
    #[must_use]
    pub fn debits(&self) -> Money {
        self.side(Side::Debit)
    }

    /// The sum of the credits.
    #[must_use]
    pub fn credits(&self) -> Money {
        self.side(Side::Credit)
    }

    fn side(&self, side: Side) -> Money {
        Money::new(
            self.postings
                .iter()
                .filter(|posting| posting.side == side)
                .map(|posting| posting.amount)
                .sum(),
            self.currency,
        )
    }

    /// Whether the two sides are equal — the only invariant bookkeeping has.
    #[must_use]
    pub fn balances(&self) -> bool {
        self.debits() == self.credits()
    }

    /// The roles this entry touches, in posting order.
    #[must_use]
    pub fn roles(&self) -> Vec<&Role> {
        self.postings.iter().map(|posting| &posting.role).collect()
    }
}

/// The postings an invoice makes.
///
/// Debit the receivable with the amount due (BT-115); credit revenue with the taxable
/// amount and any stated rounding (BT-114), split between energy and everything else;
/// credit VAT with the tax.
///
/// The revenue is the **taxable** amount (BT-109), not the line total (BT-106): a
/// tariff's minimum or maximum is a document level charge or allowance
/// ([`DocumentAdjustment`]). Each moves the role of the largest line of the record it
/// belongs to, the choice [`emob_tariff::Adjustment::vat`] makes about the rate, or
/// service revenue where the record has no lines. A reduction is a **debit** to that
/// role, not a negative credit.
///
/// Under a reverse charge there is no tax posting: the liability is the recipient's
/// `[UStG §13b]`.
///
/// [`DocumentAdjustment`]: crate::invoice::DocumentAdjustment
#[must_use]
pub fn postings_for(invoice: &Invoice) -> Postings {
    let currency = invoice.currency;
    let mut postings = Vec::with_capacity(4);

    postings.push(Posting {
        role: Role::Receivable,
        side: Side::Debit,
        amount: invoice.payable_total().amount(),
    });

    // Revenue, split by what was sold. The split is over the *rounded* figures,
    // so the two revenue postings sum to the taxable total exactly and the
    // entry balances without a plug.
    let mut energy: Decimal = revenue(invoice, true);
    let mut service: Decimal = revenue(invoice, false);
    for adjustment in &invoice.adjustments {
        let signed = adjustment.kind.sign() * adjustment.amount;
        // Asked of the record the bound belongs to, not of the document. See
        // `dominant_is_energy`.
        if dominant_is_energy(invoice, &adjustment.cdr) {
            energy += signed;
        } else {
            service += signed;
        }
    }

    // BT-114 is outside the taxable amount and inside what is owed, so it is
    // revenue without tax: it lands on the revenue the document mostly is, and
    // the entry still balances against the receivable, which is BT-115.
    if energy.is_zero() && !service.is_zero() {
        service += invoice.payable_rounding;
    } else {
        energy += invoice.payable_rounding;
    }

    for (role, amount) in [
        (Role::EnergyRevenue, energy),
        (Role::ServiceRevenue, service),
    ] {
        if !amount.is_zero() {
            postings.push(Posting {
                role,
                // A bound that took more off a role than its lines earned is a
                // debit to it. Algebraically the same entry; legible in a
                // journal, which a negative credit is not.
                side: if amount.is_sign_negative() {
                    Side::Debit
                } else {
                    Side::Credit
                },
                amount: amount.abs(),
            });
        }
    }

    for subtotal in &invoice.tax {
        // The category without a rate, `O`, has no liability to post either.
        if let Some(rate) = subtotal.rate
            && subtotal.category == VatCategory::Standard
            && !subtotal.tax.is_zero()
        {
            postings.push(Posting {
                role: Role::VatPayable {
                    rate,
                    place_of_supply: subtotal.place_of_supply.clone(),
                },
                side: Side::Credit,
                amount: subtotal.tax,
            });
        }
    }

    // A credit note reverses the entry: every side flips and no amount changes.
    if invoice.kind.is_credit_note() {
        for posting in &mut postings {
            posting.side = match posting.side {
                Side::Debit => Side::Credit,
                Side::Credit => Side::Debit,
            };
        }
    }

    let out = Postings {
        reference: invoice.number.clone(),
        booked_on: invoice.issued_on,
        currency,
        postings,
    };
    debug_assert!(
        out.balances(),
        "an invoice's postings balance by construction"
    );
    out
}

/// One side of the revenue split, over the invoice's own line amounts.
fn revenue(invoice: &Invoice, is_energy: bool) -> Decimal {
    invoice
        .lines
        .iter()
        .filter(|line| (line.dimension == emob_tariff::Dimension::Energy) == is_energy)
        .map(|line| line.net)
        .sum()
}

/// Whether the largest line by amount **of one record** is an energy line, which decides
/// the role of that record's document level adjustment.
///
/// Asked per record, because a tariff's bound applies to one session
/// `[OCPI 2.3.0 §Tariff]`. `false` where the record has no lines.
fn dominant_is_energy(invoice: &Invoice, cdr: &emob_cdr::CdrKey) -> bool {
    invoice
        .lines
        .iter()
        .filter(|line| line.cdr.as_ref() == Some(cdr))
        .max_by_key(|line| line.net.abs())
        .is_some_and(|line| line.dimension == emob_tariff::Dimension::Energy)
}

#[cfg(test)]
mod tests {
    use emob_core::Activity;
    use emob_tariff::PriceLimit;

    use super::*;
    use crate::invoice::{Counterparty, DocumentAdjustmentKind, InvoiceBuilder};
    use crate::tax::TaxStatus;
    use rust_decimal::prelude::FromStr;
    use time::macros::date;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// An invoice with two lines at 19 %, built the ordinary way so the
    /// postings are exercised against real arithmetic rather than a literal.
    fn invoice(treatment: crate::TaxTreatment) -> Invoice {
        use emob_cdr::{Cdr, CdrKey, ChargingPeriod, Cost};
        use emob_core::{Direction, Energy, PartyId, QuarterHour};
        use emob_session::{AuthPath, Provenance};
        use emob_tariff::{
            Chargeable, Dimension, Period, PriceComponent, Tariff, TariffKind, rate,
        };
        use time::macros::datetime;

        let at = |m: i64| datetime!(2026-06-01 10:00 +2) + time::Duration::minutes(m);
        let tariff = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")).with_vat(dec("19")),
            ],
        );
        let chargeable = Chargeable::new(vec![
            Period::charging(at(0), at(30), Energy::from_kwh(dec("29.500")).unwrap()),
            Period::parked(at(30), at(60)),
        ])
        .unwrap();
        let rated = rate(&tariff, &chargeable);

        let cdr = Cdr {
            key: CdrKey {
                party: PartyId::new("DE", "ABC").unwrap(),
                id: "c-1".parse().unwrap(),
            },
            reservation: None,
            session_id: "s-1".parse().unwrap(),
            evse_id: "DE*AB7*E840*6487".parse().unwrap(),
            started_at: at(0),
            ended_at: at(60),
            auth_path: AuthPath::AdHoc,
            authorization_reference: None,
            clock: emob_core::ClockResolution::conforming(),
            // The record's own periods are the ones the price was rated from.
            periods: vec![
                ChargingPeriod {
                    quarter_hour: QuarterHour::containing(at(0)),
                    start: at(0),
                    end: at(30),
                    energy: Energy::from_kwh(dec("29.500")).unwrap(),
                    activity: Activity::Charging,
                    provenance: Provenance::Measured,
                },
                ChargingPeriod {
                    quarter_hour: QuarterHour::containing(at(30)),
                    start: at(30),
                    end: at(60),
                    energy: Energy::ZERO,
                    activity: Activity::Parked,
                    provenance: Provenance::Measured,
                },
            ],
            total_energy: Energy::from_kwh(dec("29.500")).unwrap(),
            direction: Direction::Import,
            // Signed, because a German invoice resting on measured values has to be
            // checkable `[MessEG §33]`.
            evidence: Some(emob_cdr::EvidenceRef {
                encoding_method: "OCMF".into(),
                payload_digests: vec![[1u8; 32]],
                identification_strength: emob_core::IdentificationStrength::Trusted,
                energy_billable: true,
                duration_billable: true,
                direction: Some(Direction::Import),
                compensated_loss: None,
                tariff_changes: Vec::new(),
            }),
            cost: Some(Cost {
                tariff_id: "t".parse().unwrap(),
                tariff_fingerprint: tariff.fingerprint(),
                rated,
                reservation: None,
            }),
            supersedes: None,
        };

        InvoiceBuilder::new(
            "R-1",
            date!(2026 - 07 - 01),
            (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            Counterparty::new(
                "CPO",
                "Musterstadt",
                TaxStatus::business("DE", "DE123456789"),
            ),
            Counterparty::new("Driver", "Beispielstadt", TaxStatus::consumer("DE")),
        )
        .taxed_as(treatment)
        .record(&cdr)
        .due_on(date!(2026 - 07 - 15))
        .build()
        .unwrap()
        .value
    }

    fn standard() -> crate::TaxTreatment {
        crate::TaxTreatment::stated(VatCategory::Standard, dec("19"), "DE", None)
    }

    /// A gross energy-only invoice under a tariff the caller shapes — the
    /// bounds are what these tests are about.
    fn bounded(min: Option<Decimal>, max: Option<Decimal>, kwh: &str) -> Invoice {
        use emob_cdr::{Cdr, CdrKey, ChargingPeriod, Cost};
        use emob_core::{Direction, Energy, PartyId, QuarterHour};
        use emob_session::{AuthPath, Provenance};
        use emob_tariff::{
            Chargeable, Dimension, Period, PriceComponent, Tariff, TariffKind, rate,
        };
        use time::macros::datetime;

        let at = |m: i64| datetime!(2026-06-01 10:00 +2) + time::Duration::minutes(m);
        let mut tariff = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
        );
        // `Tariff::simple` quotes gross prices, so the bounds are gross.
        tariff.min_price = min.map(PriceLimit::gross);
        tariff.max_price = max.map(PriceLimit::gross);

        let energy = Energy::from_kwh(dec(kwh)).unwrap();
        let rated = rate(
            &tariff,
            &Chargeable::new(vec![Period::charging(at(0), at(30), energy)]).unwrap(),
        );
        let cdr = Cdr {
            key: CdrKey {
                party: PartyId::new("DE", "ABC").unwrap(),
                id: "c-b".parse().unwrap(),
            },
            reservation: None,
            session_id: "s-b".parse().unwrap(),
            evse_id: "DE*AB7*E840*6487".parse().unwrap(),
            started_at: at(0),
            ended_at: at(30),
            auth_path: AuthPath::AdHoc,
            authorization_reference: None,
            clock: emob_core::ClockResolution::conforming(),
            periods: vec![ChargingPeriod {
                quarter_hour: QuarterHour::containing(at(0)),
                start: at(0),
                end: at(30),
                energy,
                activity: Activity::Charging,
                provenance: Provenance::Measured,
            }],
            total_energy: energy,
            direction: Direction::Import,
            // Signed, because a German invoice resting on measured values has to be
            // checkable `[MessEG §33]`.
            evidence: Some(emob_cdr::EvidenceRef {
                encoding_method: "OCMF".into(),
                payload_digests: vec![[1u8; 32]],
                identification_strength: emob_core::IdentificationStrength::Trusted,
                energy_billable: true,
                duration_billable: true,
                direction: Some(Direction::Import),
                compensated_loss: None,
                tariff_changes: Vec::new(),
            }),
            cost: Some(Cost {
                tariff_id: "t".parse().unwrap(),
                tariff_fingerprint: tariff.fingerprint(),
                rated,
                reservation: None,
            }),
            supersedes: None,
        };

        InvoiceBuilder::new(
            "R-2",
            date!(2026 - 07 - 01),
            (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            Counterparty::new(
                "CPO",
                "Musterstadt",
                TaxStatus::business("DE", "DE123456789"),
            ),
            Counterparty::new("Driver", "Beispielstadt", TaxStatus::consumer("DE")),
        )
        .taxed_as(standard())
        .record(&cdr)
        .due_on(date!(2026 - 07 - 15))
        .build()
        .unwrap()
        .value
    }

    #[test]
    fn a_capped_session_still_balances_and_the_cap_comes_off_the_revenue_it_belongs_to() {
        // A cap is an allowance, so BT-106 and BT-109 differ. Booking the lines would
        // credit twelve euros of revenue against ten of receivable.
        let invoice = bounded(None, Some(dec("10.00")), "29.500");
        assert_eq!(invoice.line_total().to_string(), "12.15 EUR");
        assert_eq!(invoice.taxable_total().to_string(), "8.40 EUR");
        assert_eq!(invoice.gross_total().to_string(), "10.00 EUR");

        let books = postings_for(&invoice);
        assert!(books.balances(), "{books:?}");
        assert_eq!(books.debits().to_string(), "10.00 EUR");

        // The session was energy, so the cap came off energy revenue.
        let energy = books
            .postings
            .iter()
            .find(|posting| posting.role == Role::EnergyRevenue)
            .expect("an energy session credits energy revenue");
        assert_eq!(energy.side, Side::Credit);
        assert_eq!(energy.amount, dec("8.40"), "12.15 earned, 3.75 capped back");
        assert!(
            !books.roles().contains(&&Role::ServiceRevenue),
            "nothing was sold but energy: {books:?}"
        );
    }

    #[test]
    fn a_minimum_on_a_session_that_delivered_nothing_is_its_own_line() {
        // A driver plugged in, drew nothing and owes the minimum. `BR-16` requires at
        // least one line, so the bound is the line, and the books read it as service
        // revenue.
        let invoice = bounded(Some(dec("5.95")), None, "0");
        assert_eq!(invoice.lines.len(), 1, "{:?}", invoice.lines);
        assert!(
            invoice.adjustments.is_empty(),
            "a charge cannot stand alone: {:?}",
            invoice.adjustments
        );
        assert_eq!(invoice.lines[0].unit_code(), "C62");
        assert!(invoice.lines[0].description.contains("minimum charge"));
        assert!(invoice.lines[0].reconciles());
        assert_eq!(invoice.line_total().to_string(), "5.00 EUR");
        assert_eq!(invoice.gross_total().to_string(), "5.95 EUR");
        assert!(invoice.reconciles());

        let books = postings_for(&invoice);
        assert!(books.balances(), "{books:?}");
        let service = books
            .postings
            .iter()
            .find(|posting| posting.role == Role::ServiceRevenue)
            .expect("a per-session fee is service revenue");
        assert_eq!(service.side, Side::Credit);
        assert_eq!(service.amount, dec("5.00"));

        // …and the document the standard judges is valid, which one with no
        // lines at all is not.
        let crossed =
            crate::en16931::to_en16931(&invoice, crate::en16931::Specification::Core).unwrap();
        assert!(
            crossed.value.is_valid(),
            "{:?}",
            crossed.value.reasons().collect::<Vec<_>>()
        );
    }

    /// One record on the invoice, built to order: `kwh` of energy, `minutes` of
    /// occupancy, and the tariff's own bounds.
    #[allow(clippy::too_many_arguments)]
    fn record_for(
        id: &str,
        kwh: &str,
        parked_minutes: i64,
        min: Option<Decimal>,
        max: Option<Decimal>,
    ) -> emob_cdr::Cdr {
        use emob_cdr::{Cdr, CdrKey, ChargingPeriod, Cost};
        use emob_core::{Direction, Energy, PartyId, QuarterHour};
        use emob_session::{AuthPath, Provenance};
        use emob_tariff::{
            Chargeable, Dimension, Period, PriceComponent, Tariff, TariffKind, rate,
        };
        use time::macros::datetime;

        let at = |m: i64| datetime!(2026-06-01 10:00 +2) + time::Duration::minutes(m);
        let mut tariff = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")).with_vat(dec("19")),
            ],
        );
        // `Tariff::simple` quotes gross prices, so the bounds are gross.
        tariff.min_price = min.map(PriceLimit::gross);
        tariff.max_price = max.map(PriceLimit::gross);

        let energy = Energy::from_kwh(dec(kwh)).unwrap();
        let mut periods = Vec::new();
        let mut cdr_periods = Vec::new();
        let charging_minutes = if energy.is_zero() { 0 } else { 30 };
        if charging_minutes > 0 {
            periods.push(Period::charging(at(0), at(charging_minutes), energy));
            cdr_periods.push(ChargingPeriod {
                quarter_hour: QuarterHour::containing(at(0)),
                start: at(0),
                end: at(charging_minutes),
                energy,
                activity: Activity::Charging,
                provenance: Provenance::Measured,
            });
        }
        let mut cursor = charging_minutes;
        if parked_minutes > 0 {
            let (from, to) = (at(cursor), at(cursor + parked_minutes));
            periods.push(Period::parked(from, to));
            cdr_periods.push(ChargingPeriod {
                quarter_hour: QuarterHour::containing(from),
                start: from,
                end: to,
                energy: Energy::ZERO,
                activity: Activity::Parked,
                provenance: Provenance::Measured,
            });
            cursor += parked_minutes;
        }
        let rated = rate(&tariff, &Chargeable::new(periods).unwrap());

        Cdr {
            key: CdrKey {
                party: PartyId::new("DE", "ABC").unwrap(),
                id: id.parse().unwrap(),
            },
            reservation: None,
            session_id: format!("s-{id}").parse().unwrap(),
            evse_id: "DE*AB7*E840*6487".parse().unwrap(),
            started_at: at(0),
            ended_at: at(cursor),
            auth_path: AuthPath::AdHoc,
            authorization_reference: None,
            clock: emob_core::ClockResolution::conforming(),
            periods: cdr_periods,
            total_energy: energy,
            direction: Direction::Import,
            // Signed, because a German invoice resting on measured values has to be
            // checkable `[MessEG §33]`.
            evidence: Some(emob_cdr::EvidenceRef {
                encoding_method: "OCMF".into(),
                payload_digests: vec![[1u8; 32]],
                identification_strength: emob_core::IdentificationStrength::Trusted,
                energy_billable: true,
                duration_billable: true,
                direction: Some(Direction::Import),
                compensated_loss: None,
                tariff_changes: Vec::new(),
            }),
            cost: Some(Cost {
                tariff_id: "t".parse().unwrap(),
                tariff_fingerprint: tariff.fingerprint(),
                rated,
                reservation: None,
            }),
            supersedes: None,
        }
    }

    #[test]
    fn a_bound_is_booked_against_its_own_record_and_not_against_the_month() {
        // Twenty-nine kilowatt-hours in one session, and a second session that delivered
        // nothing and sat there for half an hour under a cap. Energy dominates the
        // document; the capped record is pure occupancy, so the cap comes off service
        // revenue.
        let energy_session = record_for("c-e", "29.500", 0, None, None);
        let parked_session = record_for("c-p", "0", 30, None, Some(dec("1.00")));

        let invoice = InvoiceBuilder::new(
            "R-2",
            date!(2026 - 07 - 01),
            (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            Counterparty::new(
                "CPO",
                "Musterstadt",
                TaxStatus::business("DE", "DE123456789"),
            ),
            Counterparty::new("Driver", "Beispielstadt", TaxStatus::consumer("DE")),
        )
        .taxed_as(standard())
        .record(&energy_session)
        .record(&parked_session)
        .due_on(date!(2026 - 07 - 15))
        .build()
        .unwrap()
        .value;

        // The cap is a document level allowance on the *occupancy* record.
        let adjustment = invoice
            .adjustments
            .iter()
            .find(|a| a.kind == DocumentAdjustmentKind::Allowance)
            .expect("a cap is an allowance");
        assert_eq!(adjustment.cdr, parked_session.key);

        let books = postings_for(&invoice);
        assert!(books.balances(), "{books:?}");

        // Energy revenue is exactly what the energy session earned — the cap
        // did not reach it.
        let energy = books
            .postings
            .iter()
            .find(|posting| posting.role == Role::EnergyRevenue)
            .expect("an energy session credits energy revenue");
        let energy_line: Decimal = invoice
            .lines
            .iter()
            .filter(|line| line.cdr.as_ref() == Some(&energy_session.key))
            .map(|line| line.net)
            .sum();
        assert_eq!(energy.side, Side::Credit);
        assert_eq!(
            energy.amount, energy_line,
            "the cap belongs to the other record: {books:?}"
        );

        // …and the cap came off service revenue, which is what was capped.
        let service = books
            .postings
            .iter()
            .find(|posting| posting.role == Role::ServiceRevenue)
            .expect("the occupancy line is service revenue");
        let service_line: Decimal = invoice
            .lines
            .iter()
            .filter(|line| line.cdr.as_ref() == Some(&parked_session.key))
            .map(|line| line.net)
            .sum();
        assert_eq!(service.side, Side::Credit);
        assert_eq!(service.amount, service_line - adjustment.amount);
    }

    #[test]
    fn a_standard_rated_invoice_moves_a_receivable_revenue_and_the_vat() {
        let books = postings_for(&invoice(standard()));
        assert!(books.balances());
        // 29.5 × 0.49 = 14.455 gross → 12.15 net; 30 min at 6.00/h = 3.00 gross
        // → 2.52 net. Taxable 14.67, tax 2.79, gross 17.46.
        assert_eq!(books.debits().to_string(), "17.46 EUR");
        assert_eq!(
            books.postings,
            vec![
                Posting {
                    role: Role::Receivable,
                    side: Side::Debit,
                    amount: dec("17.46"),
                },
                Posting {
                    role: Role::EnergyRevenue,
                    side: Side::Credit,
                    amount: dec("12.15"),
                },
                Posting {
                    role: Role::ServiceRevenue,
                    side: Side::Credit,
                    amount: dec("2.52"),
                },
                Posting {
                    role: Role::VatPayable {
                        rate: dec("19"),
                        place_of_supply: "DE".to_owned(),
                    },
                    side: Side::Credit,
                    amount: dec("2.79"),
                },
            ]
        );
    }

    #[test]
    fn a_reverse_charge_moves_no_vat_account_of_ours() {
        // The books have to agree with the document. A platform that posts the
        // rate here and omits it from the invoice has a VAT return that does
        // not reconcile against anything it sent.
        let treatment = crate::TaxTreatment::stated(
            VatCategory::ReverseCharge,
            Decimal::ZERO,
            "FR",
            Some("Reverse charge".into()),
        );
        let books = postings_for(&invoice(treatment));
        assert!(books.balances());
        assert!(
            !books
                .roles()
                .iter()
                .any(|role| matches!(role, Role::VatPayable { .. })),
            "{:?}",
            books.roles()
        );
        assert_eq!(books.debits().to_string(), "14.67 EUR");
    }
}
