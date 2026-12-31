//! A charging point that carries energy both ways, on OCPP 2.1.
//!
//! `ocpp-kit`'s [`Wallbox`] holds the car and follows the CSMS's charging
//! profiles; this crate's meter signs: one OCMF record with both registers at the
//! start, on every quarter hour and at the end `[OCMF Tab. 25]`.
//!
//! No socket and no clock: [`TwoWay::advance`] lets time pass and returns what
//! the station sends, [`TwoWay::answer`] answers the CSMS.
//!
//! ```
//! use std::time::Duration;
//! use emob_sim::{Rng, TwoWay};
//! use ocpp_kit::testkit::Ev;
//!
//! let start = time::macros::datetime!(2026-10-05 08:00 UTC);
//! let mut point = TwoWay::new(1, &mut Rng::stream(1, "two-way"), start);
//! let car = Ev::builder().soc(80).bidirectional(10_000).build();
//! point.plug_in(car, "04A1B2C3").unwrap();
//! let sent = point.advance(Duration::from_secs(900));
//! assert!(sent.iter().any(|message| message.payload.contains("Sample.Clock")));
//! ```

use std::time::Duration;

use ocpp_kit::Version;
use ocpp_kit::metering::SignedMeterValue;
use ocpp_kit::rpc::CallError;
use ocpp_kit::testkit::{Ev, EvError, MeterReading, Outgoing, Wallbox};
use ocpp_kit::types::IdToken;
use rust_decimal::Decimal;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::rng::Rng;
use crate::station::VirtualStation;

/// One bidirectional charging point with its meter.
#[derive(Debug)]
pub struct TwoWay {
    /// The meter, whose key the CSMS's registry holds.
    pub meter: VirtualStation,
    wallbox: Wallbox,
}

impl TwoWay {
    /// Point number `index`, idle at `now`: 22 kW, three phases.
    ///
    /// # Panics
    ///
    /// Never: every instant has an RFC 3339 spelling OCPP reads.
    #[must_use]
    pub fn new(index: u32, rng: &mut Rng, now: OffsetDateTime) -> Self {
        let meter = VirtualStation::new(index, rng);
        let drawn = (meter.register_kwh() * Decimal::ONE_THOUSAND).trunc();
        let signer = meter.clone();
        let wallbox = Wallbox::new(Version::V2_1, wire(now))
            .max_current(32)
            .sample_every(None)
            .clock_every(Some(Duration::from_mins(15)))
            .meter_start(kit(drawn), kit(Decimal::ZERO))
            .sign_with(move |reading| signed(&signer, reading));
        Self { meter, wallbox }
    }

    /// Now, at the point.
    #[must_use]
    pub fn now(&self) -> OffsetDateTime {
        instant(&self.wallbox.now())
    }

    /// The car.
    #[must_use]
    pub fn car(&self) -> Option<&Ev> {
        self.wallbox.ev()
    }

    /// The transaction that runs.
    #[must_use]
    pub fn transaction(&self) -> Option<&str> {
        self.wallbox.transaction_id()
    }

    /// Plug `car` in and present `card`.
    ///
    /// # Errors
    ///
    /// [`EvError::AlreadyPlugged`] while another car is there.
    pub fn plug_in(&mut self, car: Ev, card: &str) -> Result<Vec<Outgoing>, EvError> {
        let token = IdToken::new(card, "ISO14443");
        self.wallbox = self.wallbox.clone().id_token(token);
        self.wallbox.plug_in(car)
    }

    /// Let `by` pass. Every quarter hour reached is read and signed.
    pub fn advance(&mut self, by: Duration) -> Vec<Outgoing> {
        self.wallbox.advance(by)
    }

    /// Unplug the car, which ends the transaction.
    ///
    /// # Errors
    ///
    /// [`EvError::NotPlugged`] without one.
    pub fn unplug(&mut self) -> Result<(Vec<Outgoing>, Ev), EvError> {
        self.wallbox.unplug()
    }

    /// The answer to a request of the CSMS, or `None` for one that is not about
    /// a charging profile.
    pub fn answer(&mut self, action: &str, payload: &str) -> Option<Result<String, CallError>> {
        self.wallbox.handle(action, payload)
    }
}

/// Both registers under one signature.
fn signed(meter: &VirtualStation, reading: &MeterReading) -> SignedMeterValue {
    let marker = match reading.context {
        "Transaction.Begin" => 'B',
        "Transaction.End" => 'E',
        _ => 'C',
    };
    let kwh = |wh: ocpp_kit::types::Decimal| {
        let wh: Decimal = wh.to_string().parse().unwrap_or_default();
        (wh / Decimal::ONE_THOUSAND).normalize()
    };
    let registers = (kwh(reading.import), kwh(reading.export));
    let record = meter.sign_both(reading.number, marker, instant(&reading.at), registers);
    SignedMeterValue::new(record).with_encoding_method("OCMF")
}

/// This workspace's decimal as the kit's.
fn kit(value: Decimal) -> ocpp_kit::types::Decimal {
    value.to_string().parse().unwrap_or_default()
}

fn instant(at: &ocpp_kit::types::DateTime) -> OffsetDateTime {
    OffsetDateTime::parse(&at.to_string(), &Rfc3339).expect("OCPP's instants are RFC 3339")
}

fn wire(at: OffsetDateTime) -> ocpp_kit::types::DateTime {
    let text = at
        .to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_default();
    ocpp_kit::types::DateTime::parse(&text).expect("an instant written as RFC 3339")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use time::macros::datetime;

    #[test]
    fn both_registers_are_signed_on_every_quarter_hour() {
        let start = datetime!(2026-10-05 08:07 UTC);
        let mut point = TwoWay::new(1, &mut Rng::stream(1, "two-way"), start);
        let car = Ev::builder().soc(50).bidirectional(10_000).build();
        let mut sent = point.plug_in(car, "04A1B2C3").unwrap();
        sent.extend(point.advance(Duration::from_mins(30)));
        sent.extend(point.unplug().unwrap().0);
        assert_eq!(point.now(), datetime!(2026-10-05 08:37 UTC));

        let records: Vec<String> = sent
            .iter()
            .filter_map(|message| {
                let body: Value = serde_json::from_str(&message.payload).unwrap();
                let signed = &body["meterValue"][0]["sampledValue"][0]["signedMeterValue"];
                signed["signedMeterData"].as_str().map(ToOwned::to_owned)
            })
            .collect();
        assert_eq!(records.len(), 4, "start, 08:15, 08:30, end");
        for record in &records {
            let record = ocmf::Record::parse(record).unwrap();
            assert!(ocmf::verify(&record, &point.meter.public_key()).is_ok());
            assert_eq!(record.payload().readings().len(), 2);
        }
        let numbers: Vec<i64> = sent
            .iter()
            .filter(|message| message.action == "TransactionEvent")
            .map(|message| {
                let body: Value = serde_json::from_str(&message.payload).unwrap();
                body["seqNo"].as_i64().unwrap()
            })
            .collect();
        assert!(numbers.windows(2).all(|pair| pair[1] == pair[0] + 1));
    }
}
