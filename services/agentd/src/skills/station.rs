//! `station_recovery`: brings a faulted station back, and hands over what it
//! cannot.
//!
//! It looks, asks the station for its state, resets or unlocks where the fault
//! allows it, and then looks again until the point is well: an accepted reset
//! is not a recovered station. A fault that is a person's, a point somebody
//! charges at and a station whose last command is unanswered are not touched,
//! and `csmsd` refuses those commands too.

use std::time::Duration;

use agentplane::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Hands, asked};
use crate::finding::{Finding, Kind, Outcome, Report, Step, Words};

/// How long the agent waits, and how often it tries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pace {
    /// For a report the station was asked for.
    pub report: Duration,
    /// Between two looks after a command.
    pub look: Duration,
    /// How many looks a command is given to work.
    pub looks: u32,
    /// Between two attempts.
    pub backoff: Duration,
    /// How many resets or unlocks one fault gets.
    pub attempts: u32,
    /// A fault that returns within this time after a recovery is a person's.
    pub quiet: Duration,
}

impl Default for Pace {
    fn default() -> Self {
        Self {
            report: Duration::from_secs(10),
            look: Duration::from_secs(30),
            looks: 6,
            backoff: Duration::from_mins(5),
            attempts: 2,
            quiet: Duration::from_hours(1),
        }
    }
}

/// What a run is asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    /// The station.
    pub station: String,
    /// Whether an agent brought it back within [`Pace::quiet`].
    pub returned: bool,
    /// How patient to be.
    pub pace: Pace,
}

/// One station, as `csmsd` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Station {
    /// Its OCPP identity.
    pub station: String,
    /// Whether it is connected.
    pub online: bool,
    /// What the point is doing.
    pub status: String,
    /// The error code of its fault.
    pub fault: Option<String>,
    /// `reset`, `unlock` or `person`.
    pub remedy: Option<String>,
    /// Whether a transaction runs there.
    pub charging: bool,
    /// Whether an agent's command there is unanswered.
    pub held: bool,
}

impl Station {
    /// Whether it needs an agent's look.
    #[must_use]
    pub fn faulted(&self) -> bool {
        self.online && self.status == "faulted"
    }

    /// Whether it works: connected, and in a state that is no fault.
    #[must_use]
    pub fn well(&self) -> bool {
        self.online && self.status != "faulted" && self.status != "unknown"
    }
}

/// The answer of `csmsd/stations`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Stations {
    /// The stations of the agent's party.
    pub stations: Vec<Station>,
}

/// The specialist.
#[derive(Debug)]
pub struct StationRecovery(pub Hands);

/// Why a station is a person's now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Why {
    /// The fault is one of the installation, or the station names none.
    Person,
    /// It was brought back and failed again.
    Returned,
    /// The attempts did not help.
    Still,
    /// A command may have arrived and nobody knows.
    Unanswered,
    /// The station or the manifest refuses the command.
    Refused,
}

impl Why {
    const fn word(self) -> &'static str {
        match self {
            Self::Person => "fault_for_a_person",
            Self::Returned => "returned",
            Self::Still => "still_faulted",
            Self::Unanswered => "unanswered",
            Self::Refused => "refused",
        }
    }
}

fn hand_over(seen: &Station, why: Why, steps: Vec<Step>) -> Report {
    let station = &seen.station;
    let (de, en) = seen.fault.as_ref().map_or_else(
        || {
            (
                " ohne Fehlercode".to_owned(),
                " without an error code".to_owned(),
            )
        },
        |code| (format!(" ({code})"), format!(" ({code})")),
    );
    let (headline, next) = match why {
        Why::Person => (
            Words::new(
                format!("{station} ist gestört{de}"),
                format!("{station} is faulted{en}"),
            ),
            Words::new(
                "Vor Ort prüfen lassen. Ein Neustart ist hier nicht zulässig oder nicht begründet, es wurde keiner versucht.",
                "Have it checked on site. A restart is not allowed here or not justified, and none was tried.",
            ),
        ),
        Why::Returned => (
            Words::new(
                format!("{station} fällt nach dem Neustart wieder aus{de}"),
                format!("{station} fails again after its restart{en}"),
            ),
            Words::new(
                "Den Hersteller einschalten: Ein weiterer Neustart würde den Fehler nur verdecken.",
                "Call the manufacturer in: one more restart would only hide the fault.",
            ),
        ),
        Why::Still => (
            Words::new(
                format!("{station} ist nach dem Eingriff weiter gestört{de}"),
                format!("{station} is still faulted after the attempt{en}"),
            ),
            Words::new(
                "Station vor Ort prüfen lassen.",
                "Have the station checked on site.",
            ),
        ),
        Why::Unanswered => (
            Words::new(
                format!("{station} hat auf den Befehl nicht geantwortet{de}"),
                format!("{station} did not answer the command{en}"),
            ),
            Words::new(
                "Verbindung und Zustand der Station prüfen und den offenen Befehl abschließen.",
                "Check the station's link and state, and settle the open command.",
            ),
        ),
        Why::Refused => (
            Words::new(
                format!("{station} ist gestört und nimmt den Befehl nicht an{de}"),
                format!("{station} is faulted and does not take the command{en}"),
            ),
            Words::new(
                "Station vor Ort neu starten oder prüfen lassen.",
                "Have the station restarted or checked on site.",
            ),
        ),
    };
    let mut report = Report::of(Outcome::HandedOver, Some(why.word()), steps.clone());
    report.findings.push(Finding {
        key: station.clone(),
        kind: Kind::Station,
        subject: station.clone(),
        headline,
        next: Some(next),
        cite: None,
        why: None,
        fault: seen.fault.clone(),
        evidence: vec![station.clone()],
        covers: 1,
        energy: None,
        tried: steps,
    });
    report
}

/// What a look alone decides; `None` where the agent may act.
fn settled(seen: &Station, steps: &[Step]) -> Option<Report> {
    let left = |why| Some(Report::of(Outcome::Left, Some(why), steps.to_vec()));
    if seen.well() {
        // Well after a command is recovered; the caller says when.
        return Some(Report::of(Outcome::Healthy, None, steps.to_vec()));
    }
    if !seen.online {
        return left("offline");
    }
    if seen.status != "faulted" {
        return left("no_status");
    }
    if seen.held {
        return left("unsettled");
    }
    if seen.remedy.as_deref() == Some("person") {
        return Some(hand_over(seen, Why::Person, steps.to_vec()));
    }
    if seen.charging {
        return left("transaction_running");
    }
    None
}

impl StationRecovery {
    async fn look(
        &self,
        cx: &mut StepCtx<'_>,
        station: &str,
    ) -> Result<Option<Station>, SkillError> {
        let (read, _): (Stations, _) = self
            .0
            .read(cx, "csmsd/stations", json!({ "station": station }))
            .await?;
        Ok(read.stations.into_iter().next())
    }

    async fn ask_state(&self, cx: &mut StepCtx<'_>, station: &str) -> Result<Step, SkillError> {
        self.0
            .command(
                cx,
                "csmsd/trigger_message",
                json!({ "station": station, "message": "StatusNotification" }),
            )
            .await
    }

    /// Look until the station is well or the looks are used up.
    async fn verify(
        &self,
        cx: &mut StepCtx<'_>,
        case: &Case,
        unlocked: bool,
    ) -> Result<Option<Station>, SkillError> {
        if unlocked {
            // An unlock is no boot: the state after it is asked for.
            self.ask_state(cx, &case.station).await?;
        }
        let mut last = None;
        for _ in 0..case.pace.looks {
            cx.sleep(case.pace.look).await?;
            last = self.look(cx, &case.station).await?;
            if last.as_ref().is_none_or(Station::well) {
                break;
            }
        }
        Ok(last)
    }

    async fn recover(&self, cx: &mut StepCtx<'_>, case: &Case) -> Result<Report, SkillError> {
        let mut steps = Vec::new();
        let gone = |steps| Report::of(Outcome::Healthy, Some("not_registered"), steps);
        let Some(seen) = self.look(cx, &case.station).await? else {
            return Ok(gone(steps));
        };
        // Connected and without a status, it is asked for one first.
        if !(seen.online && seen.status == "unknown")
            && let Some(report) = settled(&seen, &steps)
        {
            return Ok(report);
        }
        if case.returned && seen.faulted() {
            return Ok(hand_over(&seen, Why::Returned, steps));
        }
        steps.push(self.ask_state(cx, &case.station).await?);
        cx.sleep(case.pace.report).await?;
        for attempt in 1..=case.pace.attempts {
            if attempt > 1 {
                cx.sleep(case.pace.backoff).await?;
            }
            let Some(seen) = self.look(cx, &case.station).await? else {
                return Ok(gone(steps));
            };
            if let Some(mut report) = settled(&seen, &steps) {
                if attempt > 1 && report.outcome == Outcome::Healthy {
                    report.outcome = Outcome::Recovered;
                }
                return Ok(report);
            }
            let tool = match seen.remedy.as_deref() {
                Some("reset") => "csmsd/reset",
                Some("unlock") => "csmsd/unlock_connector",
                // It names no code: nothing says that a restart is safe.
                _ => return Ok(hand_over(&seen, Why::Person, steps)),
            };
            let step = self
                .0
                .command(cx, tool, json!({ "station": case.station, "connector": 1 }))
                .await?;
            let (answer, reason) = (step.answer.clone(), step.reason.clone());
            steps.push(step);
            match (answer.as_str(), reason.as_deref()) {
                ("refused", Some("not_granted" | "manifest_changed" | "other_party"))
                | ("rejected" | "not_supported", _) => {
                    return Ok(hand_over(&seen, Why::Refused, steps));
                }
                ("refused", Some("fault_for_a_person")) => {
                    return Ok(hand_over(&seen, Why::Person, steps));
                }
                ("refused", reason) => {
                    return Ok(Report::of(Outcome::Left, reason, steps));
                }
                _ => {}
            }
            let Some(after) = self.verify(cx, case, tool.ends_with("connector")).await? else {
                return Ok(gone(steps));
            };
            if after.well() {
                return Ok(Report::of(Outcome::Recovered, None, steps));
            }
            // Nobody knows whether it arrived: it is not sent a second time.
            if answer == "unknown" {
                return Ok(hand_over(&seen, Why::Unanswered, steps));
            }
            if !after.online || attempt == case.pace.attempts {
                return Ok(hand_over(&seen, Why::Still, steps));
            }
        }
        // No attempts at all is a pace nobody ships.
        Ok(Report::of(Outcome::Left, Some("no_attempts"), steps))
    }
}

#[async_trait]
impl Skill for StationRecovery {
    fn descriptor(&self) -> SkillDescriptor {
        self.0.descriptor()
    }

    async fn invoke(
        &self,
        cx: &mut StepCtx<'_>,
        input: Tainted<Value>,
    ) -> Result<agentplane::prelude::Outcome, SkillError> {
        let case: Case = asked(&input)?;
        self.recover(cx, &case).await?.done()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station() -> Station {
        Station {
            station: "CP-1".into(),
            online: true,
            status: "faulted".into(),
            fault: Some("InternalError".into()),
            remedy: Some("reset".into()),
            charging: false,
            held: false,
        }
    }

    // 071-agents-do-the-work/SR-502
    #[test]
    fn sr_502_a_look_alone_leaves_a_charging_an_offline_and_a_held_station_as_it_is() {
        assert_eq!(settled(&station(), &[]), None);
        let charging = Station {
            charging: true,
            ..station()
        };
        let offline = Station {
            online: false,
            status: "unknown".into(),
            ..station()
        };
        let held = Station {
            held: true,
            ..station()
        };
        for (seen, why) in [
            (charging, "transaction_running"),
            (offline, "offline"),
            (held, "unsettled"),
        ] {
            let report = settled(&seen, &[]).unwrap();
            assert_eq!(report.outcome, Outcome::Left);
            assert_eq!(report.reason.as_deref(), Some(why));
            assert!(report.findings.is_empty() && report.steps.is_empty());
        }
    }

    // 071-agents-do-the-work/SR-497
    #[test]
    fn sr_497_a_hardware_fault_goes_to_a_person_at_once_even_while_somebody_charges() {
        for charging in [false, true] {
            let seen = Station {
                fault: Some("GroundFailure".into()),
                remedy: Some("person".into()),
                charging,
                ..station()
            };
            let report = settled(&seen, &[]).unwrap();
            assert_eq!(report.outcome, Outcome::HandedOver);
            assert!(report.steps.is_empty(), "nothing was sent");
            let finding = &report.findings[0];
            assert!(finding.headline.de.contains("GroundFailure"));
            assert_eq!(finding.fault.as_deref(), Some("GroundFailure"));
        }
    }
}
