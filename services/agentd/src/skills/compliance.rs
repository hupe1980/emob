//! `compliance_sweep`: the points against the obligation calendar, and the
//! breaches that have not started yet.
//!
//! `emob_core::obligation::assess` judges one point on one day. This asks it
//! for every point and groups by duty, so that one duty failed by four hundred
//! points is one entry. A duty that starts within [`HORIZON`] is judged on its
//! first day, against the estate as it stands today, and a meter whose period
//! ends in it is named with its day.
//!
//! A finding is a breach the estate itself states ([`profile`]). Where it says
//! nothing, the duty is neither failed nor met: [`unstated`] asks the operator,
//! once for the whole estate.

use std::collections::{BTreeMap, BTreeSet};

use agentplane::prelude::*;
use emob_core::obligation::{Consequence, Obligation, ObligationId, Status, assess};
use emob_core::station::{self, ChargePointProfile};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::tariff::{Offer, Offers};
use super::{Hands, asked};
use crate::finding::{Finding, Kind, Report, SHOWN, Words};

/// How far ahead a duty or a meter's last day is announced.
pub const HORIZON: time::Duration = time::Duration::days(365);

/// What a run is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    /// The day the question is about.
    #[serde(with = "emob_core::wire::date")]
    pub on: time::Date,
}

/// The specialist.
#[derive(Debug)]
pub struct ComplianceSweep(pub Hands);

#[async_trait]
impl Skill for ComplianceSweep {
    fn descriptor(&self) -> SkillDescriptor {
        self.0.descriptor()
    }

    async fn invoke(
        &self,
        cx: &mut StepCtx<'_>,
        input: Tainted<Value>,
    ) -> Result<Outcome, SkillError> {
        let case: Case = asked(&input)?;
        let (read, digest): (Offers, _) = self.0.read(cx, "csmsd/offers", json!({})).await?;
        let points: Vec<ChargePointProfile> = read.offers.iter().map(profile).collect();
        let mut findings = sweep(&points, case.on, HORIZON);
        findings.extend(unstated(&read.offers, case.on, HORIZON));
        Report::reviewed(findings, digest).done()
    }
}

/// A point as the estate states it, and in order wherever it says nothing, so
/// that what fails here is stated: when it was put into service, how it is
/// metered, connected and registered.
#[must_use]
pub fn profile(offer: &Offer) -> ChargePointProfile {
    // Before every duty that asks for a new point.
    in_order(stated(offer, time::macros::date!(2010 - 01 - 01)))
}

/// The same point with nothing met that the estate does not state, put into
/// service on `on` where it names no day.
fn unmet(offer: &Offer, on: time::Date) -> ChargePointProfile {
    let mut point = stated(offer, on);
    point.metering.bills_by_energy = true;
    point
}

/// What the estate states about a point; `unknown` where it names no day.
fn stated(offer: &Offer, unknown: time::Date) -> ChargePointProfile {
    let commissioned = offer
        .commissioned
        .as_deref()
        .and_then(|day| {
            time::Date::parse(day, &time::format_description::well_known::Iso8601::DATE).ok()
        })
        .unwrap_or(unknown);
    let mut point = ChargePointProfile::bare(offer.evse.clone(), commissioned);
    point.accessibility = if offer.publicly_accessible {
        station::Accessibility::Public
    } else {
        station::Accessibility::Private
    };
    point.current_type = if offer.connector.is_dc() {
        emob_core::CurrentType::Dc
    } else {
        emob_core::CurrentType::Ac
    };
    point.connectors = vec![offer.connector];
    point.domestic_socket = offer.connector == emob_core::ConnectorType::DomesticF;
    point.rated_power_kw = offer.rated_power_kw;
    point
}

/// The same point with everything met that the estate states nothing about.
fn in_order(mut point: ChargePointProfile) -> ChargePointProfile {
    point.ad_hoc_payment = station::AdHocPayment::CardReader;
    point.digitally_connected = true;
    point.smart_recharging_capable = true;
    point.fixed_cable = true;
    point.meets_technical_requirements = true;
    point.v2g.iso15118_2 = true;
    point.v2g.iso15118_20 = true;
    point.data = station::DataPublication {
        static_data: true,
        dynamic_data: true,
        open_api: true,
        datex2: true,
    };
    point.price_transparency = station::PriceTransparency {
        energy_based: true,
        shown_at_station: true,
        components_in_prescribed_order: true,
        arbeitspreis: emob_core::ArbeitspreisIndication::PointDisplay,
        web_based_ad_hoc: false,
        arbeitspreis_stated_before_start: false,
        additional_prices: emob_core::AdditionalPrices::None,
    };
    point.registration.technical_documentation_available = true;
    point.registration.commissioning_notified_on = Some(point.commissioned_on);
    point.metering.bills_by_energy = false;
    point.grid.always_controllable = true;
    point.grid.grid_reduction_takes_priority = true;
    point.quota = station::QuotaPosture {
        publication: station::RegisterPublication::Published,
        conformity_declared: true,
        operator_code_assigned: true,
        further_identifiers: station::FurtherIdentifiers::NoneAnnounced,
    };
    point
}

/// The question to the operator: the duties, in force by the end of the horizon,
/// that depend on something the estate does not state.
///
/// Such a duty holds with everything unstated in order and fails with nothing of
/// it met. One entry for the estate, because the answer is one check of the
/// records rather than a repair at each point.
#[must_use]
pub fn unstated(offers: &[Offer], on: time::Date, ahead: time::Duration) -> Option<Finding> {
    let mut duties = BTreeMap::new();
    let mut points = BTreeSet::new();
    for offer in offers {
        let (met, unmet) = (profile(offer), unmet(offer, on));
        let fails = |point, id, day| status_on(point, id, day) == Some(Status::Failing);
        for finding in assess(&unmet, on).findings {
            let id = finding.obligation.id;
            let starts = finding.obligation.applies_from;
            let open = match finding.status {
                Status::Failing => !fails(&met, id, on),
                Status::NotYetInForce => {
                    starts <= on.saturating_add(ahead)
                        && fails(&unmet, id, starts)
                        && !fails(&met, id, starts)
                }
                _ => false,
            };
            if open {
                duties.insert(id, finding.obligation);
                points.insert(offer.evse.to_string());
            }
        }
    }
    if duties.is_empty() {
        return None;
    }
    let points: Vec<String> = points.into_iter().collect();
    let (de, en) = counted(points.len());
    let cited: BTreeSet<&str> = duties.values().map(|duty| duty.citation).collect();
    let cited = cited.into_iter().collect::<Vec<_>>().join(", ");
    let mut question = finding(
        "unstated".to_owned(),
        "unstated",
        Words::new(
            format!("{de}: zu {} Pflichten fehlen Angaben", duties.len()),
            format!("{en}: nothing is stated about {} duties", duties.len()),
        ),
        Words::new(
            format!("In den eigenen Unterlagen prüfen, ob sie erfüllt sind: {cited}"),
            format!("Check in your own records whether they are met: {cited}"),
        ),
        "",
        &points,
    );
    question.kind = Kind::Unstated;
    question.cite = None;
    Some(question)
}

/// Judge every point against the calendar, and group by duty.
///
/// Pure: the day is an argument.
#[must_use]
pub fn sweep(points: &[ChargePointProfile], on: time::Date, ahead: time::Duration) -> Vec<Finding> {
    let within = |day: time::Date| day <= on.saturating_add(ahead);
    // Keyed by the duty, which is the unit of work.
    let mut failing: BTreeMap<ObligationId, (Obligation, Vec<String>)> = BTreeMap::new();
    // By duty and day: a commencement date is one for the whole estate, an
    // Eichfrist lapses on each meter's own.
    let mut forecast: BTreeMap<(ObligationId, time::Date), (Obligation, Vec<String>)> =
        BTreeMap::new();
    // The `[MessEG §38]` deadlines inside the horizon, by day, with the period
    // end they bridge.
    let mut deadlines: BTreeMap<time::Date, (time::Date, Vec<String>)> = BTreeMap::new();

    for point in points {
        let subject = point.evse_id.to_string();
        for finding in assess(point, on).findings {
            match finding.status {
                Status::Failing => failing
                    .entry(finding.obligation.id)
                    .or_insert_with(|| (finding.obligation, Vec::new()))
                    .1
                    .push(subject.clone()),
                Status::NotYetInForce => {
                    let starts = finding.obligation.applies_from;
                    if !within(starts) {
                        continue;
                    }
                    // The same estate on the day the duty begins to bind,
                    // everything else about the point held still.
                    if status_on(point, finding.obligation.id, starts) == Some(Status::Failing) {
                        forecast
                            .entry((finding.obligation.id, starts))
                            .or_insert_with(|| (finding.obligation, Vec::new()))
                            .1
                            .push(subject.clone());
                    }
                }
                Status::Satisfied
                    if finding.obligation.id == ObligationId::EichrechtVerificationPeriod =>
                {
                    // An Eichfrist starts to fail while the point stays the
                    // same, so it is judged on the day the meter lapses, and
                    // the `[MessEG §38]` deadline is announced with it.
                    if let Ok(Some(lapses)) = point.verification_lapses_on()
                        && within(lapses)
                    {
                        forecast
                            .entry((finding.obligation.id, lapses))
                            .or_insert_with(|| (finding.obligation, Vec::new()))
                            .1
                            .push(subject.clone());
                    }
                    if let (Ok(due), Ok(expires)) = (
                        point.verification_application_due_on(),
                        point.verification_expires_on(),
                    ) && due >= on
                        && within(due)
                        && !applied_in_time(point)
                    {
                        deadlines
                            .entry(due)
                            .or_insert_with(|| (expires, Vec::new()))
                            .1
                            .push(subject.clone());
                    }
                }
                Status::Satisfied
                | Status::NotApplicable
                | Status::NoLongerInForce
                | Status::DifferentScope => {}
            }
        }
    }

    failing
        .into_values()
        .map(|(obligation, points)| advise(&obligation, &points, None))
        .chain(
            forecast
                .into_iter()
                .map(|((_, from), (obligation, points))| advise(&obligation, &points, Some(from))),
        )
        .chain(
            deadlines
                .into_iter()
                .map(|(due, (expires, points))| apply_by(due, expires, &points)),
        )
        .collect()
}

/// Whether a timely `[MessEG §38]` application is on record.
fn applied_in_time(point: &ChargePointProfile) -> bool {
    point
        .eichfrist()
        .is_ok_and(|span| span.application_timely() == Some(true))
}

/// So many points, in both languages.
fn counted(n: usize) -> (String, String) {
    if n == 1 {
        ("1 Ladepunkt".to_owned(), "1 point".to_owned())
    } else {
        (format!("{n} Ladepunkte"), format!("{n} points"))
    }
}

/// The `[MessEG §38]` deadline: the last day on which an application keeps the
/// meters in use. A late one is lawful, so it is a date and not a breach.
fn apply_by(due: time::Date, expires: time::Date, points: &[String]) -> Finding {
    let (de, en) = counted(points.len());
    finding(
        format!("messeg-38@{due}"),
        "messeg-38",
        Words::new(
            format!("{de}: Eichung bis {due} beantragen, die Eichfrist endet am {expires}"),
            format!("{en}: apply for verification by {due}, their period ends on {expires}"),
        ),
        Words::new(
            "Die Eichung beim Eichamt beantragen und den eigenen Teil anbieten; die Zähler gelten dann bis zur Prüfung als geeicht.",
            "Apply to the Eichbehörde with your own part done or offered: the meters then count as verified until the authority checks them.",
        ),
        "[MessEG §38]",
        points,
    )
}

/// One duty's status for one point on one date.
fn status_on(point: &ChargePointProfile, id: ObligationId, on: time::Date) -> Option<Status> {
    assess(point, on).status_of(id)
}

/// One duty and the points under it: failed today, or from the day in `from`.
///
/// An entitlement somebody forgoes is no breach and is not worded as one.
fn advise(obligation: &Obligation, points: &[String], from: Option<time::Date>) -> Finding {
    let (de, en) = counted(points.len());
    let one = points.len() == 1;
    let (title_de, title) = (obligation.title_de, obligation.title);
    let breaks = if one { "verletzt" } else { "verletzen" };
    let leaves = if one { "lässt" } else { "lassen" };
    let headline = match (obligation.consequence, from) {
        (Consequence::Breach, None) => Words::new(
            format!("{de} {breaks}: {title_de}"),
            format!("{en} {}: {title}", if one { "fails" } else { "fail" }),
        ),
        (Consequence::Breach, Some(from)) => Words::new(
            format!("{de} {breaks} ab {from}: {title_de}"),
            format!("{en} will fail from {from}: {title}"),
        ),
        (Consequence::ForgoneEntitlement, None) => Words::new(
            format!("{de} {leaves} einen Anspruch liegen: {title_de}"),
            format!(
                "{en} {} an entitlement: {title}",
                if one { "forgoes" } else { "forgo" }
            ),
        ),
        (Consequence::ForgoneEntitlement, Some(from)) => Words::new(
            format!("{de} {leaves} ab {from} einen Anspruch liegen: {title_de}"),
            format!("{en} will forgo an entitlement from {from}: {title}"),
        ),
    };
    // A duty has one first day, a meter its own last one: only those differ.
    let id = obligation.id.to_string();
    let key = match from {
        Some(day) if day != obligation.applies_from => format!("{id}@{day}"),
        _ => id.clone(),
    };
    finding(
        key,
        &id,
        headline,
        // The calendar's own remedy, which it states in English only.
        Words::new(obligation.remedy, obligation.remedy),
        obligation.citation,
        points,
    )
}

fn finding(
    key: String,
    subject: &str,
    headline: Words,
    next: Words,
    cite: &str,
    points: &[String],
) -> Finding {
    Finding {
        key,
        kind: Kind::Duty,
        subject: subject.to_owned(),
        headline,
        next: Some(next),
        cite: Some(cite.to_owned()),
        why: None,
        fault: None,
        evidence: points.iter().take(SHOWN).cloned().collect(),
        covers: points.len(),
        energy: None,
        tried: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::macros::date;

    /// A fast public post that takes cards and meets everything the calendar
    /// asks of it.
    fn compliant(id: &str, commissioned: time::Date) -> ChargePointProfile {
        profile(&Offer {
            evse: id.parse().expect("an EVSE id"),
            publicly_accessible: true,
            connector: emob_core::ConnectorType::Iec62196T2Combo,
            rated_power_kw: 150.into(),
            commissioned: Some(commissioned.to_string()),
            tariffs: Vec::new(),
        })
    }

    const FOREVER: time::Duration = time::Duration::days(365 * 100);

    fn about<'a>(findings: &'a [Finding], needle: &str) -> Vec<&'a Finding> {
        findings
            .iter()
            .filter(|f| f.key.contains(needle) || f.cite.as_deref() == Some(needle))
            .collect()
    }

    #[test]
    fn a_dynamic_data_gap_is_grouped_with_its_source_and_a_private_point_left_out() {
        let on = date!(2025 - 04 - 14);
        let mut paid = compliant("DE*ABC*E00001", date!(2024 - 07 - 01));
        paid.data.dynamic_data = false;
        let mut free = compliant("DE*ABC*E00002", date!(2024 - 07 - 01));
        free.requires_payment = false;
        free.data.dynamic_data = false;
        let mut private = compliant("DE*ABC*E00003", date!(2024 - 07 - 01));
        private.accessibility = station::Accessibility::Private;
        private.data.dynamic_data = false;
        let findings = sweep(&[paid, free, private], on, FOREVER);
        let found = about(&findings, "[AFIR Art. 20(2)(f)]");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].evidence, ["DE*ABC*E00001", "DE*ABC*E00002"]);
        assert!(found[0].next.as_ref().unwrap().en.contains("ad-hoc price"));
    }

    // 071-agents-do-the-work/SR-501
    #[test]
    fn sr_501_one_duty_failed_by_four_hundred_points_is_one_finding() {
        let points: Vec<_> = (1..=400)
            .map(|n| {
                let mut point = compliant(&format!("DE*ABC*E{n:05}"), date!(2025 - 06 - 01));
                point.digitally_connected = false;
                point
            })
            .collect();
        let findings = sweep(&points, date!(2026 - 09 - 01), FOREVER);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].covers, 400);
        assert_eq!(findings[0].evidence.len(), SHOWN);
        assert_eq!(findings[0].cite.as_deref(), Some("[AFIR Art. 5(7)]"));
    }

    #[test]
    fn a_duty_that_has_not_started_is_named_with_its_day_inside_the_horizon_alone() {
        let on = date!(2026 - 09 - 01);
        let mut point = compliant("DE*ABC*E00001", date!(2025 - 06 - 01));
        point.renovated_on = Some(date!(2027 - 03 - 01));
        point.v2g.iso15118_20 = false;
        let ahead = sweep(&[point.clone()], on, HORIZON);
        let forecast = about(&ahead, "[DA-656 Anh. 2.1.2]");
        assert_eq!(forecast.len(), 1, "{ahead:?}");
        assert!(forecast[0].headline.de.contains("ab 2027-01-01"));
        assert_eq!(sweep(&[point.clone()], on, time::Duration::days(30)), []);
        point.v2g.iso15118_20 = true;
        assert_eq!(sweep(&[point], on, HORIZON), []);
    }

    /// Bills by energy off a meter placed on the market on 15 March 2018: its
    /// period ends on 31 December 2026, its `[MessEG §38]` deadline is 22 October.
    fn metered(id: &str) -> ChargePointProfile {
        let mut point = compliant(id, date!(2019 - 06 - 01));
        point.metering.bills_by_energy = true;
        point.metering.mid_conformity_assessed = true;
        point.metering.signed_values = true;
        point.metering.intervention_records_retained = true;
        point.placed_on_market_on = Some(date!(2018 - 03 - 15));
        point
    }

    const PERIOD: &str = "eichrecht-verification-period";

    // 057-eichfrist-from-metering/SR-416
    #[test]
    fn a_meter_that_lapses_inside_the_horizon_is_named_with_its_day_and_its_deadline() {
        let mut later = metered("DE*ABC*E00003");
        later.placed_on_market_on = Some(date!(2019 - 03 - 15));
        let points = [metered("DE*ABC*E00001"), metered("DE*ABC*E00002"), later];
        let findings = sweep(&points, date!(2026 - 09 - 01), time::Duration::days(180));
        let lapse = about(&findings, PERIOD);
        assert_eq!(lapse.len(), 1, "{findings:?}");
        assert!(lapse[0].headline.en.contains("from 2027-01-01"));
        assert_eq!(lapse[0].cite.as_deref(), Some("[MessEG §37(1)]"));
        assert_eq!(lapse[0].evidence, ["DE*ABC*E00001", "DE*ABC*E00002"]);
        let deadline = about(&findings, "[MessEG §38]");
        assert_eq!(deadline.len(), 1, "{findings:?}");
        assert!(deadline[0].headline.en.contains("by 2026-10-22"));
        assert!(deadline[0].headline.en.contains("ends on 2026-12-31"));
        assert_eq!(deadline[0].covers, 2);
    }

    // 057-eichfrist-from-metering/SR-416
    #[test]
    fn a_timely_application_takes_the_meter_off_both_lists() {
        let mut applied = metered("DE*ABC*E00001");
        applied.metering.application = Some(emob_core::VerificationApplication {
            applied_on: date!(2026 - 09 - 01),
            checked_on: None,
        });
        assert_eq!(sweep(&[applied], date!(2026 - 09 - 01), HORIZON), []);
    }

    #[test]
    fn a_lapsed_meter_is_a_failure_today_and_a_passed_deadline_is_not_repeated() {
        let points = [metered("DE*ABC*E00001")];
        let lapsed = sweep(&points, date!(2027 - 01 - 01), HORIZON);
        assert_eq!(about(&lapsed, PERIOD).len(), 1, "{lapsed:?}");
        assert!(lapsed[0].headline.en.starts_with("1 point fails"));
        let late = sweep(&points, date!(2026 - 11 - 01), HORIZON);
        assert_eq!(about(&late, PERIOD).len(), 1);
        assert!(about(&late, "[MessEG §38]").is_empty(), "{late:?}");
    }

    #[test]
    fn a_forgone_entitlement_is_not_worded_as_a_breach() {
        let mut point = compliant("DE*ABC*E00001", date!(2025 - 06 - 01));
        point.quota = station::QuotaPosture::default();
        let findings = sweep(&[point], date!(2026 - 09 - 01), FOREVER);
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].cite.as_deref(), Some("[38k §6(3)]"));
        assert!(findings[0].headline.en.contains("forgoes an entitlement"));
        assert!(!findings[0].headline.en.contains("fail"));
    }

    // 071-agents-do-the-work/SR-501
    #[test]
    fn sr_501_what_the_estate_does_not_state_is_a_question_and_a_wrong_connector_a_breach() {
        let on = date!(2026 - 09 - 01);
        let point = |connector, commissioned: Option<&str>| Offer {
            evse: "DE*ABC*E00001".parse().unwrap(),
            publicly_accessible: true,
            connector,
            rated_power_kw: 22.into(),
            commissioned: commissioned.map(str::to_owned),
            tariffs: Vec::new(),
        };
        let offer = |connector, commissioned| profile(&point(connector, commissioned));
        let ask = |commissioned| {
            let point = point(emob_core::ConnectorType::Iec62196T2, commissioned);
            unstated(&[point.clone(), point], on, HORIZON).expect("a question")
        };
        // One entry however many points; it names the duties, none as met.
        let asked = ask(Some("2025-06-01"));
        assert_eq!((asked.kind, asked.covers), (Kind::Unstated, 1));
        let next = asked.next.unwrap();
        assert!(next.en.contains("[AFIR Art. 5(1)]"), "{}", next.en);
        assert!(next.en.contains("[MessEG §33"), "{}", next.en);
        // Without its day, a duty of new points is asked as well.
        assert!(ask(None).next.unwrap().en.len() >= next.en.len());
        // It comes after what is broken.
        let mut ranked = vec![ask(None), apply_by(on, on, &["x".to_owned()])];
        crate::finding::rank(&mut ranked);
        assert_eq!(ranked[1].kind, Kind::Unstated);

        for connector in [
            emob_core::ConnectorType::Iec62196T2,
            emob_core::ConnectorType::Iec62196T2Combo,
        ] {
            for commissioned in [None, Some("2025-06-01")] {
                let public = offer(connector, commissioned);
                let mut private = public.clone();
                private.accessibility = station::Accessibility::Private;
                assert_eq!(sweep(&[public, private], on, HORIZON), []);
            }
        }
        let wrong = [offer(
            emob_core::ConnectorType::Iec62196T1,
            Some("2025-06-01"),
        )];
        let findings = sweep(&wrong, on, HORIZON);
        assert!(!findings.is_empty());
        assert!(findings.iter().all(|f| f.kind == Kind::Duty));
    }
}
