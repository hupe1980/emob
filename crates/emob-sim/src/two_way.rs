//! A charging point that carries energy both ways, on OCPP 2.1.
//!
//! `ocpp-kit`'s [`Wallbox`] holds the car and follows the CSMS's charging
//! profiles; this crate's meter signs. The wallbox reports its registers
//! unsigned and the export register only between the start and the end, so every
//! reading is replaced here: one OCMF record with both registers at the start,
//! on every quarter hour and at the end `[OCMF Tab. 25]`.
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
use ocpp_kit::rpc::CallError;
use ocpp_kit::testkit::{Ev, EvError, Outgoing, Wallbox};
use rust_decimal::Decimal;
use serde_json::{Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::rng::Rng;
use crate::station::VirtualStation;

/// The quarter hour, in seconds.
const QUARTER: i64 = 15 * 60;

/// One bidirectional charging point with its meter.
#[derive(Debug)]
pub struct TwoWay {
    /// The meter, whose key the CSMS's registry holds.
    pub meter: VirtualStation,
    wallbox: Wallbox,
    now: OffsetDateTime,
    page: u64,
    seq: i64,
    /// The registers when the car was plugged in, in Wh.
    drawn: Decimal,
    fed_back: Decimal,
    /// What the car had taken and given then.
    at_plug: (Decimal, Decimal),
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
        Self {
            meter,
            wallbox: Wallbox::new(Version::V2_1, wire(now))
                .max_current(32)
                .sample_every(None),
            now,
            page: 0,
            seq: 0,
            drawn,
            fed_back: Decimal::ZERO,
            at_plug: (Decimal::ZERO, Decimal::ZERO),
        }
    }

    /// Now, at the point.
    #[must_use]
    pub const fn now(&self) -> OffsetDateTime {
        self.now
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
        let reading = car.reading();
        let sent = self.wallbox.plug_in(car)?;
        self.at_plug = (exact(reading.imported), exact(reading.exported));
        self.seq = 0;
        let begin = self.reading('B', "Transaction.Begin");
        let mut sent = self.sent(sent, &begin);
        for message in &mut sent {
            edit(message, |body| {
                if body["eventType"] == "Started" {
                    body["idToken"] = json!({ "idToken": card, "type": "ISO14443" });
                }
            });
        }
        Ok(sent)
    }

    /// Let `by` pass. Every quarter hour reached is read and signed.
    pub fn advance(&mut self, by: Duration) -> Vec<Outgoing> {
        let until = self.now + by;
        let mut all = Vec::new();
        while self.now < until {
            let into = self.now.unix_timestamp().rem_euclid(QUARTER);
            let boundary = self.now.replace_nanosecond(0).unwrap_or(self.now)
                + time::Duration::seconds(QUARTER - into);
            let next = boundary.min(until);
            let sent = self.wallbox.advance((next - self.now).unsigned_abs());
            self.now = next;
            all.extend(self.sent(sent, &Value::Null));
            if next == boundary && self.transaction().is_some() {
                all.push(self.on_the_clock());
            }
        }
        all
    }

    /// Unplug the car, which ends the transaction.
    ///
    /// # Errors
    ///
    /// [`EvError::NotPlugged`] without one.
    pub fn unplug(&mut self) -> Result<(Vec<Outgoing>, Ev), EvError> {
        let end = self.reading('E', "Transaction.End");
        (self.drawn, self.fed_back) = self.registers();
        let (sent, car) = self.wallbox.unplug()?;
        Ok((self.sent(sent, &end), car))
    }

    /// The answer to a request of the CSMS, or `None` for one that is not about
    /// a charging profile.
    pub fn answer(&mut self, action: &str, payload: &str) -> Option<Result<String, CallError>> {
        self.wallbox.handle(action, payload)
    }

    /// Both registers now, in Wh.
    fn registers(&self) -> (Decimal, Decimal) {
        self.car().map_or((self.drawn, self.fed_back), |car| {
            let reading = car.reading();
            (
                self.drawn + exact(reading.imported) - self.at_plug.0,
                self.fed_back + exact(reading.exported) - self.at_plug.1,
            )
        })
    }

    /// One `meterValue`: both registers under one signature, and the state of
    /// charge.
    fn reading(&mut self, marker: char, context: &str) -> Value {
        self.page += 1;
        let (drawn, fed_back) = self.registers();
        let kwh = |wh: Decimal| (wh.trunc() / Decimal::ONE_THOUSAND).normalize();
        let record = self
            .meter
            .sign_both(self.page, marker, self.now, (kwh(drawn), kwh(fed_back)));
        let register = |measurand: &str, wh: Decimal| {
            json!({
                "value": number(wh.trunc()), "measurand": measurand, "context": context,
                "unitOfMeasure": { "unit": "Wh" },
            })
        };
        let mut import = register("Energy.Active.Import.Register", drawn);
        import["signedMeterValue"] = json!({
            "signedMeterData": record, "encodingMethod": "OCMF",
        });
        let mut sampled = vec![import, register("Energy.Active.Export.Register", fed_back)];
        if let Some(car) = self.car() {
            sampled.push(json!({
                "value": number(exact(car.soc())), "measurand": "SoC", "context": context,
                "unitOfMeasure": { "unit": "Percent" },
            }));
        }
        json!([{ "timestamp": rfc3339(self.now), "sampledValue": sampled }])
    }

    fn on_the_clock(&mut self) -> Outgoing {
        let reading = self.reading('C', "Sample.Clock");
        let mut message = Outgoing {
            action: "TransactionEvent",
            payload: json!({
                "eventType": "Updated", "timestamp": rfc3339(self.now),
                "triggerReason": "MeterValueClock", "seqNo": self.seq,
                "transactionInfo": { "transactionId": self.transaction() },
                "meterValue": reading,
            })
            .to_string(),
        };
        self.numbered(&mut message);
        message
    }

    /// The wallbox's messages with this point's own numbering, its samples
    /// replaced by `reading`.
    fn sent(&mut self, messages: Vec<Outgoing>, reading: &Value) -> Vec<Outgoing> {
        messages
            .into_iter()
            .map(|mut message| {
                if message.action == "TransactionEvent" {
                    edit(&mut message, |body| {
                        if body.get("meterValue").is_some() {
                            body["meterValue"] = reading.clone();
                        }
                    });
                    self.numbered(&mut message);
                }
                message
            })
            .collect()
    }

    fn numbered(&mut self, message: &mut Outgoing) {
        edit(message, |body| body["seqNo"] = json!(self.seq));
        self.seq += 1;
    }
}

fn edit(message: &mut Outgoing, change: impl FnOnce(&mut Value)) {
    if let Ok(mut body) = serde_json::from_str(&message.payload) {
        change(&mut body);
        message.payload = body.to_string();
    }
}

/// A JSON number with every digit of the decimal.
fn number(value: Decimal) -> Value {
    serde_json::from_str(&value.normalize().to_string()).unwrap_or_default()
}

fn rfc3339(at: OffsetDateTime) -> String {
    at.to_offset(time::UtcOffset::UTC)
        .format(&Rfc3339)
        .unwrap_or_default()
}

/// The kit's decimal as this workspace's.
fn exact(value: ocpp_kit::types::Decimal) -> Decimal {
    value.to_string().parse().unwrap_or_default()
}

fn wire(at: OffsetDateTime) -> ocpp_kit::types::DateTime {
    ocpp_kit::types::DateTime::parse(&rfc3339(at)).expect("an instant written as RFC 3339")
}

#[cfg(test)]
mod tests {
    use super::*;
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
