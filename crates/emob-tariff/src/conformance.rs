//! Whether a tariff is one a public charge point may charge.
//!
//! `emob-core`'s obligation calendar judges a *point*. This judges the *tariff* at the power it
//! will be charged at `[AFIR Art. 5(4)]`:
//!
//! > At publicly accessible recharging points with a power output equal to or more than 50 kW,
//! > the ad hoc price charged by the operator shall be based on the price per kWh for the
//! > electricity delivered. In addition, the operators of those recharging points can charge an
//! > occupancy fee as a price per minute to discourage long occupancy.
//!
//! At 50 kW and above, three ad-hoc tariffs are therefore refused: one priced by the minute
//! only, one that charges for charging *time* instead of occupancy, and one with a fee per
//! session. The article lists "price per session" only for points below 50 kW.

use rust_decimal::Decimal;

use crate::tariff::{Dimension, Tariff, TariffKind, TaxIncluded};

/// Something about a tariff that a regulator would object to.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Objection {
    /// At 50 kW and above the ad-hoc price must be based on a price per kWh.
    NotEnergyBased,
    /// At 50 kW and above, time may only be charged as an occupancy fee, a price per minute for
    /// *not* charging.
    ChargesForChargingTime,
    /// At 50 kW and above, a per-session fee is a component the article does not admit.
    ///
    /// The station must show "the ad hoc price per kWh and any possible occupancy fee expressed in
    /// price per minute". "Price per session" is listed only for points below 50 kW.
    ChargesPerSession,
    /// An element prices nothing at all.
    EmptyElement {
        /// Which element, by position.
        index: usize,
    },
    /// The tariff has no elements.
    NoElements,
    /// The minimum a session costs is above the maximum, so no total satisfies
    /// both.
    MinimumAboveMaximum {
        /// The minimum.
        minimum: Decimal,
        /// The maximum.
        maximum: Decimal,
    },
    /// A time price is quoted per hour and cannot be written exactly as a price per minute, which
    /// `[AFIR Art. 5(4)]` asks for.
    ///
    /// An occupancy fee of `2.50` an hour is `0.041666…` a minute. Rounding it would show a price
    /// that is not charged `[PAngV]`, so the tariff has to be quoted differently. An hourly rate
    /// divisible by three works.
    NotShowablePerMinute {
        /// Which time dimension.
        dimension: Dimension,
        /// The price per hour that has no exact per-minute spelling.
        per_hour: Decimal,
    },
    /// A component carries a VAT rate no net-and-tax split can be computed from.
    ///
    /// A gross amount is `net × (1 + rate/100)`. At −100 % the factor is zero, and an invoice could
    /// not justify its taxable amount `[UStG §14]`.
    ImpossibleVatRate {
        /// Which dimension carried it.
        dimension: Dimension,
        /// The rate.
        rate: Decimal,
    },
    /// An element carries a restriction this build cannot evaluate.
    ///
    /// For an ad-hoc tariff this is a breach: the price has to be known before the session
    /// `[AFIR Art. 5(4)]`, and one whose conditions cannot be checked cannot be shown correctly.
    CannotBeEvaluated {
        /// Which element, by position.
        index: usize,
        /// The restrictions that could not be judged.
        restrictions: Vec<String>,
    },
    /// Every dimension an element prices is already priced unconditionally by an earlier element,
    /// so it never applies. Lawful, and almost always a mistake.
    ///
    /// Judged per dimension `[OCPI 2.3.0 §Tariff]`: an unrestricted element with only a session fee
    /// hides nothing but later session fees.
    UnreachableElement {
        /// Which element, by position.
        index: usize,
        /// The unrestricted element that shadows its first shadowed dimension.
        shadowed_by: usize,
        /// The dimensions that are already answered unconditionally.
        dimensions: Vec<Dimension>,
    },
    /// An ad-hoc tariff states no price per kilowatt-hour at all.
    ///
    /// A publicly accessible point must state "den für den jeweiligen Ladepunkt geltenden
    /// Arbeitspreis" `[PAngV §14(2)]`, per kilowatt-hour `[PAngV §14(4)]`. Every other price is
    /// "zusätzlich" `[PAngV §14(3)]`.
    ///
    /// Unlike [`Objection::NotEnergyBased`] `[AFIR Art. 5(4)]`, this has no power limit: a 22 kW
    /// post priced by the minute alone is lawful under the Regulation and an Ordnungswidrigkeit in
    /// Germany `[PAngV §20]`.
    NoArbeitspreis,
    /// A component of a consumer-facing tariff has no gross figure.
    ///
    /// An operator must state Gesamtpreise `[PAngV §3(1)]`, and the Arbeitspreis is "einschließlich
    /// der Umsatzsteuer" `[PAngV §2 Nr. 1]`. A net component without a rate cannot be turned into
    /// one; see [`crate::describe_gross`].
    NoGesamtpreis {
        /// Which component.
        dimension: Dimension,
    },
    /// A component would round a quantity up against the customer. Lawful; OCPI 3.0 has no
    /// `step_size` and advises setting it to 1.
    RoundsAgainstTheCustomer {
        /// Which dimension.
        dimension: Dimension,
        /// The block size.
        step_size: u32,
    },
}

impl Objection {
    /// Whether this makes the tariff unlawful, as opposed to merely awkward.
    #[must_use]
    pub const fn is_breach(&self) -> bool {
        match self {
            Self::NotEnergyBased
            | Self::ChargesForChargingTime
            | Self::ChargesPerSession
            | Self::EmptyElement { .. }
            | Self::NoElements
            | Self::MinimumAboveMaximum { .. }
            | Self::NotShowablePerMinute { .. }
            | Self::ImpossibleVatRate { .. }
            | Self::CannotBeEvaluated { .. }
            | Self::NoArbeitspreis
            | Self::NoGesamtpreis { .. } => true,
            Self::RoundsAgainstTheCustomer { .. } | Self::UnreachableElement { .. } => false,
        }
    }
}

impl core::fmt::Display for Objection {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotEnergyBased => write!(
                f,
                "at 50 kW and above the ad-hoc price must be based on a price per kWh"
            ),
            Self::ChargesForChargingTime => write!(
                f,
                "at 50 kW and above, time may only be charged as an occupancy fee for not charging"
            ),
            Self::ChargesPerSession => write!(
                f,
                "at 50 kW and above the station must show the price per kWh and any occupancy fee, and nothing else: a per-session fee cannot be displayed and so cannot be charged"
            ),
            Self::NotShowablePerMinute {
                dimension,
                per_hour,
            } => write!(
                f,
                "{dimension:?} is {per_hour} per hour, which has no exact price per minute ({per_hour} / 60 does not terminate): [AFIR Art. 5(4)] asks for a price per minute, and a rounded one is not the price charged. Quote an hourly rate divisible by three"
            ),
            Self::ImpossibleVatRate { dimension, rate } => write!(
                f,
                "{dimension:?} carries a VAT rate of {rate} %, from which no taxable amount can be computed: an invoice under this tariff could not state one [UStG §14]"
            ),
            Self::EmptyElement { index } => {
                write!(f, "tariff element {index} prices nothing")
            }
            Self::NoElements => write!(f, "the tariff has no elements"),
            Self::MinimumAboveMaximum { minimum, maximum } => write!(
                f,
                "the minimum {minimum} is above the maximum {maximum}: no session total satisfies both"
            ),
            Self::CannotBeEvaluated {
                index,
                restrictions,
            } => write!(
                f,
                "element {index} carries restrictions this build cannot evaluate, so its price cannot be shown before the session: {restrictions:?}"
            ),
            Self::UnreachableElement {
                index,
                shadowed_by,
                dimensions,
            } => write!(
                f,
                "element {index} prices only {dimensions:?}, which the unrestricted element {shadowed_by} already prices unconditionally, so it can never apply"
            ),
            Self::NoArbeitspreis => write!(
                f,
                "the tariff states no price per kWh: [PAngV §14(2)] wants the Arbeitspreis at the point and [PAngV §14(4)] fixes its unit at one kilowatt-hour, at every power and not only at 50 kW"
            ),
            Self::NoGesamtpreis { dimension } => write!(
                f,
                "{dimension:?} is quoted net and states no VAT rate, so it has no Gesamtpreis a consumer may be shown [PAngV §3(1)], and the Arbeitspreis is defined tax-inclusive [PAngV §2 Nr. 1]"
            ),
            Self::RoundsAgainstTheCustomer {
                dimension,
                step_size,
            } => write!(
                f,
                "{dimension:?} is billed in blocks of {step_size}, which rounds up against the customer (OCPI 3.0 removes step_size)"
            ),
        }
    }
}

/// Everything a regulator would object to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Conformance {
    /// The objections, most serious first.
    pub objections: Vec<Objection>,
}

impl Conformance {
    /// Whether the tariff may lawfully be offered.
    #[must_use]
    pub fn is_lawful(&self) -> bool {
        !self.objections.iter().any(Objection::is_breach)
    }

    /// The objections that make it unlawful.
    pub fn breaches(&self) -> impl Iterator<Item = &Objection> {
        self.objections.iter().filter(|o| o.is_breach())
    }

    /// One line per objection.
    pub fn reasons(&self) -> impl Iterator<Item = String> + '_ {
        self.objections.iter().map(ToString::to_string)
    }
}

/// A minimum above the maximum, compared before taxes and after taxes separately.
///
/// Both figures of a bound bind `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`, and with two VAT
/// rates only one of the two pairs may be inverted.
fn incoherent_bounds(tariff: &Tariff) -> Option<Objection> {
    let (minimum, maximum) = (tariff.min_price?, tariff.max_price?);
    [
        (minimum.before_taxes, maximum.before_taxes),
        (minimum.after_taxes, maximum.after_taxes),
    ]
    .into_iter()
    .find_map(|(min, max)| match (min, max) {
        (Some(min), Some(max)) if min > max => Some(Objection::MinimumAboveMaximum {
            minimum: min,
            maximum: max,
        }),
        _ => None,
    })
}

/// Check a tariff against `[AFIR Art. 5(4)]` at the power it will be charged at.
///
/// ```
/// use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind, check_afir};
/// use emob_core::{Currency, TimeZone};
/// use rust_decimal::Decimal;
/// use std::str::FromStr;
///
/// # let dec = |s: &str| Decimal::from_str(s).unwrap();
/// // A per-minute-only tariff: fine on a 22 kW post…
/// // 6.00 an hour is 0.10 a minute, which is what the driver is shown.
/// let by_the_minute = Tariff::simple(
///     "t".parse()?,
///     Currency::EUR,
///     TariffKind::AdHoc,
///     TimeZone::new("Europe/Berlin")?,
///     vec![PriceComponent::new(Dimension::Time, dec("6.00"))],
/// );
/// assert!(check_afir(&by_the_minute, dec("22")).is_lawful());
///
/// // …and unlawful on the 150 kW charger beside it.
/// assert!(!check_afir(&by_the_minute, dec("150")).is_lawful());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn check_afir(tariff: &Tariff, rated_power_kw: Decimal) -> Conformance {
    let mut objections = Vec::new();

    if tariff.elements.is_empty() {
        objections.push(Objection::NoElements);
    }
    objections.extend(incoherent_bounds(tariff));

    // Which dimensions an earlier unrestricted element already prices, and which element did it.
    // Per dimension, as selection is `[OCPI 2.3.0 §Tariff]`.
    let mut covered: Vec<(Dimension, usize)> = Vec::new();
    for (index, element) in tariff.elements.iter().enumerate() {
        if element.components.is_empty() {
            objections.push(Objection::EmptyElement { index });
        }
        if !element.restrictions.is_evaluable() && tariff.kind == TariffKind::AdHoc {
            objections.push(Objection::CannotBeEvaluated {
                index,
                restrictions: element.restrictions.unevaluable.clone(),
            });
        }

        // An element for reservations and one for sessions never compete, so neither can make the
        // other unreachable.
        if element.restrictions.reservation.is_some() {
            continue;
        }

        let mut shadowed: Vec<(Dimension, usize)> = Vec::new();
        let mut reachable = element.components.is_empty();
        for component in &element.components {
            match covered.iter().find(|(d, _)| *d == component.dimension) {
                Some(&(dimension, by)) => shadowed.push((dimension, by)),
                None => reachable = true,
            }
        }
        // Reported only when *every* dimension the element prices is already priced
        // unconditionally.
        if !reachable && let Some(&(_, shadowed_by)) = shadowed.first() {
            let mut dimensions: Vec<Dimension> = shadowed.iter().map(|(d, _)| *d).collect();
            dimensions.sort_unstable();
            dimensions.dedup();
            objections.push(Objection::UnreachableElement {
                index,
                shadowed_by,
                dimensions,
            });
        }

        if element.restrictions.is_unrestricted() {
            for component in &element.components {
                if !covered.iter().any(|(d, _)| *d == component.dimension) {
                    covered.push((component.dimension, index));
                }
            }
        }
    }

    // The article regulates the *ad-hoc* price. A contract tariff falls under Art. 5(5), a duty to
    // disclose.
    let is_fast = rated_power_kw >= Decimal::from(50);

    // The article regulates the price "for the electricity delivered". A reservation is another
    // service, so its elements are not judged here.
    let session_dimensions: Vec<Dimension> = tariff
        .elements
        .iter()
        .filter(|element| element.restrictions.reservation.is_none())
        .flat_map(|element| element.components.iter().map(|c| c.dimension))
        .collect();
    let session_prices_energy = session_dimensions.contains(&Dimension::Energy);

    if tariff.kind == TariffKind::AdHoc && is_fast && !tariff.elements.is_empty() {
        if !session_prices_energy {
            objections.push(Objection::NotEnergyBased);
        }
        // The article adds one thing to the kWh price: "an occupancy fee as a price per minute".
        if session_dimensions.contains(&Dimension::Time) {
            objections.push(Objection::ChargesForChargingTime);
        }
        if session_dimensions.contains(&Dimension::Flat) {
            objections.push(Objection::ChargesPerSession);
        }
    }

    for element in &tariff.elements {
        for component in &element.components {
            if component.step_size > 1 {
                objections.push(Objection::RoundsAgainstTheCustomer {
                    dimension: component.dimension,
                    step_size: component.step_size,
                });
            }
            // Only the ad-hoc price has to be shown per minute before the session starts.
            if tariff.kind == TariffKind::AdHoc
                && matches!(
                    component.dimension,
                    Dimension::Time | Dimension::ParkingTime
                )
                && crate::display::price_per_minute(component.price).is_none()
            {
                objections.push(Objection::NotShowablePerMinute {
                    dimension: component.dimension,
                    per_hour: component.price,
                });
            }
            if let Some(rate) = component.vat
                && (Decimal::ONE + rate / Decimal::from(100)).is_zero()
            {
                objections.push(Objection::ImpossibleVatRate {
                    dimension: component.dimension,
                    rate,
                });
            }
        }
    }

    objections.sort_by_key(|o| !o.is_breach());
    Conformance { objections }
}

/// Check a tariff against the German price-indication rules `[PAngV §14]`.
///
/// They are separate from [`check_afir`] because their scope differs. `[PAngV §14(2)]` binds
/// every publicly accessible point taking an ad-hoc payment, at any power, since 28.05.2022.
/// The first two subparagraphs of `[AFIR Art. 5(4)]` reach points deployed from 13.04.2024 at
/// 50 kW and above. The German rule is enforced by a Landesordnungsbehörde `[PAngV §20]`.
///
/// A tariff that is not [`TariffKind::AdHoc`] is outside it: `[PAngV §1(1)]` governs prices
/// stated "gegenüber Verbrauchern", and a contract tariff falls under `[AFIR Art. 5(5)]`.
///
/// # What it checks
///
/// - There is an Arbeitspreis, a price per kilowatt-hour `[PAngV §14(2)]` `[PAngV §14(4)]`.
/// - Every price has a Gesamtpreis: a net component states its VAT rate `[PAngV §3(1)]`.
///
/// Where and how the post shows the price is judged by the `[PAngV §14]` rows of
/// `emob_core::obligation`.
///
/// ```
/// use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind};
/// use emob_tariff::{check_afir, check_pangv};
/// use emob_core::{Currency, TimeZone};
/// use rust_decimal::Decimal;
/// use std::str::FromStr;
///
/// # let dec = |s: &str| Decimal::from_str(s).unwrap();
/// // 6.00 an hour on a 22 kW post: lawful under the Regulation…
/// let by_the_minute = Tariff::simple(
///     "t".parse()?,
///     Currency::EUR,
///     TariffKind::AdHoc,
///     TimeZone::new("Europe/Berlin")?,
///     vec![PriceComponent::new(Dimension::Time, dec("6.00"))],
/// );
/// assert!(check_afir(&by_the_minute, dec("22")).is_lawful());
/// // …and an Ordnungswidrigkeit in Germany, because there is no Arbeitspreis.
/// assert!(!check_pangv(&by_the_minute).is_lawful());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn check_pangv(tariff: &Tariff) -> Conformance {
    let mut objections = Vec::new();
    if tariff.kind != TariffKind::AdHoc {
        return Conformance { objections };
    }

    // The session's own elements, for the reason `check_afir` reads them:
    // a reservation is a different service over a window that ran before any
    // electricity moved, and it has no Arbeitspreis to state.
    let prices_energy = tariff
        .elements
        .iter()
        .filter(|element| element.restrictions.reservation.is_none())
        .flat_map(|element| element.components.iter())
        .any(|component| component.dimension.is_energy());
    if !prices_energy && !tariff.elements.is_empty() {
        objections.push(Objection::NoArbeitspreis);
    }

    // The Arbeitspreis includes tax `[PAngV §2 Nr. 1]`, so a net tariff needs a rate per
    // component.
    if tariff.tax_included == TaxIncluded::No {
        let mut named: Vec<Dimension> = Vec::new();
        for component in tariff.elements.iter().flat_map(|e| e.components.iter()) {
            if component.vat.is_none() && !named.contains(&component.dimension) {
                named.push(component.dimension);
                objections.push(Objection::NoGesamtpreis {
                    dimension: component.dimension,
                });
            }
        }
    }

    objections.sort_by_key(|o| !o.is_breach());
    Conformance { objections }
}

/// Check `tariff` where it is offered: at a point of `power_kw` in `country`
/// (ISO 3166-1 alpha-2). [`check_afir`] everywhere in the Union, and
/// [`check_pangv`] in Germany.
///
/// ```
/// use emob_core::{Currency, TimeZone};
/// use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind, check_at};
///
/// let by_the_minute = Tariff::simple(
///     "t".parse()?,
///     Currency::EUR,
///     TariffKind::AdHoc,
///     TimeZone::new("Europe/Berlin")?,
///     vec![PriceComponent::new(Dimension::Time, "6.00".parse()?)],
/// );
/// assert!(check_at(&by_the_minute, "22".parse()?, "AT").is_lawful());
/// assert!(!check_at(&by_the_minute, "22".parse()?, "DE").is_lawful());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[must_use]
pub fn check_at(tariff: &Tariff, power_kw: Decimal, country: &str) -> Conformance {
    let mut found = check_afir(tariff, power_kw);
    if country == "DE" {
        found.objections.extend(check_pangv(tariff).objections);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tariff::PriceLimit;
    use crate::tariff::{PriceComponent, TariffElement};
    use emob_core::Currency;
    use emob_core::TimeZone;
    use rust_decimal::prelude::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn ad_hoc(components: Vec<PriceComponent>) -> Tariff {
        Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            components,
        )
    }

    #[test]
    fn a_kwh_tariff_is_lawful_at_any_power() {
        let t = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        assert!(check_afir(&t, dec("22")).is_lawful());
        assert!(check_afir(&t, dec("350")).is_lawful());
    }

    #[test]
    fn a_per_minute_tariff_is_lawful_slow_and_unlawful_fast() {
        // The same tariff on two posts in one car park.
        let t = ad_hoc(vec![PriceComponent::new(Dimension::Time, dec("6.00"))]);
        assert!(check_afir(&t, dec("22")).is_lawful());

        let fast = check_afir(&t, dec("150"));
        assert!(!fast.is_lawful());
        assert!(fast.objections.contains(&Objection::NotEnergyBased));
        assert!(fast.reasons().any(|r| r.contains("price per kWh")));
    }

    #[test]
    fn the_fifty_kilowatt_boundary_is_inclusive() {
        let t = ad_hoc(vec![PriceComponent::new(Dimension::Time, dec("6.00"))]);
        assert!(check_afir(&t, dec("49.999")).is_lawful());
        assert!(!check_afir(&t, dec("50")).is_lawful());
    }

    #[test]
    fn an_occupancy_fee_on_top_of_kwh_is_exactly_what_the_article_permits() {
        // "In addition, the operators of those recharging points can charge an
        // occupancy fee as a price per minute."
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
        ]);
        assert!(check_afir(&t, dec("150")).is_lawful());
    }

    #[test]
    fn charging_time_dressed_up_beside_a_kwh_price_is_still_refused() {
        // Energy-based, so it passes the first test — but the extra charge is
        // for the *transfer*, not for occupancy, which the article does not
        // permit at 50 kW and above.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Time, dec("3.60")),
        ]);
        let c = check_afir(&t, dec("150"));
        assert!(!c.is_lawful());
        assert!(c.objections.contains(&Objection::ChargesForChargingTime));

        // Below 50 kW the article does not constrain the shape, so it stands.
        assert!(check_afir(&t, dec("22")).is_lawful());
    }

    #[test]
    fn a_session_fee_is_refused_on_a_fast_charger_and_permitted_below_it() {
        // The article lists "price per session" only for points below 50 kW.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::Flat, dec("0.50")),
        ]);

        let fast = check_afir(&t, dec("150"));
        assert!(!fast.is_lawful());
        assert!(fast.objections.contains(&Objection::ChargesPerSession));
        assert!(fast.reasons().any(|r| r.contains("cannot be displayed")));

        // Below 50 kW the third subparagraph lists it, so it is lawful.
        assert!(check_afir(&t, dec("22")).is_lawful());
    }

    #[test]
    fn the_only_addition_a_fast_charger_may_make_is_the_occupancy_fee() {
        // At 50 kW and above the lawful component set is {kWh} or {kWh, occupancy}.
        for extra in [Dimension::Time, Dimension::Flat] {
            let t = ad_hoc(vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(extra, dec("1.00")),
            ]);
            assert!(
                !check_afir(&t, dec("150")).is_lawful(),
                "{extra:?} is not an addition the article admits"
            );
        }
        let permitted = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
        ]);
        assert!(check_afir(&permitted, dec("150")).is_lawful());
    }

    #[test]
    fn an_hourly_price_with_no_exact_per_minute_spelling_cannot_be_shown() {
        // 2.50 an hour is 0.041666… a minute, which has no exact decimal.
        let awkward = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")),
            PriceComponent::new(Dimension::ParkingTime, dec("2.50")),
        ]);
        let c = check_afir(&awkward, dec("150"));
        assert!(!c.is_lawful());
        assert!(
            c.objections
                .iter()
                .any(|o| matches!(o, Objection::NotShowablePerMinute { .. })),
            "{:?}",
            c.objections
        );
        assert!(c.reasons().any(|r| r.contains("divisible by three")));

        // 6.00 an hour is 0.10 a minute, and 0.36 an hour is 0.006 — both
        // exact, both showable.
        for exact in ["6.00", "0.36", "3.00", "0.60"] {
            let t = ad_hoc(vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec(exact)),
            ]);
            assert!(check_afir(&t, dec("150")).is_lawful(), "{exact} per hour");
        }

        // A contract price is not shown at the point, so the display duty does
        // not reach it.
        let mut contract = awkward;
        contract.kind = TariffKind::Contract;
        assert!(check_afir(&contract, dec("22")).is_lawful());
    }

    #[test]
    fn a_vat_rate_that_admits_no_taxable_amount_is_refused() {
        // At −100 % the gross is zero for every net, so an invoice could state no taxable amount
        // `[UStG §14]`.
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("-100")),
        ]);
        let c = check_afir(&t, dec("22"));
        assert!(!c.is_lawful());
        assert!(
            c.objections
                .iter()
                .any(|o| matches!(o, Objection::ImpossibleVatRate { .. })),
            "{:?}",
            c.objections
        );
    }

    #[test]
    fn a_contract_tariff_is_not_judged_by_the_ad_hoc_rule() {
        // Art. 5(4) regulates the ad-hoc price. A provider's own contract price
        // is governed by Art. 5(5), a disclosure duty rather than a shape one.
        let t = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::Contract,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Time, dec("6.00"))],
        );
        assert!(check_afir(&t, dec("150")).is_lawful());
    }

    #[test]
    fn block_rounding_is_noted_without_being_a_breach() {
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_step_size(1000),
        ]);
        let c = check_afir(&t, dec("150"));
        assert!(c.is_lawful(), "lawful, and worth knowing about");
        assert!(
            c.objections
                .iter()
                .any(|o| matches!(o, Objection::RoundsAgainstTheCustomer { .. }))
        );
        assert!(c.reasons().any(|r| r.contains("OCPI 3.0")));
    }

    #[test]
    fn breaches_are_listed_before_notes() {
        let t = ad_hoc(vec![
            PriceComponent::new(Dimension::Time, dec("6.00")).with_step_size(60),
        ]);
        let c = check_afir(&t, dec("150"));
        assert!(c.objections[0].is_breach(), "{:?}", c.objections);
        assert_eq!(c.breaches().count(), 2);
    }

    #[test]
    fn an_empty_tariff_is_refused() {
        let t = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        assert!(!check_afir(&t, dec("22")).is_lawful());
        assert!(
            check_afir(&t, dec("22"))
                .objections
                .contains(&Objection::NoElements)
        );
    }

    #[test]
    fn a_minimum_above_the_maximum_is_incoherent() {
        let mut t = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        t.min_price = Some(PriceLimit::gross(dec("10.00")));
        t.max_price = Some(PriceLimit::gross(dec("5.00")));
        let c = check_afir(&t, dec("22"));
        assert!(!c.is_lawful());
        assert!(
            c.objections
                .iter()
                .any(|o| matches!(o, Objection::MinimumAboveMaximum { .. }))
        );
    }

    #[test]
    fn an_ad_hoc_price_that_cannot_be_evaluated_cannot_be_shown() {
        // AFIR Art. 5(4) asks for the price to be known before the session.
        // An element whose conditions this build cannot check is one whose
        // price it cannot display correctly.
        let t = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![TariffElement {
                components: vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
                restrictions: crate::tariff::Restrictions {
                    unevaluable: vec!["reservation=RESERVATION".to_owned()],
                    ..crate::tariff::Restrictions::default()
                },
            }],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        assert!(!check_afir(&t, dec("22")).is_lawful());

        // A contract tariff is a different question: it is not displayed at the
        // point, so an unevaluable restriction is a roaming integration problem
        // rather than a breach of the article.
        let mut contract = t;
        contract.kind = TariffKind::Contract;
        assert!(check_afir(&contract, dec("22")).is_lawful());
    }

    #[test]
    fn an_element_behind_an_unrestricted_one_can_never_apply() {
        let t = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![
                TariffElement::unrestricted(vec![PriceComponent::new(
                    Dimension::Energy,
                    dec("0.49"),
                )]),
                TariffElement {
                    components: vec![PriceComponent::new(Dimension::Energy, dec("0.29"))],
                    restrictions: crate::tariff::Restrictions {
                        start_time: Some(time::macros::time!(22:00)),
                        ..crate::tariff::Restrictions::default()
                    },
                },
            ],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        let c = check_afir(&t, dec("22"));
        assert!(c.is_lawful(), "lawful, and almost certainly a mistake");
        assert!(
            c.objections.iter().any(|o| matches!(
                o,
                Objection::UnreachableElement {
                    index: 1,
                    shadowed_by: 0,
                    ..
                }
            )),
            "{:?}",
            c.objections
        );
    }

    #[test]
    fn the_shape_ocpi_recommends_is_not_an_objection() {
        // "It is advised to always add a 'default' Price Component per dimension"
        // `[OCPI 2.3.0 §Tariff]`, which gives several unrestricted elements in a row. All are
        // reachable.
        let t = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![
                TariffElement {
                    components: vec![PriceComponent::new(Dimension::Energy, dec("0.29"))],
                    restrictions: crate::tariff::Restrictions {
                        start_time: Some(time::macros::time!(22:00)),
                        ..crate::tariff::Restrictions::default()
                    },
                },
                TariffElement::unrestricted(vec![PriceComponent::new(
                    Dimension::Energy,
                    dec("0.49"),
                )]),
                TariffElement::unrestricted(vec![PriceComponent::new(
                    Dimension::ParkingTime,
                    dec("6.00"),
                )]),
            ],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        let c = check_afir(&t, dec("22"));
        assert!(
            !c.objections
                .iter()
                .any(|o| matches!(o, Objection::UnreachableElement { .. })),
            "{:?}",
            c.objections
        );

        // A fourth element pricing only energy *is* unreachable: element 1 prices energy
        // unconditionally.
        let mut shadowed = t;
        shadowed
            .elements
            .push(TariffElement::unrestricted(vec![PriceComponent::new(
                Dimension::Energy,
                dec("0.99"),
            )]));
        assert!(
            check_afir(&shadowed, dec("22"))
                .objections
                .iter()
                .any(|o| matches!(
                    o,
                    Objection::UnreachableElement {
                        index: 3,
                        shadowed_by: 1,
                        ..
                    }
                ))
        );
    }

    #[test]
    fn an_element_that_prices_nothing_is_refused() {
        let t = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![TariffElement::unrestricted(vec![])],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        assert!(!check_afir(&t, dec("22")).is_lawful());
    }

    #[test]
    fn the_german_rule_reaches_the_slow_post_the_regulation_does_not() {
        // `check_pangv` and `check_afir` disagree about a 22 kW post, and both are right about
        // their own law.
        let by_the_minute = ad_hoc(vec![PriceComponent::new(Dimension::Time, dec("6.00"))]);

        assert!(
            check_afir(&by_the_minute, dec("22")).is_lawful(),
            "[AFIR Art. 5(4)] first two subparagraphs do not reach below 50 kW"
        );
        let german = check_pangv(&by_the_minute);
        assert!(!german.is_lawful());
        assert!(german.objections.contains(&Objection::NoArbeitspreis));

        // At 150 kW both object, for two reasons and two authorities.
        assert!(
            check_afir(&by_the_minute, dec("150"))
                .objections
                .contains(&Objection::NotEnergyBased)
        );

        // An energy price answers it at any power.
        let per_kwh = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        assert!(check_pangv(&per_kwh).is_lawful());
    }

    #[test]
    fn a_net_ad_hoc_price_is_not_a_gesamtpreis() {
        // A net tariff that states no rate has no Gesamtpreis `[PAngV §2 Nr. 1]` `[PAngV §3(1)]`.
        let mut net = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        net.tax_included = TaxIncluded::No;

        let objections = check_pangv(&net).objections;
        assert!(objections.contains(&Objection::NoGesamtpreis {
            dimension: Dimension::Energy
        }));

        // Stating the rate is what makes it showable, and the display module
        // agrees with this function about which tariffs those are.
        let mut with_rate = ad_hoc(vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
        ]);
        with_rate.tax_included = TaxIncluded::No;
        assert!(check_pangv(&with_rate).is_lawful());
        assert!(
            crate::describe_gross(&with_rate, time::macros::datetime!(2026-01-02 10:00 +1)).is_ok()
        );
        assert!(
            crate::describe_gross(&net, time::macros::datetime!(2026-01-02 10:00 +1)).is_err(),
            "the two answers are one answer: what cannot be shown cannot be offered"
        );

        // A gross tariff already states the figure payable.
        let gross = ad_hoc(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        assert!(check_pangv(&gross).is_lawful());
    }

    #[test]
    fn a_contract_tariff_is_not_a_consumer_price_indication() {
        // `[PAngV §1(1)]` governs prices stated to consumers. A provider's own
        // contract tariff is `[AFIR Art. 5(5)]`'s disclosure duty instead, and
        // objecting here would report a lawful B2B price list as unlawful.
        let mut contract = ad_hoc(vec![PriceComponent::new(Dimension::Time, dec("6.00"))]);
        contract.kind = TariffKind::Contract;
        assert!(check_pangv(&contract).is_lawful());
    }
}
