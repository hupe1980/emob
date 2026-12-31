//! The charge detail record: what two companies settle against.
//!
//! A CDR is a claim about a session, sent to somebody who was not there and who pays against
//! it:
//!
//! 1. Its charging periods sum to the total exactly, checked at construction.
//! 2. It references the signed records it rests on by content digest `[MessEG §33]`.
//! 3. Its price comes from the same periods: [`CdrBuilder::rated_with`] prices the record's own
//!    charging periods, so every euro traces to a quarter hour and to a signed reading.
//! 4. It is immutable. A correction is a new CDR.

use emob_core::{
    Activity, CdrId, ClockResolution, Direction, Energy, EvseId, IdentificationStrength, PartyId,
    SessionId, TariffId,
};
use emob_eichrecht::Evidence;
use emob_session::{AuthPath, Provenance, QuarterHour, Session, SessionSplit};
use emob_tariff::{Chargeable, Dimension, Period, Rated, Tariff, TariffFingerprint, TariffHistory};

use crate::error::CdrError;

/// One period of a CDR: a slice of the session with an energy attached.
///
/// Periods built from a [`SessionSplit`] align to quarter hours, the grid of the German
/// pass-through model `[A6 §IV.1]`. The slot and the window are separate: a session that starts
/// at 10:07 has a first period in the slot of 10:00 that runs from 10:07.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ChargingPeriod {
    /// The settlement slot this period is reported under.
    pub quarter_hour: QuarterHour,
    /// When the period begins — never before the session did.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub start: time::OffsetDateTime,
    /// When it ends — never after the session did.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub end: time::OffsetDateTime,
    /// The energy moved inside it.
    pub energy: Energy,
    /// What the session was doing during this period, taken from the session history.
    ///
    /// It decides money: an occupancy fee per minute is owed only while a vehicle is connected and
    /// *not* charging `[AFIR Art. 5(4)]`. It is not derived from `energy == 0`: a car at 100 %
    /// state of charge can draw `0.000 kWh` in a quarter hour while it is still charging. See
    /// [`Activity`].
    pub activity: Activity,
    /// Whether the number was measured or interpolated between two readings.
    pub provenance: Provenance,
}

impl ChargingPeriod {
    /// How long the period lasted.
    #[must_use]
    pub fn duration(&self) -> time::Duration {
        self.end - self.start
    }
}

/// The globally unique key of a CDR.
///
/// An OCPI CDR id is unique per `country_code` and `party_id` only: two CPOs may each have a
/// CDR `1`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CdrKey {
    /// The CPO that owns the record.
    pub party: PartyId,
    /// The record's id within that party.
    pub id: CdrId,
}

impl core::fmt::Display for CdrKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}/{}", self.party, self.id)
    }
}

/// A reference to the signed evidence a CDR rests on.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EvidenceRef {
    /// The encoding the station used, such as `OCMF` or `Alfen Eichrecht`. A recipient needs it to
    /// pick a verifier.
    pub encoding_method: String,
    /// SHA-256 of each signed payload, in order. The payloads themselves stay in the evidence
    /// store, because an OCMF record per reading would make a CDR very large.
    pub payload_digests: Vec<[u8; 32]>,
    /// How strongly the driver was identified, as the signed record states it.
    ///
    /// The weakest level any record in the chain asserted.
    pub identification_strength: IdentificationStrength,
    /// Whether the signed records support billing the energy at all.
    ///
    /// A CDR's energy comes from the session's meter series, and `Evidence::billable_energy()`
    /// returns `None` when a signature failed or the chain does not hold. [`CdrBuilder::build`]
    /// refuses evidence that is present and failed.
    pub energy_billable: bool,
    /// Whether the signed records support billing a *duration*: the clock was synchronised or
    /// relative `[OCMF Tab. 19]` and no `EF` flag marked the time unusable. A session can have a
    /// billable register and an unusable duration.
    pub duration_billable: bool,
    /// Which way the signed register says the energy flowed `[OCMF Tab. 25]`.
    ///
    /// `None` for a register whose OBIS code the verifier could not classify —
    /// which is not the same as import.
    pub direction: Option<Direction>,
    /// How much of the billed register is cable rather than vehicle, when the meter reported it
    /// `[OCMF Tab. 7, CL]`.
    ///
    /// It is already inside the register value and is never subtracted. The customer has to be told
    /// what a measured value contains `[REA 6-A §3.2]`.
    pub compensated_loss: Option<Energy>,
    /// The instants at which the signed records mark a tariff change `[OCMF Tab. 7, TX=T]`, in the
    /// order the meter signed them.
    ///
    /// A record is priced by the version in force when the session started `[AFIR Art. 5(4)]`.
    /// [`CdrBuilder::build`] refuses to price a record with a signed change *inside* the session.
    #[cfg_attr(feature = "serde", serde(with = "emob_core::wire::rfc3339_list"))]
    pub tariff_changes: Vec<time::OffsetDateTime>,
}

impl EvidenceRef {
    /// Read the reference off a verified [`Evidence`] record.
    ///
    /// Use this constructor: a hand-filled [`Self::identification_strength`] would make the
    /// builder's cross-check worthless. A session whose chain does not hold reports
    /// [`IdentificationStrength::None`].
    #[must_use]
    pub fn from_evidence(evidence: &Evidence, encoding_method: impl Into<String>) -> Self {
        Self {
            encoding_method: encoding_method.into(),
            payload_digests: evidence.payload_digests(),
            identification_strength: evidence.identification_strength().unwrap_or_default(),
            energy_billable: evidence.is_billable(),
            duration_billable: evidence.is_billable_for_time(),
            direction: evidence.direction(),
            compensated_loss: evidence.compensated_loss(),
            tariff_changes: evidence.tariff_change_instants(),
        }
    }
}

/// What a CDR costs, and which tariff said so.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Cost {
    /// The tariff that priced it, by name.
    pub tariff_id: TariffId,
    /// The tariff's content address.
    ///
    /// An id can be reused after an edit, so a partner needs the fingerprint to know whether it
    /// holds the same tariff. See [`Cdr::was_priced_with`].
    pub tariff_fingerprint: TariffFingerprint,
    /// Every line of the price, its VAT breakdown and any note the rating had
    /// to make.
    pub rated: Rated,
    /// The reservation that preceded the session, priced separately; `None` when there was none.
    ///
    /// `[OCPI 2.3.0]` keeps the two apart, with an own `total_reservation_cost`: otherwise a tariff
    /// that prices `TIME` for both would let them compete for one dimension. See
    /// [`emob_tariff::rate_reservation`].
    pub reservation: Option<Rated>,
}

impl Cost {
    /// What the session and its reservation come to together: the figure a driver pays, and
    /// `total_cost`.
    ///
    /// The two ratings round separately, as `[OCPI 2.3.0]` states them in two fields. Both are in
    /// one currency when they come from one [`emob_tariff::Tariff`]. Where they are not,
    /// [`crate::validate()`] blocks the record (`Finding::CostCurrencyMismatch`) and `emob-billing`
    /// refuses it.
    #[must_use]
    pub fn gross(&self) -> emob_core::Money {
        let session = self.rated.gross();
        self.reservation.as_ref().map_or(session, |reservation| {
            emob_core::Money::new(
                session.amount() + reservation.gross().amount(),
                session.currency(),
            )
        })
    }

    /// Whether the record's two ratings are quoted in one currency, which [`Self::gross`] relies
    /// on. [`crate::validate()`] checks it on a partner's record.
    #[must_use]
    pub fn currencies_agree(&self) -> bool {
        self.reservation
            .as_ref()
            .is_none_or(|reservation| reservation.currency == self.rated.currency)
    }
}

/// A charge detail record. Immutable once built: a correction is a new CDR that supersedes this
/// one.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Cdr {
    /// Its unique key.
    pub key: CdrKey,
    /// The reservation this session was started under, when there was one.
    ///
    /// Its window ended before the session began, so no meter measured it. It is priced separately
    /// (see [`Cost::reservation`]) and has its own field in `[OCPI 2.3.0 §mod_cdrs_cdr_object]`.
    ///
    /// A reservation that expired has no session, so it is not one of these records.
    pub reservation: Option<emob_tariff::Reservation>,
    /// The session it records.
    pub session_id: SessionId,
    /// Where it happened.
    pub evse_id: EvseId,
    /// When the session started.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub started_at: time::OffsetDateTime,
    /// When it ended.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub ended_at: time::OffsetDateTime,
    /// How it was authorised.
    pub auth_path: AuthPath,
    /// The reference the provider gave when it authorised the session, when there was one:
    /// "Reference to the authorization given by the eMSP" `[OCPI 2.3.0 §mod_cdrs_cdr_object]`. With
    /// it the provider can tie the CDR to the `Authorize` it answered.
    pub authorization_reference: Option<String>,
    /// The periods, in time order, summing to [`Self::total_energy`].
    pub periods: Vec<ChargingPeriod>,
    /// The total. Equal to the sum of the periods, checked at construction.
    pub total_energy: Energy,
    /// Which way the energy flowed.
    pub direction: Direction,
    /// The shortest span the station's clock may be billed for `[REA 6-A §3.1]`, from its type
    /// approval.
    ///
    /// A duration below it is not billed. It is part of the record so that [`Self::rerated_with`]
    /// replays the price with the same value.
    ///
    /// No roaming wire carries it, so a partner's record gets [`ClockResolution::conforming`], the
    /// regulation's cap of sixty seconds.
    #[cfg_attr(feature = "serde", serde(default))]
    pub clock: ClockResolution,
    /// The signed records this rests on, when there are any.
    pub evidence: Option<EvidenceRef>,
    /// What it costs, when it has been rated.
    pub cost: Option<Cost>,
    /// The CDR this one supersedes, for a correction.
    pub supersedes: Option<CdrKey>,
}

impl Cdr {
    /// Whether the periods sum to the total, exactly. Always true for a record built here; check it
    /// on a record that arrived over the wire.
    #[must_use]
    pub fn conserves(&self) -> bool {
        self.periods.iter().map(|p| p.energy).sum::<Energy>() == self.total_energy
    }

    /// How long the session lasted.
    #[must_use]
    pub fn duration(&self) -> time::Duration {
        self.ended_at - self.started_at
    }

    /// Whether every period's energy is exact — measured, or held at a
    /// measurement across an interval the session says nothing flowed in —
    /// rather than interpolated.
    #[must_use]
    pub fn fully_measured(&self) -> bool {
        self.periods.iter().all(|p| p.provenance.is_exact())
    }

    /// Whether this CDR is backed by signed evidence.
    ///
    /// A CDR without it may be perfectly good telemetry and may not be the
    /// basis of an energy invoice in Germany `[MessEG §33]`.
    #[must_use]
    pub const fn has_evidence(&self) -> bool {
        self.evidence.is_some()
    }

    /// What the driver or partner pays, when the record has been rated.
    #[must_use]
    pub fn total_cost(&self) -> Option<emob_core::Money> {
        self.cost.as_ref().map(Cost::gross)
    }

    /// Whether this record was priced with this exact tariff, compared by content and not by id.
    /// `false` means that the two sides hold different tariffs.
    #[must_use]
    pub fn was_priced_with(&self, tariff: &Tariff) -> bool {
        self.cost
            .as_ref()
            .is_some_and(|c| c.tariff_fingerprint == tariff.fingerprint())
    }

    /// Price this record again, with another party's tariff.
    ///
    /// An eMSP uses this on a partner's record, which `emob_roam::ocpi::from_ocpi` returns
    /// unpriced: it owes its driver its own retail price. Periods, energy, evidence and key stay
    /// the same, so the two prices are about the same session.
    ///
    /// Use this instead of [`Self::chargeable`] and [`emob_tariff::rate`]: it applies the same
    /// checks as [`CdrBuilder::build`]. The clock resolution is the record's own, [`Self::clock`];
    /// a caller that has read a better type approval sets it there first.
    ///
    /// # Errors
    ///
    /// - [`CdrError::FedBackNotPriced`] for energy the car fed back.
    /// - [`CdrError::EnergyNotBillable`] when the record's evidence failed.
    /// - [`CdrError::TariffNotInForce`] for a version that did not govern the session.
    /// - [`CdrError::SignedTariffChangeInsideSession`] when the meter signed a tariff change inside
    ///   it.
    /// - [`CdrError::DurationNotBillable`] when the price charges for time the signed records do
    ///   not support.
    /// - [`CdrError::NotChargeable`] when the periods do not form a session.
    pub fn rerated_with(&self, tariff: &Tariff) -> Result<Self, CdrError> {
        Ok(Self {
            cost: Some(priced(self, tariff)?),
            ..self.clone()
        })
    }

    /// The session, in the terms a tariff prices it: a CDR's periods are the rating periods, at the
    /// record's own [`Self::clock`].
    ///
    /// # Errors
    ///
    /// [`CdrError::NotChargeable`] when the periods cannot form a session: an empty record, or one
    /// whose periods overlap.
    pub fn chargeable(&self) -> Result<Chargeable, CdrError> {
        let periods = self
            .periods
            .iter()
            .map(|p| Period {
                start: p.start,
                end: p.end,
                energy: p.energy,
                // The stated activity: inferring it from a zero energy would bill a taper at the
                // occupancy rate.
                activity: p.activity,
            })
            .collect();
        Chargeable::new(periods)
            .map(|chargeable| chargeable.with_clock(self.clock))
            .map_err(CdrError::NotChargeable)
    }
}

/// Builds a CDR from a session, refusing to produce one that does not add up.
///
/// ```no_run
/// use emob_cdr::CdrBuilder;
/// # let session: emob_session::Session = unimplemented!();
/// # let party: emob_core::PartyId = unimplemented!();
/// # let evidence_ref: emob_cdr::EvidenceRef = unimplemented!();
/// # let tariff: emob_tariff::Tariff = unimplemented!();
///
/// let cdr = CdrBuilder::from_session(&session, emob_core::Direction::Import)?
///     .key(party, "cdr-1".parse()?)
///     .evidence(evidence_ref)
///     .rated_with(&tariff)
///     .build()?;
///
/// assert!(cdr.conserves());
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct CdrBuilder<'a> {
    key: Option<CdrKey>,
    session_id: SessionId,
    evse_id: EvseId,
    started_at: time::OffsetDateTime,
    ended_at: time::OffsetDateTime,
    auth_path: AuthPath,
    authorization_reference: Option<String>,
    split: SessionSplit,
    /// What the session was doing in each slot, in the split's order, read off the session's state
    /// machine.
    activities: Vec<Activity>,
    /// The parts of the session window the meter series does not cover, already
    /// cut at the settlement grid and at the session's own state changes, with
    /// each one's activity read off the same state machine.
    unmetered: Vec<ChargingPeriod>,
    clock: ClockResolution,
    evidence: Option<EvidenceRef>,
    tariff: Option<&'a Tariff>,
    reservation: Option<emob_tariff::Reservation>,
    supersedes: Option<CdrKey>,
}

impl<'a> CdrBuilder<'a> {
    /// Start from a finished session.
    ///
    /// # Errors
    ///
    /// - [`CdrError::SessionNotEnded`] when the session is still running.
    /// - [`CdrError::Session`] when the session cannot be split.
    /// - [`CdrError::ReadingsOutsideSession`] when the meter series covers time the session does
    ///   not.
    /// - [`CdrError::EnergyWhileNotCharging`] when a slot moved energy the session says it was not
    ///   charging in.
    pub fn from_session(session: &Session, direction: Direction) -> Result<Self, CdrError> {
        let ended_at = session.ended_at.ok_or(CdrError::SessionNotEnded)?;
        let split = session.split(direction)?;

        // OCPP delivers `MeterValues` asynchronously, so a `StopTransaction` can carry a time
        // before the last reading. Clamping the window would invent a measurement, and `validate`
        // blocks periods outside the session, so the record is refused here.
        let (metered_from, metered_to) = (split.slots.first(), split.slots.last());
        if let (Some(first), Some(last)) = (metered_from, metered_to)
            && (first.from < session.started_at || last.to > ended_at)
        {
            return Err(CdrError::ReadingsOutsideSession {
                session: (session.started_at, ended_at),
                metered: (first.from, last.to),
            });
        }

        // The session's history says when it was charging, the meter says how much moved. The split
        // is cut at every transition, so each slot lies inside one state.
        //
        // The split keeps the register flat across idle intervals, so energy in an idle slot means
        // that the meter and the history contradict each other. That is refused, not guessed.
        let mut activities = Vec::with_capacity(split.slots.len());
        for slot in &split.slots {
            // `Pending`, `Ended` or a slot across a transition is a car connected with nothing
            // flowing, which is what the occupancy fee prices `[AFIR Art. 5(4)]`.
            let activity = session
                .activity_throughout(slot.from, slot.to)
                .unwrap_or(Activity::Parked);
            if !activity.transfers_energy() && !slot.energy.is_zero() {
                return Err(CdrError::EnergyWhileNotCharging {
                    at: slot.from,
                    state: session.state_at(slot.from),
                    energy: slot.energy,
                });
            }
            activities.push(activity);
        }

        // The meter series spans the readings, the session spans the parking time. A car that
        // finishes at 11:00 and is collected at 13:00 leaves two hours without readings, which the
        // occupancy fee is for `[AFIR Art. 5(4)]`. The gap is filled here, where the session's own
        // history can say whether it was charging.
        let metered_from = split.slots.first().map_or(ended_at, |slot| slot.from);
        let metered_to = split
            .slots
            .last()
            .map_or(session.started_at, |slot| slot.to);
        let mut unmetered = unmetered_periods(session, session.started_at, metered_from);
        unmetered.extend(unmetered_periods(session, metered_to, ended_at));

        Ok(Self {
            key: None,
            session_id: session.id.clone(),
            evse_id: session.evse_id.clone(),
            started_at: session.started_at,
            ended_at,
            auth_path: session.authorization.path,
            authorization_reference: session.authorization.authorization_reference.clone(),
            split,
            activities,
            unmetered,
            clock: ClockResolution::default(),
            evidence: None,
            tariff: None,
            reservation: None,
            supersedes: None,
        })
    }

    /// The reservation this session was started under.
    ///
    /// It is rated separately, against the elements `[OCPI 2.3.0]` restricts to a reservation. See
    /// [`Cost::reservation`].
    #[must_use]
    pub fn reserved(mut self, reservation: emob_tariff::Reservation) -> Self {
        self.reservation = Some(reservation);
        self
    }

    /// Give the CDR its key.
    #[must_use]
    pub fn key(mut self, party: PartyId, id: CdrId) -> Self {
        self.key = Some(CdrKey { party, id });
        self
    }

    /// State what the station's clock can resolve, from the device's type approval.
    ///
    /// "Messwerte unterhalb der kürzest möglichen Zeitspanne werden nicht für Abrechnungszwecke
    /// verwendet" `[REA 6-A §3.1]`. Without this call the builder assumes the regulation's cap of
    /// sixty seconds. A shorter duration is not billed, and a note says so; the energy still is.
    /// See [`emob_tariff::RatingNote::DurationBelowResolution`].
    #[must_use]
    pub const fn clock(mut self, clock: ClockResolution) -> Self {
        self.clock = clock;
        self
    }

    /// Attach the signed evidence this CDR rests on.
    #[must_use]
    pub fn evidence(mut self, evidence: EvidenceRef) -> Self {
        self.evidence = Some(evidence);
        self
    }

    /// Price the record with a tariff, over the CDR's own charging periods.
    ///
    /// [`CdrBuilder::build`] refuses a tariff that was not in force when the session started; see
    /// [`Self::rated_with_history`].
    #[must_use]
    pub fn rated_with(mut self, tariff: &'a Tariff) -> Self {
        self.tariff = Some(tariff);
        self
    }

    /// Price the record with the version of a tariff that governed the session.
    ///
    /// That is the version in force when the session *started*, because the ad-hoc price must be
    /// "known to end users before they initiate a recharging session" `[AFIR Art. 5(4)]`.
    ///
    /// # Errors
    ///
    /// [`CdrError::NoTariffInForce`] when no version covers the session's start.
    pub fn rated_with_history(mut self, history: &'a TariffHistory) -> Result<Self, CdrError> {
        let tariff =
            history
                .in_force_at(self.started_at)
                .ok_or_else(|| CdrError::NoTariffInForce {
                    tariff_id: history.id().to_string(),
                    at: self.started_at,
                })?;
        self.tariff = Some(tariff);
        Ok(self)
    }

    /// Mark this CDR as superseding another.
    #[must_use]
    pub fn supersedes(mut self, previous: CdrKey) -> Self {
        self.supersedes = Some(previous);
        self
    }

    /// Build it.
    ///
    /// # Errors
    ///
    /// - [`CdrError::NoKey`] when no key was given.
    /// - [`CdrError::EnergyNotBillable`] when the evidence is present and failed.
    /// - [`CdrError::AuthStrengthMismatch`] when the session claims a stronger authorisation than
    ///   its signed record supports.
    /// - [`CdrError::DirectionMismatch`] when the signed register counts the other direction.
    /// - [`CdrError::DoesNotConserve`] when the periods do not sum to the total.
    /// - The errors of [`Cdr::rerated_with`] when a tariff was given.
    pub fn build(self) -> Result<Cdr, CdrError> {
        let key = self.key.ok_or(CdrError::NoKey)?;

        // A session that claims Plug & Charge while its signed record reports a bare RFID UID
        // contradicts itself. The signed statement is the one that counts.
        if let Some(evidence) = &self.evidence {
            // The energy comes from the session's meter series. Without this check a record could
            // be priced on a register that failed verification.
            if !evidence.energy_billable {
                return Err(CdrError::EnergyNotBillable);
            }

            let ceiling = self.auth_path.strongest_plausible_level();
            if evidence.identification_strength > ceiling {
                return Err(CdrError::AuthStrengthMismatch {
                    claimed: self.auth_path,
                    ceiling,
                    signed: evidence.identification_strength,
                });
            }

            // Import and export never net. `[OCMF Tab. 25]` reserves `B*` for import and `C*` for
            // export, so a draw claimed over a `C2` register is energy the car fed back.
            if let Some(signed) = evidence.direction
                && signed != self.split.direction
            {
                return Err(CdrError::DirectionMismatch {
                    claimed: self.split.direction,
                    signed,
                });
            }
        }

        // A period is reported under its settlement slot and runs over the part of the slot the
        // meter covered: with readings from 10:07, slot 10:00 and window 10:07–10:15.
        //
        // The window comes from the split and not from the session's own bounds. A station can
        // authorise at 10:00 and send its first meter value at 10:20, and those twenty minutes were
        // not measured.
        let (started_at, ended_at) = (self.started_at, self.ended_at);
        let activities = &self.activities;
        let mut periods: Vec<ChargingPeriod> = self
            .split
            .slots
            .iter()
            .enumerate()
            .map(|(index, slot)| ChargingPeriod {
                quarter_hour: slot.quarter_hour,
                start: slot.from,
                end: slot.to,
                energy: slot.energy,
                activity: activities.get(index).copied().unwrap_or(Activity::Charging),
                provenance: slot.provenance,
            })
            .collect();

        // The parts of the window without readings, worked out in `from_session`.
        periods.extend(self.unmetered);
        periods.sort_by_key(|p| p.start);

        let mut cdr = Cdr {
            key,
            reservation: self.reservation,
            session_id: self.session_id,
            evse_id: self.evse_id,
            started_at,
            ended_at,
            auth_path: self.auth_path,
            authorization_reference: self.authorization_reference,
            periods,
            total_energy: self.split.total,
            direction: self.split.direction,
            clock: self.clock,
            evidence: self.evidence,
            cost: None,
            supersedes: self.supersedes,
        };

        // The split conserves by construction, so this can only fail if the
        // mapping above lost a slot. Checking anyway is the difference between
        // finding that here and finding it in a partner's reconciliation.
        if !cdr.conserves() {
            return Err(CdrError::DoesNotConserve {
                periods: cdr.periods.iter().map(|p| p.energy).sum::<Energy>(),
                total: cdr.total_energy,
            });
        }

        if let Some(tariff) = self.tariff {
            cdr.cost = Some(priced(&cdr, tariff)?);
        }

        Ok(cdr)
    }
}

/// Price a record with a tariff, after every check that stands between a session and a price.
///
/// The one place a `Cost` is made, for records built here and for partners' records re-rated
/// with [`Cdr::rerated_with`].
///
/// # Errors
///
/// Those of [`Cdr::rerated_with`].
fn priced(cdr: &Cdr, tariff: &Tariff) -> Result<Cost, CdrError> {
    // The driver supplies on this record: a price for a draw would charge them
    // for what they delivered. See [`crate::FeedBackCredit`].
    if cdr.direction == Direction::Export {
        return Err(CdrError::FedBackNotPriced);
    }
    // Evidence that is present and failed is refused here too, because a partner's record never
    // passed the builder. Evidence that is absent passes: `validate` reports it, and the billing
    // layer decides.
    if let Some(evidence) = &cdr.evidence
        && !evidence.energy_billable
    {
        return Err(CdrError::EnergyNotBillable);
    }

    if !tariff.covers(cdr.started_at) {
        return Err(CdrError::TariffNotInForce {
            tariff_id: tariff.id.to_string(),
            at: cdr.started_at,
            valid_from: tariff.valid_from,
            valid_until: tariff.valid_until,
        });
    }

    // A record is priced by one version. A `TX=T` the meter signed inside the session says that
    // two prices applied, and billing either would contradict a signed statement. Most stations
    // never send the marker, so its absence says nothing.
    if let Some(evidence) = &cdr.evidence
        && let Some(&at) = evidence
            .tariff_changes
            .iter()
            .find(|&&at| at > cdr.started_at && at < cdr.ended_at)
    {
        return Err(CdrError::SignedTariffChangeInsideSession {
            at,
            on_settlement_boundary: QuarterHour::is_boundary(at),
        });
    }

    // A span the clock cannot resolve may not be billed `[REA 6-A §3.1]`. The rating drops that
    // line only, with a note: a thirty-second wait before a charge must not make the energy
    // unbillable.
    let chargeable = cdr.chargeable()?;
    let rated = emob_tariff::rate(tariff, &chargeable);

    // This asks what the record charges for, not what the tariff mentions. A thirty-minute session
    // under a tariff whose occupancy fee begins after four hours charges no duration and must not
    // be refused. [`crate::validate()`] applies the same rule.
    for dimension in charged_durations(&rated) {
        // `[OCMF Tab. 19]` states how far the station's clock can be trusted, and
        // `[OCMF Tab. 7, EF]` flags a time as unusable. The energy is unaffected, so a tariff per
        // kWh still works.
        if let Some(evidence) = &cdr.evidence
            && !evidence.duration_billable
        {
            return Err(CdrError::DurationNotBillable { dimension });
        }
    }

    // Not checked against the evidence: no meter measures a reservation. It rests on the
    // operator's own record of when the point was held.
    let reservation = cdr
        .reservation
        .as_ref()
        .map(|held| emob_tariff::rate_reservation(tariff, held));

    Ok(Cost {
        tariff_id: tariff.id.clone(),
        tariff_fingerprint: tariff.fingerprint(),
        rated,
        reservation,
    })
}

/// The time dimensions a rating charged for, in the order `[AFIR Art. 5(4)]` prescribes. Read
/// off the rated lines, not off the tariff.
fn charged_durations(rated: &Rated) -> Vec<Dimension> {
    [Dimension::Time, Dimension::ParkingTime]
        .into_iter()
        .filter(|&dimension| !rated.base_quantity_for(dimension).is_zero())
        .collect()
}

/// The part of a session window the meter series does not cover, as periods that moved no
/// energy.
///
/// It is cut at the settlement boundaries and at every state change of the session. Whether a
/// piece was charging is asked of [`Session::charging_throughout`]: a station can stop sending
/// `MeterValues` while the session still says `Charging`, and that silence is not occupancy.
/// `Pending` and `Ended` are connected and not charging, which the fee is for
/// `[AFIR Art. 5(4)]`.
///
/// The energy is `ZERO` and [`Provenance::Interpolated`], because the zero is assumed from the
/// absence of readings.
fn unmetered_periods(
    session: &Session,
    from: time::OffsetDateTime,
    to: time::OffsetDateTime,
) -> Vec<ChargingPeriod> {
    let mut periods = Vec::new();
    if to <= from {
        return periods;
    }

    // The grid boundaries and the session's own transitions, together, in one
    // ascending list — the same construction `emob_session::split` uses, for
    // the same reason: a boundary that changes the answer has to be a cut.
    let mut cuts: Vec<time::OffsetDateTime> = Vec::new();
    let mut slot = QuarterHour::containing(from);
    while slot.start() < to {
        if slot.start() > from {
            cuts.push(slot.start());
        }
        slot = slot.next();
    }
    cuts.extend(
        session
            .history()
            .iter()
            .map(|change| change.at)
            .filter(|at| *at > from && *at < to),
    );
    cuts.sort_unstable();
    cuts.dedup();

    let mut start = from;
    for end in cuts.into_iter().chain(core::iter::once(to)) {
        if end > start {
            periods.push(ChargingPeriod {
                quarter_hour: QuarterHour::containing(start),
                start,
                end,
                energy: Energy::ZERO,
                activity: session
                    .activity_throughout(start, end)
                    .unwrap_or(Activity::Parked),
                provenance: Provenance::Interpolated,
            });
        }
        start = end;
    }
    periods
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_core::{Currency, IdentificationStrength};
    use emob_session::{
        Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session,
    };
    use emob_tariff::{Dimension, PriceComponent, TariffKind};
    use rust_decimal::Decimal;
    use std::str::FromStr;
    use time::macros::datetime;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn kwh(s: &str) -> Energy {
        Energy::from_kwh(dec(s)).unwrap()
    }

    fn at(minute: i64) -> time::OffsetDateTime {
        datetime!(2026-01-02 10:00 +1) + time::Duration::minutes(minute)
    }

    fn party() -> PartyId {
        PartyId::new("DE", "ABC").unwrap()
    }

    fn ended_session() -> Session {
        let mut s = Session::open(
            "s-1".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(15),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::SampleClock,
                    ),
                    MeterReading::new(
                        at(30),
                        kwh("118.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(30), EndReason::Local).unwrap();
        s
    }

    /// The same session, with the car left in the bay for another half hour
    /// after the charge finished — the thirty minutes `[AFIR Art. 5(4)]`'s
    /// occupancy fee is for.
    fn occupied_session() -> Session {
        let mut s = Session::open(
            "s-1".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(30),
                        kwh("118.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.transition_to(emob_session::SessionState::SuspendedByVehicle, at(30))
            .unwrap();
        s.end(at(60), EndReason::Local).unwrap();
        s
    }

    fn evidence(strength: IdentificationStrength) -> EvidenceRef {
        EvidenceRef {
            encoding_method: "OCMF".into(),
            payload_digests: vec![[1u8; 32], [2u8; 32]],
            identification_strength: strength,
            energy_billable: true,
            duration_billable: true,
            direction: Some(Direction::Import),
            compensated_loss: None,
            tariff_changes: Vec::new(),
        }
    }

    fn tariff() -> Tariff {
        Tariff::simple(
            "ad-hoc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
        )
    }

    #[test]
    fn a_cdr_carries_its_arithmetic() {
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .build()
            .unwrap();

        assert_eq!(cdr.periods.len(), 2);
        assert_eq!(cdr.total_energy.to_string(), "18.000 kWh");
        assert!(cdr.conserves());
        assert!(cdr.fully_measured());
        assert_eq!(cdr.duration(), time::Duration::minutes(30));
        assert_eq!(cdr.key.to_string(), "DE*ABC/cdr-1");
    }

    #[test]
    fn a_cdr_carries_its_money_and_it_comes_from_its_own_periods() {
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(evidence(IdentificationStrength::Trusted))
            .rated_with(&tariff())
            .build()
            .unwrap();

        let cost = cdr.cost.as_ref().expect("the CDR was rated");
        assert_eq!(cost.tariff_id.as_str(), "ad-hoc");
        assert_eq!(
            cost.rated.quantity_for(Dimension::Energy),
            cdr.total_energy.kwh(),
            "every kilowatt-hour priced is a kilowatt-hour the record claims"
        );
        // 18.000 kWh at 0.49, gross, with 19 % inside it.
        assert_eq!(cdr.total_cost().unwrap().to_string(), "8.82 EUR");
        assert_eq!(cost.rated.net().to_string(), "7.41 EUR");
        assert_eq!(cost.rated.tax().to_string(), "1.41 EUR");
    }

    #[test]
    fn an_unrated_cdr_has_no_price_rather_than_a_zero_one() {
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .build()
            .unwrap();
        assert!(cdr.cost.is_none());
        assert!(
            cdr.total_cost().is_none(),
            "a record nobody priced costs nothing known, not nothing"
        );
    }

    #[test]
    fn a_period_never_starts_before_the_session_it_belongs_to() {
        // The settlement slot is 10:00; the session began at 10:07. Both facts
        // are true and they are different fields.
        let mut s = Session::open(
            "s-2".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(7),
        );
        s.transition_to(emob_session::SessionState::Charging, at(7))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(7),
                        kwh("100"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(23),
                        kwh("108"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(23), EndReason::Local).unwrap();

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-2".parse().unwrap())
            .build()
            .unwrap();

        assert_eq!(cdr.periods[0].quarter_hour.start(), at(0));
        assert_eq!(cdr.periods[0].start, at(7), "the session began at 10:07");
        assert_eq!(cdr.periods[0].end, at(15));
        assert_eq!(cdr.periods[1].quarter_hour.start(), at(15));
        assert_eq!(cdr.periods[1].start, at(15));
        assert_eq!(cdr.periods[1].end, at(23), "and ended at 10:23");
        assert_eq!(cdr.periods[0].duration(), time::Duration::minutes(8));
    }

    #[test]
    fn a_running_session_cannot_produce_a_cdr() {
        let mut s = ended_session();
        s.ended_at = None;
        assert!(matches!(
            CdrBuilder::from_session(&s, Direction::Import),
            Err(CdrError::SessionNotEnded)
        ));
    }

    #[test]
    fn a_cdr_needs_a_key() {
        assert!(matches!(
            CdrBuilder::from_session(&ended_session(), Direction::Import)
                .unwrap()
                .build(),
            Err(CdrError::NoKey)
        ));
    }

    #[test]
    fn an_overstated_authorisation_is_refused() {
        // The session says ad-hoc, and the signed record claims an assignment by a secure feature,
        // which ad-hoc does not have.
        let err = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(evidence(IdentificationStrength::Secure))
            .build()
            .unwrap_err();

        assert!(matches!(err, CdrError::AuthStrengthMismatch { .. }));
        assert!(
            err.to_string().contains("claims ad-hoc authorisation"),
            "{err}"
        );
    }

    #[test]
    fn under_reporting_is_fine() {
        // A station that reports a weaker assignment than the path could
        // support is being conservative, and that is not a fault.
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(evidence(IdentificationStrength::Hearsay))
            .build()
            .unwrap();
        assert!(cdr.has_evidence());
    }

    #[test]
    fn a_cdr_without_evidence_says_so() {
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .build()
            .unwrap();
        assert!(!cdr.has_evidence());
    }

    #[test]
    fn a_correction_names_what_it_replaces() {
        let original = CdrKey {
            party: party(),
            id: "cdr-1".parse().unwrap(),
        };
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-2".parse().unwrap())
            .supersedes(original.clone())
            .build()
            .unwrap();
        assert_eq!(cdr.supersedes, Some(original));
    }

    #[test]
    fn the_key_is_the_pair_not_the_bare_id() {
        // Two CPOs may each have a CDR called "1".
        let a = CdrKey {
            party: PartyId::new("DE", "ABC").unwrap(),
            id: "1".parse().unwrap(),
        };
        let b = CdrKey {
            party: PartyId::new("DE", "XYZ").unwrap(),
            id: "1".parse().unwrap(),
        };
        assert_ne!(a, b);
    }

    #[test]
    fn interpolated_periods_travel_to_the_recipient() {
        let mut s = Session::open(
            "s-2".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(7),
        );
        s.transition_to(emob_session::SessionState::Charging, at(7))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(7),
                        kwh("100"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(23),
                        kwh("108"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(23), EndReason::Local).unwrap();

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-3".parse().unwrap())
            .build()
            .unwrap();

        assert!(!cdr.fully_measured());
        assert!(cdr.conserves());
        assert!(
            cdr.periods
                .iter()
                .all(|p| p.provenance == Provenance::Interpolated)
        );
    }

    #[test]
    fn the_time_after_the_last_reading_is_occupancy_and_it_gets_billed() {
        // A car finishes charging at 10:30 and is collected at 11:05. The occupancy fee is for
        // those 35 minutes `[AFIR Art. 5(4)]`, which have no reading.
        let mut s = ended_session();
        s.ended_at = Some(at(65));

        let occupancy = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ],
        );

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&occupancy)
            .build()
            .unwrap();

        // Two metered quarter hours, then 10:30–10:45, 10:45–11:00, 11:00–11:05.
        assert_eq!(cdr.periods.len(), 5, "{:?}", cdr.periods);
        assert_eq!(cdr.periods.last().unwrap().end, at(65));
        assert!(
            cdr.periods[2..].iter().all(|p| p.energy.is_zero()),
            "no energy is invented for the time nobody measured"
        );
        assert!(cdr.conserves(), "and the total is untouched");
        assert_eq!(cdr.total_energy.to_string(), "18.000 kWh");

        let rated = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(rated.amount_for(Dimension::Energy), Some(dec("8.82000")));
        // 35 minutes at 6.00 per hour.
        assert_eq!(rated.amount_for(Dimension::ParkingTime), Some(dec("3.50")));
    }

    #[test]
    fn a_taper_is_not_an_occupancy_even_when_it_moved_nothing() {
        // A car at 100 % state of charge can leave a quarter hour at 0.000 kWh while it is still
        // charging. That is not occupancy.
        let mut s = Session::open(
            "s-taper".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(15),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::SampleClock,
                    ),
                    // The taper: fifteen minutes, nothing delivered.
                    MeterReading::new(
                        at(30),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(30), EndReason::Local).unwrap();

        let occupancy = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ],
        );

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&occupancy)
            .build()
            .unwrap();

        assert!(cdr.periods[1].energy.is_zero());
        assert!(
            cdr.periods[1].activity == Activity::Charging,
            "the session says it was charging, and the session is the record of that"
        );
        assert_eq!(
            cdr.cost
                .as_ref()
                .unwrap()
                .rated
                .amount_for(Dimension::ParkingTime),
            None,
            "no occupancy fee for a taper"
        );
    }

    #[test]
    fn a_suspended_slot_is_priced_as_occupancy_and_says_so() {
        // The same zero-energy quarter hour, with the session's history saying connected and not
        // charging.
        let mut s = Session::open(
            "s-parked".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.transition_to(emob_session::SessionState::SuspendedByVehicle, at(15))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(15),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::SampleClock,
                    ),
                    MeterReading::new(
                        at(30),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(30), EndReason::Local).unwrap();

        let occupancy = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ],
        );

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&occupancy)
            .build()
            .unwrap();

        assert_eq!(cdr.periods[1].activity, Activity::Parked);
        // Fifteen minutes at 6.00 an hour.
        assert_eq!(
            cdr.cost
                .as_ref()
                .unwrap()
                .rated
                .amount_for(Dimension::ParkingTime),
            Some(dec("1.50"))
        );
    }

    #[test]
    fn occupancy_is_measured_from_when_charging_stopped_not_from_the_next_quarter() {
        // A car can stop charging inside a quarter hour. The periods are cut there, because the
        // occupancy fee is per minute `[AFIR Art. 5(4)]`.
        let mut s = Session::open(
            "s-taper".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.transition_to(emob_session::SessionState::SuspendedByVehicle, at(20))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(20),
                        kwh("113.000"),
                        Direction::Import,
                        ReadingContext::InterruptionBegin,
                    ),
                    MeterReading::new(
                        at(45),
                        kwh("113.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(45), EndReason::Local).unwrap();

        let occupancy = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ],
        );

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&occupancy)
            .build()
            .unwrap();

        let parked: i64 = cdr
            .periods
            .iter()
            .filter(|p| p.activity != Activity::Charging)
            .map(|p| p.duration().whole_minutes())
            .sum();
        let charged: i64 = cdr
            .periods
            .iter()
            .filter(|p| p.activity == Activity::Charging)
            .map(|p| p.duration().whole_minutes())
            .sum();
        assert_eq!((charged, parked), (20, 25));

        let rated = &cdr.cost.as_ref().unwrap().rated;
        // Twenty-five minutes at 6.00 an hour, computed from the seconds.
        assert_eq!(rated.amount_for(Dimension::ParkingTime), Some(dec("2.50")));
        assert_eq!(rated.base_quantity_for(Dimension::ParkingTime), dec("1500"));
        assert!(rated.lines_reconcile());
        assert!(cdr.conserves());

        // The market side still sees one entry per Messperiode `[A6 §IV.1]`.
        let market = s.split(Direction::Import).unwrap().market_series();
        assert_eq!(market.len(), 3, "10:15, 10:30, 10:45");
    }

    #[test]
    fn a_gap_the_session_calls_charging_is_not_billed_as_occupancy() {
        // A station that goes quiet while its session still says `Charging` leaves a stretch
        // nothing measured. That silence is not occupancy.
        let mut s = Session::open(
            "s-quiet".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(30),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::SampleClock,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        // Suspended at 10:50, twenty minutes after the meter last spoke, and
        // collected at 11:05.
        s.transition_to(emob_session::SessionState::SuspendedByVehicle, at(50))
            .unwrap();
        s.end(at(65), EndReason::Local).unwrap();

        let occupancy = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ],
        );

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&occupancy)
            .build()
            .unwrap();

        // 10:30–10:45 and 10:45–10:50 are unmetered and the session says
        // charging; 10:50–11:00 and 11:00–11:05 are unmetered and suspended.
        let unmetered: Vec<(i64, i64, bool)> = cdr
            .periods
            .iter()
            .filter(|p| p.start >= at(30))
            .map(|p| {
                (
                    (p.start - at(0)).whole_minutes(),
                    (p.end - at(0)).whole_minutes(),
                    p.activity == Activity::Charging,
                )
            })
            .collect();
        assert_eq!(
            unmetered,
            vec![
                (30, 45, true),
                (45, 50, true),
                (50, 60, false),
                (60, 65, false)
            ],
            "the cut lands on the state change as well as on the grid"
        );

        // Fifteen minutes of occupancy, not thirty-five: the twenty minutes the
        // session called charging are not a fee.
        let rated = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(rated.base_quantity_for(Dimension::ParkingTime), dec("900"));
        assert_eq!(rated.amount_for(Dimension::ParkingTime), Some(dec("1.50")));
        assert!(cdr.conserves());
        assert!(
            crate::validate(&cdr).is_settleable(),
            "{:?}",
            crate::validate(&cdr).findings
        );
    }

    #[test]
    fn a_session_wider_than_its_readings_claims_no_measurement_it_does_not_have() {
        // The station authorises at 10:00 and sends its first meter value at 10:20. The first
        // period must not claim energy from 10:15, and the twenty minutes before it are connected
        // and not charging: the session stays `Pending` until the transaction's register opens.
        let mut s = Session::open(
            "s-late".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(20))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(20),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(50),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(50), EndReason::Local).unwrap();

        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .build()
            .unwrap();

        // 10:00–10:15 and 10:15–10:20 are occupancy; the metered periods start
        // at 10:20 exactly.
        assert_eq!(cdr.periods[0].start, at(0));
        assert!(
            cdr.periods
                .iter()
                .take(2)
                .all(|p| p.activity != Activity::Charging)
        );
        let first_metered = cdr
            .periods
            .iter()
            .find(|p| !p.energy.is_zero())
            .expect("a metered period");
        assert_eq!(
            first_metered.start,
            at(20),
            "no period claims energy it was not measured for"
        );
        assert_eq!(cdr.periods.first().unwrap().start, cdr.started_at);
        assert_eq!(cdr.periods.last().unwrap().end, cdr.ended_at);
        assert!(cdr.conserves());
        assert!(
            crate::validate(&cdr).is_settleable(),
            "{:?}",
            crate::validate(&cdr).findings
        );
    }

    #[test]
    fn energy_in_a_slot_the_session_calls_suspended_is_refused() {
        // The meter and the state machine contradict each other, so the record is refused.
        let mut s = Session::open(
            "s-3".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.transition_to(emob_session::SessionState::SuspendedByVehicle, at(15))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    // The register had not moved when the session paused…
                    MeterReading::new(
                        at(15),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::SampleClock,
                    ),
                    // Ten kilowatt-hours crossed the meter between 10:15 and 10:30, measured at
                    // both ends, without any charging time.
                    MeterReading::new(
                        at(30),
                        kwh("110.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(30), EndReason::Local).unwrap();

        let err = CdrBuilder::from_session(&s, Direction::Import).unwrap_err();
        assert!(
            matches!(err, CdrError::EnergyWhileNotCharging { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("records as suspended"), "{err}");
    }

    #[test]
    fn the_ordinary_ocpp_201_shape_builds_and_prices_the_wait_as_occupancy() {
        // `TransactionEvent(Started)` with `chargingState = EVConnected` and a `Transaction.Begin`
        // reading; `Charging` thirty seconds later without a reading; `Sample.Clock` at the quarter
        // hour; `Ended` at 10:40. This is the common shape of a 2.0.1 transaction and must build.
        let charging_from = at(0) + time::Duration::seconds(30);
        let mut s = Session::open(
            "s-201".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::SuspendedByVehicle, at(0))
            .unwrap();
        s.transition_to(emob_session::SessionState::Charging, charging_from)
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(15),
                        kwh("105.000"),
                        Direction::Import,
                        ReadingContext::SampleClock,
                    ),
                    MeterReading::new(
                        at(40),
                        kwh("115.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(at(40), EndReason::Local).unwrap();

        let occupancy = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ],
        );
        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-201".parse().unwrap())
            .rated_with(&occupancy)
            .build()
            .expect("the ordinary 2.0.1 transaction shape builds");

        // The thirty seconds before the charge began moved nothing and were
        // not charging: occupancy, not charging time, and no invented energy.
        let wait = &cdr.periods[0];
        assert_eq!((wait.start, wait.end), (at(0), charging_from));
        assert!(wait.energy.is_zero());
        assert_eq!(
            wait.activity,
            Activity::Parked,
            "EVConnected is connected and not charging"
        );
        assert_eq!(cdr.periods[1].activity, Activity::Charging);
        assert!(cdr.conserves());
        assert_eq!(cdr.total_energy.to_string(), "15.000 kWh");

        let rated = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(rated.amount_for(Dimension::Energy), Some(dec("7.35000")));
        // Thirty seconds is below the sixty the regulation's cap resolves, so
        // the occupancy line goes and the record says why `[REA 6-A §3.1]` —
        // rather than the kilowatt-hours going with it.
        assert_eq!(rated.amount_for(Dimension::ParkingTime), None);
        assert!(rated.reasons().any(|r| r.contains("REA 6-A")));
        assert!(crate::validate(&cdr).is_settleable());

        // A station whose type approval states a ten-second clock bills it:
        // thirty seconds at 6.00 an hour.
        let precise = ClockResolution::stated(time::Duration::seconds(10)).unwrap();
        let cdr = CdrBuilder::from_session(&s, Direction::Import)
            .unwrap()
            .key(party(), "cdr-201".parse().unwrap())
            .clock(precise)
            .rated_with(&occupancy)
            .build()
            .unwrap();
        let rated = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(rated.amount_for(Dimension::ParkingTime), Some(dec("0.05")));
    }

    #[test]
    fn readings_that_outlast_the_session_are_refused_rather_than_clamped() {
        // OCPP delivers `MeterValues` asynchronously, so a `StopTransaction` can carry a time
        // before the last reading. The builder refuses what `validate` blocks.
        let mut s = Session::open(
            "s-late".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        at(60),
                        kwh("118.000"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        // The transaction closed half an hour before the last reading.
        s.end(at(30), EndReason::Local).unwrap();

        let err = CdrBuilder::from_session(&s, Direction::Import).unwrap_err();
        assert!(
            matches!(err, CdrError::ReadingsOutsideSession { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("would invent one"));

        // The mirror image: a reading from before the session opened.
        let mut early = Session::open(
            "s-early".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(10),
        );
        early
            .transition_to(emob_session::SessionState::Charging, at(10))
            .unwrap();
        early
            .attach_series(
                MeterSeries::new(
                    Direction::Import,
                    vec![
                        MeterReading::new(
                            at(0),
                            kwh("100.000"),
                            Direction::Import,
                            ReadingContext::TransactionBegin,
                        ),
                        MeterReading::new(
                            at(30),
                            kwh("118.000"),
                            Direction::Import,
                            ReadingContext::TransactionEnd,
                        ),
                    ],
                )
                .unwrap(),
            )
            .unwrap();
        early.end(at(30), EndReason::Local).unwrap();

        assert!(matches!(
            CdrBuilder::from_session(&early, Direction::Import),
            Err(CdrError::ReadingsOutsideSession { .. })
        ));
    }

    #[test]
    fn every_record_this_builder_emits_passes_its_own_validator() {
        // The builder never emits what the validator blocks.
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .build()
            .unwrap();

        let report = crate::validate(&cdr);
        assert!(
            report
                .blocking()
                .all(|f| matches!(f, crate::Finding::EnergyNotBillable)),
            "the builder emitted a record it would refuse: {:?}",
            report.blocking().collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_draw_over_an_export_register_is_refused() {
        // `[OCMF Tab. 25]` reserves `C*` for export, so a record claiming a draw over one is energy
        // the car fed back.
        let mut discharge = evidence(IdentificationStrength::Trusted);
        discharge.direction = Some(Direction::Export);

        let err = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(discharge)
            .build()
            .unwrap_err();
        assert!(matches!(err, CdrError::DirectionMismatch { .. }), "{err}");
        assert!(err.to_string().contains("never net"));
    }

    #[test]
    fn a_register_the_verifier_could_not_classify_makes_no_claim() {
        // Not import by default: a record whose OBIS code the verifier does not
        // recognise simply does not state a direction, and the CDR is free to.
        let mut unclassified = evidence(IdentificationStrength::Trusted);
        unclassified.direction = None;

        assert!(
            CdrBuilder::from_session(&ended_session(), Direction::Import)
                .unwrap()
                .key(party(), "cdr-1".parse().unwrap())
                .evidence(unclassified)
                .build()
                .is_ok()
        );
    }

    #[test]
    fn a_time_priced_tariff_is_refused_when_the_clock_cannot_be_defended() {
        // `[OCMF Tab. 19]` says how far the station's clock can be trusted, and an occupancy fee
        // per minute bills a duration `[AFIR Art. 5(4)]`.
        let mut unsynchronised = evidence(IdentificationStrength::Trusted);
        unsynchronised.duration_billable = false;

        let occupancy = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![
                PriceComponent::new(Dimension::Energy, dec("0.49")),
                PriceComponent::new(Dimension::ParkingTime, dec("6.00")),
            ],
        );

        let err = CdrBuilder::from_session(&occupied_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(unsynchronised.clone())
            .rated_with(&occupancy)
            .build()
            .unwrap_err();
        assert!(matches!(err, CdrError::DurationNotBillable { .. }), "{err}");
        assert!(err.to_string().contains("price this session per kWh"));

        // The check asks what the record bills, not what the tariff mentions: a session without
        // occupancy under the same tariff is not refused.
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(unsynchronised.clone())
            .rated_with(&occupancy)
            .build()
            .unwrap();
        assert_eq!(cdr.total_cost().unwrap().to_string(), "8.82 EUR");

        // The energy is unaffected: the same session on a per-kWh tariff builds and prices.
        let energy_only = Tariff::simple(
            "ad-hoc-dc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
        );
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(unsynchronised)
            .rated_with(&energy_only)
            .build()
            .unwrap();
        assert_eq!(cdr.total_cost().unwrap().to_string(), "8.82 EUR");
    }

    #[test]
    fn a_session_whose_readings_span_it_gains_no_occupancy_periods() {
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .build()
            .unwrap();
        assert_eq!(cdr.periods.len(), 2);
        assert_eq!(cdr.periods[0].start, cdr.started_at);
        assert_eq!(cdr.periods.last().unwrap().end, cdr.ended_at);
    }

    /// A session too short for a conforming clock to resolve.
    fn brief_session() -> Session {
        let mut s = Session::open(
            "s-brief".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        s.transition_to(emob_session::SessionState::Charging, at(0))
            .unwrap();
        let thirty_seconds = at(0) + time::Duration::seconds(30);
        s.attach_series(
            MeterSeries::new(
                Direction::Import,
                vec![
                    MeterReading::new(
                        at(0),
                        kwh("100.000"),
                        Direction::Import,
                        ReadingContext::TransactionBegin,
                    ),
                    MeterReading::new(
                        thirty_seconds,
                        kwh("100.400"),
                        Direction::Import,
                        ReadingContext::TransactionEnd,
                    ),
                ],
            )
            .unwrap(),
        )
        .unwrap();
        s.end(thirty_seconds, EndReason::Local).unwrap();
        s
    }

    #[test]
    fn a_record_whose_chain_did_not_verify_cannot_be_re_rated_either() {
        // `rerated_with` applies the evidence check too, because `from_ocpi` assembles a partner's
        // `Cdr` without the builder.
        let good = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(evidence(IdentificationStrength::Trusted))
            .build()
            .unwrap();
        assert!(
            good.cost.is_none(),
            "built unrated, as the EMP path receives it"
        );

        let mut forged = good.clone();
        forged.evidence.as_mut().unwrap().energy_billable = false;
        let err = forged.rerated_with(&tariff()).unwrap_err();
        assert!(matches!(err, CdrError::EnergyNotBillable), "{err}");

        // A record whose chain held up re-rates.
        assert!(good.rerated_with(&tariff()).is_ok());

        // Evidence that is absent does not block a price here: the billing layer decides, and
        // `validate` reports it.
        let mut unsigned = good.clone();
        unsigned.evidence = None;
        assert!(unsigned.rerated_with(&tariff()).is_ok());
    }

    #[test]
    fn evidence_that_is_present_and_failed_is_worse_than_evidence_that_is_absent() {
        // A CDR's energy comes from the session's meter series, so failed evidence has to block it.
        let mut failed = evidence(IdentificationStrength::Trusted);
        failed.energy_billable = false;

        let err = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(failed)
            .rated_with(&tariff())
            .build()
            .unwrap_err();

        assert!(matches!(err, CdrError::EnergyNotBillable), "{err}");
        assert!(err.to_string().contains("does not verify does not bill"));

        // A record with no evidence still builds: the billing layer decides.
        assert!(
            CdrBuilder::from_session(&ended_session(), Direction::Import)
                .unwrap()
                .key(party(), "cdr-1".parse().unwrap())
                .rated_with(&tariff())
                .build()
                .is_ok()
        );
    }

    #[test]
    fn a_span_the_clock_cannot_resolve_is_not_billed_for_time() {
        // "Messwerte unterhalb der kürzest möglichen Zeitspanne werden nicht für Abrechnungszwecke
        // verwendet" `[REA 6-A §3.1]`: thirty seconds are not billed per minute.
        let by_the_minute = Tariff::simple(
            "ad-hoc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Time, dec("6.00"))],
        );

        let cdr = CdrBuilder::from_session(&brief_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&by_the_minute)
            .build()
            .expect("the record builds; the line it may not bill is dropped");

        let rated = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(rated.amount_for(Dimension::Time), None);
        assert_eq!(cdr.total_cost().unwrap().to_string(), "0.00 EUR");
        assert!(
            rated.reasons().any(|r| r.contains("REA 6-A")),
            "{:?}",
            rated.notes
        );

        // The energy is genuinely unaffected.
        let per_kwh = Tariff::simple(
            "ad-hoc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Energy, dec("0.49"))],
        );
        let cdr = CdrBuilder::from_session(&brief_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&per_kwh)
            .build()
            .unwrap();
        assert_eq!(cdr.total_cost().unwrap().to_string(), "0.20 EUR");
    }

    #[test]
    fn a_station_whose_clock_is_better_than_the_worst_case_may_say_so() {
        // The default is the regulation's cap, because a platform that has not
        // read the type approval has not been told the device is better than
        // the worst case it permits. One that has, says so.
        let by_the_minute = Tariff::simple(
            "ad-hoc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(Dimension::Time, dec("6.00"))],
        );
        let precise = emob_core::ClockResolution::stated(time::Duration::seconds(10)).unwrap();

        let cdr = CdrBuilder::from_session(&brief_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .clock(precise)
            .rated_with(&by_the_minute)
            .build()
            .unwrap();

        // Thirty seconds at 6.00 an hour.
        assert_eq!(cdr.total_cost().unwrap().to_string(), "0.05 EUR");
    }

    #[test]
    fn a_signed_tariff_change_inside_the_session_is_refused() {
        // `[OCMF Tab. 7, TX=T]` marks a tariff change. A CDR is priced by the one version in force
        // when the session started `[AFIR Art. 5(4)]`, so a change signed inside the session is
        // refused.
        let mut signed = evidence(IdentificationStrength::Trusted);
        signed.tariff_changes = vec![at(15)];

        let err = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(signed.clone())
            .rated_with(&tariff())
            .build()
            .unwrap_err();
        assert!(
            matches!(err, CdrError::SignedTariffChangeInsideSession { .. }),
            "{err}"
        );
        assert!(err.to_string().contains("TX=T"), "{err}");
        assert!(
            !err.to_string().contains("settlement-period boundary"),
            "10:15 is a boundary, so the metrology rule is not the objection: {err}"
        );

        // One that lands mid-period says that too `[PTB-A 50.7 §3.1.7.2]`.
        let mut off_grid = evidence(IdentificationStrength::Trusted);
        off_grid.tariff_changes = vec![at(20)];
        let err = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(off_grid)
            .rated_with(&tariff())
            .build()
            .unwrap_err();
        assert!(err.to_string().contains("PTB-A 50.7"), "{err}");

        // A change at the session's own edges is not inside it.
        let mut edges = evidence(IdentificationStrength::Trusted);
        edges.tariff_changes = vec![at(0), at(30)];
        assert!(
            CdrBuilder::from_session(&ended_session(), Direction::Import)
                .unwrap()
                .key(party(), "cdr-1".parse().unwrap())
                .evidence(edges)
                .rated_with(&tariff())
                .build()
                .is_ok()
        );

        // An unrated record has no price for the marker to contradict.
        assert!(
            CdrBuilder::from_session(&ended_session(), Direction::Import)
                .unwrap()
                .key(party(), "cdr-1".parse().unwrap())
                .evidence(signed)
                .build()
                .is_ok()
        );
    }

    #[test]
    fn the_cable_loss_the_meter_compensated_reaches_the_record() {
        // `[OCMF Tab. 7, CL]` states how much of the register is cable. The customer is entitled to
        // know it `[REA 6-A §3.2]`.
        let mut with_loss = evidence(IdentificationStrength::Trusted);
        with_loss.compensated_loss = Some(kwh("0.150"));

        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .evidence(with_loss)
            .rated_with(&tariff())
            .build()
            .unwrap();

        assert_eq!(
            cdr.evidence.as_ref().unwrap().compensated_loss,
            Some(kwh("0.150"))
        );
        // Nothing is subtracted: the compensation is already inside the
        // register the session billed.
        assert_eq!(cdr.total_energy.to_string(), "18.000 kWh");
        assert!(crate::validate(&cdr).is_settleable());
    }

    #[test]
    fn a_record_names_the_tariff_that_priced_it_by_content() {
        // A tariff id can be reused. The fingerprint tells a receiving party whether it holds the
        // tariff that produced the total.
        let priced = tariff();
        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&priced)
            .build()
            .unwrap();

        assert!(cdr.was_priced_with(&priced));

        // The same id, one price edited in place — the case an id cannot see.
        let mut edited = tariff();
        edited.elements[0].components[0].price = dec("0.59");
        assert_eq!(edited.id, priced.id);
        assert!(
            !cdr.was_priced_with(&edited),
            "an in-place edit keeps the id and is a different tariff"
        );

        let cost = cdr.cost.as_ref().unwrap();
        assert_eq!(cost.tariff_fingerprint, priced.fingerprint());
        assert_eq!(cost.tariff_fingerprint.to_string().len(), 64);
    }

    #[test]
    fn the_version_in_force_when_the_session_started_is_the_one_that_governs() {
        // `[AFIR Art. 5(4)]`: the price must be known to the driver "before
        // they initiate a recharging session", so a change mid-session does
        // not reach back into it.
        let session = ended_session();
        let old = tariff().valid_between(None, Some(at(15)));
        let new_ = {
            let mut t = tariff();
            t.elements[0].components[0].price = dec("0.99");
            t.valid_between(Some(at(15)), None)
        };
        let history = emob_tariff::TariffHistory::new(vec![old, new_]).unwrap();

        // The session runs 10:00–10:30 and the price changed at 10:15; the
        // tariff in force at 10:00 is the one the driver was shown.
        let cdr = CdrBuilder::from_session(&session, Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with_history(&history)
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(cdr.total_cost().unwrap().to_string(), "8.82 EUR");
    }

    #[test]
    fn a_tariff_that_was_not_in_force_cannot_have_priced_the_session() {
        let future = tariff().valid_between(Some(at(600)), None);
        let err = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&future)
            .build()
            .unwrap_err();

        assert!(matches!(err, CdrError::TariffNotInForce { .. }), "{err}");
        assert!(err.to_string().contains("before the session starts"));
    }

    #[test]
    fn a_gap_in_a_price_history_is_reported_rather_than_guessed() {
        let history = emob_tariff::TariffHistory::new(vec![
            tariff().valid_between(None, Some(at(-60))),
            tariff().valid_between(Some(at(600)), None),
        ])
        .unwrap();

        let err = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with_history(&history)
            .unwrap_err();

        assert!(matches!(err, CdrError::NoTariffInForce { .. }), "{err}");
        assert!(err.to_string().contains("guessing a price is not a fix"));
    }

    #[test]
    fn a_tiered_tariff_prices_a_cdr_slot_by_slot() {
        // The reason the CDR hands its own periods to the rating: the quarter
        // hours that conserve energy are the periods that carry the tiers.
        let tiered = Tariff {
            id: "tiered".parse().unwrap(),
            currency: Currency::EUR,
            kind: TariffKind::AdHoc,
            time_zone: emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            tax_included: emob_tariff::TaxIncluded::Yes,
            elements: vec![
                emob_tariff::TariffElement {
                    components: vec![PriceComponent::new(Dimension::Energy, dec("0.39"))],
                    restrictions: emob_tariff::Restrictions {
                        max_kwh: Some(dec("10")),
                        ..emob_tariff::Restrictions::default()
                    },
                },
                emob_tariff::TariffElement::unrestricted(vec![PriceComponent::new(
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

        let cdr = CdrBuilder::from_session(&ended_session(), Direction::Import)
            .unwrap()
            .key(party(), "cdr-1".parse().unwrap())
            .rated_with(&tiered)
            .build()
            .unwrap();

        let rated = &cdr.cost.as_ref().unwrap().rated;
        assert_eq!(rated.lines.len(), 2, "{:?}", rated.lines);
        // The 10:00 slot moved 10 kWh at 0.39; the 10:15 slot the other 8 at
        // 0.59, because by then ten had already been delivered.
        assert_eq!(rated.lines[0].quantity, dec("10.000"));
        assert_eq!(rated.lines[0].unit_price, dec("0.39"));
        assert_eq!(rated.lines[1].quantity, dec("8.000"));
        assert_eq!(rated.lines[1].unit_price, dec("0.59"));
        assert_eq!(
            rated.quantity_for(Dimension::Energy),
            cdr.total_energy.kwh()
        );
    }
}
