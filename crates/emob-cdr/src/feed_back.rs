//! What a driver is paid for the energy their car fed back.
//!
//! A discharge is a record of its own, [`Direction::Export`], and [`Cdr::rerated_with`] refuses
//! to price it like a draw. Its price is the tariff's [`feed_back`](Tariff::feed_back). The
//! result is a credit beside the draw's price, never subtracted from it.

use emob_core::{Direction, Money, TariffId};
use emob_tariff::{Tariff, TariffFingerprint};
use rust_decimal::Decimal;

use crate::{Cdr, CdrError};

/// What one discharge earned, and which tariff said so.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct FeedBackCredit {
    /// The tariff the driver was shown before the start.
    pub tariff_id: TariffId,
    /// The same, by content.
    pub tariff_fingerprint: TariffFingerprint,
    /// The price per kWh.
    pub per_kwh: Decimal,
    /// Energy times price, to the minor unit. Positive: owed to the driver.
    pub amount: Money,
}

impl FeedBackCredit {
    /// The credit for a discharge, or `None` where the tariff pays nothing.
    ///
    /// # Errors
    ///
    /// [`CdrError::NotFedBack`] for a draw, [`CdrError::EnergyNotBillable`]
    /// without signed evidence that holds `[MessEG §33]`, and
    /// [`CdrError::TariffNotInForce`] for a tariff the driver was not shown.
    pub fn of(cdr: &Cdr, tariff: &Tariff) -> Result<Option<Self>, CdrError> {
        if cdr.direction != Direction::Export {
            return Err(CdrError::NotFedBack);
        }
        if cdr.evidence.as_ref().is_none_or(|e| !e.energy_billable) {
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
        Ok(tariff.feed_back.map(|per_kwh| Self {
            tariff_id: tariff.id.clone(),
            tariff_fingerprint: tariff.fingerprint(),
            per_kwh,
            amount: Money::new(cdr.total_energy.kwh() * per_kwh, tariff.currency)
                .round_to_minor_unit(),
        }))
    }
}

#[cfg(test)]
mod tests {
    use emob_core::{Currency, Energy, IdentificationStrength, TimeZone};
    use emob_session::{
        Authorization, EndReason, MeterReading, MeterSeries, ReadingContext, Session, SessionState,
    };
    use emob_tariff::{Dimension, PriceComponent, TariffKind};
    use time::macros::datetime;

    use super::*;
    use crate::{CdrBuilder, EvidenceRef};

    /// A car that drew 10 kWh, then fed back 2.505 kWh.
    fn session() -> Session {
        let at = |minute| datetime!(2026-06-01 10:00 UTC) + time::Duration::minutes(minute);
        let mut session = Session::open(
            "s-1".parse().unwrap(),
            "DE*AB7*E840*6487".parse().unwrap(),
            Authorization::ad_hoc(),
            at(0),
        );
        session
            .transition_to(SessionState::Charging, at(0))
            .unwrap();
        for (direction, readings) in [
            (Direction::Import, ["100.000", "110.000", "110.000"]),
            (Direction::Export, ["5.000", "5.000", "7.505"]),
        ] {
            let contexts = [
                ReadingContext::TransactionBegin,
                ReadingContext::SampleClock,
                ReadingContext::TransactionEnd,
            ];
            let readings = readings
                .iter()
                .zip([0, 30, 60])
                .zip(contexts)
                .map(|((kwh, minute), context)| {
                    let energy = Energy::from_kwh(kwh.parse().unwrap()).unwrap();
                    MeterReading::new(at(minute), energy, direction, context).signed()
                })
                .collect();
            session
                .attach_series(MeterSeries::new(direction, readings).unwrap())
                .unwrap();
        }
        session.end(at(60), EndReason::Local).unwrap();
        session
    }

    fn record(direction: Direction) -> CdrBuilder<'static> {
        CdrBuilder::from_session(&session(), direction)
            .unwrap()
            .key("DE*ABC".parse().unwrap(), "s-1".parse().unwrap())
            .evidence(EvidenceRef {
                encoding_method: "OCMF".into(),
                payload_digests: vec![[1; 32]],
                identification_strength: IdentificationStrength::Trusted,
                energy_billable: true,
                duration_billable: true,
                direction: Some(direction),
                compensated_loss: None,
                tariff_changes: Vec::new(),
            })
    }

    fn tariff() -> Tariff {
        Tariff::simple(
            "ad-hoc".parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            TimeZone::new("Europe/Berlin").unwrap(),
            vec![PriceComponent::new(
                Dimension::Energy,
                "0.49".parse().unwrap(),
            )],
        )
    }

    // 074-feed-back-charging/FR-004
    #[test]
    fn a_discharge_is_credited_and_the_draw_is_billed_in_full() {
        let paying = tariff().paying_feed_back("0.18".parse().unwrap());
        let draw = record(Direction::Import)
            .rated_with(&paying)
            .build()
            .unwrap();
        assert_eq!(draw.total_cost().unwrap().to_string(), "4.90 EUR");
        assert_eq!(
            FeedBackCredit::of(&draw, &paying),
            Err(CdrError::NotFedBack)
        );

        let back = record(Direction::Export).build().unwrap();
        let credit = FeedBackCredit::of(&back, &paying).unwrap().unwrap();
        // 2.505 kWh at 0.18 is 0.4509.
        assert_eq!(credit.amount.to_string(), "0.45 EUR");
        assert_eq!(credit.tariff_fingerprint, paying.fingerprint());
        assert_eq!(FeedBackCredit::of(&back, &tariff()), Ok(None));
    }

    // 074-feed-back-charging/FR-004
    #[test]
    fn a_discharge_is_never_priced_as_a_draw() {
        assert_eq!(
            record(Direction::Export).rated_with(&tariff()).build(),
            Err(CdrError::FedBackNotPriced)
        );
        let back = record(Direction::Export).build().unwrap();
        assert_eq!(
            back.rerated_with(&tariff()),
            Err(CdrError::FedBackNotPriced)
        );
    }

    // 074-feed-back-charging/FR-004
    #[test]
    fn a_discharge_without_evidence_that_holds_earns_nothing() {
        let paying = tariff().paying_feed_back("0.18".parse().unwrap());
        let mut back = record(Direction::Export).build().unwrap();
        back.evidence.as_mut().unwrap().energy_billable = false;
        assert_eq!(
            FeedBackCredit::of(&back, &paying),
            Err(CdrError::EnergyNotBillable)
        );
        back.evidence = None;
        assert_eq!(
            FeedBackCredit::of(&back, &paying),
            Err(CdrError::EnergyNotBillable)
        );
    }
}
