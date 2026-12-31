//! The invoice: a month of rated records, as one document that adds up.
//!
//! One rated line of one record is one invoice line, naming the session, the point and
//! the window it came from. A tiered session has one energy line per price.
//!
//! # Rounding
//!
//! A rated CDR carries exact, unrounded amounts. An invoice amount is a number in the
//! currency's minor unit, so this module rounds, **once, at the line**: the standard's
//! totals are sums of the rounded lines, `BT-106 = Σ BT-131` (`BR-CO-10`) and
//! `BT-116 = Σ BT-131` per category (`BR-S-08`).
//!
//! - **Basis.** The line amount (BT-131) and the item price (BT-146) are net. A tariff
//!   quoted gross has both converted at the same rate before rounding, so the price
//!   reproduces the amount (`PEPPOL-EN16931-R120`).
//! - **Unit.** Twenty-five minutes is `0.41666…` h, so a time line counts seconds:
//!   `1500 SEC` at `6.00 EUR per 3600 SEC` (BT-149), and
//!   `BT-131 = BT-129 × BT-146 ÷ BT-149` is exact.
//! - **Difference.** The taxable amount can differ from what the records came to by at
//!   most a minor unit per line. [`Invoice::rounding_residual`] is the difference,
//!   [`Invoice::exact_taxable_total`] what the records came to, and the [`Crossing`] the
//!   builder returns names each record the document does not reproduce. The invoice is
//!   the authoritative figure.
//!
//! # Minimum and maximum
//!
//! `[OCPI 2.3.0 §Tariff]`'s `min_price` and `max_price` move a session's total without
//! changing what was delivered. As a line, a cap would be a negative BT-146, which
//! `BR-27` refuses. They are document level allowances or charges (BG-20, BG-21),
//! positive amounts the totals chain subtracts or adds:
//! `BT-109 = BT-106 − BT-107 + BT-108` (`BR-CO-13`). See [`DocumentAdjustment`].

mod line_credit;

use emob_cdr::{Cdr, CdrKey, CdrLedger, Cost};
use emob_core::{Crossing, Currency, Energy, Money, TimeZone};
use emob_tariff::{Dimension, Rated};
use rust_decimal::Decimal;

use crate::error::BillingError;
use crate::tax::{TaxStatus, TaxTreatment, VatCategory, VatRates};

/// Percent, as a decimal.
const HUNDRED: Decimal = Decimal::from_parts(100, 0, 0, false, 0);

/// A party on an invoice: the postal fields EN 16931 makes mandatory (`BR-08`…`BR-11`: a
/// city, a post code and a country on both sides) plus the tax facts.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Counterparty {
    /// The legal name — BT-27 for the seller, BT-44 for the buyer.
    pub name: String,
    /// The street line, when there is one.
    pub street: Option<String>,
    /// The city. Mandatory for both parties.
    pub city: String,
    /// The post code.
    pub post_code: Option<String>,
    /// The ISO 3166-1 alpha-2 country code. Mandatory for both parties.
    pub country: String,
    /// The electronic address and its EAS scheme — BT-34/BT-49, which
    /// `XRechnung`'s `BR-DE-*` make mandatory and the CEN core does not.
    pub electronic_address: Option<(String, String)>,
    /// The legal registration identifier and its scheme: BT-30 for the seller, BT-47 for
    /// the buyer. A German operator's `HRB` entry.
    ///
    /// Optional in general and required of the seller on an outside-scope invoice:
    /// `BR-CO-26` wants BT-29, BT-30 or BT-31 to identify the supplier, and `BR-O-02`
    /// forbids BT-31 there. See [`Counterparty::registered_as`].
    pub legal_registration: Option<(String, Option<String>)>,
    /// A person to ask: BG-6 / BG-9, and its three terms.
    ///
    /// Optional in the CEN core and **mandatory on the seller** in `XRechnung`: `BR-DE-2`
    /// requires the group and `BR-DE-5`…`-7` a name, a telephone number and an email
    /// address.
    pub contact: Option<Contact>,
    /// What this party is, for tax.
    pub tax: TaxStatus,
}

/// A person to ask about an invoice — BG-6 / BG-9.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Contact {
    /// BT-41 / BT-56 — the contact point.
    pub name: String,
    /// BT-42 / BT-57 — a telephone number.
    pub phone: String,
    /// BT-43 / BT-58 — an email address.
    pub email: String,
}

impl Counterparty {
    /// A party with the three fields EN 16931 requires of every one.
    #[must_use]
    pub fn new(name: impl Into<String>, city: impl Into<String>, tax: TaxStatus) -> Self {
        Self {
            name: name.into(),
            street: None,
            city: city.into(),
            country: tax.country.to_ascii_uppercase(),
            post_code: None,
            electronic_address: None,
            legal_registration: None,
            contact: None,
            tax,
        }
    }

    /// The same party, with a street and a post code.
    #[must_use]
    pub fn at(mut self, street: impl Into<String>, post_code: impl Into<String>) -> Self {
        self.street = Some(street.into());
        self.post_code = Some(post_code.into());
        self
    }

    /// The same party, reachable at an electronic address under an EAS scheme.
    #[must_use]
    pub fn reachable_at(mut self, address: impl Into<String>, scheme: impl Into<String>) -> Self {
        self.electronic_address = Some((address.into(), scheme.into()));
        self
    }

    /// The same party, with the legal registration identifier BT-30 / BT-47 carries: a
    /// German operator's `HRB` entry, optionally under a scheme.
    ///
    /// Required of the seller on an outside-scope invoice (`BR-O-02`, `BR-CO-26`).
    #[must_use]
    pub fn registered_as(mut self, identifier: impl Into<String>, scheme: Option<String>) -> Self {
        self.legal_registration = Some((identifier.into(), scheme));
        self
    }

    /// The same party, with the contact `BR-DE-2` requires of a seller, all three terms
    /// together (`BR-DE-5`, `-6` and `-7`).
    #[must_use]
    pub fn contactable(
        mut self,
        name: impl Into<String>,
        phone: impl Into<String>,
        email: impl Into<String>,
    ) -> Self {
        self.contact = Some(Contact {
            name: name.into(),
            phone: phone.into(),
            email: email.into(),
        });
        self
    }
}

/// How an invoice will be paid: BG-16, and the one sub-group it carries.
///
/// Mandatory in `XRechnung` (`BR-DE-1`) and optional in the CEN core. `Debug` masks the
/// IBAN and the account holder.
#[derive(Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PaymentDetails {
    /// BG-17 — the buyer transfers to this account. UNCL 4461 code 58, SEPA
    /// credit transfer.
    CreditTransfer {
        /// BT-84 — the IBAN the money goes to.
        iban: String,
        /// BT-85 — the account name.
        holder: Option<String>,
    },
    /// BG-19: the seller collects. UNCL 4461 code 59, SEPA direct debit.
    ///
    /// The three terms `BR-DE-30`, `BR-DE-31` and `PEPPOL-EN16931-R061` require.
    DirectDebit {
        /// BT-89 — the mandate the debtor signed.
        mandate_reference: String,
        /// BT-90 — the creditor identifier the collection is made under.
        creditor_identifier: String,
        /// BT-91 — the account to be debited.
        debited_iban: String,
    },
}

impl core::fmt::Debug for PaymentDetails {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let iban = crate::payment::mask_iban;
        match self {
            Self::CreditTransfer {
                iban: account,
                holder,
            } => f
                .debug_struct("CreditTransfer")
                .field("iban", &iban(account))
                .field("holder", &holder.as_ref().map(|_| "…"))
                .finish(),
            Self::DirectDebit {
                mandate_reference,
                creditor_identifier,
                debited_iban,
            } => f
                .debug_struct("DirectDebit")
                .field("mandate_reference", mandate_reference)
                .field("creditor_identifier", creditor_identifier)
                .field("debited_iban", &iban(debited_iban))
                .finish(),
        }
    }
}

impl PaymentDetails {
    /// The UNCL 4461 code — BT-81.
    #[must_use]
    pub const fn means_code(&self) -> &'static str {
        match self {
            Self::CreditTransfer { .. } => "58",
            Self::DirectDebit { .. } => "59",
        }
    }
}

/// One line of an invoice: one dimension of one record at one price.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct InvoiceLine {
    /// The line's identifier on the document — BT-126. `"3.2"` is the second
    /// priced dimension of the third record.
    pub id: String,
    /// BT-126 on the preceding invoice for a monetary line adjustment.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub adjusts: Option<String>,
    /// The metered record, absent for an independent subscription.
    pub cdr: Option<CdrKey>,
    /// What it charges for.
    pub dimension: Dimension,
    /// A one-line description of the session, for a human reading the invoice.
    pub description: String,
    /// The window the record covers.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub started_at: time::OffsetDateTime,
    /// …and where it ends.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub ended_at: time::OffsetDateTime,
    /// How much, in the line's own unit (BT-129): kilowatt-hours, **whole seconds** for
    /// the two time dimensions, one for a session fee.
    ///
    /// Seconds, because a duration in hours is usually not a decimal. The price stays per
    /// hour; [`Self::base_quantity`] reconciles the two.
    pub quantity: Decimal,
    /// The item **net** price (BT-146): the price of one unit excluding VAT, in the unit
    /// the tariff quotes (per kWh, per **hour**, per session).
    ///
    /// A tariff quoting `0.49` gross at 19 % states `0.411764…` here, stripped at the
    /// same rate as the line's amount and at full precision: rounding it would break
    /// `BT-131 = BT-129 × BT-146 ÷ BT-149`.
    pub unit_price: Decimal,
    /// How many of [`Self::quantity`]'s units one [`Self::unit_price`] buys: BT-149, the
    /// item price base quantity, in the same unit code (BT-150).
    ///
    /// `3600` for a time line ("6.00 EUR per 3600 SEC") and `1` otherwise.
    pub base_quantity: Decimal,
    /// The rate this line is taxed at (BT-152), and `None` where the category states
    /// none.
    ///
    /// The component's own rate where the tariff states one, because EN 16931 wants the
    /// taxable amount per rate; else the supply's rate.
    ///
    /// Zero under a category that levies no tax and still states a rate (`BR-AE-5` and
    /// its siblings). `None` under `O`, where `BR-O-05` refuses BT-152 even at zero.
    pub vat_rate: Option<Decimal>,
    /// The VAT category this line's supply falls in (BT-151).
    ///
    /// On the line, because one document can carry two: electricity beside a
    /// subscription, which is a separate supply of services (C-60/23).
    pub vat_category: VatCategory,
    /// The line's net amount, rounded to the currency's minor unit (BT-131).
    pub net: Decimal,
    /// What the rated line came to exactly, in the invoice's basis, before rounding. The
    /// difference to [`Self::net`] is the line's residual.
    pub exact_net: Decimal,
    /// Energy inside this line's measured value that the meter **compensated**: cable
    /// resistance, or the rectification a DC station metered on the AC side of
    /// `[OCMF Tab. 7, CL]`.
    ///
    /// Nothing is subtracted: the compensation is already inside the register the session
    /// billed. The document has to say so `[REA 6-A §3.2]`:
    ///
    /// > Die von einem Messwert **oder einer Rechnung** Betroffenen sind in
    /// > geeigneter Weise darauf hinzuweisen, dass die … Energie für die
    /// > Gleichrichtung … Bestandteil des angegebenen Messwerts ist.
    ///
    /// It comes from the signed record and becomes part of BT-127. Set on energy lines
    /// only.
    pub compensated_loss: Option<Energy>,
    /// Where the driver checks the session this line bills: the receipt `csmsd` serves,
    /// when the record arrived with one.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub receipt: Option<String>,
}

impl InvoiceLine {
    /// The UN/ECE Recommendation 20 unit for BT-130. Monetary line adjustments
    /// use one count (C62). Earlier supply lines use their billed dimension.
    #[must_use]
    pub const fn unit_code(&self) -> &'static str {
        if self.adjusts.is_some() {
            "C62"
        } else {
            unit_code(self.dimension)
        }
    }

    /// Whether the line's own numbers reproduce its exact net:
    /// `BT-129 × BT-146 ÷ BT-149`, the identity BT-131 is derived from
    /// (`PEPPOL-EN16931-R120`).
    ///
    /// True by construction; [`Invoice::reconciles`] asks it again because an [`Invoice`]
    /// can be deserialised from elsewhere.
    #[must_use]
    pub fn reconciles(&self) -> bool {
        self.quantity * self.unit_price / self.base_quantity == self.exact_net
    }
}

/// A periodic fee an e-mobility provider charges its own driver.
///
/// A service of its own, charged *"regardless of whether the user actually purchased
/// electricity during the relevant period"* (C-60/23). It has no record behind it and
/// rests on no measured value, so `[MessEG §33]` asks nothing of it.
///
/// The amount is **net**, as BT-131 is.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Subscription {
    /// What it is, in words a driver recognises — BT-153.
    pub description: String,
    /// The net amount for the period.
    pub net: Decimal,
    /// The first day it covers — BT-134.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub from: time::Date,
    /// …and the last — BT-135.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub to: time::Date,
}

impl Subscription {
    /// A fee for one period.
    #[must_use]
    pub fn new(
        description: impl Into<String>,
        net: Decimal,
        from: time::Date,
        to: time::Date,
    ) -> Self {
        Self {
            description: description.into(),
            net,
            from,
            to,
        }
    }
}

/// Whether a document-level adjustment reduces or increases the taxable
/// amount — BG-20 or BG-21.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum DocumentAdjustmentKind {
    /// BG-20: a document level **allowance**, which reduces BT-109.
    Allowance,
    /// BG-21: a document level **charge**, which increases it.
    Charge,
}

impl DocumentAdjustmentKind {
    /// The sign this side contributes to a taxable amount — and to the revenue
    /// the books credit, which is the same figure.
    #[must_use]
    pub const fn sign(self) -> Decimal {
        match self {
            Self::Allowance => Decimal::NEGATIVE_ONE,
            Self::Charge => Decimal::ONE,
        }
    }
}

/// A tariff's minimum or maximum, as the document states it: BG-20 / BG-21.
///
/// A bound is a positive magnitude the totals chain subtracts or adds (`BR-CO-11`,
/// `BR-CO-13`); as a line, a cap would be a negative BT-146, which `BR-27` refuses.
///
/// The amount is the difference between what the record's lines state on the document and
/// what the bound says the record comes to, both rounded to the minor unit. Rounding the
/// exact difference instead can miss a cap by a cent.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DocumentAdjustment {
    /// Which side of the totals chain it sits on.
    pub kind: DocumentAdjustmentKind,
    /// Which record's bound this is.
    pub cdr: CdrKey,
    /// BT-92 / BT-99: the amount, always a **positive** magnitude.
    pub amount: Decimal,
    /// What it came to exactly, before the document rounded it.
    pub exact_amount: Decimal,
    /// BT-95 / BT-102: the category it falls in.
    ///
    /// One allowance sits in one category `[BR-S-08]`, chosen by
    /// `emob_tariff::Adjustment::vat`.
    pub vat_category: VatCategory,
    /// BT-96 / BT-103 — the rate it is taxed at, absent under the one category
    /// that states none. See [`InvoiceLine::vat_rate`].
    pub vat_rate: Option<Decimal>,
    /// BT-97 / BT-104 — the reason, in words.
    pub reason: String,
}

/// The UN/ECE Recommendation 20 unit code a dimension is measured in.
///
/// `KWH` for energy, `C62` (one, a dimensionless count) for a session fee, and `SEC` for
/// the two time dimensions ([`InvoiceLine::base_quantity`]).
#[must_use]
pub const fn unit_code(dimension: Dimension) -> &'static str {
    match dimension {
        Dimension::Energy => "KWH",
        Dimension::Time | Dimension::ParkingTime => "SEC",
        Dimension::Flat => "C62",
    }
}

/// One VAT category of an invoice — BG-23.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TaxSubtotal {
    /// The category — BT-118.
    pub category: VatCategory,
    /// The rate (BT-119), and `None` under `O`, which states none
    /// ([`InvoiceLine::vat_rate`]).
    pub rate: Option<Decimal>,
    /// The taxable amount: the sum of the lines in this category — BT-116.
    pub taxable: Decimal,
    /// The tax on it — BT-117.
    pub tax: Decimal,
    /// Why this category levies no tax (BT-120, a field of BG-23).
    pub exemption_reason: Option<String>,
    /// Where this category's supply is taxed.
    ///
    /// Not an EN 16931 field: the conclusion [`TaxTreatment::decide`] and
    /// [`TaxTreatment::decide_service`] reached, kept so that a reader can check the rate
    /// against its country.
    pub place_of_supply: String,
}

/// What a billing document is: BT-3, and the UBL root element.
///
/// EN 16931 states a credit note's amounts as **positive** figures and carries the
/// direction in the document type. Negated amounts would fail `BR-S-08` and `BR-27`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum DocumentKind {
    /// A commercial invoice — UNCL 1001 code `380`. The default, because every
    /// document [`InvoiceBuilder`] assembles from rated records is one.
    #[default]
    Invoice,
    /// A credit note — UNCL 1001 code `381`, a German *Stornorechnung*.
    CreditNote,
}

impl DocumentKind {
    /// Whether this document reverses another.
    #[must_use]
    pub const fn is_credit_note(self) -> bool {
        matches!(self, Self::CreditNote)
    }
}

impl core::fmt::Display for DocumentKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(match self {
            Self::Invoice => "invoice",
            Self::CreditNote => "credit note",
        })
    }
}

/// The preceding invoice a document refers to (BG-3): its number, BT-25, and its issue
/// date, BT-26. `BR-55` requires BT-25 to have content, so the two come together.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Cancelled {
    /// BT-25 — the preceding invoice number.
    pub number: String,
    /// BT-26 — the day it was issued.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub issued_on: time::Date,
}
/// Something the rating had to report that **the payer is entitled to read**: a quantity
/// billed differently from how it was measured `[AFIR Art. 5(4)]`, `[PAngV]`.
///
/// It names its record, because a month's invoice carries many. It becomes a BG-1 invoice
/// note (BT-22) under the UNCL 4451 subject code for general information.
///
/// A note only the operator can act on stays on the [`Crossing`] the build returns
/// ([`emob_tariff::RatingNote::concerns_the_payer`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DocumentNote {
    /// Which record it is about; `None` for a note about the document, such as why a
    /// `Stornorechnung` was issued.
    pub cdr: Option<CdrKey>,
    /// What the rating, or the issuer, said.
    pub text: String,
}

impl DocumentNote {
    /// A note about one record.
    #[must_use]
    pub fn about(cdr: CdrKey, text: impl Into<String>) -> Self {
        Self {
            cdr: Some(cdr),
            text: text.into(),
        }
    }

    /// A note about the document as a whole.
    #[must_use]
    pub fn on_the_document(text: impl Into<String>) -> Self {
        Self {
            cdr: None,
            text: text.into(),
        }
    }
}

/// An invoice for a period or a credit note referencing a preceding invoice.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Invoice {
    /// Whether the document issues a charge or credits an earlier invoice.
    ///
    /// The amounts are positive either way; BT-3 says what they mean. See
    /// [`Invoice::cancellation`].
    pub kind: DocumentKind,
    /// BG-3: the preceding invoice on a full or partial credit.
    ///
    /// `None` on an invoice, always `Some` on a credit note this crate built.
    pub cancels: Option<Cancelled>,
    /// BG-3: the cancelled invoice this one replaces.
    ///
    /// A document that corrects an invoice has to refer to it specifically and
    /// unambiguously `[UStDV §31(5)]`. The replacement is a complete invoice of its own,
    /// so BT-3 stays `380`.
    pub replaces: Option<Cancelled>,
    /// The invoice number — BT-1.
    pub number: String,
    /// The day it is issued — BT-2.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub issued_on: time::Date,
    /// The day it is due — BT-9.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date::option"))]
    pub due_on: Option<time::Date>,
    /// The buyer's own reference — BT-10.
    ///
    /// A German public buyer's Leitweg-ID, which `BR-DE-15` makes mandatory.
    pub buyer_reference: Option<String>,
    /// What the ratings behind this document had to report to **the payer**: BG-1, one
    /// note apiece. Empty on the ordinary invoice. See [`DocumentNote`].
    pub notes: Vec<DocumentNote>,
    /// How the invoice will be paid — BG-16.
    pub payment: Option<PaymentDetails>,
    /// The payment terms in words (BT-20), for a caller without a due date (`BR-CO-25`).
    pub payment_terms: Option<String>,
    /// The period it covers — BG-14.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub period_from: time::Date,
    /// …and its end.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date"))]
    pub period_to: time::Date,
    /// Who is billing.
    pub seller: Counterparty,
    /// Who is billed.
    pub buyer: Counterparty,
    /// The one currency every amount is in — BT-5.
    pub currency: Currency,
    /// Whether this document's tax statement admits no other category beside it.
    ///
    /// True for `O`, which `BR-O-11` … `BR-O-14` forbid to share a document
    /// ([`VatCategory::is_exclusive`]).
    pub exclusive_category: bool,
    /// The lines — BG-25.
    pub lines: Vec<InvoiceLine>,
    /// The document level allowances and charges (BG-20 and BG-21), for every record
    /// whose tariff bound moved its total. See [`DocumentAdjustment`].
    pub adjustments: Vec<DocumentAdjustment>,
    /// The VAT breakdown — BG-23. Derived from the lines.
    pub tax: Vec<TaxSubtotal>,
    /// What the lines came to exactly, before each was rounded to the currency's minor
    /// unit: the other term of [`Self::rounding_residual`].
    pub exact_taxable: Decimal,
    /// BT-114 — the rounding amount: what the drivers were shown, less what
    /// this document's own totals chain comes to. See
    /// [`Invoice::payable_total`] for why a gross-priced document carries one.
    pub payable_rounding: Decimal,
}

impl Invoice {
    /// The sum of the line amounts — BT-106.
    #[must_use]
    pub fn line_total(&self) -> Money {
        // Every term is already a minor-unit figure; the rounding only sets the
        // scale, so a document total reads `0.00 EUR` rather than `0 EUR`.
        Money::new(self.lines.iter().map(|line| line.net).sum(), self.currency)
            .round_to_minor_unit()
    }

    /// The sum of the document level allowances — BT-107, `BR-CO-11`.
    #[must_use]
    pub fn allowance_total(&self) -> Money {
        Money::new(
            self.sum_of(DocumentAdjustmentKind::Allowance),
            self.currency,
        )
    }

    /// The sum of the document level charges — BT-108, `BR-CO-12`.
    #[must_use]
    pub fn charge_total(&self) -> Money {
        Money::new(self.sum_of(DocumentAdjustmentKind::Charge), self.currency)
    }

    fn sum_of(&self, kind: DocumentAdjustmentKind) -> Decimal {
        Money::new(
            self.adjustments
                .iter()
                .filter(|adjustment| adjustment.kind == kind)
                .map(|adjustment| adjustment.amount)
                .sum(),
            self.currency,
        )
        .round_to_minor_unit()
        .amount()
    }

    /// The taxable amount — BT-109: `BT-106 − BT-107 + BT-108` (`BR-CO-13`).
    #[must_use]
    pub fn taxable_total(&self) -> Money {
        Money::new(
            self.line_total().amount() - self.allowance_total().amount()
                + self.charge_total().amount(),
            self.currency,
        )
        .round_to_minor_unit()
    }

    /// The tax across every category — BT-110.
    #[must_use]
    pub fn tax_total(&self) -> Money {
        Money::new(self.tax.iter().map(|t| t.tax).sum(), self.currency).round_to_minor_unit()
    }

    /// What the buyer pays — BT-112, and BT-115 because nothing is prepaid.
    #[must_use]
    pub fn gross_total(&self) -> Money {
        Money::new(
            self.taxable_total().amount() + self.tax_total().amount(),
            self.currency,
        )
        .round_to_minor_unit()
    }

    /// BT-114 — the rounding amount, zero on a net-priced document.
    #[must_use]
    pub const fn payable_rounding(&self) -> Money {
        Money::new(self.payable_rounding, self.currency)
    }

    /// The amount due for payment (BT-115): `BT-112 − BT-113 + BT-114` (`BR-CO-16`), with
    /// nothing prepaid.
    ///
    /// # A gross-priced document pays what its receipts said
    ///
    /// A tariff quoted gross is the price the driver was shown `[PAngV §3(1)]`, and every
    /// receipt states its record's gross, rounded once. EN 16931 sums rounded net lines
    /// and computes the tax per category (`BR-CO-10`, `BR-S-08`, `BR-CO-17`, `BR-S-09`),
    /// which can land a few cents beside the sum of the receipts. So:
    ///
    /// 1. on a document of one rate and no bound, line amounts move by a minor unit each,
    ///    where they were rounded furthest, until BT-109 is `Σ receipts ÷ (1 + rate)`
    ///    rounded once (`[UStG §10(1)]`: the taxable amount is what the recipient pays,
    ///    less the tax in it);
    /// 2. what the tax rounding still leaves is stated as BT-114 and reported on the
    ///    [`Crossing`].
    ///
    /// BT-114 is zero on a document of net-priced records, under a category that levies
    /// no tax, or with a line that is no record's (a subscription).
    #[must_use]
    pub fn payable_total(&self) -> Money {
        Money::new(
            self.gross_total().amount() + self.payable_rounding,
            self.currency,
        )
        .round_to_minor_unit()
    }

    /// What the lines came to exactly, before the document rounded them.
    #[must_use]
    pub const fn exact_taxable_total(&self) -> Money {
        Money::new(self.exact_taxable, self.currency)
    }

    /// The difference the line-level rounding made to the taxable amount.
    ///
    /// The whole of what this document approximates, because the tax is computed from the
    /// rounded taxable amount. At most a minor unit per line, and zero on almost every
    /// invoice.
    #[must_use]
    pub fn rounding_residual(&self) -> Money {
        Money::new(
            self.taxable_total().amount() - self.exact_taxable,
            self.currency,
        )
    }

    /// Whether the invoice's own numbers add up:
    ///
    /// - every line reproduces its own amount from its own quantity and price
    ///   ([`InvoiceLine::reconciles`], `PEPPOL-EN16931-R120`);
    /// - the VAT breakdown's taxable amounts sum to BT-109 (`BR-CO-13` with `BR-S-08` and
    ///   its siblings);
    /// - the payable total is the taxable amount plus the tax (`BR-CO-15`).
    ///
    /// True by construction; ask it of an [`Invoice`] deserialised from elsewhere.
    #[must_use]
    pub fn reconciles(&self) -> bool {
        let by_category: Decimal = self.tax.iter().map(|t| t.taxable).sum();
        self.lines.iter().all(InvoiceLine::reconciles)
            && by_category == self.taxable_total().amount()
            && self.gross_total().amount()
                == self.taxable_total().amount() + self.tax_total().amount()
            && self.payable_total().amount() == self.gross_total().amount() + self.payable_rounding
    }

    /// The credit note that cancels this document in full: a German *Stornorechnung*
    /// `[UStDV §31(5)]`.
    ///
    /// Everything is copied but the [`kind`](Self::kind) (BT-3 `381`), the number and the
    /// issue date, [`cancels`](Self::cancels), which becomes BG-3, and the terms: nothing
    /// falls due on it, and BT-20 says that the amount is set off or refunded.
    ///
    /// The amounts are **not** negated: a negative BT-146 is refused by `BR-27`. The
    /// records travel with it, so a ledger can pair the two documents, and
    /// [`crate::postings::postings_for`] reverses every side.
    ///
    /// # Errors
    ///
    /// [`BillingError::NotCancellable`] when this document is already a credit note: the
    /// answer to a wrong cancellation is a new invoice.
    pub fn cancellation(
        &self,
        number: impl Into<String>,
        issued_on: time::Date,
        reason: impl Into<String>,
    ) -> Result<Self, BillingError> {
        if self.kind.is_credit_note() {
            return Err(BillingError::NotCancellable {
                number: self.number.clone(),
            });
        }
        let mut notes = self.notes.clone();
        notes.insert(0, DocumentNote::on_the_document(reason));
        Ok(Self {
            kind: DocumentKind::CreditNote,
            cancels: Some(Cancelled {
                number: self.number.clone(),
                issued_on: self.issued_on,
            }),
            replaces: None,
            number: number.into(),
            issued_on,
            due_on: None,
            payment_terms: Some(format!(
                "Der Betrag wird mit Rechnung {} verrechnet; bereits Gezahltes wird erstattet.",
                self.number
            )),
            notes,
            ..self.clone()
        })
    }

    /// The records this invoice bills, in line order and without repeats.
    #[must_use]
    pub fn records(&self) -> Vec<&CdrKey> {
        let mut seen = std::collections::BTreeSet::new();
        self.lines
            .iter()
            .filter_map(|line| line.cdr.as_ref())
            .filter(|key| seen.insert(*key))
            .collect()
    }
}

/// Assemble an invoice from rated records.
///
/// # Errors
///
/// [`BillingError`] when a record carries no price, when two records are in
/// different currencies, when the parties have no VAT treatment between them,
/// or when nothing was accepted.
pub struct InvoiceBuilder<'a> {
    number: String,
    issued_on: time::Date,
    due_on: Option<time::Date>,
    payment_terms: Option<String>,
    buyer_reference: Option<String>,
    payment: Option<PaymentDetails>,
    period: (time::Date, time::Date),
    seller: Counterparty,
    buyer: Counterparty,
    treatment: Option<TaxTreatment>,
    subscriptions: Vec<Subscription>,
    subscription_currency: Option<Currency>,
    point_country: String,
    rates: VatRates,
    records: Vec<&'a Cdr>,
    receipts: std::collections::BTreeMap<CdrKey, String>,
    zone: TimeZone,
    replaces: Option<Cancelled>,
}

impl<'a> InvoiceBuilder<'a> {
    /// Start an invoice.
    ///
    /// Supply the full billing interval, including days without sessions.
    /// The document's service period (BG-14) expands to include the dates of
    /// any selected line crossing its boundaries.
    ///
    /// `zone` is the operator's billing time zone: every date the document
    /// states about a session is that zone's calendar date, so a charge at
    /// 23:30 UTC on the last day of a month is on the bill where the driver's
    /// clock put it.
    #[must_use]
    pub fn new(
        number: impl Into<String>,
        issued_on: time::Date,
        period: (time::Date, time::Date),
        zone: TimeZone,
        seller: Counterparty,
        buyer: Counterparty,
    ) -> Self {
        let point_country = seller.country.clone();
        Self {
            number: number.into(),
            issued_on,
            due_on: None,
            payment_terms: None,
            buyer_reference: None,
            payment: None,
            period,
            seller,
            buyer,
            treatment: None,
            subscriptions: Vec::new(),
            subscription_currency: None,
            receipts: std::collections::BTreeMap::new(),
            point_country,
            rates: VatRates::new(),
            records: Vec::new(),
            zone,
            replaces: None,
        }
    }

    /// When payment is due — BT-9.
    #[must_use]
    pub const fn due_on(mut self, date: time::Date) -> Self {
        self.due_on = Some(date);
        self
    }

    /// The cancelled invoice this one replaces — BG-3 `[UStDV §31(5)]`.
    #[must_use]
    pub fn replacing(mut self, original: Cancelled) -> Self {
        self.replaces = Some(original);
        self
    }

    /// The payment terms in words (BT-20), where there is no due date.
    #[must_use]
    pub fn payment_terms(mut self, terms: impl Into<String>) -> Self {
        self.payment_terms = Some(terms.into());
        self
    }

    /// The buyer's own reference — BT-10, a Leitweg-ID for a German public
    /// buyer.
    #[must_use]
    pub fn buyer_reference(mut self, reference: impl Into<String>) -> Self {
        self.buyer_reference = Some(reference.into());
        self
    }

    /// How the invoice will be paid — BG-16.
    #[must_use]
    pub fn paid_by(mut self, payment: PaymentDetails) -> Self {
        self.payment = Some(payment);
        self
    }

    /// The country the charge points stand in, and the standard VAT rate in force there.
    ///
    /// Defaults to the seller's own country with **no** rate stated, which builds a
    /// reverse-charge or outside-scope invoice and refuses a standard-rated one.
    ///
    /// `[UStG §3g]` taxes a supply to a reseller where the **reseller** is established.
    /// State that country's rate with [`Self::vat_rate_in`]; the builder picks the one of
    /// the place of supply it derives.
    #[must_use]
    pub fn supplied_from(mut self, country: impl Into<String>, standard_rate: Decimal) -> Self {
        let country = country.into();
        self.rates = std::mem::take(&mut self.rates).at(&country, standard_rate);
        self.point_country = country;
        self
    }

    /// Another country's standard rate, for a place of supply `[UStG §3g]`
    /// moves away from the charge point.
    #[must_use]
    pub fn vat_rate_in(mut self, country: impl AsRef<str>, standard_rate: Decimal) -> Self {
        self.rates = std::mem::take(&mut self.rates).at(country, standard_rate);
        self
    }

    /// Bill a periodic fee that is **not electricity**.
    ///
    /// The Court of Justice holds access to the network, billed as a fixed fee, to be a
    /// **separate and independent** supply of services (*Digital Charging Solutions*,
    /// C-60/23). It is taxed under `[UStG §3a]`: for a private driver where the
    /// **supplier** is established, for a business customer where the **customer** is.
    /// One document can therefore carry two places of supply and two rates. The treatment
    /// is decided from the parties.
    ///
    /// A subscription needs no records: an invoice of nothing else is lawful.
    #[must_use]
    pub fn subscription(mut self, subscription: Subscription) -> Self {
        self.subscriptions.push(subscription);
        self
    }

    /// State the currency of a subscription-only document, which has no CDR
    /// from which to derive one. Records still supply their own currency.
    #[must_use]
    pub const fn subscription_currency(mut self, currency: Currency) -> Self {
        self.subscription_currency = Some(currency);
        self
    }

    /// State the tax treatment outright instead of deriving it from the
    /// parties.
    #[must_use]
    pub fn taxed_as(mut self, treatment: TaxTreatment) -> Self {
        self.treatment = Some(treatment);
        self
    }

    /// Add a record.
    #[must_use]
    pub fn record(mut self, cdr: &'a Cdr) -> Self {
        self.records.push(cdr);
        self
    }

    /// Add every record a ledger holds that nothing supersedes.
    ///
    /// [`CdrLedger::live`] rather than `iter`: a correction is a new record, so `iter`
    /// would bill a corrected session twice.
    #[must_use]
    pub fn ledger(mut self, ledger: &'a CdrLedger) -> Self {
        self.records.extend(ledger.live());
        self
    }

    /// The driver's receipt link for each record, carried on its lines
    /// ([`InvoiceLine::receipt`], BT-127): where the signed values can be checked
    /// `[MessEG §33]`.
    #[must_use]
    pub fn receipts(mut self, links: std::collections::BTreeMap<CdrKey, String>) -> Self {
        self.receipts = links;
        self
    }

    /// Append the subscription lines, and the services treatment that governs them.
    ///
    /// Decided once: a provider's subscriptions to one customer are one supply
    /// relationship, however many periods are billed.
    fn append_subscriptions(
        &self,
        lines: &mut Vec<InvoiceLine>,
        goods: TaxTreatment,
    ) -> Result<Vec<TaxTreatment>, BillingError> {
        let mut treatments = vec![goods];
        if self.subscriptions.is_empty() {
            return Ok(treatments);
        }
        let service = TaxTreatment::decide_service(&self.seller.tax, &self.buyer.tax, &self.rates)?;
        let start = lines.len();
        for (offset, subscription) in self.subscriptions.iter().enumerate() {
            lines.push(subscription_line(
                subscription,
                start + offset + 1,
                &service,
            ));
        }
        treatments.push(service);
        Ok(treatments)
    }

    /// Build it, with the account of what the rounding cost.
    ///
    /// # Errors
    ///
    /// See the type.
    pub fn build(self) -> Result<Crossing<Invoice>, BillingError> {
        if self.records.is_empty() && self.subscriptions.is_empty() {
            return Err(BillingError::NoLines);
        }

        refuse_superseded(&self.records)?;
        refuse_export(&self.records)?;
        refuse_unsettleable(&self.records)?;
        refuse_uncarryable_bound(&self.records)?;
        refuse_unverifiable(&self.records, &self.point_country)?;

        let currency = document_currency(&self.records, self.subscription_currency)?;
        // The **goods** treatment, which governs every line that came out of a rated
        // record. A caller whose own tax engine decided states it.
        let treatment = match self.treatment.clone() {
            Some(treatment) => treatment,
            None => TaxTreatment::decide(
                &self.seller.tax,
                &self.buyer.tax,
                &self.point_country,
                &self.rates,
            )?,
        };

        let mut crossing = Crossing::lossless(());
        let Assembled {
            lines,
            adjustments,
            notes,
        } = assemble(
            &self.records,
            &Basis {
                treatment: &treatment,
                currency,
                zone: &self.zone,
            },
            &mut crossing,
        )?;
        let mut lines = lines;
        for line in &mut lines {
            line.receipt = line
                .cdr
                .as_ref()
                .and_then(|k| self.receipts.get(k))
                .cloned();
        }
        let taxed = treatment.category.carries_tax();
        let treatments = self.append_subscriptions(&mut lines, treatment)?;

        if lines.is_empty() {
            return Err(BillingError::NoLines);
        }

        // `O` may not share a document (`BR-O-11` … `BR-O-14`). Refused here, where the
        // two supplies can be named.
        let exclusive_category = refuse_mixed_exclusive(&treatments)?;

        // A gross-priced month is taxed on what the receipts charged. See
        // `Invoice::payable_total`.
        let receipts = receipts_total(&self.records, taxed, &lines);
        if let Some(receipts) = receipts
            && adjustments.is_empty()
        {
            anchor_on_receipts(&mut lines, receipts, currency);
        }

        let tax = breakdown(&lines, &adjustments, &treatments, currency);
        // What the records came to, exactly: the lines, less what the bounds
        // took off them and plus what they added.
        let exact_taxable: Decimal = lines.iter().map(|line| line.exact_net).sum::<Decimal>()
            + adjustments
                .iter()
                .map(|a| a.kind.sign() * a.exact_amount)
                .sum::<Decimal>();
        let (period_from, period_to) = supply_period(self.period, &lines);
        let invoice = Invoice {
            // A credit note is made from an invoice, by `Invoice::cancellation`.
            kind: DocumentKind::Invoice,
            cancels: None,
            replaces: self.replaces,
            number: self.number,
            issued_on: self.issued_on,
            due_on: self.due_on,
            period_from,
            period_to,
            seller: self.seller,
            buyer: self.buyer,
            currency,
            exclusive_category,
            lines,
            adjustments,
            tax,
            exact_taxable,
            payable_rounding: Decimal::ZERO,
            payment_terms: self.payment_terms,
            buyer_reference: self.buyer_reference,
            notes,
            payment: self.payment,
        };

        // BT-114: a document of gross-priced sessions pays what the receipts
        // said. See `Invoice::payable_total`.
        let mut invoice = invoice;
        if let Some(receipts) = receipts {
            invoice.payable_rounding = receipts - invoice.gross_total().amount();
        }

        // `BR-CO-25`. Asked here, where the answer is a commercial term the
        // caller holds, rather than left for `en16931::validate` to report as a
        // rule id against a document that is otherwise finished.
        if invoice.gross_total().amount() > Decimal::ZERO
            && invoice.due_on.is_none()
            && invoice.payment_terms.is_none()
        {
            return Err(BillingError::NoDueDate {
                amount: invoice.gross_total(),
            });
        }

        debug_assert!(
            invoice.reconciles(),
            "an invoice this crate builds adds up by construction"
        );

        note_totals(&invoice, &mut crossing);

        Ok(crossing.map(|()| invoice))
    }
}

/// What the document's totals approximate, on the crossing: the line rounding
/// against the records' exact figures, and the rounding amount (BT-114)
/// against the receipts.
fn note_totals(invoice: &Invoice, crossing: &mut Crossing<()>) {
    if !invoice.rounding_residual().is_zero() {
        crossing.note(
            "/totals/taxable",
            format!(
                "the records came to {} exactly and this invoice states {}: a difference of \
                 {}, from rounding each line to the minor unit of {}. The tax follows \
                 from the rounded figure, so this is the whole of what the document \
                 approximates, and the document is what settles",
                invoice.exact_taxable_total(),
                invoice.taxable_total(),
                invoice.rounding_residual(),
                invoice.currency
            ),
        );
    }

    if !invoice.payable_rounding.is_zero() {
        crossing.note(
            "/totals/rounding",
            format!(
                "the receipts for these sessions came to {} and this document's totals to {}: \
                 the tax is computed once per category from the rounded net lines \
                 (BR-CO-17), so the {} between them is stated as the rounding amount (BT-114) \
                 and the amount due is what the receipts said",
                invoice.payable_total(),
                invoice.gross_total(),
                invoice.payable_rounding()
            ),
        );
    }
}

/// Move line amounts by a minor unit each, where they were rounded furthest, until BT-109
/// is the net inside the receipts: `receipts ÷ (1 + rate)`, rounded once `[UStG §10(1)]`.
///
/// Only on a document whose lines share one rate, because a receipt states one gross per
/// session. Each line stays inside the two minor units `PEPPOL-EN16931-R120` tolerates,
/// and `exact_net` keeps the unrounded figure. A gap wider than one unit per line is not
/// rounding and is left for BT-114.
fn anchor_on_receipts(lines: &mut [InvoiceLine], receipts: Decimal, currency: Currency) {
    let Some(rate) = lines.first().and_then(|line| line.vat_rate) else {
        return;
    };
    if lines.iter().any(|line| line.vat_rate != Some(rate)) {
        return;
    }
    let round = |amount: Decimal| Money::new(amount, currency).round_to_minor_unit().amount();
    let unit = Decimal::new(1, currency.minor_unit_digits());
    let target = round(receipts / (Decimal::ONE + rate / HUNDRED));
    let stated: Decimal = lines.iter().map(|line| line.net).sum();
    let steps = (target - stated) / unit;
    let Some(count) = rust_decimal::prelude::ToPrimitive::to_usize(&steps.abs()) else {
        return;
    };
    if count == 0 || count > lines.len() {
        return;
    }
    let up = steps.is_sign_positive();
    let mut order: Vec<usize> = (0..lines.len()).collect();
    // Up: the lines rounded down furthest first; down: those rounded up.
    order.sort_by_key(|&index| {
        let gap = lines[index].exact_net - lines[index].net;
        if up { -gap } else { gap }
    });
    for &index in order.iter().take(count) {
        lines[index].net += if up { unit } else { -unit };
    }
}

/// What the drivers' receipts for these records came to: each record's gross rounded
/// once, as `Cost::gross` states it.
///
/// `None`, and BT-114 zero, unless every priced part is quoted gross, the category levies
/// tax and every line is a record's. See [`Invoice::payable_total`].
fn receipts_total(records: &[&Cdr], taxed: bool, lines: &[InvoiceLine]) -> Option<Decimal> {
    if !taxed || lines.iter().any(|line| line.cdr.is_none()) {
        return None;
    }
    let mut total = Decimal::ZERO;
    for cdr in records {
        let cost = cdr.cost.as_ref()?;
        let gross_priced = core::iter::once(&cost.rated)
            .chain(cost.reservation.as_ref())
            .all(|rated| rated.tax_included == emob_tariff::TaxIncluded::Yes);
        if !gross_priced {
            return None;
        }
        total += cost.gross().amount();
    }
    Some(total)
}

/// The market whose metrology law this crate carries.
///
/// `[MessEG §33]` binds measured values in **German** commercial dealings; other member
/// states have their own transposition of the Measuring Instruments Directive.
const METROLOGY_REGIME: &str = "DE";

/// Whether a dimension is a measured quantity (*Messgröße*): energy and the two time
/// dimensions, not a per-session fee.
const fn is_measured(dimension: Dimension) -> bool {
    match dimension {
        Dimension::Energy | Dimension::Time | Dimension::ParkingTime => true,
        Dimension::Flat => false,
    }
}

/// Refuse an invoice based on measured values that the recipient cannot check
/// `[MessEG §33]`. §33(3) Nr. 1 puts the duty on the document:
///
/// > Wer Messwerte verwendet, hat dafür zu sorgen, dass **Rechnungen, soweit sie
/// > auf Messwerten beruhen**, von demjenigen, für den die Rechnungen bestimmt
/// > sind, in einfacher Weise zur Überprüfung angegebener Messwerte nachvollzogen
/// > werden können.
///
/// A line per kilowatt-hour or per minute rests on a measured value, and without a signed
/// record there is nothing to check it against. `emob_cdr::validate` grades a missing
/// signature as a warning, because only this layer knows the regime.
///
/// Judged on `point_country`, where the **measurement** happened: `[UStG §3g]` moves the
/// place of supply, not the meters.
fn refuse_unverifiable(records: &[&Cdr], point_country: &str) -> Result<(), BillingError> {
    if !point_country.eq_ignore_ascii_case(METROLOGY_REGIME) {
        return Ok(());
    }
    for cdr in records {
        if cdr.evidence.is_some() {
            continue;
        }
        let Some(cost) = &cdr.cost else {
            // An unrated record has no line to be based on a measured value,
            // and `NotRated` is the finding it already has.
            continue;
        };
        if let Some(line) = cost
            .rated
            .lines
            .iter()
            .find(|line| is_measured(line.dimension))
        {
            return Err(BillingError::NotVerifiable {
                cdr: cdr.key.to_string(),
                dimension: dimension_name(Part::Session, line.dimension).to_owned(),
            });
        }
    }
    Ok(())
}

/// Refuse a record its own validator blocks (`emob_cdr::validate`).
///
/// A record this workspace built passes by construction. One assembled from a partner's
/// document (`emob_roam::ocpi::from_ocpi`) or deserialised never went through
/// `CdrBuilder`.
///
/// Warnings pass: their consequence depends on the regime, which [`refuse_unverifiable`]
/// decides.
fn refuse_unsettleable(records: &[&Cdr]) -> Result<(), BillingError> {
    for cdr in records {
        let report = emob_cdr::validate(cdr);
        if !report.is_settleable() {
            return Err(BillingError::NotSettleable {
                cdr: cdr.key.to_string(),
                reasons: report.blocking().map(ToString::to_string).collect(),
            });
        }
    }
    Ok(())
}

/// Refuse a record with a bound deeper than its category's own lines.
///
/// `BR-S-08` makes a category's taxable amount its lines minus its allowances, so such a
/// bound states a negative BT-116. No rule of EN 16931 forbids that, and no tax office
/// accepts it.
///
/// `emob_tariff::Rated::adjustment_parts` draws a bound from as many categories as it
/// needs, so a rating of this workspace never gets here. A `Rated` deserialised from
/// elsewhere can. Both parts of a record are checked, the reservation too.
fn refuse_uncarryable_bound(records: &[&Cdr]) -> Result<(), BillingError> {
    for cdr in records {
        let Some(cost) = &cdr.cost else { continue };
        for rated in core::iter::once(&cost.rated).chain(cost.reservation.as_ref()) {
            for part in rated.adjustment_parts() {
                // Only a cut can take a category below zero; a minimum adds.
                if !part.amount.is_sign_negative() {
                    continue;
                }
                let available: Decimal = rated
                    .lines
                    .iter()
                    .filter(|line| line.vat == part.vat)
                    .map(|line| line.amount)
                    .sum();
                let shortfall = available + part.amount;
                if shortfall.is_sign_negative() {
                    return Err(BillingError::AdjustmentExceedsCategory {
                        cdr: cdr.key.to_string(),
                        vat: part.vat,
                        amount: part.amount,
                        available,
                        shortfall,
                    });
                }
            }
        }
    }
    Ok(())
}

/// Refuse a record of energy that flowed **out** of the vehicle.
///
/// It is a supply in the other direction: the driver supplies and the operator buys,
/// which moves the party, the place of supply and the VAT liability, and is ordinarily
/// settled as a self-billed *Gutschrift* `[UStG §14]`. On an ordinary invoice it would be
/// a valid document demanding payment from the person who supplied the energy.
fn refuse_export(records: &[&Cdr]) -> Result<(), BillingError> {
    for cdr in records {
        if cdr.direction == emob_core::Direction::Export {
            return Err(BillingError::ExportNotBillable {
                cdr: cdr.key.to_string(),
                energy: cdr.total_energy,
            });
        }
    }
    Ok(())
}

/// Refuse a list that holds both a session and its correction.
///
/// It sees only the list: in a chain `A ← B ← C`, `[A, C]` does not show that `A` is
/// stale. A missing predecessor is not refused, because a July invoice legitimately
/// carries only the correction of a June record. [`InvoiceBuilder::ledger`] asks the
/// whole ledger.
fn refuse_superseded(records: &[&Cdr]) -> Result<(), BillingError> {
    for cdr in records {
        if let Some(previous) = &cdr.supersedes
            && let Some(superseded) = records.iter().find(|other| other.key == *previous)
        {
            return Err(BillingError::SupersededRecord {
                cdr: superseded.key.to_string(),
                corrector: cdr.key.to_string(),
            });
        }
    }
    Ok(())
}

/// Say what one record's rounding cost, when it cost anything, in the document's own
/// (net) basis.
fn note_rounding(cdr: &Cdr, lines: &[InvoiceLine], first: usize, crossing: &mut Crossing<()>) {
    let exact: Decimal = lines.iter().map(|line| line.exact_net).sum();
    let rounded: Decimal = lines.iter().map(|line| line.net).sum();
    if rounded == exact {
        return;
    }
    crossing.note(
        format!("/lines/{first}"),
        format!(
            "record {} was priced at {exact} net exactly and this invoice states {rounded}: an \
             EN 16931 line amount has two decimals and the standard's own totals are sums of the \
             line amounts, so the rounding happens here. The difference is {}",
            cdr.key,
            rounded - exact
        ),
    );
}

/// The first priced record sets the currency. A subscription-only document states its own.
fn document_currency(
    records: &[&Cdr],
    subscription: Option<Currency>,
) -> Result<Currency, BillingError> {
    let Some(first) = records.first() else {
        return subscription.ok_or(BillingError::SubscriptionCurrencyMissing);
    };
    first
        .cost
        .as_ref()
        .map(|cost| cost.rated.currency)
        .ok_or_else(|| BillingError::NotRated {
            cdr: first.key.to_string(),
        })
}

/// Every record's lines and document-level adjustments, in the order the records were
/// added.
///
/// The document has one currency, asked of both ratings of a record: the session's and
/// the reservation's.
fn assemble(
    records: &[&Cdr],
    basis: &Basis<'_>,
    crossing: &mut Crossing<()>,
) -> Result<Assembled, BillingError> {
    let mut lines: Vec<InvoiceLine> = Vec::new();
    let mut adjustments: Vec<DocumentAdjustment> = Vec::new();
    let mut notes: Vec<DocumentNote> = Vec::new();

    for (index, cdr) in records.iter().enumerate() {
        let cost = cdr.cost.as_ref().ok_or_else(|| BillingError::NotRated {
            cdr: cdr.key.to_string(),
        })?;
        for rated in core::iter::once(&cost.rated).chain(cost.reservation.as_ref()) {
            if rated.currency != basis.currency {
                return Err(BillingError::CurrencyMismatch {
                    invoice: basis.currency,
                    cdr: cdr.key.to_string(),
                    found: rated.currency,
                });
            }
        }

        // A reservation has its own `total_reservation_cost` `[OCPI 2.3.0]` and is owed
        // by the same driver on the same record, so both parts are billed, by one
        // function.
        let before = lines.len();
        let mut position = 0usize;
        for supply in Supply::of(cdr, cost) {
            record_lines(
                &supply,
                index + 1,
                &mut position,
                basis,
                &mut lines,
                &mut adjustments,
                crossing,
            );
        }
        note_rounding(cdr, &lines[before..], before, crossing);

        // What the rating had to report, split by who can act on it: the payer reads it
        // on the document, the operator on the crossing.
        for rated in core::iter::once(&cost.rated).chain(cost.reservation.as_ref()) {
            for note in &rated.notes {
                if note.concerns_the_payer() {
                    notes.push(DocumentNote::about(cdr.key.clone(), note.to_string()));
                } else {
                    crossing.note(
                        format!("/lines/{before}"),
                        format!("record {}: {note}", cdr.key),
                    );
                }
            }
        }
    }

    Ok(Assembled {
        lines,
        adjustments,
        notes,
    })
}

/// What [`assemble`] produces: the document's lines, the bounds that became
/// allowances or charges, and the notes the payer is owed.
struct Assembled {
    lines: Vec<InvoiceLine>,
    adjustments: Vec<DocumentAdjustment>,
    notes: Vec<DocumentNote>,
}

/// What every line of one document shares: the tax treatment the parties settled on, and
/// the currency its amounts are stated in.
struct Basis<'a> {
    treatment: &'a TaxTreatment,
    currency: Currency,
    zone: &'a TimeZone,
}

/// One priced part of a record: the session, or the reservation that preceded it.
///
/// `[OCPI 2.3.0 §mod_cdrs_cdr_object]` prices the two separately. They do not share a
/// window, and `TIME` means minutes charging in one and minutes held in the other.
struct Supply<'a> {
    /// The record both parts belong to.
    cdr: &'a Cdr,
    rated: &'a Rated,
    part: Part,
    from: time::OffsetDateTime,
    to: time::OffsetDateTime,
}

/// Which of a record's two priced parts a [`Supply`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The charging session — the energy, its minutes and its fees.
    Session,
    /// The reservation that ran before it.
    Reservation,
}

impl<'a> Supply<'a> {
    /// A record's parts, in the order they are billed: the reservation ran first, and it
    /// is stated first.
    ///
    /// A reservation with neither lines nor an adjustment is left out. A priced one the
    /// record does not place in time is a blocking finding, which `refuse_unsettleable`
    /// has already turned away.
    fn of(cdr: &'a Cdr, cost: &'a Cost) -> Vec<Self> {
        let mut out = Vec::with_capacity(2);
        if let Some(rated) = &cost.reservation
            && let Some(held) = cdr.reservation
            && !(rated.lines.is_empty() && rated.adjustment.is_none())
        {
            out.push(Self {
                cdr,
                rated,
                part: Part::Reservation,
                from: held.from,
                to: held.to,
            });
        }
        out.push(Self {
            cdr,
            rated: &cost.rated,
            part: Part::Session,
            from: cdr.started_at,
            to: cdr.ended_at,
        });
        out
    }
}

/// One priced part's lines, and what it said it came to in the invoice's basis.
///
/// The basis is **net**, because BT-131 is. A gross tariff's net comes from
/// [`Rated::tax_summary`] and is only apportioned here.
///
/// `position` runs across a record's parts, so its line identifiers are `1.1`, `1.2`,
/// `1.3`: `BR-21` refuses two lines with the same number.
fn record_lines(
    supply: &Supply<'_>,
    ordinal: usize,
    position: &mut usize,
    basis: &Basis<'_>,
    into: &mut Vec<InvoiceLine>,
    adjustments: &mut Vec<DocumentAdjustment>,
    crossing: &mut Crossing<()>,
) {
    let (cdr, rated) = (supply.cdr, supply.rated);
    let (treatment, currency) = (basis.treatment, basis.currency);
    let round = |amount: Decimal| Money::new(amount, currency).round_to_minor_unit().amount();
    let description = describe(cdr, basis.zone);
    let first = into.len();

    for line in &rated.lines {
        *position += 1;
        // The gross is stripped at the rate the line is taxed at, which keeps the gross
        // the driver was quoted. The unit price is stripped too, because BT-146 excludes
        // VAT (`PEPPOL-EN16931-R120`).
        let rate = effective_rate(line.vat, treatment);
        // A tariff written for Germany and priced at a French point states 19 % in a
        // supply France taxes at 20 %. The tariff's rate governs, because overriding it
        // would change what the driver pays; the disagreement is reported.
        if let Some(stated) = line.vat
            && treatment.category.carries_tax()
            && stated != treatment.rate
        {
            crossing.note(
                format!("/lines/{position}"),
                format!(
                    "this line is taxed at the {stated} % the tariff quotes and its supply is \
                     taxed in {} at {} %: the gross price a driver was shown is not moved, so the \
                     document states a rate the place of supply does not levy",
                    treatment.place_of_supply, treatment.rate
                ),
            );
        }
        let unit_price = net_of(line.unit_price, rate, rated.tax_included);
        let base_quantity = emob_tariff::Line::base_units_per_unit(line.dimension);
        // Derived from the two figures the document states, so `BT-129 × BT-146 ÷ BT-149`
        // holds. BT-146 has no decimal cap in EN 16931 (Table 26), so the net price keeps
        // every place `Decimal` has.
        let exact_net = line.base_quantity * unit_price / base_quantity;

        into.push(InvoiceLine {
            adjusts: None,
            vat_rate: stated_rate(rate, treatment),
            vat_category: treatment.category,
            id: format!("{ordinal}.{position}"),
            cdr: Some(cdr.key.clone()),
            dimension: line.dimension,
            description: format!(
                "{description} — {}",
                dimension_name(supply.part, line.dimension)
            ),
            // A reservation ran before the session started, so BT-134/BT-135 on its line
            // state the reservation's own dates.
            started_at: on_the_clock(basis.zone, supply.from),
            ended_at: on_the_clock(basis.zone, supply.to),
            // The base quantity — whole seconds for time — rather than the
            // hours a driver reads, because it is the figure the amount was
            // computed from and the only one that reproduces it.
            quantity: line.base_quantity,
            unit_price,
            base_quantity,
            net: round(exact_net),
            exact_net,
            // The compensation is inside a register in kilowatt-hours, so only the energy
            // line states it.
            compensated_loss: (line.dimension == Dimension::Energy)
                .then(|| cdr.evidence.as_ref().and_then(|e| e.compensated_loss))
                .flatten(),
            // Set from the builder's receipts once every line is built.
            receipt: None,
        });
    }

    record_adjustments(supply, ordinal, position, basis, first, into, adjustments);
}

/// The bound's document-level allowances, one per VAT category it is drawn from. See
/// [`DocumentAdjustment`].
fn record_adjustments(
    supply: &Supply<'_>,
    ordinal: usize,
    position: &mut usize,
    basis: &Basis<'_>,
    first: usize,
    into: &mut Vec<InvoiceLine>,
    adjustments: &mut Vec<DocumentAdjustment>,
) {
    let (cdr, rated) = (supply.cdr, supply.rated);
    let (treatment, currency) = (basis.treatment, basis.currency);
    let description = describe(cdr, basis.zone);
    let round = |amount: Decimal| Money::new(amount, currency).round_to_minor_unit().amount();

    if let Some(adjustment) = rated.adjustment {
        let rate = effective_rate(adjustment.vat, treatment);
        // Usually one part; several where a cut is deeper than the category
        // `Adjustment::vat` names, because `BR-S-08` would otherwise state a negative
        // taxable amount. The split is `emob-tariff`'s.
        let parts = rated.adjustment_parts();
        // What this record's lines state on the document, and what the bound says the
        // record comes to, both rounded, so the document reaches the tariff's own figure
        // exactly. Every line and every part of the bound is stripped at its own rate.
        let stated: Decimal = into[first..].iter().map(|line| line.net).sum();
        let exact_lines: Decimal = into[first..].iter().map(|line| line.exact_net).sum();
        let part_nets: Vec<Decimal> = parts
            .iter()
            .map(|part| {
                net_of(
                    part.amount,
                    effective_rate(part.vat, treatment),
                    rated.tax_included,
                )
            })
            .collect();
        let adjustment_net: Decimal = part_nets.iter().sum();
        let exact_target = exact_lines + adjustment_net;
        let signed = stated - round(exact_target);
        // Which is `-adjustment_net`, written as the difference so that the
        // rounded and the exact figure are visibly the same subtraction.
        let exact_signed: Decimal = exact_lines - exact_target;

        // A bound with nothing to adjust **is** the line: a driver who plugged in and
        // drew nothing owes the minimum, and `BR-16` requires at least one line. A
        // maximum only moves a total that lines exceeded.
        if into.len() == first {
            *position += 1;
            into.push(InvoiceLine {
                adjusts: None,
                vat_rate: stated_rate(rate, treatment),
                vat_category: treatment.category,
                id: format!("{ordinal}.{position}"),
                cdr: Some(cdr.key.clone()),
                dimension: Dimension::Flat,
                description: format!("{description} — {}", adjustment_name(adjustment.kind)),
                started_at: on_the_clock(basis.zone, supply.from),
                ended_at: on_the_clock(basis.zone, supply.to),
                quantity: Decimal::ONE,
                unit_price: exact_target,
                base_quantity: Decimal::ONE,
                net: round(exact_target),
                exact_net: exact_target,
                // A minimum charge on a session that delivered nothing rests on
                // no measured value, so there is none to disclose the contents
                // of.
                compensated_loss: None,
                receipt: None,
            });
            return;
        }

        if !signed.is_zero() || !exact_signed.is_zero() {
            // `signed` is a difference of two figures the document prints, so it is
            // shared out rather than computed again per part. Each part takes its rounded
            // share and the largest one carries what is left over.
            let mut shares: Vec<Decimal> = part_nets.iter().map(|net| round(-net)).collect();
            if let Some(index) = largest_share(&shares) {
                let allocated: Decimal = shares.iter().sum();
                shares[index] += signed - allocated;
            }

            for ((part, share), exact) in parts.iter().zip(&shares).zip(&part_nets) {
                let exact_share = -exact;
                if share.is_zero() && exact_share.is_zero() {
                    continue;
                }
                // Which side of the totals chain this sits on. The rounded share decides
                // unless it is zero, where only the exact one has a sign: `exact_amount`
                // is signed by `kind`, so the wrong side would double the residual.
                let direction = if share.is_zero() { exact_share } else { *share };
                let kind = if direction.is_sign_negative() {
                    DocumentAdjustmentKind::Charge
                } else {
                    DocumentAdjustmentKind::Allowance
                };
                adjustments.push(DocumentAdjustment {
                    kind,
                    vat_category: treatment.category,
                    cdr: cdr.key.clone(),
                    amount: share.abs(),
                    exact_amount: exact_share.abs(),
                    vat_rate: stated_rate(effective_rate(part.vat, treatment), treatment),
                    reason: format!("{description} — {}", adjustment_name(adjustment.kind)),
                });
            }
        }
    }
}

/// The part that carries the rounding residual: the largest share by magnitude, because a
/// cent moved onto it cannot take its category below what its lines hold.
fn largest_share(shares: &[Decimal]) -> Option<usize> {
    shares
        .iter()
        .enumerate()
        .max_by(|(_, left), (_, right)| left.abs().cmp(&right.abs()))
        .map(|(index, _)| index)
}

/// Refuse a document whose categories cannot share one, and say which two.
///
/// `BR-O-11` … `BR-O-14` make `O`, outside the scope of VAT, exclusive
/// ([`VatCategory::is_exclusive`]). Returns whether the document's statement is an
/// exclusive one.
fn refuse_mixed_exclusive(treatments: &[TaxTreatment]) -> Result<bool, BillingError> {
    let mut categories: Vec<VatCategory> = treatments.iter().map(|t| t.category).collect();
    categories.sort_unstable_by_key(|category| category.code());
    categories.dedup();

    let exclusive = categories.iter().copied().find(|c| c.is_exclusive());
    match (exclusive, categories.len()) {
        (Some(_), 1) => Ok(true),
        (Some(exclusive), _) => Err(BillingError::NoTaxTreatment {
            reason: format!(
                "this document states category {} and {}, and {} may not share a document with \
                 any other [BR-O-11..14]: the electricity and the subscription are taxed in two \
                 places and only one of them is inside the scope of EU VAT, so they are two \
                 documents",
                exclusive.code(),
                categories
                    .iter()
                    .filter(|c| !c.is_exclusive())
                    .map(|c| c.code().to_owned())
                    .collect::<Vec<_>>()
                    .join(", "),
                exclusive.code(),
            ),
        }),
        (None, _) => Ok(false),
    }
}

/// One subscription as a line: a quantity of **one** at the fee's own price, in `C62`, a
/// dimensionless count.
fn subscription_line(
    subscription: &Subscription,
    position: usize,
    service: &TaxTreatment,
) -> InvoiceLine {
    let rate = effective_rate(None, service);
    InvoiceLine {
        adjusts: None,
        vat_rate: stated_rate(rate, service),
        vat_category: service.category,
        id: format!("S.{position}"),
        cdr: None,
        dimension: Dimension::Flat,
        description: subscription.description.clone(),
        started_at: subscription.from.midnight().assume_utc(),
        ended_at: subscription.to.midnight().assume_utc(),
        quantity: Decimal::ONE,
        unit_price: subscription.net,
        base_quantity: Decimal::ONE,
        net: subscription.net,
        exact_net: subscription.net,
        // A fee that rests on no measured value has no measured value to
        // disclose the contents of `[REA 6-A §3.2]`.
        compensated_loss: None,
        receipt: None,
    }
}

/// The net figure behind an amount, in the basis the tariff stated it in.
fn net_of(amount: Decimal, rate: Decimal, basis: emob_tariff::TaxIncluded) -> Decimal {
    match basis {
        // Already net, or stated by a party outside a tax regime.
        emob_tariff::TaxIncluded::No | emob_tariff::TaxIncluded::NotApplicable => amount,
        emob_tariff::TaxIncluded::Yes => {
            let factor = Decimal::ONE + rate / HUNDRED;
            // A rate of exactly −100 % makes the factor zero. `emob-tariff` has reported
            // it as `RatingNote::VatRateNotUsable` and charged the amount whole.
            if factor.is_zero() {
                amount
            } else {
                amount / factor
            }
        }
    }
}

/// The rate a line's gross is stripped at and its tax computed from: the component's own
/// where the tariff states one, else the supply's.
///
/// `emob_tariff::Rated::tax_summary` reads an unstated rate as zero, because a price list
/// does not know the buyer. Here [`TaxTreatment`] is known.
fn effective_rate(component: Option<Decimal>, treatment: &TaxTreatment) -> Decimal {
    // A category that does not levy tax strips at whatever the tariff quoted —
    // a gross price quoted with 19 % in it is not a price the recipient of a
    // reverse charge owes 19 % on, and the taxable amount is what is left.
    if !treatment.category.carries_tax() {
        return component.unwrap_or(Decimal::ZERO);
    }
    component.unwrap_or(treatment.rate)
}

/// The rate the **document** states for a line (BT-152): the effective rate where the
/// category levies tax; zero where it does not but still states one (`BR-AE-5`, `BR-E-5`,
/// `BR-G-5`, `BR-IC-5`); `None` under `O`, where `BR-O-05` refuses the field.
const fn stated_rate(effective: Decimal, treatment: &TaxTreatment) -> Option<Decimal> {
    if !treatment.category.states_rate() {
        None
    } else if treatment.category.carries_tax() {
        Some(effective)
    } else {
        Some(Decimal::ZERO)
    }
}

/// BG-14 includes every line's actual service dates, even across a monthly cut
/// (PEPPOL-EN16931-R110 and R111).
fn supply_period(
    period: (time::Date, time::Date),
    lines: &[InvoiceLine],
) -> (time::Date, time::Date) {
    lines.iter().fold(period, |(from, to), line| {
        (
            from.min(line.started_at.date()),
            to.max(line.ended_at.date()),
        )
    })
}

/// The VAT breakdown, from the lines: one entry per category and rate (BG-23).
fn breakdown(
    lines: &[InvoiceLine],
    adjustments: &[DocumentAdjustment],
    treatments: &[TaxTreatment],
    currency: Currency,
) -> Vec<TaxSubtotal> {
    let mut groups: Vec<((VatCategory, Option<Decimal>), Decimal)> = Vec::new();
    let mut add = |key: (VatCategory, Option<Decimal>), amount: Decimal| match groups
        .iter_mut()
        .find(|(group, _)| *group == key)
    {
        Some((_, taxable)) => *taxable += amount,
        None => groups.push((key, amount)),
    };
    for line in lines {
        add((line.vat_category, line.vat_rate), line.net);
    }
    // `BR-S-08` and its siblings: a category's taxable amount is the sum of its lines
    // **minus** the allowances and **plus** the charges in it.
    for adjustment in adjustments {
        add(
            (adjustment.vat_category, adjustment.vat_rate),
            adjustment.kind.sign() * adjustment.amount,
        );
    }
    groups.sort_by(|((left, left_rate), _), ((right, right_rate), _)| {
        left.code()
            .cmp(right.code())
            .then(left_rate.cmp(right_rate))
    });

    groups
        .into_iter()
        .map(|((category, rate), taxable)| {
            // BT-120 and the place of supply come from the treatment that produced this
            // group. Matched on the rate as well as the category, because two supplies
            // can share a category and not a country. Where no rate matches, because the
            // tariff states its own, the category decides and a note says so.
            let stated = treatments
                .iter()
                .find(|t| {
                    t.category == category && (!category.carries_tax() || Some(t.rate) == rate)
                })
                .or_else(|| treatments.iter().find(|t| t.category == category));
            TaxSubtotal {
                category,
                rate,
                // From the category's own taxable amount (`BR-CO-17`, `BR-S-09`), not the
                // sum of per-line taxes: two lines of 0.005 each round to zero apiece and
                // to one cent together.
                tax: match rate {
                    Some(rate) if category.carries_tax() => {
                        Money::new(taxable * rate / HUNDRED, currency)
                            .round_to_minor_unit()
                            .amount()
                    }
                    _ => Decimal::ZERO,
                },
                taxable,
                exemption_reason: stated.and_then(|t| t.reason.clone()),
                place_of_supply: stated
                    .map(|t| t.place_of_supply.clone())
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// The same instant, written as `zone`'s clocks read it: the calendar date a
/// line states (BT-134, BT-135) is that zone's.
fn on_the_clock(zone: &TimeZone, at: time::OffsetDateTime) -> time::OffsetDateTime {
    time::UtcOffset::from_whole_seconds(zone.local(at).offset_seconds)
        .map_or(at, |offset| at.to_offset(offset))
}

/// A one-line description of a session, for a human reading the invoice.
fn describe(cdr: &Cdr, zone: &TimeZone) -> String {
    format!(
        "{} {} ({})",
        cdr.evse_id,
        zone.local(cdr.started_at).date,
        cdr.session_id
    )
}

/// What a dimension is called on a line, in the part that priced it.
///
/// `TIME` is two supplies: minutes the vehicle was charging, and minutes a point was
/// held. The driver has to be able to check the document against the price shown
/// `[AFIR Art. 5(4)]`.
const fn dimension_name(part: Part, dimension: Dimension) -> &'static str {
    match (part, dimension) {
        (Part::Session, Dimension::Energy) => "energy",
        (Part::Session, Dimension::Time) => "charging time",
        (Part::Session, Dimension::ParkingTime) => "occupancy",
        (Part::Session, Dimension::Flat) => "session fee",
        (Part::Reservation, Dimension::Time) => "reservation",
        (Part::Reservation, Dimension::Flat) => "reservation fee",
        // `[OCPI 2.3.0 §mod_tariffs_tariffdimensiontype_enum]` lets only `FLAT` and
        // `TIME` price a reservation, so only a foreign rating reaches these.
        (Part::Reservation, Dimension::Energy) => "reservation energy",
        (Part::Reservation, Dimension::ParkingTime) => "reservation occupancy",
    }
}

const fn adjustment_name(kind: emob_tariff::AdjustmentKind) -> &'static str {
    match kind {
        emob_tariff::AdjustmentKind::Minimum => "minimum charge",
        emob_tariff::AdjustmentKind::Maximum => "maximum charge adjustment",
    }
}

#[cfg(test)]
mod tests {
    use emob_core::Activity;
    use emob_tariff::PriceLimit;

    use super::*;
    use crate::tax::TaxStatus;
    use emob_cdr::{ChargingPeriod, Cost};
    use emob_core::{Direction, Energy, PartyId, QuarterHour};
    use emob_session::{AuthPath, Provenance};
    use emob_tariff::{Chargeable, Period, PriceComponent, Tariff, TariffKind, TaxIncluded, rate};
    use rust_decimal::prelude::FromStr;
    use time::macros::{date, datetime};

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn at(minute: i64) -> time::OffsetDateTime {
        datetime!(2026-06-01 10:00 +2) + time::Duration::minutes(minute)
    }

    /// A record priced with `tariff`, delivering `energy` kWh over half an hour.
    fn record(id: &str, energy: &str, tariff: &Tariff) -> Cdr {
        let kwh = Energy::from_kwh(dec(energy)).unwrap();
        let chargeable = Chargeable::new(vec![Period::charging(at(0), at(30), kwh)]).unwrap();
        Cdr {
            key: CdrKey {
                party: PartyId::new("DE", "ABC").unwrap(),
                id: id.parse().unwrap(),
            },
            reservation: None,
            session_id: "s-1".parse().unwrap(),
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
                energy: kwh,
                activity: Activity::Charging,
                provenance: Provenance::Measured,
            }],
            total_energy: kwh,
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
                tariff_id: tariff.id.clone(),
                tariff_fingerprint: tariff.fingerprint(),
                rated: rate(tariff, &chargeable),
                reservation: None,
            }),
            supersedes: None,
        }
    }

    /// A gross tariff whose component states no VAT rate — the commonest shape,
    /// where the rate is stated on the invoice rather than on the price list.
    fn gross_tariff_without_vat() -> Tariff {
        Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("1.19"))],
        )
    }

    fn gross_tariff() -> Tariff {
        Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
        )
    }

    fn builder<'a>(records: &[&'a Cdr]) -> InvoiceBuilder<'a> {
        let mut builder = InvoiceBuilder::new(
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
        .supplied_from("DE", dec("19"))
        .due_on(date!(2026 - 07 - 15));
        for cdr in records {
            builder = builder.record(cdr);
        }
        builder
    }

    #[test]
    fn the_document_supply_period_includes_lines_crossing_the_closing_month() {
        let invoice = builder(&[])
            .subscription_currency(Currency::EUR)
            .subscription(Subscription::new(
                "Equipment hire",
                dec("1"),
                date!(2026 - 05 - 31),
                date!(2026 - 07 - 01),
            ))
            .build()
            .unwrap()
            .value;
        assert_eq!(
            (invoice.period_from, invoice.period_to),
            (date!(2026 - 05 - 31), date!(2026 - 07 - 01))
        );
        assert_eq!(invoice.lines[0].started_at.date(), invoice.period_from);
        assert_eq!(invoice.lines[0].ended_at.date(), invoice.period_to);
    }

    #[test]
    fn a_line_credit_reverses_only_the_selected_supply_and_serialises_as_one_adjustment() {
        let energy = record("kept-source", "5", &gross_tariff());
        let unrelated = record("other-source", "10", &gross_tariff());
        let mut invoice = builder(&[&energy, &unrelated]).build().unwrap().value;
        invoice
            .notes
            .push(DocumentNote::on_the_document("other driver's private note"));
        let id = &invoice.lines[0].id;
        let day = date!(2026 - 08 - 01);
        let credit = invoice
            .line_credit("CR-1", day, id, dec("1.23"), Decimal::ZERO, Decimal::ZERO)
            .unwrap();
        assert_eq!(credit.taxable_total().amount(), dec("1.23"));
        assert_eq!(credit.tax_total().amount(), dec("0.23"));
        assert_eq!(credit.payable_total().amount(), dec("1.46"));
        assert!(credit.reconciles());
        assert_eq!(credit.records(), vec![&energy.key]);
        assert_eq!(credit.lines[0].adjusts.as_deref(), Some(id.as_str()));
        let entries = crate::postings::postings_for(&credit);
        assert!(entries.balances());
        assert!(
            entries
                .postings
                .iter()
                .any(|p| p.role == crate::Role::EnergyRevenue
                    && p.side == crate::Side::Debit
                    && p.amount == dec("1.23"))
        );
        let xml = crate::en16931::write(&credit, crate::Specification::Core, crate::Syntax::Ubl)
            .unwrap()
            .value;
        assert!(xml.contains("<CreditNote ") && xml.contains("<cac:BillingReference>"));
        assert!(
            xml.contains("kept-source")
                && !xml.contains("other-source")
                && !xml.contains("private note")
        );
        assert!(xml.contains("unitCode=\"C62\""));
        assert_eq!(xml.matches("<cac:CreditNoteLine>").count(), 1);
        assert!(
            credit
                .line_credit("CR-2", day, id, Decimal::ONE, Decimal::ZERO, Decimal::ZERO)
                .is_err()
        );
        assert!(
            invoice
                .line_credit("R-1", day, id, Decimal::ONE, Decimal::ZERO, Decimal::ZERO)
                .is_err()
        );
        assert!(
            invoice
                .line_credit("CR-2", day, id, dec("0.001"), Decimal::ZERO, Decimal::ZERO)
                .is_err()
        );
    }

    #[test]
    fn line_credits_conserve_vat_cents_across_slices_and_other_lines() {
        let day = date!(2026 - 07 - 01);
        let fee = |net| Subscription::new("Fee", net, date!(2026 - 06 - 01), date!(2026 - 06 - 30));
        let invoice = builder(&[])
            .subscription_currency(Currency::EUR)
            .subscription(fee(dec("0.06")))
            .subscription(fee(dec("0.02")))
            .build()
            .unwrap()
            .value;
        let first = &invoice.lines[0].id;
        let second = &invoice.lines[1].id;
        assert_eq!(invoice.tax_total().amount(), dec("0.02"));
        let credit = |id: &str, amount, prev_net, prev_tax| {
            invoice.line_credit("CR", day, id, dec(amount), dec(prev_net), dec(prev_tax))
        };
        assert_eq!(
            credit(first, "0.03", "0", "0")
                .unwrap()
                .tax_total()
                .amount(),
            dec("0.01")
        );
        // Another three-cent credit would consume the cent belonging to the other line.
        assert!(credit(first, "0.03", "0.03", "0.01").is_err());
        assert_eq!(
            credit(first, "0.01", "0.03", "0.01")
                .unwrap()
                .tax_total()
                .amount(),
            Decimal::ZERO
        );
        assert_eq!(
            credit(first, "0.02", "0.04", "0.01")
                .unwrap()
                .tax_total()
                .amount(),
            Decimal::ZERO
        );
        // This line has a pooled VAT cent; a two-cent standalone credit cannot carry it.
        assert!(credit(second, "0.02", "0", "0").is_err());
        assert!(credit(first, "0.07", "0", "0").is_err());
        assert!(credit("missing", "0.01", "0", "0").is_err());
    }

    /// A tariff that prices a reservation beside the session it precedes.
    fn tariff_with_reservation() -> Tariff {
        Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: emob_tariff::TaxIncluded::Yes,
            elements: vec![
                emob_tariff::TariffElement {
                    components: vec![
                        PriceComponent::new(Dimension::Time, dec("6.00")).with_vat(dec("19")),
                    ],
                    restrictions: emob_tariff::Restrictions {
                        reservation: Some(emob_tariff::ReservationRestriction::Reservation),
                        ..emob_tariff::Restrictions::default()
                    },
                },
                emob_tariff::TariffElement::unrestricted(vec![
                    PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
                ]),
            ],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        }
    }

    #[test]
    fn the_rectification_loss_inside_a_measured_value_reaches_the_document() {
        // `[REA 6-A §3.2]` obliges the operator to tell "die von einem Messwert **oder
        // einer Rechnung** Betroffenen" that compensated losses are inside the number
        // they are billed for.
        let tariff = gross_tariff();
        let mut cdr = record("c-1", "10.000", &tariff);
        cdr.evidence.as_mut().unwrap().compensated_loss =
            Some(Energy::from_kwh(dec("0.150")).unwrap());

        let invoice = builder(&[&cdr])
            .build()
            .unwrap()
            .into_value_discarding_notes();
        let energy = invoice
            .lines
            .iter()
            .find(|l| l.dimension == Dimension::Energy)
            .expect("the record was priced per kWh");
        assert_eq!(
            energy.compensated_loss,
            Some(Energy::from_kwh(dec("0.150")).unwrap())
        );

        // …and it is on the EN 16931 document, in BT-127, which is the line
        // stating the measured value.
        let crossed = crate::en16931::to_en16931(&invoice, crate::en16931::Specification::Core)
            .unwrap()
            .into_value_discarding_notes();
        let note = crossed
            .invoice
            .lines
            .iter()
            .find_map(|l| l.note.as_ref())
            .expect("BT-127 is set");
        assert!(note.contains("REA 6-A"), "got {note}");
        assert!(
            note.contains("0.150"),
            "the figure itself is stated: {note}"
        );
        assert!(
            crossed.is_valid(),
            "{:?}",
            crossed.reasons().collect::<Vec<_>>()
        );

        // A line that rests on no such value says nothing extra.
        let plain = record("c-2", "10.000", &tariff);
        let plain_invoice = builder(&[&plain])
            .build()
            .unwrap()
            .into_value_discarding_notes();
        assert!(
            plain_invoice
                .lines
                .iter()
                .all(|l| l.compensated_loss.is_none())
        );
    }

    #[test]
    fn a_note_the_payer_is_owed_is_on_the_document_and_the_rest_is_not() {
        // A block size bills up to one block more than was delivered, which is the
        // payer's business. A power restriction the tariff carries is a fact about the
        // operator's own document and belongs in their queue.
        let mut tariff = gross_tariff();
        tariff.elements[0].components[0].step_size = 3_000; // whole 3 kWh blocks
        tariff.elements.push(emob_tariff::TariffElement {
            components: vec![
                PriceComponent::new(Dimension::ParkingTime, dec("1.00")).with_vat(dec("19")),
            ],
            restrictions: emob_tariff::Restrictions {
                min_power_kw: Some(dec("50")),
                ..emob_tariff::Restrictions::default()
            },
        });
        let cdr = record("c-1", "10.000", &tariff);

        let crossing = builder(&[&cdr]).build().unwrap();
        let operator_saw: Vec<String> = crossing.reasons().collect();
        let invoice = crossing.into_value_discarding_notes();

        assert!(
            invoice.notes.iter().any(|n| n.text.contains("rounded up")),
            "the block rounding is on the document: {:?}",
            invoice.notes
        );
        assert!(
            invoice
                .notes
                .iter()
                .all(|n| !n.text.contains("average power")),
            "a fault in the operator's own tariff is not: {:?}",
            invoice.notes
        );
        assert!(
            operator_saw.iter().any(|r| r.contains("average power")),
            "…and it reached the queue that can act on it: {operator_saw:?}"
        );

        // Every note names its record, because a month carries many.
        assert!(
            invoice
                .notes
                .iter()
                .all(|n| n.cdr.as_ref() == Some(&cdr.key))
        );

        // And the standard accepts the document with BG-1 on it, in both
        // syntaxes CEN/TS 16931-2 makes mandatory.
        let crossed = crate::en16931::to_en16931(&invoice, crate::en16931::Specification::Core)
            .unwrap()
            .into_value_discarding_notes();
        assert!(
            crossed.is_valid(),
            "{:?}",
            crossed.reasons().collect::<Vec<_>>()
        );
        assert!(
            crossed.invoice.notes.iter().any(|n| n
                .note
                .as_deref()
                .is_some_and(|text| text.contains("rounded up"))),
            "BT-22 carries it"
        );
    }

    #[test]
    fn a_reservation_the_driver_paid_for_reaches_the_invoice() {
        let tariff = tariff_with_reservation();
        let mut cdr = record("c-1", "10.000", &tariff);
        // Reserved at 09:30, plugged in at 10:00: half an hour at 6.00/h.
        let held = emob_tariff::Reservation::honoured(at(-30), at(0));
        cdr.reservation = Some(held);
        let cost = cdr.cost.as_mut().unwrap();
        cost.reservation = Some(emob_tariff::rate_reservation(&tariff, &held));

        let reserved = cost.reservation.as_ref().unwrap().gross();
        assert_eq!(
            reserved.to_string(),
            "3.00 EUR",
            "the reservation was priced"
        );

        let record_total = cost.gross();
        let invoice = builder(&[&cdr])
            .build()
            .unwrap()
            .into_value_discarding_notes();

        assert_eq!(
            invoice.gross_total(),
            record_total,
            "the invoice has to bill what the record says the driver owes"
        );

        // The reservation is stated first, over its own window, under its own
        // name — and the two parts share one line sequence.
        let ids: Vec<&str> = invoice.lines.iter().map(|l| l.id.as_str()).collect();
        assert_eq!(ids, ["1.1", "1.2"], "one sequence across both parts");
        assert!(
            invoice.lines[0].description.ends_with("reservation"),
            "got {}",
            invoice.lines[0].description
        );
        assert_eq!(
            (invoice.lines[0].started_at, invoice.lines[0].ended_at),
            (at(-30), at(0)),
            "a reservation's line states the window the reservation ran in"
        );
        assert_eq!(invoice.lines[1].dimension, Dimension::Energy);

        assert!(invoice.reconciles(), "the document adds up");
        let postings = crate::postings::postings_for(&invoice);
        assert!(postings.balances(), "and the books balance on it");
    }

    #[test]
    fn a_cap_over_two_vat_rates_bills_what_the_tariff_priced() {
        // Energy at 19 %, a session fee at 7 %, gross prices, and a maximum that takes €
        // 10.70 off a € 110.70 session. An allowance carries one VAT rate (BT-95, BT-96),
        // so its amount is that category's own net.
        //
        // 100.00 gross = 84.03 (19 %) + 10.00 (7 %) − 8.99 allowance, taxed at 14.26 +
        // 0.70.
        let tariff = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: emob_tariff::TaxIncluded::Yes,
            elements: vec![emob_tariff::TariffElement::unrestricted(vec![
                PriceComponent::new(Dimension::Energy, dec("10.00")).with_vat(dec("19")),
                PriceComponent::new(Dimension::Flat, dec("10.70")).with_vat(dec("7")),
            ])],
            min_price: None,
            max_price: Some(emob_tariff::PriceLimit::gross(dec("100.00"))),
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        let cdr = record("c-1", "10.000", &tariff);
        let rated = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(rated.gross().to_string(), "100.00 EUR");

        let invoice = builder(&[&cdr]).build().unwrap().value;
        assert_eq!(invoice.adjustments.len(), 1);
        assert_eq!(
            invoice.adjustments[0].kind,
            DocumentAdjustmentKind::Allowance
        );
        assert_eq!(invoice.adjustments[0].amount, dec("8.99"));
        assert_eq!(invoice.adjustments[0].vat_rate, Some(dec("19")));
        assert_eq!(invoice.taxable_total().to_string(), "85.04 EUR");
        assert_eq!(invoice.tax_total().to_string(), "14.96 EUR");
        // The whole point: the document bills the money the tariff priced.
        assert_eq!(invoice.gross_total(), rated.gross());
        assert!(invoice.reconciles());
    }

    #[test]
    fn a_gross_tariff_is_converted_once_and_rounded_at_the_line() {
        // 29.5 × 0.49 = 14.455 gross exactly. Net is 14.455 / 1.19 =
        // 12.1470588…, which the line states as 12.15 — and the difference is
        // the whole of what the document approximates.
        let tariff = gross_tariff();
        let cdr = record("c-1", "29.500", &tariff);
        let crossing = builder(&[&cdr]).build().unwrap();
        let invoice = &crossing.value;

        assert_eq!(invoice.lines.len(), 1);
        assert_eq!(invoice.lines[0].net, dec("12.15"));
        assert_eq!(invoice.taxable_total().to_string(), "12.15 EUR");
        assert_eq!(invoice.tax_total().to_string(), "2.31 EUR");
        assert_eq!(invoice.gross_total().to_string(), "14.46 EUR");
        assert!(invoice.reconciles());

        // …and it is reported rather than absorbed.
        assert!(!invoice.rounding_residual().is_zero());
        assert!(
            crossing.reasons().any(|r| r.contains("c-1")),
            "{:?}",
            crossing.notes()
        );
    }

    #[test]
    fn a_gross_priced_month_asks_for_what_its_receipts_said() {
        // Seven sessions at 0.49 gross. Their receipts state 2.45 + 3.48 + 4.07 + 5.93 +
        // 6.71 + 3.09 + 5.05 = 30.78; rounding each line's net and taxing the sum once
        // (BR-CO-17) comes to 30.76.
        let tariff = gross_tariff();
        let records: Vec<Cdr> = [
            "5.000", "7.100", "8.300", "12.100", "13.700", "6.300", "10.300",
        ]
        .iter()
        .enumerate()
        .map(|(n, kwh)| record(&format!("c-{n}"), kwh, &tariff))
        .collect();
        let receipts: Decimal = records
            .iter()
            .map(|cdr| cdr.cost.as_ref().unwrap().gross().amount())
            .sum();
        assert_eq!(receipts, dec("30.78"));

        let refs: Vec<&Cdr> = records.iter().collect();
        let crossing = builder(&refs).build().unwrap();
        let invoice = &crossing.value;
        assert!(invoice.reconciles());
        // The taxable amount is the net inside the receipts, 30.78 / 1.19 …
        assert_eq!(invoice.taxable_total().to_string(), "25.87 EUR");
        assert_eq!(invoice.tax_total().to_string(), "4.92 EUR");
        assert_eq!(invoice.gross_total().to_string(), "30.79 EUR");
        // … and the cent the tax's own rounding leaves is BT-114, stated.
        assert_eq!(invoice.payable_rounding().to_string(), "-0.01 EUR");
        assert_eq!(invoice.payable_total().amount(), receipts);
        assert!(
            crossing.reasons().any(|r| r.contains("BT-114")),
            "{:?}",
            crossing.notes()
        );
        // Each line moved at most a cent off its own price × quantity.
        for line in &invoice.lines {
            assert!((line.net - line.exact_net).abs() < dec("0.015"), "{line:?}");
        }
    }

    #[test]
    fn a_tiered_session_keeps_its_tiers_on_the_invoice() {
        // `emob-tariff` yields one line per distinct price, "which is what a
        // tiered invoice has to show". Summing them away here would take that
        // back one layer along.
        let tariff = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::No,
            elements: vec![
                emob_tariff::TariffElement {
                    components: vec![PriceComponent::new(Dimension::Energy, dec("0.30"))],
                    restrictions: emob_tariff::Restrictions {
                        max_kwh: Some(dec("10")),
                        ..emob_tariff::Restrictions::default()
                    },
                },
                emob_tariff::TariffElement::unrestricted(vec![PriceComponent::new(
                    Dimension::Energy,
                    dec("0.50"),
                )]),
            ],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        let cdr = record("c-1", "30", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;

        assert_eq!(invoice.lines.len(), 2, "{:?}", invoice.lines);
        assert_eq!(invoice.lines[0].unit_price, dec("0.30"));
        assert_eq!(invoice.lines[0].net, dec("3.00"));
        assert_eq!(invoice.lines[1].unit_price, dec("0.50"));
        assert_eq!(invoice.lines[1].net, dec("10.00"));
        assert_eq!(invoice.lines[0].id, "1.1");
        assert_eq!(invoice.lines[1].id, "1.2");
    }

    #[test]
    fn a_minimum_charge_is_a_document_level_charge_and_not_a_line() {
        // A minimum is a term of the **total** and not of any dimension: BG-21, added to
        // the taxable amount by `BR-CO-13`.
        let mut tariff = gross_tariff();
        tariff.tax_included = TaxIncluded::No;
        tariff.min_price = Some(PriceLimit::net(dec("20.00")));
        let cdr = record("c-1", "10", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;

        assert_eq!(invoice.lines.len(), 1, "{:?}", invoice.lines);
        assert_eq!(invoice.lines[0].net, dec("4.90"));
        assert_eq!(invoice.adjustments.len(), 1);
        let charge = &invoice.adjustments[0];
        assert_eq!(charge.kind, DocumentAdjustmentKind::Charge);
        assert_eq!(
            charge.amount,
            dec("15.10"),
            "stated as a positive magnitude"
        );
        assert!(charge.reason.contains("minimum charge"));

        // BT-106 − BT-107 + BT-108 = BT-109.
        assert_eq!(invoice.line_total().to_string(), "4.90 EUR");
        assert_eq!(invoice.charge_total().to_string(), "15.10 EUR");
        assert_eq!(invoice.allowance_total().to_string(), "0.00 EUR");
        assert_eq!(invoice.taxable_total().to_string(), "20.00 EUR");
        assert!(invoice.reconciles());
    }

    #[test]
    fn a_record_its_own_validator_blocks_is_not_a_record_this_layer_sends() {
        // A record assembled from a partner's document, or deserialised, never went
        // through `CdrBuilder`.
        let tariff = gross_tariff();
        let good = record("c-1", "29.500", &tariff);
        assert!(builder(&[&good]).build().is_ok());

        // The same minute in two periods is the same minute billed twice, and
        // it is the fault this layer must not pass on.
        let mut overlapping = good.clone();
        let extra = overlapping.periods[0].clone();
        overlapping.periods.push(extra);
        overlapping.total_energy =
            Energy::from_kwh(overlapping.total_energy.kwh() * Decimal::TWO).unwrap();

        let err = builder(&[&overlapping]).build().unwrap_err();
        let BillingError::NotSettleable { reasons, .. } = &err else {
            panic!("{err}");
        };
        assert!(
            reasons.iter().any(|r| r.contains("outside the session")
                || r.contains("periods")
                || r.contains("overlap")),
            "{reasons:?}"
        );

        // A warning is not a block: missing evidence is a question of the regime, which
        // the next test asks.
        let mut unsigned = good;
        unsigned.evidence = None;
        let report = emob_cdr::validate(&unsigned);
        assert!(
            report.is_settleable(),
            "a missing signature does not block here"
        );
        assert!(
            report.warnings().next().is_some(),
            "…and it is still reported"
        );
    }

    #[test]
    fn a_german_kilowatt_hour_with_nothing_behind_it_is_not_an_invoice_line() {
        // `[MessEG §33(3) Nr. 1]`: invoices resting on measured values have to be ones
        // the recipient can check.
        let tariff = gross_tariff();
        let mut unsigned = record("c-1", "29.500", &tariff);
        unsigned.evidence = None;

        let err = builder(&[&unsigned]).build().unwrap_err();
        assert!(matches!(err, BillingError::NotVerifiable { .. }), "{err}");
        assert!(err.to_string().contains("MessEG"), "{err}");

        // The regime is where the **measurement** happened, not where the supply is
        // taxed: §33 binds German commercial dealings only.
        let dutch = InvoiceBuilder::new(
            "R-1",
            date!(2026 - 07 - 01),
            (date!(2026 - 06 - 01), date!(2026 - 06 - 30)),
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            Counterparty::new(
                "CPO",
                "Amsterdam",
                TaxStatus::business("NL", "NL123456789B01"),
            ),
            Counterparty::new("Driver", "Amsterdam", TaxStatus::consumer("NL")),
        )
        .supplied_from("NL", dec("21"))
        .due_on(date!(2026 - 07 - 15))
        .record(&unsigned)
        .build();
        assert!(dutch.is_ok(), "{:?}", dutch.err());

        // …and a session fee rests on no measurement at all, so a document
        // carrying only one needs nothing behind it even here.
        let flat = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Flat, dec("1.19"))],
        );
        let mut fee_only = record("c-2", "0", &flat);
        fee_only.evidence = None;
        assert!(builder(&[&fee_only]).build().is_ok());
    }

    #[test]
    fn energy_that_flowed_out_of_the_vehicle_is_not_a_line_on_the_drivers_invoice() {
        // A V2G discharge is a supply in the **other** direction, ordinarily a
        // self-billed Gutschrift with the parties reversed `[UStG §14]`. As an invoice it
        // would demand €14.46 from the person who supplied the energy.
        let tariff = gross_tariff();
        let mut discharge = record("c-1", "29.500", &tariff);
        discharge.direction = Direction::Export;

        let err = builder(&[&discharge]).build().unwrap_err();
        assert!(
            matches!(err, BillingError::ExportNotBillable { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("Gutschrift"), "{err}");

        // One export among many imports refuses the whole document.
        let import = record("c-2", "10.000", &tariff);
        assert!(matches!(
            builder(&[&import, &discharge]).build(),
            Err(BillingError::ExportNotBillable { .. })
        ));
        // The same records without it are an ordinary invoice.
        assert!(builder(&[&import]).build().is_ok());
    }

    #[test]
    fn a_cancellation_is_the_same_document_with_a_direction_and_a_reference_back() {
        // Every figure on a Stornorechnung stays **positive**: EN 16931 carries the
        // direction in BT-3 and the UBL root element, and `BR-27` refuses a negative
        // BT-146.
        let tariff = gross_tariff();
        let cdr = record("c-1", "29.500", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;
        let storno = invoice
            .cancellation("R-1-STORNO", date!(2026 - 08 - 15), "re-rated")
            .unwrap();

        assert_eq!(storno.kind, DocumentKind::CreditNote);
        assert_eq!(storno.number, "R-1-STORNO");
        assert_eq!(storno.issued_on, date!(2026 - 08 - 15));
        assert_eq!(
            storno.cancels,
            Some(Cancelled {
                number: "R-1".to_owned(),
                issued_on: date!(2026 - 07 - 01),
            })
        );

        // Same money, same lines, same records — which is what lets a ledger
        // pair the two and see a reversal rather than a second sale.
        assert_eq!(storno.lines, invoice.lines);
        assert_eq!(storno.gross_total(), invoice.gross_total());
        assert_eq!(storno.records(), invoice.records());
        assert!(storno.lines.iter().all(|line| line.net > Decimal::ZERO));
        assert!(storno.reconciles());

        // …and cancelling a cancellation is a re-issued invoice rather than a
        // second reversal, which this crate cannot tell apart.
        assert!(matches!(
            storno.cancellation("R-1-STORNO-2", date!(2026 - 08 - 16), "re-rated"),
            Err(BillingError::NotCancellable { .. })
        ));
    }

    #[test]
    fn a_cancellation_is_a_credit_note_the_standard_accepts() {
        let tariff = gross_tariff();
        let cdr = record("c-1", "29.500", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;
        let storno = invoice
            .cancellation("R-1-STORNO", date!(2026 - 08 - 15), "re-rated")
            .unwrap();

        // BT-3 is 381 and BG-3 names the document being reversed (`BR-55`).
        let crossed =
            crate::en16931::to_en16931(&storno, crate::en16931::Specification::Core).unwrap();
        assert_eq!(
            crossed
                .value
                .invoice
                .type_code
                .as_ref()
                .map(en16931::invoice::Code::as_str),
            Some("381")
        );
        assert_eq!(crossed.value.invoice.number.as_deref(), Some("R-1-STORNO"));
        assert_eq!(crossed.value.invoice.preceding_invoices.len(), 1);
        assert_eq!(
            crossed.value.invoice.preceding_invoices[0]
                .reference
                .as_str(),
            "R-1"
        );
        assert!(
            crossed.value.is_valid(),
            "{:?}",
            crossed.value.reasons().collect::<Vec<_>>()
        );

        // UBL spells an invoice and a credit note with different root elements and
        // namespaces, so the kind has to reach the writer (`BR-CL-01`).
        for syntax in [crate::en16931::Syntax::Ubl, crate::en16931::Syntax::Cii] {
            let xml = crate::en16931::write(&storno, crate::en16931::Specification::Core, syntax)
                .unwrap()
                .value;
            assert!(xml.contains("381"), "{syntax}: {xml}");
            assert!(xml.contains("R-1"), "{syntax}: BG-3 is missing");
        }
        let ubl = crate::en16931::write(
            &storno,
            crate::en16931::Specification::Core,
            crate::en16931::Syntax::Ubl,
        )
        .unwrap()
        .value;
        assert!(ubl.contains("<CreditNote "), "{ubl}");

        // Nothing falls due on it: BT-20 says what becomes of the amount.
        assert!(
            storno.due_on.is_none() && !ubl.contains("<cbc:DueDate>"),
            "{ubl}"
        );
        assert!(ubl.contains("wird mit Rechnung R-1 verrechnet"), "{ubl}");
    }

    // 070-invoice-cancel-and-zone/SR-486
    #[test]
    fn sr_486_the_replacement_is_an_invoice_of_its_own_that_names_the_original() {
        let tariff = gross_tariff();
        let cdr = record("c-1", "29.500", &tariff);
        let original = Cancelled {
            number: "R-1".to_owned(),
            issued_on: date!(2026 - 07 - 01),
        };
        let invoice = builder(&[&cdr]).replacing(original).build().unwrap().value;
        for specification in [
            crate::en16931::Specification::Core,
            crate::en16931::Specification::PeppolBis3,
        ] {
            let crossed = crate::en16931::to_en16931(&invoice, specification).unwrap();
            let document = &crossed.value.invoice;
            assert_eq!(document.type_code.as_ref().unwrap().as_str(), "380");
            assert_eq!(document.preceding_invoices.len(), 1);
            let preceding = &document.preceding_invoices[0];
            assert_eq!(preceding.reference.as_str(), "R-1");
            assert_eq!(preceding.issue_date.unwrap().to_string(), "2026-07-01");
        }
        // Cancelled in its turn, the credit note names the replacement alone.
        let storno = invoice
            .cancellation("R-3", date!(2026 - 08 - 15), "wrong again")
            .unwrap();
        assert_eq!(storno.replaces, None);
        let crossed =
            crate::en16931::to_en16931(&storno, crate::en16931::Specification::Core).unwrap();
        let preceding = &crossed.value.invoice.preceding_invoices;
        assert_eq!(preceding.len(), 1);
        assert_eq!(preceding[0].reference.as_str(), invoice.number);
    }

    // 070-invoice-cancel-and-zone/SR-483
    #[test]
    fn sr_483_a_line_states_the_day_the_billing_zone_had() {
        use time::macros::datetime;
        let berlin = TimeZone::new("Europe/Berlin").unwrap();
        let day = |at| on_the_clock(&berlin, at).date();
        // 23:30 UTC on the last day of June is July in Berlin, and in winter too.
        assert_eq!(day(datetime!(2026-06-30 23:30 UTC)), date!(2026 - 07 - 01));
        assert_eq!(day(datetime!(2026-12-31 23:30 UTC)), date!(2027 - 01 - 01));
        // Summer time began on 2026-03-29 and ended on 2026-10-25: the cut at
        // the end of March is 22:00 UTC, the one at the end of October 23:00.
        assert_eq!(day(datetime!(2026-03-31 21:59 UTC)), date!(2026 - 03 - 31));
        assert_eq!(day(datetime!(2026-03-31 22:00 UTC)), date!(2026 - 04 - 01));
        assert_eq!(day(datetime!(2026-10-31 22:59 UTC)), date!(2026 - 10 - 31));
        assert_eq!(day(datetime!(2026-10-31 23:00 UTC)), date!(2026 - 11 - 01));
        // The instant itself does not move.
        let at = datetime!(2026-06-30 23:30 UTC);
        assert_eq!(on_the_clock(&berlin, at), at);
    }

    #[test]
    fn a_cancellation_reverses_the_books_rather_than_repeating_them() {
        // A credit note booked like the invoice it cancels would double the revenue and
        // the VAT liability.
        let tariff = gross_tariff();
        let cdr = record("c-1", "29.500", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;
        let storno = invoice
            .cancellation("R-1-STORNO", date!(2026 - 08 - 15), "re-rated")
            .unwrap();

        let billed = crate::postings::postings_for(&invoice);
        let reversed = crate::postings::postings_for(&storno);

        assert!(billed.balances() && reversed.balances());
        assert_eq!(billed.debits(), reversed.credits());
        assert_eq!(billed.credits(), reversed.debits());
        assert_eq!(
            billed.roles(),
            reversed.roles(),
            "the same accounts move, the other way"
        );
        for (one, other) in billed.postings.iter().zip(&reversed.postings) {
            assert_eq!(one.amount, other.amount);
            assert_ne!(one.side, other.side);
        }
        // …and the reversal is booked on its own issue date, not the invoice's.
        assert_eq!(reversed.booked_on, date!(2026 - 08 - 15));
        assert_eq!(reversed.reference, "R-1-STORNO");
    }

    #[test]
    fn a_bound_the_document_already_reaches_is_still_on_the_side_it_moved_the_total() {
        // 24.99 kWh at 0.40 net is 9.996 exactly, and the tariff's minimum is 10.00. The
        // line rounds to the minimum, so the charge carrying the difference is 0.00, and
        // only the exact difference says which side it is on.
        let mut tariff = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.40"))],
        );
        tariff.tax_included = TaxIncluded::No;
        tariff.min_price = Some(PriceLimit::net(dec("10.00")));
        let cdr = record("c-1", "24.990", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;

        assert_eq!(invoice.lines.len(), 1, "{:?}", invoice.lines);
        assert_eq!(invoice.lines[0].exact_net, dec("9.996"));
        assert_eq!(invoice.lines[0].net, dec("10.00"));

        assert_eq!(invoice.adjustments.len(), 1);
        let adjustment = &invoice.adjustments[0];
        assert_eq!(
            adjustment.kind,
            DocumentAdjustmentKind::Charge,
            "a minimum moves the total up, whatever the rounded difference came to"
        );
        assert_eq!(
            adjustment.amount,
            Decimal::ZERO,
            "the document's own lines already state the minimum"
        );
        assert_eq!(adjustment.exact_amount, dec("0.004"));

        assert_eq!(invoice.taxable_total().to_string(), "10.00 EUR");
        assert_eq!(
            invoice.exact_taxable_total().amount(),
            dec("10.000"),
            "the lines plus what the bound added is the tariff's own minimum"
        );
        assert!(
            invoice.rounding_residual().is_zero(),
            "the document reaches the minimum exactly, so it approximates nothing: {}",
            invoice.rounding_residual()
        );
        assert!(invoice.reconciles());
    }

    #[test]
    fn a_capped_session_is_an_allowance_and_the_document_reaches_the_cap_exactly() {
        // A cap is a document level allowance, and its amount is derived from what the
        // document states: rounding the line and the difference independently would land
        // a cent past the cap.
        let mut tariff = gross_tariff(); // 0.49 per kWh, gross, 19 %
        // The bound is stated in the basis the prices are quoted in: this
        // tariff's are gross, so this is a gross ceiling.
        tariff.max_price = Some(PriceLimit::gross(dec("10.00")));
        let cdr = record("c-1", "29.500", &tariff); // 14.455 gross, capped to 10.00
        let invoice = builder(&[&cdr]).build().unwrap().value;

        assert!(matches!(
            invoice.line_credit(
                "CR-1",
                invoice.issued_on,
                &invoice.lines[0].id,
                Decimal::ONE,
                Decimal::ZERO,
                Decimal::ZERO
            ),
            Err(BillingError::InvalidLineCredit { .. })
        ));
        assert_eq!(invoice.lines.len(), 1, "{:?}", invoice.lines);
        assert_eq!(invoice.adjustments.len(), 1);
        let allowance = &invoice.adjustments[0];
        assert_eq!(allowance.kind, DocumentAdjustmentKind::Allowance);
        assert_eq!(allowance.amount, dec("3.75"), "a positive magnitude");
        assert!(allowance.reason.contains("maximum"));

        assert_eq!(invoice.line_total().to_string(), "12.15 EUR");
        assert_eq!(invoice.taxable_total().to_string(), "8.40 EUR");
        assert_eq!(
            invoice.gross_total().to_string(),
            "10.00 EUR",
            "the tariff capped this session at ten euros, and the document says ten euros"
        );
        assert!(invoice.reconciles());

        // …and the document the standard judges is valid, which a negative
        // line amount is not — at the CEN core a partner settles against and
        // under the German profile a Rechnungseingangsplattform validates.
        let crossed =
            crate::en16931::to_en16931(&invoice, crate::en16931::Specification::Core).unwrap();
        assert!(
            crossed.value.is_valid(),
            "{:?}",
            crossed.value.reasons().collect::<Vec<_>>()
        );
        let german =
            crate::en16931::to_en16931(&invoice, crate::en16931::Specification::XRechnung).unwrap();
        assert!(
            german
                .value
                .report
                .fatal()
                .all(|finding| finding.rule.starts_with("BR-DE")),
            "an allowance must not itself be a finding: {:?}",
            german.value.reasons().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_gross_tariffs_unit_price_is_stated_net_so_the_line_reproduces_itself() {
        // BT-146 is defined **exclusive of VAT**. A gross tariff's own figure there would
        // not produce the line amount: 29.500 × 0.49 is 14.455 and the line is 12.15
        // (`PEPPOL-EN16931-R120`).
        let cdr = record("c-1", "29.500", &gross_tariff());
        let invoice = builder(&[&cdr]).build().unwrap().value;
        let line = &invoice.lines[0];

        assert_eq!(line.quantity, dec("29.500"));
        assert_eq!(line.base_quantity, Decimal::ONE);
        assert_eq!(line.unit_price, dec("0.49") / dec("1.19"));
        assert_eq!(
            line.vat_rate,
            Some(dec("19")),
            "…and the rate it was stripped at"
        );
        assert!(
            line.reconciles(),
            "BT-129 × BT-146 ÷ BT-149 = the exact BT-131"
        );
        assert_eq!(line.net, dec("12.15"));
        assert!(invoice.reconciles());
    }

    #[test]
    fn a_tariff_with_two_vat_rates_produces_two_taxable_amounts() {
        // `emob-tariff` states the rate per component, and EN 16931 wants the taxable
        // amount **per rate**.
        let tariff = Tariff::simple(
            "mixed".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("1.19")).with_vat(dec("19")),
                PriceComponent::new(Dimension::Flat, dec("1.07")).with_vat(dec("7")),
            ],
        );
        let cdr = record("c-1", "10", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;

        // 10 kWh at 1.19 gross is 11.90 → 10.00 net at 19 %.
        // The session fee is 1.07 gross → 1.00 net at 7 %.
        assert_eq!(invoice.lines.len(), 2, "{:?}", invoice.lines);
        assert_eq!(invoice.lines[0].vat_rate, Some(dec("19")));
        assert_eq!(invoice.lines[1].vat_rate, Some(dec("7")));

        let fee_credit = invoice
            .line_credit(
                "CR-FEE",
                invoice.issued_on,
                &invoice.lines[1].id,
                Decimal::ONE,
                Decimal::ZERO,
                Decimal::ZERO,
            )
            .unwrap();
        assert_eq!(fee_credit.tax.len(), 1);
        assert_eq!(fee_credit.tax_total().amount(), dec("0.07"));

        let rates: Vec<Option<Decimal>> = invoice.tax.iter().map(|t| t.rate).collect();
        assert_eq!(
            rates,
            vec![Some(dec("7")), Some(dec("19"))],
            "one subtotal per rate"
        );
        assert_eq!(invoice.tax_total().to_string(), "1.97 EUR", "1.90 + 0.07");
        assert_eq!(invoice.taxable_total().to_string(), "11.00 EUR");
        assert_eq!(invoice.gross_total().to_string(), "12.97 EUR");
        assert!(invoice.reconciles());
    }

    #[test]
    fn a_gross_line_that_states_no_rate_is_taxed_at_the_supplys_rate() {
        // The commonest tariff shape: a gross price with no VAT on the
        // component, and the rate stated on the invoice. Converting at zero and
        // then taxing at nineteen would grow the gross the driver was quoted.
        let tariff = gross_tariff_without_vat();
        let cdr = record("c-1", "10", &tariff);
        let invoice = builder(&[&cdr]).build().unwrap().value;

        assert_eq!(invoice.lines[0].vat_rate, Some(dec("19")));
        // 10 × 1.19 = 11.90 gross → 10.00 net at 19 %, and the gross the driver
        // was quoted survives the invoice.
        assert_eq!(invoice.taxable_total().to_string(), "10.00 EUR");
        assert_eq!(invoice.tax_total().to_string(), "1.90 EUR");
        assert_eq!(invoice.gross_total().to_string(), "11.90 EUR");
    }

    #[test]
    fn two_currencies_are_two_invoices() {
        let eur = gross_tariff();
        let mut chf = gross_tariff();
        chf.currency = Currency::new("CHF").unwrap();
        let a = record("c-1", "10", &eur);
        let b = record("c-2", "10", &chf);

        let err = builder(&[&a, &b]).build().unwrap_err();
        assert!(
            matches!(err, BillingError::CurrencyMismatch { .. }),
            "{err}"
        );
    }

    #[test]
    fn an_invoice_with_no_records_is_not_an_invoice() {
        let err = builder(&[]).build().unwrap_err();
        assert!(matches!(err, BillingError::NoLines), "{err}");
    }

    #[test]
    fn a_subscription_only_invoice_requires_a_currency_and_has_no_meter_reference() {
        let fee = Subscription::new("Membership", dec("10"), at(0).date(), at(0).date());
        let missing = builder(&[]).subscription(fee.clone()).build().unwrap_err();
        assert!(matches!(missing, BillingError::SubscriptionCurrencyMissing));
        let doc = builder(&[])
            .subscription(fee)
            .subscription_currency(Currency::EUR)
            .build()
            .unwrap()
            .value;
        assert!(doc.records().is_empty());
        assert_eq!(doc.payable_total().amount(), dec("11.90"));
    }

    #[test]
    fn the_unit_code_is_derived_from_the_dimension_and_never_stored_beside_it() {
        assert_eq!(unit_code(Dimension::Energy), "KWH");
        assert_eq!(unit_code(Dimension::Time), "SEC");
        assert_eq!(unit_code(Dimension::ParkingTime), "SEC");
        assert_eq!(unit_code(Dimension::Flat), "C62");
    }

    #[test]
    fn the_records_an_invoice_bills_are_listed_once_each() {
        let tariff = gross_tariff();
        let a = record("c-1", "10", &tariff);
        let b = record("c-2", "10", &tariff);
        let invoice = builder(&[&a, &b]).build().unwrap().value;
        assert_eq!(invoice.records().len(), 2);
        assert_eq!(invoice.lines.len(), 2);
    }
}
