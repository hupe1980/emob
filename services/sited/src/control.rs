//! The controller: what the control box said on one side, what the stations
//! hold on the other, and the loop between them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use emob_core::EvseId;
use emob_service::estate::ControlledSite;
use emob_service::journal::{Folded, JournalError, Store};
use emob_service::{Actor, Clock, Shutdown};
use emob_smart::{GridLimit, allocate};
use rust_decimal::Decimal;
use time::OffsetDateTime;

use crate::csms::{Csms, Order};
use crate::journal::{Event, Failsafe, Held, LpcState, State, Told, apply};
use crate::steer::{self, Book, LEASE_SECONDS, Step};

/// How soon the CSMS is asked again after it did not answer.
const RETRY: Duration = Duration::from_secs(2);

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the control box said, as the EEBUS side reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// It wrote a limit, which was answered.
    Limit {
        /// In kW; `None` for a value nobody could read.
        kw: Option<Decimal>,
        /// `false` for a release.
        active: bool,
        /// How long it is valid.
        seconds: Option<u64>,
        /// Why it was refused, or `None` when it was acknowledged.
        refused: Option<String>,
    },
    /// It wrote the failsafe values.
    Failsafe {
        /// The values in force afterwards.
        failsafe: Failsafe,
        /// Why it was refused, or `None` when it was acknowledged.
        refused: Option<String>,
    },
    /// It connected, or its connection ended.
    Connected(bool),
}

/// The state of the EEBUS machine after something happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Now {
    /// Which of the five.
    pub state: LpcState,
    /// The ceiling it states.
    pub limit: GridLimit,
    /// When the limit in force ends by itself.
    pub until: Option<OffsetDateTime>,
}

struct Live {
    now: Now,
    since: OffsetDateTime,
    /// A limit from before the restart, until the control box speaks.
    held: Option<Held>,
    failsafe: Failsafe,
    standing: BTreeMap<EvseId, Decimal>,
    books: BTreeMap<String, Book>,
    csms: Option<(bool, OffsetDateTime)>,
}

/// One site's controller.
pub struct Controller {
    site: ControlledSite,
    folded: Mutex<Folded<State, Event, Store>>,
    live: Mutex<Live>,
    /// One order at a time per station, the newest last.
    turns: BTreeMap<String, Arc<tokio::sync::Mutex<()>>>,
    /// Counts the changes of the limit.
    limits: tokio::sync::watch::Sender<u64>,
    /// Counts the changes at the stations.
    stations: tokio::sync::watch::Sender<u64>,
    clock: Clock,
}

impl core::fmt::Debug for Controller {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Controller")
            .field("site", &self.site.spec.id)
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// The controller its journal says it is.
    ///
    /// A limit that was in force when it stopped goes on: until it would have
    /// ended, until the failsafe's hours are over, or until the control box
    /// speaks. Without that, a restart would be a way out of a limit after the
    /// two minutes `[LPC-906]` gives a control box to be heard.
    ///
    /// # Errors
    ///
    /// The journal does not fold, or cannot be written.
    pub fn open(site: ControlledSite, journal: Store, clock: Clock) -> Result<Self, JournalError> {
        let mut folded = Folded::open(State::default(), journal, apply)?;
        let now = clock();
        let failsafe = folded.state().failsafe.unwrap_or(Failsafe {
            kw: site.failsafe_kw,
            seconds: u64::from(site.spec.failsafe_hours) * 3_600,
        });
        let longest = now + time::Duration::seconds(i64::try_from(failsafe.seconds).unwrap_or(0));
        let held = folded
            .state()
            .held
            .map(|held| Held {
                kw: held.kw,
                until: Some(held.until.map_or(longest, |until| until.min(longest))),
            })
            .filter(|held| held.until.is_some_and(|until| until > now));
        let books = site
            .points
            .iter()
            .map(|point| {
                let book = Book::new(point.device.evse_id().clone(), point.device.connection_kw());
                let book = match folded.state().told.get(&point.identity) {
                    Some((told, at)) if told.evse == book.evse => {
                        book.restored(told.clone(), *at, now)
                    }
                    _ => book,
                };
                (point.identity.clone(), book)
            })
            .collect();
        let live = Live {
            now: Now {
                state: LpcState::Init,
                limit: GridLimit::Initializing {
                    limit_kw: failsafe.kw,
                },
                until: None,
            },
            since: now,
            held,
            standing: steer::standing(&site.site, failsafe.kw),
            failsafe,
            books,
            csms: None,
        };
        folded.record(&Actor::Timer, Event::Started { held, at: now })?;
        let controller = Self {
            turns: site
                .points
                .iter()
                .map(|point| (point.identity.clone(), Arc::default()))
                .collect(),
            site,
            folded: Mutex::new(folded),
            live: Mutex::new(live),
            limits: tokio::sync::watch::Sender::default(),
            stations: tokio::sync::watch::Sender::default(),
            clock,
        };
        controller.entered(now);
        Ok(controller)
    }

    /// The site.
    #[must_use]
    pub const fn site(&self) -> &ControlledSite {
        &self.site
    }

    /// The failsafe values in force: the control box's, or the estate's until it
    /// writes some.
    #[must_use]
    pub fn failsafe(&self) -> Failsafe {
        lock(&self.live).failsafe
    }

    /// The time, as the journal is dated.
    #[must_use]
    pub fn now(&self) -> OffsetDateTime {
        (self.clock)()
    }

    /// Read the journal's state.
    pub fn with_state<T>(&self, read: impl FnOnce(&State) -> T) -> T {
        read(lock(&self.folded).state())
    }

    /// Read every record, oldest first.
    ///
    /// # Errors
    ///
    /// The journal cannot be read or does not verify.
    pub fn records(&self) -> Result<Vec<emob_service::journal::Record>, JournalError> {
        use emob_service::journal::Journal as _;
        lock(&self.folded).journal().records()
    }

    fn record(&self, event: Event) {
        // The answer to the control box is already decided and the stations are
        // steered either way: a full disk must not lift a limit.
        if let Err(error) = lock(&self.folded).record(&Actor::Timer, event) {
            tracing::error!(%error, "a fact could not be recorded: this site's evidence has a gap");
        }
    }

    /// What the control box said, and the state it left the machine in.
    pub fn heard(&self, heard: Heard, now: Now) {
        let at = self.now();
        let spoke = matches!(heard, Heard::Limit { ref refused, .. } if refused.is_none());
        let event = match heard {
            Heard::Limit {
                kw,
                active,
                seconds,
                refused,
            } => {
                tracing::info!(
                    ?kw,
                    active,
                    ?seconds,
                    ?refused,
                    "the control box wrote a limit"
                );
                Event::Instructed {
                    kw,
                    active,
                    seconds,
                    accepted: refused.is_none(),
                    reason: refused,
                    at,
                }
            }
            Heard::Failsafe { failsafe, refused } => {
                {
                    let mut live = lock(&self.live);
                    live.failsafe = failsafe;
                    live.standing = steer::standing(&self.site.site, failsafe.kw);
                }
                Event::FailsafeWritten {
                    failsafe,
                    accepted: refused.is_none(),
                    reason: refused,
                    at,
                }
            }
            Heard::Connected(connected) => {
                tracing::info!(connected, "the control box");
                Event::ControlBox { connected, at }
            }
        };
        self.record(event);
        if spoke {
            lock(&self.live).held = None;
        }
        self.state(now);
    }

    /// The machine is in this state now.
    pub fn state(&self, now: Now) {
        let at = self.now();
        let changed = {
            let mut live = lock(&self.live);
            let before = (live.now.state, live.now.limit.stated_kw(), live.now.until);
            let same = before == (now.state, now.limit.stated_kw(), now.until);
            if !same {
                live.since = at;
                live.now = now;
            }
            !same
        };
        if changed {
            self.entered(at);
        }
        self.limits
            .send_modify(|count| *count = count.wrapping_add(1));
    }

    /// Record the state the site is in.
    fn entered(&self, at: OffsetDateTime) {
        let (state, limit, kept) = {
            let live = lock(&self.live);
            (live.now.state, live.limit(at), live.kept(at))
        };
        let ceiling_kw = self.ceiling_kw(&limit);
        tracing::info!(?state, %ceiling_kw, "the site");
        self.record(Event::Entered {
            state,
            limit_kw: limit.stated_kw(),
            ceiling_kw,
            held: kept,
            at,
        });
    }

    /// What the site keeps to under `limit`, in kW.
    fn ceiling_kw(&self, limit: &GridLimit) -> Decimal {
        allocate(&self.site.site, &[], limit).ceiling_kw()
    }

    /// Follow the stations, and tell them what they may draw, until `shutdown`.
    pub async fn run(self: Arc<Self>, csms: Csms, shutdown: Shutdown) {
        let follow = Arc::clone(&self).follow(csms.clone());
        let steer = Arc::clone(&self).steer(csms);
        tokio::select! {
            () = follow => {}
            () = steer => {}
            () = shutdown.wait() => {}
        }
    }

    async fn follow(self: Arc<Self>, csms: Csms) {
        let mut version: Option<String> = None;
        loop {
            match csms.view(version.as_deref()).await {
                Ok(view) => {
                    self.reachable(true);
                    if version.as_ref() != Some(&view.version) {
                        let mut live = lock(&self.live);
                        for (identity, book) in &mut live.books {
                            let seen = view.stations.iter().find(|s| &s.identity == identity);
                            // Another point under this identity is not ours to limit.
                            let seen = seen.filter(|s| s.evse == book.evse);
                            book.link = seen.and_then(|s| s.link.clone());
                            book.charging = seen.is_some_and(|s| s.charging);
                        }
                        drop(live);
                        self.stations
                            .send_modify(|count| *count = count.wrapping_add(1));
                    }
                    version = Some(view.version);
                }
                Err(error) => {
                    if self.reachable(false) {
                        tracing::warn!(error = format!("{error:#}"), "the CSMS does not answer");
                    }
                    version = None;
                    tokio::time::sleep(RETRY).await;
                }
            }
        }
    }

    /// Whether the CSMS answers; `true` when that is new.
    fn reachable(&self, reachable: bool) -> bool {
        let at = self.now();
        {
            let mut live = lock(&self.live);
            if live.csms.is_some_and(|(was, _)| was == reachable) {
                return false;
            }
            live.csms = Some((reachable, at));
            if !reachable {
                for book in live.books.values_mut() {
                    book.link = None;
                }
            }
        }
        self.record(Event::Csms { reachable, at });
        self.stations
            .send_modify(|count| *count = count.wrapping_add(1));
        true
    }

    async fn steer(self: Arc<Self>, csms: Csms) {
        let mut limits = self.limits.subscribe();
        let mut stations = self.stations.subscribe();
        loop {
            limits.mark_unchanged();
            stations.mark_unchanged();
            // A new limit does not wait for a station that is slow to answer.
            tokio::select! {
                biased;
                _ = limits.changed() => continue,
                () = self.settle(&csms) => {}
            }
            let now = self.now();
            let plan = self.plan();
            let left = !plan.down.is_empty() || !plan.up.is_empty();
            let wake = {
                let live = lock(&self.live);
                [
                    left.then_some(now + time::Duration::seconds(1)),
                    steer::next(&live.limit(now), &live.books, now),
                    live.held
                        .and_then(|held| held.until)
                        .filter(|until| *until > now),
                ]
                .into_iter()
                .flatten()
                .min()
            };
            let sleep = wake.map_or(Duration::from_mins(1), |at| {
                Duration::try_from(at - now).unwrap_or_default()
            });
            tokio::select! {
                _ = limits.changed() => {}
                _ = stations.changed() => {}
                () = tokio::time::sleep(sleep.max(Duration::from_millis(50))) => {}
            }
            self.release_held();
        }
    }

    /// The limit from before the restart ended by itself.
    fn release_held(&self) {
        let now = self.now();
        let ended = {
            let mut live = lock(&self.live);
            let ended = live
                .held
                .is_some_and(|held| held.until.is_some_and(|until| until <= now));
            if ended {
                live.held = None;
            }
            ended
        };
        if ended {
            self.entered(now);
        }
    }

    /// Tell every station what it has to be told now: who gives up power first,
    /// and who gains some only when that is confirmed.
    async fn settle(self: &Arc<Self>, csms: &Csms) {
        // Every pass that fails takes a station out of the next, so this ends.
        for _ in 0..=self.site.points.len() {
            let plan = self.plan();
            let confirmed = self.tell_all(csms, plan.down).await;
            if !confirmed {
                continue;
            }
            self.tell_all(csms, plan.up).await;
            return;
        }
    }

    fn plan(&self) -> steer::Plan {
        let now = self.now();
        let live = lock(&self.live);
        steer::plan(
            &self.site.site,
            &live.standing,
            &live.limit(now),
            &live.books,
            now,
        )
    }

    async fn tell_all(self: &Arc<Self>, csms: &Csms, steps: Vec<Step>) -> bool {
        let asked: Vec<_> = steps
            .into_iter()
            .map(|step| {
                let (controller, csms) = (Arc::clone(self), csms.clone());
                // Its own task: the answer is kept even when nobody waits for it.
                tokio::spawn(async move { controller.tell(&csms, step).await })
            })
            .collect();
        let mut all = true;
        for answer in asked {
            all &= answer.await.unwrap_or(false);
        }
        all
    }

    async fn tell(&self, csms: &Csms, step: Step) -> bool {
        let Some(turn) = self.turns.get(&step.station) else {
            return false;
        };
        let _turn = turn.lock().await;
        // The limit may have changed while an earlier order was under way.
        let plan = self.plan();
        let Some(step) = plan
            .down
            .iter()
            .find(|newer| newer.station == step.station)
            .cloned()
            .or_else(|| (plan.down.is_empty() && plan.up.contains(&step)).then_some(step))
        else {
            return true;
        };
        let evse = {
            let now = self.now();
            let mut live = lock(&self.live);
            let Some(book) = live.books.get_mut(&step.station) else {
                return false;
            };
            book.sending(step.standing_kw, step.now_kw, now);
            book.evse.clone()
        };
        let order = Order {
            standing_kw: step.standing_kw,
            now_kw: step.now_kw,
            lease_seconds: LEASE_SECONDS,
        };
        let answer = csms.tell(&step.station, &order).await;
        let (link, standing, now_said) = match answer {
            Ok(obeyed) => (obeyed.link, Some(obeyed.standing), obeyed.now),
            Err(error) => {
                tracing::warn!(station = %step.station, error = format!("{error:#}"), "a station was not told");
                (None, None, None)
            }
        };
        let standing_confirmed = standing.as_ref().is_some_and(|answer| answer.confirmed);
        let confirmed = standing_confirmed && now_said.as_ref().is_none_or(|now| now.confirmed);
        let said = now_said
            .filter(|now| !now.confirmed && standing_confirmed)
            .or(standing.clone())
            .map_or_else(
                || "no answer from the CSMS".to_owned(),
                |answer| answer.said,
            );
        // A station's own no, against one that could not be asked.
        let refused = standing.is_some_and(|answer| {
            !answer.confirmed
                && ["Rejected", "NotSupported"]
                    .iter()
                    .any(|no| answer.said.starts_with(no))
        });
        let told = Told {
            station: step.station.clone(),
            evse,
            standing_kw: step.standing_kw,
            now_kw: step.now_kw,
            confirmed,
            said,
        };
        let at = self.now();
        let new = {
            let mut live = lock(&self.live);
            let Some(book) = live.books.get_mut(&step.station) else {
                return false;
            };
            book.answered(&told, link.as_ref(), standing_confirmed, refused, at);
            let new = book.told.as_ref().is_none_or(|(last, _)| *last != told);
            if new {
                book.told = Some((told.clone(), at));
            }
            new
        };
        if new {
            self.record(Event::Told { told, at });
        }
        confirmed
    }

    /// Everything the desk shows.
    #[must_use]
    pub fn view(&self) -> crate::http::SiteView {
        let now = self.now();
        let live = lock(&self.live);
        let limit = live.limit(now);
        let ceiling_kw = self.ceiling_kw(&limit);
        let points = self
            .site
            .points
            .iter()
            .filter_map(|point| {
                let book = live.books.get(&point.identity)?;
                let told = book.told.as_ref();
                Some(crate::http::PointView {
                    identity: point.identity.clone(),
                    evse: point.device.evse_id().to_string(),
                    connected: book.link.is_some(),
                    charging: book.charging,
                    controlled: book.controlled(now),
                    allowed_kw: book.allowed_kw(now).normalize(),
                    standing_kw: live
                        .standing
                        .get(&book.evse)
                        .copied()
                        .unwrap_or_default()
                        .normalize(),
                    said: told.map(|(told, _)| told.said.clone()),
                    said_at: told.map(|(_, at)| *at),
                })
            })
            .collect();
        let state = live.now.state;
        let since = live.since;
        let until = live.held.map_or(live.now.until, |held| held.until);
        let held = live.held.is_some();
        let failsafe = live.failsafe;
        let csms = live.csms;
        drop(live);
        let (control_box, history) = self.with_state(|state| {
            (
                state.control_box,
                state.recent.iter().rev().cloned().collect(),
            )
        });
        crate::http::SiteView {
            site: self.site.spec.id.clone(),
            name: self.site.spec.name.clone(),
            now,
            connection_kw: self.site.spec.connection_kw.normalize(),
            minimum_kw: self.site.site.minimum().kw.normalize(),
            failsafe_kw: self
                .ceiling_kw(&GridLimit::Initializing {
                    limit_kw: failsafe.kw,
                })
                .normalize(),
            failsafe_seconds: failsafe.seconds,
            state,
            since,
            until,
            held,
            limit_kw: limit.stated_kw().map(|kw| kw.normalize()),
            ceiling_kw: ceiling_kw.normalize(),
            control_box: crate::http::Contact::of(control_box),
            csms: crate::http::Contact::of(csms),
            points,
            history,
        }
    }
}

impl Live {
    /// The ceiling in force: the machine's, or a lower one from before a
    /// restart.
    fn limit(&self, now: OffsetDateTime) -> GridLimit {
        match self.held {
            Some(held) if held.until.is_none_or(|until| until > now) => GridLimit::Initializing {
                limit_kw: self
                    .now
                    .limit
                    .stated_kw()
                    .map_or(held.kw, |stated| stated.min(held.kw)),
            },
            _ => self.now.limit,
        }
    }

    /// What a restart at `now` would have to keep.
    fn kept(&self, now: OffsetDateTime) -> Option<Held> {
        match (self.now.state, self.now.limit.stated_kw()) {
            (LpcState::Limited, Some(kw)) => Some(Held {
                kw,
                until: self.now.until,
            }),
            (LpcState::Failsafe, Some(kw)) => Some(Held {
                kw,
                until: Some(
                    now + time::Duration::seconds(
                        i64::try_from(self.failsafe.seconds).unwrap_or(0),
                    ),
                ),
            }),
            _ => self.held,
        }
    }
}
