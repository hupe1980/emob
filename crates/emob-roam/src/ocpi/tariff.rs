//! The tariff, so that the partner can re-rate with the numbers that priced the record.
//!
//! # Restrictions that cannot cross
//!
//! An element whose restriction this build cannot evaluate is refused:
//! [`RoamError::UnevaluableRestriction`]. Without the restriction it would match more sessions
//! at the partner than here. So is a bound that OCPI's `LocalTime` or `LocalDate` cannot hold:
//! [`RoamError::RestrictionNotExpressible`]. Dropped, it would widen the element; replaced by
//! midnight, it would publish a night tariff as an all-day one.
//!
//! Inbound, an unknown restriction goes into
//! [`Restrictions::unevaluable`](emob_tariff::Restrictions::unevaluable), and the rating engine
//! does not match the element.
//!
//! # The time zone
//!
//! `22:00` is local time at the charge point, and OCPI states the zone on the Location
//! `[OCPI 2.3.0 §mod_locations_location_object]`, not on the Tariff. Every Location a tariff
//! applies at has to carry the zone the tariff was written in. [`to_ocpi`] notes
//! [`Tariff::time_zone`] so that the operator can check it.

use emob_tariff::{
    Dimension, ReservationRestriction, Restrictions, Tariff, TariffKind, TaxIncluded,
};
use ocpi_kit::types::{LocalDate, LocalTime, Number};
use ocpi_kit::v2_3_0::tariffs::{
    DayOfWeek, PriceComponent, PriceLimit, ReservationRestrictionType, TariffDimensionType,
    TariffElement, TariffRestrictions, TariffType, TaxIncluded as OcpiTaxIncluded,
};

use crate::crossing::Crossing;
use crate::error::RoamError;
use crate::ocpi::location::bounded;

/// Carry a tariff onto OCPI 2.3.0.
///
/// # Errors
///
/// [`RoamError::UnevaluableRestriction`] or [`RoamError::RestrictionNotExpressible`] for a
/// restriction that cannot cross, [`RoamError::NoRateForPriceLimit`] for a gross bound at mixed
/// VAT rates, and [`RoamError::TooLong`] or [`RoamError::InvalidString`] for an id that does
/// not fit OCPI's bound.
pub fn to_ocpi(
    tariff: &Tariff,
    party: &emob_core::PartyId,
    last_updated: time::OffsetDateTime,
) -> Result<Crossing<ocpi_kit::v2_3_0::Tariff>, RoamError> {
    let mut crossing = Crossing::lossless(());
    let mut elements = Vec::with_capacity(tariff.elements.len());

    for (index, element) in tariff.elements.iter().enumerate() {
        if let Some(restriction) = element.restrictions.unevaluable.first() {
            return Err(RoamError::UnevaluableRestriction {
                element: index,
                restriction: restriction.clone(),
            });
        }

        let components: Vec<PriceComponent> = element
            .components
            .iter()
            .map(|component| {
                PriceComponent::builder()
                    .component_type(dimension(component.dimension))
                    .price(Number::new(component.price))
                    .maybe_vat(component.vat.map(Number::new))
                    .step_size(component.step_size)
                    .build()
            })
            .collect();

        elements.push(
            TariffElement::builder()
                .price_components(components)
                .maybe_restrictions(restrictions(&element.restrictions, index)?)
                .build(),
        );
    }

    // OCPI states the zone on the Location, where it is mandatory
    // `[OCPI 2.3.0 §mod_locations_location_object]`. The note gives the value the operator's
    // Locations have to agree with.
    if tariff
        .elements
        .iter()
        .any(|element| element.restrictions.reads_the_wall_clock())
    {
        crossing.note(
            "/elements",
            format!(
                "this tariff's time, date and weekday restrictions are read on the wall clock of \
                 {}. OCPI carries that zone on the Location's `time_zone` and not on the Tariff \
                 [OCPI 2.3.0 §mod_locations_location_object], so every Location this tariff \
                 applies at must publish it — a partner evaluating these restrictions in any \
                 other zone prices the night rate at the wrong hours",
                tariff.time_zone
            ),
        );
    }

    let built = ocpi_kit::v2_3_0::Tariff::builder()
        .country_code(bounded::<2>("country_code", party.country_code())?)
        .party_id(bounded::<3>("party_id", party.party_id())?)
        .id(bounded::<36>("id", tariff.id.as_str())?)
        .currency(crate::ocpi::location::bounded_ocpi::<3>(
            "currency",
            tariff.currency.as_str(),
        )?)
        .tariff_type(kind(tariff.kind))
        .elements(elements)
        .tax_included(tax_included(tariff.tax_included))
        .maybe_start_date_time(tariff.valid_from.map(ocpi_kit::types::DateTime::from))
        .maybe_end_date_time(tariff.valid_until.map(ocpi_kit::types::DateTime::from))
        .maybe_min_price(
            tariff
                .min_price
                .map(|min| limit(min, tariff, "/min_price", &mut crossing))
                .transpose()?,
        )
        .maybe_max_price(
            tariff
                .max_price
                .map(|max| limit(max, tariff, "/max_price", &mut crossing))
                .transpose()?,
        )
        .last_updated(last_updated)
        .build();

    Ok(crossing.map(|()| built))
}

/// A price bound, in the two figures OCPI states one in.
///
/// OCPI requires `before_taxes`: "the total cost of a Charging Session before taxes can never
/// be lower than the value of the `min_price`'s `before_taxes` field" `[OCPI 2.3.0 §Tariff]`. A
/// gross bound is therefore converted at the rate the tariff's components carry
/// ([`emob_tariff::Tariff::vat_basis`]). Written there unconverted, it would be enforced 19 %
/// too high.
///
/// A tariff that states no rate counts as zero per cent, as in
/// [`emob_tariff::Rated::tax_summary`], and `before_taxes` equals the bound. Only
/// [`VatBasis::Mixed`] has no answer.
///
/// # Errors
///
/// [`RoamError::NoRateForPriceLimit`] when the prices are gross and the components carry more
/// than one VAT rate.
fn limit(
    bound: emob_tariff::PriceLimit,
    tariff: &Tariff,
    pointer: &str,
    crossing: &mut Crossing<()>,
) -> Result<PriceLimit, RoamError> {
    // Both limbs stated: nothing to derive, and they bind separately, so both
    // travel `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`.
    if let (Some(net), Some(gross)) = (bound.before_taxes, bound.after_taxes) {
        return Ok(PriceLimit {
            before_taxes: Number::new(net),
            after_taxes: Some(Number::new(gross)),
            extensions: ocpi_kit::types::Extensions::new(),
        });
    }
    let Some(amount) = bound.in_basis(tariff.tax_included) else {
        return Ok(PriceLimit::before_taxes(Number::new(
            rust_decimal::Decimal::ZERO,
        )));
    };
    // A bound stated only after taxes needs the mandatory `before_taxes`
    // derived, whichever basis the *prices* are in.
    let derive = tariff.tax_included == TaxIncluded::Yes || bound.before_taxes.is_none();
    match if derive {
        TaxIncluded::Yes
    } else {
        TaxIncluded::No
    } {
        TaxIncluded::Yes => {
            let rate = tariff
                .vat_basis()
                .rate()
                .ok_or_else(|| RoamError::NoRateForPriceLimit {
                    field: pointer.trim_start_matches('/').to_owned(),
                })?;
            let factor = rust_decimal::Decimal::ONE + rate / rust_decimal::Decimal::from(100);
            // At exactly −100 % the factor is zero and no net amount corresponds to a gross one. It
            // has its own variant, because the rate itself has to be corrected.
            if factor.is_zero() {
                return Err(RoamError::ImpossibleVatRateForPriceLimit {
                    field: pointer.trim_start_matches('/').to_owned(),
                    rate,
                });
            }
            let net = emob_core::Money::new(amount / factor, tariff.currency)
                .round_to_minor_unit()
                .amount();
            if net * factor != amount {
                crossing.note(
                    format!("{pointer}/before_taxes"),
                    format!(
                        "this tariff's prices are gross, and OCPI states a bound before taxes: {amount} at {rate} % is {net} to the minor unit, which grosses back up to {}",
                        net * factor
                    ),
                );
            }
            Ok(PriceLimit {
                before_taxes: Number::new(net),
                after_taxes: Some(Number::new(amount)),
                extensions: ocpi_kit::types::Extensions::new(),
            })
        }
        // The prices are already net, so the bound is the field's own figure
        // and the gross one would need a rate to invent.
        TaxIncluded::No | TaxIncluded::NotApplicable => {
            Ok(PriceLimit::before_taxes(Number::new(amount)))
        }
    }
}

/// A dimension in OCPI's spelling. The four are the same four.
#[must_use]
pub const fn dimension(dimension: Dimension) -> TariffDimensionType {
    match dimension {
        Dimension::Energy => TariffDimensionType::Energy,
        Dimension::Time => TariffDimensionType::Time,
        Dimension::ParkingTime => TariffDimensionType::ParkingTime,
        Dimension::Flat => TariffDimensionType::Flat,
    }
}

/// Who the tariff is for.
///
/// A contract tariff crosses as `REGULAR`. OCPI's cheap, fast and green profiles are a driver's
/// preference, which `emob-tariff` does not model.
#[must_use]
pub const fn kind(kind: TariffKind) -> TariffType {
    match kind {
        TariffKind::AdHoc => TariffType::AdHocPayment,
        TariffKind::Contract => TariffType::Regular,
    }
}

/// Whether the prices are gross or net.
#[must_use]
pub const fn tax_included(tax: TaxIncluded) -> OcpiTaxIncluded {
    match tax {
        TaxIncluded::Yes => OcpiTaxIncluded::Yes,
        TaxIncluded::No => OcpiTaxIncluded::No,
        TaxIncluded::NotApplicable => OcpiTaxIncluded::NotApplicable,
    }
}

/// The restrictions, where there are any.
///
/// # Errors
///
/// [`RoamError::RestrictionNotExpressible`] when a bound does not fit OCPI's field. It is
/// neither dropped nor replaced by a default, because both change the price.
fn restrictions(
    restrictions: &Restrictions,
    index: usize,
) -> Result<Option<TariffRestrictions>, RoamError> {
    if restrictions == &Restrictions::default() {
        return Ok(None);
    }

    let out = TariffRestrictions {
        start_time: local_time(restrictions.start_time, index, "start_time")?,
        end_time: local_time(restrictions.end_time, index, "end_time")?,
        start_date: local_date(restrictions.start_date, index, "start_date")?,
        end_date: local_date(restrictions.end_date, index, "end_date")?,
        min_kwh: restrictions.min_kwh.map(Number::new),
        max_kwh: restrictions.max_kwh.map(Number::new),
        min_power: restrictions.min_power_kw.map(Number::new),
        max_power: restrictions.max_power_kw.map(Number::new),
        min_duration: restrictions.min_duration_s,
        max_duration: restrictions.max_duration_s,
        day_of_week: restrictions.days_of_week.iter().copied().map(day).collect(),
        reservation: restrictions.reservation.map(reservation),
        ..TariffRestrictions::default()
    };

    Ok(Some(out))
}

/// A wall-clock time, which OCPI carries without a zone.
fn local_time(
    time: Option<time::Time>,
    element: usize,
    field: &'static str,
) -> Result<Option<LocalTime>, RoamError> {
    time.map(|t| {
        LocalTime::new(t.hour(), t.minute()).map_err(|error| RoamError::RestrictionNotExpressible {
            element,
            field,
            detail: error.to_string(),
        })
    })
    .transpose()
}

/// A calendar date.
fn local_date(
    date: Option<time::Date>,
    element: usize,
    field: &'static str,
) -> Result<Option<LocalDate>, RoamError> {
    date.map(|d| {
        LocalDate::new(d.year(), u8::from(d.month()), d.day()).map_err(|error| {
            RoamError::RestrictionNotExpressible {
                element,
                field,
                detail: error.to_string(),
            }
        })
    })
    .transpose()
}

/// A weekday. Both vocabularies are the seven days.
#[must_use]
pub const fn day(day: time::Weekday) -> DayOfWeek {
    match day {
        time::Weekday::Monday => DayOfWeek::Monday,
        time::Weekday::Tuesday => DayOfWeek::Tuesday,
        time::Weekday::Wednesday => DayOfWeek::Wednesday,
        time::Weekday::Thursday => DayOfWeek::Thursday,
        time::Weekday::Friday => DayOfWeek::Friday,
        time::Weekday::Saturday => DayOfWeek::Saturday,
        time::Weekday::Sunday => DayOfWeek::Sunday,
    }
}

/// A reservation restriction, in OCPI's spelling. Both vocabularies name the
/// same two outcomes.
#[must_use]
pub const fn reservation(kind: ReservationRestriction) -> ReservationRestrictionType {
    match kind {
        ReservationRestriction::Reservation => ReservationRestrictionType::Reservation,
        ReservationRestriction::ReservationExpires => {
            ReservationRestrictionType::ReservationExpires
        }
    }
}

/// The same, read back off a partner's document. The `match` has no catch-all, so an outcome
/// added to OCPI is a compile error here and not a wrong price.
#[must_use]
pub const fn reservation_from_ocpi(kind: &ReservationRestrictionType) -> ReservationRestriction {
    match kind {
        ReservationRestrictionType::Reservation => ReservationRestriction::Reservation,
        ReservationRestrictionType::ReservationExpires => {
            ReservationRestriction::ReservationExpires
        }
    }
}

/// The restrictions of a partner's tariff element that this build cannot evaluate, by name, for
/// [`Restrictions::unevaluable`]. [`emob_tariff::rate`] then does not match the element.
///
/// These are the two OCPI states in amperes: no CDR carries a current series.
#[must_use]
pub fn unevaluable_of(restrictions: &TariffRestrictions) -> Vec<String> {
    let mut out = Vec::new();
    if restrictions.min_current.is_some() {
        out.push("min_current".to_owned());
    }
    if restrictions.max_current.is_some() {
        out.push("max_current".to_owned());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_tariff::PriceComponent as Component;
    use rust_decimal::Decimal;
    use rust_decimal::prelude::FromStr;
    use time::macros::datetime;

    fn dec(text: &str) -> Decimal {
        Decimal::from_str(text).expect("a decimal")
    }

    fn party() -> emob_core::PartyId {
        emob_core::PartyId::new("DE", "ABC").unwrap()
    }

    fn simple() -> Tariff {
        Tariff::simple(
            "tariff-1".parse().unwrap(),
            emob_core::Currency::new("EUR").unwrap(),
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![Component::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
        )
    }

    #[test]
    fn the_price_the_partner_re_rates_with_is_the_exact_decimal_that_rated() {
        let crossing = to_ocpi(&simple(), &party(), datetime!(2026-01-02 10:00 UTC)).unwrap();
        let component = &crossing.value.elements[0].price_components[0];
        assert_eq!(component.price.get().to_string(), "0.49");
        assert_eq!(component.vat.unwrap().get().to_string(), "19");
        assert!(crossing.is_lossless());
    }

    #[test]
    fn an_element_this_build_cannot_evaluate_is_refused_rather_than_widened() {
        let mut tariff = simple();
        tariff.elements[0]
            .restrictions
            .unevaluable
            .push("reservation".to_owned());

        let err = to_ocpi(&tariff, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap_err();
        assert!(
            matches!(
                err,
                RoamError::UnevaluableRestriction {
                    element: 0,
                    ref restriction
                } if restriction == "reservation"
            ),
            "publishing it stripped makes the element match at the partner in conditions \
             nobody checked: {err}"
        );
    }

    #[test]
    fn a_gross_bound_crosses_as_the_bound_before_taxes_ocpi_asks_for() {
        // `min_price.before_taxes` is a net figure. A gross one written there would be enforced 19
        // % too high.
        let mut tariff = simple();
        tariff.min_price = Some(emob_tariff::PriceLimit::gross(dec("5.95")));

        let crossing = to_ocpi(&tariff, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap();
        let min = crossing.value.min_price.as_ref().unwrap();
        assert_eq!(min.before_taxes.get(), dec("5.00"), "5.95 gross at 19 %");
        assert_eq!(min.after_taxes.as_ref().unwrap().get(), dec("5.95"));
        assert!(
            crossing.is_lossless(),
            "5.00 grosses back up to exactly 5.95: {:?}",
            crossing.notes()
        );

        // Where the minor unit cannot hold the conversion exactly, a note gives the difference.
        let mut awkward = simple();
        awkward.min_price = Some(emob_tariff::PriceLimit::gross(dec("5.00")));
        let crossing = to_ocpi(&awkward, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap();
        assert_eq!(
            crossing
                .value
                .min_price
                .as_ref()
                .unwrap()
                .before_taxes
                .get(),
            dec("4.20")
        );
        assert!(
            crossing
                .reasons()
                .any(|r| r.contains("/min_price/before_taxes")),
            "{:?}",
            crossing.notes()
        );
    }

    #[test]
    fn a_gross_bound_on_a_tariff_mixing_vat_rates_is_refused() {
        // No single taxable amount corresponds to the bound, and OCPI makes the pre-tax figure
        // mandatory.
        let mut mixed = simple();
        mixed.elements[0]
            .components
            .push(Component::new(Dimension::Flat, dec("0.50")).with_vat(dec("7")));
        mixed.max_price = Some(emob_tariff::PriceLimit::gross(dec("40.00")));

        let err = to_ocpi(&mixed, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap_err();
        assert!(
            matches!(err, RoamError::NoRateForPriceLimit { ref field } if field == "max_price"),
            "{err}"
        );
    }

    #[test]
    fn a_gross_bound_on_a_tariff_that_states_no_rate_at_all_is_published() {
        // A gross price list without any VAT rate: the bound before taxes equals the bound, because
        // `Rated::tax_summary` reads an absent rate as zero.
        let mut unstated = Tariff::simple(
            "tariff-1".parse().unwrap(),
            emob_core::Currency::new("EUR").unwrap(),
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![Component::new(Dimension::Energy, dec("0.49"))],
        );
        unstated.min_price = Some(emob_tariff::PriceLimit::gross(dec("5.00")));

        let crossing = to_ocpi(&unstated, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap();
        let min = crossing.value.min_price.as_ref().unwrap();
        assert_eq!(min.before_taxes.get(), dec("5.00"));
        assert_eq!(min.after_taxes.unwrap().get(), dec("5.00"));
        assert!(
            crossing.is_lossless(),
            "nothing was rounded, so there is nothing to say: {:?}",
            crossing.notes()
        );
    }

    #[test]
    fn a_gross_bound_at_minus_one_hundred_per_cent_names_the_rate_rather_than_a_second_one() {
        // A rate this hostile has no net that grosses up to the bound. Its own
        // variant, because "correct the rate" and "you have two rates" send an
        // operator to different places.
        let mut impossible = Tariff::simple(
            "tariff-1".parse().unwrap(),
            emob_core::Currency::new("EUR").unwrap(),
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![Component::new(Dimension::Energy, dec("0.49")).with_vat(dec("-100"))],
        );
        impossible.max_price = Some(emob_tariff::PriceLimit::gross(dec("40.00")));

        let err = to_ocpi(&impossible, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap_err();
        assert!(
            matches!(
                err,
                RoamError::ImpossibleVatRateForPriceLimit { ref field, rate }
                    if field == "max_price" && rate == dec("-100")
            ),
            "{err}"
        );
    }

    #[test]
    fn a_net_tariffs_bound_is_the_figure_it_already_states() {
        let mut net = simple();
        net.tax_included = TaxIncluded::No;
        net.min_price = Some(emob_tariff::PriceLimit::net(dec("5.00")));

        let crossing = to_ocpi(&net, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap();
        let min = crossing.value.min_price.as_ref().unwrap();
        assert_eq!(min.before_taxes.get(), dec("5.00"));
        assert!(
            min.after_taxes.is_none(),
            "the gross figure would need a rate to invent"
        );
    }

    #[test]
    fn a_time_restriction_says_that_ocpi_lost_the_zone() {
        let mut tariff = simple();
        tariff.elements[0].restrictions.start_time = Some(time::macros::time!(22:00));
        tariff.elements[0].restrictions.end_time = Some(time::macros::time!(6:00));

        let crossing = to_ocpi(&tariff, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap();
        assert!(
            crossing.reasons().any(|r| r.contains("zone")),
            "a partner in another zone prices the night rate at the wrong hours"
        );
    }

    #[test]
    fn every_restriction_this_build_can_express_reaches_the_partner() {
        // A bound that is dropped widens the element at the partner, and one that is defaulted
        // moves it. Every field set here arrives with its value.
        let mut tariff = simple();
        tariff.elements[0].restrictions = Restrictions {
            start_time: Some(time::macros::time!(22:00)),
            end_time: Some(time::macros::time!(6:00)),
            start_date: Some(time::macros::date!(2026 - 04 - 01)),
            end_date: Some(time::macros::date!(2027 - 01 - 01)),
            min_kwh: Some(dec("10")),
            max_kwh: Some(dec("50")),
            min_power_kw: Some(dec("11")),
            max_power_kw: Some(dec("150")),
            min_duration_s: Some(600),
            max_duration_s: Some(7200),
            days_of_week: vec![time::Weekday::Saturday, time::Weekday::Sunday],
            reservation: Some(ReservationRestriction::ReservationExpires),
            unevaluable: Vec::new(),
        };

        let crossing = to_ocpi(&tariff, &party(), datetime!(2026-01-02 10:00 UTC)).unwrap();
        let r = crossing.value.elements[0].restrictions.as_ref().unwrap();

        assert_eq!(r.start_time.unwrap().to_string(), "22:00");
        assert_eq!(r.end_time.unwrap().to_string(), "06:00");
        assert_eq!(r.start_date.unwrap().to_string(), "2026-04-01");
        assert_eq!(r.end_date.unwrap().to_string(), "2027-01-01");
        assert_eq!(r.min_kwh.unwrap().get(), dec("10"));
        assert_eq!(r.max_kwh.unwrap().get(), dec("50"));
        assert_eq!(r.min_power.unwrap().get(), dec("11"));
        assert_eq!(r.max_power.unwrap().get(), dec("150"));
        assert_eq!(r.min_duration, Some(600));
        assert_eq!(r.max_duration, Some(7200));
        assert_eq!(r.day_of_week, vec![DayOfWeek::Saturday, DayOfWeek::Sunday]);
        assert_eq!(
            r.reservation,
            Some(ReservationRestrictionType::ReservationExpires)
        );
        // The one thing the crossing genuinely cannot carry is said.
        assert!(crossing.reasons().any(|reason| reason.contains("zone")));
    }

    #[test]
    fn an_unevaluable_restriction_arriving_is_recorded_so_the_rating_declines_it() {
        // Amperes: OCPI states a current band and no CDR carries the series to
        // judge it against, so the element matches nothing rather than being
        // widened into one that always applies.
        let inbound = TariffRestrictions {
            min_current: Some(Number::new(dec("5"))),
            ..TariffRestrictions::default()
        };
        assert_eq!(unevaluable_of(&inbound), vec!["min_current".to_owned()]);
    }

    #[test]
    fn a_reservation_restriction_is_evaluated_rather_than_refused() {
        // A `reservation` restriction is evaluated by `emob_tariff::rate_reservation` and is not in
        // the unevaluable list.
        for (ours, theirs) in [
            (
                ReservationRestriction::Reservation,
                ReservationRestrictionType::Reservation,
            ),
            (
                ReservationRestriction::ReservationExpires,
                ReservationRestrictionType::ReservationExpires,
            ),
        ] {
            assert_eq!(reservation(ours), theirs);
            assert_eq!(reservation_from_ocpi(&theirs), ours);
            assert!(
                unevaluable_of(&TariffRestrictions {
                    reservation: Some(theirs),
                    ..TariffRestrictions::default()
                })
                .is_empty()
            );
        }
    }
}
