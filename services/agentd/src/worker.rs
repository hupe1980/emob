//! The agents at work: what wakes them, the runs that do it, and the reviews
//! that find what an event never said.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agentplane::core::{Recovery, RetryPolicy, SuspendReason};
use agentplane::prelude::*;
use agentplane::runtime::{RunStatus, RunTerms};
use agentplane::tools::{ToolCatalog, ToolId, ToolSafety};
use emob_events::point::Changed;
use emob_service::agent::Pauses;
use emob_service::journal::{Folded, JournalError, Store};
use emob_service::{Actor, Clock};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::finding::{Outcome, Report};
use crate::gate::Gate;
use crate::ledger::{ESTATE, Event, State, Work};
use crate::manifest::{self, Loaded};
use crate::skills::station::{Pace, Station, Stations};
use crate::skills::{digest, invoice};

/// Stations.
pub const STATION: &str = "station_recovery";
/// Refused sessions.
pub const EVIDENCE: &str = "evidence_triage";
/// Duties, which are judged on a day.
pub const COMPLIANCE: &str = "compliance_sweep";
/// Invoices.
pub const INVOICE: &str = "invoice_correction";

/// How often a run that cannot be started or read is tried before it failed.
const TRIES: u32 = 5;

/// How long `agentd` waits before it asks a service that did not answer again.
const AGAIN: Duration = Duration::from_secs(15);

/// How many runs talk to a service at a time.
const SIDE_BY_SIDE: usize = 8;

/// How the daemon keeps time.
#[derive(Debug, Clone, Copy)]
pub struct Rhythm {
    /// Between two reviews.
    pub review: Duration,
    /// How often sleeping runs are looked at.
    pub tick: Duration,
    /// How long a run belongs to a process that no longer answers.
    pub lease: Duration,
    /// How a station is recovered.
    pub pace: Pace,
}

impl Default for Rhythm {
    fn default() -> Self {
        Self {
            review: Duration::from_mins(15),
            tick: Duration::from_secs(1),
            lease: Duration::from_secs(30),
            pace: Pace::default(),
        }
    }
}

/// The agents, their runtime and their journal.
pub struct Agentd {
    ledger: Mutex<Folded<State, Event, Store>>,
    agents: BTreeMap<String, Loaded>,
    runtime: Arc<Runtime>,
    gate: Arc<Gate>,
    pauses: Pauses,
    clock: Clock,
    rhythm: Rhythm,
    wake: BTreeMap<String, tokio::sync::Notify>,
    /// Agents whose subject changed while they were at work on it.
    changed: Mutex<BTreeSet<String>>,
    /// Agents whose service did not answer their last review, and why.
    trouble: Mutex<BTreeMap<String, String>>,
    /// Events nobody subscribes to.
    ignored: AtomicU64,
    to_run: tokio::sync::mpsc::UnboundedSender<Work>,
    slots: tokio::sync::Semaphore,
}

impl core::fmt::Debug for Agentd {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Agentd")
            .field("agents", &self.agents.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

/// The works to run, in the order they were opened.
pub type ToRun = tokio::sync::mpsc::UnboundedReceiver<Work>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The one runtime every agent runs in: each under its own manifest.
fn plane(
    store: Arc<RedbStore>,
    agents: &BTreeMap<String, Loaded>,
    gate: Arc<Gate>,
    lease: Duration,
) -> anyhow::Result<Arc<Runtime>> {
    let mut catalog = ToolCatalog::new();
    for loaded in agents.values() {
        for grant in &loaded.manifest.spec.tools {
            if let Some(id) = ToolId::parse(&grant.reference) {
                // Every command carries a key its service remembers, so a call
                // whose answer was lost is asked again and never done twice.
                let safety = ToolSafety {
                    recovery: Recovery::Retry,
                    retry: RetryPolicy::attempts(4)
                        .with_backoff(Duration::from_secs(1), Duration::from_secs(10)),
                    ..ToolSafety::from_grant(grant)
                };
                catalog = catalog.allow(id, safety);
            }
        }
    }
    let mut builder = Runtime::builder_on(store)
        .owner("agentd")
        .lease_ttl(lease)
        .tools(Arc::new(catalog), gate);
    for loaded in agents.values() {
        builder = builder.agent(manifest::agent(loaded));
    }
    builder
        .try_build()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

impl Agentd {
    /// The agents over their journal and run store, and what they still have to
    /// do.
    ///
    /// # Errors
    ///
    /// The journal does not fold, or the runtime refuses a manifest.
    pub fn open(
        ledger: Store,
        runs: Arc<RedbStore>,
        agents: BTreeMap<String, Loaded>,
        gate: Arc<Gate>,
        pauses: Pauses,
        clock: Clock,
        rhythm: Rhythm,
    ) -> anyhow::Result<(Arc<Self>, ToRun)> {
        let ledger = Folded::open(State::default(), ledger, State::apply)?;
        let runtime = plane(runs, &agents, Arc::clone(&gate), rhythm.lease)?;
        let (to_run, receiver) = tokio::sync::mpsc::unbounded_channel();
        for work in ledger.state().open.values() {
            // An agent the estate no longer runs keeps its work until it is back.
            if agents.contains_key(&work.agent) {
                let _ = to_run.send(work.clone());
            }
        }
        let wake = agents
            .keys()
            .map(|agent| (agent.clone(), tokio::sync::Notify::new()))
            .collect();
        let this = Self {
            ledger: Mutex::new(ledger),
            agents,
            runtime,
            gate,
            pauses,
            clock,
            rhythm,
            wake,
            changed: Mutex::default(),
            trouble: Mutex::default(),
            ignored: AtomicU64::new(0),
            to_run,
            slots: tokio::sync::Semaphore::new(SIDE_BY_SIDE),
        };
        Ok((Arc::new(this), receiver))
    }

    /// Read the state.
    pub fn with_state<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(lock(&self.ledger).state())
    }

    /// Read the journal.
    pub fn with_journal<T>(&self, read: impl FnOnce(&Store) -> T) -> T {
        read(lock(&self.ledger).journal())
    }

    /// The agents that run here.
    #[must_use]
    pub const fn agents(&self) -> &BTreeMap<String, Loaded> {
        &self.agents
    }

    /// What `agent` cannot reach, when its last review could not read.
    #[must_use]
    pub fn trouble(&self, agent: &str) -> Option<String> {
        lock(&self.trouble).get(agent).cloned()
    }

    /// How many events came that nobody subscribes to, since the start.
    #[must_use]
    pub fn ignored(&self) -> u64 {
        self.ignored.load(Ordering::Relaxed)
    }

    pub(crate) fn now(&self) -> OffsetDateTime {
        (self.clock)()
    }

    fn record(&self, by: &Actor, event: Event) -> Result<(), JournalError> {
        lock(&self.ledger).record(by, event).map(|_| ())
    }

    /// Open a work, unless it is known or the agent is already at it.
    fn open_work(&self, by: &Actor, work: Work) -> Result<bool, JournalError> {
        let mut ledger = lock(&self.ledger);
        let state = ledger.state();
        if state.knows(&work.id) {
            return Ok(false);
        }
        if state.busy(&work.agent, &work.subject) {
            lock(&self.changed).insert(work.agent);
            return Ok(false);
        }
        ledger.record(by, Event::Opened(work.clone()))?;
        drop(ledger);
        // Without a receiver the daemon is stopping; the work is in the journal.
        let _ = self.to_run.send(work);
        Ok(true)
    }

    fn clear(&self, by: &Actor, agent: &str, subject: &str) -> Result<(), JournalError> {
        let mut ledger = lock(&self.ledger);
        if ledger.state().standing(agent, subject).is_empty() {
            return Ok(());
        }
        ledger
            .record(
                by,
                Event::Cleared {
                    agent: agent.to_owned(),
                    subject: subject.to_owned(),
                    at: self.now(),
                },
            )
            .map(|_| ())
    }

    /// Whether `agent` may begin a piece of work: `csmsd` says nobody paused it.
    /// Where `csmsd` does not say, it begins nothing.
    async fn may_begin(&self, agent: &str) -> Result<bool, String> {
        self.pauses.paused(agent).await.map(|paused| !paused)
    }

    /// The agent that takes `kind`, if one of this estate does.
    fn subscriber(&self, kind: &str) -> Option<&Loaded> {
        self.agents
            .values()
            .find(|loaded| loaded.events.iter().any(|event| event == kind))
    }

    /// Take the event `id` of type `kind`: a changed point, or a refused session.
    ///
    /// # Errors
    ///
    /// The work could not be recorded: the sender has to try again.
    pub async fn told(
        &self,
        id: &str,
        kind: &str,
        point: Option<&Changed>,
    ) -> Result<(), JournalError> {
        let csmsd = Actor::service("csmsd");
        let Some(agent) = self.subscriber(kind).map(|loaded| loaded.name.clone()) else {
            self.ignored.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        };
        let Some(point) = point else {
            // What to read is the same whichever session it was: one review.
            if let Some(wake) = self.wake.get(&agent) {
                wake.notify_one();
            }
            return Ok(());
        };
        let known = |state: &State| {
            state
                .standing(&agent, &point.station)
                .iter()
                .any(|standing| standing.finding.fault == point.fault)
        };
        match point.status.as_str() {
            "faulted" if self.with_state(known) => Ok(()),
            // Paused, or nobody can say: the review finds it later.
            "faulted" if self.may_begin(&agent).await != Ok(true) => Ok(()),
            "faulted" => {
                let work = self.station(format!("{agent}:{id}"), &point.station, Some(id));
                self.open_work(&csmsd, work).map(|_| ())
            }
            "unknown" => Ok(()),
            _ => self.clear(&csmsd, &agent, &point.station),
        }
    }

    fn station(&self, id: String, station: &str, event: Option<&str>) -> Work {
        let at = self.now();
        let quiet = time::Duration::try_from(self.rhythm.pace.quiet).unwrap_or_default();
        let returned = self.with_state(|state| {
            state
                .recovered
                .get(station)
                .is_some_and(|recovered| at - *recovered < quiet)
        });
        Work {
            id,
            agent: STATION.to_owned(),
            subject: station.to_owned(),
            event: event.map(str::to_owned),
            input: json!({
                "station": station,
                "returned": returned,
                "pace": self.rhythm.pace,
            }),
            at,
        }
    }

    /// Run what is opened until the daemon stops. Dropped, it leaves every run
    /// where it is, and the next start goes on from there.
    pub async fn work_through(self: Arc<Self>, mut opened: ToRun) {
        let mut running = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                work = opened.recv() => match work {
                    Some(work) => {
                        running.spawn(Arc::clone(&self).run(work));
                    }
                    None => return,
                },
                Some(_) = running.join_next(), if !running.is_empty() => {}
            }
        }
    }

    async fn run(self: Arc<Self>, work: Work) {
        let mut tries = 0;
        let (report, run, seal) = loop {
            let outcome = {
                let Ok(_slot) = self.slots.acquire().await else {
                    return;
                };
                self.runtime
                    .start(
                        emob_service::agent::manifest::capability(&work.agent).as_str(),
                        Tainted::trusted(work.input.clone()),
                    )
                    .terms(RunTerms::default().admitted_by("agentd"))
                    .once(work.id.clone())
                    .settle()
                    .await
            };
            match outcome {
                Ok(outcome) => {
                    if let RunStatus::Suspended(reason) = &outcome.status {
                        let wait = match reason {
                            SuspendReason::AwaitingTime { until } => {
                                *until - OffsetDateTime::now_utc()
                            }
                            _ => time::Duration::ZERO,
                        };
                        let wait = Duration::try_from(wait).unwrap_or_default();
                        tokio::time::sleep(wait + self.rhythm.tick).await;
                        continue;
                    }
                    let (run, seal) = (outcome.run_id.to_string(), outcome.chain_head.to_string());
                    let report = match outcome.success() {
                        Ok(answer) => serde_json::from_value::<Report>(answer.peek().clone())
                            .map_err(|error| error.to_string()),
                        Err(failure) => Err(failure.to_string()),
                    };
                    break (
                        report.unwrap_or_else(|why| {
                            tracing::warn!(work = %work.id, %why, "an agent's run failed");
                            Report::of(Outcome::Failed, Some(&why), Vec::new())
                        }),
                        run,
                        seal,
                    );
                }
                Err(error) => {
                    tries += 1;
                    tracing::warn!(work = %work.id, %error, "an agent's run did not go on");
                    if tries >= TRIES {
                        let why = error.to_string();
                        break (
                            Report::of(Outcome::Failed, Some(&why), Vec::new()),
                            String::new(),
                            String::new(),
                        );
                    }
                    tokio::time::sleep(AGAIN).await;
                }
            }
        };
        tracing::info!(agent = %work.agent, subject = %work.subject, outcome = ?report.outcome, reason = ?report.reason, "an agent ended a piece of work");
        let by = Actor::agent(&work.agent).unwrap_or(Actor::Timer);
        let closed = Event::Closed {
            work: work.id.clone(),
            report,
            run,
            seal,
            at: self.now(),
        };
        if let Err(error) = self.record(&by, closed) {
            // It stays open, and the next start reads the run's answer again.
            tracing::error!(%error, work = %work.id, "an ended work could not be recorded");
        }
        if lock(&self.changed).remove(&work.agent)
            && let Some(wake) = self.wake.get(&work.agent)
        {
            wake.notify_one();
        }
    }

    /// Wake the runs whose time has come, and those a gone process left.
    pub async fn keep_time(self: Arc<Self>) {
        loop {
            tokio::time::sleep(self.rhythm.tick).await;
            let now = OffsetDateTime::now_utc();
            if let Err(error) = self.runtime.sweep(now, self.rhythm.lease).await {
                tracing::warn!(%error, "the sleeping runs could not be looked at");
            }
        }
    }

    /// Review what `agent` sees: at the start, when it is woken, and each time
    /// the interval has passed.
    pub async fn review_on(self: Arc<Self>, agent: String) {
        let Some(wake) = self.wake.get(&agent) else {
            return;
        };
        loop {
            let reviewed = match self.may_begin(&agent).await {
                Ok(true) => self
                    .review(&agent)
                    .await
                    .map(|()| self.rhythm.review)
                    .map_err(|error| error.to_string()),
                // Asked again soon: a resumed agent goes on with a review.
                Ok(false) => Ok(self.rhythm.review.min(AGAIN)),
                Err(why) => Err(why),
            };
            let wait = match reviewed {
                Ok(wait) => {
                    lock(&self.trouble).remove(&agent);
                    wait
                }
                Err(why) => {
                    tracing::warn!(%agent, %why, "a review could not read");
                    lock(&self.trouble).insert(agent.clone(), why);
                    self.rhythm.review.min(AGAIN)
                }
            };
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = wake.notified() => {}
            }
        }
    }

    async fn read<T: DeserializeOwned>(&self, agent: &str, tool: &str) -> anyhow::Result<T> {
        let (server, name) = tool.split_once('/').unwrap_or(("", tool));
        let said = self
            .gate
            .request(agent, &ToolId::new(server, name), &json!({}), None, None)
            .await?;
        Ok(serde_json::from_value(said)?)
    }

    async fn review(&self, agent: &str) -> anyhow::Result<()> {
        match agent {
            STATION => self.review_stations().await,
            INVOICE => self.review_invoices().await,
            EVIDENCE => self.review_all(agent, "csmsd/refusals").await,
            _ => self.review_all(agent, "csmsd/offers").await,
        }
    }

    /// Close what is no longer so, and open what no event said.
    async fn review_stations(&self) -> anyhow::Result<()> {
        let read: Stations = self.read(STATION, "csmsd/stations").await?;
        for station in &read.stations {
            match self.with_state(|state| wants(station, state, self.now())) {
                Want::Nothing => {}
                Want::Clear => self.clear(&Actor::Timer, STATION, &station.station)?,
                Want::Look => {
                    let work = self.station(self.id(STATION), &station.station, None);
                    self.open_work(&Actor::Timer, work)?;
                }
            }
        }
        self.clear_others(STATION, |subject| {
            read.stations.iter().any(|s| s.station == subject)
        })?;
        Ok(())
    }

    async fn review_invoices(&self) -> anyhow::Result<()> {
        let read: invoice::Items = self.read(INVOICE, "billd/cancellations").await?;
        for item in read.items.iter().filter(|item| item.prepared_by.is_none()) {
            let told = self.with_state(|state| {
                state
                    .standing(INVOICE, &item.number)
                    .iter()
                    .any(|standing| standing.finding.covers == item.corrections)
            });
            if !told {
                let work = Work {
                    id: self.id(INVOICE),
                    agent: INVOICE.to_owned(),
                    subject: item.number.clone(),
                    event: None,
                    input: json!({ "invoice": item.number, "corrections": item.corrections }),
                    at: self.now(),
                };
                self.open_work(&Actor::Timer, work)?;
            }
        }
        self.clear_others(INVOICE, |subject| {
            read.items
                .iter()
                .any(|item| item.number == subject && item.prepared_by.is_none())
        })?;
        Ok(())
    }

    /// One run over everything, only when what it would read has changed.
    async fn review_all(&self, agent: &str, tool: &str) -> anyhow::Result<()> {
        let now = self.now();
        // Duties are the ones of a day in Germany.
        let zone = emob_core::TimeZone::new("Europe/Berlin")?;
        let on = (agent == COMPLIANCE).then(|| zone.local(now).date.to_string());
        let read = digest(&self.read::<Value>(agent, tool).await?);
        let same = self.with_state(|state| {
            state
                .last
                .get(&(agent.to_owned(), ESTATE.to_owned()))
                .is_some_and(|last| last.read.as_deref() == Some(&read) && last.on == on)
        });
        if !same {
            let work = Work {
                id: self.id(agent),
                agent: agent.to_owned(),
                subject: ESTATE.to_owned(),
                event: None,
                input: json!({ "on": on }),
                at: now,
            };
            self.open_work(&Actor::Timer, work)?;
        }
        Ok(())
    }

    fn clear_others(&self, agent: &str, still: impl Fn(&str) -> bool) -> anyhow::Result<()> {
        for subject in self.with_state(|state| state.subjects(agent)) {
            if !still(&subject) {
                self.clear(&Actor::Timer, agent, &subject)?;
            }
        }
        Ok(())
    }

    /// The id of a work no event asked for.
    fn id(&self, agent: &str) -> String {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        format!("{agent}:{:x}-{count}", self.now().unix_timestamp_nanos())
    }
}

/// What a review does about a station.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Nothing,
    /// Its finding is no longer so.
    Clear,
    /// An agent looks at it.
    Look,
}

fn wants(station: &Station, state: &State, now: OffsetDateTime) -> Want {
    let standing = state.standing(STATION, &station.station);
    if station.well() {
        return if standing.is_empty() {
            Want::Nothing
        } else {
            Want::Clear
        };
    }
    if station.faulted() {
        let told = standing
            .iter()
            .any(|standing| standing.finding.fault == station.fault);
        let person = station.remedy.as_deref() == Some("person");
        let waits = station.held || (station.charging && !person);
        return if told || waits {
            Want::Nothing
        } else {
            Want::Look
        };
    }
    // Connected and without a status: asked once a day.
    let asked = state
        .last
        .get(&(STATION.to_owned(), station.station.clone()))
        .is_some_and(|last| now - last.at < time::Duration::DAY);
    if station.online && !asked {
        Want::Look
    } else {
        Want::Nothing
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station(status: &str) -> Station {
        Station {
            station: "CP-1".into(),
            online: true,
            status: status.into(),
            fault: None,
            remedy: None,
            charging: false,
            held: false,
        }
    }

    // 071-agents-do-the-work/SR-502
    #[test]
    fn sr_502_a_review_finds_the_fault_no_event_said_and_leaves_a_charging_station() {
        let now = time::macros::datetime!(2026-11-03 10:00 UTC);
        let state = State::default();
        let faulted = station("faulted");
        assert_eq!(wants(&faulted, &state, now), Want::Look);
        assert_eq!(wants(&station("available"), &state, now), Want::Nothing);
        assert_eq!(wants(&station("unknown"), &state, now), Want::Look);
        let charging = Station {
            charging: true,
            ..faulted.clone()
        };
        assert_eq!(wants(&charging, &state, now), Want::Nothing);
        let dangerous = Station {
            remedy: Some("person".into()),
            ..charging
        };
        assert_eq!(wants(&dangerous, &state, now), Want::Look);
        let held = Station {
            held: true,
            ..faulted.clone()
        };
        assert_eq!(wants(&held, &state, now), Want::Nothing);
        let gone = Station {
            online: false,
            ..faulted
        };
        assert_eq!(wants(&gone, &state, now), Want::Nothing);
    }
}
