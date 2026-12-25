//! Heute: what needs a person today, from what the daemons said.
//!
//! A queue, not a dashboard. The one figure the estate is judged by is the
//! charging success rate; everything below it is something a person can act on
//! today: a session the chain refused, a station gone quiet, a record a partner
//! has not taken, an invoice its recipient has not accepted, a duty that starts
//! within ninety days. A daemon that did not answer is named, with since when
//! and by class only, rather than looking calm (SR-053, SR-054).
//!
//! Nothing here decides. The rate is `emob-session`'s tally, folded by `csmsd`;
//! the findings and their paragraphs are `emob-eichrecht`'s; the duties are the
//! calendar's. The daemons serve the newest [`ROWS`] of each list with its total
//! and a cursor (SR-055), and a cursor is a number or the request is refused
//! (SR-095).

use emob_core::TimeZone;
use emob_core::obligation::{self, Scope};
use emob_service::authority::OperatorAccess;
use emob_service::witness::{Seen, Verdict};
use emob_session::success::{Cause, Rate};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::api::Text;
use crate::fetch::{Source, Why};
use crate::model::{self, AgentHold, Billd, NetworkShare, Page, Publication, Roamd, Station};
use crate::why::{self, Explanation};

/// The most rows one list shows; the rest is a count and a cursor.
pub const ROWS: usize = 50;

/// How far ahead the calendar is read.
pub const DUTY_HORIZON_DAYS: i64 = 90;

/// Everything one answer reads.
#[derive(Debug)]
pub struct Snapshot {
    /// Grants of the signed-in operator.
    pub access: OperatorAccess,
    /// `csmsd`'s read model.
    pub csmsd: Source<model::Csmsd>,
    /// `billd`'s.
    pub billd: Source<Billd>,
    /// `roamd`'s.
    pub roamd: Source<Roamd>,
    /// A configured dynamic publisher and its direct receipt evidence.
    pub publication: Option<Source<Publication>>,
    /// Now.
    pub now: time::OffsetDateTime,
    /// The zone the desk tells the time in.
    pub zone: TimeZone,
    /// What the witness holds about each daemon's journal (spec 008).
    pub journals: Vec<Seen>,
}

/// Where each paged list starts: the `?<list>=<n>` of the address.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub struct Cursors {
    /// Refused sessions older than this position.
    pub refused: Option<u64>,
    /// Silent stations from this offset on.
    pub silent: Option<u64>,
    /// Invoices older than this position.
    pub invoices: Option<u64>,
    /// Consignments older than this position.
    pub consignments: Option<u64>,
    /// Handovers older than this position.
    pub handovers: Option<u64>,
    /// Shared cards older than this position.
    pub collisions: Option<u64>,
    /// Stations an agent's call holds, older than this position.
    pub agent: Option<u64>,
}

/// What one daemon said, or since when it has said nothing.
#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case")]
#[schemars(rename = "{T}Reading")]
pub enum Reading<T> {
    /// It answered.
    Up {
        /// Its view.
        view: T,
    },
    /// It did not.
    Down {
        /// The first failure since it last answered.
        #[serde(with = "time::serde::rfc3339")]
        #[schemars(with = "String")]
        since: time::OffsetDateTime,
        /// The class of the failure.
        why: Text,
    },
}

impl<T> Reading<T> {
    fn of<S>(source: Source<S>, view: impl FnOnce(S) -> T) -> Self {
        match source {
            Source::Up(value) => Self::Up { view: view(value) },
            Source::Down { since, why } => Self::Down {
                since,
                why: class(why),
            },
        }
    }

    /// The view, when the daemon answered.
    pub const fn up(&self) -> Option<&T> {
        match self {
            Self::Up { view } => Some(view),
            Self::Down { .. } => None,
        }
    }
}

/// The class of a failure, never the request or the body (SR-053).
fn class(why: Why) -> Text {
    Text::of(|lang| match why {
        Why::NoAnswer => lang.pick("keine Antwort", "no answer").to_owned(),
        Why::Refused => lang
            .pick(
                "lässt deskd nicht lesen, Token prüfen",
                "does not let deskd read, check the token",
            )
            .to_owned(),
        Why::Status(code) => format!("{} {code}", lang.pick("antwortet", "answers")),
        Why::Unreadable => lang
            .pick("Antwort nicht lesbar", "answer unreadable")
            .to_owned(),
    })
}

/// `GET /api/today`.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Today {
    /// Now.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub now: time::OffsetDateTime,
    /// What the stations did.
    pub csmsd: Reading<Fleet>,
    /// What billing waits for.
    pub billd: Reading<Billd>,
    /// What the partners have not taken.
    pub roamd: Reading<Roamd>,
    /// The delivery to Mobilithek, when a publisher is configured.
    pub publication: Option<Reading<Publication>>,
    /// The duties that start soon.
    pub duties: Vec<Duty>,
    /// The journals, as the witness holds them.
    pub journals: Vec<Journal>,
}

/// What `csmsd` said.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Fleet {
    /// Registered stations.
    pub station_count: usize,
    /// The success rate today.
    pub today: Window,
    /// And over the seven days ending today.
    pub week: Window,
    /// Each of those days.
    pub days: Vec<Day>,
    /// The newest refused sessions.
    pub refused: Page<Refusal>,
    /// The silent stations.
    pub silent: Page<Station>,
    /// The mobile networks silent stations are on.
    pub networks: Vec<NetworkShare>,
    /// Agents' commands no station has answered.
    pub agent_holds: Page<AgentHold>,
}

/// The rate over a span of days.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Window {
    /// The estate.
    pub estate: RateView,
    /// The weakest points, lowest rate first.
    pub worst: Vec<Weak>,
}

/// One point's rate.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Weak {
    /// Its identity.
    pub point: String,
    /// Its rate.
    pub rate: RateView,
}

/// One civil day.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Day {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// Its rate.
    pub rate: RateView,
}

/// A success rate: the figure and what it is made of.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct RateView {
    /// Sessions attempted.
    pub attempted: u64,
    /// Sessions billed.
    pub billed: u64,
    /// The figure as decimal text, when anybody tried.
    pub percent: Option<String>,
    /// Why the others failed.
    pub failed: Vec<Failed>,
}

/// One cause and how often.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Failed {
    /// The cause.
    pub cause: Text,
    /// The driver's own choice, so nothing to repair.
    pub by_driver: bool,
    /// How often.
    pub count: u64,
}

impl From<&Rate> for RateView {
    fn from(rate: &Rate) -> Self {
        Self {
            attempted: rate.attempted,
            billed: rate.billed,
            percent: rate.percent().map(|percent| percent.to_string()),
            failed: Cause::ALL
                .into_iter()
                .filter_map(|cause| {
                    let count = rate.failed_by(cause);
                    (count > 0).then(|| Failed {
                        cause: cause_name(cause),
                        by_driver: matches!(cause, Cause::Cancelled),
                        count,
                    })
                })
                .collect(),
        }
    }
}

/// The cause of a failed session, in words.
pub(crate) fn cause_name(cause: Cause) -> Text {
    Text::of(|lang| match cause {
        Cause::Authorisation => lang.pick("Autorisierung", "Authorisation"),
        Cause::Evidence => lang.pick("Nachweis", "Evidence"),
        Cause::StationFault => lang.pick("Stationsfehler", "Station fault"),
        Cause::Cancelled => lang.pick("Vom Fahrer abgebrochen", "Cancelled by driver"),
    })
}

/// One refused session.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Refusal {
    /// Stable outcome position within this estate.
    pub position: u64,
    /// The station.
    pub identity: String,
    /// The transaction.
    pub transaction: String,
    /// Why.
    pub why: Explanation,
}

/// A duty that starts within [`DUTY_HORIZON_DAYS`].
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Duty {
    /// The calendar's id.
    pub id: String,
    /// What it asks.
    pub title: Text,
    /// Where it is written.
    pub citation: String,
    /// Whom it binds.
    pub binds: Text,
    /// `YYYY-MM-DD`.
    pub from: String,
    /// Days from today; zero or less has begun.
    pub days: i64,
}

/// One daemon's journal, as the witness holds it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Journal {
    /// Which daemon.
    pub daemon: String,
    /// The highest position witnessed.
    pub position: u64,
    /// When it was last read.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: time::OffsetDateTime,
    /// The estate names the key, rather than the first sight of it.
    pub key_from_estate: bool,
    /// What went wrong, kept until somebody moves the witness file aside.
    pub alarm: Option<Alarm>,
}

/// A head that went wrong (SR-098).
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Alarm {
    /// The word.
    pub word: Text,
    /// The sentence.
    pub says: Text,
}

fn page<T, V>(page: Page<T>, view: impl Fn(T) -> V) -> Page<V> {
    Page {
        total: page.total,
        items: page.items.into_iter().take(ROWS).map(view).collect(),
        older: page.older,
    }
}

fn window(window: &model::Window) -> Window {
    Window {
        estate: RateView::from(&window.estate),
        worst: window
            .worst
            .iter()
            .map(|point| Weak {
                point: point.point.clone(),
                rate: RateView::from(&point.rate),
            })
            .collect(),
    }
}

fn fleet(csmsd: model::Csmsd) -> Fleet {
    Fleet {
        station_count: csmsd.station_count,
        today: window(&csmsd.success.today),
        week: window(&csmsd.success.week),
        days: csmsd
            .success
            .days
            .iter()
            .map(|day| Day {
                date: day.from.clone(),
                rate: RateView::from(&day.estate),
            })
            .collect(),
        refused: page(csmsd.refused, |refusal| Refusal {
            position: refusal.position,
            why: why::explain(
                &refusal.findings,
                &refusal.reasons,
                refusal.omitted_findings,
                refusal.omitted_reasons,
            ),
            identity: refusal.identity,
            transaction: refusal.transaction,
        }),
        silent: page(csmsd.silent, |station| station),
        networks: csmsd.networks,
        agent_holds: page(csmsd.agent_holds, |hold| hold),
    }
}

/// On each page, a refusal before what only waits: it needs a person.
fn roaming(mut roamd: Roamd) -> Roamd {
    roamd.consignments.items.truncate(ROWS);
    roamd
        .consignments
        .items
        .sort_by_key(|consignment| consignment.delivery != "refused");
    roamd.collisions.items.truncate(ROWS);
    roamd
}

/// Which account, why and how much is finance's to read; anybody else gets the
/// count.
fn billing(mut billd: Billd, access: OperatorAccess) -> Billd {
    billd.invoices.items.truncate(ROWS);
    billd
        .invoices
        .items
        .sort_by_key(|document| !matches!(document.submission, model::Submission::Rejected { .. }));
    if access.can_finance() {
        billd.handovers.items.truncate(ROWS);
    } else {
        billd.handovers.items.clear();
        billd.handovers.older = None;
    }
    billd
}

fn duties(today: time::Date) -> Vec<Duty> {
    let until = today + time::Duration::days(DUTY_HORIZON_DAYS);
    let from = today.previous_day().unwrap_or(today);
    let mut upcoming: Vec<_> = obligation::starting_between(from, until).collect();
    upcoming.sort_by_key(|duty| (duty.applies_from, duty.id.to_string()));
    upcoming
        .into_iter()
        .map(|duty| Duty {
            id: duty.id.to_string(),
            title: Text::of(|lang| lang.pick(duty.title_de, duty.title)),
            citation: duty.citation.to_owned(),
            binds: Text::of(|lang| match duty.scope() {
                Scope::ChargePoint => lang.pick("Bindet jeden Ladepunkt", "Binds each Ladepunkt"),
                Scope::MobilityServiceProvider => lang.pick(
                    "Bindet den Fahrstromanbieter",
                    "Binds the mobility service provider",
                ),
                Scope::Undertaking => lang.pick("Bindet das Unternehmen", "Binds the undertaking"),
            }),
            from: duty.applies_from.to_string(),
            days: (duty.applies_from - today).whole_days(),
        })
        .collect()
}

fn journal(seen: Seen) -> Journal {
    let last = seen.last;
    let alarm = seen.alarm.as_ref().map(|verdict| match verdict {
        Verdict::Regressed { witnessed } => Alarm {
            word: Text::of(|lang| lang.pick("zurückgegangen", "went backwards")),
            says: Text {
                de: format!(
                    "bezeugt bei {witnessed}, danach bei {last} gesehen: Einträge wurden entfernt oder eine ältere Kopie eingespielt"
                ),
                en: format!(
                    "witnessed at {witnessed}, then seen at {last}: records were removed or an older copy restored"
                ),
            },
        },
        Verdict::Forked => Alarm {
            word: Text::of(|lang| lang.pick("verzweigt", "forked")),
            says: Text {
                de: format!(
                    "bei {last} ein anderer Eintrag als bezeugt: die Geschichte wurde umgeschrieben"
                ),
                en: format!(
                    "another record at {last} than the one witnessed: the history was rewritten"
                ),
            },
        },
        _ => Alarm {
            word: Text::of(|lang| lang.pick("anderer Schlüssel", "another key")),
            says: Text::of(|lang| {
                lang.pick(
                    "der Kopf ist mit einem anderen Schlüssel signiert als dem gemerkten",
                    "the head is signed by another key than the one held",
                )
            }),
        },
    });
    Journal {
        daemon: seen.daemon,
        position: seen.position,
        at: seen.at,
        key_from_estate: seen.key_from_estate,
        alarm,
    }
}

/// The answer.
#[must_use]
pub fn today(snapshot: Snapshot) -> Today {
    let date = snapshot.zone.local(snapshot.now).date;
    let access = snapshot.access;
    Today {
        now: snapshot.now,
        csmsd: Reading::of(snapshot.csmsd, fleet),
        billd: Reading::of(snapshot.billd, |billd| billing(billd, access)),
        roamd: Reading::of(snapshot.roamd, roaming),
        publication: snapshot
            .publication
            .map(|source| Reading::of(source, |state| state)),
        duties: duties(date),
        journals: snapshot.journals.into_iter().map(journal).collect(),
    }
}

#[cfg(test)]
mod tests;
