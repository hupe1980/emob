//! `tariff_review`: which tariffs are unlawful at which points.
//!
//! `emob_tariff::check_at` judges a tariff at one power in one country, because
//! `[AFIR Art. 5(4)]` binds it at the power it is offered at: one per-minute
//! price is lawful at a 22 kW post in Austria and a breach at a 150 kW charger.
//! This asks for each pairing, and for each later version of a tariff too.

use std::collections::BTreeMap;

use agentplane::prelude::*;
use emob_core::{ConnectorType, EvseId};
use emob_tariff::{Objection, Tariff, check_at};
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Hands;
use crate::finding::{Finding, Kind, Report, SHOWN, Words};

/// One point, and every price it offers now or will, as `csmsd` answers it.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Offer {
    /// The point.
    pub evse: EvseId,
    /// Whether the public may use it.
    pub publicly_accessible: bool,
    /// Its connector.
    pub connector: ConnectorType,
    /// Its rated power, which the 50 kW threshold is read against.
    pub rated_power_kw: Decimal,
    /// When it was put into service, `YYYY-MM-DD`.
    pub commissioned: Option<String>,
    /// The version of its tariff in force, and each later one.
    pub tariffs: Vec<Tariff>,
}

/// The answer of `csmsd/offers`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Offers {
    /// The points.
    pub offers: Vec<Offer>,
}

/// The specialist.
#[derive(Debug)]
pub struct TariffReview(pub Hands);

#[async_trait]
impl Skill for TariffReview {
    fn descriptor(&self) -> SkillDescriptor {
        self.0.descriptor()
    }

    async fn invoke(
        &self,
        cx: &mut StepCtx<'_>,
        _input: Tainted<Value>,
    ) -> Result<Outcome, SkillError> {
        let (read, digest) = self.0.read(cx, "csmsd/offers", json!({})).await?;
        Report::reviewed(review(&read), digest).done()
    }
}

/// Check each tariff at each power it is offered at, and group by objection.
#[must_use]
pub fn review(read: &Offers) -> Vec<Finding> {
    type Points = (Objection, Option<time::OffsetDateTime>, Vec<String>);
    let mut found: BTreeMap<(String, String), Points> = BTreeMap::new();
    for offer in &read.offers {
        for tariff in &offer.tariffs {
            for objection in
                check_at(tariff, offer.rated_power_kw, offer.evse.country_code()).breaches()
            {
                let from = tariff.valid_from;
                let (_, first, points) = found
                    .entry((tariff.id.to_string(), objection.to_string()))
                    .or_insert_with(|| (objection.clone(), from, Vec::new()));
                *first = (*first).min(from);
                let point = offer.evse.to_string();
                if !points.contains(&point) {
                    points.push(point);
                }
            }
        }
    }
    found
        .into_iter()
        .map(|((tariff, detail), (objection, from, points))| {
            let n = points.len();
            let (de, en) = from.map_or_else(Default::default, |from| {
                let day = from.date();
                (format!(", gültig ab {day}"), format!(", valid from {day}"))
            });
            let (at_de, at_en) = if n == 1 {
                ("1 Ladepunkt".to_owned(), "1 point".to_owned())
            } else {
                (format!("{n} Ladepunkten"), format!("{n} points"))
            };
            let (next, cite) = remedy(&objection, &detail);
            Finding {
                key: format!("{tariff}|{detail}"),
                kind: Kind::Tariff,
                subject: tariff.clone(),
                headline: Words::new(
                    format!("Tarif {tariff}{de}: an {at_de} nicht zulässig"),
                    format!("Tariff {tariff}{en}: unlawful at {at_en}"),
                ),
                next: Some(next),
                cite: Some(cite.to_owned()),
                why: None,
                fault: None,
                evidence: points.into_iter().take(SHOWN).collect(),
                covers: n,
                energy: None,
                tried: Vec::new(),
            }
        })
        .collect()
}

/// What fixes an objection, and the rule behind it.
fn remedy(objection: &Objection, detail: &str) -> (Words, &'static str) {
    const AFIR: &str = "[AFIR Art. 5(4)]";
    let words = |de: &str, en: &str| Words::new(de, en);
    match objection {
        Objection::NoArbeitspreis => (
            words(
                "In Deutschland braucht der Ad-hoc-Preis bei jeder Leistung einen Preis je kWh. Dem Tarif eine Energiekomponente geben.",
                "In Germany an ad-hoc price states a price per kWh at any power. Add an energy component to the tariff.",
            ),
            "[PAngV §14(2)]",
        ),
        Objection::NotEnergyBased => (
            words(
                "Ab 50 kW muss der Ad-hoc-Preis auf einem Preis je kWh beruhen. Dem Tarif eine Energiekomponente geben oder an diesen Ladepunkten einen anderen anbieten.",
                "At 50 kW and above the ad-hoc price is based on a price per kWh. Add an energy component, or offer another tariff at these points.",
            ),
            AFIR,
        ),
        Objection::ChargesForChargingTime => (
            words(
                "Ab 50 kW darf Zeit nur als Blockiergebühr kosten, nicht während des Ladens. Die Komponente auf PARKING_TIME umstellen.",
                "At 50 kW and above, time may only cost as an occupancy fee, not while charging. Move the component to PARKING_TIME.",
            ),
            AFIR,
        ),
        Objection::ChargesPerSession => (
            words(
                "Ab 50 kW sind nur ein Preis je kWh und eine Blockiergebühr vorgesehen. Die Startgebühr entfernen.",
                "At 50 kW and above only a price per kWh and an occupancy fee are provided for. Remove the fee per session.",
            ),
            AFIR,
        ),
        Objection::NotShowablePerMinute { .. } => (
            words(
                "Der Stundenpreis lässt sich nicht genau je Minute angeben. Einen Stundenpreis wählen, der durch drei teilbar ist.",
                "The hourly rate has no exact price per minute. Quote an hourly rate divisible by three.",
            ),
            AFIR,
        ),
        Objection::CannotBeEvaluated { .. } => (
            words(
                "Eine Einschränkung im Tarif kann vor dem Laden nicht beurteilt werden, also ist der Preis nicht angebbar. Das Element ändern oder entfernen.",
                "A restriction in the tariff cannot be judged before the session, so its price cannot be shown. Change or remove the element.",
            ),
            AFIR,
        ),
        Objection::NoGesamtpreis { .. } => (
            words(
                "Der Preis ist netto und nennt keinen Steuersatz. Den Steuersatz ergänzen, damit der Gesamtpreis angegeben werden kann.",
                "The price is net and states no VAT rate. Add the rate so that the total price can be shown.",
            ),
            "[PAngV §3(1)]",
        ),
        // The rest are faults of the document itself, in the check's own English.
        _ => (Words::new(detail, detail), AFIR),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emob_core::Currency;
    use emob_tariff::{Dimension, PriceComponent, TariffKind, TaxIncluded};

    fn tariff(id: &str, component: PriceComponent) -> Tariff {
        let mut tariff = Tariff::simple(
            id.parse().unwrap(),
            Currency::EUR,
            TariffKind::AdHoc,
            emob_core::TimeZone::new("Europe/Berlin").unwrap(),
            vec![component],
        );
        tariff.tax_included = TaxIncluded::Yes;
        tariff
    }

    fn per_minute() -> Tariff {
        tariff(
            "by-the-minute",
            PriceComponent::new(Dimension::Time, "6.00".parse().unwrap()),
        )
    }

    fn offer(id: &str, kw: u32, tariffs: Vec<Tariff>) -> Offer {
        Offer {
            evse: id.parse().unwrap(),
            publicly_accessible: true,
            connector: ConnectorType::Iec62196T2,
            rated_power_kw: kw.into(),
            commissioned: None,
            tariffs,
        }
    }

    #[test]
    fn one_tariff_is_lawful_at_some_points_and_each_finding_names_the_others() {
        let findings = review(&Offers {
            offers: [("AT*ABC*E1", 22), ("AT*ABC*E2", 22), ("AT*ABC*E3", 150)]
                .map(|(id, kw)| offer(id, kw, vec![per_minute()]))
                .into(),
        });
        // No price per kWh, and time charged while charging: two things to fix.
        assert_eq!(findings.len(), 2, "{findings:?}");
        for finding in &findings {
            assert_eq!(finding.evidence, ["AT*ABC*E3"]);
            assert_eq!(finding.subject, "by-the-minute");
            assert_eq!(finding.cite.as_deref(), Some("[AFIR Art. 5(4)]"));
        }
    }

    #[test]
    fn a_german_point_needs_a_price_per_kwh_at_any_power() {
        let findings = review(&Offers {
            offers: ["AT*ABC*E1", "DE*ABC*E1"]
                .map(|id| offer(id, 22, vec![per_minute()]))
                .into(),
        });
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].evidence, ["DE*ABC*E1"]);
        assert_eq!(findings[0].cite.as_deref(), Some("[PAngV §14(2)]"));
    }

    // 071-agents-do-the-work/SR-501
    #[test]
    fn sr_501_a_later_version_is_found_before_it_is_in_force_and_a_lawful_tariff_never() {
        let lawful = || {
            tariff(
                "ad-hoc",
                PriceComponent::new(Dimension::Energy, "0.49".parse().unwrap())
                    .with_step_size(1000),
            )
        };
        let fine = Offers {
            offers: vec![offer("DE*ABC*E1", 150, vec![lawful()])],
        };
        assert_eq!(review(&fine), [], "a block size is lawful");
        let mut later = per_minute();
        later.id = "ad-hoc".parse().unwrap();
        later.valid_from = Some(time::macros::datetime!(2027-01-01 00:00 +1));
        let findings = review(&Offers {
            offers: vec![offer("DE*ABC*E1", 22, vec![lawful(), later])],
        });
        assert_eq!(findings.len(), 1);
        assert!(findings[0].headline.de.contains("gültig ab 2027-01-01"));
    }
}
