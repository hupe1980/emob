//! The invoice, as the European e-invoice EN 16931.
//!
//! [`to_en16931`] maps a [`crate::Invoice`] onto the standard's semantic model and
//! returns it with its [`ValidationReport`]; what the standard has no field for is
//! reported in a [`Crossing`], by JSON Pointer. [`write()`] refuses to produce a document
//! its profile rejects. The model and its rules are the `en16931` crate's.
//!
//! A caller states two things, and neither has a default: the [`Specification`] (BT-24
//! and the rules the document is judged by) and the [`Syntax`] (UBL or CII).
//!
//! # What the document carries of a session
//!
//! | Fact | Where it goes |
//! |---|---|
//! | the signed meter records | **nowhere**: no business term exists for evidence. The record is named instead, so a holder of the invoice can ask for it |
//! | the quarter-hour periods | **nowhere**: a line is a quantity and a price |
//! | the record a line came from | `BT-127`, the line's own free text |
//! | compensated cable or rectification loss | the same note, because `[REA 6-A §3.2]` names *"einem Messwert **oder einer Rechnung**"* |
//! | a rating note the **payer** is owed | `BG-1` (BT-22), coded `AAI`, one per note |
//! | a rating note only the **operator** can act on | the [`Crossing`] this returns |
//!
//! The tariff version is not on the document: the line names its record, and the record
//! names the tariff.

use emob_core::Crossing;
use en16931::invoice::{
    Code, CreditTransfer, DirectDebit, DocumentAllowanceCharge, Item, LineVat, Party,
    PaymentInstructions, PostalAddress, PriceDetails, VatBreakdown,
};
use en16931::validation::ValidationReport;
use en16931::{Date, Identifier, InvoiceAmount, Percentage, Quantity};
use rust_decimal::Decimal;

/// UNCL 4451 — *general information*, the subject code BT-21 takes for a note
/// that is neither a payment term nor a tax statement.
const GENERAL_INFORMATION: &str = "AAI";

use crate::error::BillingError;
use crate::invoice::{Counterparty, DocumentAdjustmentKind, Invoice, InvoiceLine, PaymentDetails};

/// The specification a document is written against: BT-24 and the rule set it is judged
/// by, as one argument, so a document cannot claim one profile and have been checked
/// against another.
///
/// `[UStG §14]` requires a B2B invoice to conform to Directive 2014/55/EU, which is EN
/// 16931 itself: [`Self::Core`]. `XRechnung`'s `BR-DE-*` rules are a German
/// **public-sector** specification. They demand a Leitweg-ID, a seller contact and
/// payment instructions, so a B2B invoice written as `XRechnung` can be refused for want
/// of an identifier its buyer does not have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum Specification {
    /// EN 16931 itself — the core the Directive names, and what a partner
    /// settlement and an ordinary B2B invoice are judged against.
    Core,
    /// `XRechnung` 3.0, the German public-sector CIUS.
    XRechnung,
    /// Peppol BIS Billing 3.0, for a document that crosses the Peppol network.
    PeppolBis3,
}

impl Specification {
    /// The profile in `en16931` this specification is: BT-24 and the rules it runs.
    #[must_use]
    pub fn profile(self) -> &'static en16931::Profile {
        match self {
            Self::Core => &en16931::profiles::EN16931,
            Self::XRechnung => &en16931::profiles::XRECHNUNG,
            Self::PeppolBis3 => &en16931::profiles::PEPPOL_BIS_3,
        }
    }

    /// The identifier BT-24 states.
    #[must_use]
    pub fn identifier(self) -> &'static str {
        self.profile().specification_id
    }
}

impl core::fmt::Display for Specification {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Core => "EN 16931",
            Self::XRechnung => "XRechnung 3.0",
            Self::PeppolBis3 => "Peppol BIS Billing 3.0",
        })
    }
}

/// The two syntaxes CEN/TS 16931-2 makes mandatory.
///
/// Both state the same invoice. A recipient's access point accepts one, the other or
/// either, so the caller says which.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Syntax {
    /// OASIS UBL 2.1, which the German platforms take by default.
    Ubl,
    /// UN/CEFACT CII D16B — the other mandatory one, and the payload every
    /// `ZUGFeRD` hybrid PDF carries.
    Cii,
}

impl core::fmt::Display for Syntax {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Ubl => "UBL",
            Self::Cii => "CII",
        })
    }
}

/// UNCL 1001 code 380 — a commercial invoice.
const COMMERCIAL_INVOICE: &str = "380";
/// The semantic invoice and the verdict on it.
#[derive(Debug)]
pub struct Crossed {
    /// The invoice, in EN 16931's own model.
    pub invoice: en16931::Invoice,
    /// What the rules say about it.
    pub report: ValidationReport,
}

impl Crossed {
    /// Whether the document would be accepted.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.report.is_valid()
    }

    /// One line per fatal finding, naming the business term it points at (`BT-1`,
    /// `lines[3]/BT-151`).
    pub fn reasons(&self) -> impl Iterator<Item = String> + '_ {
        self.report
            .fatal()
            .map(|finding| format!("{}: {}", finding.path, finding.message))
    }
}

/// Carry an invoice onto EN 16931's semantic model, and validate it.
///
/// `specification` depends on the recipient: [`Specification::Core`] for a partner
/// settlement or an ordinary B2B invoice `[UStG §14]`, [`Specification::XRechnung`] for a
/// German public buyer.
///
/// # Errors
///
/// [`BillingError::UnrepresentableAmount`] when a figure will not fit an EN 16931 amount,
/// which only an invoice this crate did not build can hold.
pub fn to_en16931(
    invoice: &Invoice,
    specification: Specification,
) -> Result<Crossing<Crossed>, BillingError> {
    let mut crossing = Crossing::lossless(());

    // A credit note is built as the document it reverses and then converted by
    // `en16931::Invoice::to_credit_note`. So BT-1 and BT-2 start as the cancelled
    // document's; the conversion below moves them into BG-3 and puts this document's own
    // in their place.
    let (number, issued_on) = invoice.cancels.as_ref().map_or_else(
        || (invoice.number.clone(), invoice.issued_on),
        |cancelled| (cancelled.number.clone(), cancelled.issued_on),
    );

    let mut builder = en16931::Invoice::builder(
        specification.profile(),
        number,
        date_of(issued_on, "issue date (BT-2)")?,
        COMMERCIAL_INVOICE,
        invoice.currency.as_str(),
    )
    // BT-23: billing, which is what an invoice for delivered energy is. The
    // builder sets it for the profiles that run `PEPPOL-EN16931-R001`; the core
    // states it too, so one document reads the same under every profile.
    .business_process(en16931::profiles::PEPPOL_BILLING_PROCESS)
    .seller(party(&invoice.seller, invoice.exclusive_category))
    .buyer(party(&invoice.buyer, invoice.exclusive_category));

    if let Some(terms) = &invoice.payment_terms {
        builder = builder.payment_terms(terms.clone());
    }
    if let Some(reference) = &invoice.buyer_reference {
        builder = builder.buyer_reference(reference.clone());
    }

    builder = payer_notes(invoice, builder);

    for line in &invoice.lines {
        builder = builder.line(invoice_line(invoice, line)?);
    }

    builder = adjustments(invoice, builder)?;

    // BG-23 repeats: one entry per category and rate.
    for subtotal in &invoice.tax {
        builder = builder.vat_breakdown(vat_breakdown(invoice, subtotal)?);
    }

    let totals = totals_of(invoice)?;
    let mut built = builder.totals(totals).build();
    built.invoicing_period = Some(en16931::invoice::Period {
        start: Some(date_of(
            invoice.period_from,
            "invoicing period start (BT-73)",
        )?),
        end: Some(date_of(invoice.period_to, "invoicing period end (BT-74)")?),
    });
    if let Some(due) = invoice.due_on {
        built.due_date = Some(date_of(due, "due date (BT-9)")?);
    }
    built.payment = invoice.payment.as_ref().map(payment_instructions);
    // BG-3 on the invoice that replaces a cancelled one `[UStDV §31(5)]`.
    if let Some(original) = &invoice.replaces {
        built.preceding_invoices = vec![en16931::invoice::PrecedingInvoice {
            reference: en16931::DocumentReference::new(original.number.clone()),
            issue_date: Some(date_of(
                original.issued_on,
                "preceding invoice issue date (BT-26)",
            )?),
        }];
    }

    // A `CreditNote` without `cancels` can only arrive over a wire. It gets a document
    // with no BG-3 rather than an invented reference.
    if invoice.kind.is_credit_note() {
        built = built.to_credit_note(
            invoice.number.clone(),
            date_of(invoice.issued_on, "credit note issue date (BT-2)")?,
        );
    }

    // The three facts this workspace holds and the standard has no term for.
    // Said once per document rather than once per line: ninety-six identical
    // notes are the same fact reported ninety-six times.
    crossing.note(
        "/lines",
        format!(
            "{} record(s) back these lines and EN 16931 has no business term for the signed meter \
             data behind them. The digests stay on the CDR, which is what a customer's own \
             verifier is handed under [MessEG §33]",
            invoice.records().len()
        ),
    );
    if invoice
        .lines
        .iter()
        .any(|line| line.quantity.scale() > 3 || line.unit_price.scale() > 4)
    {
        crossing.note(
            "/lines",
            "a quantity or a unit price on this invoice carries more decimals than an invoice is \
             usually read at. EN 16931 caps neither — BT-146 is an unbounded decimal and BT-129 a \
             quantity — so nothing was narrowed, and a renderer that shows two will show a price \
             that does not reproduce its own line",
        );
    }
    if invoice
        .lines
        .iter()
        .any(|line| line.base_quantity != Decimal::ONE)
    {
        crossing.note(
            "/lines",
            "a time line is stated in whole seconds against a price per 3600 of them (BT-149), \
             because a duration in hours is usually not a decimal and a rounded quantity no \
             longer reproduces its own amount. A renderer that ignores BT-149 shows a price per \
             second that is 3600 times too high",
        );
    }

    let report = en16931::validate(&built);
    Ok(crossing.map(|()| Crossed {
        invoice: built,
        report,
    }))
}

/// The invoice as an EN 16931 document, in a named specification and one of the two
/// mandatory syntaxes.
///
/// BT-24 is stamped from the profile the invoice was validated against.
///
/// ```no_run
/// # use emob_billing::en16931::{Specification, Syntax, write};
/// # fn demo(invoice: &emob_billing::Invoice) -> Result<(), emob_billing::BillingError> {
/// // A German public buyer.
/// let xml = write(invoice, Specification::XRechnung, Syntax::Ubl)?.value;
/// // A private company under `[UStG §14]`, whose access point wants CII.
/// let cii = write(invoice, Specification::Core, Syntax::Cii)?.value;
/// # let _ = (xml, cii);
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// [`BillingError`] from the crossing, or [`BillingError::NotCollectable`] carrying the
/// profile's findings when the document would be rejected.
pub fn write(
    invoice: &Invoice,
    specification: Specification,
    syntax: Syntax,
) -> Result<Crossing<String>, BillingError> {
    let crossed = to_en16931(invoice, specification)?;
    let (mut crossing, crossed) = split(crossed);

    let written = match specification {
        Specification::Core => {
            serialise::<en16931::profiles::En16931>(crossed.invoice, specification, syntax)
        }
        Specification::XRechnung => {
            serialise::<en16931::profiles::XRechnung>(crossed.invoice, specification, syntax)
        }
        Specification::PeppolBis3 => {
            serialise::<en16931::profiles::PeppolBis3>(crossed.invoice, specification, syntax)
        }
    }?;

    crossing.note(
        "/Invoice",
        format!(
            "this document is {specification} in {syntax}. The other syntax CEN/TS 16931-2 makes \
             mandatory carries the same semantic invoice, and which one a recipient's access \
             point takes is a fact about the recipient"
        ),
    );
    Ok(crossing.map(|()| written))
}

/// Prove the invoice against one profile and write it in one syntax.
///
/// `en16931_formats::write` stamps `P::PROFILE.specification_id`, so the proof and BT-24
/// cannot differ.
fn serialise<P>(
    invoice: en16931::Invoice,
    specification: Specification,
    syntax: Syntax,
) -> Result<String, BillingError>
where
    P: en16931::validation::profile::ProfileMarker,
{
    let validated =
        en16931::validation::profile::Validated::<P>::new(invoice).map_err(|rejected| {
            BillingError::NotCollectable {
                reason: format!(
                    "this invoice does not satisfy {specification}: {}",
                    rejected
                        .report()
                        .fatal()
                        .map(|finding| format!("{} {}", finding.path, finding.rule))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            }
        })?;
    Ok(match syntax {
        Syntax::Ubl => en16931_formats::write(&validated, en16931_formats::Syntax::Ubl).xml,
        Syntax::Cii => en16931_formats::write(&validated, en16931_formats::Syntax::Cii).xml,
    })
}

/// BG-22 — the totals chain, in the order `BR-CO-10` … `BR-CO-16` states it.
fn totals_of(invoice: &Invoice) -> Result<en16931::invoice::DocumentTotals, BillingError> {
    Ok(en16931::invoice::DocumentTotals {
        line_total: amount(invoice.line_total().amount(), invoice, "line total")?,
        // BT-107 / BT-108, stated only when there is one: `BR-CO-11` and
        // `BR-CO-12` make each the sum of its group, and an explicit zero on a
        // document with no allowances is a figure with nothing behind it.
        allowance_total: non_zero(invoice.allowance_total().amount())
            .map(|total| amount(total, invoice, "allowance total"))
            .transpose()?,
        charge_total: non_zero(invoice.charge_total().amount())
            .map(|total| amount(total, invoice, "charge total"))
            .transpose()?,
        taxable_total: amount(invoice.taxable_total().amount(), invoice, "taxable total")?,
        vat_total: Some(amount(invoice.tax_total().amount(), invoice, "VAT total")?),
        vat_total_accounting: None,
        gross_total: amount(invoice.gross_total().amount(), invoice, "gross total")?,
        paid: None,
        // BT-114 where the document reproduces the receipts it was built from,
        // and BT-115 is then what they said (`BR-CO-16`). See
        // `Invoice::payable_total`.
        rounding: non_zero(invoice.payable_rounding)
            .map(|rounding| amount(rounding, invoice, "rounding amount"))
            .transpose()?,
        due: amount(invoice.payable_total().amount(), invoice, "amount due")?,
    })
}

/// BG-20 / BG-21: a tariff's minimum or maximum, on the side the totals chain subtracts
/// or adds.
///
/// Stated as a positive magnitude: as a line, a cap would be a negative BT-146, which
/// `BR-27` refuses.
fn adjustments(
    invoice: &Invoice,
    mut builder: en16931::invoice::InvoiceBuilder,
) -> Result<en16931::invoice::InvoiceBuilder, BillingError> {
    for adjustment in &invoice.adjustments {
        let entry = DocumentAllowanceCharge {
            amount: amount(adjustment.amount, invoice, "allowance or charge")?,
            base_amount: None,
            percentage: None,
            vat: LineVat {
                category: Code::new(adjustment.vat_category.code()),
                rate: adjustment.vat_rate.map(Percentage::new),
            },
            reason: Some(adjustment.reason.clone()),
            reason_code: None,
        };
        builder = match adjustment.kind {
            DocumentAdjustmentKind::Allowance => builder.allowance(entry),
            DocumentAdjustmentKind::Charge => builder.charge(entry),
        };
    }
    Ok(builder)
}

/// A total worth stating: `None` for zero, which is a figure with nothing
/// behind it on a document that has no allowances or charges.
const fn non_zero(total: Decimal) -> Option<Decimal> {
    if total.is_zero() { None } else { Some(total) }
}

/// Take a crossing apart so a second stage can add to its account.
fn split<T>(crossing: Crossing<T>) -> (Crossing<()>, T) {
    let mut carrier = Crossing::lossless(());
    carrier.absorb_notes("", crossing.notes().to_vec());
    (carrier, crossing.into_value_discarding_notes())
}

fn invoice_line(
    invoice: &Invoice,
    line: &InvoiceLine,
) -> Result<en16931::InvoiceLine, BillingError> {
    // BT-152, absent under `O` — see `InvoiceLine::vat_rate`.
    let vat_rate = line.vat_rate.map(Percentage::new);
    let mut built = en16931::InvoiceLine {
        id: line.id.clone(),
        note: None,
        order_line_reference: None,
        accounting_reference: None,
        object_identifier: None,
        quantity: Quantity::new(line.quantity),
        unit_code: Code::new(line.unit_code()),
        net_amount: amount(line.net, invoice, &format!("line {}", line.id))?,
        period: Some(en16931::invoice::Period {
            start: Some(date_of(
                line.started_at.date(),
                "line period start (BT-134)",
            )?),
            end: Some(date_of(line.ended_at.date(), "line period end (BT-135)")?),
        }),
        allowances: Vec::new(),
        charges: Vec::new(),
        price: PriceDetails {
            net_price: en16931::UnitPriceAmount::new(line.unit_price),
            price_discount: None,
            gross_price: None,
            // BT-149/BT-150: "6.00 EUR per 3600 SEC". Stated only where it is
            // not one, and in the line's own unit code, which `R130` requires.
            base_quantity: (line.base_quantity != Decimal::ONE)
                .then(|| Quantity::new(line.base_quantity)),
            base_quantity_code: (line.base_quantity != Decimal::ONE)
                .then(|| Code::new(line.unit_code())),
        },
        vat: LineVat {
            category: Code::new(line.vat_category.code()),
            rate: vat_rate,
        },
        item: Item {
            name: Some(line.description.clone()),
            description: None,
            seller_identifier: None,
            buyer_identifier: None,
            standard_identifier: None,
            classification_identifiers: Vec::new(),
            origin_country: None,
            attributes: Vec::new(),
        },
    };
    // BT-127, the line's own free text, 0..1, so everything goes into one note: the
    // record the line came from; the sentence `[REA 6-A §3.2]` requires on an invoice
    // when the register contains compensated loss; and the receipt link where the driver
    // checks the signed values `[MessEG §33]`.
    let Some(key) = &line.cdr else {
        return Ok(built);
    };
    let note = line.compensated_loss.map_or_else(
        || format!("CDR {key}"),
        |loss| {
            format!(
                "CDR {key} — {loss} of this measured value is compensated cable or rectification \
                 loss and is part of the stated value [REA 6-A §3.2]"
            )
        },
    );
    built.note = Some(match &line.receipt {
        Some(receipt) => format!("{note} — Beleg: {receipt}"),
        None => note,
    });
    Ok(built)
}

/// BG-1, one entry per note the rating owed the **payer**: a quantity billed differently
/// from how it was measured, such as a block rounding, a dimension nothing priced, or a
/// line the station's clock could not resolve.
///
/// Coded `AAI`, UNCL 4451's general information, because BT-21 is what a receiving system
/// routes on. Notes only the operator can act on go to the crossing
/// (`emob_tariff::RatingNote::concerns_the_payer`).
fn payer_notes(
    invoice: &Invoice,
    mut builder: en16931::invoice::InvoiceBuilder,
) -> en16931::invoice::InvoiceBuilder {
    for note in &invoice.notes {
        let text = note
            .cdr
            .as_ref()
            .map_or_else(|| note.text.clone(), |cdr| format!("{cdr}: {}", note.text));
        builder = builder
            .note(en16931::invoice::InvoiceNote::new(text).with_subject(GENERAL_INFORMATION));
    }
    builder
}

/// One BG-23 entry, from the subtotal `crate::Invoice` already computed.
///
/// Not recomputed from the lines: `build_reconciled` has no field for the exemption
/// reason `TaxTreatment` decided.
fn vat_breakdown(
    invoice: &Invoice,
    subtotal: &crate::invoice::TaxSubtotal,
) -> Result<VatBreakdown, BillingError> {
    let mut entry = VatBreakdown {
        taxable_amount: amount(subtotal.taxable, invoice, "taxable amount")?,
        tax_amount: amount(subtotal.tax, invoice, "tax amount")?,
        category: Code::new(subtotal.category.code()),
        // `None` under `O`, the only category that states no rate: `BR-O-05`'s
        // breakdown sibling refuses the field, and zero is the field.
        // `TaxSubtotal::rate` already carries the distinction.
        rate: subtotal.rate.map(Percentage::new),
        exemption_reason: None,
        exemption_reason_code: None,
    };
    if subtotal.category.requires_exemption_reason() {
        // BT-120. `[UStG §14a]` asks for the same sentence in German law, and
        // `TaxTreatment` is where it was decided rather than invented here.
        entry
            .exemption_reason
            .clone_from(&subtotal.exemption_reason);
    }
    Ok(entry)
}

/// BG-16, from the invoice's own statement of how it will be paid.
fn payment_instructions(details: &PaymentDetails) -> PaymentInstructions {
    let mut instructions = PaymentInstructions {
        means_code: Some(Code::new(details.means_code())),
        ..PaymentInstructions::default()
    };
    match details {
        PaymentDetails::CreditTransfer { iban, holder } => {
            instructions.credit_transfers = vec![CreditTransfer {
                account_identifier: Some(iban.clone()),
                account_name: holder.clone(),
                provider_identifier: None,
            }];
        }
        PaymentDetails::DirectDebit {
            mandate_reference,
            creditor_identifier,
            debited_iban,
        } => {
            instructions.direct_debit = Some(DirectDebit {
                mandate_reference: Some(mandate_reference.clone()),
                creditor_identifier: Some(creditor_identifier.clone()),
                debited_account: Some(debited_iban.clone()),
            });
        }
    }
    instructions
}

/// A party, as the document's own tax statement permits it to be stated.
///
/// A document in category `O` may state no VAT identifier at all, neither BT-31, BT-63
/// nor BT-48 (`BR-O-02`), so it is left off here. `O` never shares a document (`BR-O-11`
/// … `BR-O-14`), so the question is asked of the document:
/// [`Invoice::exclusive_category`].
fn party(counterparty: &Counterparty, exclusive: bool) -> Party {
    let identifiers_allowed = !exclusive;
    Party {
        name: Some(counterparty.name.clone()),
        trading_name: None,
        identifiers: Vec::new(),
        legal_registration: counterparty
            .legal_registration
            .as_ref()
            .map(|(identifier, scheme)| {
                scheme.as_ref().map_or_else(
                    || Identifier::new(identifier.clone()),
                    |scheme| Identifier::schemed(identifier.clone(), scheme.clone()),
                )
            }),
        vat_identifier: identifiers_allowed
            .then(|| counterparty.tax.vat_identifier.clone())
            .flatten(),
        tax_registration: None,
        additional_legal_information: None,
        electronic_address: counterparty
            .electronic_address
            .as_ref()
            .map(|(address, scheme)| Identifier::schemed(address.clone(), scheme.clone())),
        address: PostalAddress {
            line1: counterparty.street.clone(),
            city: Some(counterparty.city.clone()),
            post_code: counterparty.post_code.clone(),
            country: Some(Code::new(counterparty.country.to_ascii_uppercase())),
            ..PostalAddress::default()
        },
        contact: counterparty.contact.as_ref().map_or_else(
            en16931::invoice::Contact::default,
            |contact| en16931::invoice::Contact {
                name: Some(contact.name.clone()),
                phone: Some(contact.phone.clone()),
                email: Some(contact.email.clone()),
            },
        ),
    }
}

/// A calendar day, through `en16931`'s own `time` conversion.
///
/// `en16931::Date` bounds the year to four digits. A date that does not fit is refused,
/// never replaced: `1970-01-01` would be a valid BT-2 that no validator objects to.
fn date_of(date: time::Date, what: &str) -> Result<Date, BillingError> {
    Date::try_from(date).map_err(|_| BillingError::UnrepresentableDate {
        what: what.to_owned(),
        date: date.to_string(),
    })
}

fn amount(value: Decimal, invoice: &Invoice, what: &str) -> Result<InvoiceAmount, BillingError> {
    InvoiceAmount::try_from(value).map_err(|_| BillingError::UnrepresentableAmount {
        what: what.to_owned(),
        amount: value,
        currency: invoice.currency,
    })
}

#[cfg(test)]
mod tests {
    use super::{Date, date_of};
    use crate::error::BillingError;

    #[test]
    fn a_date_the_standard_cannot_state_is_refused_rather_than_replaced() {
        // `time` reaches back before the common era; EN 16931 bounds the year to
        // `0..=9999`.
        let before_the_era = time::Date::from_calendar_date(-44, time::Month::March, 15)
            .expect("a `time` date outside EN 16931's four-digit year");
        let err = date_of(before_the_era, "issue date (BT-2)").unwrap_err();
        assert!(
            matches!(err, BillingError::UnrepresentableDate { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("issue date (BT-2)"), "{err}");

        // …and an ordinary date crosses untouched.
        let ordinary = time::Date::from_calendar_date(2026, time::Month::July, 1).unwrap();
        assert_eq!(
            date_of(ordinary, "issue date (BT-2)").unwrap(),
            Date::new(2026, 7, 1).unwrap()
        );
    }
}
