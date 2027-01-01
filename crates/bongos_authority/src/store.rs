//! The shared state of a remote authority, kept as refs on a git remote.
//!
//! Each record is a ref (named only by the model's `authority::refs` layout) whose value is a
//! commit. The commit's tree is a state snapshot: its `FORMAT` file and a `record.toml` holding
//! the schema, the handoff number and the record's body. Reads fetch `refs/bongos/*` into
//! `refs/bongos-remote/*` of a local repository and read the records from there; a record whose
//! handoff number is not this engine's (the definitions') is dropped.
//!
//! Every write is one `git push --atomic` of compare-and-swap refspecs, and every write also
//! leases the meta record at the value the writer read, so a write made under an older handoff
//! is refused instead of landing. A ledger is an append-only chain: each entry's commit has the
//! previous entry as first parent, and the order of entries is the first-parent order.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use bongos_project_repo::{
    FORMAT_FILE, FORMAT_LINE, Fresh, Git, Identity, LedgerAppend, LedgerRead, PushFailure,
    RecordWrite, RefSwap, RetryWaiter, SharedState, StateError, Swapped, Versioned,
};
use bongos_project_repo_model::authority::{
    EngineId, RecordKey, RecordKind, RetryPolicy, STATE_SCHEMA, UnixSeconds, refs,
};
use gpui::{BackgroundExecutor, Task};
use serde::{Deserialize, Serialize};

use crate::cache::unix_seconds;
use bongos_core::time::{Clock, SystemClock};

/// The file of a record's tree that holds the record.
pub const RECORD_FILE: &str = "record.toml";
/// How long one fetch or push may take before the remote counts as unreachable.
pub const DEFAULT_NETWORK_TIMEOUT: Duration = Duration::from_secs(60);

/// The contents of a record's `record.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordFile {
    /// The schema the record was written with.
    pub schema: u32,
    /// The handoff number the record was written under.
    pub handoff: u64,
    /// The record itself.
    pub body: String,
}

impl RecordFile {
    /// A record of this bongos's schema.
    pub fn new(handoff: u64, body: impl Into<String>) -> Self {
        RecordFile {
            schema: STATE_SCHEMA,
            handoff,
            body: body.into(),
        }
    }

    pub fn parse(text: &str) -> Result<RecordFile, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn to_toml_string(&self) -> String {
        // A table of plain values always serializes.
        toml::to_string(self).unwrap_or_default()
    }

    /// The record brought up to this bongos's schema, in memory; `SchemaTooNew` for a record
    /// written by a newer bongos. Schema 1 is the first, so nothing older needs changing yet.
    fn upgraded(self) -> Result<RecordFile, StateError> {
        if self.schema > STATE_SCHEMA {
            return Err(StateError::SchemaTooNew {
                found: self.schema,
                known: STATE_SCHEMA,
            });
        }
        Ok(RecordFile {
            schema: STATE_SCHEMA,
            ..self
        })
    }
}

/// Writes `record` as a commit (its tree holding `FORMAT` and `record.toml`) in the repository
/// at `directory`, with `parents`, without touching any ref; answers the commit id.
pub async fn write_record_commit(
    git: &Git,
    directory: &Path,
    identity: &Identity,
    record: &RecordFile,
    parents: &[&str],
    message: &str,
) -> Result<String> {
    // `hash-object` and `mktree` never read the index; the path only satisfies the runner
    // that feeds them standard input, and is never created.
    let unused_index = directory.join("bongos-authority-unused.index");
    let mut blobs = Vec::new();
    for text in [format!("{FORMAT_LINE}\n"), record.to_toml_string()] {
        let blob = git
            .run_on_index(
                directory,
                &unused_index,
                &["hash-object", "-w", "--stdin"],
                Some(text.into_bytes()),
            )
            .await?;
        blobs.push(String::from_utf8_lossy(&blob).trim().to_string());
    }
    let mut entries = Vec::new();
    for (name, blob) in [FORMAT_FILE, RECORD_FILE].iter().zip(&blobs) {
        entries.extend_from_slice(format!("100644 blob {blob}\t{name}").as_bytes());
        entries.push(0);
    }
    let tree = git
        .run_on_index(directory, &unused_index, &["mktree", "-z"], Some(entries))
        .await?;
    let tree = String::from_utf8_lossy(&tree).trim().to_string();
    Ok(git
        .commit_tree(directory, &tree, parents, message, identity)
        .await?)
}

/// The length a ledger's first-parent chain may reach before an append rebuilds it. Every fetch
/// of `+refs/bongos/*` has a 60 s timeout, so a history that grows one commit per row forever
/// eventually times out every fetch.
const LEDGER_ROTATE_AT: usize = 4000;
/// The newest rows a rotation keeps. Readers need only the recent ones: job lines within the
/// chart window, and the ref's version changes as a heartbeat.
const LEDGER_KEEP_ROWS: usize = 3000;

/// The key of the meta record's body that closes the state at a handoff number.
pub const CLOSED_KEY: &str = "closed";

/// The handoff number the meta record `body` closes the state at (its `closed` key); `None` for
/// a body that closes nothing (or is not a table).
pub fn closed_marker(body: &str) -> Option<u64> {
    let table: toml::Table = body.parse().ok()?;
    let closed = table.get(CLOSED_KEY)?.as_integer()?;
    u64::try_from(closed).ok()
}

/// The lock the fetches into the local repository at `directory` take, one per directory in
/// this process. Two fetches at once into the same repository race on the locks of the copies
/// they both update (`refs/bongos-remote/*`): git refuses the loser ("cannot lock ref"), which
/// reads as a lost swap, so a plain read (a give-back's, a queue's) failed with state contention
/// while nobody had changed the remote. Each fetch reads the remote whole, so waiting for the
/// one in flight costs no more than racing it.
pub(crate) fn fetch_lock(directory: &Path) -> Arc<futures::lock::Mutex<()>> {
    static LOCKS: std::sync::Mutex<
        std::collections::BTreeMap<PathBuf, Arc<futures::lock::Mutex<()>>>,
    > = std::sync::Mutex::new(std::collections::BTreeMap::new());
    LOCKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .entry(directory.to_path_buf())
        .or_default()
        .clone()
}

/// What a [`RemoteStore`] works on.
#[derive(Clone, Debug)]
pub struct RemoteConfig {
    pub git: Git,
    /// A local repository that holds the objects written and the fetched copies of the refs.
    pub directory: PathBuf,
    /// The remote (a validated remote name or URL).
    pub remote: String,
    /// This engine; every ledger and lane it writes names it.
    pub engine: EngineId,
    /// The handoff number of the definitions this engine opened.
    pub handoff: u64,
    /// How often a lost ledger append is tried again.
    pub retry: RetryPolicy,
}

/// The shared state of a remote authority, on a git remote.
#[derive(Clone)]
pub struct RemoteStore {
    pub(crate) inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) config: RemoteConfig,
    identity: Identity,
    pub(crate) waiter: Arc<dyn RetryWaiter>,
    pub(crate) executor: BackgroundExecutor,
    network_timeout: Duration,
    /// The clock that says when the remote was read.
    clock: Arc<dyn Clock>,
}

/// The refs of the remote as last fetched: full ref name to commit.
pub(crate) type RemoteRefs = HashMap<String, String>;

impl RemoteStore {
    /// A store for `config`, waiting between ledger retries through `waiter` and running its
    /// work on `executor`.
    pub fn new(
        config: RemoteConfig,
        waiter: Arc<dyn RetryWaiter>,
        executor: BackgroundExecutor,
    ) -> Self {
        RemoteStore {
            inner: Arc::new(Inner {
                config,
                identity: Identity::default(),
                waiter,
                executor,
                network_timeout: DEFAULT_NETWORK_TIMEOUT,
                clock: Arc::new(SystemClock),
            }),
        }
    }

    /// The store, saying when the remote was read by `clock` instead of the wall clock.
    pub fn with_clock(self, clock: Arc<dyn Clock>) -> Self {
        let inner = &self.inner;
        RemoteStore {
            inner: Arc::new(Inner {
                config: inner.config.clone(),
                identity: inner.identity.clone(),
                waiter: inner.waiter.clone(),
                executor: inner.executor.clone(),
                network_timeout: inner.network_timeout,
                clock,
            }),
        }
    }

    /// The handoff number this store reads and writes under.
    pub fn handoff(&self) -> u64 {
        self.inner.config.handoff
    }

    /// Fetches every record of the remote's state: each ref that names a record of this
    /// schema, with its commit and body. Records of another handoff, unreadable records and
    /// refs that are not records are left out. Nothing local but the fetched copies changes.
    pub fn fetch_all(&self) -> Task<Result<Vec<(RecordKey, Versioned)>, StateError>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.fetch_all().await })
    }

    /// The entries of `engine`'s ledger, oldest first, in first-parent order. Entries written
    /// under another handoff are left out.
    pub fn read_ledger(&self, engine: EngineId) -> Task<Result<Vec<String>, StateError>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.read_ledger(&engine).await })
    }

    /// Every engine that has a ledger ref on the remote, with the committer time of the newest
    /// entry of its ledger (`None` when that time cannot be read), sorted by engine.
    pub fn ledger_writes(&self) -> Task<Result<Vec<(EngineId, Option<UnixSeconds>)>, StateError>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.ledger_writes().await })
    }

    /// The entries of every engine's ledger committed at or after `since`, from one fetch
    /// ([`SharedState::read_ledgers`]).
    pub fn read_ledgers(&self, since: UnixSeconds) -> Task<Result<LedgerRead, StateError>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.read_ledgers(since).await })
    }
}

impl SharedState for RemoteStore {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        let inner = self.inner.clone();
        let keys = keys.to_vec();
        self.inner
            .executor
            .spawn(async move { inner.read_fresh(&keys).await.map_err(anyhow::Error::from) })
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.write(writes, false).await })
    }

    fn list(&self, kind: RecordKind) -> Task<Result<Vec<RecordKey>>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.list(kind).await.map_err(anyhow::Error::from) })
    }

    fn cede(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.write(writes, true).await })
    }

    fn append(&self, append: LedgerAppend) -> Task<Result<(), StateError>> {
        let inner = self.inner.clone();
        self.inner
            .executor
            .spawn(async move { inner.append(append).await })
    }

    fn read_ledgers(&self, since: UnixSeconds) -> Task<Result<LedgerRead, StateError>> {
        RemoteStore::read_ledgers(self, since)
    }
}

impl Inner {
    pub(crate) fn timeout(&self) -> Task<()> {
        self.executor.timer(self.network_timeout)
    }

    fn directory(&self) -> &Path {
        &self.config.directory
    }

    /// Fetches the remote's refs; nothing local changes when the remote cannot be reached. One
    /// fetch at a time runs into the local repository ([`fetch_lock`]).
    pub(crate) async fn fetch(&self) -> Result<RemoteRefs, StateError> {
        let lock = fetch_lock(self.directory());
        let _fetching = lock.lock().await;
        let listed = self
            .config
            .git
            .fetch_bongos_refs(self.directory(), &self.config.remote, self.timeout())
            .await
            .map_err(|failure| match failure {
                PushFailure::Other(text) => StateError::RemoteUnreachable(text),
                failure => remote_error(failure),
            })?;
        Ok(remote_refs(listed))
    }

    /// The keys of `kind` among the copies the last fetch mirrored, in ref order. Reads only
    /// the local mirror, which a fetch prunes, so a record deleted on the remote is gone after
    /// the next fetch and a ref written only locally is never listed.
    async fn list(&self, kind: RecordKind) -> Result<Vec<RecordKey>, StateError> {
        let listed = self
            .config
            .git
            .mirrored_bongos_refs(self.directory())
            .await
            .map_err(|error| StateError::RemoteUnreachable(error.to_string()))?;
        let mut keys: Vec<RecordKey> = remote_refs(listed)
            .into_keys()
            .filter_map(|name| RecordKey::parse_ref(&name))
            .filter(|key| kind.includes(key))
            .collect();
        keys.sort_by_key(|key| key.ref_name());
        Ok(keys)
    }

    /// The records of `commits`, upgraded to this schema; `None` for one without a readable
    /// `record.toml`.
    pub(crate) async fn load(
        &self,
        commits: &[String],
    ) -> Result<Vec<Option<RecordFile>>, StateError> {
        let objects: Vec<String> = commits
            .iter()
            .map(|commit| format!("{commit}:{RECORD_FILE}"))
            .collect();
        let contents = self
            .config
            .git
            .cat_file_batch(self.directory(), &objects)
            .await
            .map_err(|error| StateError::RemoteUnreachable(error.to_string()))?;
        contents
            .into_iter()
            .zip(commits)
            .map(|(content, commit)| {
                let Some(content) = content else {
                    log::warn!("the shared state commit {commit} has no {RECORD_FILE}");
                    return Ok(None);
                };
                match RecordFile::parse(&String::from_utf8_lossy(&content)) {
                    Ok(record) => record.upgraded().map(Some),
                    Err(error) => {
                        log::warn!(
                            "the shared state commit {commit} has a bad {RECORD_FILE}: {error}"
                        );
                        Ok(None)
                    }
                }
            })
            .collect()
    }

    async fn read_fresh(&self, keys: &[RecordKey]) -> Result<Fresh, StateError> {
        let keys = validated(keys.to_vec())?;
        let remote = self.fetch().await?;
        let present: Vec<(RecordKey, String)> = keys
            .into_iter()
            .filter_map(|key| {
                let commit = remote.get(&key.ref_name())?.clone();
                Some((key, commit))
            })
            .collect();
        let commits: Vec<String> = present.iter().map(|(_, commit)| commit.clone()).collect();
        let records = self.load(&commits).await?;
        let mut fresh = Fresh::default();
        for ((key, commit), record) in present.into_iter().zip(records) {
            // A record of another handoff (an older one, or a marker retained at a newer one)
            // is not part of this state.
            if let Some(record) = record
                && record.handoff == self.config.handoff
            {
                fresh.records.insert(
                    key,
                    Versioned {
                        version: commit,
                        body: record.body,
                    },
                );
            }
        }
        Ok(fresh)
    }

    async fn fetch_all(&self) -> Result<Vec<(RecordKey, Versioned)>, StateError> {
        let remote = self.fetch().await?;
        let mut present: Vec<(RecordKey, String)> = remote
            .into_iter()
            .filter_map(|(name, commit)| Some((RecordKey::parse_ref(&name)?, commit)))
            .collect();
        if present.is_empty() {
            return Ok(Vec::new());
        }
        present.sort_by_key(|(key, _)| key.ref_name());
        let commits: Vec<String> = present.iter().map(|(_, commit)| commit.clone()).collect();
        let records = self.load(&commits).await?;
        Ok(present
            .into_iter()
            .zip(records)
            .filter_map(|((key, commit), record)| {
                let record = record.filter(|record| record.handoff == self.config.handoff)?;
                Some((
                    key,
                    Versioned {
                        version: commit,
                        body: record.body,
                    },
                ))
            })
            .collect())
    }

    /// The meta commit of `remote` after checking that it exists, is readable by this schema
    /// and names this engine's handoff.
    pub(crate) async fn meta(&self, remote: &RemoteRefs) -> Result<String, StateError> {
        let Some(commit) = remote.get(&RecordKey::Meta.ref_name()) else {
            return Err(StateError::NoRemoteState);
        };
        let Some(Some(record)) = self
            .load(std::slice::from_ref(commit))
            .await?
            .into_iter()
            .next()
        else {
            return Err(StateError::NoRemoteState);
        };
        // A state closed at a higher handoff (the handoff to the local authority closes the
        // state it leaves) takes no more writes from this engine.
        if let Some(closed) = closed_marker(&record.body)
            && closed > self.config.handoff
        {
            return Err(StateError::HandedOver {
                ours: self.config.handoff,
                theirs: closed,
            });
        }
        if record.handoff != self.config.handoff {
            return Err(StateError::HandedOver {
                ours: self.config.handoff,
                theirs: record.handoff,
            });
        }
        Ok(commit.clone())
    }

    /// Refuses a write to a record that names another engine.
    fn check_owner(&self, key: &RecordKey) -> Result<(), StateError> {
        let engine = match key {
            RecordKey::Ledger(engine) | RecordKey::Lane { engine, .. } => engine,
            _ => return Ok(()),
        };
        if *engine == self.config.engine {
            Ok(())
        } else {
            Err(StateError::Denied(format!(
                "this bongos ({}) cannot write {}, which belongs to engine {engine}",
                self.config.engine,
                key.ref_name()
            )))
        }
    }

    /// Whether a cede may write `key`, a record of another engine: only a delete, at a version
    /// read, of a lane record of a GitHub-hosted engine.
    fn check_cedable(&self, key: &RecordKey, write: &RecordWrite) -> Result<(), StateError> {
        let denied = |why: &str| {
            Err(StateError::Denied(format!(
                "this bongos ({}) cannot cede {}: {why}",
                self.config.engine,
                key.ref_name()
            )))
        };
        match key {
            RecordKey::Lane { engine, .. } if engine.is_hosted() => {}
            _ => return denied("only a lane of a GitHub-hosted engine can be ceded"),
        }
        if write.body.is_some() {
            return denied("a ceded lane is only deleted");
        }
        if write.expected.is_none() {
            return denied("a ceded lane is deleted at the version read");
        }
        Ok(())
    }

    /// Checks that each ceded lane write of `writes` (at `ceded`) still names the lane's current
    /// version on `remote`, and that the same change rewrites the task the lane record holds,
    /// at a version read: for a lane that works a leaf ahead of its parent (`work_ahead = true`),
    /// the leaf's work-ahead record instead.
    async fn check_cede(
        &self,
        writes: &[RecordWrite],
        ceded: &[usize],
        remote: &RemoteRefs,
    ) -> Result<(), StateError> {
        for &index in ceded {
            let write = &writes[index];
            let reference = write.key.ref_name();
            let Some(current) = remote.get(&reference) else {
                return Err(StateError::Contention { attempts: 1 });
            };
            if write.expected.as_ref() != Some(current) {
                return Err(StateError::Contention { attempts: 1 });
            }
            let record = self
                .load(std::slice::from_ref(current))
                .await?
                .into_iter()
                .next()
                .flatten()
                .filter(|record| record.handoff == self.config.handoff);
            let table = record.and_then(|record| record.body.parse::<toml::Table>().ok());
            let task = table
                .as_ref()
                .and_then(|table| table.get("task")?.as_str().map(str::to_string))
                .ok_or_else(|| {
                    StateError::Denied(format!(
                        "{reference} cannot be ceded: its record names no task"
                    ))
                })?;
            // A lane that works a leaf ahead of its parent holds the leaf's work-ahead record,
            // not a task record: that record is the one rewritten with it.
            let work_ahead = table
                .as_ref()
                .and_then(|table| table.get("work_ahead")?.as_bool())
                .unwrap_or(false);
            let (held_key, held) = if work_ahead {
                (
                    RecordKey::WorkAhead(task.clone()),
                    format!("the work-ahead record of {task}"),
                )
            } else {
                (RecordKey::Task(task.clone()), format!("task {task}"))
            };
            let rewritten = writes.iter().any(|write| {
                write.key == held_key && write.body.is_some() && write.expected.is_some()
            });
            if !rewritten {
                return Err(StateError::Denied(format!(
                    "{reference} can only be ceded with a rewrite of {held}, which it holds, in the same change"
                )));
            }
        }
        Ok(())
    }

    fn message(&self, key: &RecordKey, expected: Option<&str>) -> String {
        format!(
            "bongos state {}\n\nengine: {}\nhandoff: {}\nreplaces: {}\n",
            key.ref_name(),
            self.config.engine,
            self.config.handoff,
            expected.unwrap_or("nothing"),
        )
    }

    pub(crate) async fn commit(
        &self,
        key: &RecordKey,
        body: &str,
        parents: &[&str],
        expected: Option<&str>,
    ) -> Result<String, StateError> {
        let record = RecordFile::new(self.config.handoff, body);
        write_record_commit(
            &self.config.git,
            self.directory(),
            &self.identity,
            &record,
            parents,
            &self.message(key, expected),
        )
        .await
        .map_err(|error| StateError::RemoteUnreachable(format!("{error:#}")))
    }

    /// Pushes `swaps` and the lease of the meta record at `meta` (unless a swap writes the meta
    /// record itself) as one atomic push.
    pub(crate) async fn push(
        &self,
        mut swaps: Vec<RefSwap>,
        meta: &str,
    ) -> Result<(), PushFailure> {
        let meta_ref = RecordKey::Meta.ref_name();
        if !swaps.iter().any(|swap| swap.reference == meta_ref) {
            // A push of the value the meta record already has changes nothing, but its lease
            // fails the whole push when the meta record moved since it was read.
            swaps.push(RefSwap {
                reference: meta_ref,
                new: Some(meta.to_string()),
                expected: Some(meta.to_string()),
            });
        }
        self.config
            .git
            .push_cas(
                self.directory(),
                &self.config.remote,
                &swaps,
                self.timeout(),
            )
            .await
    }

    /// What a failed push means. A lost lease is a lost swap, unless the meta record moved to
    /// another handoff. A failure git did not name as a lost lease still is one when a ref no
    /// longer holds what the write expected (another writer created it under the lease).
    pub(crate) async fn after_failed_push(
        &self,
        failure: PushFailure,
        swaps: &[RefSwap],
    ) -> StateError {
        match failure {
            PushFailure::Unreachable | PushFailure::Denied => return remote_error(failure),
            PushFailure::Stale | PushFailure::Other(_) => {}
        }
        let Ok(remote) = self.fetch().await else {
            return remote_error(failure);
        };
        if let Err(error @ StateError::HandedOver { .. }) = self.meta(&remote).await {
            return error;
        }
        let moved = swaps
            .iter()
            .any(|swap| remote.get(&swap.reference) != swap.expected.as_ref());
        if matches!(failure, PushFailure::Stale) || moved {
            StateError::Contention { attempts: 1 }
        } else {
            remote_error(failure)
        }
    }

    /// Writes `writes` as one atomic push. Only a cede (`cede`) may delete a lane record of
    /// another engine, and only as [`Inner::check_cedable`] and [`Inner::check_cede`] allow.
    async fn write(&self, writes: Vec<RecordWrite>, cede: bool) -> Result<Swapped, StateError> {
        if writes.is_empty() && !cede {
            return Ok(Swapped::default());
        }
        let mut seen = HashSet::new();
        let mut ceded = Vec::new();
        for (index, write) in writes.iter().enumerate() {
            let key = write.key.clone().validated().map_err(|error| {
                StateError::Denied(format!("not a record of the shared state: {error}"))
            })?;
            if let Err(error) = self.check_owner(&key) {
                if !cede {
                    return Err(error);
                }
                self.check_cedable(&key, write)?;
                ceded.push(index);
            }
            if !seen.insert(key.ref_name()) {
                return Err(StateError::Denied(format!(
                    "one change writes {} twice",
                    key.ref_name()
                )));
            }
        }
        if cede && ceded.is_empty() {
            return Err(StateError::Denied(
                "the change cedes no lane of a GitHub-hosted engine".to_string(),
            ));
        }
        let remote = self.fetch().await?;
        let meta = self.meta(&remote).await?;
        if cede {
            self.check_cede(&writes, &ceded, &remote).await?;
        }
        let present: Vec<(usize, String)> = writes
            .iter()
            .enumerate()
            .filter_map(|(index, write)| Some((index, remote.get(&write.key.ref_name())?.clone())))
            .collect();
        let current: Vec<String> = present.iter().map(|(_, commit)| commit.clone()).collect();
        // A record written by a newer bongos is never replaced by this one.
        let records = self.load(&current).await?;
        // A ref holding a record readers drop (another handoff's, or an unreadable one) reads as
        // absent, so a write expecting the record absent leases the ref at what it holds and
        // replaces it; the meta lease still refuses the write if the handoff moved.
        let mut dropped: HashMap<usize, String> = HashMap::new();
        for ((index, commit), record) in present.into_iter().zip(records) {
            let readable = record.is_some_and(|record| record.handoff == self.config.handoff);
            if !readable && writes[index].expected.is_none() {
                dropped.insert(index, commit);
            }
        }

        let mut swaps = Vec::with_capacity(writes.len() + 1);
        let mut versions = Vec::with_capacity(writes.len());
        for (index, write) in writes.iter().enumerate() {
            let expected = dropped.remove(&index).or_else(|| write.expected.clone());
            let new = match &write.body {
                Some(body) => Some(
                    self.commit(&write.key, body, &[], expected.as_deref())
                        .await?,
                ),
                None => None,
            };
            versions.push((write.key.clone(), new.clone()));
            swaps.push(RefSwap {
                reference: write.key.ref_name(),
                new,
                expected,
            });
        }
        match self.push(swaps.clone(), &meta).await {
            Ok(()) => Ok(Swapped { versions }),
            Err(failure) => Err(self.after_failed_push(failure, &swaps).await),
        }
    }

    /// When the first-parent chain at `tip` plus `adding` rows would pass `LEDGER_ROTATE_AT`, the
    /// tip of a fresh chain of its newest `LEDGER_KEEP_ROWS` commits (same trees, messages and
    /// times, the oldest without a parent); `None` when no rotation is due.
    async fn rotated(&self, tip: &str, adding: usize) -> Result<Option<String>, StateError> {
        let unreachable = |error: String| StateError::RemoteUnreachable(error);
        let chain = self
            .config
            .git
            .rev_list_first_parent(self.directory(), tip)
            .await
            .map_err(|error| unreachable(error.to_string()))?;
        if chain.len() + adding <= LEDGER_ROTATE_AT {
            return Ok(None);
        }
        let unused_index = self.directory().join("bongos-authority-unused.index");
        let mut parent: Option<String> = None;
        for listed in chain.iter().take(LEDGER_KEEP_ROWS).rev() {
            let raw = self
                .config
                .git
                .run_raw(self.directory(), &["cat-file", "commit", &listed.id])
                .await
                .map_err(|error| unreachable(error.to_string()))?;
            let text = String::from_utf8_lossy(&raw);
            let (header, message) = text.split_once("\n\n").unwrap_or((&text, ""));
            let mut object = String::new();
            for line in header.lines() {
                if line.starts_with("parent ") {
                    continue;
                }
                object.push_str(line);
                object.push('\n');
                if line.starts_with("tree ") {
                    if let Some(parent) = &parent {
                        object.push_str(&format!("parent {parent}\n"));
                    }
                }
            }
            object.push('\n');
            object.push_str(message);
            let written = self
                .config
                .git
                .run_on_index(
                    self.directory(),
                    &unused_index,
                    &["hash-object", "-t", "commit", "-w", "--stdin"],
                    Some(object.into_bytes()),
                )
                .await
                .map_err(|error| unreachable(error.to_string()))?;
            parent = Some(String::from_utf8_lossy(&written).trim().to_string());
        }
        Ok(parent)
    }

    async fn append(&self, append: LedgerAppend) -> Result<(), StateError> {
        let key = RecordKey::Ledger(append.engine);
        self.check_owner(&key)?;
        let reference = key.ref_name();
        let policy = self.config.retry;
        let mut retries = 0u32;
        loop {
            let remote = self.fetch().await?;
            let meta = self.meta(&remote).await?;
            let tip = remote.get(&reference).cloned();
            if let Some(tip) = &tip {
                self.load(std::slice::from_ref(tip)).await?;
            }
            // One commit per entry, each the first parent of the next, then one push of the end.
            // A chain grown past the rotation bound is first rebuilt from its newest rows; the
            // push still leases the remote tip, so the rebuilt chain replaces the old one.
            let mut last = match &tip {
                Some(tip) => self.rotated(tip, append.entries.len()).await?,
                None => None,
            };
            if last.is_none() {
                last = tip.clone();
            }
            for entry in &append.entries {
                let parents: Vec<&str> = last.as_deref().into_iter().collect();
                let commit = self.commit(&key, entry, &parents, last.as_deref()).await?;
                last = Some(commit);
            }
            if last == tip {
                return Ok(());
            }
            let swaps = vec![RefSwap {
                reference: reference.clone(),
                new: last,
                expected: tip,
            }];
            let error = match self.push(swaps.clone(), &meta).await {
                Ok(()) => return Ok(()),
                Err(failure) => self.after_failed_push(failure, &swaps).await,
            };
            if !matches!(error, StateError::Contention { .. }) {
                return Err(error);
            }
            if policy.exhausted(retries) {
                return Err(StateError::Contention {
                    attempts: retries.saturating_add(1),
                });
            }
            self.waiter
                .wait(policy.delay(retries, self.waiter.jitter()))
                .await;
            retries += 1;
        }
    }

    async fn ledger_writes(&self) -> Result<Vec<(EngineId, Option<UnixSeconds>)>, StateError> {
        let remote = self.fetch().await?;
        let mut tips: Vec<(EngineId, String)> = remote
            .into_iter()
            .filter_map(|(name, commit)| match RecordKey::parse_ref(&name)? {
                RecordKey::Ledger(engine) => Some((engine, commit)),
                _ => None,
            })
            .collect();
        tips.sort_by_key(|tip| tip.0.to_string());
        let mut rows = Vec::new();
        for (engine, tip) in tips {
            let newest = self
                .config
                .git
                .rev_list_first_parent(self.directory(), &tip)
                .await
                .ok()
                .and_then(|chain| chain.first().map(|commit| commit.committed_at))
                .and_then(|time| UnixSeconds::try_from(time).ok());
            rows.push((engine, newest));
        }
        Ok(rows)
    }

    async fn read_ledger(&self, engine: &EngineId) -> Result<Vec<String>, StateError> {
        let remote = self.fetch().await?;
        let Some(tip) = remote.get(&RecordKey::Ledger(engine.clone()).ref_name()) else {
            return Ok(Vec::new());
        };
        let mut chain = self
            .config
            .git
            .rev_list_first_parent(self.directory(), tip)
            .await
            .map_err(|error| StateError::RemoteUnreachable(error.to_string()))?;
        chain.reverse();
        let commits: Vec<String> = chain.into_iter().map(|commit| commit.id).collect();
        Ok(self
            .load(&commits)
            .await?
            .into_iter()
            .flatten()
            .filter(|record| record.handoff == self.config.handoff)
            .map(|record| record.body)
            .collect())
    }

    /// One fetch, then for each `ledger/` ref the entries from its tip back along first parents
    /// up to the first commit older than `since`, put oldest first. Entries of another handoff
    /// are left out. Nothing is written or kept but the fetched copies of the refs.
    async fn read_ledgers(&self, since: UnixSeconds) -> Result<LedgerRead, StateError> {
        let remote = self.fetch().await?;
        let at = unix_seconds(self.clock.as_ref());
        let mut tips: Vec<(EngineId, String)> = remote
            .into_iter()
            .filter_map(|(name, commit)| match RecordKey::parse_ref(&name)? {
                RecordKey::Ledger(engine) => Some((engine, commit)),
                _ => None,
            })
            .collect();
        tips.sort_by_key(|tip| tip.0.to_string());
        let mut read = LedgerRead {
            engines: Vec::new(),
            at: Some(at),
            newest_commit: None,
        };
        for (engine, tip) in tips {
            let chain = self
                .config
                .git
                .rev_list_first_parent(self.directory(), &tip)
                .await
                .map_err(|error| StateError::RemoteUnreachable(error.to_string()))?;
            if let Some(newest) = chain
                .first()
                .and_then(|commit| UnixSeconds::try_from(commit.committed_at).ok())
            {
                read.newest_commit = read.newest_commit.max(Some(newest));
            }
            let mut commits: Vec<String> = chain
                .into_iter()
                .take_while(|commit| {
                    UnixSeconds::try_from(commit.committed_at).is_ok_and(|time| time >= since)
                })
                .map(|commit| commit.id)
                .collect();
            commits.reverse();
            let entries = self
                .load(&commits)
                .await?
                .into_iter()
                .flatten()
                .filter(|record| record.handoff == self.config.handoff)
                .map(|record| record.body)
                .collect();
            read.engines.push((engine, entries));
        }
        Ok(read)
    }
}

/// The fetched copies of `listed` by their full ref name under `refs/bongos/`.
fn remote_refs(listed: Vec<(String, String)>) -> RemoteRefs {
    listed
        .into_iter()
        .map(|(name, oid)| {
            let name = if name.starts_with(refs::PREFIX) {
                name
            } else {
                format!("{}{name}", refs::PREFIX)
            };
            (name, oid)
        })
        .collect()
}

fn validated(keys: Vec<RecordKey>) -> Result<Vec<RecordKey>, StateError> {
    keys.into_iter()
        .map(|key| {
            key.validated().map_err(|error| {
                StateError::Denied(format!("not a record of the shared state: {error}"))
            })
        })
        .collect()
}

pub(crate) fn remote_error(failure: PushFailure) -> StateError {
    match failure {
        PushFailure::Stale => StateError::Contention { attempts: 1 },
        PushFailure::Unreachable => StateError::RemoteUnreachable(failure.to_string()),
        PushFailure::Denied => StateError::Denied(failure.to_string()),
        PushFailure::Other(text) => StateError::Denied(text),
    }
}
