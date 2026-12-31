//! The state a service holds, and how it outlives the process.
//!
//! A daemon appends the facts it decided, in order, and rebuilds its state by folding
//! them at start. An entry says what was decided, not what was asked: a replay never
//! decides again, so a corrected tariff changes no invoice that was issued.
//!
//! # Format
//!
//! The records are [factlog](https://hupe1980.github.io/factlog/docs/format/)'s: JSON
//! lines, each carrying the SHA-256 of the line before it, so `sha256sum`, `jq` and
//! `factlog verify` check a journal without the daemon. Every append is signed by the
//! daemon's Ed25519 key and an open trusts only that key.
//!
//! A record's body is `{"actor": …, "body": …}`: who caused it, readable without the data
//! key, and the fact, sealed under the data key where the daemon seals
//! ([`Opening::sealed`]).
//!
//! # What the chain does not prove
//!
//! It shows a change or a removal in the middle, not one at the end. For that the daemon
//! signs its head after every append ([`crate::head`]), keeps it beside the journal and
//! serves it for a [`crate::witness`]; an open refuses a journal without the head it last
//! signed.
//!
//! # Personal data can be erased
//!
//! A field that names a person is a [`Personal`]. Its bytes go to the journal's spool,
//! sealed, under a salted reference and the person's blinded tag; the record keeps only
//! the reference. [`Journal::erase`] and [`Journal::sweep`] delete the entries of a
//! person, or those past their retention date. The journal still verifies, because the
//! chain covers the reference and not the bytes.
//!
//! # Who decided it
//!
//! Every record names its [`Actor`], so an incident can be attributed
//! `[NIS2 Art. 21(2)]`. The daemon sets it from whoever authenticated, never from what a
//! request says about itself.
//!
//! # Example
//!
//! ```
//! use emob_service::journal::{Folded, Journal as _, Kinded, Memory};
//!
//! #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
//! enum Fact {
//!     Counted(u32),
//! }
//!
//! impl Kinded for Fact {
//!     fn kind(&self) -> &'static str {
//!         "counted"
//!     }
//! }
//!
//! fn apply(total: &mut u64, fact: Fact) {
//!     let Fact::Counted(n) = fact;
//!     *total += u64::from(n);
//! }
//!
//! // On the way up, the state is what the journal says it is. A journal on
//! // disk is the same call with `Store::options().file(dir)`.
//! let mut folded = Folded::open(0_u64, Memory::new(), apply)?;
//!
//! // A decision, then the record of it — and the caller is told last. Every
//! // fact names who caused it; one without an author does not compile.
//! let by = emob_service::journal::Actor::Timer;
//! folded.record(&by, Fact::Counted(7))?;
//! folded.record(&by, Fact::Counted(5))?;
//! assert_eq!(*folded.state(), 12);
//! assert_eq!(folded.journal().records()?.len(), 2);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod object;
mod personal;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::value::RawValue;

pub use emob_events::actor::{Actor, ActorError};
pub use object::{Lease, Location};
pub use personal::{Personal, kept};

use crate::head::{Latest, SigningKey};
use crate::vault::{DataKey, Sealed};

/// The digest a first record chains from: thirty-two zero bytes, as hex.
pub const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// The kind of the fact that records a spool erasure.
pub const PERSONAL_ERASED: &str = "emob.personal-erased";

/// Where a journal ends: the last record's position and digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Head {
    /// The last record's `seq`; `0` for an empty journal.
    pub position: u64,
    /// The last record's digest, or [`GENESIS`].
    pub hash: String,
}

impl Head {
    /// The head of an empty journal.
    #[must_use]
    pub fn genesis() -> Self {
        Self {
            position: 0,
            hash: GENESIS.to_owned(),
        }
    }

    fn of(head: factlog::Head) -> Self {
        Self {
            position: head.seq,
            hash: head.digest.to_string(),
        }
    }

    fn factlog(&self) -> Option<factlog::Head> {
        format!("{}:{}", self.position, self.hash).parse().ok()
    }
}

/// What went wrong reaching the journal.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// The journal could not be opened, appended to or read.
    #[error("the journal at {path} could not be {doing}: {source}")]
    Io {
        /// Which file or prefix.
        path: PathBuf,
        /// What was being attempted, as a verb phrase.
        doing: &'static str,
        /// The underlying failure.
        source: std::io::Error,
    },

    /// An event could not be written as, or read back from, JSON.
    #[error("a journal entry could not be {doing}: {source}")]
    Encoding {
        /// What was being attempted.
        doing: &'static str,
        /// The underlying failure.
        source: serde_json::Error,
    },

    /// A record does not follow from the one before it, or carries a signature by another
    /// key.
    ///
    /// The journal was edited, spliced or written by somebody else. The service does not
    /// start on it.
    #[error(
        "journal record {seq} is broken ({reason}): the file was edited, spliced or written \
         without this daemon's key, and a fold over it is not a reconstruction of what this \
         service decided"
    )]
    Broken {
        /// The first broken record.
        seq: u64,
        /// What is wrong with it.
        reason: String,
    },

    /// The journal is shorter than the head this daemon last signed.
    #[error(
        "the journal ends at {journal} and this daemon signed a head at {signed}: records were \
         removed or an older copy was restored — the daemon does not start from a history \
         shorter than one it vouched for"
    )]
    Truncated {
        /// Where the journal ends.
        journal: u64,
        /// The position the last signed head names.
        signed: u64,
    },

    /// The record at the signed position is not the one that was signed.
    #[error(
        "journal record {position} is not the record this daemon signed at {position}: the \
         history was rewritten after it was vouched for"
    )]
    Diverged {
        /// The signed position.
        position: u64,
    },

    /// The signed head beside the journal does not read or does not verify
    /// under this daemon's signing key.
    #[error(
        "the signed head at {path} is not one this daemon can vouch for: {reason} — restore the \
         signing key it was made under"
    )]
    HeadUnreadable {
        /// Which file or object.
        path: PathBuf,
        /// Why.
        reason: String,
    },

    /// A sealed record does not open under this daemon's data key.
    #[error(
        "journal record {seq} is sealed and does not open: {reason} — the daemon does not start \
         from records it cannot read; restore the data key the journal was written under"
    )]
    Sealed {
        /// Which record.
        seq: u64,
        /// Why.
        reason: String,
    },

    /// Another instance took the journal over; this one may no longer write.
    #[error(
        "another instance took this journal over (segment {segment}): this one stops, so two \
         writers never decide at once"
    )]
    Deposed {
        /// The segment the new writer claimed.
        segment: u64,
    },

    /// A fact holds [`Personal`] data and the journal has no key to seal it.
    #[error("a fact names a person and this journal has no data key to spool it under")]
    Unspooled,

    /// The journal's store refused or failed an operation.
    #[error("the journal at {location} failed: {reason}")]
    Store {
        /// Which journal.
        location: String,
        /// What the store said.
        reason: String,
    },
}

impl JournalError {
    fn from_factlog(location: &str, error: factlog::Error) -> Self {
        match error {
            factlog::Error::Broken { seq, reason } => Self::Broken {
                seq,
                reason: reason.to_string(),
            },
            factlog::Error::Truncated { published, journal } => Self::Truncated {
                journal: journal.seq,
                signed: published.seq,
            },
            factlog::Error::Forked { seq, .. } => Self::Diverged { position: seq },
            factlog::Error::Deposed { segment } => Self::Deposed { segment },
            factlog::Error::Io { path, source } => Self::Io {
                path: path.unwrap_or_else(|| PathBuf::from(location)),
                doing: "reached",
                source,
            },
            other => Self::Store {
                location: location.to_owned(),
                reason: other.to_string(),
            },
        }
    }
}

/// One journal record, as a fold reads it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Record {
    /// Position in the journal, from 1.
    pub seq: u64,
    /// The digest of the line before this one.
    pub prev: String,
    /// This line's digest.
    pub hash: String,
    /// What kind of fact this is, for a reader with no schema to hand.
    pub kind: String,
    /// Who caused it.
    pub actor: Actor,
    /// The event, serialised, opened and with its personal data back in place.
    pub body: String,
}

/// An ordered, append-only, hash-chained record of what a service decided.
///
/// [`Store`] is the one implementation; a test that needs a journal which
/// fails implements it too.
pub trait Journal: Send + Sync + 'static {
    /// Append one already-encoded fact, caused by `actor`, and return the
    /// record written.
    ///
    /// # Errors
    ///
    /// When the record cannot be made durable. A caller must treat that as the
    /// decision not having been made.
    fn append(&self, kind: &str, actor: &Actor, body: &str) -> Result<Record, JournalError>;

    /// Append facts of one actor in order, `(kind, body)` each, made durable
    /// once: [`Store`] writes all of them or none. The default writes them one
    /// by one, which is enough for a test's journal.
    ///
    /// # Errors
    ///
    /// As [`Self::append`].
    fn append_all(&self, actor: &Actor, facts: &[(&str, String)]) -> Result<(), JournalError> {
        for (kind, body) in facts {
            self.append(kind, actor, body)?;
        }
        Ok(())
    }

    /// Every fact, in order, with the chain and the signatures checked.
    ///
    /// # Errors
    ///
    /// When the journal cannot be read or does not verify.
    fn records(&self) -> Result<Vec<Record>, JournalError>;

    /// Where the journal ends.
    ///
    /// # Errors
    ///
    /// When the journal cannot be read.
    fn head(&self) -> Result<Head, JournalError> {
        Ok(self
            .records()?
            .last()
            .map_or_else(Head::genesis, |record| Head {
                position: record.seq,
                hash: record.hash.clone(),
            }))
    }

    /// Erase every [`Personal`] value of `subject`, journalling that it was
    /// done (never what). Returns how many spool entries went.
    ///
    /// # Errors
    ///
    /// When an entry or the fact recording it cannot be written.
    fn erase(&self, _subject: &str, _by: &Actor) -> Result<usize, JournalError> {
        Ok(0)
    }

    /// Erase every [`Personal`] value whose retention ended before `today`.
    ///
    /// # Errors
    ///
    /// As [`Self::erase`].
    fn sweep(&self, _today: time::Date, _by: &Actor) -> Result<usize, JournalError> {
        Ok(0)
    }
}

/// The store a journal is kept in, for the operations [`Store`] needs.
trait Backing: Send {
    fn append(&mut self, facts: Vec<factlog::Fact>) -> Result<factlog::Head, factlog::Error>;
    fn records(&mut self) -> Result<Vec<factlog::Record>, factlog::Error>;
    fn head(&mut self) -> factlog::Head;
    fn check(&mut self, head: &factlog::Head) -> Result<(), factlog::Error>;
    fn put(&mut self, bytes: &[u8]) -> Result<factlog::SpoolRef, factlog::Error>;
    fn get(&mut self, at: &factlog::SpoolRef) -> Result<Option<Vec<u8>>, factlog::Error>;
    fn forget(&mut self, at: &factlog::SpoolRef) -> Result<bool, factlog::Error>;
    fn read_note(&mut self) -> Result<Option<String>, std::io::Error>;
    fn write_note(&mut self, note: &str) -> Result<(), std::io::Error>;
    fn bytes(&mut self) -> Result<Vec<u8>, std::io::Error>;
}

/// A journal in a directory: `journal.jsonl`, `spool/`, `head.note`.
struct Directory {
    journal: factlog::Journal,
    dir: PathBuf,
    _temporary: Option<tempfile::TempDir>,
}

impl Backing for Directory {
    fn append(&mut self, facts: Vec<factlog::Fact>) -> Result<factlog::Head, factlog::Error> {
        self.journal.append_all(facts)
    }

    fn records(&mut self) -> Result<Vec<factlog::Record>, factlog::Error> {
        self.journal.records()?.collect()
    }

    fn head(&mut self) -> factlog::Head {
        self.journal.head()
    }

    fn check(&mut self, head: &factlog::Head) -> Result<(), factlog::Error> {
        self.journal.check(head)
    }

    fn put(&mut self, bytes: &[u8]) -> Result<factlog::SpoolRef, factlog::Error> {
        self.journal.spool().put(bytes)
    }

    fn get(&mut self, at: &factlog::SpoolRef) -> Result<Option<Vec<u8>>, factlog::Error> {
        self.journal.spool().get(at)
    }

    fn forget(&mut self, at: &factlog::SpoolRef) -> Result<bool, factlog::Error> {
        self.journal.spool().erase(at)
    }

    fn read_note(&mut self) -> Result<Option<String>, std::io::Error> {
        match std::fs::read_to_string(self.dir.join(NOTE)) {
            Ok(note) => Ok(Some(note)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    fn bytes(&mut self) -> Result<Vec<u8>, std::io::Error> {
        std::fs::read(self.dir.join("journal.jsonl"))
    }

    fn write_note(&mut self, note: &str) -> Result<(), std::io::Error> {
        // Written aside and renamed, so a crash leaves the old head or the new
        // one, never half of either.
        let partial = self.dir.join(format!("{NOTE}.partial"));
        std::fs::write(&partial, note)?;
        std::fs::rename(&partial, self.dir.join(NOTE))
    }
}

/// How long [`Opening::file_waiting`] waits for a previous writer.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(5);
const LOCK_POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// The signed head's name beside the journal.
const NOTE: &str = "head.note";

/// The blinded tags and spool entries a journal holds, rebuilt at every read.
#[derive(Default)]
struct Index {
    by_tag: BTreeMap<String, BTreeSet<factlog::SpoolRef>>,
    by_until: BTreeMap<time::Date, BTreeSet<(String, factlog::SpoolRef)>>,
}

impl Index {
    fn add(&mut self, tag: &str, until: Option<time::Date>, at: factlog::SpoolRef) {
        self.by_tag.entry(tag.to_owned()).or_default().insert(at);
        if let Some(until) = until {
            self.by_until
                .entry(until)
                .or_default()
                .insert((tag.to_owned(), at));
        }
    }

    fn remove(&mut self, at: &factlog::SpoolRef) {
        for refs in self.by_tag.values_mut() {
            refs.remove(at);
        }
        for refs in self.by_until.values_mut() {
            refs.retain(|(_, r)| r != at);
        }
        self.by_tag.retain(|_, refs| !refs.is_empty());
        self.by_until.retain(|_, refs| !refs.is_empty());
    }
}

/// How a [`Store`] is opened: who signs, what is sealed, where it lives.
#[must_use]
pub struct Opening {
    daemon: &'static str,
    signing: Option<SigningKey>,
    sealing: Option<(Arc<DataKey>, &'static str)>,
    spooling: Option<Arc<DataKey>>,
    retention: Option<i32>,
    deposed: Option<Deposed>,
}

/// What a writer does when another instance took its journal over.
pub type Deposed = Arc<dyn Fn() + Send + Sync>;

impl Opening {
    /// Call `then` the moment an append is refused because another instance
    /// took the journal over: the writer must stop deciding at once.
    pub fn on_deposed(mut self, then: Deposed) -> Self {
        self.deposed = Some(then);
        self
    }

    /// Sign every append with `key`, trust only it on open, and keep the
    /// signed head beside the journal.
    pub fn signed(mut self, key: SigningKey) -> Self {
        self.signing = Some(key);
        self
    }

    /// Seal every record's body under `key` for `purpose`, and spool personal
    /// data under it.
    pub fn sealed(mut self, key: Arc<DataKey>, purpose: &'static str) -> Self {
        self.spooling = Some(Arc::clone(&key));
        self.sealing = Some((key, purpose));
        self
    }

    /// Spool personal data under `key` without sealing whole bodies.
    pub fn spooled(mut self, key: Arc<DataKey>) -> Self {
        self.spooling = Some(key);
        self
    }

    /// Keep a [`Personal`] value that names no date of its own until 31
    /// December of the year it is written plus `years` — the retention of an
    /// accounting voucher (`[AO §147(3)]`, `[UStG §14b(1)]`: eight years).
    pub const fn retained(mut self, years: i32) -> Self {
        self.retention = Some(years);
        self
    }

    /// Which daemon writes it, for its metrics.
    pub const fn named(mut self, daemon: &'static str) -> Self {
        self.daemon = daemon;
        self
    }

    /// Open, or create, the journal in the directory `dir`.
    ///
    /// # Errors
    ///
    /// When the directory cannot be opened, the journal does not verify, or it
    /// does not hold the head this daemon last signed.
    pub fn file(self, dir: impl AsRef<Path>) -> Result<Store, JournalError> {
        let dir = dir.as_ref().to_path_buf();
        let journal = self
            .factlog_options()
            .open(&dir)
            .map_err(|error| JournalError::from_factlog(&dir.display().to_string(), error))?;
        let location = dir.display().to_string();
        self.finish(
            Box::new(Directory {
                journal,
                dir,
                _temporary: None,
            }),
            location,
        )
    }

    /// As [`Self::file`], waiting up to five seconds for a previous instance
    /// that is still exiting to let go of the journal; one that still holds it
    /// after that is a second writer, and the open refuses.
    ///
    /// # Errors
    ///
    /// As [`Self::file`].
    pub async fn file_waiting(self, dir: impl AsRef<Path>) -> Result<Store, JournalError> {
        let dir = dir.as_ref().to_path_buf();
        let mut waited = std::time::Duration::ZERO;
        let journal = loop {
            match self.factlog_options().open(&dir) {
                Err(factlog::Error::Locked(_)) if waited < LOCK_WAIT => {
                    tokio::time::sleep(LOCK_POLL).await;
                    waited += LOCK_POLL;
                }
                opened => {
                    break opened.map_err(|error| {
                        JournalError::from_factlog(&dir.display().to_string(), error)
                    })?;
                }
            }
        };
        let location = dir.display().to_string();
        self.finish(
            Box::new(Directory {
                journal,
                dir,
                _temporary: None,
            }),
            location,
        )
    }

    /// Open the journal at `location`: a directory, or a prefix on an object
    /// store (`s3://bucket/prefix`, `file:///path`). On an object store the
    /// open claims the journal from any other writer; see [`Lease`] for when
    /// an instance should.
    ///
    /// # Errors
    ///
    /// As [`Self::file`], and when the store cannot be reached.
    pub fn at(self, location: &Location) -> Result<Store, JournalError> {
        match location {
            Location::Directory(dir) => self.file(dir),
            Location::Object { .. } => {
                let backing = object::open(location, self.factlog_object_options())?;
                self.finish(Box::new(backing), location.to_string())
            }
        }
    }

    /// A journal in a temporary directory that is removed when it drops: the
    /// real format and the real chain, for a test or a daemon told to keep
    /// nothing.
    ///
    /// # Panics
    ///
    /// When no temporary directory can be created.
    #[must_use]
    pub fn memory(mut self) -> Store {
        let temporary = tempfile::tempdir().expect("a temporary directory");
        let dir = temporary.path().to_path_buf();
        if self.spooling.is_none() {
            let mut seed = [0_u8; 32];
            aws_lc_rs::rand::fill(&mut seed).expect("the system RNG");
            self.spooling = Some(Arc::new(DataKey::from_bytes(&seed)));
        }
        let journal = self
            .factlog_options()
            .open(&dir)
            .expect("a fresh journal in a temporary directory");
        let location = dir.display().to_string();
        self.finish(
            Box::new(Directory {
                journal,
                dir,
                _temporary: Some(temporary),
            }),
            location,
        )
        .expect("a fresh journal has no signed head to check")
    }

    /// Verify a cold cut — a copy of a journal's `journal.jsonl` — and open it
    /// as a disposable journal with these keys. Appends affect only the copy.
    ///
    /// # Errors
    ///
    /// When the copy does not end on a complete line or does not verify.
    pub fn cold_cut(self, bytes: &[u8]) -> Result<Store, JournalError> {
        self.cold_cut_with(bytes, None)
    }

    /// As [`Self::cold_cut`], with the copy's spool entries from `spool`: each
    /// is checked against its reference when it is read.
    ///
    /// # Errors
    ///
    /// As [`Self::cold_cut`], and when an entry cannot be copied.
    pub fn cold_cut_with(self, bytes: &[u8], spool: Option<&Path>) -> Result<Store, JournalError> {
        if !bytes.is_empty() && !bytes.ends_with(b"\n") {
            return Err(JournalError::Broken {
                seq: 0,
                reason: "the copy does not end on a complete line".to_owned(),
            });
        }
        let temporary = tempfile::tempdir().map_err(|source| JournalError::Io {
            path: std::env::temp_dir(),
            doing: "created",
            source,
        })?;
        let dir = temporary.path().to_path_buf();
        std::fs::write(dir.join("journal.jsonl"), bytes).map_err(|source| JournalError::Io {
            path: dir.clone(),
            doing: "written",
            source,
        })?;
        if let Some(spool) = spool.filter(|spool| spool.is_dir()) {
            let copy = |source| JournalError::Io {
                path: spool.to_path_buf(),
                doing: "copied",
                source,
            };
            std::fs::create_dir_all(dir.join("spool")).map_err(copy)?;
            for entry in std::fs::read_dir(spool).map_err(copy)? {
                let entry = entry.map_err(copy)?;
                if entry.file_type().map_err(copy)?.is_file() {
                    std::fs::copy(entry.path(), dir.join("spool").join(entry.file_name()))
                        .map_err(copy)?;
                }
            }
        }
        // The copy is disposable: what is appended to it is signed by a key made for it
        // and thrown away, never by the daemon's. The copy trusts the keys it carries
        // (`signers`); who signed the original is the caller's check.
        let carried = factlog::Journal::options()
            .open_bytes(bytes.to_vec())
            .map_err(|error| JournalError::from_factlog("the cold cut", error))?;
        let throwaway = factlog::SigningKey::generate()
            .map_err(|error| JournalError::from_factlog("the cold cut", error))?;
        let mut options = factlog::Journal::options().trust(throwaway.public_key());
        for key in carried.signers() {
            options = options.trust(*key);
        }
        let journal = options
            .sign_with(throwaway)
            .open(&dir)
            .map_err(|error| JournalError::from_factlog("the cold cut", error))?;
        let mut opening = self;
        // A copy is never re-signed: its head is the original's.
        opening.signing = None;
        opening.finish(
            Box::new(Directory {
                journal,
                dir,
                _temporary: Some(temporary),
            }),
            "the cold cut".to_owned(),
        )
    }

    fn factlog_options(&self) -> factlog::OpenOptions {
        let options = factlog::Journal::options().create(true);
        match &self.signing {
            Some(key) => {
                let key = key.journal_key();
                let public = key.public_key();
                options.sign_with(key).trust(public)
            }
            None => options,
        }
    }

    fn factlog_object_options(&self) -> factlog::object::ObjectOptions {
        let options = factlog::object::ObjectJournal::options().create(true);
        match &self.signing {
            Some(key) => {
                let key = key.journal_key();
                let public = key.public_key();
                options.sign_with(key).trust(public)
            }
            None => options,
        }
    }

    fn finish(
        self,
        mut backing: Box<dyn Backing>,
        location: String,
    ) -> Result<Store, JournalError> {
        let latest = self.signing.as_ref().map(Latest::for_key);
        if let Some(key) = &self.signing {
            let note_path = PathBuf::from(format!("{location}/{NOTE}"));
            let note = backing.read_note().map_err(|source| JournalError::Io {
                path: note_path.clone(),
                doing: "read",
                source,
            })?;
            if let Some(note) = note {
                let signed =
                    key.verifier()
                        .open(&note)
                        .map_err(|error| JournalError::HeadUnreadable {
                            path: note_path.clone(),
                            reason: error.to_string(),
                        })?;
                if let Some(signed) = signed.factlog() {
                    backing
                        .check(&signed)
                        .map_err(|error| JournalError::from_factlog(&location, error))?;
                }
            }
        }
        let store = Store {
            daemon: self.daemon,
            location,
            backing: Mutex::new(backing),
            signing: self.signing,
            latest,
            sealing: self.sealing,
            spooling: self.spooling,
            index: Mutex::new(Index::default()),
            retention: self.retention,
            deposed: self.deposed,
        };
        store.sign_head()?;
        Ok(store)
    }
}

/// A daemon's journal, on factlog.
pub struct Store {
    daemon: &'static str,
    location: String,
    backing: Mutex<Box<dyn Backing>>,
    signing: Option<SigningKey>,
    latest: Option<Latest>,
    sealing: Option<(Arc<DataKey>, &'static str)>,
    spooling: Option<Arc<DataKey>>,
    index: Mutex<Index>,
    retention: Option<i32>,
    deposed: Option<Deposed>,
}

impl core::fmt::Debug for Store {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Store")
            .field("location", &self.location)
            .finish_non_exhaustive()
    }
}

/// A journal that keeps nothing past the process: a [`Store`] in a
/// temporary directory.
pub type Memory = Store;

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(serde::Serialize)]
struct Line<'a> {
    actor: &'a Actor,
    body: &'a RawValue,
}

#[derive(serde::Deserialize)]
struct Read {
    actor: Actor,
    body: Box<RawValue>,
}

impl Store {
    /// How to open one.
    pub const fn options() -> Opening {
        Opening {
            daemon: "journal",
            signing: None,
            sealing: None,
            spooling: None,
            retention: None,
            deposed: None,
        }
    }

    /// An empty journal that keeps nothing past the process.
    #[must_use]
    pub fn new() -> Self {
        Self::options().memory()
    }

    /// Open, or create, an unsigned, unsealed journal in `dir`.
    ///
    /// # Errors
    ///
    /// As [`Opening::file`].
    pub fn open(dir: impl AsRef<Path>) -> Result<Self, JournalError> {
        Self::options().file(dir)
    }

    /// Verify a cold cut of an unsealed journal; see [`Opening::cold_cut`].
    ///
    /// # Errors
    ///
    /// As [`Opening::cold_cut`].
    pub fn from_cold_cut(bytes: &[u8]) -> Result<Self, JournalError> {
        Self::options().cold_cut(bytes)
    }

    /// The journal's records as its file holds them: a cold cut, for a
    /// recovery drill or a test.
    ///
    /// # Errors
    ///
    /// When the file cannot be read.
    pub fn copy(&self) -> Result<Vec<u8>, JournalError> {
        lock(&self.backing)
            .bytes()
            .map_err(|source| JournalError::Io {
                path: PathBuf::from(&self.location),
                doing: "copied",
                source,
            })
    }

    /// Where it is.
    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    /// The last signed head, for [`crate::head::router`].
    ///
    /// # Panics
    ///
    /// When the journal was opened without a signing key.
    #[must_use]
    pub fn latest(&self) -> Latest {
        self.latest
            .clone()
            .expect("a journal opened with Opening::signed")
    }

    fn sign_head(&self) -> Result<(), JournalError> {
        let (Some(key), Some(latest)) = (&self.signing, &self.latest) else {
            return Ok(());
        };
        let mut backing = lock(&self.backing);
        let head = Head::of(backing.head());
        let note = key.sign(&head);
        backing
            .write_note(&note)
            .map_err(|source| JournalError::Io {
                path: PathBuf::from(format!("{}/{NOTE}", self.location)),
                doing: "written",
                source,
            })?;
        drop(backing);
        latest.set(note);
        Ok(())
    }

    fn aad(purpose: &str, kind: &str) -> String {
        format!("{purpose}/{kind}")
    }

    fn fail(&self, error: factlog::Error) -> JournalError {
        JournalError::from_factlog(&self.location, error)
    }

    fn spool_key(&self) -> Result<&DataKey, JournalError> {
        self.spooling.as_deref().ok_or(JournalError::Unspooled)
    }

    /// Move every [`Personal`] value of `body` into the spool.
    fn spool(&self, body: &str) -> Result<String, JournalError> {
        if !body.contains(personal::MARK) {
            return Ok(body.to_owned());
        }
        let key = self.spool_key()?;
        let mut value: serde_json::Value =
            serde_json::from_str(body).map_err(|source| JournalError::Encoding {
                doing: "read for its personal data",
                source,
            })?;
        let mut backing = lock(&self.backing);
        let mut index = lock(&self.index);
        let until = self.retention.and_then(|years| {
            let year = time::OffsetDateTime::now_utc().year() + years;
            time::Date::from_calendar_date(year, time::Month::December, 31).ok()
        });
        personal::spool(
            &mut value,
            key,
            until,
            |bytes| backing.put(bytes),
            &mut index,
        )
        .map_err(|error| self.fail(error))?;
        serde_json::to_string(&value).map_err(|source| JournalError::Encoding {
            doing: "written",
            source,
        })
    }

    fn unspool(&self, body: String, index: &mut Index) -> Result<String, JournalError> {
        if !body.contains(personal::MARK) {
            return Ok(body);
        }
        let key = self.spooling.as_deref();
        let mut value: serde_json::Value =
            serde_json::from_str(&body).map_err(|source| JournalError::Encoding {
                doing: "read back",
                source,
            })?;
        let mut backing = lock(&self.backing);
        personal::unspool(&mut value, key, |at| backing.get(at), index)
            .map_err(|error| self.fail(error))?;
        serde_json::to_string(&value).map_err(|source| JournalError::Encoding {
            doing: "read back",
            source,
        })
    }

    /// One fact as it is written: sealed when the journal seals.
    fn fact(
        &self,
        kind: &str,
        actor: &Actor,
        body: &str,
    ) -> Result<(factlog::Fact, Box<RawValue>), JournalError> {
        // An erasure names only tags, a count and a reason: kept readable, so an
        // auditor sees what went without the key that could open the rest.
        let body = match self.sealing.as_ref().filter(|_| kind != PERSONAL_ERASED) {
            Some((key, purpose)) => serde_json::to_string(
                &key.seal_str(&Self::aad(purpose, kind), body),
            )
            .map_err(|source| JournalError::Encoding {
                doing: "sealed",
                source,
            })?,
            None => body.to_owned(),
        };
        let raw = RawValue::from_string(body).map_err(|source| JournalError::Encoding {
            doing: "written",
            source,
        })?;
        let fact = factlog::Fact::json(kind, &Line { actor, body: &raw }).map_err(|error| {
            JournalError::Store {
                location: self.location.clone(),
                reason: error.to_string(),
            }
        })?;
        Ok((fact, raw))
    }

    fn write(&self, facts: Vec<factlog::Fact>) -> Result<factlog::Head, JournalError> {
        let started = std::time::Instant::now();
        let head = lock(&self.backing).append(facts).map_err(|error| {
            if matches!(error, factlog::Error::Deposed { .. })
                && let Some(deposed) = &self.deposed
            {
                deposed();
            }
            self.fail(error)
        })?;
        self.sign_head()?;
        crate::metrics::appended(self.daemon, started.elapsed());
        Ok(head)
    }

    fn append_raw(&self, kind: &str, actor: &Actor, body: &str) -> Result<Record, JournalError> {
        let (fact, raw) = self.fact(kind, actor, body)?;
        let head = self.write(vec![fact])?;
        let signed = u64::from(self.signing.is_some());
        Ok(Record {
            seq: head.seq.saturating_sub(signed),
            prev: String::new(),
            hash: head.digest.to_string(),
            kind: kind.to_owned(),
            actor: actor.clone(),
            body: raw.get().to_owned(),
        })
    }

    fn erased(
        &self,
        refs: &[(String, factlog::SpoolRef)],
        by: &Actor,
        reason: &str,
    ) -> Result<usize, JournalError> {
        if refs.is_empty() {
            return Ok(0);
        }
        for (_, at) in refs {
            lock(&self.backing)
                .forget(at)
                .map_err(|error| self.fail(error))?;
            lock(&self.index).remove(at);
        }
        let tags: BTreeSet<&str> = refs.iter().map(|(tag, _)| tag.as_str()).collect();
        let body = serde_json::json!({ "tags": tags, "refs": refs.len(), "reason": reason });
        self.append_raw(PERSONAL_ERASED, by, &body.to_string())?;
        Ok(refs.len())
    }
}

impl Journal for Store {
    fn append(&self, kind: &str, actor: &Actor, body: &str) -> Result<Record, JournalError> {
        let body = self.spool(body)?;
        self.append_raw(kind, actor, &body)
    }

    fn append_all(&self, actor: &Actor, facts: &[(&str, String)]) -> Result<(), JournalError> {
        if facts.is_empty() {
            return Ok(());
        }
        let facts = facts
            .iter()
            .map(|(kind, body)| Ok(self.fact(kind, actor, &self.spool(body)?)?.0))
            .collect::<Result<Vec<_>, JournalError>>()?;
        self.write(facts).map(|_| ())
    }

    fn records(&self) -> Result<Vec<Record>, JournalError> {
        let raw = lock(&self.backing)
            .records()
            .map_err(|error| self.fail(error))?;
        let mut index = Index::default();
        let mut records = Vec::with_capacity(raw.len());
        for record in raw {
            if record.is_reserved() || record.kind() == PERSONAL_ERASED {
                continue;
            }
            let seq = record.seq();
            let read: Read = record.json().map_err(|error| JournalError::Broken {
                seq,
                reason: format!("not an emob record ({error})"),
            })?;
            let mut body = read.body.get().to_owned();
            if let Some((key, purpose)) = &self.sealing {
                let refused = |reason: String| JournalError::Sealed { seq, reason };
                let sealed: Sealed = serde_json::from_str(&body)
                    .map_err(|error| refused(format!("not a sealed record ({error})")))?;
                body = key
                    .open_str(&Self::aad(purpose, record.kind()), &sealed)
                    .map_err(|error| refused(error.to_string()))?;
            }
            let body = self.unspool(body, &mut index)?;
            records.push(Record {
                seq,
                prev: record.prev().to_string(),
                hash: record.digest().to_string(),
                kind: record.kind().to_owned(),
                actor: read.actor,
                body,
            });
        }
        *lock(&self.index) = index;
        Ok(records)
    }

    fn head(&self) -> Result<Head, JournalError> {
        Ok(Head::of(lock(&self.backing).head()))
    }

    fn erase(&self, subject: &str, by: &Actor) -> Result<usize, JournalError> {
        let tag = personal::tag(self.spool_key()?, subject);
        let refs: Vec<_> = lock(&self.index)
            .by_tag
            .get(&tag)
            .map(|refs| refs.iter().map(|at| (tag.clone(), *at)).collect())
            .unwrap_or_default();
        self.erased(&refs, by, "request")
    }

    fn sweep(&self, today: time::Date, by: &Actor) -> Result<usize, JournalError> {
        let refs: Vec<_> = lock(&self.index)
            .by_until
            .range(..today)
            .flat_map(|(_, refs)| refs.iter().cloned())
            .collect();
        self.erased(&refs, by, "retention")
    }
}

/// A service's state, folded from its journal and extended by appending to it.
///
/// `S` is the aggregate, `E` the events it folds. A fact reaches the journal before it
/// reaches the state, so a process killed between the two loses a decision nobody was
/// told about.
pub struct Folded<S, E, J> {
    state: S,
    journal: J,
    apply: fn(&mut S, E),
    /// The day retention was last swept: a daemon that runs past midnight
    /// sweeps again before its first append of the new day.
    swept: time::Date,
}

impl<S, E, J> core::fmt::Debug for Folded<S, E, J>
where
    S: core::fmt::Debug,
{
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Folded")
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl<S, E, J> Folded<S, E, J>
where
    E: Serialize + DeserializeOwned + Kinded,
    J: Journal,
{
    /// Rebuild the state by folding every record in the journal over `apply`, after
    /// erasing every [`Personal`] value whose retention has ended.
    ///
    /// # Errors
    ///
    /// When the journal does not verify, and [`JournalError::Encoding`] when a record's
    /// body is not an event this build understands, such as one a later version wrote.
    pub fn open(empty: S, journal: J, apply: fn(&mut S, E)) -> Result<Self, JournalError> {
        let mut state = empty;
        let mut records = journal.records()?;
        // What passed its retention is erased before the fold, so the state
        // never holds it again.
        let today = time::OffsetDateTime::now_utc().date();
        if journal.sweep(today, &Actor::Timer)? > 0 {
            records = journal.records()?;
        }
        for record in records {
            let event: E =
                serde_json::from_str(&record.body).map_err(|source| JournalError::Encoding {
                    doing: "read back",
                    source,
                })?;
            apply(&mut state, event);
        }
        Ok(Self {
            state,
            journal,
            apply,
            swept: today,
        })
    }

    /// Erase what passed its retention, once a day, before the day's first
    /// append. The state already folded keeps its copy until the next open.
    fn sweep_daily(&mut self) -> Result<(), JournalError> {
        let today = time::OffsetDateTime::now_utc().date();
        if today > self.swept {
            self.journal.sweep(today, &Actor::Timer)?;
            self.swept = today;
        }
        Ok(())
    }

    /// Record a fact `by` its actor and fold it in.
    ///
    /// # Errors
    ///
    /// Whatever the journal could not do. The state is **not** advanced when
    /// the record could not be written.
    pub fn record(&mut self, by: &Actor, event: E) -> Result<Record, JournalError> {
        let body = serde_json::to_string(&event).map_err(|source| JournalError::Encoding {
            doing: "written",
            source,
        })?;
        self.sweep_daily()?;
        let record = self.journal.append(event.kind(), by, &body)?;
        (self.apply)(&mut self.state, event);
        Ok(record)
    }

    /// Record facts `by` one actor with one durability barrier, and fold them
    /// in: seeding ten thousand stations is one write, not ten thousand.
    ///
    /// # Errors
    ///
    /// Whatever the journal could not do. The state is **not** advanced.
    pub fn record_all(&mut self, by: &Actor, events: Vec<E>) -> Result<(), JournalError> {
        let facts = events
            .iter()
            .map(|event| {
                serde_json::to_string(event)
                    .map(|body| (event.kind(), body))
                    .map_err(|source| JournalError::Encoding {
                        doing: "written",
                        source,
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        self.sweep_daily()?;
        self.journal.append_all(by, &facts)?;
        for event in events {
            (self.apply)(&mut self.state, event);
        }
        Ok(())
    }

    /// Record a fact the caller has **already** applied.
    ///
    /// For a service whose decision and mutation are one call. When this fails the state
    /// has advanced and the journal has not, so the caller must stop, not retry.
    ///
    /// # Errors
    ///
    /// Whatever the journal could not do.
    pub fn note(&mut self, by: &Actor, event: &E) -> Result<Record, JournalError> {
        let body = serde_json::to_string(event).map_err(|source| JournalError::Encoding {
            doing: "written",
            source,
        })?;
        self.sweep_daily()?;
        self.journal.append(event.kind(), by, &body)
    }

    /// The folded state.
    pub const fn state(&self) -> &S {
        &self.state
    }

    /// The folded state, to decide on and change in one call. Every change
    /// made through this has to be followed by [`Self::note`].
    pub const fn state_mut(&mut self) -> &mut S {
        &mut self.state
    }

    /// The journal underneath.
    pub const fn journal(&self) -> &J {
        &self.journal
    }
}

/// An event that can say what kind of fact it is, in one short word.
pub trait Kinded {
    /// The kind, as it is written into the record.
    fn kind(&self) -> &'static str;
}

/// Where a daemon's journal lives: `EMOB_JOURNAL_DIR`, else `./var`.
///
/// The default is not a temporary directory, because a reboot would empty it.
#[must_use]
pub fn dir() -> PathBuf {
    std::env::var_os("EMOB_JOURNAL_DIR").map_or_else(|| PathBuf::from("var"), PathBuf::from)
}

#[cfg(test)]
mod tests;
