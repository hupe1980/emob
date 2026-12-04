//! A journal on an object store, and the lease that says which instance writes.
//!
//! factlog's object journal writes one create-only segment per append, so the
//! store itself decides the one writer: an instance that opens the journal
//! claims the next segment, and the previous writer's next append is refused as
//! [deposed](super::JournalError::Deposed). The chain never forks and nothing
//! acknowledged is lost — that is safety, and it needs no lease.
//!
//! What the lease adds is **liveness**: an instance that finds the lease
//! renewed within [`Lease::TIMEOUT`] stays a standby instead of deposing a
//! healthy writer, and one that finds it stale takes over. A wrong reading
//! costs one deposed writer, never a second chain.
//!
//! The object journal is async and [`super::Journal`] is not, so the journal
//! runs on a thread of its own with a single-threaded runtime; an append waits
//! for the store's acknowledgement the way a file append waits for `fsync`.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;

use object_store::path::Path as ObjectPath;
use object_store::{ObjectStore, ObjectStoreExt as _, PutPayload};

use super::{Backing, JournalError, NOTE};

/// Where a journal lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// A directory on this machine.
    Directory(PathBuf),
    /// A prefix on an object store: `s3://bucket/prefix` or `file:///path`.
    Object {
        /// The store's URL, with the prefix.
        url: String,
    },
}

impl core::fmt::Display for Location {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Directory(dir) => write!(f, "{}", dir.display()),
            Self::Object { url } => f.write_str(url),
        }
    }
}

impl Location {
    /// A location from its text: a URL with `s3://` or `file://`, else a directory.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        if text.starts_with("s3://") || text.starts_with("file://") {
            Self::Object {
                url: text.trim_end_matches('/').to_owned(),
            }
        } else {
            Self::Directory(PathBuf::from(text))
        }
    }

    /// The journal of `daemon` under this location.
    #[must_use]
    pub fn of(&self, daemon: &str) -> Self {
        match self {
            Self::Directory(dir) => Self::Directory(dir.join(daemon)),
            Self::Object { url } => Self::Object {
                url: format!("{url}/{daemon}"),
            },
        }
    }

    /// Whether more than one instance can reach it, so a lease decides who writes.
    #[must_use]
    pub const fn is_shared(&self) -> bool {
        matches!(self, Self::Object { .. })
    }
}

/// The store and the prefix inside it.
fn store(location: &Location) -> Result<(Arc<dyn ObjectStore>, ObjectPath), JournalError> {
    let failed = |reason: String| JournalError::Store {
        location: location.to_string(),
        reason,
    };
    let Location::Object { url } = location else {
        return Err(failed("not an object store".to_owned()));
    };
    if let Some(path) = url.strip_prefix("file://") {
        std::fs::create_dir_all(path).map_err(|e| failed(e.to_string()))?;
        let local = object_store::local::LocalFileSystem::new_with_prefix(path)
            .map_err(|e| failed(e.to_string()))?;
        return Ok((Arc::new(local), ObjectPath::default()));
    }
    let rest = url.strip_prefix("s3://").unwrap_or(url);
    let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    let s3 = object_store::aws::AmazonS3Builder::from_env()
        .with_bucket_name(bucket)
        .build()
        .map_err(|e| failed(e.to_string()))?;
    Ok((Arc::new(s3), ObjectPath::from(prefix)))
}

type Job = Box<dyn FnOnce(&mut Remote) + Send>;

struct Remote {
    runtime: tokio::runtime::Runtime,
    journal: factlog::object::ObjectJournal,
    store: Arc<dyn ObjectStore>,
    note: ObjectPath,
}

/// The object journal, on its own thread.
pub(super) struct Thread {
    jobs: mpsc::Sender<Job>,
}

impl Thread {
    fn call<T: Send + 'static>(&self, job: impl FnOnce(&mut Remote) -> T + Send + 'static) -> T {
        let (reply, answer) = mpsc::channel();
        self.jobs
            .send(Box::new(move |remote| {
                let _ = reply.send(job(remote));
            }))
            .unwrap_or_else(|_| unreachable!("the journal thread lives as long as its handle"));
        answer
            .recv()
            .unwrap_or_else(|_| unreachable!("the journal thread answers every job"))
    }
}

/// Open the journal at `location`, claiming it.
pub(super) fn open(
    location: &Location,
    options: factlog::object::ObjectOptions,
) -> Result<Thread, JournalError> {
    let (store, prefix) = store(location)?;
    let name = location.to_string();
    let (jobs, queue) = mpsc::channel::<Job>();
    let (opened, ready) = mpsc::channel();
    std::thread::Builder::new()
        .name(format!("journal {name}"))
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(error) => {
                    let _ = opened.send(Err(JournalError::Store {
                        location: name,
                        reason: error.to_string(),
                    }));
                    return;
                }
            };
            let journal = runtime.block_on(options.open(Arc::clone(&store), prefix.clone()));
            let journal = match journal {
                Ok(journal) => journal,
                Err(error) => {
                    let _ = opened.send(Err(JournalError::from_factlog(&name, error)));
                    return;
                }
            };
            let _ = opened.send(Ok(()));
            let mut remote = Remote {
                runtime,
                journal,
                store,
                note: prefix.clone().join(NOTE),
            };
            while let Ok(job) = queue.recv() {
                job(&mut remote);
            }
        })
        .map_err(|source| JournalError::Io {
            path: PathBuf::from(location.to_string()),
            doing: "given a thread",
            source,
        })?;
    ready.recv().map_err(|_| JournalError::Store {
        location: location.to_string(),
        reason: "the journal thread stopped while opening".to_owned(),
    })??;
    Ok(Thread { jobs })
}

impl Backing for Thread {
    fn append(&mut self, fact: factlog::Fact) -> Result<factlog::Head, factlog::Error> {
        self.call(move |r| r.runtime.block_on(r.journal.append(fact)))
    }

    fn records(&mut self) -> Result<Vec<factlog::Record>, factlog::Error> {
        self.call(|r| {
            r.runtime.block_on(async {
                let mut records = r.journal.records()?;
                let mut all = Vec::new();
                while let Some(record) = records.next().await {
                    all.push(record?);
                }
                Ok(all)
            })
        })
    }

    fn head(&mut self) -> factlog::Head {
        self.call(|r| r.journal.head())
    }

    fn check(&mut self, head: &factlog::Head) -> Result<(), factlog::Error> {
        let head = *head;
        self.call(move |r| r.runtime.block_on(r.journal.check(&head)))
    }

    fn put(&mut self, bytes: &[u8]) -> Result<factlog::SpoolRef, factlog::Error> {
        let bytes = bytes.to_vec();
        self.call(move |r| r.runtime.block_on(r.journal.spool().put(&bytes)))
    }

    fn get(&mut self, at: &factlog::SpoolRef) -> Result<Option<Vec<u8>>, factlog::Error> {
        let at = *at;
        self.call(move |r| r.runtime.block_on(r.journal.spool().get(&at)))
    }

    fn forget(&mut self, at: &factlog::SpoolRef) -> Result<bool, factlog::Error> {
        let at = *at;
        self.call(move |r| r.runtime.block_on(r.journal.spool().erase(&at)))
    }

    fn read_note(&mut self) -> Result<Option<String>, std::io::Error> {
        self.call(|r| {
            r.runtime.block_on(async {
                match r.store.get(&r.note).await {
                    Ok(got) => {
                        let bytes = got.bytes().await.map_err(std::io::Error::other)?;
                        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
                    }
                    Err(object_store::Error::NotFound { .. }) => Ok(None),
                    Err(error) => Err(std::io::Error::other(error)),
                }
            })
        })
    }

    fn bytes(&mut self) -> Result<Vec<u8>, std::io::Error> {
        // The segments concatenated are the journal: `cat segments/*.jsonl`.
        Err(std::io::Error::other(
            "copy an object journal's segments with the store's own tools",
        ))
    }

    fn write_note(&mut self, note: &str) -> Result<(), std::io::Error> {
        let payload = PutPayload::from(note.as_bytes().to_vec());
        self.call(move |r| {
            r.runtime
                .block_on(r.store.put(&r.note, payload))
                .map(|_| ())
                .map_err(std::io::Error::other)
        })
    }
}

/// Which instance writes a shared journal: an object beside it, renewed by the
/// writer every [`Lease::RENEW`].
#[derive(Debug, Clone)]
pub struct Lease {
    store: Arc<dyn ObjectStore>,
    path: ObjectPath,
    holder: String,
    timeout: Duration,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Held {
    holder: String,
    #[serde(with = "time::serde::rfc3339")]
    renewed: time::OffsetDateTime,
}

impl Lease {
    /// How often the writer renews it.
    pub const RENEW: Duration = Duration::from_secs(5);

    /// How old it may be before another instance takes over.
    pub const TIMEOUT: Duration = Duration::from_secs(15);

    /// The lease of the shared journal at `location`, held as `holder` (this
    /// instance's id); `None` for a directory, which one host owns.
    ///
    /// # Errors
    ///
    /// When the store cannot be configured.
    pub fn of(
        location: &Location,
        holder: impl Into<String>,
    ) -> Result<Option<Self>, JournalError> {
        if !location.is_shared() {
            return Ok(None);
        }
        let (store, prefix) = store(location)?;
        Ok(Some(Self {
            store,
            path: prefix.join("lease"),
            holder: holder.into(),
            timeout: Self::TIMEOUT,
        }))
    }

    /// The lease with another timeout (the estate's `lease_seconds`).
    #[must_use]
    pub const fn lasting(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// How often the writer renews it: a third of its timeout.
    #[must_use]
    pub fn renewal(&self) -> Duration {
        self.timeout / 3
    }

    /// Whether another instance renewed the lease within its timeout of
    /// `now`. An unreadable lease is not fresh: the store decides the writer.
    pub async fn held_by_another(&self, now: time::OffsetDateTime) -> bool {
        let Ok(got) = self.store.get(&self.path).await else {
            return false;
        };
        let Ok(bytes) = got.bytes().await else {
            return false;
        };
        let Ok(held) = serde_json::from_slice::<Held>(&bytes) else {
            return false;
        };
        held.holder != self.holder
            && now - held.renewed < time::Duration::try_from(self.timeout).unwrap_or_default()
    }

    /// Renew it as this instance.
    ///
    /// # Errors
    ///
    /// When the store refuses the write.
    pub async fn renew(&self, now: time::OffsetDateTime) -> Result<(), JournalError> {
        let held = Held {
            holder: self.holder.clone(),
            renewed: now,
        };
        let bytes = serde_json::to_vec(&held).map_err(|source| JournalError::Encoding {
            doing: "written",
            source,
        })?;
        self.store
            .put(&self.path, PutPayload::from(bytes))
            .await
            .map(|_| ())
            .map_err(|error| JournalError::Store {
                location: self.path.to_string(),
                reason: error.to_string(),
            })
    }
}
