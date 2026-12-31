//! What can stop a rated record becoming money.

use emob_core::{Currency, Money};
use rust_decimal::Decimal;

/// Everything that can go wrong between a rated CDR and an invoice, a
/// collection or a set of postings.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum BillingError {
    /// The record carries no price.
    ///
    /// An invoice line has to state an amount, and nothing is rated here: rate the record
    /// with `emob-tariff` first.
    #[error("the record {cdr} carries no price: an unrated CDR has no invoice line")]
    NotRated {
        /// Which record.
        cdr: String,
    },

    /// A line rests on a measured value and nothing behind it can be checked.
    ///
    /// An invoice based on measured values must let its recipient follow and check them
    /// `[MessEG §33(3)]`.
    #[error(
        "the record {cdr} carries a {dimension} line and no signed evidence: `[MessEG §33]` lets \
         a measured value be used in commercial dealings only where it is traceable to the \
         measurement, and requires an invoice resting on one to be checkable by the person it is \
         addressed to"
    )]
    NotVerifiable {
        /// Which record.
        cdr: String,
        /// The measured dimension the line prices.
        dimension: String,
    },

    /// The record does not pass its own validator (`emob_cdr::validate`): for instance
    /// overlapping periods that bill a minute twice, or a line whose numbers do not
    /// produce its amount.
    ///
    /// `CdrBuilder` refuses to issue such a record; one assembled from a partner's
    /// document never went through the builder.
    #[error(
        "the record {cdr} does not pass its own validator, so it is not one two parties can \
         settle against: {}",
        reasons.join("; ")
    )]
    NotSettleable {
        /// Which record.
        cdr: String,
        /// Every blocking finding, in the validator's own words.
        reasons: Vec<String>,
    },

    /// A bound is deeper than everything charged at the category it lands in, so the
    /// allowance would state a negative taxable amount.
    ///
    /// `BR-S-08` makes a category's taxable amount its lines minus its allowances. EN
    /// 16931 has no rule against a negative one on a positive invoice, so the document
    /// would validate, and no tax office accepts it.
    ///
    /// Only a rating this workspace did not compute can hold such a bound: `emob_tariff`
    /// spreads its own over as many categories as it needs. State the maximum after taxes
    /// as well, or price the session so that the cap falls inside one category.
    #[error(
        "the record {cdr} is capped by {amount} and only {available} is charged at the {} the \
         bound falls in, so that category's taxable amount would be {shortfall} — a negative \
         BT-116 under a positive invoice, which EN 16931's own rules do not forbid and no tax \
         office accepts. State the tariff's maximum after taxes as well, or price the session so \
         the cap falls inside one VAT category",
        vat.map_or_else(|| "category that states no rate".to_owned(), |rate| format!("{rate} % rate"))
    )]
    AdjustmentExceedsCategory {
        /// Which record.
        cdr: String,
        /// The category the bound falls in, as a percentage.
        vat: Option<Decimal>,
        /// The signed amount of the bound.
        amount: Decimal,
        /// What the record charges in that category.
        available: Decimal,
        /// What the category's taxable amount would come to.
        shortfall: Decimal,
    },

    /// The record carries energy that flowed **out** of the vehicle.
    ///
    /// There the driver supplies and the operator buys, which moves the party, the place
    /// of supply and the VAT liability; it is ordinarily settled as a self-billed
    /// *Gutschrift* `[UStG §14]`. Invoiced as a charge, it would demand payment from the
    /// person who supplied the energy.
    #[error(
        "the record {cdr} carries {energy} that flowed out of the vehicle: a discharge is a \
         supply in the other direction — the driver supplies and the operator buys — so it is a \
         self-billed Gutschrift [UStG §14] with the parties reversed rather than a line on this \
         invoice, and which arrangement applies is not a fact a CDR carries"
    )]
    ExportNotBillable {
        /// Which record.
        cdr: String,
        /// How much flowed out.
        energy: emob_core::Energy,
    },

    /// The document offered for cancellation is already a credit note.
    ///
    /// The answer to a wrong cancellation is a new invoice.
    #[error(
        "{number} is already a credit note: cancelling a cancellation is a re-issued invoice \
         rather than a second reversal, and which one was meant is not something this crate can \
         read off the document"
    )]
    NotCancellable {
        /// The credit note that was offered.
        number: String,
    },

    /// The requested monetary adjustment cannot be reconciled to a source line.
    #[error("invoice line cannot be credited: {reason}")]
    InvalidLineCredit {
        /// The balance, scope or precision check that prevented issuance.
        reason: &'static str,
    },

    /// Two records on one invoice are in different currencies.
    ///
    /// An EN 16931 invoice has one currency (BT-5) and every amount on it is in
    /// that currency. A month that mixes them is two invoices.
    #[error(
        "this invoice is in {invoice} and the record {cdr} is priced in {found}: an invoice states one currency"
    )]
    CurrencyMismatch {
        /// The invoice's currency.
        invoice: Currency,
        /// Which record disagrees.
        cdr: String,
        /// What it is priced in.
        found: Currency,
    },

    /// The parties and the supply have no VAT category between them.
    #[error("no VAT treatment applies: {reason}")]
    NoTaxTreatment {
        /// Which combination, and why it has no answer.
        reason: String,
    },

    /// The supply is standard-rated and no rate was stated for the country it is taxed
    /// in.
    ///
    /// Usually the `[UStG §3g]` case: the charge points stand in one country and the
    /// reseller that buys the sessions is established in another, which is the place of
    /// supply. State that country's rate too.
    #[error(
        "the supply is taxed in {place_of_supply} (the charge points stand in {point_country}) and no standard VAT rate was stated for it; rates were stated for: {stated_for}"
    )]
    NoVatRate {
        /// The country the supply is taxed in.
        place_of_supply: String,
        /// The country the charge points stand in.
        point_country: String,
        /// The countries the caller did state a rate for.
        stated_for: String,
    },

    /// A date will not fit an EN 16931 date, which bounds the year to four digits. Only
    /// an invoice this crate did not build can hold one.
    #[error(
        "the {what} is {date}, which EN 16931 cannot state: a document carries the day it was \
         issued and the day it falls due, and substituting one would put a date on the invoice \
         that nothing about the session supports"
    )]
    UnrepresentableDate {
        /// Which business term.
        what: String,
        /// The date that would not fit.
        date: String,
    },

    /// An amount will not fit the currency's minor unit.
    ///
    /// EN 16931 amounts have at most two decimals. Everything this crate produces is
    /// rounded to them, so this figure arrived too precise, or too large for the
    /// standard's type.
    #[error("{what} is {amount}, which does not fit an EN 16931 amount in {currency}")]
    UnrepresentableAmount {
        /// Which figure.
        what: String,
        /// The amount.
        amount: Decimal,
        /// The currency it is in.
        currency: Currency,
    },

    /// The invoice has no lines.
    #[error("an invoice needs at least one session or subscription line")]
    NoLines,

    /// A subscription-only invoice needs an explicit currency.
    #[error("set the subscription currency when the invoice has no charging sessions")]
    SubscriptionCurrencyMissing,

    /// A record was superseded by a correction, and both were offered, which would bill
    /// the session twice. Use `CdrLedger::live`.
    #[error("the record {cdr} is superseded by {corrector} and both were offered for billing")]
    SupersededRecord {
        /// The corrected record.
        cdr: String,
        /// The correction that replaces it.
        corrector: String,
    },

    /// A payment instruction could not be built.
    #[error("this invoice cannot be collected: {reason}")]
    NotCollectable {
        /// Why.
        reason: String,
    },

    /// Something is owed and the document does not say when.
    ///
    /// `BR-CO-25`: an invoice whose amount due is positive carries a payment due date
    /// (BT-9) or payment terms (BT-20). Both are commercial terms, so there is no
    /// default.
    #[error(
        "this invoice asks for {amount} and says nothing about when it is due: EN 16931's \
         BR-CO-25 requires a due date or payment terms on any invoice with something owing. \
         Give it `due_on` or `payment_terms`"
    )]
    NoDueDate {
        /// What is owed.
        amount: Money,
    },
}
