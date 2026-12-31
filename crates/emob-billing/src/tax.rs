//! Who owes the VAT on a charging session, and in which country.
//!
//! The VAT category is a conclusion from the two parties, the supply and where the
//! electricity was drawn. [`TaxTreatment::decide`] draws it for electricity,
//! [`TaxTreatment::decide_service`] for a subscription.
//!
//! # What is supplied
//!
//! - **Charging is a supply of goods**, the electricity. Access to the equipment, support
//!   and the app are ancillary to it (Case C‑282/22, *Dyrektor Krajowej Informacji
//!   Skarbowej*, 20 April 2023) `[UStG §3]`.
//! - **Roaming is two successive supplies**, CPO to eMSP and eMSP to driver: a commission
//!   structure under Article 14(2)(c) of the VAT Directive `[UStG §3(3)]`, even though
//!   the eMSP controls neither when, where nor how much is drawn (Case C-60/23, *Digital
//!   Charging Solutions*, 17 October 2024). The eMSP buys and sells electricity, which
//!   makes it a taxable dealer.
//! - **A fixed subscription is a separate supply of services**, charged *"regardless of
//!   whether the user actually purchased electricity during the relevant period"*
//!   (C-60/23).
//!
//! # Where it is taxed
//!
//! | Supply | Place |
//! |---|---|
//! | electricity to a reseller | where the reseller is established `[UStG §3g]`, Article 38 of the VAT Directive |
//! | electricity to anybody else | where it is consumed: the charge point, Article 39 |
//! | a service to a taxable person | where the customer is established `[UStG §3a(2)]` |
//! | a service to a private person | where the supplier is established `[UStG §3a(1)]` |
//!
//! So two sessions at one post, one roaming and one paid by card, can carry different
//! VAT, and one document can carry two categories. The category is stated per line
//! ([`crate::InvoiceLine`]).
//!
//! # Who owes it
//!
//! Where a cross-border supply is taxed in the buyer's country, the recipient accounts
//! for the tax, the reverse charge `[UStG §13b]`, only if the seller is **not established
//! within that Member State** (Article 195). A seller with a branch or a registration
//! there makes a local supply at that country's rate: state it in
//! [`TaxStatus::also_established_in`].
//!
//! # What this module does not decide
//!
//! Whether a party is a reseller, whether its VAT identifier is valid today, or whether a
//! small-business exemption applies. Those facts come from the caller. A combination
//! without a category is refused.

use rust_decimal::Decimal;

use crate::error::BillingError;

/// A VAT category from UNCL 5305: `en16931`'s own type, re-exported.
///
/// Its predicates are generated from the CEN validation artefacts:
///
/// | | `carries_tax` | `requires_exemption_reason` | `forbids_exemption_reason` | `states_rate` |
/// |---|---|---|---|---|
/// | `S` Standard | ✓ | | ✓ | ✓ |
/// | `AE` Reverse charge | | ✓ | | ✓ |
/// | `O` Outside scope | | ✓ | | **✗** |
///
/// `O` is what `[UStG §3g]` produces for a reseller outside the Union: `BR-O-05` refuses
/// a line carrying BT-152 at all, even at zero.
pub use en16931::codes::VatCategory;

/// What a counterparty is, for the purpose of deciding the tax. The caller establishes
/// every fact.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TaxStatus {
    /// The ISO 3166-1 alpha-2 country the party is established in.
    pub country: String,
    /// Its VAT identifier, when it has one; `None` for a consumer.
    ///
    /// Not validated here: check it against VIES before.
    pub vat_identifier: Option<String>,
    /// Whether this party buys electricity in order to resell it, the test of
    /// `[UStG §3g]`.
    ///
    /// True for an e-mobility provider buying sessions through roaming. False for a
    /// driver, and for a fleet operator whose vehicles consume what it buys.
    pub reseller: bool,
    /// The **other** countries this party has a fixed establishment or a VAT registration
    /// in.
    ///
    /// Article 195 asks it of the **seller**: the recipient accounts for the tax only
    /// where the supplier is *not* established in the member state the tax is due in.
    /// Empty means established in [`Self::country`] and nowhere else.
    ///
    /// Article 38's second limb, "a fixed establishment *for which the goods are
    /// supplied*", is not modelled: a caller that knows it names that country in
    /// [`Self::country`] for this invoice.
    pub also_established_in: Vec<String>,
}

impl TaxStatus {
    /// A driver: established somewhere, no VAT identifier, consumes what they
    /// buy.
    #[must_use]
    pub fn consumer(country: impl Into<String>) -> Self {
        Self {
            country: country.into(),
            vat_identifier: None,
            reseller: false,
            also_established_in: Vec::new(),
        }
    }

    /// A business that consumes what it buys — a fleet, an employer.
    #[must_use]
    pub fn business(country: impl Into<String>, vat_identifier: impl Into<String>) -> Self {
        Self {
            country: country.into(),
            vat_identifier: Some(vat_identifier.into()),
            reseller: false,
            also_established_in: Vec::new(),
        }
    }

    /// An e-mobility provider buying sessions to sell on — the reseller
    /// `[UStG §3g]` names.
    #[must_use]
    pub fn reseller(country: impl Into<String>, vat_identifier: impl Into<String>) -> Self {
        Self {
            country: country.into(),
            vat_identifier: Some(vat_identifier.into()),
            reseller: true,
            also_established_in: Vec::new(),
        }
    }

    /// Also established, or VAT-registered, in these countries
    /// ([`Self::also_established_in`]).
    #[must_use]
    pub fn also_established_in<I, S>(mut self, countries: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        self.also_established_in = countries
            .into_iter()
            .map(|c| c.as_ref().to_ascii_uppercase())
            .collect();
        self
    }

    /// Whether this party is established in a country, its own or one of the others it
    /// stated: Article 195's test.
    #[must_use]
    pub fn established_in(&self, country: &str) -> bool {
        let country = country.to_ascii_uppercase();
        self.country.to_ascii_uppercase() == country
            || self
                .also_established_in
                .iter()
                .any(|c| c.to_ascii_uppercase() == country)
    }

    /// Whether this party is established inside the European Union.
    ///
    /// The list is compiled in, so a replay does not judge an old supply by a changed
    /// runtime table.
    ///
    /// `EL`, the prefix of every Greek VAT identifier, is accepted beside the ISO code
    /// `GR`: a Greek reseller read as outside the Union would drop the reverse charge in
    /// a valid document. `XI`, Northern Ireland, is not in the list: it is a prefix for
    /// goods moving there, not an establishment.
    #[must_use]
    pub fn in_the_union(&self) -> bool {
        const MEMBER_STATES: [&str; 28] = [
            "AT", "BE", "BG", "CY", "CZ", "DE", "DK", "EE", "EL", "ES", "FI", "FR", "GR", "HR",
            "HU", "IE", "IT", "LT", "LU", "LV", "MT", "NL", "PL", "PT", "RO", "SE", "SI", "SK",
        ];
        MEMBER_STATES.contains(&self.country.to_ascii_uppercase().as_str())
    }
}

/// The standard VAT rates in force, by country, at the moment an invoice is issued.
///
/// A table, because the supply can be taxed in another country than the one the points
/// stand in: sessions drawn in France and sold to a German reseller are taxed in Germany,
/// at the German rate `[UStG §3g]`. [`TaxTreatment::decide`] looks up the rate of the
/// place of supply it derived. Rates are arguments, so an invoice replayed later
/// reproduces the rate that was in force.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct VatRates(Vec<(String, Decimal)>);

impl VatRates {
    /// No rates at all — enough for an invoice that levies no tax.
    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// The standard rate in force in one country. Stating a country twice replaces the
    /// earlier figure.
    #[must_use]
    pub fn at(mut self, country: impl AsRef<str>, rate: Decimal) -> Self {
        let country = country.as_ref().to_ascii_uppercase();
        match self.0.iter_mut().find(|(c, _)| *c == country) {
            Some(entry) => entry.1 = rate,
            None => self.0.push((country, rate)),
        }
        self
    }

    /// The rate for a country, when the caller stated one.
    #[must_use]
    pub fn rate_for(&self, country: &str) -> Option<Decimal> {
        let country = country.to_ascii_uppercase();
        self.0
            .iter()
            .find(|(c, _)| *c == country)
            .map(|(_, rate)| *rate)
    }

    /// The countries a rate was stated for, for a diagnostic that has to say
    /// what the caller did supply.
    fn countries(&self) -> Vec<&str> {
        self.0.iter().map(|(c, _)| c.as_str()).collect()
    }
}

/// The tax treatment of one invoice, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TaxTreatment {
    /// The category every line of the invoice carries.
    pub category: VatCategory,
    /// The rate, as a percentage. Zero for every category but
    /// [`VatCategory::Standard`].
    pub rate: Decimal,
    /// Which country's VAT applies — the place of supply.
    pub place_of_supply: String,
    /// The sentence that goes on the invoice (BT-120).
    ///
    /// Mandatory in EN 16931 where the category levies no tax, and in German law for a
    /// reverse charge `[UStG §14a]`.
    pub reason: Option<String>,
}

impl TaxTreatment {
    /// Decide the treatment from the two parties, where the electricity was drawn, and
    /// the standard rates in force.
    ///
    /// `point_country` is where the charge point stands. `rates` is consulted only for
    /// the country the supply is taxed in, which is `point_country` unless `[UStG §3g]`
    /// moves it. See [`VatRates`].
    ///
    /// # Errors
    ///
    /// [`BillingError::NoTaxTreatment`] where the combination has no category, such as a
    /// reverse charge with no VAT identifier on one side of it (`BR-AE-*`).
    ///
    /// [`BillingError::NoVatRate`] where the supply is standard-rated and `rates` states
    /// no rate for the place of supply.
    pub fn decide(
        seller: &TaxStatus,
        buyer: &TaxStatus,
        point_country: &str,
        rates: &VatRates,
    ) -> Result<Self, BillingError> {
        let point = point_country.to_ascii_uppercase();
        let buyer_country = buyer.country.to_ascii_uppercase();

        // A supply of electricity to a taxable dealer is made where that dealer is
        // established `[UStG §3g]`: the roaming leg, and the only branch in which the
        // charge point's own country does not decide.
        if buyer.reseller {
            // Article 195: a seller established in the member state the tax is due in, by
            // a branch or a registration too, makes a local supply at that country's
            // rate.
            if seller.established_in(&buyer_country) {
                return Ok(Self {
                    rate: standard_rate(rates, &buyer_country, &point)?,
                    category: VatCategory::Standard,
                    place_of_supply: buyer_country,
                    reason: None,
                });
            }
            if !buyer.in_the_union() {
                // The place of supply is outside the Union, so no member
                // state's VAT arises at all: outside scope, not a zero-rated
                // export of goods. See `VatCategory::OutOfScope`.
                return Ok(Self {
                    category: VatCategory::OutOfScope,
                    rate: Decimal::ZERO,
                    place_of_supply: buyer_country.clone(),
                    reason: Some(format!(
                        "Place of supply {buyer_country} under [UStG §3g] (electricity supplied \
                         to a reseller established outside the Union): outside the scope of EU VAT"
                    )),
                });
            }

            // Cross-border inside the Union: the recipient accounts for the tax. EN
            // 16931's BR-AE-2 and BR-AE-3 refuse the document without both identifiers,
            // so it is refused here, where the reason can be stated.
            let (Some(seller_vat), Some(buyer_vat)) =
                (&seller.vat_identifier, &buyer.vat_identifier)
            else {
                return Err(BillingError::NoTaxTreatment {
                    reason: format!(
                        "a supply of electricity to a reseller established in {buyer_country} is \
                         taxed there [UStG §3g] and the recipient accounts for the tax \
                         [UStG §13b], which requires a VAT identifier on both parties: the \
                         seller {} and the buyer {}",
                        described(seller.vat_identifier.as_deref()),
                        described(buyer.vat_identifier.as_deref()),
                    ),
                });
            };
            return Ok(Self {
                category: VatCategory::ReverseCharge,
                rate: Decimal::ZERO,
                place_of_supply: buyer_country.clone(),
                reason: Some(format!(
                    "Reverse charge — place of supply {buyer_country} under [UStG §3g] \
                     (electricity supplied to a reseller); the recipient {buyer_vat} accounts \
                     for the VAT [UStG §13b]. Supplier {seller_vat}"
                )),
            });
        }

        // Everything else is consumed where it was drawn: where the charge point stands,
        // whatever the buyer's nationality or registration.
        Ok(Self {
            rate: standard_rate(rates, &point, &point)?,
            category: VatCategory::Standard,
            place_of_supply: point,
            reason: None,
        })
    }

    /// Decide the treatment of a **service**: the subscription C-60/23 keeps apart from
    /// the electricity.
    ///
    /// - To a **taxable person** it is supplied where that person is established
    ///   `[UStG §3a(2)]`, Article 44. Cross-border inside the Union the recipient
    ///   accounts for the tax `[UStG §13b]`.
    /// - To anybody else it is supplied where the **supplier** is `[UStG §3a(1)]`,
    ///   Article 45: a German provider's monthly fee to a Dutch driver is taxed in
    ///   Germany.
    ///
    /// A customer with a [`TaxStatus::vat_identifier`] counts as a taxable person.
    /// [`TaxStatus::reseller`] says nothing here: it decides where electricity is taxed.
    ///
    /// # Errors
    ///
    /// [`BillingError::NoTaxTreatment`] for a cross-border business supply with no VAT
    /// identifier on the seller (`BR-AE-2`), and [`BillingError::NoVatRate`] where
    /// `rates` states no rate for the place this concludes the service is taxed in.
    pub fn decide_service(
        seller: &TaxStatus,
        buyer: &TaxStatus,
        rates: &VatRates,
    ) -> Result<Self, BillingError> {
        let seller_country = seller.country.to_ascii_uppercase();
        let buyer_country = buyer.country.to_ascii_uppercase();

        // `[UStG §3a(1)]` — a service to a non-taxable person is supplied where
        // the supplier is. The driver's own country never enters into it.
        let Some(buyer_vat) = buyer.vat_identifier.as_ref() else {
            return Ok(Self {
                rate: standard_rate(rates, &seller_country, &seller_country)?,
                category: VatCategory::Standard,
                place_of_supply: seller_country,
                reason: None,
            });
        };

        // `[UStG §3a(2)]` — to a taxable person, where that person is. At home
        // that is an ordinary domestic supply; the seller being established
        // there makes it one too, for Article 195's reason.
        if seller.established_in(&buyer_country) {
            return Ok(Self {
                rate: standard_rate(rates, &buyer_country, &seller_country)?,
                category: VatCategory::Standard,
                place_of_supply: buyer_country,
                reason: None,
            });
        }

        if !buyer.in_the_union() {
            return Ok(Self {
                category: VatCategory::OutOfScope,
                rate: Decimal::ZERO,
                place_of_supply: buyer_country.clone(),
                reason: Some(format!(
                    "Place of supply {buyer_country} under [UStG §3a(2)] (a service supplied to a \
                     taxable person established outside the Union): outside the scope of EU VAT"
                )),
            });
        }

        let Some(seller_vat) = seller.vat_identifier.as_ref() else {
            return Err(BillingError::NoTaxTreatment {
                reason: format!(
                    "a service supplied to a taxable person established in {buyer_country} is \
                     taxed there [UStG §3a(2)] and the recipient accounts for the tax \
                     [UStG §13b], which requires a VAT identifier on both parties: the seller \
                     {} and the buyer has {buyer_vat}",
                    described(seller.vat_identifier.as_deref()),
                ),
            });
        };
        Ok(Self {
            category: VatCategory::ReverseCharge,
            rate: Decimal::ZERO,
            place_of_supply: buyer_country.clone(),
            reason: Some(format!(
                "Reverse charge — place of supply {buyer_country} under [UStG §3a(2)] (a service \
                 supplied to a taxable person); the recipient {buyer_vat} accounts for the VAT \
                 [UStG §13b]. Supplier {seller_vat}"
            )),
        })
    }

    /// A treatment stated outright, for a caller whose tax engine already decided.
    ///
    /// Nothing here checks that the category, the rate and the reason agree;
    /// [`crate::en16931::to_en16931`] does, against the standard's own rules.
    #[must_use]
    pub fn stated(
        category: VatCategory,
        rate: Decimal,
        place_of_supply: impl Into<String>,
        reason: Option<String>,
    ) -> Self {
        Self {
            category,
            rate,
            place_of_supply: place_of_supply.into(),
            reason,
        }
    }
}

/// The standard rate at a place of supply, or a refusal that says what was
/// asked for and what was supplied.
fn standard_rate(
    rates: &VatRates,
    place_of_supply: &str,
    point_country: &str,
) -> Result<Decimal, BillingError> {
    rates
        .rate_for(place_of_supply)
        .ok_or_else(|| BillingError::NoVatRate {
            place_of_supply: place_of_supply.to_owned(),
            point_country: point_country.to_owned(),
            stated_for: rates.countries().join(", "),
        })
}

fn described(identifier: Option<&str>) -> String {
    identifier.map_or_else(|| "has none".to_owned(), |id| format!("has {id}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::prelude::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn cpo() -> TaxStatus {
        TaxStatus::business("DE", "DE123456789")
    }

    #[test]
    fn a_driver_is_taxed_where_the_charge_point_stands() {
        // The ordinary ad-hoc leg. The driver's own country never enters into
        // it: electricity is consumed where it is drawn.
        let dutch_driver = TaxStatus::consumer("NL");
        let t = TaxTreatment::decide(
            &cpo(),
            &dutch_driver,
            "DE",
            &VatRates::new().at("DE", dec("19")),
        )
        .unwrap();
        assert_eq!(t.category, VatCategory::Standard);
        assert_eq!(t.rate, dec("19"));
        assert_eq!(t.place_of_supply, "DE");
        assert_eq!(t.reason, None, "a standard rate explains itself");
    }

    #[test]
    fn a_fleet_is_not_a_reseller_however_registered_it_is() {
        // The distinction `[UStG §3g]` turns on is *resale*, not registration.
        // A fleet with a French VAT identifier charging in Germany consumes what
        // it buys, so the supply stays German.
        let fleet = TaxStatus::business("FR", "FR12345678901");
        let t = TaxTreatment::decide(&cpo(), &fleet, "DE", &VatRates::new().at("DE", dec("19")))
            .unwrap();
        assert_eq!(t.category, VatCategory::Standard);
        assert_eq!(t.place_of_supply, "DE");
    }

    #[test]
    fn a_cross_border_reseller_moves_the_place_of_supply_and_the_tax_with_it() {
        // The roaming leg, and the one every platform gets wrong by putting the
        // charge point's rate on it.
        let emsp = TaxStatus::reseller("FR", "FR12345678901");
        let t = TaxTreatment::decide(&cpo(), &emsp, "DE", &VatRates::new().at("DE", dec("19")))
            .unwrap();
        assert_eq!(t.category, VatCategory::ReverseCharge);
        assert_eq!(
            t.rate,
            Decimal::ZERO,
            "the tax is the recipient's to declare"
        );
        assert_eq!(t.place_of_supply, "FR");
        let reason = t.reason.unwrap();
        assert!(reason.contains("Reverse charge"), "{reason}");
        assert!(reason.contains("FR12345678901"), "{reason}");
        assert!(reason.contains("DE123456789"), "{reason}");
    }

    #[test]
    fn a_domestic_reseller_is_still_a_domestic_supply() {
        // §3g moves the place of supply to where the reseller is established,
        // which here is the country the seller is already in. Nothing shifts,
        // and treating it as a reverse charge would drop tax that is due.
        let german_emsp = TaxStatus::reseller("DE", "DE987654321");
        let t = TaxTreatment::decide(
            &cpo(),
            &german_emsp,
            "DE",
            &VatRates::new().at("DE", dec("19")),
        )
        .unwrap();
        assert_eq!(t.category, VatCategory::Standard);
        assert_eq!(t.rate, dec("19"));
        assert_eq!(t.place_of_supply, "DE");
    }

    #[test]
    fn a_reverse_charge_without_both_identifiers_is_refused_here_rather_than_later() {
        // EN 16931's BR-AE-2 and BR-AE-3 refuse this invoice anyway. Refusing it
        // where the rule lives means the message names the missing identifier
        // instead of naming a rule id.
        let anonymous = TaxStatus {
            country: "FR".into(),
            vat_identifier: None,
            reseller: true,
            also_established_in: Vec::new(),
        };
        let err = TaxTreatment::decide(
            &cpo(),
            &anonymous,
            "DE",
            &VatRates::new().at("DE", dec("19")),
        )
        .unwrap_err();
        assert!(err.to_string().contains("has none"), "{err}");
        assert!(err.to_string().contains("[UStG §3g]"), "{err}");
    }

    #[test]
    fn a_seller_established_where_the_tax_is_due_owes_local_vat_not_a_reverse_charge() {
        // Article 195: a German CPO with a French branch, selling to a French eMSP, makes
        // an ordinary French supply.
        let emsp = TaxStatus::reseller("FR", "FR12345678901");
        let rates = VatRates::new().at("DE", dec("19")).at("FR", dec("20"));

        // Without the branch: the place of supply moves and the liability with
        // it, which is the ordinary roaming leg.
        let away = TaxTreatment::decide(&cpo(), &emsp, "DE", &rates).unwrap();
        assert_eq!(away.category, VatCategory::ReverseCharge);

        // With it: the place of supply still moves — Article 38 is unchanged —
        // and the liability does not.
        let registered = cpo().also_established_in(["FR"]);
        let home = TaxTreatment::decide(&registered, &emsp, "DE", &rates).unwrap();
        assert_eq!(home.category, VatCategory::Standard);
        assert_eq!(home.place_of_supply, "FR", "Article 38 still moves it");
        assert_eq!(home.rate, dec("20"), "and the rate is the place's own");
        assert_eq!(
            home.reason, None,
            "`S` forbids an exemption reason (BR-S-*)"
        );
    }

    #[test]
    fn establishment_is_asked_of_the_seller_and_is_case_insensitive() {
        let seller = TaxStatus::business("DE", "DE123456789").also_established_in(["fr", "AT"]);
        assert!(seller.established_in("DE"), "its own country");
        assert!(seller.established_in("FR"));
        assert!(seller.established_in("at"));
        assert!(!seller.established_in("NL"));
        // The ordinary case states nothing and answers only its own country.
        assert!(!TaxStatus::business("DE", "DE123456789").established_in("FR"));
    }

    #[test]
    fn a_subscription_is_a_service_and_does_not_follow_the_electricity() {
        // C-60/23: the fixed fee for access to the network is *"separate and
        // independent"* from the electricity, and a service has the general
        // place-of-supply rule.
        let cpo = TaxStatus::business("DE", "DE123456789");
        let rates = VatRates::new()
            .at("DE", dec("19"))
            .at("NL", dec("21"))
            .at("FR", dec("20"));

        // `[UStG §3a(1)]`: to a private driver, where the **supplier** is.
        let dutch_driver = TaxStatus::consumer("NL");
        let fee = TaxTreatment::decide_service(&cpo, &dutch_driver, &rates).unwrap();
        assert_eq!(fee.place_of_supply, "DE");
        assert_eq!(fee.rate, dec("19"));
        assert_eq!(fee.category, VatCategory::Standard);

        // …while the same driver's electricity is taxed where it was drawn.
        let energy = TaxTreatment::decide(&cpo, &dutch_driver, "FR", &rates).unwrap();
        assert_eq!(energy.place_of_supply, "FR");
        assert_eq!(energy.rate, dec("20"));

        // `[UStG §3a(2)]`: to a taxable person, where **that person** is, and
        // cross-border inside the Union the recipient accounts for it.
        let dutch_fleet = TaxStatus::business("NL", "NL123456789B01");
        let fee = TaxTreatment::decide_service(&cpo, &dutch_fleet, &rates).unwrap();
        assert_eq!(fee.place_of_supply, "NL");
        assert_eq!(fee.category, VatCategory::ReverseCharge);
        assert_eq!(fee.rate, Decimal::ZERO);
        assert!(fee.reason.unwrap().contains("[UStG §3a(2)]"));

        // …and at home it is an ordinary domestic supply.
        let german_fleet = TaxStatus::business("DE", "DE987654321");
        let fee = TaxTreatment::decide_service(&cpo, &german_fleet, &rates).unwrap();
        assert_eq!(fee.place_of_supply, "DE");
        assert_eq!(fee.category, VatCategory::Standard);
        assert_eq!(fee.rate, dec("19"));
    }

    #[test]
    fn the_reseller_flag_decides_electricity_and_says_nothing_about_a_service() {
        // An eMSP is a reseller of **goods** and an ordinary business customer for a
        // **service**.
        let cpo = TaxStatus::business("DE", "DE123456789");
        let emsp = TaxStatus::reseller("DE", "DE987654321");
        let rates = VatRates::new().at("DE", dec("19"));

        // Electricity: `[UStG §3g]` moves it to where the reseller is — which
        // here is home, so nothing moves and it is standard-rated.
        let energy = TaxTreatment::decide(&cpo, &emsp, "FR", &rates).unwrap();
        assert_eq!(energy.place_of_supply, "DE");

        // A service to the same party: the general rule, and the same answer by
        // a different article — which is the point. Move the party and the two
        // diverge.
        let fee = TaxTreatment::decide_service(&cpo, &emsp, &rates).unwrap();
        assert_eq!(fee.place_of_supply, "DE");

        let french_emsp = TaxStatus::reseller("FR", "FR12345678901");
        let rates = rates.at("FR", dec("20"));
        let energy = TaxTreatment::decide(&cpo, &french_emsp, "DE", &rates).unwrap();
        let fee = TaxTreatment::decide_service(&cpo, &french_emsp, &rates).unwrap();
        assert_eq!(energy.category, VatCategory::ReverseCharge);
        assert_eq!(fee.category, VatCategory::ReverseCharge);
        assert!(energy.reason.unwrap().contains("[UStG §3g]"));
        assert!(
            fee.reason.unwrap().contains("[UStG §3a(2)]"),
            "the same category, reached by the article that governs a service"
        );
    }

    #[test]
    fn a_reseller_outside_the_union_takes_the_supply_with_it() {
        let swiss = TaxStatus::reseller("CH", "CHE-123.456.789");
        let t = TaxTreatment::decide(&cpo(), &swiss, "DE", &VatRates::new().at("DE", dec("19")))
            .unwrap();
        // Outside scope, not a zero-rated export: the place of supply left the
        // Union, so no member state's VAT arises at all.
        assert_eq!(t.category, VatCategory::OutOfScope);
        assert_eq!(t.category.code(), "O");
        assert_eq!(t.rate, Decimal::ZERO);
        assert_eq!(t.place_of_supply, "CH");
        assert!(t.reason.unwrap().contains("outside the scope"));
    }

    #[test]
    fn membership_is_a_list_because_a_replay_must_not_read_todays_table() {
        assert!(TaxStatus::consumer("DE").in_the_union());
        assert!(TaxStatus::consumer("hr").in_the_union(), "case-insensitive");
        assert!(!TaxStatus::consumer("GB").in_the_union(), "left in 2020");
        assert!(!TaxStatus::consumer("NO").in_the_union());
        assert!(!TaxStatus::consumer("CH").in_the_union());
    }

    #[test]
    fn greece_is_in_the_union_under_the_prefix_its_vat_numbers_carry() {
        // The one member state whose VAT prefix is not its ISO code.
        assert!(TaxStatus::consumer("EL").in_the_union());
        assert!(TaxStatus::consumer("el").in_the_union());

        let greek = TaxStatus::reseller("EL", "EL123456789");
        let treatment = TaxTreatment::decide(
            &cpo(),
            &greek,
            "DE",
            &VatRates::new().at("DE", dec("19")).at("EL", dec("24")),
        )
        .unwrap();
        assert_eq!(
            treatment.category,
            VatCategory::ReverseCharge,
            "a Greek reseller is not a third country"
        );
        assert_eq!(treatment.place_of_supply, "EL");
    }

    #[test]
    fn the_category_predicates_are_en16931s_and_not_a_reading_of_them() {
        // `S` forbids an exemption reason where `AE` and `O` require one, and `O` states
        // no rate at all.
        assert!(VatCategory::Standard.carries_tax());
        assert!(VatCategory::Standard.forbids_exemption_reason());
        assert!(VatCategory::Standard.states_rate());

        for category in [
            VatCategory::ReverseCharge,
            VatCategory::OutOfScope,
            VatCategory::Exempt,
        ] {
            assert!(!category.carries_tax(), "{}", category.code());
            assert!(category.requires_exemption_reason(), "{}", category.code());
        }

        // The only category in the whole of UNCL 5305 that states no rate.
        assert!(!VatCategory::OutOfScope.states_rate());
        for category in VatCategory::ALL {
            assert_eq!(
                category.states_rate(),
                category != VatCategory::OutOfScope,
                "{}",
                category.code()
            );
        }

        assert_eq!(VatCategory::ReverseCharge.code(), "AE");
        assert_eq!(VatCategory::OutOfScope.code(), "O");
    }

    #[test]
    fn the_rate_belongs_to_the_place_of_supply_and_not_to_the_charge_point() {
        // A German operator running points in France, selling to a German e-mobility
        // provider: taxed in Germany `[UStG §3g]`, at 19 %.
        let german_emsp = TaxStatus::reseller("DE", "DE811111111");
        let rates = VatRates::new().at("FR", dec("20")).at("DE", dec("19"));
        let t = TaxTreatment::decide(&cpo(), &german_emsp, "FR", &rates).unwrap();
        assert_eq!(t.place_of_supply, "DE");
        assert_eq!(
            t.rate,
            dec("19"),
            "the rate has to match the place of supply"
        );

        // …and the ad-hoc leg at the same points is taxed where they stand.
        let driver = TaxStatus::consumer("DE");
        let t = TaxTreatment::decide(&cpo(), &driver, "FR", &rates).unwrap();
        assert_eq!(t.place_of_supply, "FR");
        assert_eq!(t.rate, dec("20"));
    }

    #[test]
    fn a_standard_rated_supply_with_no_rate_for_its_place_of_supply_is_refused() {
        // The failure the table exists to make visible: the caller stated the
        // rate where the points stand and the supply is taxed somewhere else.
        let german_emsp = TaxStatus::reseller("DE", "DE811111111");
        let err = TaxTreatment::decide(
            &cpo(),
            &german_emsp,
            "FR",
            &VatRates::new().at("FR", dec("20")),
        )
        .unwrap_err();
        let message = err.to_string();
        assert!(message.contains("taxed in DE"), "{message}");
        assert!(message.contains("stand in FR"), "{message}");
        assert!(message.contains("FR"), "{message}");
    }

    #[test]
    fn stating_a_country_twice_leaves_one_answer() {
        let rates = VatRates::new().at("DE", dec("16")).at("de", dec("19"));
        assert_eq!(rates.rate_for("DE"), Some(dec("19")));
        assert_eq!(rates.rate_for("de"), Some(dec("19")));
        assert_eq!(rates.rate_for("FR"), None);
    }
}
