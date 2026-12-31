//! [`WorkStore`]: the loaded work tree, kept in step with the disk.
//!
//! All disk work happens in one session task per enabled period, one job at a time, each job on
//! the background executor: the first load, a reload after watcher events, and each write. So a
//! write never overlaps a reload and snapshots are published in the order they were read. A
//! process-wide lock also keeps the jobs of an old session (still finishing after `work.enabled`
//! went off and on again) from overlapping the new session's.
//!
//! Watching (D6): the root is watched with [`WATCH_LATENCY`], and every directory of the tree is
//! added to the watcher, because the Linux watcher is not recursive. Events for temporary files
//! and journals are ignored, and so are echoes of the store's own writes: after a write the store
//! records the state it left each touched path in, and an event on a path still in that state is
//! dropped. Any other event reloads the tree.
//!
//! Writing (D7): a command runs against the current snapshot. Before its change is written, every
//! file it replaces is reread and compared with the hash the snapshot was parsed from. If another
//! writer changed one, the tree is reloaded and the command applied again to the fresh state
//! (which may now refuse it), up to [`MAX_RETRIES`] times, so an external edit is never
//! overwritten by a stale copy. A change a registered [`DefinitionWriter`] owns (it writes a task
//! of a new-format project) goes to that writer instead of the disk.
//!
//! Projects of registered [`crate::ProjectSource`]s are merged into every tree read, beside the
//! old-format projects and one-offs read from the root. When project repositories are enabled,
//! every old-format project and one-off refuses writes until it is converted, and the disk writer
//! writes nothing at all. An old-format project (or the old one-offs) that the location record
//! names as converted is left out of the tree; [`WorkStore::conversion_notice`] names it.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bongos_project_repo::{ProjectRepositorySettings, RepositoryLocations};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::{self, Change, Context, Outcome};
use bongos_work_model::files::content_hash;
use bongos_work_model::layout::{self, CHATS_DIR, OP_FILE, TASKS_DIR, is_temp_file};
use bongos_work_model::rules::{Place, Refusal};
use bongos_work_model::store::{self as model_store, NEEDS_CONVERSION, WorkTree};
use db::kvp::KeyValueStore;
use fs::{Fs, PathEvent, PathEventKind, Watcher};
use futures::channel::{mpsc, oneshot};
use futures::{StreamExt as _, select_biased};
use gpui::{AppContext as _, AsyncApp, EventEmitter, Subscription, Task, WeakEntity};
use parking_lot::Mutex;
use settings::{Settings as _, SettingsStore};
use util::ResultExt as _;

use crate::changes_engine::ChangedCount;
use crate::engine::KVP_NAMESPACE;
use crate::overview::{self, Inputs, RepositoryRow};
use crate::rebase_engine::{RebaseChecks, RebaseState};
use crate::ref_watch::{GitDirInfo, RefWatches};
use crate::registry_engine::{DefinitionWriters, DoneHoldRefreshers, DoneHolds, ProjectSources};
use crate::seam_types::{DefinitionWriter, WriteOutcome};
use crate::settings::Repository;
use crate::worktrees_engine::Layout;
use crate::{WorkDirs, WorkSettings};

/// How long the watcher gathers events before delivering them.
/// The key value store key (in [`KVP_NAMESPACE`]) set once the notice about worktrees
/// left under the old `.bongos-worktrees` directories is dismissed.
pub const OLD_WORKTREE_NOTICE_KEY: &str = "old_worktree_notice_dismissed";

/// The key value store key (in [`KVP_NAMESPACE`]) set once the notice explaining the
/// conversion of old-format projects was shown.
pub const CONVERSION_NOTICE_KEY: &str = "conversion_notice_shown";

/// What the conversion notice says the first time it shows.
pub const CONVERSION_EXPLANATION: &str = "Projects in the old plain-file layout cannot be changed \
     while project repositories are on. project: convert (C-c w g C) copies one into a new \
     project repository after showing what it will make and asking; project: convert all copies \
     every one. The old folder is only read, never changed or removed, and nothing is ever \
     converted without you asking.";

pub const WATCH_LATENCY: Duration = Duration::from_millis(200);

/// How many times a write is reapplied after its files changed under it.
pub const MAX_RETRIES: usize = 3;

/// How long the state a write left a path in is remembered for the self-echo filter.
pub const ECHO_TTL: Duration = Duration::from_secs(10);

/// The refusal of a change to a new-format task that no definition writer takes.
pub const NO_DEFINITION_WRITER: &str =
    "this task is kept in a project repository that is not loaded; nothing was written";

/// A command as the writer runs it: the pure function from the tree to a change, which it may
/// call again on a fresh tree.
pub type WorkCommand = Box<dyn Fn(&WorkTree, &Context) -> Outcome + Send + 'static>;

/// Why a write did not happen.
#[derive(Clone, Debug, PartialEq)]
pub enum WriteError {
    /// `work.enabled` is false (or went false before the write ran).
    Off,
    /// The command refused, with the reason to show.
    Refused(Refusal),
    /// The files kept changing under the writer; nothing was written.
    Contended,
    /// Reading or writing the files failed.
    Failed(String),
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Off => write!(f, "The Work view is off (work.enabled)"),
            WriteError::Refused(reason) => write!(f, "{reason}"),
            WriteError::Contended => write!(
                f,
                "The task's files kept changing while bongos tried to write them; try again"
            ),
            WriteError::Failed(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for WriteError {}

/// Counters of what the store did, for tests and logs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    /// Loads at the start of a session.
    pub loads: usize,
    /// Reloads caused by watcher events.
    pub event_reloads: usize,
    /// Event batches dropped as temporary files, journals or echoes.
    pub ignored_batches: usize,
    /// Writes done.
    pub writes: usize,
    /// Times a command was applied again because its files changed under it.
    pub retries: usize,
    /// Stacked tasks whose parent branch was looked at in git by a rebase check.
    pub rebase_probes: usize,
    /// Ref watcher batches that touched a ref and started a rebase check.
    pub ref_events: usize,
    /// Reads of the tree because a project source changed.
    pub source_refreshes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkStoreEvent {
    /// The snapshot changed (or went away).
    Changed,
    /// The rebase and retarget states of stacked tasks changed.
    RebaseChanged,
    /// The tasks that sources say need the owner changed.
    NeedsYouChanged,
    /// A live-modes source was added or removed, or said its answer changed.
    LiveModesChanged,
    /// A changed-file count changed.
    ChangedFilesChanged,
}

/// The global work tree. Reads nothing while `work.enabled` is false.
pub struct WorkStore {
    fs: Arc<dyn Fs>,
    dirs: WorkDirs,
    enabled: bool,
    snapshot: Option<Arc<WorkTree>>,
    /// The tree the session read that [`Self::snapshot`] was made from: the same tree, or a copy
    /// with other done holds.
    read_tree: Option<Arc<WorkTree>>,
    /// The done hold of each held task, by id, as the sources last said ([`DoneHolds`]). Shared
    /// with the session, which fills every tree it reads from it, so a command applied on the
    /// writer sees the same holds as the snapshot. Never stored.
    done_holds: Arc<Mutex<BTreeMap<String, String>>>,
    session: Option<Session>,
    disk_lock: Arc<Mutex<()>>,
    pub(crate) stats: Stats,
    pub(crate) rebase: HashMap<String, RebaseState>,
    #[doc(hidden)]
    pub rebase_checks: RebaseChecks,
    /// The common git dir of each repository path a probe named, found on the background
    /// executor once per enabled period.
    pub(crate) git_dirs: HashMap<PathBuf, GitDirInfo>,
    /// Whether a common git dir gets the slow poll instead of a watcher (D10).
    pub(crate) poll_decider: fn(&Path) -> bool,
    /// The repository overview (D13), recomputed on the background executor.
    overview: Vec<RepositoryRow>,
    overview_task: Option<Task<()>>,
    /// The settings the overview was last computed from, to skip unrelated settings changes.
    overview_settings: Option<(Vec<Repository>, Option<String>)>,
    /// Whether the old worktree root notice was dismissed, read from the key value store.
    old_worktree_notice_dismissed: bool,
    /// Runs on the background executor after the probes of the next full rebase check.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub after_full_probe: Option<Box<dyn FnOnce() + Send>>,
    /// Tasks that need the owner, by id, with the reasons sources gave (D13). Never stored.
    pub(crate) needs_you: BTreeMap<String, Vec<String>>,
    pub(crate) changed: HashMap<PathBuf, ChangedCount>,
    pub(crate) status_runs: usize,
    /// Whether project repositories are enabled, which locks old-format projects; read by the
    /// session's tree reads.
    needs_conversion: Arc<AtomicBool>,
    /// The old-format projects the last read left out because they were converted.
    converted: Vec<ConvertedOld>,
    /// Whether the conversion explanation was shown in an earlier run (or this one).
    conversion_notice_seen: bool,
    /// Whether the conversion explanation shows now: from its first showing until dismissed or
    /// the end of the run.
    explaining_conversion: bool,
    _settings: Subscription,
}

/// An old-format project left out of the tree because it was converted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConvertedOld {
    /// The old folder: `projects/<slug>` or `oneoffs`.
    pub old_dir: PathBuf,
    /// Its name: the project's title, or `one-offs`.
    pub name: String,
    /// The project folder it was converted into.
    pub folder: PathBuf,
}

/// What the Work view says about old-format projects while project repositories are enabled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ConversionNotice {
    /// [`CONVERSION_EXPLANATION`] the first time the notice shows.
    pub explanation: Option<&'static str>,
    /// The old-format projects that need converting, by name.
    pub needs_conversion: Vec<String>,
    /// The converted ones, hidden from the view.
    pub converted: Vec<ConvertedOld>,
}

impl ConversionNotice {
    /// The notice as lines of text.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if let Some(explanation) = self.explanation {
            lines.push(explanation.to_string());
        }
        if !self.needs_conversion.is_empty() {
            lines.push(format!(
                "Old format, needs conversion: {}",
                self.needs_conversion.join(", ")
            ));
        }
        if !self.converted.is_empty() {
            let names: Vec<String> = self
                .converted
                .iter()
                .map(|converted| format!("{} (now {})", converted.name, converted.folder.display()))
                .collect();
            lines.push(format!(
                "Converted, so hidden here: {}; the old folders are kept as they were",
                names.join(", ")
            ));
        }
        lines
    }
}

/// Whether the old worktree root notice was dismissed in an earlier run.
fn read_notice_dismissed(cx: &gpui::App) -> bool {
    read_kvp_flag(OLD_WORKTREE_NOTICE_KEY, cx)
}

fn read_kvp_flag(key: &str, cx: &gpui::App) -> bool {
    KeyValueStore::global(cx)
        .scoped(KVP_NAMESPACE)
        .read(key)
        .log_err()
        .flatten()
        .is_some()
}

/// An enabled period: the queue of writes and the task doing all disk work.
struct Session {
    requests: mpsc::UnboundedSender<Request>,
    /// Cleared when the session ends, so a write that has not started yet never starts.
    alive: Arc<AtomicBool>,
    _run: Task<()>,
    /// The ref watchers and slow-poll timers of the repositories with stacked tasks.
    ref_watches: RefWatches,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.alive.store(false, Ordering::SeqCst);
    }
}

enum Request {
    Write(WriteRequest),
    /// Run work on a task's files, then read the tree again.
    Files(FilesRequest),
    /// Read the tree again because a project source changed.
    Refresh,
}

/// Work on a task's files, run on the writer. It keeps its own result: the writer only says
/// whether it ran.
type FilesOp = Box<dyn FnOnce() + Send + 'static>;

struct WriteRequest {
    ctx: Context,
    /// Moved out of `ctx` before the command first runs, so no retry sees it; handed to a
    /// definition writer that owns the change.
    attestation: Option<PersonAtKeyboard>,
    command: WorkCommand,
    /// Runs only when the change was applied, before the tree is read again.
    files: Option<FilesOp>,
    reply: oneshot::Sender<Result<WriteOutcome, WriteError>>,
}

struct FilesRequest {
    task_id: String,
    op: FilesOp,
    reply: oneshot::Sender<Result<(), WriteError>>,
}

/// Wraps `op` so it can run on the writer, leaving its result in the returned slot.
fn files_op<T, E>(
    op: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> (FilesOp, Arc<Mutex<Option<Result<T, WriteError>>>>)
where
    T: Send + 'static,
    E: Into<WriteError>,
{
    let slot = Arc::new(Mutex::new(None));
    let op: FilesOp = Box::new({
        let slot = slot.clone();
        move || *slot.lock() = Some(op().map_err(Into::into))
    });
    (op, slot)
}

/// Why an op the writer said it ran left no result.
const FILES_OP_LOST: &str = "the work on the task's files did not finish";

impl EventEmitter<WorkStoreEvent> for WorkStore {}

impl WorkStore {
    pub fn new(fs: Arc<dyn Fs>, dirs: WorkDirs, cx: &mut gpui::Context<Self>) -> Self {
        let settings = cx.observe_global::<SettingsStore>(|this, cx| {
            this.sync_enabled(cx);
            this.sync_needs_conversion(cx);
            this.refresh_overview_for_settings(cx);
        });
        let mut this = Self {
            fs,
            dirs,
            enabled: false,
            snapshot: None,
            read_tree: None,
            done_holds: Arc::new(Mutex::new(BTreeMap::new())),
            session: None,
            disk_lock: Arc::new(Mutex::new(())),
            stats: Stats::default(),
            rebase: HashMap::new(),
            rebase_checks: RebaseChecks::default(),
            git_dirs: HashMap::new(),
            poll_decider: fs::requires_poll_watcher,
            overview: Vec::new(),
            overview_task: None,
            overview_settings: None,
            old_worktree_notice_dismissed: read_notice_dismissed(cx),
            #[cfg(any(test, feature = "test-support"))]
            after_full_probe: None,
            needs_you: BTreeMap::new(),
            changed: HashMap::new(),
            status_runs: 0,
            needs_conversion: Arc::new(AtomicBool::new(project_repositories_enabled(cx))),
            converted: Vec::new(),
            conversion_notice_seen: read_kvp_flag(CONVERSION_NOTICE_KEY, cx),
            explaining_conversion: false,
            _settings: settings,
        };
        this.sync_enabled(cx);
        this.refresh_overview_for_settings(cx);
        this
    }

    /// The root as configured. Snapshot paths are under its canonical form (symbolic links
    /// resolved), which is also the path that is watched.
    pub fn root(&self) -> &Path {
        &self.dirs.root
    }

    /// The central directory for worktrees.
    pub fn worktrees(&self) -> &Path {
        &self.dirs.worktrees
    }

    /// The file system the store reads and writes through.
    pub fn fs(&self) -> Arc<dyn Fs> {
        self.fs.clone()
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// The tree as last read, `None` while disabled or before the first load finishes.
    pub fn snapshot(&self) -> Option<Arc<WorkTree>> {
        self.snapshot.clone()
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    /// One row per `work.repositories` entry: where its worktrees go, what is wrong with that,
    /// and its old-root tasks (D13). Empty while disabled. Computed on the background executor
    /// when the snapshot or the repository settings change, so it can lag them briefly.
    pub fn repository_overview(&self) -> &[RepositoryRow] {
        &self.overview
    }

    /// Whether the Repositories page shows the notice that worktrees under the old
    /// `.bongos-worktrees` directories stay where they are: some repository has old-root tasks
    /// and the notice was never dismissed.
    pub fn shows_old_worktree_notice(&self) -> bool {
        !self.old_worktree_notice_dismissed
            && self.overview.iter().any(|row| !row.old_root.is_empty())
    }

    /// Hides the old worktree root notice for good: the key value store remembers it.
    pub fn dismiss_old_worktree_notice(&mut self, cx: &mut gpui::Context<Self>) {
        if self.old_worktree_notice_dismissed {
            return;
        }
        self.old_worktree_notice_dismissed = true;
        let db = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            db.scoped(KVP_NAMESPACE)
                .write(OLD_WORKTREE_NOTICE_KEY.to_string(), "true".to_string())
                .await
        });
        cx.notify();
    }

    /// The record of where this machine's project repositories are.
    pub fn locations_path(&self) -> PathBuf {
        self.dirs
            .locations
            .clone()
            .unwrap_or_else(RepositoryLocations::default_path)
    }

    /// What the Work view says about old-format projects: `None` while project repositories are
    /// off or there is no old-format project. Never converts anything.
    pub fn conversion_notice(&self) -> Option<ConversionNotice> {
        if !self.needs_conversion.load(Ordering::SeqCst) {
            return None;
        }
        let tree = self.snapshot.as_ref()?;
        let mut needs_conversion: Vec<String> = tree
            .projects
            .iter()
            .filter(|project| project.task.needs_conversion)
            .map(|project| {
                project
                    .file
                    .as_ref()
                    .map(|file| file.title.clone())
                    .unwrap_or_else(|| project.slug.clone())
            })
            .collect();
        if tree
            .activities
            .iter()
            .flat_map(|activity| &activity.oneoffs)
            .any(|oneoff| oneoff.needs_conversion)
        {
            needs_conversion.push("one-offs".to_string());
        }
        if needs_conversion.is_empty() && self.converted.is_empty() {
            return None;
        }
        Some(ConversionNotice {
            explanation: self.explaining_conversion.then_some(CONVERSION_EXPLANATION),
            needs_conversion,
            converted: self.converted.clone(),
        })
    }

    /// Hides the conversion explanation; it was already remembered as shown.
    pub fn dismiss_conversion_notice(&mut self, cx: &mut gpui::Context<Self>) {
        if self.explaining_conversion {
            self.explaining_conversion = false;
            cx.notify();
        }
    }

    /// Shows the conversion explanation the first time there is an old-format project to
    /// explain, and remembers that it was shown, so later runs do not show it again.
    fn note_conversion_notice(&mut self, cx: &mut gpui::Context<Self>) {
        if self.conversion_notice_seen || self.conversion_notice().is_none() {
            return;
        }
        self.conversion_notice_seen = true;
        self.explaining_conversion = true;
        let db = KeyValueStore::global(cx);
        db::write_and_log(cx, move || async move {
            db.scoped(KVP_NAMESPACE)
                .write(CONVERSION_NOTICE_KEY.to_string(), "true".to_string())
                .await
        });
    }

    /// Recomputes the overview when the repositories or the default root differ from what it was
    /// last computed from.
    fn refresh_overview_for_settings(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.enabled {
            return;
        }
        let settings = WorkSettings::get_global(cx);
        let current = (
            crate::repositories_engine::RepositorySource::checked_out(cx),
            settings.default_worktree_root.clone(),
        );
        if self.overview_settings.as_ref() != Some(&current) {
            self.refresh_overview(cx);
        }
    }

    /// Recomputes [`Self::repository_overview`] because a layer above the settings (the project's
    /// lane table) changed which root it decides.
    pub fn refresh_root_layers(&mut self, cx: &mut gpui::Context<Self>) {
        self.refresh_overview(cx);
    }

    /// Recomputes [`Self::repository_overview`] from the snapshot and the settings.
    pub(crate) fn refresh_overview(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.enabled {
            return;
        }
        let settings = WorkSettings::get_global(cx);
        let repositories = crate::repositories_engine::RepositorySource::checked_out(cx);
        self.overview_settings =
            Some((repositories.clone(), settings.default_worktree_root.clone()));
        let inputs = Inputs {
            repositories: repositories.clone(),
            layout: Layout {
                default_root: settings.default_worktree_root.clone(),
                home: util::paths::home_dir().clone(),
                central: self.dirs.worktrees.clone(),
            },
            tree: self.snapshot(),
            known: self.git_dirs.clone(),
            poll_decider: self.poll_decider,
            layers: repositories
                .iter()
                .map(|repository| overview::RootLayers::decided(&repository.name, cx))
                .collect(),
        };
        let fs = self.fs();
        // A newer request replaces (and so cancels) one still running.
        self.overview_task = Some(cx.spawn(async move |this, cx| {
            let (rows, learned) = cx
                .background_spawn(async move { overview::compute(fs.as_ref(), inputs).await })
                .await;
            this.update(cx, |store, cx| {
                store.git_dirs.extend(learned);
                if store.overview != rows {
                    store.overview = rows;
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    /// Replaces the check that decides which repositories get the slow poll (D10); tests use it
    /// to put a repository on the slow poll without a network mount.
    #[cfg(any(test, feature = "test-support"))]
    pub fn set_poll_decider(&mut self, poll_decider: fn(&Path) -> bool) {
        self.poll_decider = poll_decider;
        self.git_dirs.clear();
    }

    pub(crate) fn ref_watches(&self) -> Option<&RefWatches> {
        self.session.as_ref().map(|session| &session.ref_watches)
    }

    pub(crate) fn ref_watches_mut(&mut self) -> Option<&mut RefWatches> {
        self.session
            .as_mut()
            .map(|session| &mut session.ref_watches)
    }

    /// Queues `command` on the serial writer. The returned task resolves once the snapshot
    /// includes the change: written (for a new-format project, applied to its state when the
    /// change is state only) or shown as pending (`Task::pending`) when it waits to land. Or it
    /// resolves with why it was not. A landing's later outcome is not in this result; see
    /// [`Self::write_outcome`].
    ///
    /// The context's attestation is moved out before the command runs, so retries never see it;
    /// a definition writer that owns the change receives it.
    pub fn write(
        &mut self,
        ctx: Context,
        command: impl Fn(&WorkTree, &Context) -> Outcome + Send + 'static,
        cx: &mut gpui::Context<Self>,
    ) -> Task<Result<Change, WriteError>> {
        let outcome = self.write_outcome(ctx, command, cx);
        cx.background_spawn(async move { outcome.await.map(WriteOutcome::into_change) })
    }

    /// [`Self::write`], resolving with whether the change was applied or waits to land.
    pub fn write_outcome(
        &mut self,
        ctx: Context,
        command: impl Fn(&WorkTree, &Context) -> Outcome + Send + 'static,
        cx: &mut gpui::Context<Self>,
    ) -> Task<Result<WriteOutcome, WriteError>> {
        self.queue_write(ctx, Box::new(command), None, cx)
    }

    /// [`Self::write_outcome`], then `op` on the task's files, on the serial writer with nothing
    /// in between: `op` runs only when the change was applied, and the tree is read again after
    /// it, before the writer takes the next request. A refusal, a failure or a change that waits
    /// to land skips `op` (the result then holds `None`). An error from `op` is returned; the
    /// applied change is kept and the tree is still read again.
    pub fn write_with_files<T, E>(
        &mut self,
        ctx: Context,
        command: impl Fn(&WorkTree, &Context) -> Outcome + Send + 'static,
        op: impl FnOnce() -> Result<T, E> + Send + 'static,
        cx: &mut gpui::Context<Self>,
    ) -> Task<Result<(WriteOutcome, Option<T>), WriteError>>
    where
        T: Send + 'static,
        E: Into<WriteError>,
    {
        let (op, slot) = files_op(op);
        let outcome = self.queue_write(ctx, Box::new(command), Some(op), cx);
        cx.background_spawn(async move {
            let outcome = outcome.await?;
            if !matches!(outcome, WriteOutcome::Applied(_)) {
                return Ok((outcome, None));
            }
            let value = slot
                .lock()
                .take()
                .unwrap_or_else(|| Err(WriteError::Failed(FILES_OP_LOST.to_string())))?;
            Ok((outcome, Some(value)))
        })
    }

    /// Runs `op` on the files of the task `task_id` on the serial writer, then reads the tree
    /// again before the writer takes the next request. Refused, without running `op`, exactly as
    /// a command on the task would be: by its write guard, or because it is in the old format
    /// while project repositories are enabled. The context is not recorded anywhere: no command
    /// runs, so there is no history entry.
    pub fn write_files<T, E>(
        &mut self,
        _ctx: Context,
        task_id: &str,
        op: impl FnOnce() -> Result<T, E> + Send + 'static,
        cx: &mut gpui::Context<Self>,
    ) -> Task<Result<T, WriteError>>
    where
        T: Send + 'static,
        E: Into<WriteError>,
    {
        let Some(session) = &self.session else {
            return Task::ready(Err(WriteError::Off));
        };
        let (op, slot) = files_op(op);
        let (reply, response) = oneshot::channel();
        let request = FilesRequest {
            task_id: task_id.to_string(),
            op,
            reply,
        };
        if session
            .requests
            .unbounded_send(Request::Files(request))
            .is_err()
        {
            return Task::ready(Err(WriteError::Off));
        }
        cx.background_spawn(async move {
            response.await.unwrap_or(Err(WriteError::Off))?;
            slot.lock()
                .take()
                .unwrap_or_else(|| Err(WriteError::Failed(FILES_OP_LOST.to_string())))
        })
    }

    fn queue_write(
        &mut self,
        mut ctx: Context,
        command: WorkCommand,
        files: Option<FilesOp>,
        cx: &mut gpui::Context<Self>,
    ) -> Task<Result<WriteOutcome, WriteError>> {
        let attestation = ctx.take_attestation();
        let Some(session) = &self.session else {
            return Task::ready(Err(WriteError::Off));
        };
        let (reply, response) = oneshot::channel();
        let request = WriteRequest {
            ctx,
            attestation,
            command,
            files,
            reply,
        };
        if session
            .requests
            .unbounded_send(Request::Write(request))
            .is_err()
        {
            return Task::ready(Err(WriteError::Off));
        }
        cx.background_spawn(async move { response.await.unwrap_or(Err(WriteError::Off)) })
    }

    /// Reads the tree again, with the projects every source has now. Sources call it when what
    /// they report changed.
    pub fn refresh_sources(&mut self, _cx: &mut gpui::Context<Self>) {
        if let Some(session) = &self.session {
            session.requests.unbounded_send(Request::Refresh).ok();
        }
    }

    fn sync_needs_conversion(&mut self, cx: &mut gpui::Context<Self>) {
        let enabled = project_repositories_enabled(cx);
        if self.needs_conversion.swap(enabled, Ordering::SeqCst) != enabled {
            self.refresh_sources(cx);
        }
    }

    fn sync_enabled(&mut self, cx: &mut gpui::Context<Self>) {
        let enabled = WorkSettings::get_global(cx).enabled;
        if enabled == self.enabled {
            return;
        }
        self.enabled = enabled;
        if enabled {
            self.start(cx);
        } else {
            // Dropping the session cancels its task, the watcher and the ref watches and timers;
            // queued writes answer `Off`.
            self.session = None;
            self.rebase_checks = RebaseChecks::default();
            self.git_dirs.clear();
            self.overview.clear();
            self.overview_task = None;
            self.overview_settings = None;
            self.set_rebase(HashMap::new(), cx);
            self.read_tree = None;
            if self.snapshot.take().is_some() {
                cx.emit(WorkStoreEvent::Changed);
            }
            cx.notify();
        }
    }

    fn start(&mut self, cx: &mut gpui::Context<Self>) {
        let (requests, receiver) = mpsc::unbounded();
        let fs = self.fs.clone();
        let root = self.dirs.root.clone();
        let lock = self.disk_lock.clone();
        let alive = Arc::new(AtomicBool::new(true));
        let seams = Seams {
            sources: ProjectSources::global(cx),
            writers: DefinitionWriters::global(cx),
            needs_conversion: self.needs_conversion.clone(),
            locations: self.dirs.locations.clone(),
            done_holds: self.done_holds.clone(),
            done_hold_refreshers: DoneHoldRefreshers::global(cx),
        };
        let run = cx.spawn({
            let alive = alive.clone();
            async move |this, cx| run(this, fs, root, lock, alive, seams, receiver, cx).await
        });
        self.session = Some(Session {
            requests,
            alive,
            _run: run,
            ref_watches: RefWatches::default(),
        });
    }

    fn finish(&mut self, done: Done, cx: &mut gpui::Context<Self>) {
        match done.kind {
            DoneKind::Loaded => self.stats.loads += 1,
            DoneKind::Reloaded => self.stats.event_reloads += 1,
            DoneKind::Refreshed => self.stats.source_refreshes += 1,
            DoneKind::Ignored => self.stats.ignored_batches += 1,
            DoneKind::WroteFiles => {}
            DoneKind::Wrote { retries } => {
                self.stats.retries += retries;
                if done
                    .reply
                    .as_ref()
                    .is_some_and(|reply| matches!(reply.result, Some(Ok(_))))
                {
                    self.stats.writes += 1;
                }
            }
        }
        if let Some(converted) = done.converted
            && converted != self.converted
        {
            self.converted = converted;
            cx.notify();
        }
        if let Some(tree) = done.tree
            && !self
                .read_tree
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &tree))
        {
            self.read_tree = Some(tree.clone());
            let tree = self.fill_done_holds(tree, cx);
            self.publish(tree, cx);
            self.note_conversion_notice(cx);
        }
        // After the snapshot, so a caller that awaits the write sees its change.
        if let Some(reply) = done.reply {
            reply.send();
        }
        if let Some(reply) = done.files_reply {
            reply.send();
        }
    }
}

impl WorkStore {
    /// Asks the done hold sources again about every task of the snapshot and publishes it again
    /// when a hold changed. [`DoneHolds::changed`] calls it.
    pub fn refresh_done_holds(&mut self, cx: &mut gpui::Context<Self>) {
        let Some(snapshot) = self.snapshot.clone() else {
            return;
        };
        let tree = self.fill_done_holds(snapshot.clone(), cx);
        if !Arc::ptr_eq(&tree, &snapshot) {
            self.publish(tree, cx);
        }
    }

    /// Asks the sources about every task of `tree`, remembers the answers for the session's
    /// next reads, and returns `tree` with them: the same tree when no hold differs.
    fn fill_done_holds(
        &mut self,
        tree: Arc<WorkTree>,
        cx: &mut gpui::Context<Self>,
    ) -> Arc<WorkTree> {
        let mut holds = BTreeMap::new();
        if DoneHolds::has_sources(cx) {
            for id in tree.tasks().into_iter().filter_map(|task| task.id()) {
                if let Some(hold) = DoneHolds::hold(id, cx) {
                    holds.insert(id.to_string(), hold);
                }
            }
        }
        let tree = with_done_holds(tree, &holds);
        *self.done_holds.lock() = holds;
        tree
    }

    /// Publishes `tree` as the snapshot, as a load does; tests use it to show a state (a pending
    /// mark, say) that the loader would not produce from files.
    #[cfg(any(test, feature = "test-support"))]
    pub fn publish_for_test(&mut self, tree: Arc<WorkTree>, cx: &mut gpui::Context<Self>) {
        self.publish(tree, cx);
    }

    fn publish(&mut self, tree: Arc<WorkTree>, cx: &mut gpui::Context<Self>) {
        self.snapshot = Some(tree);
        cx.emit(WorkStoreEvent::Changed);
        cx.notify();
        self.refresh_rebase(cx);
        self.refresh_overview(cx);
    }
}

/// `tree` with the done hold of every task set from `holds`: the same tree when none differs.
fn with_done_holds(mut tree: Arc<WorkTree>, holds: &BTreeMap<String, String>) -> Arc<WorkTree> {
    let differs = tree
        .tasks()
        .into_iter()
        .any(|task| task.done_hold.as_ref() != task.id().and_then(|id| holds.get(id)));
    if differs {
        Arc::make_mut(&mut tree).set_done_holds(holds);
    }
    tree
}

/// The `kv` namespaces whose writes never change the Work tree: a write that touches no task and
/// only these does not read the tree again.
pub const NAMESPACES_OUTSIDE_THE_TREE: &[&str] = &["checks.live"];

/// Whether a committed state transaction that wrote the tasks `task_ids` and the `kv` namespaces
/// `namespaces` should read the Work tree again: it names a task, or a namespace other than
/// [`NAMESPACES_OUTSIDE_THE_TREE`] (`checks.owed` and `checks.done` among them, which decide the
/// done holds). A write to `checks.live` alone does not.
pub fn state_change_refreshes_tree(task_ids: &[String], namespaces: &[String]) -> bool {
    !task_ids.is_empty()
        || namespaces.is_empty()
        || namespaces
            .iter()
            .any(|namespace| !NAMESPACES_OUTSIDE_THE_TREE.contains(&namespace.as_str()))
}

/// Whether project repositories are enabled (the `project_repository.enabled` setting), false
/// when its settings are not registered.
fn project_repositories_enabled(cx: &gpui::App) -> bool {
    ProjectRepositorySettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// What the session reads besides the disk: the registered seams, the conversion lock and the
/// location record that says which old-format projects were converted.
struct Seams {
    sources: ProjectSources,
    writers: DefinitionWriters,
    needs_conversion: Arc<AtomicBool>,
    locations: Option<PathBuf>,
    /// The done holds the store last collected, set on every tree read.
    done_holds: Arc<Mutex<BTreeMap<String, String>>>,
    /// Brought up to date after every tree read, before the store asks the sources.
    done_hold_refreshers: DoneHoldRefreshers,
}

/// The session: watch the root, load, then run one job at a time until the store or the session
/// goes away.
#[allow(clippy::too_many_arguments)]
async fn run(
    this: WeakEntity<WorkStore>,
    fs: Arc<dyn Fs>,
    root: PathBuf,
    lock: Arc<Mutex<()>>,
    alive: Arc<AtomicBool>,
    seams: Seams,
    mut requests: mpsc::UnboundedReceiver<Request>,
    cx: &mut AsyncApp,
) {
    let background = cx.background_executor().clone();
    let (root, events, watcher) = background
        .spawn(async move {
            // The root must exist to be watched. It is resolved once, so that a root reached
            // through a symbolic link is watched, loaded and compared with event paths under the
            // same spelling.
            fs.create_dir(&root).await.log_err();
            let root = fs.canonicalize(&root).await.unwrap_or(root);
            let (events, watcher) = fs.watch(&root, WATCH_LATENCY).await;
            (root, events, watcher)
        })
        .await;
    let mut events = events.fuse();
    let mut disk = Disk {
        root,
        watcher,
        lock,
        alive,
        seams,
        tree: None,
        converted: Vec::new(),
        echoes: Echoes::default(),
        watched: BTreeSet::new(),
    };
    let mut job = Job::Load;
    loop {
        let (returned, done) = background
            .spawn(async move {
                let done = disk.run(job);
                (disk, done)
            })
            .await;
        disk = returned;
        if this.update(cx, |store, cx| store.finish(done, cx)).is_err() {
            return;
        }
        job = select_biased! {
            request = requests.next() => match request {
                Some(Request::Write(request)) => Job::Write(request),
                Some(Request::Files(request)) => Job::Files(request),
                Some(Request::Refresh) => Job::Refresh,
                None => return,
            },
            batch = events.next() => match batch {
                Some(batch) => Job::Events(batch),
                None => {
                    log::error!("the work tree watcher stopped; restart bongos to watch again");
                    return;
                }
            },
        };
    }
}

enum Job {
    Load,
    Events(Vec<PathEvent>),
    Write(WriteRequest),
    Files(FilesRequest),
    Refresh,
}

enum DoneKind {
    Loaded,
    Reloaded,
    Refreshed,
    Ignored,
    Wrote { retries: usize },
    WroteFiles,
}

struct Done {
    kind: DoneKind,
    /// The tree after the job, when it read one.
    tree: Option<Arc<WorkTree>>,
    /// The converted old-format projects the tree leaves out, when it read one.
    converted: Option<Vec<ConvertedOld>>,
    reply: Option<Reply>,
    files_reply: Option<Reply<Result<(), WriteError>>>,
}

/// The answer to a write that ran. The store sends it after publishing the snapshot; if the
/// session ended first (the store was disabled while the write ran), dropping it still sends the
/// real result, so a write that landed never reports `Off`.
struct Reply<R = Result<WriteOutcome, WriteError>> {
    sender: Option<oneshot::Sender<R>>,
    result: Option<R>,
}

impl<R> Reply<R> {
    fn send(mut self) {
        self.deliver();
    }

    fn deliver(&mut self) {
        if let (Some(sender), Some(result)) = (self.sender.take(), self.result.take()) {
            sender.send(result).ok();
        }
    }
}

impl<R> Drop for Reply<R> {
    fn drop(&mut self) {
        self.deliver();
    }
}

/// The session's disk state, moved into each background job and back.
struct Disk {
    root: PathBuf,
    watcher: Arc<dyn Watcher>,
    lock: Arc<Mutex<()>>,
    alive: Arc<AtomicBool>,
    seams: Seams,
    tree: Option<Arc<WorkTree>>,
    converted: Vec<ConvertedOld>,
    echoes: Echoes,
    /// The directories added to the watcher, apart from the root.
    watched: BTreeSet<PathBuf>,
}

impl Disk {
    fn run(&mut self, job: Job) -> Done {
        let lock = self.lock.clone();
        let _guard = lock.lock();
        let read = |disk: &Self, kind| Done {
            kind,
            tree: disk.tree.clone(),
            converted: Some(disk.converted.clone()),
            reply: None,
            files_reply: None,
        };
        match job {
            Job::Load => {
                self.reload();
                read(self, DoneKind::Loaded)
            }
            Job::Events(events) => {
                if self.needs_reload(&events) {
                    // Someone else changed the tree: what the store wrote before is no longer
                    // what is there, so nothing more is an echo of it.
                    self.echoes.clear();
                    self.reload();
                    read(self, DoneKind::Reloaded)
                } else {
                    Done {
                        kind: DoneKind::Ignored,
                        tree: None,
                        converted: None,
                        reply: None,
                        files_reply: None,
                    }
                }
            }
            Job::Refresh => {
                self.reload();
                read(self, DoneKind::Refreshed)
            }
            Job::Write(WriteRequest {
                ctx,
                mut attestation,
                command,
                mut files,
                reply,
            }) => {
                let (result, retries) = self.write(&ctx, &mut attestation, &command, &mut files);
                Done {
                    reply: Some(Reply {
                        sender: Some(reply),
                        result: Some(result),
                    }),
                    ..read(self, DoneKind::Wrote { retries })
                }
            }
            Job::Files(FilesRequest { task_id, op, reply }) => {
                let result = self.write_files(&task_id, op);
                Done {
                    files_reply: Some(Reply {
                        sender: Some(reply),
                        result: Some(result),
                    }),
                    ..read(self, DoneKind::WroteFiles)
                }
            }
        }
    }

    /// Reads the tree again (keeping last good parses) and brings the watcher up to date. A
    /// directory that appeared since the last read may have had files written into it before it
    /// was watched, which produced no event, so the tree is read once more after new directories
    /// are added.
    fn reload(&mut self) {
        self.read_tree();
        if self.refresh_watches() {
            self.read_tree();
            self.refresh_watches();
        }
    }

    /// Reads the old-format tree from the root, and when project repositories are enabled
    /// leaves out its converted projects and locks the rest; then adds the projects of the
    /// sources.
    fn read_tree(&mut self) {
        let mut tree = match &self.tree {
            Some(previous) => model_store::reload(&self.root, previous),
            None => model_store::load(&self.root),
        };
        self.converted.clear();
        if self.seams.needs_conversion.load(Ordering::SeqCst) {
            let locations = self
                .seams
                .locations
                .as_ref()
                .and_then(|path| RepositoryLocations::load(path).log_err());
            self.converted = hide_converted(&mut tree, locations.as_ref());
            for project in &mut tree.projects {
                project
                    .task
                    .walk_mut(&mut |task| task.needs_conversion = task.definition.is_none());
            }
            for activity in &mut tree.activities {
                for oneoff in &mut activity.oneoffs {
                    oneoff.walk_mut(&mut |task| task.needs_conversion = task.definition.is_none());
                }
            }
        }
        tree.projects.extend(self.seams.sources.projects());
        // After the projects, so what the hold sources know is at least as new as the tree.
        self.seams.done_hold_refreshers.refresh();
        tree.set_done_holds(&self.seams.done_holds.lock());
        self.tree = Some(Arc::new(tree));
    }

    /// Brings the done holds of the tree up to date with what the store last collected, which
    /// may have changed since the tree was read.
    fn refresh_done_holds(&mut self) {
        if let Some(tree) = self.tree.take() {
            let holds = self.seams.done_holds.lock().clone();
            self.tree = Some(with_done_holds(tree, &holds));
        }
    }

    /// Whether `events` name anything other than temporary files, journals, echoes of the
    /// store's own writes, and anything under a `.git` or under the root's `inbox` directory.
    /// A rescan always reloads.
    fn needs_reload(&self, events: &[PathEvent]) -> bool {
        events.iter().any(|event| {
            if event.kind == Some(PathEventKind::Rescan) {
                return true;
            }
            if self.is_new_format_chat_path(&event.path) {
                return true;
            }
            if !event.path.starts_with(&self.root) {
                return false;
            }
            let Ok(rel) = event.path.strip_prefix(&self.root) else {
                return false;
            };
            let in_git = rel.components().any(|c| c.as_os_str() == ".git");
            let in_inbox = rel
                .components()
                .next()
                .is_some_and(|c| c.as_os_str() == "inbox");
            if in_git || in_inbox {
                return false;
            }
            let ignored_name = event
                .path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| is_temp_file(name) || name == OP_FILE);
            !ignored_name && !self.echoes.matches(&event.path, self.tree.as_deref())
        })
    }

    /// Whether `path` is the `chats` directory of a new-format task, or a chat record file in it.
    fn is_new_format_chat_path(&self, path: &Path) -> bool {
        let Some(tree) = &self.tree else {
            return false;
        };
        let new_format_dir = |dir: Option<&Path>| {
            dir.and_then(|dir| tree.task_by_dir(dir))
                .is_some_and(|task| task.definition.is_some())
        };
        if path.file_name().is_some_and(|name| name == CHATS_DIR) {
            return new_format_dir(path.parent());
        }
        let in_chats = path
            .parent()
            .is_some_and(|dir| dir.file_name().is_some_and(|name| name == CHATS_DIR));
        let record = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".toml") && !is_temp_file(name));
        in_chats && record && new_format_dir(path.parent().and_then(|dir| dir.parent()))
    }

    /// Adds every directory of the tree to the watcher and removes the ones that are gone.
    /// Returns whether any directory was added.
    fn refresh_watches(&mut self) -> bool {
        let wanted = match &self.tree {
            Some(tree) => watch_dirs(&self.root, tree),
            None => BTreeSet::new(),
        };
        for gone in self.watched.difference(&wanted) {
            self.watcher.remove(gone).log_err();
        }
        let mut added = false;
        for new in wanted.difference(&self.watched) {
            if self.watcher.add(new).log_err().is_some() {
                added = true;
            }
        }
        self.watched = wanted;
        added
    }

    /// Runs `command` against the current tree and writes its change if none of the files it
    /// replaces changed since they were read; otherwise reloads and applies it again. Once the
    /// change is applied, runs `files` before the tree is read again. Returns the result and how
    /// many times the command was reapplied.
    fn write(
        &mut self,
        ctx: &Context,
        attestation: &mut Option<PersonAtKeyboard>,
        command: &WorkCommand,
        files: &mut Option<FilesOp>,
    ) -> (Result<WriteOutcome, WriteError>, usize) {
        if self.tree.is_none() {
            self.reload();
        }
        self.refresh_done_holds();
        for attempt in 0..=MAX_RETRIES {
            let Some(tree) = self.tree.clone() else {
                break;
            };
            let change = match command(&tree, ctx) {
                Ok(change) => change,
                Err(refusal) => return (Err(WriteError::Refused(refusal)), attempt),
            };
            if let Some(writer) = self.seams.writers.owner(&tree, &change) {
                return (
                    self.write_owned(&*writer, &tree, ctx, attestation, change, files),
                    attempt,
                );
            }
            if touches_new_format(&tree, &change) {
                return (
                    Err(WriteError::Refused(NO_DEFINITION_WRITER.to_string())),
                    attempt,
                );
            }
            // Whatever a command checked, nothing reaches the old-format files while project
            // repositories are enabled: they are only ever read, by `project: convert`.
            if self.seams.needs_conversion.load(Ordering::SeqCst) {
                return (
                    Err(WriteError::Refused(old_format_refusal(&change))),
                    attempt,
                );
            }
            match unchanged_since_read(&tree, &change) {
                Ok(true) => {
                    if !self.alive.load(Ordering::SeqCst) {
                        return (Err(WriteError::Off), attempt);
                    }
                    let result = commands::apply(&self.root, &change);
                    // Even a failed write may have replaced files; remember what is there now.
                    self.echoes.record(&self.root, &change);
                    if result.is_ok()
                        && let Some(files) = files.take()
                    {
                        files();
                    }
                    self.reload();
                    let result = result
                        .map(|()| WriteOutcome::Applied(change))
                        .map_err(|error| WriteError::Failed(error.to_string()));
                    return (result, attempt);
                }
                Ok(false) => {
                    log::info!(
                        "work: files of {} changed since they were read; applying {} again",
                        change.dir.display(),
                        change.entry.event
                    );
                    self.reload();
                }
                Err(error) => return (Err(WriteError::Failed(error.to_string())), attempt),
            }
        }
        (Err(WriteError::Contended), MAX_RETRIES)
    }
}

impl Disk {
    /// Hands `change` to the definition writer that owns it, runs `files` when the writer applied
    /// it (not when it waits to land), then reads the tree again so the snapshot shows what the
    /// writer did.
    fn write_owned(
        &mut self,
        writer: &dyn DefinitionWriter,
        tree: &WorkTree,
        ctx: &Context,
        attestation: &mut Option<PersonAtKeyboard>,
        change: Change,
        files: &mut Option<FilesOp>,
    ) -> Result<WriteOutcome, WriteError> {
        if !self.alive.load(Ordering::SeqCst) {
            return Err(WriteError::Off);
        }
        let result = writer.write(tree, ctx, attestation.take(), change);
        if matches!(result, Ok(WriteOutcome::Applied(_)))
            && let Some(files) = files.take()
        {
            files();
        }
        self.reload();
        result
    }

    /// Runs `op` on the files of the task `task_id`, refused as a command on it would be, then
    /// reads the tree again.
    fn write_files(&mut self, task_id: &str, op: FilesOp) -> Result<(), WriteError> {
        if self.tree.is_none() {
            self.reload();
        }
        let Some(tree) = self.tree.clone() else {
            return Err(WriteError::Failed(
                "the work tree is not loaded".to_string(),
            ));
        };
        let place = Place::locate(&tree, task_id).map_err(WriteError::Refused)?;
        place
            .task
            .check_writable()
            .map_err(|refused| WriteError::Refused(refused.to_string()))?;
        if place.task.definition.is_none() && self.seams.needs_conversion.load(Ordering::SeqCst) {
            return Err(WriteError::Refused(old_format_refusal_in(&place.task.dir)));
        }
        if !self.alive.load(Ordering::SeqCst) {
            return Err(WriteError::Off);
        }
        op();
        self.reload();
        Ok(())
    }
}

/// The refusal of a change to the old-format files while project repositories are enabled.
pub(crate) fn old_format_refusal(change: &Change) -> String {
    old_format_refusal_in(&change.dir)
}

/// The refusal of any change to the old-format task in `dir` while project repositories are
/// enabled.
fn old_format_refusal_in(dir: &Path) -> String {
    format!("{}: {NEEDS_CONVERSION}", dir.display())
}

/// Leaves out of `tree` every old-format project, and the old one-offs, that `locations` names
/// as converted. Returns what was left out.
#[doc(hidden)]
pub fn hide_converted(
    tree: &mut WorkTree,
    locations: Option<&RepositoryLocations>,
) -> Vec<ConvertedOld> {
    let Some(locations) = locations else {
        return Vec::new();
    };
    let mut converted = Vec::new();
    tree.projects.retain(|project| {
        if project.task.definition.is_some() {
            return true;
        }
        let Some(location) = locations.converted_from(&project.task.dir) else {
            return true;
        };
        converted.push(ConvertedOld {
            old_dir: project.task.dir.clone(),
            name: project
                .file
                .as_ref()
                .map(|file| file.title.clone())
                .unwrap_or_else(|| project.slug.clone()),
            folder: location.folder.clone(),
        });
        false
    });
    let oneoffs = layout::oneoffs_dir(&tree.root);
    if !tree.activities.is_empty()
        && let Some(location) = locations.converted_from(&oneoffs)
    {
        converted.push(ConvertedOld {
            old_dir: oneoffs,
            name: "one-offs".to_string(),
            folder: location.folder.clone(),
        });
        tree.activities.clear();
    }
    converted
}

/// Whether `change` touches a new-format task of `tree` (one with a definition): writes its
/// task file, or writes or moves anything under its files folder. The disk writer must never
/// write such a change: the task's state is not in a `task.toml` on disk.
fn touches_new_format(tree: &WorkTree, change: &Change) -> bool {
    let tasks = tree.tasks();
    let new_format: Vec<&Path> = tasks
        .iter()
        .filter(|task| task.definition.is_some())
        .map(|task| task.dir.as_path())
        .collect();
    let under_new_format = |path: &Path| new_format.iter().any(|dir| path.starts_with(dir));
    let writes = change.writes.iter().any(|write| {
        let new_format_id = match write {
            commands::Write::Task { file, .. } => tree
                .task_by_id(&file.id)
                .is_some_and(|task| task.definition.is_some()),
            _ => false,
        };
        new_format_id || under_new_format(&write.path())
    });
    writes
        || under_new_format(&change.dir)
        || change
            .moves
            .iter()
            .any(|moved| under_new_format(&moved.from) || under_new_format(&moved.to))
}

/// Whether every file `change` replaces is still as `tree` read it: same content, or still
/// missing.
fn unchanged_since_read(tree: &WorkTree, change: &Change) -> io::Result<bool> {
    for write in &change.writes {
        let path = before_moves(change, &write.path());
        let (Some(dir), Some(name)) = (
            path.parent(),
            path.file_name().and_then(|name| name.to_str()),
        ) else {
            continue;
        };
        let read = tree.task_by_dir(dir).and_then(|task| task.read_hash(name));
        if disk_hash(&path)? != read {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Where `path`, named by its place after `change`'s moves, is before them.
fn before_moves(change: &Change, path: &Path) -> PathBuf {
    change
        .moves
        .iter()
        .find_map(|moved| {
            path.strip_prefix(&moved.to)
                .ok()
                .map(|rest| moved.from.join(rest))
        })
        .unwrap_or_else(|| path.to_path_buf())
}

/// The hash of the file at `path`, `None` when it does not exist.
fn disk_hash(path: &Path) -> io::Result<Option<u64>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(content_hash(&bytes))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The directories to watch besides the root: `projects/`, `oneoffs/`, each activity, and for
/// each task its directory, its `tasks/` directory and every subdirectory it owns (`notes/`,
/// `docs/`, `chats/`, `runs/` and so on, recursively), but not `.git` or temporary directories.
fn watch_dirs(root: &Path, tree: &WorkTree) -> BTreeSet<PathBuf> {
    let mut dirs = BTreeSet::new();
    for dir in [layout::projects_dir(root), layout::oneoffs_dir(root)] {
        if dir.is_dir() {
            dirs.insert(dir);
        }
    }
    for activity in &tree.activities {
        dirs.insert(activity.dir.clone());
    }
    // Tasks of new-format projects live outside the root; their sources report changes.
    for task in tree.tasks() {
        if task.definition.is_some() {
            // Chat records live in the task directory; watch only it and its `chats/`.
            for dir in [task.dir.clone(), layout::chats_dir(&task.dir)] {
                if dir.is_dir() {
                    dirs.insert(dir);
                }
            }
            continue;
        }
        dirs.insert(task.dir.clone());
        let children = layout::children_dir(&task.dir);
        if children.is_dir() {
            dirs.insert(children);
        }
        owned_subdirs(&task.dir, true, &mut dirs);
    }
    dirs
}

fn owned_subdirs(dir: &Path, top: bool, dirs: &mut BTreeSet<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if is_temp_file(&name) || name == ".git" || (top && name == TASKS_DIR) {
            continue;
        }
        // `file_type` does not follow a symbolic link, so a linked directory is not walked.
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            let path = entry.path();
            owned_subdirs(&path, false, dirs);
            dirs.insert(path);
        }
    }
}

/// What a path holds, as far as the self-echo filter cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathState {
    Absent,
    Dir,
    File(u64),
}

fn path_state(path: &Path) -> Option<PathState> {
    match path.symlink_metadata() {
        Ok(metadata) if metadata.is_dir() => Some(PathState::Dir),
        Ok(_) => std::fs::read(path)
            .ok()
            .map(|bytes| PathState::File(content_hash(&bytes))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Some(PathState::Absent),
        Err(_) => None,
    }
}

/// What the store's own writes left behind, for the self-echo filter.
///
/// A model file (`task.toml`, `project.toml`, `artifacts.toml`) the store wrote is an echo while
/// its content is still what the current tree read: the tree is reloaded after every write, so
/// that is the store's own content, and any other content (an edit after the write, or a later
/// edit back) is not. Other paths (`history.old.toml`, directories created or moved) are an echo
/// while they are still in the state the write left them in. Entries last [`ECHO_TTL`] and are
/// cleared whenever watcher events reload the tree.
#[derive(Default)]
struct Echoes {
    entries: HashMap<PathBuf, (Echo, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Echo {
    /// Compared with the hash the current tree read.
    ModelFile,
    Other(PathState),
}

fn is_model_file(path: &Path) -> bool {
    path.file_name().is_some_and(|name| {
        name == layout::TASK_FILE || name == layout::PROJECT_FILE || name == layout::ARTIFACTS_FILE
    })
}

impl Echoes {
    fn clear(&mut self) {
        self.entries.clear();
    }

    /// Records every path `change` touched: the files it replaced (and `history.old.toml` and
    /// `prompts.txt` beside each), the directories it created or moved, and their parents up to
    /// the root.
    fn record(&mut self, root: &Path, change: &Change) {
        let now = Instant::now();
        self.entries
            .retain(|_, (_, at)| now.duration_since(*at) < ECHO_TTL);
        let mut paths = BTreeSet::new();
        let with_parents = |path: &Path, paths: &mut BTreeSet<PathBuf>| {
            for ancestor in path.ancestors() {
                if ancestor == root || !ancestor.starts_with(root) {
                    break;
                }
                paths.insert(ancestor.to_path_buf());
            }
        };
        for write in &change.writes {
            let path = write.path();
            if let Some(dir) = path.parent() {
                paths.insert(layout::history_old_file(dir));
                // `apply` creates it beside the `task.toml` of a new task.
                paths.insert(layout::prompts_file(dir));
            }
            with_parents(&path, &mut paths);
        }
        for moved in &change.moves {
            with_parents(&moved.from, &mut paths);
            with_parents(&moved.to, &mut paths);
        }
        for path in paths {
            let echo = if is_model_file(&path) {
                Some(Echo::ModelFile)
            } else {
                path_state(&path).map(Echo::Other)
            };
            if let Some(echo) = echo {
                self.entries.insert(path, (echo, now));
            }
        }
    }

    fn matches(&self, path: &Path, tree: Option<&WorkTree>) -> bool {
        let Some((echo, at)) = self.entries.get(path) else {
            return false;
        };
        if at.elapsed() >= ECHO_TTL {
            return false;
        }
        match echo {
            Echo::ModelFile => {
                let (Some(tree), Some(dir), Some(name)) = (
                    tree,
                    path.parent(),
                    path.file_name().and_then(|name| name.to_str()),
                ) else {
                    return false;
                };
                let read = tree.task_by_dir(dir).and_then(|task| task.read_hash(name));
                disk_hash(path).is_ok_and(|on_disk| on_disk.is_some() && on_disk == read)
            }
            Echo::Other(state) => path_state(path).as_ref() == Some(state),
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn reply_for_test(
    sender: oneshot::Sender<Result<WriteOutcome, WriteError>>,
    result: Result<WriteOutcome, WriteError>,
) -> impl Drop {
    Reply {
        sender: Some(sender),
        result: Some(result),
    }
}

#[cfg(test)]
mod needs_reload_tests {
    use super::*;

    struct NoWatcher;

    impl Watcher for NoWatcher {
        fn add(&self, _: &Path) -> anyhow::Result<()> {
            Ok(())
        }
        fn remove(&self, _: &Path) -> anyhow::Result<()> {
            Ok(())
        }
    }

    fn disk(root: &Path) -> Disk {
        Disk {
            root: root.to_path_buf(),
            watcher: Arc::new(NoWatcher),
            lock: Arc::new(Mutex::new(())),
            alive: Arc::new(AtomicBool::new(true)),
            seams: Seams {
                sources: ProjectSources::default(),
                writers: DefinitionWriters::default(),
                needs_conversion: Arc::new(AtomicBool::new(false)),
                locations: None,
                done_holds: Arc::default(),
                done_hold_refreshers: DoneHoldRefreshers::default(),
            },
            tree: None,
            converted: Vec::new(),
            echoes: Echoes::default(),
            watched: BTreeSet::new(),
        }
    }

    fn reloads(disk: &Disk, path: PathBuf, kind: Option<PathEventKind>) -> bool {
        disk.needs_reload(&[PathEvent { path, kind }])
    }

    #[test]
    fn the_inbox_directory_never_reloads() {
        let root = PathBuf::from("/work-root");
        let disk = disk(&root);
        assert!(!reloads(&disk, root.join("inbox/new/x"), None));
        assert!(!reloads(&disk, root.join("inbox"), None));
    }

    #[test]
    fn siblings_of_the_inbox_and_task_files_reload() {
        let root = PathBuf::from("/work-root");
        let disk = disk(&root);
        assert!(reloads(&disk, root.join("inbox-other/x"), None));
        assert!(reloads(&disk, root.join("projects/p/task.toml"), None));
    }

    #[test]
    fn a_rescan_reloads_even_under_the_inbox() {
        let root = PathBuf::from("/work-root");
        let disk = disk(&root);
        assert!(reloads(
            &disk,
            root.join("inbox"),
            Some(PathEventKind::Rescan)
        ));
    }

    fn task_at(dir: &Path, definition: Option<PathBuf>) -> model_store::Task {
        model_store::Task {
            slug: "t".to_string(),
            dir: dir.to_path_buf(),
            definition,
            pending: None,
            needs_conversion: false,
            done_hold: None,
            file: None,
            artifacts: None,
            errors: Vec::new(),
            broken_edges: Vec::new(),
            files: BTreeMap::new(),
            hashes: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    fn disk_with_task(root: &Path, task: model_store::Task) -> Disk {
        let mut disk = disk(root);
        disk.tree = Some(Arc::new(WorkTree {
            root: root.to_path_buf(),
            projects: vec![model_store::Project {
                slug: "p".to_string(),
                file: None,
                task,
            }],
            ..WorkTree::default()
        }));
        disk
    }

    #[test]
    fn chat_records_of_a_new_format_task_outside_the_root_reload() {
        let root = PathBuf::from("/work-root");
        let task_dir = PathBuf::from("/files/t");
        let task = task_at(&task_dir, Some(PathBuf::from("t")));
        let disk = disk_with_task(&root, task);
        assert!(reloads(&disk, task_dir.join("chats"), None));
        assert!(reloads(&disk, task_dir.join("chats/c1.toml"), None));
        assert!(!reloads(&disk, task_dir.join("chats/.c1.toml.tmp-1"), None));
        assert!(!reloads(&disk, task_dir.join("chats/notes.md"), None));
        assert!(!reloads(&disk, task_dir.join("runs/c1.toml"), None));
    }

    #[test]
    fn paths_outside_the_root_of_an_old_format_task_do_not_reload() {
        let root = PathBuf::from("/work-root");
        let task_dir = PathBuf::from("/files/t");
        let disk = disk_with_task(&root, task_at(&task_dir, None));
        assert!(!reloads(&disk, task_dir.join("chats/c1.toml"), None));
        assert!(!reloads(
            &disk,
            PathBuf::from("/elsewhere/chats/c1.toml"),
            None
        ));
    }
}
