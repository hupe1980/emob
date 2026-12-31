//! The price, carried from the tariff that rates the session into the feed, in exact
//! decimals.
//!
//! The price a driver is shown is the price they may be charged `[AFIR Art. 5(4)]`, and
//! the feed publishes the same one `[AFIR Art. 20(2)(f)]`, so [`publish`] reads the
//! [`emob_tariff::Tariff`] itself.
//!
//! # What the profile cannot say
//!
//! `[DATEX-II-Profil Tab. A.116]` offers six price types: `basePrice`, `flatRate`,
//! `free`, `other`, `pricePerKWh` and `pricePerMinute`. A [`RateNote`] reports each gap:
//!
//! - **No price per hour.** An hourly price that does not divide into whole cents per
//!   minute is published as `other`, at the hourly figure.
//! - **No occupancy price.** `[AFIR Art. 5(4)]` permits a fee per minute for time
//!   connected and not charging from 50 kW. The profile has only the boolean
//!   `EnergyRate.combinationWithParkingFee`, so the fee is published as `other`.
//! - **No tax basis on a delivery fee.** `EnergyPrice` carries `taxIncluded` and
//!   `taxRate`; `minimumDeliveryFee` and `maximumDeliveryFee` do not.
//!
//! # Tiers in whole units
//!
//! A tier ("the first 10 kWh at 0.39, the rest at 0.59") is published with
//! `EnergyPrice.energyBasedApplicability` (`fromKWh`, `toKWh`) or
//! `EnergyPrice.timeBasedApplicability` (`fromMinute`, `toMinute`). These are
//! non-negative integers, so a lower bound rounds up and an upper bound rounds down: the
//! published band is always inside the real one, and a [`RateNote`] carries the exact
//! figure.

use core::cmp::Ordering;

use emob_core::Currency;
use emob_tariff::{Dimension, PriceComponent, Tariff, TariffKind, TaxIncluded};
use rust_decimal::Decimal;

/// The profile's price types `[DATEX-II-Profil Tab. A.116]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PriceType {
    /// A base price, to be added to the others.
    BasePrice,
    /// A flat rate, independent of the amount delivered.
    FlatRate,
    /// Free.
    Free,
    /// Something the enumeration does not name.
    Other,
    /// Per kWh of electric energy.
    PricePerKwh,
    /// Per minute of charging.
    PricePerMinute,
}

/// Ad hoc, or under a contract `[DATEX-II-Profil Tab. A.118]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RatePolicy {
    /// The price a driver with no contract pays.
    AdHoc,
    /// The price under a contract.
    Contract,
}

/// One published price.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    /// Which kind of price this is.
    pub price_type: PriceType,
    /// The amount, in the rate's currency.
    pub value: Decimal,
    /// The VAT percentage, when the component states one.
    pub tax_rate: Option<Decimal>,
    /// Whether the amount is gross. `None` where no tax regime applies.
    pub tax_included: Option<bool>,
    /// Free text the profile carries beside the number, used where the enumeration cannot
    /// state the whole truth; see [`RateNote`]. English, published with an `en` language
    /// tag. An operator can replace it.
    pub additional_information: Option<String>,
    /// The window this price applies in, when the tariff bounds one.
    pub period: Option<Period>,
    /// The delivered-energy band it applies in, when the tariff tiers on one.
    pub energy_applicability: Option<EnergyApplicability>,
    /// The elapsed-time band it applies in, when the tariff tiers on one.
    pub time_applicability: Option<TimeApplicability>,
}

/// A price's delivered-energy band, in the whole kWh the profile carries
/// `[DATEX-II-Profil]` (`EnergyPrice.energyBasedApplicability`). Always inside the real
/// band; see the module documentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EnergyApplicability {
    /// `fromKWh` — the price is valid from this much delivered.
    pub from_kwh: Option<u32>,
    /// `toKWh` — and up to this much.
    pub to_kwh: Option<u32>,
}

/// A price's elapsed-time band, in the whole minutes the profile carries
/// `[DATEX-II-Profil]` (`EnergyPrice.timeBasedApplicability`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TimeApplicability {
    /// `fromMinute` — the price is valid from this minute of the session.
    pub from_minute: Option<u32>,
    /// `toMinute` — and up to this one.
    pub to_minute: Option<u32>,
}

impl EnergyApplicability {
    /// Whether it bounds anything at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.from_kwh.is_none() && self.to_kwh.is_none()
    }
}

impl TimeApplicability {
    /// Whether it bounds anything at all.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.from_minute.is_none() && self.to_minute.is_none()
    }
}

/// A validity window, as the profile's `overallPeriod` states one.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Period {
    /// The first instant.
    pub from: Option<time::OffsetDateTime>,
    /// The last instant.
    pub until: Option<time::OffsetDateTime>,
    /// A recurring time of day, when the tariff restricts one.
    pub daily: Option<(time::Time, time::Time)>,
}

impl Period {
    /// Whether it bounds anything at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.from.is_none() && self.until.is_none() && self.daily.is_none()
    }
}

/// A published rate: a policy, a currency, and the prices under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rate {
    /// The identity the status publication addresses this rate by.
    pub id: String,
    /// Ad hoc or contract.
    pub policy: RatePolicy,
    /// The zone every [`Period::daily`] window on this rate is read in: the IANA name of
    /// [`emob_tariff::Tariff::time_zone`].
    ///
    /// The document can carry only an ISO 8601 offset, on the site.
    /// [`crate::feed::Feed::check`] uses this name to refuse a rate at a site with a
    /// different clock.
    pub time_zone: String,
    /// The currency the prices are quoted in.
    pub currency: Currency,
    /// A name for the rate, when the tariff has one worth showing.
    pub name: Option<String>,
    /// The prices.
    pub prices: Vec<Price>,
    /// A session under this rate costs at least this much.
    pub minimum_delivery_fee: Option<Decimal>,
    /// A session under this rate costs at most this much.
    pub maximum_delivery_fee: Option<Decimal>,
    /// Whether charging and parking are one combined fee `[DATEX-II-Profil Tab. 8]`. Set
    /// when the tariff prices occupancy, because unset would say that parking is free.
    pub combination_with_parking_fee: Option<bool>,
}

/// Something true about the tariff that the published rate does not say, because
/// `[DATEX-II-Profil]` has no vocabulary for it. The tariff itself is correct.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum RateNote {
    /// An occupancy fee was published as `other`: `[AFIR Art. 5(4)]` permits it, and
    /// `[DATEX-II-Profil Tab. A.116]` has no literal for it. The text beside it names the
    /// unit and the figure.
    OccupancyFeeHasNoPriceType {
        /// What the tariff charges per hour.
        hourly: Decimal,
    },
    /// An hourly price does not divide into whole cents per minute, so the feed states
    /// the **hourly** figure, as `other`, with the unit in `additionalInformation`.
    ///
    /// `2.50` an hour is `0.041666…` a minute, which the profile's `AmountOfMoney` cannot
    /// hold, and rounding would publish a price the operator does not charge `[PAngV]`.
    /// [`emob_ocpp::to_ocpp`] refuses such a tariff, and [`emob_tariff::check_afir`]
    /// calls it unlawful ad-hoc.
    ///
    /// [`emob_ocpp::to_ocpp`]: https://docs.rs/emob-ocpp
    /// [`emob_tariff::check_afir`]: emob_tariff::check_afir
    HourlyPriceHasNoExactMinute {
        /// Which time dimension.
        dimension: Dimension,
        /// What the tariff charges per hour, which is what the feed states.
        hourly: Decimal,
    },
    /// A tier boundary had to be narrowed to reach a whole unit.
    ///
    /// A lower bound rounds up and an upper bound rounds down, so the published band is
    /// inside the real one. This note carries the exact figure.
    BoundNarrowedToWholeUnits {
        /// Which field — `fromKWh`, `toKWh`, `fromMinute` or `toMinute`.
        field: &'static str,
        /// What the tariff restricts on, in the unit the field is stated in —
        /// kWh, or minutes for a duration the tariff itself holds in seconds.
        exact: Decimal,
        /// What the feed states.
        published: u32,
    },
    /// A tier's whole band falls inside one unit, so the profile cannot state it. The
    /// band is left out, and the price reads as unconditional.
    BandTooNarrowToPublish {
        /// Which applicability — `energyBasedApplicability` or
        /// `timeBasedApplicability`.
        applicability: &'static str,
        /// The lower bound, in the unit of the field: kWh, or minutes for a duration the
        /// tariff holds in seconds.
        from: Decimal,
        /// The upper bound, in the same unit.
        to: Decimal,
    },
    /// An element that prices a **reservation** was left out of the feed.
    ///
    /// `EnergyRate` states what recharging costs `[DATEX-II-Profil]`, so a reservation's
    /// rate per hour would read as the price of charging.
    ReservationPriceNotPublished {
        /// Which outcome the element priced, in `[OCPI 2.3.0]`'s own token.
        outcome: &'static str,
        /// How many price components went with it.
        components: usize,
    },
    /// A price applies only under conditions the published rate omits.
    ///
    /// The profile has no field for a tier restricted by *power* or by *weekday*, so the
    /// price reads as unconditional.
    RestrictionNotPublished {
        /// Which condition was dropped.
        restriction: &'static str,
    },
    /// A minimum or maximum delivery fee is published with no tax basis, because
    /// `minimumDeliveryFee` and `maximumDeliveryFee` are a bare `AmountOfMoney`.
    ///
    /// Raised only where the tariff states a basis.
    DeliveryFeeHasNoTaxBasis {
        /// Which bound — `minimumDeliveryFee` or `maximumDeliveryFee`.
        field: &'static str,
        /// The figure as published.
        amount: Decimal,
        /// Whether that figure includes tax, which the document cannot state.
        tax_included: bool,
    },
    /// A price applies in a daily window, and the profile states the zone of that window
    /// only as a fixed offset.
    ///
    /// `FacilityLocation.timeZone` "identifies a time zone by specifying the difference
    /// to UTC in hours and minutes, as defined in ISO 8601" `[DATEX-II-Profil]`. The
    /// table publishes the offset in force when it is issued; after a clock change it is
    /// an hour wrong until the table is published again.
    DailyWindowHasOnlyAnOffset {
        /// The zone the tariff's wall clock is actually read in.
        zone: String,
        /// The window, as published.
        from: time::Time,
        /// …and its end.
        to: time::Time,
    },
}

impl core::fmt::Display for RateNote {
    /// One line per note, for an operator queue — the same shape
    /// [`emob_tariff::RatingNote`] and `emob_core::Note` carry, because a gap
    /// in a published price and a gap in a rated one land in the same inbox.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::OccupancyFeeHasNoPriceType { hourly } => write!(
                f,
                "the occupancy fee of {hourly} per hour is published as `other`: [AFIR Art. 5(4)] permits it by name and [DATEX-II-Profil Tab. A.116] has no price type for parking, so the unit is in `additionalInformation` beside the figure"
            ),
            Self::HourlyPriceHasNoExactMinute { dimension, hourly } => write!(
                f,
                "{dimension} is priced at {hourly} per hour, which has no price per minute in whole cents: the feed states the hourly figure as `other` rather than a fraction of a cent the profile cannot carry, or a rounded price the operator does not charge [PAngV]"
            ),
            Self::BoundNarrowedToWholeUnits {
                field,
                exact,
                published,
            } => write!(
                f,
                "{field} carries whole units only: the tariff's {exact} is published as {published}, so the band stated is a subset of the band charged"
            ),
            Self::BandTooNarrowToPublish {
                applicability,
                from,
                to,
            } => write!(
                f,
                "the band {from}–{to} is narrower than one whole unit, so {applicability} is omitted and the price reads as unconditional"
            ),
            Self::ReservationPriceNotPublished {
                outcome,
                components,
            } => write!(
                f,
                "{components} price component(s) price a {outcome} and are not published: [DATEX-II-Profil]'s EnergyRate states what recharging costs, and a reservation runs before any energy is delivered"
            ),
            Self::RestrictionNotPublished { restriction } => write!(
                f,
                "this price applies only under a {restriction} condition, which [DATEX-II-Profil] cannot state: the published price reads as unconditional"
            ),
            Self::DeliveryFeeHasNoTaxBasis {
                field,
                amount,
                tax_included,
            } => write!(
                f,
                "{field} is published as {amount} {}: [DATEX-II-Profil] gives `EnergyPrice` a `taxIncluded` flag and gives the delivery fee none, so a consumer cannot tell which, and reading it the other way is out by the whole VAT rate",
                if *tax_included {
                    "including tax"
                } else {
                    "excluding tax"
                }
            ),
            Self::DailyWindowHasOnlyAnOffset { zone, from, to } => write!(
                f,
                "this price applies from {from} to {to} on the wall clock of {zone}, and [DATEX-II-Profil] carries that zone only as an ISO 8601 offset on `FacilityLocation.timeZone` — which cannot express summer time, so the table states the offset in force when it is published and a consumer reading the window six months later reads it an hour out"
            ),
        }
    }
}

/// Sixty minutes in an hour — the whole of the per-hour to per-minute problem.
const MINUTES_PER_HOUR: Decimal = Decimal::from_parts(60, 0, 0, false, 0);

/// Sixty seconds in a minute. `emob-tariff` restricts on seconds and the
/// profile's `fromMinute`/`toMinute` are whole minutes.
const SECONDS_PER_MINUTE: Decimal = Decimal::from_parts(60, 0, 0, false, 0);

/// The rate a tariff publishes, and everything the profile could not carry.
///
/// `id` becomes the rate's `idG`, which a status publication uses to send a price update,
/// so keep it stable across exports of the same tariff.
#[must_use]
pub fn publish(tariff: &Tariff, id: impl Into<String>) -> (Rate, Vec<RateNote>) {
    let mut notes = Vec::new();
    let mut prices = Vec::new();
    let mut prices_parking = false;

    let tax_included = match tariff.tax_included {
        TaxIncluded::Yes => Some(true),
        TaxIncluded::No => Some(false),
        TaxIncluded::NotApplicable => None,
    };

    for element in &tariff.elements {
        // A reservation is not recharging, and the profile states what
        // recharging costs. See `RateNote::ReservationPriceNotPublished`.
        if let Some(outcome) = element.restrictions.reservation {
            notes.push(RateNote::ReservationPriceNotPublished {
                outcome: outcome.as_str(),
                components: element.components.len(),
            });
            continue;
        }
        let period = period_of(tariff, element, &mut notes);
        let energy = energy_applicability_of(&element.restrictions, &mut notes);
        let time = time_applicability_of(&element.restrictions, &mut notes);
        for component in &element.components {
            if component.dimension == Dimension::ParkingTime {
                prices_parking = true;
            }
            prices.push(price_of(
                component,
                tariff.currency,
                tax_included,
                period.clone(),
                energy,
                time,
                &mut notes,
            ));
        }
    }

    // The delivery fees carry no tax flag of their own — the profile gives one
    // to every `EnergyPrice` and none to `EnergyRate`'s two bounds — so the one
    // figure on the rate that is a session *total* is the one it cannot qualify.
    if let Some(included) = tax_included {
        for (field, bound) in [
            (
                "minimumDeliveryFee",
                tariff
                    .min_price
                    .and_then(|p| p.in_basis(tariff.tax_included)),
            ),
            (
                "maximumDeliveryFee",
                tariff
                    .max_price
                    .and_then(|p| p.in_basis(tariff.tax_included)),
            ),
        ] {
            if let Some(amount) = bound {
                notes.push(RateNote::DeliveryFeeHasNoTaxBasis {
                    field,
                    amount,
                    tax_included: included,
                });
            }
        }
    }

    let rate = Rate {
        id: id.into(),
        policy: match tariff.kind {
            TariffKind::AdHoc => RatePolicy::AdHoc,
            TariffKind::Contract => RatePolicy::Contract,
        },
        time_zone: tariff.time_zone.to_string(),
        currency: tariff.currency,
        name: None,
        prices,
        // The feed has one field per bound and
        // `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]` has two figures. Publish the one
        // in the tariff's own basis; the rating enforces both.
        minimum_delivery_fee: tariff
            .min_price
            .and_then(|p| p.in_basis(tariff.tax_included)),
        maximum_delivery_fee: tariff
            .max_price
            .and_then(|p| p.in_basis(tariff.tax_included)),
        combination_with_parking_fee: prices_parking.then_some(false),
    };
    (rate, notes)
}

/// An hourly price as a price per minute, when sixty divides it into whole cents.
///
/// `None` otherwise, and the caller publishes the hourly figure: the profile's
/// `AmountOfMoney` has two places after the point, so `0.30` an hour (`0.005` a minute)
/// does not fit either, and a rounded price is not the operator's `[PAngV]`.
fn exact_per_minute(hourly: Decimal) -> Option<Decimal> {
    let per_minute = hourly / MINUTES_PER_HOUR;
    (per_minute * MINUTES_PER_HOUR == hourly && crate::datex::wire::in_cents(per_minute))
        .then_some(per_minute)
}

/// A time price, in the terms `[DATEX-II-Profil Tab. A.116]` has for one.
///
/// Charging time is `pricePerMinute` where sixty divides the hour into whole cents;
/// otherwise, and always for occupancy, the literal is `other`. The hourly figure is
/// published where there is no exact price per minute.
fn time_price(
    dimension: Dimension,
    hourly: Decimal,
    currency: Currency,
    notes: &mut Vec<RateNote>,
) -> (PriceType, Decimal, Option<String>) {
    // The one surcharge `[AFIR Art. 5(4)]` names, and the one the profile has no
    // literal for — true of every occupancy fee, exact or not.
    let occupancy = dimension == Dimension::ParkingTime;
    if occupancy {
        notes.push(RateNote::OccupancyFeeHasNoPriceType { hourly });
    }

    let Some(per_minute) = exact_per_minute(hourly) else {
        notes.push(RateNote::HourlyPriceHasNoExactMinute { dimension, hourly });
        let sentence = if occupancy {
            format!(
                "occupancy fee for time connected and not charging, {hourly} {currency} per \
                 hour, which has no exact price per minute [AFIR Art. 5(4)]"
            )
        } else {
            format!(
                "charging time is priced at {hourly} {currency} per hour, which has no exact \
                 price per minute"
            )
        };
        return (PriceType::Other, hourly, Some(sentence));
    };

    if occupancy {
        (
            PriceType::Other,
            per_minute,
            Some(format!(
                "occupancy fee for time connected and not charging, {per_minute} {currency} per \
                 minute ({hourly} per hour) [AFIR Art. 5(4)]"
            )),
        )
    } else {
        (PriceType::PricePerMinute, per_minute, None)
    }
}

/// One component, in the profile's vocabulary.
fn price_of(
    component: &PriceComponent,
    currency: Currency,
    tax_included: Option<bool>,
    period: Option<Period>,
    energy_applicability: Option<EnergyApplicability>,
    time_applicability: Option<TimeApplicability>,
    notes: &mut Vec<RateNote>,
) -> Price {
    let hourly = component.price;
    let (price_type, value, additional_information) = match component.dimension {
        Dimension::Energy => (PriceType::PricePerKwh, hourly, None),
        Dimension::Flat => (PriceType::FlatRate, hourly, None),
        // The arithmetic is the same for both; only charging time has a literal,
        // `pricePerMinute`.
        Dimension::Time | Dimension::ParkingTime => {
            time_price(component.dimension, hourly, currency, notes)
        }
    };

    Price {
        price_type,
        value,
        tax_rate: component.vat,
        tax_included,
        additional_information,
        period: period.filter(|period| !period.is_empty()),
        energy_applicability,
        time_applicability,
    }
}

/// The delivered-energy band an element applies in, narrowed to whole kWh: `fromKWh`
/// rounds up and `toKWh` rounds down, so the document never states a price where it does
/// not apply.
fn energy_applicability_of(
    restrictions: &emob_tariff::Restrictions,
    notes: &mut Vec<RateNote>,
) -> Option<EnergyApplicability> {
    let from = restrictions
        .min_kwh
        .map(|min| whole_unit(min, "fromKWh", Bound::Lower, notes));
    let to = restrictions
        .max_kwh
        .map(|max| whole_unit(max, "toKWh", Bound::Upper, notes));

    let band = EnergyApplicability {
        from_kwh: from,
        to_kwh: to,
    };
    if band.is_empty() {
        return None;
    }
    // Narrowing both ends of a band under a kilowatt-hour wide leaves an empty
    // one, and a price bounded to nowhere is worse than an unbounded price.
    if let (Some(from), Some(to)) = (from, to)
        && from >= to
    {
        notes.push(RateNote::BandTooNarrowToPublish {
            applicability: "energyBasedApplicability",
            from: restrictions.min_kwh.unwrap_or_default(),
            to: restrictions.max_kwh.unwrap_or_default(),
        });
        return None;
    }
    Some(band)
}

/// The elapsed-time band an element applies in, narrowed to whole minutes.
fn time_applicability_of(
    restrictions: &emob_tariff::Restrictions,
    notes: &mut Vec<RateNote>,
) -> Option<TimeApplicability> {
    let minutes = |seconds: u64| Decimal::from(seconds) / SECONDS_PER_MINUTE;
    let from = restrictions
        .min_duration_s
        .map(|min| whole_unit(minutes(min), "fromMinute", Bound::Lower, notes));
    let to = restrictions
        .max_duration_s
        .map(|max| whole_unit(minutes(max), "toMinute", Bound::Upper, notes));

    let band = TimeApplicability {
        from_minute: from,
        to_minute: to,
    };
    if band.is_empty() {
        return None;
    }
    if let (Some(from), Some(to)) = (from, to)
        && from >= to
    {
        notes.push(RateNote::BandTooNarrowToPublish {
            // In minutes, the unit of the field and of `BoundNarrowedToWholeUnits`; the
            // tariff holds seconds.
            applicability: "timeBasedApplicability",
            from: minutes(restrictions.min_duration_s.unwrap_or_default()),
            to: minutes(restrictions.max_duration_s.unwrap_or_default()),
        });
        return None;
    }
    Some(band)
}

/// Which way a bound has to move to keep the published band inside the real one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bound {
    /// A lower bound rounds up.
    Lower,
    /// An upper bound rounds down.
    Upper,
}

/// One bound, narrowed to a whole unit, reporting the move.
fn whole_unit(exact: Decimal, field: &'static str, bound: Bound, notes: &mut Vec<RateNote>) -> u32 {
    use rust_decimal::prelude::ToPrimitive as _;

    let narrowed = match bound {
        Bound::Lower => exact.ceil(),
        Bound::Upper => exact.floor(),
    };
    let published = narrowed.to_u32().unwrap_or(u32::MAX);
    if narrowed.cmp(&exact) != Ordering::Equal {
        notes.push(RateNote::BoundNarrowedToWholeUnits {
            field,
            exact,
            published,
        });
    }
    published
}

/// The window an element applies in, reporting what could not be carried.
fn period_of(
    tariff: &Tariff,
    element: &emob_tariff::TariffElement,
    notes: &mut Vec<RateNote>,
) -> Option<Period> {
    let restrictions = &element.restrictions;

    // The energy and duration bounds are published, in whole units, by
    // `energy_applicability_of` and `time_applicability_of`. What is left here
    // is what the profile has no field for at all.
    for (present, name) in [
        (restrictions.min_power_kw.is_some(), "a minimum power"),
        (restrictions.max_power_kw.is_some(), "a maximum power"),
        (!restrictions.days_of_week.is_empty(), "certain weekdays"),
    ] {
        if present {
            notes.push(RateNote::RestrictionNotPublished { restriction: name });
        }
    }

    let daily = match (restrictions.start_time, restrictions.end_time) {
        (Some(start), Some(end)) => Some((start, end)),
        (Some(start), None) => Some((start, time::Time::MIDNIGHT)),
        (None, Some(end)) => Some((time::Time::MIDNIGHT, end)),
        (None, None) => None,
    };

    if let Some((from, to)) = daily {
        notes.push(RateNote::DailyWindowHasOnlyAnOffset {
            zone: tariff.time_zone.to_string(),
            from,
            to,
        });
    }

    let period = Period {
        from: tariff.valid_from,
        until: tariff.valid_until,
        daily,
    };
    (!period.is_empty()).then_some(period)
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_tariff::PriceLimit;
    use emob_tariff::{TariffElement, TariffKind};

    fn dec(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    fn tariff_of(components: Vec<PriceComponent>) -> Tariff {
        Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![TariffElement::unrestricted(components)],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        }
    }

    #[test]
    fn the_energy_price_is_the_tariffs_own_decimal() {
        // Not a formatted string, not a float, not a second computation of the
        // same number: the value the rating engine charges with.
        let (rate, notes) = publish(
            &tariff_of(vec![PriceComponent::new(Dimension::Energy, dec("0.4900"))]),
            "r",
        );
        assert!(notes.is_empty());
        assert_eq!(rate.prices[0].price_type, PriceType::PricePerKwh);
        assert_eq!(rate.prices[0].value.to_string(), "0.4900");
        assert_eq!(rate.policy, RatePolicy::AdHoc);
        assert_eq!(rate.prices[0].tax_included, Some(true));
    }

    #[test]
    fn an_hourly_price_becomes_a_per_minute_one_because_the_profile_has_no_other_type() {
        // The factor-sixty trap: `pricePerMinute` is the only time literal
        // `[DATEX-II-Profil Tab. A.116]` has, and a tariff is written per hour.
        // Publishing the hourly number under it overstates the price sixtyfold.
        let (rate, notes) = publish(
            &tariff_of(vec![PriceComponent::new(Dimension::Time, dec("0.60"))]),
            "r",
        );
        assert!(notes.is_empty(), "0.60/60 is exact");
        assert_eq!(rate.prices[0].price_type, PriceType::PricePerMinute);
        assert_eq!(rate.prices[0].value, dec("0.01"));
    }

    #[test]
    fn an_hourly_price_that_does_not_divide_publishes_the_hour_rather_than_the_minute() {
        // The quotient `0.00416…` is no amount of money, and a rounded one is not the
        // operator's price `[PAngV]`. So the feed states the hourly figure under `other`,
        // with the unit beside it.
        let (rate, notes) = publish(
            &tariff_of(vec![PriceComponent::new(Dimension::Time, dec("0.25"))]),
            "r",
        );
        assert!(matches!(
            notes.as_slice(),
            [RateNote::HourlyPriceHasNoExactMinute {
                dimension: Dimension::Time,
                ..
            }]
        ));
        assert_eq!(rate.prices[0].price_type, PriceType::Other);
        assert_eq!(rate.prices[0].value, dec("0.25"), "the hourly figure");
        assert!(
            rate.prices[0]
                .additional_information
                .as_deref()
                .is_some_and(|text| text.contains("per hour")),
            "`other` says nothing about the unit, so the sentence has to"
        );
    }

    #[test]
    fn a_price_per_minute_exists_exactly_when_sixty_divides_the_hour() {
        // `60 = 2² · 3 · 5`, so the threes decide — the same factor that makes
        // the `[AFIR Art. 5(4)]` display duty bite one layer out.
        assert_eq!(exact_per_minute(dec("6.00")), Some(dec("0.10")));
        assert_eq!(exact_per_minute(dec("0.60")), Some(dec("0.01")));
        assert_eq!(exact_per_minute(dec("2.50")), None, "0.041666…");
        assert_eq!(exact_per_minute(dec("0.25")), None);
        // Exact, and still not an amount of money the profile can state.
        assert_eq!(exact_per_minute(dec("0.30")), None, "0.005");
    }

    #[test]
    fn the_occupancy_fee_afir_names_has_no_price_type_to_be_published_under() {
        // `[AFIR Art. 5(4)]` permits an occupancy fee by name. The profile the
        // same Regulation requires under Art. 20 has no literal for it. This
        // is the finding, and the test is what keeps it from being forgotten.
        let (rate, notes) = publish(
            &tariff_of(vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ]),
            "r",
        );

        assert_eq!(rate.prices[1].price_type, PriceType::Other);
        assert_eq!(rate.prices[1].value, dec("0.1"));
        assert!(matches!(
            notes.as_slice(),
            [RateNote::OccupancyFeeHasNoPriceType { .. }]
        ));

        // …and the one boolean the profile does have is set, because leaving it
        // unset tells a consumer the parking is free.
        assert_eq!(rate.combination_with_parking_fee, Some(false));
    }

    #[test]
    fn a_condition_the_profile_cannot_carry_is_reported_rather_than_dropped() {
        // A price published without its "only above 30 kW" condition reads as
        // unconditional, which is a price transparency problem and not a
        // formatting one `[AFIR Art. 5(4)]`.
        let mut element =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.39"))]);
        element.restrictions.min_power_kw = Some(dec("30"));
        let mut tariff = tariff_of(vec![]);
        tariff.elements = vec![element];

        let (_, notes) = publish(&tariff, "r");
        assert!(matches!(
            notes.as_slice(),
            [RateNote::RestrictionNotPublished {
                restriction: "a minimum power"
            }]
        ));
    }

    #[test]
    fn a_band_narrower_than_a_whole_unit_reports_it_in_the_unit_the_field_uses() {
        // The note reports minutes, like `BoundNarrowedToWholeUnits`; the tariff holds
        // seconds.
        let mut element =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.30"))]);
        element.restrictions.min_duration_s = Some(600); // 10 min
        element.restrictions.max_duration_s = Some(630); // 10.5 min
        let mut tariff = tariff_of(vec![]);
        tariff.elements = vec![element];

        let (_, notes) = publish(&tariff, "r");
        let narrow = notes
            .iter()
            .find_map(|note| match note {
                RateNote::BandTooNarrowToPublish { from, to, .. } => Some((*from, *to)),
                _ => None,
            })
            .expect("the band narrows to nothing and has to say so");
        assert_eq!(narrow, (dec("10"), dec("10.5")), "minutes, not seconds");
        assert!(
            notes
                .iter()
                .any(|note| note.to_string().contains("narrower than one whole unit"))
        );
    }

    #[test]
    fn a_time_of_day_restriction_does_survive() {
        let mut element =
            TariffElement::unrestricted(vec![PriceComponent::new(Dimension::Energy, dec("0.30"))]);
        element.restrictions.start_time = Some(time::macros::time!(21:00));
        element.restrictions.end_time = Some(time::macros::time!(6:00));
        let mut tariff = tariff_of(vec![]);
        tariff.elements = vec![element];

        let (rate, notes) = publish(&tariff, "r");
        assert_eq!(
            rate.prices[0].period.as_ref().unwrap().daily,
            Some((time::macros::time!(21:00), time::macros::time!(6:00)))
        );
        // The window survives; the zone it is read in does not, because the
        // profile carries a fixed offset and a German site is not at one.
        assert_eq!(
            notes,
            vec![RateNote::DailyWindowHasOnlyAnOffset {
                zone: "Europe/Berlin".to_owned(),
                from: time::macros::time!(21:00),
                to: time::macros::time!(6:00),
            }]
        );
        assert!(notes[0].to_string().contains("Europe/Berlin"));
    }

    #[test]
    fn a_delivery_fee_is_published_with_a_tax_basis_the_profile_cannot_state() {
        // Every `EnergyPrice` carries `taxIncluded`; `EnergyRate`'s two bounds do not, so
        // a consumer cannot tell whether tax is in them.
        let mut tariff = tariff_of(vec![PriceComponent::new(Dimension::Energy, dec("0.49"))]);
        tariff.tax_included = TaxIncluded::No;
        tariff.min_price = Some(PriceLimit::net(dec("5.00")));

        let (rate, notes) = publish(&tariff, "r");
        assert_eq!(rate.minimum_delivery_fee, Some(dec("5.00")));
        assert!(
            notes.iter().any(|note| matches!(
                note,
                RateNote::DeliveryFeeHasNoTaxBasis { field, tax_included: false, .. }
                    if *field == "minimumDeliveryFee"
            )),
            "{notes:?}"
        );
        assert!(
            notes
                .iter()
                .any(|note| note.to_string().contains("excluding tax")),
            "{notes:?}"
        );

        // A tariff that states no bound has nothing to qualify, and one outside
        // a tax regime has nothing to say.
        let (_, quiet) = publish(&tariff_of(vec![]), "r");
        assert!(quiet.is_empty());

        let mut outside = tariff_of(vec![]);
        outside.tax_included = TaxIncluded::NotApplicable;
        outside.max_price = Some(PriceLimit::net(dec("40.00")));
        let (_, none) = publish(&outside, "r");
        assert!(none.is_empty(), "{none:?}");
    }
}
