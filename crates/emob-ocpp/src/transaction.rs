//! An OCPP transaction, assembled into the session this workspace bills.
//!
//! | Fact | Source | Why not the other |
//! |---|---|---|
//! | The register, and its scale | the signed record | OCPP's numeric fields are telemetry |
//! | When the transaction opened and closed | the OCPP events | OCMF's clock is often `I`, informative `[OCMF Tab. 19]` |
//! | Whether the vehicle was charging or only connected | the OCPP events | the meter cannot tell a taper from an occupancy `[AFIR Art. 5(4)]` |
//! | Whether a reading landed on a clock boundary | the OCPP `ReadingContext` | the record does not say why it was taken |
//!
//! # Suspensions the meter signed
//!
//! `[OCMF Tab. 7, TX]` defines `S`, "Suspended = Transaction active, but currently not
//! charging". A station may use it "optionally", so its absence says nothing. Where it is
//! present and contradicts the protocol, [`Assembled::charging_disagreements`] reports it.
//!
//! # Retries
//!
//! A `MeterValues.req` without a timely confirmation is sent again, and the same record arrives
//! twice. Records are de-duplicated by the digest of the signed bytes. Two records with the
//! same counter and different content are both kept, so that the chain reports them.

use emob_core::{Activity, Direction, Energy, EvseId, SessionId};
use emob_session::{
    Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
};
use ocmf::{Record, RecordBuf};

use ocpp_kit::metering::SignedMeterValue;

use crate::error::SeamError;

/// One signed record together with the OCPP reading context it arrived under. The context makes
/// a settlement slot *measured* rather than interpolated, so it stays with its record.
type Delivered = (RecordBuf, Option<String>);

/// Why a station sent a transaction event `[OCPP 2.0.1 Part 2, TransactionEventEnumType]`. OCPP
/// 1.6 has `StartTransaction`, `MeterValues` and `StopTransaction` for the same three.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum EventKind {
    /// The transaction opened.
    Started,
    /// Something happened during it — a periodic sample, a clock-aligned one,
    /// a state change.
    Updated,
    /// The transaction closed.
    Ended,
}

/// One signed meter value, and the context the sample around it named.
///
/// The same shape as [`ocpp_kit::csms::events::SignedReading`], which does not implement
/// `Serialize`/`Deserialize`. A `TransactionEvent` has to be persisted for crash recovery.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SignedReading {
    /// The signed record, exactly as it arrived.
    pub value: SignedMeterValue,
    /// The sample's `context`, such as `Transaction.Begin` or `Sample.Clock`, when it named one.
    /// `Sample.Clock` makes a settlement slot measured.
    pub context: Option<String>,
}

impl SignedReading {
    /// A reading in a context.
    #[must_use]
    pub const fn new(value: SignedMeterValue, context: Option<String>) -> Self {
        Self { value, context }
    }
}

impl From<ocpp_kit::csms::events::SignedReading> for SignedReading {
    fn from(reading: ocpp_kit::csms::events::SignedReading) -> Self {
        Self::new(reading.value, reading.context)
    }
}

/// One event a CSMS received about a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TransactionEvent {
    /// Which kind.
    pub kind: EventKind,
    /// When the station says it happened.
    #[cfg_attr(feature = "serde", serde(with = "time::serde::rfc3339"))]
    pub at: time::OffsetDateTime,
    /// The signed values it carried, if any.
    pub signed: Vec<SignedReading>,
    /// What the station reports the session was doing at this point.
    ///
    /// OCPP 2.x states it as `chargingState`, 1.6 through `SuspendedEV` and `SuspendedEVSE` status
    /// notifications. The occupancy fee needs it `[AFIR Art. 5(4)]`, and the meter does not know
    /// it.
    ///
    /// `None` changes nothing: a clock-aligned reading during a suspension does not end the
    /// suspension. A transaction that never says is one that charged throughout. See
    /// [`crate::kit::activity_from`].
    #[cfg_attr(feature = "serde", serde(default))]
    pub activity: Option<Activity>,
    /// Why the transaction stopped, on an [`EventKind::Ended`] event.
    pub stopped_because: Option<EndReason>,
    /// The export register the protocol reported beside the signed values. Telemetry, and never
    /// paid for: it shows a discharge that no meter signed. See [`Transaction::discharge`].
    #[cfg_attr(
        feature = "serde",
        serde(default, skip_serializing_if = "Option::is_none")
    )]
    pub unsigned_export: Option<Energy>,
}

/// What a transaction fed back.
#[derive(Debug, Clone, PartialEq)]
pub enum Discharge {
    /// Nothing.
    None,
    /// The session of the export register the meter signed, with its records.
    Signed(Box<Assembled>),
    /// The protocol reports a discharge and no record signs it. Nothing may be
    /// paid for it `[MessEG §33]`, and it may not go unseen either.
    Unsigned(Energy),
}

impl TransactionEvent {
    /// An opening event.
    #[must_use]
    pub fn started(at: time::OffsetDateTime, signed: Vec<SignedReading>) -> Self {
        Self {
            kind: EventKind::Started,
            at,
            signed,
            activity: None,
            stopped_because: None,
            unsigned_export: None,
        }
    }

    /// An event during the transaction.
    #[must_use]
    pub fn updated(at: time::OffsetDateTime, signed: Vec<SignedReading>) -> Self {
        Self {
            kind: EventKind::Updated,
            at,
            signed,
            activity: None,
            stopped_because: None,
            unsigned_export: None,
        }
    }

    /// A closing event.
    #[must_use]
    pub fn ended(at: time::OffsetDateTime, signed: Vec<SignedReading>, reason: EndReason) -> Self {
        Self {
            kind: EventKind::Ended,
            at,
            signed,
            activity: None,
            stopped_because: Some(reason),
            unsigned_export: None,
        }
    }

    /// The same event, with the station reporting that energy is flowing.
    #[must_use]
    pub const fn charging(mut self) -> Self {
        self.activity = Some(Activity::Charging);
        self
    }

    /// The same event, with the station reporting the vehicle connected and no longer asking for
    /// power: the occupancy `[AFIR Art. 5(4)]` prices.
    #[must_use]
    pub const fn suspended(mut self) -> Self {
        self.activity = Some(Activity::Parked);
        self
    }

    /// The same event, with the station reporting that it stopped offering
    /// power while the vehicle was still asking — `SuspendedEVSE`.
    ///
    /// Priced by neither time dimension: see [`emob_core::Activity::Withheld`].
    #[must_use]
    pub const fn withheld(mut self) -> Self {
        self.activity = Some(Activity::Withheld);
        self
    }
}

/// An OCPP transaction, as a CSMS holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Transaction {
    /// The station's own transaction identifier.
    pub id: SessionId,
    /// Which point it happened at.
    pub evse_id: EvseId,
    /// How it was authorised, as the CSMS decided it.
    pub authorization: Authorization,
    /// The events, in whatever order they arrived.
    pub events: Vec<TransactionEvent>,
}

/// Where the protocol and the signature disagree about whether the vehicle was charging.
///
/// OCPP's `chargingState` is the operator's own statement; the `S` marker is the meter's:
/// "Suspended = Transaction active, but currently not charging" `[OCMF Tab. 7, TX]`. It is a
/// note, not a refusal. Those minutes are priced differently `[AFIR Art. 5(4)]`, so an operator
/// should look at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargingDisagreement {
    /// The signed record marks the transaction suspended over an interval the
    /// OCPP events say it was charging.
    SignedSuspensionNotInProtocol {
        /// When the signed suspension began.
        from: time::OffsetDateTime,
        /// When it ended.
        to: time::OffsetDateTime,
    },
}

impl core::fmt::Display for ChargingDisagreement {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::SignedSuspensionNotInProtocol { from, to } => write!(
                f,
                "the signed records mark the transaction suspended from {from} to {to} \
                 [OCMF Tab. 7, TX=S] and the OCPP events report it charging: an occupancy fee \
                 prices exactly the minutes the two disagree about, and only one of the accounts \
                 is signed"
            ),
        }
    }
}

/// A transaction turned into the session and the signed records.
#[derive(Debug, Clone, PartialEq)]
pub struct Assembled {
    /// The session, with its meter series taken from the signed records.
    pub session: Session,
    /// Those records, de-duplicated and in the order the meter produced them. They are not
    /// verified: hand them to [`emob_eichrecht::Evidence::assemble`] together with a registry.
    pub records: Vec<RecordBuf>,
    /// How many duplicate records the transport delivered. A retry is normal in OCPP; a high number
    /// points to a bad link.
    pub duplicates_dropped: usize,
    /// Where the protocol and the signature disagree about whether the vehicle was charging. Empty
    /// for a station that never sends `TX=S`, which is optional.
    pub charging_disagreements: Vec<ChargingDisagreement>,
}

impl Transaction {
    /// A transaction with no events yet.
    #[must_use]
    pub const fn new(id: SessionId, evse_id: EvseId, authorization: Authorization) -> Self {
        Self {
            id,
            evse_id,
            authorization,
            events: Vec::new(),
        }
    }

    /// Record an event.
    #[must_use]
    pub fn with(mut self, event: TransactionEvent) -> Self {
        self.events.push(event);
        self
    }

    /// Each record with the OCPP context it arrived under, de-duplicated.
    fn deduplicated_records(&self) -> Result<(Vec<Delivered>, usize), SeamError> {
        // A set, because a long session on a retrying link delivers thousands of records.
        let mut seen: std::collections::BTreeSet<[u8; 32]> = std::collections::BTreeSet::new();
        let mut delivered: Vec<Delivered> = Vec::new();
        let mut duplicates = 0;

        for event in &self.events {
            for reading in &event.signed {
                let owned = record_of(&reading.value)?;
                let digest = owned
                    .record()
                    .map_err(|source| SeamError::BadRecord {
                        detail: source.to_string(),
                    })?
                    .payload_digest();
                if !seen.insert(digest) {
                    duplicates += 1;
                    continue;
                }
                delivered.push((owned, reading.context.clone()));
            }
        }

        // The meter's own sequence, not the transport's. `sort_by_key` is stable, so two records
        // with the same counter keep their arrival order and the chain reports the duplicate
        // counter.
        delivered.sort_by_key(|(record, _)| {
            record
                .record()
                .ok()
                .and_then(|r| r.payload().pagination().map(|p| p.number()))
                .unwrap_or(0)
        });
        Ok((delivered, duplicates))
    }

    /// The energy the signed readings state so far, for a session that still
    /// runs. `None` while they state none, or no billable one.
    #[must_use]
    pub fn energy_so_far(&self, direction: Direction) -> Option<Energy> {
        let (delivered, _) = self.deduplicated_records().ok()?;
        series_from(&delivered, direction).ok()?.total().ok()
    }

    /// What the vehicle fed back: a session of its own, never part of the draw.
    ///
    /// # Errors
    ///
    /// As [`Self::assemble`]: records that state a discharge and do not make a
    /// session of it.
    pub fn discharge(&self) -> Result<Discharge, SeamError> {
        let (delivered, _) = self.deduplicated_records()?;
        let readings = readings_of(&delivered, Direction::Export)?;
        if !readings.is_empty() {
            let total = MeterSeries::new(Direction::Export, readings)?.total()?;
            return Ok(if total.is_zero() {
                Discharge::None
            } else {
                Discharge::Signed(Box::new(self.assemble(Direction::Export)?))
            });
        }
        let reported = || self.events.iter().filter_map(|event| event.unsigned_export);
        Ok(match (reported().min(), reported().max()) {
            (Some(least), Some(most)) if most > least => most
                .difference_from(least)
                .map_or(Discharge::None, Discharge::Unsigned),
            _ => Discharge::None,
        })
    }

    /// Assemble the session this transaction describes.
    ///
    /// `direction` says which register's series to build. [`emob_cdr::CdrBuilder`] checks it
    /// against the signed OBIS code `[OCMF Tab. 25]`.
    ///
    /// [`emob_cdr::CdrBuilder`]: https://docs.rs/emob-cdr
    ///
    /// # Errors
    ///
    /// [`SeamError::NoEvents`] for an empty transaction, [`SeamError::NoSignedValues`] when nothing
    /// signed arrived, [`SeamError::StillRunning`] when no event closed it, and
    /// [`SeamError::Session`] when the readings do not form a session.
    pub fn assemble(&self, direction: Direction) -> Result<Assembled, SeamError> {
        if self.events.is_empty() {
            return Err(SeamError::NoEvents);
        }
        let (delivered, duplicates_dropped) = self.deduplicated_records()?;
        if delivered.is_empty() {
            return Err(SeamError::NoSignedValues {
                transaction_id: self.id.to_string(),
            });
        }

        let mut events: Vec<&TransactionEvent> = self.events.iter().collect();
        events.sort_by_key(|e| e.at);
        // `started_at` is the protocol's, not the meter's: a station whose clock
        // is only informative `[OCMF Tab. 19]` still knows when the CSMS
        // authorised it, and that is the instant an occupancy fee runs from.
        let started_at = events.first().map_or_else(
            || {
                delivered[0]
                    .0
                    .record()
                    .ok()
                    .and_then(|r| r.payload().readings().first().and_then(ocmf::Reading::time))
                    .and_then(emob_eichrecht::chain::instant_of)
                    .unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
            },
            |event| event.at,
        );
        let series = series_from(&delivered, direction)?;
        // A meter that writes whole seconds stamps the first reading of a session
        // begun at 10:00:00.700 with 10:00:00. That is the same second, not a
        // reading from before the session, so the session starts with it.
        let started_at = series
            .readings()
            .first()
            .map(|reading| reading.at)
            .filter(|at| {
                at.nanosecond() == 0
                    && *at < started_at
                    && at.unix_timestamp() == started_at.unix_timestamp()
            })
            .unwrap_or(started_at);
        let ending = events
            .iter()
            .rev()
            .find(|e| e.kind == EventKind::Ended)
            .ok_or_else(|| SeamError::StillRunning {
                transaction_id: self.id.to_string(),
            })?;

        let mut session = Session::open(
            self.id.clone(),
            self.evse_id.clone(),
            self.authorization.clone(),
            started_at,
        );

        // The state machine, from the protocol's own account. Only transitions are recorded,
        // because the history is read as intervals.
        let mut state = SessionState::Pending;
        for event in &events {
            if event.kind == EventKind::Ended {
                break;
            }
            let next = match (event.activity, state) {
                (Some(Activity::Charging), _) | (None, SessionState::Pending) => {
                    SessionState::Charging
                }
                (Some(Activity::Parked), _) => SessionState::SuspendedByVehicle,
                (Some(Activity::Withheld), _) => SessionState::SuspendedByOperator,
                (None, unchanged) => unchanged,
            };
            if next != state {
                session.transition_to(next, event.at)?;
                state = next;
            }
        }

        session.attach_series(series)?;
        session.end(
            ending.at,
            ending.stopped_because.unwrap_or(EndReason::Other),
        )?;

        let records: Vec<RecordBuf> = delivered.into_iter().map(|(record, _)| record).collect();
        let charging_disagreements = charging_disagreements(&records, &session);

        Ok(Assembled {
            session,
            records,
            duplicates_dropped,
            charging_disagreements,
        })
    }
}

/// Compare the meter's account of the suspensions with the protocol's.
///
/// The chain is asked, because a suspension is an *interval* between two markers. No signature
/// is verified here.
fn charging_disagreements(records: &[RecordBuf], session: &Session) -> Vec<ChargingDisagreement> {
    let borrowed: Vec<Record<'_>> = records.iter().filter_map(|r| r.record().ok()).collect();
    emob_eichrecht::chain::validate(&borrowed)
        .suspended_intervals()
        .into_iter()
        .filter(|&(from, to)| !session.suspended_throughout(from, to))
        .map(|(from, to)| ChargingDisagreement::SignedSuspensionNotInProtocol { from, to })
        .collect()
}

/// The OCMF record inside a signed meter value, not verified:
/// [`emob_eichrecht::Evidence::assemble`] does that, against a registry.
///
/// # Errors
///
/// [`SeamError::UnknownEncodingMethod`] for a format this workspace does not read, such as EDL,
/// [`SeamError::UndecodableSignedData`] when the transport layer is malformed, and
/// [`SeamError::BadRecord`] when the record itself is.
pub fn record_of(value: &SignedMeterValue) -> Result<RecordBuf, SeamError> {
    if let Some(method) = &value.encoding_method
        && !method.eq_ignore_ascii_case("OCMF")
    {
        return Err(SeamError::UnknownEncodingMethod {
            encoding_method: method.clone(),
        });
    }
    let text = value
        .decoded_str()
        .map_err(|source| SeamError::UndecodableSignedData {
            detail: source.to_string(),
        })?;
    // An owned `RecordBuf`: the text was decoded inside this function.
    RecordBuf::new(text, ocmf::Profile::Interop, ocmf::Limits::default()).map_err(|source| {
        SeamError::BadRecord {
            detail: source.to_string(),
        }
    })
}

/// The meter series, taken from the signed records. Every reading is marked
/// [`MeterReading::signed`]; no unsigned number can enter here.
fn series_from(
    delivered: &[(RecordBuf, Option<String>)],
    direction: Direction,
) -> Result<MeterSeries, SeamError> {
    Ok(MeterSeries::new(
        direction,
        readings_of(delivered, direction)?,
    )?)
}

fn readings_of(
    delivered: &[(RecordBuf, Option<String>)],
    direction: Direction,
) -> Result<Vec<MeterReading>, SeamError> {
    let mut readings = Vec::new();
    for (record, context) in delivered {
        // The protocol's context applies when the record holds one moment, the ordinary case. A
        // record with several moments is the `MR` configuration `[OCMF §Best Practice]`, and there
        // only the record's own markers apply.
        //
        // `Sample.Clock` is the one context that makes a settlement slot measured rather than
        // interpolated.
        let record = record.record().map_err(|source| SeamError::BadRecord {
            detail: source.to_string(),
        })?;
        let payload = record.payload();
        let single = payload
            .readings()
            .windows(2)
            .all(|pair| pair[0].time() == pair[1].time());
        for reading in payload.readings() {
            // `RV` may be omitted "if only the occurrence of an error condition of the meter is to
            // be indicated" `[OCMF Tab. 7]`. That concerns the chain, not the series.
            let Some(energy) = energy_of(reading) else {
                continue;
            };
            // `[OCMF Tab. 25]` puts the direction in the register's code. A register that states
            // none is a draw.
            let measured = reading
                .obis()
                .and_then(emob_eichrecht::chain::direction_of)
                .unwrap_or(Direction::Import);
            if measured != direction {
                continue;
            }
            let context = if single {
                crate::kit::reading_context(context.as_deref())
            } else {
                context_of(reading.transaction())
            };
            let Some(at) = reading.time().and_then(emob_eichrecht::chain::instant_of) else {
                continue;
            };
            readings.push(MeterReading::new(at, energy, direction, context).signed());
        }
    }
    Ok(readings)
}

/// A reading's register value as an [`Energy`], in whichever unit `RU` states. `None` without
/// an `RV`, which `[OCMF Tab. 7]` allows, and for a unit that is not energy.
fn energy_of(reading: &ocmf::Reading<'_>) -> Option<Energy> {
    let value = reading.value()?.value();
    match reading.unit()? {
        ocmf::Unit::KWh => Energy::from_kwh(value).ok(),
        ocmf::Unit::Wh => Energy::from_wh(value).ok(),
        _ => None,
    }
}

/// The reading context a record's own transaction marker implies, for a record holding several
/// readings, the `MR` configuration `[OCMF §Best Practice]`. A marker in the middle says
/// nothing about clock alignment, so it is `Sample.Periodic`.
fn context_of(marker: Option<ocmf::TransactionMarker>) -> ReadingContext {
    match marker {
        Some(m) if m.is_begin() => ReadingContext::TransactionBegin,
        Some(m) if m.is_end() => ReadingContext::TransactionEnd,
        _ => ReadingContext::SamplePeriodic,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::{OCA_1_6_SAMPLED_VALUE, OCA_OCMF};

    fn evse() -> EvseId {
        "DE*SIM*E00001".parse().unwrap()
    }

    fn at(minute: i64) -> time::OffsetDateTime {
        time::macros::datetime!(2023-05-19 15:52:39 +2) + time::Duration::minutes(minute)
    }

    fn oca_reading(context: Option<String>) -> SignedReading {
        SignedReading::new(
            SignedMeterValue::from_signed_data(OCA_1_6_SAMPLED_VALUE).unwrap(),
            context,
        )
    }

    fn oca_transaction() -> Transaction {
        Transaction::new("t-96".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(at(0), vec![]))
            .with(TransactionEvent::ended(
                at(2),
                vec![oca_reading(Some("Transaction.End".to_owned()))],
                EndReason::Local,
            ))
    }

    /// A record carrying one reading with a chosen marker, at a chosen minute.
    fn marked(pagination: u64, marker: &str, kwh: &str, minute: u8) -> SignedReading {
        let raw = format!(
            r#"OCMF|{{"PG":"T{pagination}","MS":"SIM-1","RD":[{{"TM":"2023-05-19T15:{minute:02}:00,000+0200 S","TX":"{marker}","RV":{kwh},"RI":"01-00:B2.08.00*FF","RU":"kWh","EF":"","ST":"G"}}]}}|{{"SD":"00"}}"#
        );
        SignedReading::new(SignedMeterValue::new(raw), None)
    }

    fn stamp(minute: u8) -> time::OffsetDateTime {
        time::macros::datetime!(2023-05-19 15:00:00 +2) + time::Duration::minutes(i64::from(minute))
    }

    /// One signed moment of a bidirectional meter: both registers, one record.
    fn both(page: u32, marker: &str, drawn: &str, fed_back: &str, minute: u8) -> SignedReading {
        SignedReading::new(
            SignedMeterValue::new(format!(
                r#"OCMF|{{"PG":"T{page}","MS":"SIM-1","RD":[{{"TM":"2023-05-19T15:{minute}:00,000+0200 S","TX":"{marker}","RV":{drawn},"RI":"01-00:B2.08.00*FF","RU":"kWh","EF":"","ST":"G"}},{{"TM":"2023-05-19T15:{minute}:00,000+0200 S","TX":"{marker}","RV":{fed_back},"RI":"01-00:C2.08.00*FF","RU":"kWh","EF":"","ST":"G"}}]}}|{{"SD":"00"}}"#
            )),
            Some("Sample.Clock".to_owned()),
        )
    }

    fn two_way(end: SignedReading) -> Transaction {
        Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                stamp(10),
                vec![both(1, "B", "100.000", "7.000", 10)],
            ))
            .with(TransactionEvent::updated(
                stamp(15),
                vec![both(2, "C", "110.000", "7.000", 15)],
            ))
            .with(TransactionEvent::ended(
                stamp(40),
                vec![end],
                EndReason::Local,
            ))
    }

    // 074-feed-back-charging/FR-001
    #[test]
    fn a_car_that_fed_back_is_two_sessions_and_neither_is_netted() {
        let transaction = two_way(both(3, "E", "110.000", "11.500", 40));
        let draw = transaction.assemble(Direction::Import).unwrap();
        assert_eq!(
            draw.session
                .split(Direction::Import)
                .unwrap()
                .total
                .to_string(),
            "10.000 kWh",
            "what was fed back does not make the draw smaller"
        );
        let Discharge::Signed(back) = transaction.discharge().unwrap() else {
            panic!("a signed discharge");
        };
        let split = back.session.split(Direction::Export).unwrap();
        assert_eq!(split.total.to_string(), "4.500 kWh");
        assert_eq!(back.records.len(), draw.records.len(), "the same evidence");
        // Both registers of the 15:15 record were read on the clock.
        assert!(split.slots[0].provenance.is_exact(), "{:?}", split.slots);
    }

    // 074-feed-back-charging/FR-001
    #[test]
    fn a_car_that_only_drew_fed_nothing_back() {
        let transaction = two_way(both(3, "E", "120.000", "7.000", 40));
        assert_eq!(transaction.discharge().unwrap(), Discharge::None);
        assert_eq!(Discharge::None, {
            let plain = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
                .with(TransactionEvent::started(
                    stamp(10),
                    vec![marked(1, "B", "1", 10)],
                ))
                .with(TransactionEvent::ended(
                    stamp(40),
                    vec![marked(2, "E", "2", 40)],
                    EndReason::Local,
                ));
            plain.discharge().unwrap()
        });
    }

    // 074-feed-back-charging/FR-002
    #[test]
    fn a_discharge_nobody_signed_is_reported_and_not_lost() {
        let kwh = |text: &str| Some(Energy::from_kwh(text.parse().unwrap()).unwrap());
        let mut transaction =
            Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
                .with(TransactionEvent::started(
                    stamp(10),
                    vec![marked(1, "B", "1", 10)],
                ))
                .with(TransactionEvent::ended(
                    stamp(40),
                    vec![marked(2, "E", "2", 40)],
                    EndReason::Local,
                ));
        transaction.events[0].unsigned_export = kwh("7.000");
        transaction.events[1].unsigned_export = kwh("9.250");
        let Discharge::Unsigned(energy) = transaction.discharge().unwrap() else {
            panic!("reported by the protocol alone");
        };
        assert_eq!(energy.to_string(), "2.250 kWh");
    }

    #[test]
    fn a_session_that_starts_within_a_second_keeps_its_first_reading() {
        // One meter writes whole seconds, one writes milliseconds; the station
        // says the session began at 15:10:00.700 either way.
        for (tm, start_ms) in [("00,000", 0), ("00,900", 700)] {
            let reading = |page: u32, marker: &str, kwh: &str, minute: u8, seconds: &str| {
                SignedReading::new(
                    SignedMeterValue::new(format!(
                        r#"OCMF|{{"PG":"T{page}","MS":"SIM-1","RD":[{{"TM":"2023-05-19T15:{minute}:{seconds}+0200 S","TX":"{marker}","RV":{kwh},"RI":"01-00:B2.08.00*FF","RU":"kWh","EF":"","ST":"G"}}]}}|{{"SD":"00"}}"#
                    )),
                    None,
                )
            };
            let assembled =
                Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
                    .with(TransactionEvent::started(
                        stamp(10) + time::Duration::milliseconds(700),
                        vec![reading(1, "B", "100.000", 10, tm)],
                    ))
                    .with(TransactionEvent::ended(
                        stamp(40),
                        vec![reading(2, "E", "110.000", 40, "00,000")],
                        EndReason::Local,
                    ))
                    .assemble(Direction::Import)
                    .expect("a session");
            assert_eq!(
                assembled.session.started_at,
                stamp(10) + time::Duration::milliseconds(start_ms),
                "{tm}"
            );
        }
    }

    #[test]
    fn a_signed_suspension_the_protocol_denies_is_reported() {
        // The station's OCPP events claim it charged throughout, and its own signature component
        // says "Suspended = Transaction active, but currently not charging" `[OCMF Tab. 7, TX]`.
        let transaction = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                stamp(10),
                vec![marked(1, "B", "100.000", 10)],
            ))
            .with(TransactionEvent::updated(
                stamp(20),
                vec![marked(2, "S", "110.000", 20)],
            ))
            .with(TransactionEvent::ended(
                stamp(40),
                vec![marked(3, "E", "110.000", 40)],
                EndReason::Local,
            ));

        let assembled = transaction.assemble(Direction::Import).unwrap();
        assert_eq!(
            assembled.charging_disagreements,
            vec![ChargingDisagreement::SignedSuspensionNotInProtocol {
                from: stamp(20),
                to: stamp(40),
            }]
        );
        assert!(
            assembled.charging_disagreements[0]
                .to_string()
                .contains("only one of the accounts")
        );

        // When the protocol agrees, there is nothing to report.
        let agreeing = Transaction::new("t-2".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                stamp(10),
                vec![marked(1, "B", "100.000", 10)],
            ))
            .with(
                TransactionEvent::updated(stamp(20), vec![marked(2, "S", "110.000", 20)])
                    .suspended(),
            )
            .with(TransactionEvent::ended(
                stamp(40),
                vec![marked(3, "E", "110.000", 40)],
                EndReason::Local,
            ));
        assert!(
            agreeing
                .assemble(Direction::Import)
                .unwrap()
                .charging_disagreements
                .is_empty()
        );
    }

    #[test]
    fn a_reading_during_a_suspension_does_not_end_it() {
        // A clock-aligned meter value states no `chargingState`. Read as
        // "charging", it billed the rest of a suspension by the minute.
        let session = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                stamp(10),
                vec![marked(1, "B", "100.000", 10)],
            ))
            .with(TransactionEvent::updated(stamp(20), vec![]).suspended())
            .with(TransactionEvent::updated(stamp(30), vec![]))
            .with(TransactionEvent::ended(
                stamp(40),
                vec![marked(2, "E", "110.000", 40)],
                EndReason::Local,
            ))
            .assemble(Direction::Import)
            .unwrap()
            .session;
        assert_eq!(
            session.activity_throughout(stamp(10), stamp(20)),
            Some(Activity::Charging)
        );
        assert_eq!(
            session.activity_throughout(stamp(20), stamp(40)),
            Some(Activity::Parked)
        );
    }

    #[test]
    fn a_station_that_never_marks_a_suspension_reports_nothing() {
        // `S` is a marker a station "can be used optionally", so its absence
        // says nothing at all and must never read as a contradiction. Most of
        // the fleet is this case.
        let assembled = oca_transaction().assemble(Direction::Import).unwrap();
        assert!(assembled.charging_disagreements.is_empty());
    }

    #[test]
    fn a_real_ocpp_message_becomes_a_session_whose_energy_is_the_signed_one() {
        // The OCA's own example message: `meterStop` is 108814, the *lifetime* register in
        // watt-hours, and the signed difference is 0.636 kWh.
        let assembled = oca_transaction().assemble(Direction::Import).unwrap();

        assert_eq!(assembled.records.len(), 1);
        assert_eq!(
            assembled
                .session
                .total(Direction::Import)
                .unwrap()
                .to_string(),
            "0.636 kWh",
        );
        assert!(
            assembled
                .session
                .series_for(Direction::Import)
                .unwrap()
                .fully_signed(),
            "there is no path through the seam for an unsigned number"
        );
        assert_eq!(assembled.session.ended_at, Some(at(2)));
    }

    #[test]
    fn a_transaction_with_no_signed_value_is_refused_by_the_seam_rule() {
        // The rule as an error rather than a policy. There is no repair here,
        // only a different question — whether this jurisdiction bills unsigned
        // values at all `[MessEG §33]`.
        let bare = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(at(0), vec![]))
            .with(TransactionEvent::ended(at(2), vec![], EndReason::Local));

        let error = bare.assemble(Direction::Import).unwrap_err();
        assert!(matches!(error, SeamError::NoSignedValues { .. }));
        assert!(error.to_string().contains("telemetry"));
    }

    #[test]
    fn a_retransmitted_record_is_one_record() {
        // A retried record carries the same pagination counter. Appended twice, it would give a
        // `PaginationBreak` on an intact session.
        let retried = Transaction::new("t-96".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(at(0), vec![]))
            .with(TransactionEvent::updated(
                at(1),
                vec![oca_reading(Some("Sample.Periodic".to_owned()))],
            ))
            .with(TransactionEvent::ended(
                at(2),
                vec![oca_reading(Some("Transaction.End".to_owned()))],
                EndReason::Local,
            ));

        let assembled = retried.assemble(Direction::Import).unwrap();
        assert_eq!(assembled.records.len(), 1);
        assert_eq!(assembled.duplicates_dropped, 1);

        // The chain agrees it is a whole session.
        let borrowed: Vec<Record<'_>> = assembled
            .records
            .iter()
            .filter_map(|r| r.record().ok())
            .collect();
        let report = emob_eichrecht::chain::validate(&borrowed);
        assert!(
            !report.findings.iter().any(|f| matches!(
                f,
                emob_eichrecht::ChainFinding::Sequence(
                    ocmf::session::Finding::PaginationBroken { .. }
                )
            )),
            "a transport retry is not a missing record: {:?}",
            report.findings
        );
        assert_eq!(report.billable_energy.unwrap().to_string(), "0.636 kWh");
    }

    #[test]
    fn records_arrive_in_the_meters_order_rather_than_the_transports() {
        // OCPP promises delivery, not sequence. The pagination counter is the
        // meter's own statement about order, and it is what the chain checks
        // contiguity against.
        let a = SignedMeterValue::new(record_text(1, "B", "0.000"));
        let b = SignedMeterValue::new(record_text(2, "C", "0.400"));
        let c = SignedMeterValue::new(record_text(3, "E", "0.636"));

        let shuffled = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                at(0),
                vec![SignedReading::new(c, Some("Transaction.End".to_owned()))],
            ))
            .with(TransactionEvent::updated(
                at(1),
                vec![SignedReading::new(a, Some("Transaction.Begin".to_owned()))],
            ))
            .with(TransactionEvent::ended(
                at(2),
                vec![SignedReading::new(b, Some("Sample.Clock".to_owned()))],
                EndReason::Local,
            ));

        let assembled = shuffled.assemble(Direction::Import).unwrap();
        let counters: Vec<u64> = assembled
            .records
            .iter()
            .map(|r| {
                r.record()
                    .ok()
                    .and_then(|r| r.payload().pagination().map(|p| p.number()))
                    .unwrap_or(0)
            })
            .collect();
        assert_eq!(counters, vec![1, 2, 3]);
    }

    /// A record with a chosen counter, marker and register value. Unsigned —
    /// these tests are about the seam's bookkeeping, and the signature is
    /// exercised against real hardware elsewhere.
    fn record_text(pagination: u64, marker: &str, value: &str) -> String {
        format!(
            concat!(
                r#"OCMF|{{"PG":"T{}","MS":"1DZG0028225179","RD":[{{"TM":"2023-05-19T15:5{}:00,000+0200 S","#,
                r#""TX":"{}","RV":{},"RI":"01-00:B2.08.00*FF","RU":"kWh","EF":"","ST":"G"}}]}}|{{"SD":"00"}}"#,
            ),
            pagination, pagination, marker, value,
        )
    }

    #[test]
    fn the_session_shape_comes_from_the_protocol_and_the_numbers_from_the_signature() {
        // The two sources, kept apart. The meter cannot tell a taper from an
        // occupancy; the protocol can, and `[AFIR Art. 5(4)]` prices them
        // differently.
        let transaction = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                at(0),
                vec![SignedReading::new(
                    SignedMeterValue::new(record_text(1, "B", "0.000")),
                    Some("Transaction.Begin".to_owned()),
                )],
            ))
            .with(TransactionEvent::updated(at(1), vec![]).suspended())
            .with(TransactionEvent::updated(at(2), vec![]).charging())
            .with(TransactionEvent::ended(
                at(3),
                vec![SignedReading::new(
                    SignedMeterValue::new(record_text(3, "E", "0.636")),
                    Some("Transaction.End".to_owned()),
                )],
                EndReason::EvDisconnected,
            ));

        let assembled = transaction.assemble(Direction::Import).unwrap();
        let session = &assembled.session;

        assert_eq!(session.end_reason, Some(EndReason::EvDisconnected));
        assert!(session.suspended_throughout(at(1), at(2)));
        assert!(!session.suspended_throughout(at(2), at(3)));
        assert_eq!(
            session.total(Direction::Import).unwrap().to_string(),
            "0.636 kWh"
        );
    }

    #[test]
    fn a_transaction_the_station_has_not_closed_is_not_a_session() {
        let running = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                at(0),
                vec![oca_reading(Some("Transaction.Begin".to_owned()))],
            ));
        assert!(matches!(
            running.assemble(Direction::Import),
            Err(SeamError::StillRunning { .. })
        ));
        assert!(matches!(
            Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
                .assemble(Direction::Import),
            Err(SeamError::NoEvents)
        ));
    }

    #[test]
    fn one_bad_record_fails_the_transaction_rather_than_vanishing() {
        // Skipping the broken record would hide a missing one from the pagination check.
        let broken = Transaction::new("t-1".parse().unwrap(), evse(), Authorization::ad_hoc())
            .with(TransactionEvent::started(
                at(0),
                vec![SignedReading::new(
                    SignedMeterValue::new("not a record"),
                    Some("Transaction.Begin".to_owned()),
                )],
            ))
            .with(TransactionEvent::ended(at(2), vec![], EndReason::Local));

        // `BadRecord` rather than `UndecodableSignedData`: `decoded()` passes on text that is
        // neither Base64 nor an `OCMF|` record, and the OCMF parser refuses it.
        assert!(matches!(
            broken.assemble(Direction::Import),
            Err(SeamError::BadRecord { .. })
        ));
    }

    #[test]
    fn a_whole_transaction_in_one_data_set_is_a_session_too() {
        // The OCA's example is the `MR` configuration: both readings in one signed set on the
        // closing event. Without a context per reading, nothing claims a clock-aligned measurement.
        let assembled = oca_transaction().assemble(Direction::Import).unwrap();
        let series = assembled.session.series_for(Direction::Import).unwrap();

        assert_eq!(series.readings().len(), 2);
        assert_eq!(series.clock_aligned_count(), 0);
        assert_eq!(
            series.readings()[0].context,
            ReadingContext::TransactionBegin
        );
        assert_eq!(series.readings()[1].context, ReadingContext::TransactionEnd);
        assert!(assembled.records[0].as_str().contains(&OCA_OCMF[..40]));
    }
}
