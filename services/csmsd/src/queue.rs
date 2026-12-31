//! Which undated status reports are fresh.
//!
//! An OCPP 1.6 station may leave the timestamp out of its `StatusNotification`
//! `[OCPP 1.6J §6.47]`, and one that was cut off sends what it queued once it is
//! back. Such a report counts from its receipt only when it cannot be a queued
//! one: on each connection, after the station has sent nothing but heartbeats
//! for [`QUIET`] and was then asked for its status. Everything before that is
//! recorded and leaves the point's state unknown.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ocpp_kit::engine::CallFailure;
use ocpp_kit::transport::Handle;
use ocpp_kit::{Version, v1_6, v2_0_1, v2_1};

/// How long a station that has something queued never stays silent: it sends the
/// next message when the last one is answered.
pub const QUIET: Duration = Duration::from_secs(10);

/// What one connection has sent so far.
#[derive(Debug)]
pub struct Queue(Mutex<Seen>);

#[derive(Debug)]
struct Seen {
    /// When the station last sent something, or was last answered.
    last: Instant,
    /// Its last message was refused: it may hold the rest back and try again.
    stalled: bool,
    /// It was asked for its status after it had been quiet.
    empty: bool,
    /// Somebody waits for it to be quiet.
    waited_for: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self(Mutex::new(Seen {
            last: Instant::now(),
            stalled: false,
            empty: false,
            waited_for: false,
        }))
    }
}

impl Queue {
    fn seen(&self) -> MutexGuard<'_, Seen> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A message other than a heartbeat came in at `now`.
    pub fn heard(&self, now: Instant) {
        self.seen().last = now;
    }

    /// It was answered at `now`; `taken` unless with an error.
    pub fn answered(&self, taken: bool, now: Instant) {
        let mut seen = self.seen();
        seen.last = now;
        seen.stalled = !taken;
    }

    /// Whether an undated report on this connection is fresh.
    #[must_use]
    pub fn empty(&self) -> bool {
        self.seen().empty
    }

    /// Whether the caller is the one to wait for quiet and ask.
    #[must_use]
    pub fn wait(&self) -> bool {
        let mut seen = self.seen();
        !seen.empty && !core::mem::replace(&mut seen.waited_for, true)
    }

    /// How long until the station has been quiet long enough at `now`; `None`
    /// when it has been. From then on what it sends undated is fresh.
    pub fn until_quiet(&self, now: Instant) -> Option<Duration> {
        let mut seen = self.seen();
        let silent = now.saturating_duration_since(seen.last);
        if seen.stalled || silent < QUIET {
            return Some(QUIET.saturating_sub(silent).max(Duration::from_secs(1)));
        }
        seen.empty = true;
        None
    }

    /// The question was not answered: nothing is known, and the next undated
    /// report asks again.
    pub fn unanswered(&self) {
        let mut seen = self.seen();
        seen.empty = false;
        seen.waited_for = false;
    }
}

/// Ask a station for the status of its connector. Whether it answered, be it
/// that it does not know the request.
pub async fn ask_status(session: &Handle) -> bool {
    async fn ask(session: &Handle) -> Option<Result<String, CallFailure>> {
        session.wait_ready().await.ok()?;
        Some(match session.wait_connected().await.ok()? {
            Version::V1_6 => session
                .call(
                    v1_6::TriggerMessageRequest::new(v1_6::MessageTrigger::StatusNotification)
                        .with_connector_id(1),
                )
                .await
                .map(|answer| crate::display::wire(&answer.status)),
            Version::V2_0_1 => session
                .call(
                    v2_0_1::TriggerMessageRequest::new(v2_0_1::MessageTrigger::StatusNotification)
                        .with_evse(v2_0_1::EVSE::new(1).with_connector_id(1)),
                )
                .await
                .map(|answer| crate::display::wire(&answer.status)),
            _ => session
                .call(
                    v2_1::TriggerMessageRequest::new(v2_1::MessageTrigger::StatusNotification)
                        .with_evse(v2_1::EVSE::new(1).with_connector_id(1)),
                )
                .await
                .map(|answer| crate::display::wire(&answer.status)),
        })
    }
    let answer = tokio::time::timeout(crate::display::TIMEOUT, ask(session)).await;
    tracing::info!(station = %session.identity(), ?answer, "asked for its status");
    matches!(answer, Ok(Some(Ok(_) | Err(CallFailure::Rejected(_)))))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 071-agents-do-the-work/SR-502
    #[test]
    fn sr_502_an_undated_report_is_fresh_only_after_a_quiet_connection_was_asked() {
        let queue = Queue::default();
        let start = Instant::now();
        let after = |seconds| start + Duration::from_secs(seconds);
        assert!(queue.wait(), "the first report has somebody wait");
        assert!(!queue.wait(), "one at a time");
        // A queue: the next message comes as soon as the last one is answered.
        for second in [1, 5, 14] {
            queue.heard(after(second));
            queue.answered(true, after(second));
            assert!(queue.until_quiet(after(second + 8)).is_some());
            assert!(!queue.empty());
        }
        // A refused message is sent again, and the rest waits behind it.
        queue.answered(false, after(15));
        assert!(queue.until_quiet(after(600)).is_some());
        queue.answered(true, after(600));
        assert!(queue.until_quiet(after(609)).is_some());
        assert_eq!(queue.until_quiet(after(610)), None);
        assert!(queue.empty());
        // No answer to the question: the same again.
        queue.unanswered();
        assert!(!queue.empty() && queue.wait());
    }
}
