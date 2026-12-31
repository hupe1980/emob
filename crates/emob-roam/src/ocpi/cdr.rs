//! The canonical record, carried onto OCPI and back.
//!
//! OCPI cannot hold three things this workspace measured:
//!
//! - Durations. OCPI types `total_time`, `TIME` and `PARKING_TIME` as hours
//!   `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. Twenty minutes are `1/3` hour, without an exact
//!   decimal. The price is computed from whole seconds, so a partner who re-derives it from the
//!   rounded figure can get another result. The crossing notes the rounding.
//! - The end of a period. OCPI gives a period only `start_date_time`, and a reader takes it as
//!   running to the next one's start. Where a canonical [`emob_cdr::ChargingPeriod`] ends
//!   earlier, that time was not measured, and the crossing notes the span.
//! - The direction of energy. `ENERGY_EXPORT` is *Session Only* and `total_energy` has no sign,
//!   so energy the car fed back would arrive as a draw. It is refused:
//!   [`RoamError::ExportNotExpressible`].

use emob_cdr::{Cdr, ChargingPeriod, Cost, EvidenceRef};
use emob_core::{Direction, Energy};
use emob_session::{AuthPath, Provenance};
use emob_tariff::{Dimension, Rated};
use ocpi_kit::types::{CiString, Number};
use ocpi_kit::v2_3_0::cdrs::{
    AuthMethod, CdrDimension, CdrDimensionType, CdrLocation, CdrToken, SignedData, SignedValue,
};
use ocpi_kit::v2_3_0::{Price, TaxAmount};
use rust_decimal::Decimal;

use crate::crossing::Crossing;
use crate::error::RoamError;
use crate::ocpi::location::{bounded, bounded_ocpi};
use crate::partner::Partner;
use crate::token::RoamingToken;

/// The decimal places a duration in hours is rounded to when it has no exact spelling: as many
/// as OCPI's own examples carry.
pub const HOURS_SCALE: u32 = 4;

/// Seconds in an hour, and the reason a duration in hours is usually not a
/// decimal: `3600 = 2⁴ · 3² · 5²`, and only the twos and fives divide out.
const SECONDS_PER_HOUR: i64 = 3600;

/// A duration in hours when it has an exact decimal, else `None`: the number of seconds has to
/// be a multiple of nine.
#[must_use]
pub fn exact_hours(seconds: i64) -> Option<Decimal> {
    (seconds % 9 == 0).then(|| Decimal::from(seconds) / Decimal::from(SECONDS_PER_HOUR))
}

/// A duration in hours, rounded when it has to be, with whether it was.
///
/// Trailing zeros are removed: `0.5`, not `0.50`. The scale comes from the division and says
/// nothing about the clock.
fn hours(seconds: i64) -> (Decimal, bool) {
    exact_hours(seconds).map_or_else(
        || {
            (
                (Decimal::from(seconds) / Decimal::from(SECONDS_PER_HOUR))
                    .round_dp(HOURS_SCALE)
                    .normalize(),
                true,
            )
        },
        |exact| (exact.normalize(), false),
    )
}

pub use crate::signed::SignedPayload;

/// Everything the wire needs that a canonical CDR deliberately does not carry.
#[derive(Debug, Clone)]
pub struct Context<'a> {
    /// The token the session was authorised with. See [`crate::token`].
    pub token: &'a RoamingToken,
    /// Where the session happened, from the register that publishes it.
    pub location: CdrLocation,
    /// The signed records, when the evidence store could supply them.
    pub signed: Vec<SignedPayload>,
    /// The public key the records were checked against, as the registry holds it.
    ///
    /// It is sent so that the partner can compare it with its own copy. A key that arrives beside
    /// the record it signs proves nothing: the receiver has to use its own registry.
    pub public_key: Option<String>,
    /// When this document was written. An argument, so a repeated export gives the same bytes.
    pub last_updated: time::OffsetDateTime,
}

/// Carry a canonical CDR onto OCPI 2.3.0.
///
/// # Errors
///
/// - [`RoamError::NotRated`] for a record without a price: `total_cost` is required, and zero
///   means free.
/// - [`RoamError::ExportNotExpressible`] for energy the car fed back.
/// - [`RoamError::NoPeriods`] for a record with nothing behind its total.
/// - [`RoamError::SignedDataRequired`] when the partner settles on signed metering data and
///   none was supplied.
/// - [`RoamError::TooLong`] or [`RoamError::InvalidString`] for a value OCPI's field does not
///   hold.
#[allow(clippy::too_many_lines)]
pub fn to_ocpi(
    cdr: &Cdr,
    partner: &Partner,
    context: &Context<'_>,
) -> Result<Crossing<ocpi_kit::v2_3_0::Cdr>, RoamError> {
    if cdr.direction == Direction::Export {
        return Err(RoamError::ExportNotExpressible {
            energy: cdr.total_energy.to_string(),
            direction: cdr.direction,
        });
    }
    if cdr.periods.is_empty() {
        return Err(RoamError::NoPeriods);
    }
    let cost = cdr.cost.as_ref().ok_or(RoamError::NotRated)?;
    if partner.requires_signed_data && context.signed.is_empty() {
        return Err(RoamError::SignedDataRequired {
            partner: partner.party.clone(),
        });
    }

    let mut crossing = Crossing::lossless(());

    let (periods, parking_seconds) = crossing.absorb_from(charging_periods(cdr));

    let session_seconds = (cdr.ended_at - cdr.started_at).whole_seconds();
    let (total_time, time_rounded) = hours(session_seconds);
    if time_rounded {
        crossing.note(
            "/total_time",
            format!(
                "{session_seconds} s is {total_time} h rounded to {HOURS_SCALE} places: an hour \
                 has 3600 seconds and 3600 has two factors of three, so most durations have no \
                 exact decimal in hours [OCPI 2.3.0 §mod_cdrs_cdr_object]. The cost beside it \
                 was computed from whole seconds, so re-deriving it from this figure will not \
                 reproduce it"
            ),
        );
    }

    let (total_parking_time, parking_rounded) = hours(parking_seconds);
    if parking_rounded {
        crossing.note(
            "/total_parking_time",
            format!("{parking_seconds} s is {total_parking_time} h rounded, for the same reason"),
        );
    }

    // An OCPI reader takes a period as running to the next one's start, which would put time
    // nobody measured inside a period.
    //
    // Compared from the exact durations: OCPP stamps events to the millisecond, and whole seconds
    // per period would lose up to a second each.
    let covered: time::Duration = cdr.periods.iter().map(ChargingPeriod::duration).sum();
    let uncovered = ((cdr.ended_at - cdr.started_at) - covered).whole_seconds();
    if uncovered > 0 {
        crossing.note(
            "/charging_periods",
            format!(
                "{uncovered} s of this session are covered by no charging period, because the \
                 meter did not measure them. An OCPI period has a start and no end, so a reader \
                 attributes that time to whichever period precedes it — this record does not \
                 claim it, and nothing was invented to fill it. The specification's own \
                 `total_charging_time = total_time - total_parking_time` therefore counts those \
                 {uncovered} s as charging, which no meter reading supports \
                 [OCPI 2.3.0 §mod_cdrs_cdr_object]"
            ),
        );
    }

    let auth_method = auth_method(cdr.auth_path);
    if let Some(reason) = auth_method_note(cdr.auth_path) {
        crossing.note("/auth_method", reason);
    }

    // How much of the register was cable `[OCMF Tab. 7, CL]`. It is already inside `total_energy`
    // and OCPI has no field for it, but the affected party has to be told `[REA 6-A §3.2]`.
    if let Some(loss) = cdr.evidence.as_ref().and_then(|e| e.compensated_loss)
        && !loss.is_zero()
    {
        crossing.note(
            "/total_energy",
            format!(
                "{loss} of this session's register is cable loss the meter compensated \
                 [OCMF Tab. 7, CL]. It is already inside `total_energy` — nothing here is \
                 adjusted — and OCPI has no field to say so, which is the figure a dispute about \
                 this energy turns on [REA 6-A §3.2]"
            ),
        );
    }

    let signed_data = signed_data(cdr.evidence.as_ref(), context, &mut crossing)?;
    let currency = cost.rated.currency;

    // Each part is rounded to the currency's minor unit and the whole is rounded once, so the two
    // can differ by a minor unit. `total_cost` is the figure that settles.
    //
    // `total_reservation_cost` is one of the parts, because `total_cost` includes the reservation
    // `[OCPI 2.3.0 §mod_cdrs_cdr_object]`.
    let parts: Decimal = [
        Dimension::Energy,
        Dimension::Time,
        Dimension::ParkingTime,
        Dimension::Flat,
    ]
    .into_iter()
    .filter_map(|d| component_price(&cost.rated, d))
    .chain(cost.reservation.as_ref().map(price))
    .map(|p| p.after_taxes().get())
    .sum();
    let whole = cost.gross().amount();
    if parts != whole {
        crossing.note(
            "/total_cost",
            format!(
                "the per-dimension costs come to {parts} and `total_cost` says {whole}. Each \
                 part is rounded to the minor unit of {currency} and the whole is rounded once, \
                 which is the same reason an EN 16931 invoice's total is the sum of what it \
                 shows. `total_cost` is the figure that settles"
            ),
        );
    }

    price_notes(cost, &mut crossing);

    if let Some(previous) = &cdr.supersedes {
        // OCPI corrects a CDR in two documents: a Credit CDR that reverses the original, and "a new
        // CDR with a new unique ID and the fields `credit` and `credit_reference_id` omitted"
        // `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. This is the second, so it has no field for the
        // record it replaces. `to_ocpi_credit` makes the reversal, which the partner must have
        // received first.
        crossing.note(
            "/id",
            format!(
                "this record supersedes {previous}. OCPI carries that in two documents — a \
                 Credit CDR reversing the original, then this replacement with `credit` and \
                 `credit_reference_id` omitted [OCPI 2.3.0 §mod_cdrs_cdr_object] — so the \
                 replacement itself names nothing. Send the Credit CDR from `to_ocpi_credit` \
                 before it"
            ),
        );
    }

    // The field holds 39 characters, but "Normal (non-credit) CDRs SHALL only have an ID with a
    // maximum length of 36".
    let _: CiString<{ ocpi_kit::v2_3_0::cdrs::NON_CREDIT_ID_MAX_LEN }> =
        bounded("id", cdr.key.id.as_str())?;

    let built = ocpi_kit::v2_3_0::Cdr::builder()
        .country_code(bounded::<2>("country_code", cdr.key.party.country_code())?)
        .party_id(bounded::<3>("party_id", cdr.key.party.party_id())?)
        .id(bounded::<39>("id", cdr.key.id.as_str())?)
        .start_date_time(cdr.started_at)
        .end_date_time(cdr.ended_at)
        .session_id(bounded::<36>("session_id", cdr.session_id.as_str())?)
        .cdr_token(cdr_token(context.token)?)
        .auth_method(auth_method)
        // "Reference to the authorization given by the eMSP": with it the provider can tie the
        // record to the `Authorize` it answered.
        .maybe_authorization_reference(
            cdr.authorization_reference
                .as_deref()
                .map(|reference| bounded::<36>("authorization_reference", reference))
                .transpose()?,
        )
        .cdr_location(context.location.clone())
        .currency(bounded_ocpi::<3>("currency", cost.rated.currency.as_str())?)
        .charging_periods(periods)
        .maybe_signed_data(signed_data)
        .total_cost(total_price(cost))
        // OCPI breaks the total out per dimension and most implementations
        // fill only `total_cost`, which leaves the receiver unable to check
        // any part of it against its own tariff. The lines are already there.
        .maybe_total_fixed_cost(component_price(&cost.rated, Dimension::Flat))
        .total_energy(Number::new(cdr.total_energy.kwh()))
        .maybe_total_energy_cost(component_price(&cost.rated, Dimension::Energy))
        .total_time(Number::new(total_time))
        .maybe_total_time_cost(component_price(&cost.rated, Dimension::Time))
        .total_parking_time(Number::new(total_parking_time))
        .maybe_total_parking_cost(component_price(&cost.rated, Dimension::ParkingTime))
        // The reservation in its own field `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. It is inside
        // `total_cost`, so the parts add up only when it is sent.
        .maybe_total_reservation_cost(cost.reservation.as_ref().map(price))
        .last_updated(context.last_updated)
        .build();

    Ok(crossing.map(|()| built))
}

/// The Credit CDR that reverses a record already sent to a partner.
///
/// OCPI corrects a CDR in two documents. This is the first: the original again, with `credit`
/// set, `credit_reference_id` naming the original's `id`, and `total_cost` carrying "the
/// negative amounts of the original CDR" `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. The second is the
/// replacement from [`to_ocpi`].
///
/// `credit_id` is the Credit CDR's own id, for example the original's with `-C` appended. It
/// may use 39 characters, three more than a normal record.
///
/// # Errors
///
/// Everything [`to_ocpi`] refuses, and [`RoamError::TooLong`] or [`RoamError::InvalidString`]
/// for a `credit_id` the field does not hold.
pub fn to_ocpi_credit(
    original: &Cdr,
    partner: &Partner,
    context: &Context<'_>,
    credit_id: &str,
) -> Result<Crossing<ocpi_kit::v2_3_0::Cdr>, RoamError> {
    let outbound = to_ocpi(original, partner, context)?;
    let mut crossing = Crossing::lossless(());
    crossing.absorb_notes("", outbound.notes().to_vec());
    let mut credit = outbound.into_value_discarding_notes();

    credit.id = bounded::<39>("id", credit_id)?;
    credit.credit = Some(true);
    credit.credit_reference_id = Some(bounded::<39>(
        "credit_reference_id",
        original.key.id.as_str(),
    )?);

    // Only `total_cost` is negated. Every other total stays as the original stated it.
    let before = credit.total_cost.before_taxes.get();
    let mut reversed = Price::new(Number::new(-before));
    reversed.taxes = credit
        .total_cost
        .taxes
        .iter()
        .filter_map(|tax| {
            TaxAmount::new(
                tax.name.as_str(),
                tax.percentage,
                Number::new(-tax.amount.get()),
            )
            .ok()
        })
        .collect();
    credit.total_cost = reversed;

    crossing.note(
        "/total_cost",
        format!(
            "this is the Credit CDR for {}: `total_cost` carries the negative of the original \
             and, as the specification prescribes, nothing else is negated \
             [OCPI 2.3.0 §mod_cdrs_cdr_object]. The energy and the per-dimension costs are the \
             original's, for the partner to match the pair by",
            original.key
        ),
    );

    Ok(crossing.map(|()| credit))
}

/// The OCPI field a rating note is about, as a JSON Pointer into the
/// partner's own copy.
///
/// A note names a dimension; the partner is looking at that dimension's total.
fn pointer_for(dimension: Dimension) -> &'static str {
    match dimension {
        Dimension::Energy => "/total_energy_cost",
        Dimension::Time => "/total_time_cost",
        Dimension::ParkingTime => "/total_parking_cost",
        Dimension::Flat => "/total_fixed_cost",
    }
}

/// Carry the rating's own notes on the price to the partner.
///
/// OCPI states a quantity and a cost per dimension and has no field for why they differ. With
/// "the first 10 kWh free", 30 kWh stand beside the cost of 20; a `step_size` bills more than
/// was delivered.
///
/// [`emob_tariff::RatingNote::concerns_the_payer`] selects the notes to send. The others are
/// faults in this operator's own tariff and stay here.
fn price_notes(cost: &emob_cdr::Cost, crossing: &mut Crossing<()>) {
    let mut carry = |pointer: &str, note: &emob_tariff::RatingNote| {
        crossing.note(pointer.to_owned(), note.to_string());
    };
    for note in &cost.rated.notes {
        if !note.concerns_the_payer() {
            continue;
        }
        match note {
            emob_tariff::RatingNote::Unpriced { dimension, .. }
            | emob_tariff::RatingNote::RoundedToBlock { dimension, .. }
            | emob_tariff::RatingNote::DurationBelowResolution { dimension, .. } => {
                carry(pointer_for(*dimension), note);
            }
            // Seconds no dimension may price, inside a `total_parking_time` that counts them.
            _ => carry("/total_parking_time", note),
        }
    }
    // The reservation is its own rating over its own window, and the partner
    // reads it in its own field.
    for note in cost.reservation.iter().flat_map(|rated| &rated.notes) {
        if note.concerns_the_payer() {
            carry("/total_reservation_cost", note);
        }
    }
}

/// The charging periods, and the seconds in which the vehicle was not charging, for
/// `total_parking_time`.
fn charging_periods(cdr: &Cdr) -> Crossing<(Vec<ocpi_kit::v2_3_0::cdrs::ChargingPeriod>, i64)> {
    let mut crossing = Crossing::lossless(());
    let mut periods = Vec::with_capacity(cdr.periods.len());
    let mut parking_seconds = 0_i64;

    for (index, period) in cdr.periods.iter().enumerate() {
        let seconds = period.duration().whole_seconds();
        let (in_hours, rounded) = hours(seconds);
        if rounded {
            crossing.note(
                format!("/charging_periods/{index}/dimensions"),
                format!("{seconds} s is {in_hours} h rounded to {HOURS_SCALE} places"),
            );
        }
        // `total_parking_time` is defined by energy transfer: "the duration of the charging session
        // where the EV was not charging (no energy was transferred between EVSE and EV)"
        // `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. The priced `PARKING_TIME` dimension is defined by
        // the vehicle's demand. They differ when the operator withholds power.
        if !period.activity.transfers_energy() {
            parking_seconds += seconds;
        }

        // Interpolated energy assumes constant power across a gap, which a tapering charge does not
        // deliver. OCPI has no field for that, so the partner gets a note.
        if period.provenance == Provenance::Interpolated {
            crossing.note(
                format!("/charging_periods/{index}"),
                format!(
                    "this period's {} was interpolated between two readings, not measured. \
                     OCPI has no field for the difference, and it is what a dispute about this \
                     quarter hour turns on",
                    period.energy
                ),
            );
        }

        periods.push(period_of(period, in_hours));
    }

    // Time between one period's end and the next one's start is not claimed by this record, and an
    // OCPI reader would count it to the earlier period.
    for pair in cdr.periods.windows(2) {
        let gap = (pair[1].start - pair[0].end).whole_seconds();
        if gap > 0 {
            crossing.note(
                "/charging_periods",
                format!(
                    "{gap} s between {} and {} were not measured. An OCPI period has no end, so \
                     a reader will attribute them to the earlier period",
                    pair[0].end, pair[1].start
                ),
            );
        }
    }

    crossing.map(|()| (periods, parking_seconds))
}

/// One period, in OCPI's dimensions.
fn period_of(period: &ChargingPeriod, in_hours: Decimal) -> ocpi_kit::v2_3_0::cdrs::ChargingPeriod {
    // `TIME` is "Time charging", `PARKING_TIME` is "Time in this ChargingPeriod during which the
    // vehicle is not requesting power" `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]`. The period's
    // stated activity decides, not its energy.
    //
    // Time in which the operator withheld power is neither. Such a period carries its energy and
    // no time dimension; its seconds are still inside `total_time`.
    let mut dimensions = vec![CdrDimension::new(
        CdrDimensionType::Energy,
        Number::new(period.energy.kwh()),
    )];
    if let Some(dimension) = Dimension::pricing(period.activity) {
        let wire = match dimension {
            Dimension::ParkingTime => CdrDimensionType::ParkingTime,
            _ => CdrDimensionType::Time,
        };
        dimensions.push(CdrDimension::new(wire, Number::new(in_hours)));
    }

    ocpi_kit::v2_3_0::cdrs::ChargingPeriod::builder()
        .start_date_time(period.start)
        .dimensions(dimensions)
        .build()
}

/// The token, in OCPI's shape.
fn cdr_token(token: &RoamingToken) -> Result<CdrToken, RoamError> {
    Ok(CdrToken::builder()
        .country_code(bounded::<2>(
            "cdr_token.country_code",
            token.issuer.country_code(),
        )?)
        .party_id(bounded::<3>("cdr_token.party_id", token.issuer.party_id())?)
        .uid(bounded::<36>("cdr_token.uid", &token.uid)?)
        .token_type(ocpi_kit::v2_3_0::tokens::TokenType::from(token.token_type))
        .contract_id(bounded::<36>(
            "cdr_token.contract_id",
            token.contract_id.as_str(),
        )?)
        .build())
}

/// How the session was authorised, in the three values OCPI has.
#[must_use]
pub fn auth_method(path: AuthPath) -> AuthMethod {
    match path {
        // The CPO decided, from a list it already held. An ad-hoc session is
        // the same shape: nothing went out to a provider.
        AuthPath::LocalList | AuthPath::AdHoc => AuthMethod::Whitelist,
        AuthPath::RemoteCommand => AuthMethod::Command,
        AuthPath::Roaming | AuthPath::PlugAndCharge | AuthPath::AutoCharge => {
            AuthMethod::AuthRequest
        }
        // `AuthPath` is `#[non_exhaustive]`. For an unknown path this says that somebody was asked,
        // and `auth_method_note` says that the path had no exact spelling.
        _ => AuthMethod::AuthRequest,
    }
}

/// What the three values cannot say about six paths.
fn auth_method_note(path: AuthPath) -> Option<String> {
    match path {
        AuthPath::PlugAndCharge | AuthPath::AutoCharge => Some(format!(
            "this session was authorised by {}, and OCPI's `auth_method` has one value — \
             AUTH_REQUEST — for both Plug & Charge and AutoCharge \
             [OCPI 2.3.0 §mod_cdrs_authmethod_enum]. The first is a contract certificate the \
             vehicle presented; the second is a MAC address, which is not a standard, not \
             authenticated and trivially spoofable. The distinction survives on this record in \
             the identification strength read off the signed meter data, and nowhere else",
            match path {
                AuthPath::PlugAndCharge => "Plug & Charge",
                _ => "AutoCharge",
            }
        )),
        AuthPath::AdHoc => Some(
            "this was an ad-hoc session: no contract, and no authorization request went to any \
             provider. OCPI's nearest value is WHITELIST, which says the CPO decided — true, \
             but it does not say there was nobody to ask. The token type says AD_HOC_USER"
                .to_owned(),
        ),
        AuthPath::LocalList | AuthPath::Roaming | AuthPath::RemoteCommand => None,
        other => Some(format!(
            "this session was authorised by {other:?}, which this build of the crossing has no \
             OCPI spelling for. It went out as AUTH_REQUEST, which is the claim that does not \
             put the decision on the operator's own list"
        )),
    }
}

/// The signed records, when there are any to send.
fn signed_data(
    evidence: Option<&EvidenceRef>,
    context: &Context<'_>,
    crossing: &mut Crossing<()>,
) -> Result<Option<SignedData>, RoamError> {
    let Some(evidence) = evidence else {
        crossing.note(
            "/signed_data",
            "this CDR rests on no signed meter records. It may be perfectly good telemetry and \
             it may not be the basis of an energy invoice in Germany [MessEG §33]",
        );
        return Ok(None);
    };
    if context.signed.is_empty() {
        crossing.note(
            "/signed_data",
            format!(
                "the record names {} signed meter payload(s) by digest and the evidence store \
                 supplied none, so the partner cannot repeat the check [MessEG §33] — the \
                 digests are on this side and the payloads are not on the wire",
                evidence.payload_digests.len()
            ),
        );
        return Ok(None);
    }

    let mut values = Vec::with_capacity(context.signed.len());
    for payload in &context.signed {
        values.push(SignedValue {
            nature: bounded::<32>("signed_data.nature", &payload.nature)?,
            plain_data: bounded_ocpi::<5000>("signed_data.plain_data", &payload.plain_data)?,
            // Not bounds-checked: the signature covers these bytes, and a real OCMF record can
            // exceed the `string(5000)` of the specification. A shortened record does not verify.
            // `validate()` reports the length.
            signed_data: ocpi_kit::types::OcpiString::new_lenient(&payload.signed_data),
            extensions: ocpi_kit::types::Extensions::new(),
        });
    }

    let public_key = context
        .public_key
        .as_deref()
        .map(|key| bounded_ocpi::<512>("signed_data.public_key", key))
        .transpose()?;
    if public_key.is_some() {
        crossing.note(
            "/signed_data/public_key",
            "the key beside the records is a claim, not a binding. A key arriving on the same \
             wire as the record it signs proves only that whoever sent both owns a private key; \
             check these against the key your own registry holds, out of band",
        );
    }

    Ok(Some(
        SignedData::builder()
            .encoding_method(bounded::<36>(
                "signed_data.encoding_method",
                &evidence.encoding_method,
            )?)
            .maybe_public_key(public_key)
            .signed_values(values)
            .build(),
    ))
}

/// What the record comes to in total: the session and its reservation.
///
/// `total_cost` is "the total sum of all the costs of this transaction"
/// `[OCPI 2.3.0 §mod_cdrs_cdr_object]`, including `total_reservation_cost`. Tax amounts are
/// merged per rate: 20 % on the session and 20 % on the reservation are one group.
fn total_price(cost: &Cost) -> Price {
    let Some(reservation) = cost.reservation.as_ref() else {
        return price(&cost.rated);
    };

    let net = cost.rated.net().amount() + reservation.net().amount();
    let mut by_rate: Vec<(Decimal, Decimal)> = Vec::new();
    for line in cost
        .rated
        .tax_summary()
        .into_iter()
        .chain(reservation.tax_summary())
    {
        if line.tax.is_zero() {
            continue;
        }
        match by_rate.iter_mut().find(|(rate, _)| *rate == line.rate) {
            Some((_, total)) => *total += line.tax,
            None => by_rate.push((line.rate, line.tax)),
        }
    }
    by_rate.sort_by_key(|(rate, _)| *rate);

    let mut out = Price::new(Number::new(net));
    out.taxes = by_rate
        .into_iter()
        .filter_map(|(rate, tax)| {
            TaxAmount::new("VAT", Some(Number::new(rate)), Number::new(tax)).ok()
        })
        .collect();
    out
}

/// A rated total as an OCPI price, with the VAT breakdown EN 16931 needs.
fn price(rated: &Rated) -> Price {
    let taxes: Vec<TaxAmount> = rated
        .tax_summary()
        .into_iter()
        .filter(|line| !line.tax.is_zero())
        .filter_map(|line| {
            TaxAmount::new("VAT", Some(Number::new(line.rate)), Number::new(line.tax)).ok()
        })
        .collect();

    let mut price = Price::new(Number::new(rated.net().amount()));
    price.taxes = taxes;
    price
}

/// One dimension's share of the total, as an OCPI price.
///
/// Net and gross are rounded to the currency's minor unit, as [`Rated::tax_summary`] does:
/// `8.82 / 1.19` has more digits than a JSON number keeps. The tax is the remainder, so
/// `before_taxes + tax` equals the amount.
fn component_price(rated: &Rated, dimension: Dimension) -> Option<Price> {
    // Per VAT rate: the tiers of one dimension can sit in different tax categories.
    let taxes = rated.tax_summary_for(dimension);
    if taxes.is_empty() {
        return None;
    }

    let net: Decimal = taxes.iter().map(|line| line.net).sum();
    let mut price = Price::new(Number::new(net));
    price.taxes = taxes
        .iter()
        .filter(|line| !line.tax.is_zero())
        .filter_map(|line| {
            TaxAmount::new("VAT", Some(Number::new(line.rate)), Number::new(line.tax)).ok()
        })
        .collect();
    Some(price)
}

/// The total energy of an OCPI CDR, checked against its own periods. A canonical [`Cdr`] has
/// passed this check already; a partner's document has not.
///
/// # Errors
///
/// [`RoamError::DoesNotConserve`] when the two disagree.
pub fn check_conserves(cdr: &ocpi_kit::v2_3_0::Cdr) -> Result<Energy, RoamError> {
    // Both spellings of *energy drawn*. This crate writes `ENERGY` only; a partner may send
    // `ENERGY_IMPORT`, which `inbound::preflight` reports.
    let sum: Decimal = cdr
        .charging_periods
        .iter()
        .filter_map(|period| {
            period
                .volume(CdrDimensionType::Energy)
                .or_else(|| period.volume(CdrDimensionType::EnergyImport))
        })
        .map(Number::get)
        .sum();

    if sum != cdr.total_energy.get() {
        return Err(RoamError::DoesNotConserve {
            sum: sum.to_string(),
            total: cdr.total_energy.get().to_string(),
        });
    }
    Energy::from_kwh(sum).map_err(|_| RoamError::DoesNotConserve {
        sum: sum.to_string(),
        total: cdr.total_energy.get().to_string(),
    })
}

/// The signed records an inbound CDR carries, not verified.
///
/// Verify them with `emob-eichrecht` against the key in this side's own registry, never against
/// the key in the document.
#[must_use]
pub fn inbound_payloads(cdr: &ocpi_kit::v2_3_0::Cdr) -> Vec<SignedPayload> {
    cdr.signed_data
        .as_ref()
        .map(|data| {
            data.signed_values
                .iter()
                .map(|value| SignedPayload {
                    nature: value.nature.to_string(),
                    signed_data: value.signed_data.as_str().to_owned(),
                    plain_data: value.plain_data.as_str().to_owned(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A CDR's id, as the ledger keys it.
#[must_use]
pub fn key_of(cdr: &ocpi_kit::v2_3_0::Cdr) -> Option<emob_cdr::CdrKey> {
    Some(emob_cdr::CdrKey {
        party: emob_core::PartyId::new(cdr.country_code.as_str(), cdr.party_id.as_str()).ok()?,
        id: cdr.id.as_str().parse().ok()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duration_in_hours_is_exact_exactly_when_nine_divides_the_seconds() {
        // An hour has 3600 seconds and 3600 = 2⁴·3²·5². The twos and fives
        // divide out; the threes are what make most durations non-terminating.
        assert_eq!(exact_hours(3600), Some(Decimal::ONE));
        assert_eq!(
            exact_hours(1260).map(|h| h.to_string()),
            Some("0.35".into())
        ); // 21 min
        assert_eq!(exact_hours(1200), None, "20 minutes is a third of an hour");
        assert_eq!(exact_hours(1320), None, "22 minutes"); // 1320 = 8·165
        assert_eq!(exact_hours(900).map(|h| h.to_string()), Some("0.25".into())); // a quarter hour
    }

    #[test]
    fn the_quarter_hour_grid_this_workspace_settles_on_is_always_exact() {
        // A quarter hour is 900 seconds, so every whole number of quarter hours has an exact
        // decimal in hours.
        for quarters in 1..=96_i64 {
            assert!(
                exact_hours(quarters * 900).is_some(),
                "{quarters} quarter hours"
            );
        }
    }

    #[test]
    fn the_ratings_own_account_of_the_price_reaches_the_partner() {
        // A partner receiving 30 kWh beside a cost computed for twenty needs the note: OCPI has no
        // field for the reason.
        let rated = emob_tariff::Rated {
            lines: Vec::new(),
            currency: emob_core::Currency::EUR,
            tax_included: emob_tariff::TaxIncluded::Yes,
            adjustment: None,
            notes: vec![
                emob_tariff::RatingNote::Unpriced {
                    dimension: Dimension::Energy,
                    at: time::OffsetDateTime::UNIX_EPOCH,
                    periods: 1,
                    base_quantity: Decimal::from(10),
                },
                emob_tariff::RatingNote::WithheldNotPriced {
                    seconds: Decimal::from(600),
                    periods: 1,
                },
                // A fault in this side's own tariff, which the partner does not receive.
                emob_tariff::RatingNote::UnevaluableRestriction {
                    index: 0,
                    restrictions: vec!["min_current".into()],
                },
            ],
        };
        let cost = emob_cdr::Cost {
            tariff_id: "t".parse().unwrap(),
            tariff_fingerprint: emob_tariff::Tariff::simple(
                "t".parse().unwrap(),
                emob_core::Currency::EUR,
                emob_tariff::TariffKind::AdHoc,
                emob_core::TimeZone::utc(),
                Vec::new(),
            )
            .fingerprint(),
            rated,
            reservation: None,
        };

        let mut crossing = Crossing::lossless(());
        price_notes(&cost, &mut crossing);

        let pointers: Vec<&str> = crossing
            .notes()
            .iter()
            .map(|n| n.pointer.as_str())
            .collect();
        assert_eq!(pointers, ["/total_energy_cost", "/total_parking_time"]);
        assert!(
            crossing.notes()[0]
                .reason
                .contains("10 kWh was not charged"),
            "{:?}",
            crossing.notes()
        );
    }

    #[test]
    fn a_rounded_duration_says_it_was_rounded() {
        let (value, rounded) = hours(1200);
        assert!(rounded);
        assert_eq!(value.to_string(), "0.3333");

        let (value, rounded) = hours(1260);
        assert!(!rounded);
        assert_eq!(value.to_string(), "0.35");
    }

    #[test]
    fn ocpi_has_one_auth_method_for_two_things_that_must_not_be_conflated() {
        assert_eq!(
            auth_method(AuthPath::PlugAndCharge),
            auth_method(AuthPath::AutoCharge)
        );
        assert!(auth_method_note(AuthPath::PlugAndCharge).is_some());
        assert!(auth_method_note(AuthPath::AutoCharge).is_some());
        assert!(
            auth_method_note(AuthPath::Roaming).is_none(),
            "AUTH_REQUEST says exactly what a roaming authorisation was"
        );
    }
}
