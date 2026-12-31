//! A virtual charging station that signs for real.
//!
//! It has no socket and no cabinet, but its records carry genuine ECDSA
//! signatures over the payload bytes and are verified like a real meter's.
//!
//! The register belongs to the station and not to the session: it counts up
//! over the station's life, and a session is a difference between two of its
//! readings `[OCMF Tab. 7]`.

use emob_core::{Direction, Energy, EvseId};
use emob_eichrecht::registry::{ComponentRef, RegisteredKey};
use emob_session::{MeterReading, MeterSeries, ReadingContext};
use ocmf::{Curve, PublicKey};
use p256::ecdsa::signature::hazmat::PrehashSigner;
use p256::ecdsa::{DerSignature, SigningKey};
use rust_decimal::Decimal;
use sha2::{Digest, Sha256};

use crate::fault::Fault;
use crate::rng::Rng;

/// The OBIS register a well-behaved station signs its transaction energy
/// against `[OCMF Tab. 25]`: transaction import, measured at the mains.
const IMPORT_REGISTER: &str = "01-00:B2.08.00*FF";
/// The register a miswired cabinet signs instead: transaction export.
const EXPORT_REGISTER: &str = "01-00:C2.08.00*FF";

/// One charging post in a simulated fleet.
#[derive(Debug, Clone)]
pub struct VirtualStation {
    /// Which point this is.
    pub evse_id: EvseId,
    /// The meter serial the key registry binds a key to.
    pub meter_serial: String,
    /// What the post can deliver, in kW: 22 for one half of the fleet and 150
    /// for the other, because `[AFIR Art. 5(4)]` turns on 50 kW.
    pub rated_power_kw: Decimal,
    /// How the driver was identified, as the signed record states it
    /// `[OCMF Tab. 11]`. The CDR is checked against it.
    pub identification: Identification,
    signing_key: SigningKey,
    register_kwh: Decimal,
}

/// How a virtual station identifies the driver, in the record it signs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identification {
    /// A backend `Authorize` over TLS: `IF: OCPP_AUTH_TLS`, `IT: CENTRAL`,
    /// `IL: TRUSTED` `[OCMF Tab. 14]`. The fleet's default.
    Central,
    /// ISO 15118 Plug & Charge: `IF: ISO15118_PNC`, `IT: EMAID`, `IL: SECURE`
    /// `[OCMF Tab. 15]`, with the contract identifier in `ID`.
    ///
    /// `SECURE` is the level `[OCMF Tab. 11]` gives a contract certificate the
    /// signature component verified, and the most
    /// `emob_session::AuthPath::PlugAndCharge` allows.
    PlugAndCharge {
        /// The contract identifier `[OCMF Tab. 16]`: 14 or 15 characters, an
        /// eMAID without or with its check digit.
        emaid: String,
    },
}

impl Identification {
    /// The `IS`/`IL`/`IF`/`IT`/`ID` fields, as an OCMF payload writes them.
    fn fields(&self) -> String {
        match self {
            Self::Central => {
                r#""IS":true,"IL":"TRUSTED","IF":["OCPP_AUTH_TLS"],"IT":"CENTRAL","#.to_owned()
            }
            Self::PlugAndCharge { emaid } => format!(
                r#""IS":true,"IL":"SECURE","IF":["ISO15118_PNC"],"IT":"EMAID","ID":"{emaid}","#
            ),
        }
    }
}

impl VirtualStation {
    /// Build station number `index`, deterministically.
    ///
    /// # Panics
    ///
    /// Never: the identifier is assembled from the index, and the key is drawn
    /// until the scalar is valid.
    #[must_use]
    pub fn new(index: u32, rng: &mut Rng) -> Self {
        // Country, operator, `E`, outlet; padded so that a fleet sorts by
        // number.
        let evse_id: EvseId = format!("DE*SIM*E{index:05}")
            .parse()
            .expect("the generated EVSE id follows the grammar");

        let signing_key = loop {
            if let Ok(key) = SigningKey::from_bytes(&rng.bytes32().into()) {
                break key;
            }
        };

        Self {
            evse_id,
            meter_serial: format!("SIM-METER-{index:05}"),
            rated_power_kw: Decimal::from(if index % 2 == 1 { 150 } else { 22 }),
            identification: Identification::Central,
            signing_key,
            // A meter in use does not start at zero.
            register_kwh: Decimal::from(rng.between(1_000, 900_000)) / Decimal::from(1000),
        }
    }

    /// The same station, signing records that state a Plug & Charge assignment,
    /// with the eMAID inside the signed bytes.
    #[must_use]
    pub fn identifying(mut self, identification: Identification) -> Self {
        self.identification = identification;
        self
    }

    /// The public key a registry has to hold for this station's records to
    /// verify.
    ///
    /// # Panics
    ///
    /// Never: a verifying key always encodes to a well-formed SEC1 point.
    #[must_use]
    pub fn public_key(&self) -> PublicKey {
        PublicKey::from_sec1(
            Curve::Secp256r1,
            self.signing_key
                .verifying_key()
                .to_sec1_point(false)
                .as_bytes(),
        )
        .expect("a verifying key encodes to a well-formed SEC1 point")
    }

    /// How this station is identified to the key registry.
    #[must_use]
    pub fn component(&self) -> ComponentRef {
        ComponentRef::Meter {
            serial: self.meter_serial.clone(),
        }
    }

    /// The registry entry a provisioning run would have written.
    #[must_use]
    pub fn registered_key(&self) -> RegisteredKey {
        RegisteredKey::unbounded(self.public_key(), "simulated type approval")
    }

    /// The register's current value, in kWh.
    #[must_use]
    pub const fn register_kwh(&self) -> Decimal {
        self.register_kwh
    }

    /// Whether this post delivers 50 kW or more `[AFIR Art. 5(4)]`. Its ad-hoc
    /// price must then be based on a price per kWh, and an occupancy fee per
    /// minute may be added.
    #[must_use]
    pub fn is_fast(&self) -> bool {
        self.rated_power_kw >= Decimal::from(50)
    }

    /// Whether this post's operator prices occupancy as well as energy: only
    /// from 50 kW, where `[AFIR Art. 5(4)]` grants the fee.
    #[must_use]
    pub fn prices_occupancy(&self) -> bool {
        self.is_fast()
    }

    /// Charge a vehicle, and produce what the station would have emitted.
    ///
    /// Advances the register by the plan's energy, emits one signed OCMF record
    /// per reading, and returns the meter series a CSMS would have assembled
    /// from the same readings.
    ///
    /// # Panics
    ///
    /// Never, for a plan this crate can produce: the taper is monotonic, so the
    /// series never runs backwards.
    pub fn charge(&mut self, plan: &SessionPlan, faults: &[Fault]) -> ChargedSession {
        let readings = plan.readings(self.register_kwh);
        self.register_kwh = readings
            .last()
            .map_or(self.register_kwh, |reading| reading.register);

        let register = if faults.contains(&Fault::WrongDirectionRegister) {
            EXPORT_REGISTER
        } else {
            IMPORT_REGISTER
        };
        let clock = if faults.contains(&Fault::UnsynchronisedClock) {
            'U'
        } else {
            'S'
        };

        let last = readings.len().saturating_sub(1);
        let mut records = Vec::with_capacity(readings.len());
        // What the station put on the wire, with the reason and the instant of
        // each reading.
        let mut sent: Vec<(String, ReadingContext, time::OffsetDateTime)> =
            Vec::with_capacity(readings.len());
        for (index, reading) in readings.iter().enumerate() {
            let marker = match index {
                0 => "B",
                i if i == last => "E",
                _ => "C",
            };
            // On a middle reading, which a verifier of only the first and last
            // value misses.
            let middle = index > 0 && index < last;
            let state = if middle && faults.contains(&Fault::SubstituteReading) {
                "S"
            } else {
                "G"
            };
            let marker = if middle && faults.contains(&Fault::ExceptionDuringCharging) {
                "X"
            } else {
                marker
            };

            let signed = self.sign(&SignedReading {
                pagination: u64::try_from(index).unwrap_or(u64::MAX) + 1,
                marker,
                state,
                register,
                clock,
                at: reading.at,
                value: reading.register,
            });
            sent.push((signed.clone(), reading.context, reading.at));
            records.push(signed);
        }

        if faults.contains(&Fault::TamperedValue)
            && let Some(record) = records.last_mut()
        {
            // One digit changes after signing.
            *record = record.replacen("\"RV\":", "\"RV\":9", 1);
            if let Some(entry) = sent.last_mut() {
                entry.0.clone_from(record);
            }
        }
        if faults.contains(&Fault::DroppedRecord) && records.len() > 2 {
            // The middle record never arrives. Only the pagination shows it:
            // every remaining signature still verifies.
            let at = records.len() / 2;
            records.remove(at);
            sent.remove(at);
        }

        ChargedSession {
            events: ocpp_events(&sent, plan),
            records,
            series: MeterSeries::new(
                Direction::Import,
                readings
                    .iter()
                    .map(|r| {
                        MeterReading::new(r.at, r.energy(), Direction::Import, r.context).signed()
                    })
                    .collect(),
            )
            .expect("a plan produces a non-decreasing import series"),
            started_at: plan.started_at,
            ended_at: plan.ended_at,
        }
    }

    /// One register reading signed as this meter's OCMF record, outside a
    /// planned session, for a station simulator that takes its physics from
    /// elsewhere.
    ///
    /// `pagination` counts this meter's records from one, `marker` is the
    /// transaction marker (`B` begin, `C` charging, `E` end) and `register_kwh`
    /// the import register.
    #[must_use]
    pub fn sign_reading(
        &self,
        pagination: u64,
        marker: char,
        at: time::OffsetDateTime,
        register_kwh: Decimal,
    ) -> String {
        let marker = marker.to_string();
        self.sign(&SignedReading {
            pagination,
            marker: &marker,
            state: "G",
            register: IMPORT_REGISTER,
            clock: 'S',
            at,
            value: register_kwh,
        })
    }

    /// One moment of a bidirectional meter: the import and the export register
    /// (`drawn`, `fed back`, in kWh) under one signature.
    #[must_use]
    pub fn sign_both(
        &self,
        pagination: u64,
        marker: char,
        at: time::OffsetDateTime,
        (drawn, fed_back): (Decimal, Decimal),
    ) -> String {
        let marker = marker.to_string();
        let reading = |register, value| SignedReading {
            pagination,
            marker: &marker,
            state: "G",
            register,
            clock: 'S',
            at,
            value,
        };
        self.sign_record(&[
            reading(IMPORT_REGISTER, drawn),
            reading(EXPORT_REGISTER, fed_back),
        ])
    }

    fn sign(&self, reading: &SignedReading<'_>) -> String {
        self.sign_record(std::slice::from_ref(reading))
    }

    fn sign_record(&self, readings: &[SignedReading<'_>]) -> String {
        let listed: Vec<String> = readings
            .iter()
            .map(|reading| {
                format!(
                    concat!(
                        r#"{{"TM":"{time} {clock}","TX":"{marker}","RV":{value},"#,
                        r#""RI":"{register}","RU":"kWh","RT":"AC","EF":"","ST":"{state}"}}"#,
                    ),
                    time = ocmf_time(reading.at),
                    clock = reading.clock,
                    marker = reading.marker,
                    value = reading.value,
                    register = reading.register,
                    state = reading.state,
                )
            })
            .collect();
        let payload = format!(
            concat!(
                r#"{{"FV":"1.4","GI":"emob-sim","GV":"1","PG":"T{pagination}","#,
                r#""MV":"emob","MM":"virtual","MS":"{serial}","#,
                r#"{identification}"#,
                r#""RD":[{listed}]}}"#,
            ),
            identification = self.identification.fields(),
            pagination = readings.first().map_or(0, |reading| reading.pagination),
            serial = self.meter_serial,
            listed = listed.join(","),
        );

        let signature: DerSignature = self
            .signing_key
            .sign_prehash(&Sha256::digest(payload.as_bytes()))
            .expect("signing a digest with a valid key");
        format!(
            "OCMF|{payload}|{{\"SD\":\"{}\"}}",
            hex::encode(signature.as_bytes())
        )
    }
}

struct SignedReading<'a> {
    pagination: u64,
    marker: &'a str,
    state: &'a str,
    register: &'a str,
    clock: char,
    at: time::OffsetDateTime,
    value: Decimal,
}

/// `2026-01-02T10:00:00,000+0100`: ISO 8601 with the comma OCMF writes.
fn ocmf_time(at: time::OffsetDateTime) -> String {
    let offset = at.offset();
    let sign = if offset.whole_seconds() < 0 { '-' } else { '+' };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02},000{sign}{:02}{:02}",
        at.year(),
        u8::from(at.month()),
        at.day(),
        at.hour(),
        at.minute(),
        at.second(),
        offset.whole_hours().abs(),
        i64::from(offset.minutes_past_hour()).abs(),
    )
}

/// One reading the station is about to take.
#[derive(Debug, Clone, Copy)]
struct PlannedReading {
    at: time::OffsetDateTime,
    register: Decimal,
    context: ReadingContext,
}

impl PlannedReading {
    fn energy(self) -> Energy {
        Energy::from_kwh(self.register).expect("a register value is non-negative")
    }
}

/// What a vehicle is about to do at a post.
///
/// The charge tapers, as a battery's does. Constant power would make every
/// interpolation exact and hide an error in the split.
#[derive(Debug, Clone)]
pub struct SessionPlan {
    /// When the vehicle plugged in.
    pub started_at: time::OffsetDateTime,
    /// When it left.
    pub ended_at: time::OffsetDateTime,
    /// How much energy it took.
    pub energy: Energy,
    /// Whether the station reports a clock-aligned reading on every interior
    /// quarter-hour boundary (`AlignedDataInterval = 900`). Without it the
    /// settlement slots are interpolated.
    pub clock_aligned: bool,
    /// How long the vehicle sat connected before the charge began, from five
    /// seconds to three minutes.
    ///
    /// The usual OCPP 2.0.1 shape: `TransactionEvent(Started)` with
    /// `chargingState = EVConnected` and the `Transaction.Begin` reading, then
    /// `Charging` without one. The range covers both cases of `[REA 6-A §3.1]`:
    /// a wait too short for the clock, which is dropped from the occupancy fee
    /// with a note, and one that is billed.
    pub connected_before_charging: time::Duration,
}

impl SessionPlan {
    /// Draw a plan deterministically.
    ///
    /// # Panics
    ///
    /// Never: the drawn duration and energy are positive.
    #[must_use]
    pub fn draw(day_start: time::OffsetDateTime, rng: &mut Rng) -> Self {
        // On an awkward minute and second of the day.
        let offset_minutes = rng.below(20 * 60);
        let duration_minutes = rng.between(17, 190);
        let started_at = day_start
            + time::Duration::minutes(i64::try_from(offset_minutes).unwrap_or(0))
            + time::Duration::seconds(i64::try_from(rng.below(60)).unwrap_or(0));
        let ended_at =
            started_at + time::Duration::minutes(i64::try_from(duration_minutes).unwrap_or(0));

        // Between 3 and 90 kWh, in whole watt-hours.
        let wh = rng.between(3_000, 90_000);
        Self {
            started_at,
            ended_at,
            energy: Energy::from_wh(Decimal::from(wh)).expect("a positive draw"),
            clock_aligned: !rng.one_in(5),
            connected_before_charging: time::Duration::seconds(
                i64::try_from(rng.between(5, 180)).unwrap_or(5),
            ),
        }
    }

    /// When the charge began: the transaction's own start plus the wait.
    #[must_use]
    pub fn charging_from(&self) -> time::OffsetDateTime {
        self.started_at + self.connected_before_charging
    }

    /// The readings the station takes, starting from a register value.
    ///
    /// Before [`Self::charging_from`] they repeat the opening value, as a real
    /// meter does while the vehicle negotiates.
    fn readings(&self, opening: Decimal) -> Vec<PlannedReading> {
        let mut instants = vec![(self.started_at, ReadingContext::TransactionBegin)];
        if self.clock_aligned {
            let mut cursor = emob_core::QuarterHour::containing(self.started_at).next();
            while cursor.start() < self.ended_at {
                instants.push((cursor.start(), ReadingContext::SampleClock));
                cursor = cursor.next();
            }
        }
        instants.push((self.ended_at, ReadingContext::TransactionEnd));

        // Allocated by cumulative weight, so that the pieces add up to the
        // plan's energy exactly. The curve starts when the charge begins, not
        // at the plug-in.
        let charging_from = self.charging_from();
        let total_seconds = (self.ended_at - charging_from).whole_seconds().max(1);
        let energy = self.energy.kwh();
        instants
            .iter()
            .map(|&(at, context)| {
                let elapsed = (at - charging_from).whole_seconds().clamp(0, total_seconds);
                PlannedReading {
                    at,
                    register: opening + meter_resolution(taper(energy, elapsed, total_seconds)),
                    context,
                }
            })
            .collect()
    }
}

/// What a register displays and signs: `"RU":"kWh"` with three decimals. Cut
/// toward zero, because a meter counts completed units.
fn meter_resolution(delivered: Decimal) -> Decimal {
    delivered.round_dp_with_strategy(3, rust_decimal::RoundingStrategy::ToZero)
}

/// The cumulative share of `energy` delivered after `elapsed` of `total`:
/// `2t − t²`, which starts steep and ends at `1`. The division comes last, so
/// that nothing is lost to rounding before it.
fn taper(energy: Decimal, elapsed: i64, total: i64) -> Decimal {
    let (t, n) = (Decimal::from(elapsed), Decimal::from(total));
    // energy × (2·t·n − t²) / n²
    energy * (Decimal::from(2) * t * n - t * t) / (n * n)
}

/// The OCPP a station would have sent for these records: one event per record,
/// the first opening the transaction and the last closing it.
///
/// The `ReadingContext` travels with each signed value, because the signed
/// record does not say why a reading was taken. A dropped record is absent from
/// the stream.
fn ocpp_events(
    sent: &[(String, ReadingContext, time::OffsetDateTime)],
    plan: &SessionPlan,
) -> Vec<emob_ocpp::TransactionEvent> {
    use emob_ocpp::{SignedMeterValue, SignedReading as OcppReading, TransactionEvent};

    let mut events: Vec<TransactionEvent> = sent
        .iter()
        .enumerate()
        .map(|(index, (record, context, at))| {
            // A station stamps its event when it takes the reading.
            let signed = vec![OcppReading::new(
                SignedMeterValue::new(record),
                Some(context.as_str().to_owned()),
            )];
            if index == 0 {
                // `chargingState = EVConnected`: plugged in, nothing flowing
                // yet.
                TransactionEvent::started(*at, signed).suspended()
            } else {
                TransactionEvent::updated(*at, signed)
            }
        })
        .collect();

    // `Transaction::assemble` refuses a transaction without its closing event
    // as still running.
    if let Some(closing) = events.pop() {
        events.push(emob_ocpp::TransactionEvent::ended(
            plan.ended_at,
            closing.signed,
            emob_session::EndReason::Local,
        ));
    }

    // `Charging`, some seconds after the opening and without a reading.
    // Appended out of order, because `Transaction::assemble` orders events by
    // instant.
    events.push(TransactionEvent::updated(plan.charging_from(), vec![]).charging());
    events
}

/// What a station produced for one session.
#[derive(Debug, Clone)]
pub struct ChargedSession {
    /// The OCPP transaction events a CSMS would have received, faults included.
    /// The fleet's sessions are assembled from these and not from
    /// [`Self::series`].
    pub events: Vec<emob_ocpp::TransactionEvent>,
    /// The signed OCMF records, in the order the station emitted them.
    pub records: Vec<String>,
    /// The meter series a CSMS would have assembled from the same readings.
    pub series: MeterSeries,
    /// When the vehicle plugged in.
    pub started_at: time::OffsetDateTime,
    /// When it left.
    pub ended_at: time::OffsetDateTime,
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_eichrecht::{Evidence, KeyRegistry};
    use time::macros::datetime;

    fn day() -> time::OffsetDateTime {
        datetime!(2026-01-02 00:00 +1)
    }

    fn registry(station: &VirtualStation) -> KeyRegistry {
        let mut registry = KeyRegistry::new();
        registry
            .insert(station.component(), station.registered_key())
            .unwrap();
        registry
    }

    #[test]
    fn a_virtual_station_signs_records_that_actually_verify() {
        let mut rng = Rng::new(1);
        let mut station = VirtualStation::new(0, &mut rng);
        let plan = SessionPlan::draw(day(), &mut rng);
        let charged = station.charge(&plan, &[]);

        let records: Vec<_> = charged
            .records
            .iter()
            .map(|raw| ocmf::Record::parse(raw).expect("the station emits valid OCMF"))
            .collect();
        let evidence = Evidence::assemble(&records, &registry(&station), plan.started_at);

        assert!(
            evidence.problems.is_empty(),
            "{:?}",
            evidence.reasons().collect::<Vec<_>>()
        );
        assert_eq!(
            evidence.billable_energy(),
            Some(charged.series.total().unwrap()),
            "the signed register and the CSMS series are two views of one event"
        );
    }

    #[test]
    fn the_register_carries_across_sessions() {
        // The second session on a post starts where the first left the
        // register.
        let mut rng = Rng::new(2);
        let mut station = VirtualStation::new(0, &mut rng);
        let opening = station.register_kwh();

        let first = SessionPlan::draw(day(), &mut rng);
        let a = station.charge(&first, &[]);
        let after_first = station.register_kwh();
        assert_eq!(after_first - opening, a.series.total().unwrap().kwh());

        let second = SessionPlan::draw(day(), &mut rng);
        let b = station.charge(&second, &[]);
        assert_eq!(b.series.first().register.kwh(), after_first);
        assert_eq!(
            station.register_kwh() - opening,
            a.series.total().unwrap().kwh() + b.series.total().unwrap().kwh()
        );
    }

    #[test]
    fn the_taper_delivers_exactly_the_planned_energy() {
        let mut rng = Rng::new(3);
        for _ in 0..200 {
            let mut station = VirtualStation::new(0, &mut rng);
            let plan = SessionPlan::draw(day(), &mut rng);
            let charged = station.charge(&plan, &[]);
            assert_eq!(
                charged.series.total().unwrap().kwh(),
                plan.energy.kwh(),
                "the curve must conserve"
            );
        }
    }

    #[test]
    fn every_register_is_signed_in_whole_watt_hours_and_never_runs_backwards() {
        // Unrounded, the taper carries about 25 significant digits, which no
        // meter signs.
        let mut rng = Rng::new(6);
        for _ in 0..100 {
            let mut station = VirtualStation::new(0, &mut rng);
            let mut plan = SessionPlan::draw(day(), &mut rng);
            plan.clock_aligned = true;
            let charged = station.charge(&plan, &[]);
            let readings = charged.series.readings();
            assert!(readings.len() > 2, "interior readings were drawn");
            for pair in readings.windows(2) {
                assert!(pair[1].register.kwh() >= pair[0].register.kwh());
            }
            for reading in readings {
                let kwh = reading.register.kwh();
                assert_eq!(kwh, kwh.round_dp(3), "{kwh} is finer than a watt-hour");
            }
            // The signed value has the same resolution.
            for record in &charged.records {
                for value in record.split(r#""RV":"#).skip(1) {
                    let text = value.split([',', '}']).next().unwrap_or_default();
                    let decimals = text.split('.').nth(1).map_or(0, str::len);
                    assert!(decimals <= 3, "the record signs {text}");
                }
            }
        }
    }

    #[test]
    fn the_curve_actually_tapers() {
        // Constant power would make every interpolation exact.
        let mut rng = Rng::new(4);
        let mut station = VirtualStation::new(0, &mut rng);
        let plan = SessionPlan {
            started_at: day(),
            ended_at: day() + time::Duration::hours(2),
            energy: Energy::from_kwh(Decimal::from(40)).unwrap(),
            clock_aligned: true,
            connected_before_charging: time::Duration::seconds(30),
        };
        let charged = station.charge(&plan, &[]);
        let readings = charged.series.readings();

        let first = (readings[1].register.kwh() - readings[0].register.kwh()).abs();
        let last = (readings[readings.len() - 1].register.kwh()
            - readings[readings.len() - 2].register.kwh())
        .abs();
        assert!(
            first > last,
            "the first quarter hour takes more than the last"
        );
    }

    #[test]
    fn each_fault_reaches_the_records() {
        let mut rng = Rng::new(5);
        let station = VirtualStation::new(0, &mut rng);
        let plan = SessionPlan {
            started_at: day(),
            ended_at: day() + time::Duration::hours(1),
            energy: Energy::from_kwh(Decimal::from(20)).unwrap(),
            clock_aligned: true,
            connected_before_charging: time::Duration::seconds(30),
        };

        let clean = station.clone().charge(&plan, &[]);
        assert!(clean.records.iter().all(|r| r.contains(r#""ST":"G""#)));

        let substitute = station.clone().charge(&plan, &[Fault::SubstituteReading]);
        assert!(substitute.records.iter().any(|r| r.contains(r#""ST":"S""#)));

        let unsynchronised = station.clone().charge(&plan, &[Fault::UnsynchronisedClock]);
        assert!(unsynchronised.records.iter().all(|r| r.contains(" U\"")));

        let exported = station
            .clone()
            .charge(&plan, &[Fault::WrongDirectionRegister]);
        assert!(exported.records.iter().all(|r| r.contains(EXPORT_REGISTER)));

        let dropped = station.clone().charge(&plan, &[Fault::DroppedRecord]);
        assert_eq!(dropped.records.len(), clean.records.len() - 1);

        let exception = station
            .clone()
            .charge(&plan, &[Fault::ExceptionDuringCharging]);
        assert!(exception.records.iter().any(|r| r.contains(r#""TX":"X""#)));
    }

    #[test]
    fn a_tampered_record_no_longer_verifies() {
        let mut rng = Rng::new(6);
        let mut station = VirtualStation::new(0, &mut rng);
        let plan = SessionPlan::draw(day(), &mut rng);
        let charged = station.charge(&plan, &[Fault::TamperedValue]);

        let records: Vec<_> = charged
            .records
            .iter()
            .map(|raw| ocmf::Record::parse(raw).unwrap())
            .collect();
        let evidence = Evidence::assemble(&records, &registry(&station), plan.started_at);
        assert!(!evidence.is_billable());
        assert!(
            evidence.chain.is_none(),
            "no chain over an unverified record"
        );
    }

    #[test]
    fn one_seed_is_one_fleet() {
        let build = |seed: u64| {
            let mut rng = Rng::new(seed);
            let mut station = VirtualStation::new(3, &mut rng);
            let plan = SessionPlan::draw(day(), &mut rng);
            station.charge(&plan, &[]).records
        };
        assert_eq!(build(77), build(77));
        assert_ne!(build(77), build(78));
    }
}
