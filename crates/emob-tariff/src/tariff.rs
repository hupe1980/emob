//! The tariff: what a session costs, for rating and for display.
//!
//! A price is displayed before the session starts `[AFIR Art. 5(4)]` and charged after it ends.
//! [`crate::rating::rate`] and [`crate::display::describe`] read the same price components, so
//! a driver is charged the price that was shown.
//!
//! The structure is OCPI's: a tariff is a list of *elements*, each a list of *price components*
//! guarded by *restrictions*. For each dimension the first element that prices it and whose
//! restrictions match applies `[OCPI 2.3.0 §Tariff]`, so several elements can be in force at
//! one instant. See [`crate::rating::matching_component`].

use emob_core::{Currency, TariffId, TimeZone};
use rust_decimal::Decimal;

/// What a price component charges for.
///
/// The order of the variants is the display order for points below 50 kW: per kWh, per minute,
/// per session, then anything else `[AFIR Art. 5(4)]`. [`Ord`] is derived from it. See
/// [`crate::display`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum Dimension {
    /// Energy delivered, priced per kWh.
    Energy,
    /// Time spent charging, priced per hour.
    Time,
    /// Time connected but not charging, priced per hour. The "occupancy fee"
    /// `[AFIR Art. 5(4)]` permits at 50 kW and above, *in addition* to the
    /// energy price.
    ParkingTime,
    /// A fixed amount per session.
    Flat,
}

impl Dimension {
    /// The stable token this dimension is written as, in the fingerprint too.
    ///
    /// The spelling is the one `[OCPI 2.3.0 §Tariff]` and `[OCPP 2.1 Part 2]` use. It is not
    /// `Debug`: renaming a variant would change every [`crate::TariffFingerprint`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Energy => "ENERGY",
            Self::Time => "TIME",
            Self::ParkingTime => "PARKING_TIME",
            Self::Flat => "FLAT",
        }
    }

    /// The unit a price for this dimension is quoted in.
    #[must_use]
    pub const fn unit(self) -> &'static str {
        match self {
            Self::Energy => "kWh",
            Self::Time | Self::ParkingTime => "h",
            Self::Flat => "session",
        }
    }

    /// The unit quantities are accumulated and reconciled in, which is exact.
    ///
    /// It differs from [`Self::unit`] for the two time dimensions: a price is quoted per hour, a
    /// duration is counted in whole seconds, and 25 minutes have no exact decimal in hours.
    #[must_use]
    pub const fn base_unit(self) -> &'static str {
        match self {
            Self::Energy => "kWh",
            Self::Time | Self::ParkingTime => "s",
            Self::Flat => "session",
        }
    }

    /// Which dimension prices a slice of a session, if any.
    ///
    /// `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]` prices "time charging" and "time the vehicle
    /// was not requesting power". A minute the operator withheld is neither. See
    /// [`emob_core::Activity`].
    #[must_use]
    pub const fn pricing(activity: emob_core::Activity) -> Option<Self> {
        match activity {
            emob_core::Activity::Charging => Some(Self::Time),
            emob_core::Activity::Parked => Some(Self::ParkingTime),
            emob_core::Activity::Withheld => None,
        }
    }

    /// Whether this dimension prices energy.
    ///
    /// The question `[AFIR Art. 5(4)]` turns on at 50 kW and above: the ad-hoc
    /// price there "shall be based on the price per kWh".
    #[must_use]
    pub const fn is_energy(self) -> bool {
        matches!(self, Self::Energy)
    }
}

impl core::fmt::Display for Dimension {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One priced dimension.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PriceComponent {
    /// What is being charged for.
    pub dimension: Dimension,
    /// The price per unit, in the tariff's currency.
    pub price: Decimal,
    /// The VAT percentage, when one applies.
    pub vat: Option<Decimal>,
    /// The block size the dimension is billed in: Wh for [`Dimension::Energy`], seconds for the
    /// time dimensions, without meaning for [`Dimension::Flat`].
    ///
    /// [`PriceComponent::new`] sets 1. A larger value rounds against the customer.
    pub step_size: u32,
}

impl PriceComponent {
    /// A component with no VAT and no block rounding.
    #[must_use]
    pub const fn new(dimension: Dimension, price: Decimal) -> Self {
        Self {
            dimension,
            price,
            vat: None,
            step_size: 1,
        }
    }

    /// Build the hourly occupancy component from the gross rate quoted per minute.
    /// Returns `None` if the rate is negative or cannot round-trip exactly.
    #[must_use]
    pub fn occupancy_per_minute(rate: Decimal) -> Option<Self> {
        let sixty = Decimal::from(60);
        let hourly = rate.checked_mul(sixty)?;
        (rate >= Decimal::ZERO && hourly.checked_div(sixty) == Some(rate))
            .then(|| Self::new(Dimension::ParkingTime, hourly))
    }

    /// The same component with a VAT percentage.
    #[must_use]
    pub const fn with_vat(mut self, vat: Decimal) -> Self {
        self.vat = Some(vat);
        self
    }

    /// The same component billed in blocks. A `step_size` of 0 becomes 1.
    #[must_use]
    pub const fn with_step_size(mut self, step_size: u32) -> Self {
        self.step_size = if step_size == 0 { 1 } else { step_size };
        self
    }
}

/// Whether an element prices a reservation rather than a charging session
/// `[OCPI 2.3.0 §mod_tariffs_reservation_restriction_type]`.
///
/// A reservation starts when it is made and ends when the driver plugs in or it expires. "When
/// this field is present, the Tariff Element describes reservation costs", and only `FLAT` and
/// `TIME` may price it. Such an element never prices a session, and one without it never prices
/// a reservation: see [`crate::rate_reservation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum ReservationRestriction {
    /// Costs for a reservation.
    Reservation,
    /// Costs for a reservation that expired — the driver never started a
    /// session before the reservation ran out.
    ReservationExpires,
}

impl ReservationRestriction {
    /// The stable token `[OCPI 2.3.0]` writes it as, and the fingerprint uses.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reservation => "RESERVATION",
            Self::ReservationExpires => "RESERVATION_EXPIRES",
        }
    }
}

impl core::fmt::Display for ReservationRestriction {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// When an element applies.
///
/// `min_kwh` and `min_duration_s` are read against what the session has done *so far*, not
/// against its final total. That is what makes "the first 10 kWh at one price, the rest at
/// another" work.
///
/// [`Self::unevaluable`] carries what a wire adapter parsed and this crate cannot judge, such
/// as a partner extension. An element carrying one never matches, and [`crate::rating::rate`]
/// says so in a note.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Restrictions {
    /// Applies only from this time of day, on the wall clock of
    /// [`Tariff::time_zone`].
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::clock::option"))]
    pub start_time: Option<time::Time>,
    /// Applies only until this time of day.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::clock::option"))]
    pub end_time: Option<time::Time>,
    /// Applies only from this calendar date.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date::option"))]
    pub start_date: Option<time::Date>,
    /// Applies only before this calendar date.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::date::option"))]
    pub end_date: Option<time::Date>,
    /// Applies only once this much energy has been delivered, in kWh.
    pub min_kwh: Option<Decimal>,
    /// Applies only below this much energy, in kWh.
    pub max_kwh: Option<Decimal>,
    /// Applies only at or above this average power, in kW.
    pub min_power_kw: Option<Decimal>,
    /// Applies only below this average power, in kW.
    pub max_power_kw: Option<Decimal>,
    /// Applies only from this duration into the session, in seconds.
    pub min_duration_s: Option<u64>,
    /// Applies only below this duration, in seconds.
    pub max_duration_s: Option<u64>,
    /// Applies only to a reservation, and to which outcome of it
    /// `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`. `None` is an ordinary session element.
    /// See [`ReservationRestriction`].
    pub reservation: Option<ReservationRestriction>,
    /// Applies only on these weekdays. Empty means every day.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::weekday"))]
    pub days_of_week: Vec<time::Weekday>,
    /// Restrictions that arrived on the wire and this crate cannot evaluate.
    ///
    /// Kept verbatim, and disqualifying: an element carrying one never matches.
    pub unevaluable: Vec<String>,
}

impl Restrictions {
    /// Whether anything is restricted at all.
    #[must_use]
    pub fn is_unrestricted(&self) -> bool {
        *self == Self::default()
    }

    /// Whether every restriction here is one this crate can judge.
    #[must_use]
    pub fn is_evaluable(&self) -> bool {
        self.unevaluable.is_empty()
    }

    /// Whether anything here is read against the wall clock: a time of day, a weekday or a date.
    ///
    /// Those need [`Tariff::time_zone`]; kilowatt-hours, elapsed seconds and kilowatts do not. A
    /// wire that cannot carry the zone has to know which kind a tariff uses.
    #[must_use]
    pub fn reads_the_wall_clock(&self) -> bool {
        self.start_time.is_some()
            || self.end_time.is_some()
            || self.start_date.is_some()
            || self.end_date.is_some()
            || !self.days_of_week.is_empty()
    }

    /// A one-line statement of what this element is restricted to, for a price
    /// display that has to admit the price depends on something.
    ///
    /// Empty when the element is unrestricted.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        // Said first, because it changes what the rest of the sentence is
        // about: these are the costs of holding the point, not of using it.
        match self.reservation {
            Some(ReservationRestriction::Reservation) => parts.push("reservation".to_owned()),
            Some(ReservationRestriction::ReservationExpires) => {
                parts.push("expired reservation".to_owned());
            }
            None => {}
        }
        // `time::Time`'s own `Display` writes seconds and sub-seconds; a price
        // display wants `22:00`.
        let hhmm = |t: time::Time| format!("{:02}:{:02}", t.hour(), t.minute());
        match (self.start_time, self.end_time) {
            (Some(from), Some(to)) => parts.push(format!("{}–{}", hhmm(from), hhmm(to))),
            (Some(from), None) => parts.push(format!("from {}", hhmm(from))),
            (None, Some(to)) => parts.push(format!("until {}", hhmm(to))),
            (None, None) => {}
        }
        if !self.days_of_week.is_empty() {
            let days: Vec<String> = self
                .days_of_week
                .iter()
                .map(|d| d.to_string()[..3].to_owned())
                .collect();
            parts.push(days.join("/"));
        }
        match (self.min_kwh, self.max_kwh) {
            (Some(min), Some(max)) => parts.push(format!("{min}–{max} kWh")),
            (Some(min), None) => parts.push(format!("from {min} kWh")),
            (None, Some(max)) => parts.push(format!("first {max} kWh")),
            (None, None) => {}
        }
        match (self.min_power_kw, self.max_power_kw) {
            (Some(min), Some(max)) => parts.push(format!("{min}–{max} kW")),
            (Some(min), None) => parts.push(format!("from {min} kW")),
            (None, Some(max)) => parts.push(format!("below {max} kW")),
            (None, None) => {}
        }
        match (self.min_duration_s, self.max_duration_s) {
            (Some(min), Some(max)) => parts.push(format!("{}–{} min", min / 60, max / 60)),
            (Some(min), None) => parts.push(format!("after {} min", min / 60)),
            (None, Some(max)) => parts.push(format!("first {} min", max / 60)),
            (None, None) => {}
        }
        match (self.start_date, self.end_date) {
            (Some(from), Some(to)) => parts.push(format!("{from}–{to}")),
            (Some(from), None) => parts.push(format!("from {from}")),
            (None, Some(to)) => parts.push(format!("until {to}")),
            (None, None) => {}
        }
        for unknown in &self.unevaluable {
            parts.push(format!("unevaluable: {unknown}"));
        }
        parts.join(", ")
    }
}

/// A group of price components and the restrictions that gate them.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TariffElement {
    /// What this element charges.
    pub components: Vec<PriceComponent>,
    /// When it applies.
    pub restrictions: Restrictions,
}

impl TariffElement {
    /// An element that always applies.
    #[must_use]
    pub fn unrestricted(components: Vec<PriceComponent>) -> Self {
        Self {
            components,
            restrictions: Restrictions::default(),
        }
    }

    /// The component for a dimension, if this element prices it.
    #[must_use]
    pub fn component(&self, dimension: Dimension) -> Option<&PriceComponent> {
        self.components.iter().find(|c| c.dimension == dimension)
    }
}

/// Whether prices include tax.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "SCREAMING_SNAKE_CASE"))]
pub enum TaxIncluded {
    /// The prices are gross.
    Yes,
    /// The prices are net; VAT is added.
    No,
    /// The party does not know, because no tax regime applies to it.
    NotApplicable,
}

impl TaxIncluded {
    /// The stable token this basis is written as in a fingerprint.
    ///
    /// See [`Dimension::as_str`] for why a derived `Debug` is not one.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Yes => "YES",
            Self::No => "NO",
            Self::NotApplicable => "NOT_APPLICABLE",
        }
    }
}

impl core::fmt::Display for TaxIncluded {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who a tariff is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum TariffKind {
    /// The price a driver with no contract pays at the point.
    ///
    /// It must be shown before the session starts, and at 50 kW and above it must be based on a
    /// price per kWh `[AFIR Art. 5(4)]`.
    AdHoc,
    /// The price under a contract with an e-mobility provider.
    Contract,
}

impl TariffKind {
    /// The stable token this kind is written as in a fingerprint.
    ///
    /// See [`Dimension::as_str`] for why a derived `Debug` is not one.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AdHoc => "ad_hoc",
            Self::Contract => "contract",
        }
    }
}

impl core::fmt::Display for TariffKind {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A bound on what a session costs, before and after taxes
/// `[OCPI 2.3.0 §mod_tariffs_pricelimit_class]`.
///
/// Where a tariff has two VAT rates, the two figures are not proportional, and which one binds
/// first depends on the session. "So as a rule, they both apply."
///
/// At least one figure is required. OCPI requires `before_taxes`; for a bound that states only
/// the gross, the OCPI crossing derives it at the tariff's own rate and notes any residual.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PriceLimit {
    /// The bound on the total before taxes.
    pub before_taxes: Option<Decimal>,
    /// The bound on the total after taxes.
    pub after_taxes: Option<Decimal>,
}

impl core::fmt::Display for PriceLimit {
    /// `"<net>/<gross>"`, with an empty half for a bound that states only one. The spelling enters
    /// [`crate::TariffFingerprint`], so it is fixed.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match (self.before_taxes, self.after_taxes) {
            (Some(net), Some(gross)) => write!(f, "{net}/{gross}"),
            (Some(net), None) => write!(f, "{net}/"),
            (None, Some(gross)) => write!(f, "/{gross}"),
            (None, None) => f.write_str("/"),
        }
    }
}

impl PriceLimit {
    /// A bound on the net total only.
    #[must_use]
    pub const fn net(amount: Decimal) -> Self {
        Self {
            before_taxes: Some(amount),
            after_taxes: None,
        }
    }

    /// A bound on the gross total only.
    #[must_use]
    pub const fn gross(amount: Decimal) -> Self {
        Self {
            before_taxes: None,
            after_taxes: Some(amount),
        }
    }

    /// Both bounds, which bind independently.
    #[must_use]
    pub const fn net_and_gross(before_taxes: Decimal, after_taxes: Decimal) -> Self {
        Self {
            before_taxes: Some(before_taxes),
            after_taxes: Some(after_taxes),
        }
    }

    /// Whether this bounds anything at all.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.before_taxes.is_none() && self.after_taxes.is_none()
    }

    /// The bound in the basis a tariff quotes its prices in, when it states one.
    ///
    /// What a display, a conformance check or a wire with only one field reads:
    /// the figure a driver would compare the total against.
    #[must_use]
    pub const fn in_basis(self, tax_included: TaxIncluded) -> Option<Decimal> {
        match tax_included {
            TaxIncluded::Yes => match self.after_taxes {
                Some(gross) => Some(gross),
                None => self.before_taxes,
            },
            TaxIncluded::No | TaxIncluded::NotApplicable => match self.before_taxes {
                Some(net) => Some(net),
                None => self.after_taxes,
            },
        }
    }
}

/// A tariff.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tariff {
    /// Which tariff.
    pub id: TariffId,
    /// The currency every price in it is quoted in.
    pub currency: Currency,
    /// Who it is for.
    pub kind: TariffKind,
    /// The zone this tariff's wall-clock restrictions are read in.
    ///
    /// [`Restrictions::start_time`], [`Restrictions::end_time`], [`Restrictions::start_date`],
    /// [`Restrictions::end_date`] and [`Restrictions::days_of_week`] mean local time at the charge
    /// point `[OCPI 2.3.0 §mod_tariffs_tariffrestrictions_class]`. OCPI carries the zone on the
    /// Location `[OCPI 2.3.0 §mod_locations_location_object]`; here it travels with the tariff.
    ///
    /// It is not the offset of the session's timestamps: "0.30 from 22:00" read against UTC would
    /// start a German night rate at 23:00 or midnight. See [`emob_core::TimeZone`].
    pub time_zone: TimeZone,
    /// Whether the prices include tax.
    pub tax_included: TaxIncluded,
    /// The elements, in the order they are tried — per dimension
    /// `[OCPI 2.3.0 §Tariff]`, so an element pricing only a session fee does
    /// not end the search for a price per kWh. Cardinality `+`.
    pub elements: Vec<TariffElement>,
    /// A session under this tariff costs at least this much.
    pub min_price: Option<PriceLimit>,
    /// A session under this tariff costs at most this much.
    pub max_price: Option<PriceLimit>,
    /// The first instant this version of the tariff is in force, inclusive.
    ///
    /// `None` for a tariff that has always been in force.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339::option"))]
    pub valid_from: Option<time::OffsetDateTime>,
    /// The instant it stops being in force, exclusive. With `[from, until)` a tariff replaced at
    /// midnight has exactly one version covering that instant.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339::option"))]
    pub valid_until: Option<time::OffsetDateTime>,
    /// What the driver is paid per kWh the car feeds back; `None` pays nothing.
    ///
    /// It is never subtracted from the energy drawn, which is another register. No VAT stands
    /// beside it: whether the driver owes any is the driver's tax position.
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub feed_back: Option<Decimal>,
}

impl Tariff {
    /// A tariff with one unrestricted element.
    ///
    /// The zone has no default. [`TimeZone::utc`] is right for a tariff written in UTC, and for one
    /// without wall-clock restrictions it changes nothing.
    #[must_use]
    pub fn simple(
        id: TariffId,
        currency: Currency,
        kind: TariffKind,
        time_zone: TimeZone,
        components: Vec<PriceComponent>,
    ) -> Self {
        Self {
            id,
            currency,
            kind,
            time_zone,
            tax_included: TaxIncluded::Yes,
            elements: vec![TariffElement::unrestricted(components)],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        }
    }

    /// The same tariff, paying the driver `per_kwh` for energy fed back.
    #[must_use]
    pub const fn paying_feed_back(mut self, per_kwh: Decimal) -> Self {
        self.feed_back = Some(per_kwh);
        self
    }

    /// The same tariff, in force over a half-open window.
    #[must_use]
    pub const fn valid_between(
        mut self,
        from: Option<time::OffsetDateTime>,
        until: Option<time::OffsetDateTime>,
    ) -> Self {
        self.valid_from = from;
        self.valid_until = until;
        self
    }

    /// Whether this version was in force at an instant — `[from, until)`.
    #[must_use]
    pub fn covers(&self, at: time::OffsetDateTime) -> bool {
        self.valid_from.is_none_or(|from| at >= from)
            && self.valid_until.is_none_or(|until| at < until)
    }

    /// Every dimension this tariff prices anywhere.
    #[must_use]
    pub fn dimensions(&self) -> Vec<Dimension> {
        let mut found: Vec<Dimension> = self
            .elements
            .iter()
            .flat_map(|e| e.components.iter().map(|c| c.dimension))
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    /// Whether any element prices energy.
    ///
    /// The `[AFIR Art. 5(4)]` question at 50 kW and above.
    #[must_use]
    pub fn prices_energy(&self) -> bool {
        self.dimensions().iter().any(|d| d.is_energy())
    }

    /// The VAT rate that governs the whole tariff, or which of two reasons there is none. See
    /// [`VatBasis`].
    #[must_use]
    pub fn vat_basis(&self) -> VatBasis {
        let mut rates = self
            .elements
            .iter()
            .flat_map(|e| e.components.iter().map(|c| c.vat));
        let Some(first) = rates.next() else {
            // A tariff with no components at all states no rate.
            return VatBasis::Unstated;
        };
        if !rates.all(|r| r == first) {
            return VatBasis::Mixed;
        }
        first.map_or(VatBasis::Unstated, VatBasis::Rate)
    }
}

/// What one tariff's components say, together, about VAT.
///
/// "No component states a rate" and "the components disagree" are different answers. The first
/// is an ordinary gross price list, and [`crate::Rated::tax_summary`] reads it as zero per
/// cent. The second has no single taxable amount, so a field that holds one cannot be filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum VatBasis {
    /// Every component that states a rate states this one.
    Rate(Decimal),
    /// No component states a rate. [`Self::rate`] returns zero for arithmetic; a record must not
    /// claim that a rate was stated.
    Unstated,
    /// Components state different rates, as when a service fee has another VAT category than
    /// electricity. There is no single taxable amount.
    Mixed,
}

impl VatBasis {
    /// The rate to compute with, where the arithmetic needs one. `None` only for [`Self::Mixed`].
    #[must_use]
    pub const fn rate(self) -> Option<Decimal> {
        match self {
            Self::Rate(rate) => Some(rate),
            Self::Unstated => Some(Decimal::ZERO),
            Self::Mixed => None,
        }
    }

    /// The rate to state on a record, where one has to be written down.
    ///
    /// `None` for both [`Self::Unstated`] and [`Self::Mixed`], because neither
    /// is a rate anybody wrote.
    #[must_use]
    pub const fn stated(self) -> Option<Decimal> {
        match self {
            Self::Rate(rate) => Some(rate),
            Self::Unstated | Self::Mixed => None,
        }
    }

    /// Whether the components disagree, which is the one case with no answer.
    #[must_use]
    pub const fn is_mixed(self) -> bool {
        matches!(self, Self::Mixed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::prelude::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    #[test]
    fn dimensions_order_the_way_afir_prescribes() {
        // Sorting the components *is* complying with the display order, so the
        // ordering is a property of the type rather than of a formatter.
        let mut ds = vec![
            Dimension::Flat,
            Dimension::ParkingTime,
            Dimension::Energy,
            Dimension::Time,
        ];
        ds.sort_unstable();
        assert_eq!(
            ds,
            vec![
                Dimension::Energy,
                Dimension::Time,
                Dimension::ParkingTime,
                Dimension::Flat
            ]
        );
    }

    #[test]
    fn a_zero_step_size_becomes_one() {
        // Billing in blocks of zero is a division waiting to happen.
        let c = PriceComponent::new(Dimension::Energy, dec("0.49")).with_step_size(0);
        assert_eq!(c.step_size, 1);
    }

    #[test]
    fn a_tariff_knows_whether_it_prices_energy() {
        let energy = Tariff::simple(
            "t1".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
        );
        assert!(energy.prices_energy());

        let by_the_minute = Tariff::simple(
            "t2".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Time, dec("0.10"))],
        );
        assert!(!by_the_minute.prices_energy());
    }

    #[test]
    fn dimensions_are_reported_once_each_and_in_order() {
        let t = Tariff {
            id: "t".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: TaxIncluded::Yes,
            elements: vec![
                TariffElement::unrestricted(vec![
                    PriceComponent::new(Dimension::Flat, dec("0.50")),
                    PriceComponent::new(Dimension::Energy, dec("0.49")),
                ]),
                TariffElement::unrestricted(vec![PriceComponent::new(
                    Dimension::Energy,
                    dec("0.59"),
                )]),
            ],
            min_price: None,
            max_price: None,
            valid_from: None,
            valid_until: None,
            feed_back: None,
        };
        assert_eq!(t.dimensions(), vec![Dimension::Energy, Dimension::Flat]);
    }

    #[test]
    fn a_tariff_that_states_no_rate_is_not_a_tariff_that_cannot_answer() {
        // A gross price list without a VAT rate can still publish a `min_price`; one with two
        // different rates cannot.
        let unstated = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
        );
        assert_eq!(unstated.vat_basis(), VatBasis::Unstated);
        // Zero for the arithmetic, exactly as `Rated::tax_summary` reads it…
        assert_eq!(unstated.vat_basis().rate(), Some(Decimal::ZERO));
        // Nothing to write on a record, because nobody wrote it.
        assert_eq!(unstated.vat_basis().stated(), None);
        assert!(!unstated.vat_basis().is_mixed());

        let agreed = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
                PriceComponent::new(Dimension::Flat, dec("0.50")).with_vat(dec("19")),
            ],
        );
        assert_eq!(agreed.vat_basis(), VatBasis::Rate(dec("19")));
        assert_eq!(agreed.vat_basis().stated(), Some(dec("19")));

        let mixed = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
                PriceComponent::new(Dimension::Flat, dec("0.50")).with_vat(dec("7")),
            ],
        );
        assert_eq!(mixed.vat_basis(), VatBasis::Mixed);
        assert_eq!(
            mixed.vat_basis().rate(),
            None,
            "the one case with no answer"
        );
        assert!(mixed.vat_basis().is_mixed());

        // A component that states a rate beside one that does not is two rates,
        // 19 and 0 — which is `Mixed` and not a uniform 19.
        let half_stated = Tariff::simple(
            "t".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
                PriceComponent::new(Dimension::Flat, dec("0.50")),
            ],
        );
        assert_eq!(half_stated.vat_basis(), VatBasis::Mixed);
    }

    #[test]
    fn units_are_the_ones_prices_are_quoted_in() {
        assert_eq!(Dimension::Energy.unit(), "kWh");
        assert_eq!(Dimension::Time.unit(), "h");
        assert_eq!(Dimension::Flat.unit(), "session");
    }
}
