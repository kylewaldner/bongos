//! The Review tab: a workspace item showing one pull request of a review task. This step builds
//! the tab chrome only: the top bar and the three regions (files, diff, description and threads),
//! each region an empty placeholder with a named slot that later steps fill.
//!
//! The top bar is computed by [`TopBar::from_data`], a pure function of the pull request's copy and
//! the time, so it is tested without a window. [`dump_state`] writes the same fields as text for
//! the `review: dump state` action. The layout (the right column beside the diff or under it) is
//! part of the task's view state and is saved the moment it changes.
//!
//! While `review.enabled` is false nothing opens a Review tab and a saved tab does not restore.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use anyhow::{Context as _, Result};
use bongos_review_model::{
    Checks, ChecksState, Clock, PrFile, PrKey, PrState, PullRequest, StackEntry, SystemClock,
    parse_pr_ref,
};
use fs::Fs;
use gpui::{
    App, AppContext as _, Entity, EventEmitter, FocusHandle, Focusable, Hsla, Subscription, Task,
    WeakEntity, Window, div, prelude::*, px,
};
use project::Project;
use settings::{ReviewLayout, Settings as _};
use theme::ActiveTheme as _;
use ui::{Label, LabelCommon as _, LabelSize, h_flex, v_flex};
use workspace::item::{Item, ItemEvent, SerializableItem};
use workspace::{ItemId, Workspace, WorkspaceId};

use markdown::Markdown;

use crate::actions::show_toast;
use crate::collapse::CollapsePolicy;
use crate::description::{Description, dump_description};
use crate::diff::DiffSurface;
use crate::diff_notes::DiffEvent;
use crate::files::{FileList, FileListEvent};
use crate::gh::{GhStatusChanged, GhStatusModel};
use crate::notes_file::NotesFile;
use crate::notes_relocation::{GitRelocator, Relocator};
use crate::objects::DiffBase;
use crate::refresh::{Banner, BannerInputs, BannerKind, banners};
use crate::settings::ReviewSettings;
use crate::state::{ViewState, ViewStateStore};
use crate::store::{
    HeadMoved, PrData, PrSession, PrSessionEvent, RefreshTask, ReviewStore, StoreError,
};
use crate::strip::StripState;
use crate::surface::{
    HunkSummary, NodeChip, PrFileSummary, RevealError, RevealTarget, ReviewEvent, ReviewSurface,
    Side,
};
use crate::thread_blocks::{At, is_outdated_only, navigation_order, outdated_only_files, step};
use crate::threads_list::{ThreadsList, dump_threads};

/// The width of the files column, in pixels.
pub const LEFT_COLUMN_WIDTH: f32 = 275.0;
/// The width of the description and threads column beside the diff, in pixels.
pub const RIGHT_COLUMN_WIDTH: f32 = 330.0;
/// The height of the top bar, in pixels.
pub const TOP_BAR_HEIGHT: f32 = 40.0;

/// What `review: dump state` says when the pull request was never fetched.
const NOT_LOADED: &str = "not loaded";

/// The checks badge of the top bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChecksBadge {
    pub state: ChecksState,
    pub passed: u32,
    pub total: u32,
}

/// How the checks badge is colored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChecksTone {
    /// Every check passed.
    Success,
    /// Any check failed.
    Error,
    /// Pending or not run.
    Muted,
}

impl ChecksBadge {
    pub fn new(checks: Checks) -> Self {
        Self {
            state: checks.state(),
            passed: checks.passed,
            total: checks.passed + checks.failed + checks.pending,
        }
    }

    pub fn tone(&self) -> ChecksTone {
        match self.state {
            ChecksState::Passed => ChecksTone::Success,
            ChecksState::Failed => ChecksTone::Error,
            ChecksState::Pending | ChecksState::None => ChecksTone::Muted,
        }
    }

    /// `checks 5/6`, or `no checks`.
    pub fn text(&self) -> String {
        if self.total == 0 {
            "no checks".to_string()
        } else {
            format!("checks {}/{}", self.passed, self.total)
        }
    }
}

/// The fields of the top bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopBar {
    pub number: u64,
    pub title: String,
    pub state: PrState,
    pub is_draft: bool,
    /// `against <base>`, or `against <trunk> (cumulative)` for the diff against trunk.
    pub base_label: String,
    /// The first seven characters of the head commit.
    pub head_sha: String,
    /// The pull request this one is stacked on.
    pub stacked_on: Option<PrKey>,
    pub checks: ChecksBadge,
    /// When the copy was fetched, as "3 minutes ago".
    pub age: String,
}

impl TopBar {
    /// The top bar of `data` as of `now`. `trunk_diff` is whether the diff is against the trunk.
    pub fn from_data(data: &PrData, trunk_diff: bool, now: SystemTime) -> Self {
        let pr = &data.pr;
        Self {
            number: pr.key.number(),
            title: pr.title.clone(),
            state: pr.state,
            is_draft: pr.is_draft,
            base_label: base_label(pr, &data.stack, trunk_diff),
            head_sha: short_sha(&pr.head_oid),
            stacked_on: stacked_parent(pr, &data.stack).map(|parent| parent.key.clone()),
            checks: ChecksBadge::new(pr.checks),
            age: format_age(data.fetched_at, now),
        }
    }

    /// The state pill: `open`, `draft`, `closed` or `merged`.
    pub fn state_word(&self) -> &'static str {
        match (self.state, self.is_draft) {
            (PrState::Open, true) => "draft",
            (PrState::Open, false) => "open",
            (PrState::Closed, _) => "closed",
            (PrState::Merged, _) => "merged",
        }
    }
}

/// The stack entry `pr` is stacked on: the one whose head branch is `pr`'s base.
pub fn stacked_parent<'a>(pr: &PullRequest, stack: &'a [StackEntry]) -> Option<&'a StackEntry> {
    stack.iter().find(|entry| entry.head_ref == pr.base_ref)
}

/// The base label of the top bar. A stacked pull request diffed against the trunk reads
/// `against <trunk> (cumulative)`; the trunk is the base of the bottom of the stack.
pub fn base_label(pr: &PullRequest, stack: &[StackEntry], trunk_diff: bool) -> String {
    if !trunk_diff {
        return format!("against {}", pr.base_ref);
    }
    let mut trunk = pr.base_ref.clone();
    let mut parent = stacked_parent(pr, stack);
    // The stack is finite; the bound guards a cycle of branch names.
    for _ in 0..=stack.len() {
        let Some(entry) = parent else { break };
        trunk = entry.base_ref.clone();
        parent = stack
            .iter()
            .find(|other| other.head_ref == entry.base_ref && other.key != entry.key);
    }
    format!("against {trunk} (cumulative)")
}

fn short_sha(oid: &str) -> String {
    oid.chars().take(7).collect()
}

/// `then` as an age at `now`: "just now", "3 minutes ago", "2 days ago".
pub fn format_age(then: SystemTime, now: SystemTime) -> String {
    let seconds = now.duration_since(then).unwrap_or_default().as_secs();
    let (count, unit) = if seconds < 60 {
        return "just now".to_string();
    } else if seconds < 3600 {
        (seconds / 60, "minute")
    } else if seconds < 86_400 {
        (seconds / 3600, "hour")
    } else if seconds < 30 * 86_400 {
        (seconds / 86_400, "day")
    } else if seconds < 365 * 86_400 {
        (seconds / (30 * 86_400), "month")
    } else {
        (seconds / (365 * 86_400), "year")
    };
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {unit}{plural} ago")
}

fn layout_name(layout: ReviewLayout) -> &'static str {
    match layout {
        ReviewLayout::Right => "right",
        ReviewLayout::Bottom => "bottom",
    }
}

/// The other layout.
pub fn flipped(layout: ReviewLayout) -> ReviewLayout {
    match layout {
        ReviewLayout::Right => ReviewLayout::Bottom,
        ReviewLayout::Bottom => ReviewLayout::Right,
    }
}

/// The text of `review: dump state`: the pull request, its base label, head, the top bar fields and
/// the layout, one per line.
pub fn dump_state(key: &PrKey, top_bar: Option<&TopBar>, layout: ReviewLayout) -> String {
    let mut out = format!("pr: {key}\n");
    match top_bar {
        Some(bar) => {
            let stacked = match &bar.stacked_on {
                Some(parent) => format!("#{}", parent.number()),
                None => "nothing".to_string(),
            };
            out.push_str(&format!("base: {}\n", bar.base_label));
            out.push_str(&format!("head: {}\n", bar.head_sha));
            out.push_str(&format!("top bar number: #{}\n", bar.number));
            out.push_str(&format!("top bar title: {}\n", bar.title));
            out.push_str(&format!("top bar state: {}\n", bar.state_word()));
            out.push_str(&format!("top bar base: {}\n", bar.base_label));
            out.push_str(&format!("top bar head: {}\n", bar.head_sha));
            out.push_str(&format!("top bar stacked on: {stacked}\n"));
            out.push_str(&format!(
                "top bar checks: {} ({:?})\n",
                bar.checks.text(),
                bar.checks.tone()
            ));
            out.push_str(&format!("top bar age: {}\n", bar.age));
        }
        None => {
            out.push_str(&format!("base: {NOT_LOADED}\n"));
            out.push_str(&format!("head: {NOT_LOADED}\n"));
            out.push_str(&format!("top bar: {NOT_LOADED}\n"));
        }
    }
    out.push_str(&format!("layout: {}\n", layout_name(layout)));
    out
}

/// The row a Review tab is saved as: its task and its pull request, as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    pub task_id: String,
    pub pr: String,
}

impl ViewRow {
    pub fn new(task_id: &str, key: &PrKey) -> Self {
        Self {
            task_id: task_id.to_string(),
            pr: key.to_string(),
        }
    }

    pub fn key(&self) -> Result<PrKey> {
        parse_pr_ref(&self.pr).with_context(|| format!("not a pull request: {}", self.pr))
    }
}

/// The events of a Review tab.
pub enum ReviewViewEvent {
    LayoutChanged,
    Updated,
    /// A thread of the threads list was chosen (`RET` or a click).
    ThreadChosen {
        id: String,
        path: String,
        line: Option<u32>,
    },
}

/// What a refresh says when a note whose post was interrupted went back to draft.
pub const POSTING_INTERRUPTED: &str = "A note's posting was interrupted and it is a draft again; check GitHub before posting it again.";

/// The Review tab of one pull request of a review task.
pub struct ReviewView {
    pub(crate) task_id: String,
    pub(crate) session: Entity<PrSession>,
    pub(crate) state: ViewState,
    pub(crate) state_store: ViewStateStore,
    files: Entity<FileList>,
    /// The diff of the open file; made when the tab is added to a workspace.
    diff: Option<Entity<DiffSurface>>,
    /// A file chosen that the diff has not been told about yet.
    pending_file: Option<PrFile>,
    /// Whether the runs that ended before the tab opened were recorded ([`ReviewView::catch_up_runs`]).
    pub(crate) caught_up: bool,
    /// Whether the diff shows every file (`review: toggle all files`).
    all_files: bool,
    clock: Arc<dyn Clock>,
    /// Where the notes of the pull request are kept, when the work store knows the task.
    notes_path: Option<PathBuf>,
    /// The notes of the pull request, once a file system is known (the tab is in a workspace).
    pub(crate) notes: Option<Entity<NotesFile>>,
    fs: Option<Arc<dyn Fs>>,
    /// The directory of the review's task, when the work store knows it.
    pub(crate) task_dir: Option<PathBuf>,
    /// The artifacts strip under the top bar.
    pub(crate) strip: StripState,
    relocator: Option<Arc<dyn Relocator>>,
    relocation: Task<()>,
    /// Watches the task's manifest, so the strip shows a lock the moment an artifact is hidden.
    manifest_watch: Task<()>,
    focus_handle: FocusHandle,
    pub(crate) threads_focus: FocusHandle,
    pub(crate) threads_list: ThreadsList,
    /// The thread `]` and `[` last moved to or a thread of the list revealed.
    pub(crate) current_thread: Option<String>,
    /// The walk of the last navigation action, or the opening of the last file.
    pub(crate) nav: Task<()>,
    /// What `review: open in editor` reads; a test supplies its own.
    pub(crate) code_source: Option<std::rc::Rc<dyn crate::open_editor::CodeSource>>,
    pub(crate) description_open: bool,
    pub(crate) description_markdown: Option<Entity<Markdown>>,
    /// The last head move this tab saw, for the banner and the marks of the file list.
    head_moved: Option<HeadMoved>,
    /// The diff is to be built again, as soon as no editor is open.
    rebuild_pending: bool,
    /// The box of a diagram this tab follows, whose hunks `n` and `p` are limited to.
    pub(crate) node_chip: Option<NodeChip>,
    /// The hunk of the chip `n` and `p` step from.
    pub(crate) chip_at: usize,
    _gh_subscription: Subscription,
    _diff_subscription: Option<Subscription>,
    _focus_subscription: Option<Subscription>,
    _session_subscription: Subscription,
    _files_subscription: Subscription,
    _thread_subscription: Option<Subscription>,
}

impl EventEmitter<ReviewViewEvent> for ReviewView {}
impl EventEmitter<ReviewEvent> for ReviewView {}

impl Focusable for ReviewView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The notes file of the session's pull request: `notes.md` under the pull request's directory in
/// its task's directory, when the work store knows the task.
fn notes_file_of(session: &Entity<PrSession>, cx: &App) -> Option<PathBuf> {
    let session = session.read(cx);
    let work = bongos_work::WorkStore::global(cx)?;
    let tree = work.read(cx).snapshot()?;
    let task = tree.task_by_id(session.task_id())?;
    Some(crate::notes_file::notes_path(&task.dir.join(
        bongos_review_model::snapshot::artifact_dir(session.key()),
    )))
}

/// The directory of the task of the session, when the work store knows it.
fn task_dir_of(session: &Entity<PrSession>, cx: &App) -> Option<PathBuf> {
    let work = bongos_work::WorkStore::global(cx)?;
    let tree = work.read(cx).snapshot()?;
    Some(tree.task_by_id(session.read(cx).task_id())?.dir.clone())
}

impl ReviewView {
    /// A tab on `session`, its view state read from `state_store` (the settings' defaults on first
    /// use). `clock` ages the top bar.
    pub fn new(
        session: Entity<PrSession>,
        state_store: ViewStateStore,
        clock: Arc<dyn Clock>,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let notes_file = notes_file_of(&session, cx);
        Self::with_notes_file(session, state_store, clock, notes_file, cx)
    }

    /// Like [`Self::new`], with the notes of the file list read from `notes_file` once; a missing
    /// or unreadable file means no notes.
    pub fn with_notes_file(
        session: Entity<PrSession>,
        state_store: ViewStateStore,
        clock: Arc<dyn Clock>,
        notes_file: Option<PathBuf>,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let session_for_dir = session.clone();
        let task_id = session.read(cx).task_id().to_string();
        let mut state = state_store.load(&task_id, ReviewSettings::get_global(cx));
        state.open_pr = Some(session.read(cx).key().clone());
        let subscription = Self::subscribe_session(&session, cx);
        let files = cx.new(|cx| FileList::new(session.clone(), state_store.clone(), cx));
        let files_subscription = Self::subscribe_files(&files, cx);
        files.update(cx, |files, cx| files.restore_open_file(cx));
        if let Some(text) = notes_file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
        {
            files.update(cx, |files, cx| files.set_notes_text(&text, cx));
        }
        let gh_status = GhStatusModel::global(cx);
        let gh_subscription = cx.subscribe(&gh_status, |_, _, _: &GhStatusChanged, cx| cx.notify());
        let mut this = Self {
            task_id,
            session,
            state,
            state_store,
            files,
            diff: None,
            pending_file: None,
            caught_up: false,
            all_files: false,
            clock,
            notes_path: notes_file,
            notes: None,
            fs: None,
            task_dir: task_dir_of(&session_for_dir, cx),
            strip: StripState::default(),
            relocator: None,
            relocation: Task::ready(()),
            manifest_watch: Task::ready(()),
            focus_handle: cx.focus_handle(),
            threads_focus: cx.focus_handle(),
            threads_list: ThreadsList::default(),
            current_thread: None,
            nav: Task::ready(()),
            code_source: None,
            description_open: true,
            description_markdown: None,
            head_moved: None,
            rebuild_pending: false,
            node_chip: None,
            chip_at: 0,
            _gh_subscription: gh_subscription,
            _diff_subscription: None,
            _focus_subscription: None,
            _session_subscription: subscription,
            _files_subscription: files_subscription,
            _thread_subscription: None,
        };
        this.sync_description_markdown(cx);
        this.refresh_strip(cx);
        this.apply_diff_base(cx);
        let task_id = this.task_id.clone();
        ReviewSurface::register(&task_id, cx.weak_entity(), cx);
        this
    }

    fn subscribe_files(files: &Entity<FileList>, cx: &mut gpui::Context<Self>) -> Subscription {
        cx.subscribe(files, |this, _, event: &FileListEvent, cx| {
            if let FileListEvent::FileChosen(chosen) = event {
                this.current_thread = None;
                if is_outdated_only(&chosen.file) {
                    this.all_files = false;
                }
                this.pending_file = Some(chosen.file.clone());
                cx.emit(ReviewEvent::FileFocused(chosen.file.path.clone()));
                cx.notify();
            }
        })
    }

    fn subscribe_session(
        session: &Entity<PrSession>,
        cx: &mut gpui::Context<Self>,
    ) -> Subscription {
        cx.subscribe(session, |this, _, event: &PrSessionEvent, cx| {
            if *event == PrSessionEvent::Fetched {
                this.reconcile_posting(cx);
                return;
            }
            if let PrSessionEvent::HeadMoved(moved) = event {
                cx.emit(ReviewEvent::HeadMoved {
                    old: moved.old.clone(),
                    new: moved.new.clone(),
                });
                this.relocate_notes(moved.clone(), cx);
                this.mark_artifacts_stale(&moved.new, cx);
                this.note_head_moved(moved.clone(), cx);
            }
            // The pull request may only now have its data, which the catch-up needs.
            if this.diff.is_some() {
                this.catch_up_runs(cx);
            }
            this.sync_description_markdown(cx);
            let shown = this.visible_threads(cx).len();
            this.threads_list.clamp(shown);
            if let Some(diff) = this.diff.clone() {
                diff.update(cx, |diff, cx| diff.refresh_thread_blocks(cx));
            }
            cx.emit(ReviewViewEvent::Updated);
            cx.notify();
        })
    }

    /// Shows another pull request of the same task in this tab (a row of the stack list).
    pub fn switch_pr(&mut self, key: PrKey, cx: &mut gpui::Context<Self>) -> Result<()> {
        if &key == self.session.read(cx).key() {
            return Ok(());
        }
        let repository = self.session.read(cx).repository().cloned();
        let store = ReviewStore::global(cx);
        let task_id = self.task_id.clone();
        let session = store
            .update(cx, |store, cx| {
                store.session(&task_id, key.clone(), repository, cx)
            })
            .map_err(|error: StoreError| anyhow::anyhow!("{error}"))?;
        self._session_subscription = Self::subscribe_session(&session, cx);
        let notes_file = notes_file_of(&session, cx);
        let state_store = self.state_store.clone();
        let files = cx.new(|cx| FileList::new(session.clone(), state_store, cx));
        if let Some(text) = notes_file
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
        {
            files.update(cx, |files, cx| files.set_notes_text(&text, cx));
        }
        self._files_subscription = Self::subscribe_files(&files, cx);
        self.files = files;
        self.pending_file = None;
        self.head_moved = None;
        self.rebuild_pending = false;
        if let Some(diff) = &self.diff {
            diff.update(cx, |diff, cx| diff.set_session(session.clone(), cx));
        }
        self.session = session;
        self.notes_path = notes_file;
        self.notes = None;
        self.relocator = None;
        self.relocation = Task::ready(());
        self.start_notes(cx);
        self.state.open_pr = Some(key);
        // The strip is the new pull request's: its artifacts, and its notes chip.
        self.refresh_strip(cx);
        self.threads_list = ThreadsList::default();
        self.current_thread = None;
        self.sync_description_markdown(cx);
        // Sessions are cached per pull request, the base is per task: the cached one may differ.
        self.apply_diff_base(cx);
        cx.emit(ReviewViewEvent::LayoutChanged);
        cx.emit(ReviewViewEvent::Updated);
        cx.notify();
        Ok(())
    }

    /// The notes file of the pull request, once the tab has a file system.
    pub fn notes(&self) -> Option<&Entity<NotesFile>> {
        self.notes.as_ref()
    }

    /// Gives the tab the file system its notes file is read and written through. Makes the notes
    /// file of the pull request (when the task's directory is known), lets the file list count
    /// its notes as they change and shows them in the diff. Does nothing when it was done already.
    pub fn open_notes(&mut self, fs: Arc<dyn Fs>, cx: &mut gpui::Context<Self>) {
        if self.fs.is_none() {
            self.fs = Some(fs);
            self.watch_manifest(cx);
        }
        self.start_notes(cx);
    }

    /// Builds the strip again whenever the task's `artifacts.toml` changes (an artifact hidden or
    /// shown, a description written).
    fn watch_manifest(&mut self, cx: &mut gpui::Context<Self>) {
        use futures::StreamExt as _;
        let (Some(fs), Some(dir)) = (self.fs.clone(), self.task_dir.clone()) else {
            return;
        };
        self.manifest_watch = cx.spawn(async move |this, cx| {
            let (mut events, _watcher) = fs.watch(&dir, Duration::from_millis(200)).await;
            while let Some(batch) = events.next().await {
                let touches = batch.iter().any(|event| {
                    event.path.file_name() == Some(std::ffi::OsStr::new("artifacts.toml"))
                });
                if touches && this.update(cx, |this, cx| this.refresh_strip(cx)).is_err() {
                    return;
                }
            }
        });
    }

    fn start_notes(&mut self, cx: &mut gpui::Context<Self>) {
        let (Some(fs), Some(path)) = (self.fs.clone(), self.notes_path.clone()) else {
            return;
        };
        if self.notes.is_some() {
            return;
        }
        let key = self.session.read(cx).key().clone();
        let notes = cx.new(|cx| NotesFile::new(fs, path, key, cx));
        self.files
            .update(cx, |files, cx| files.attach_notes_file(notes.clone(), cx));
        if let Some(diff) = &self.diff {
            diff.update(cx, |diff, cx| diff.set_notes_file(notes.clone(), cx));
        }
        self.notes = Some(notes);
    }

    /// Replaces what reads the blobs for the notes after the head moved; a test supplies its own.
    pub fn set_relocator(&mut self, relocator: Arc<dyn Relocator>) {
        self.relocator = Some(relocator);
    }

    /// The head of the pull request moved: finds the notes of the changed files again in the new
    /// head (and merge base), moves them or marks them stale in one write, then removes the
    /// `prev-head` marker.
    fn relocate_notes(&mut self, moved: HeadMoved, cx: &mut gpui::Context<Self>) {
        let Some(notes) = self.notes.clone() else {
            return;
        };
        let (relocator, files) = {
            let session = self.session.read(cx);
            let relocator = self.relocator.clone().unwrap_or_else(|| {
                Arc::new(GitRelocator {
                    objects: session.objects().clone(),
                    key: session.key().clone(),
                    repository: session.repository().cloned(),
                })
            });
            let files = session
                .data()
                .map(|data| data.files.clone())
                .unwrap_or_default();
            (relocator, files)
        };
        self.relocation = cx.spawn(async move |_, cx| {
            let (sources, marker) = match relocator.prepare(moved.clone(), files).await {
                Ok(prepared) => prepared,
                Err(error) => {
                    log::warn!("could not read the files the notes move in: {error}");
                    return;
                }
            };
            let relocated =
                notes.update(cx, |notes, cx| notes.relocate(&moved, sources, marker, cx));
            if let Err(error) = relocated.await {
                log::warn!("could not move the notes to the new head: {error}");
            }
        });
    }

    /// After a refresh read GitHub: settles the notes left `posting` by an interrupted post
    /// against the threads just read, posted when their thread is there and draft otherwise, and
    /// says so when a note went back to draft.
    fn reconcile_posting(&mut self, cx: &mut gpui::Context<Self>) {
        let (Some(notes), Some(data)) = (self.notes.clone(), self.session.read(cx).data()) else {
            return;
        };
        let threads = data.threads.clone();
        let workspace = self
            .diff
            .as_ref()
            .map(|diff| diff.read(cx).workspace.clone());
        let reconciled = notes.update(cx, |notes, cx| notes.reconcile_posting(threads, cx));
        cx.spawn(async move |_, cx| match reconciled.await {
            Ok(reconciled) if reconciled.back_to_draft > 0 => {
                if let Some(workspace) = workspace {
                    workspace
                        .update(cx, |workspace, cx| {
                            show_toast(workspace, POSTING_INTERRUPTED.to_string(), cx)
                        })
                        .ok();
                }
            }
            Ok(_) => {}
            Err(error) => log::warn!("could not settle the notes being posted: {error}"),
        })
        .detach();
    }

    /// The clock of the tab: ages, and the time a note's post started.
    pub fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    /// `review: add note`.
    pub fn add_note(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        if let Some(diff) = self.diff.clone() {
            diff.update(cx, |diff, cx| diff.add_note(window, cx));
        }
    }

    /// `review: add pr note`.
    pub fn add_pr_note(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        if let Some(diff) = self.diff.clone() {
            diff.update(cx, |diff, cx| diff.add_pr_note(window, cx));
        }
    }

    /// `review: edit note`.
    pub fn edit_note(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        if let Some(diff) = self.diff.clone() {
            diff.update(cx, |diff, cx| diff.edit_note(window, cx));
        }
    }

    /// The thread the thread commands act on: the one last visited with `]` and `[` (or revealed
    /// from the threads list), else the thread nearest to the cursor.
    fn target_thread(&self, diff: &Entity<DiffSurface>, cx: &App) -> Option<String> {
        let current = self
            .current_thread
            .clone()
            .filter(|id| diff.read(cx).thread_plan(id).is_some());
        current.or_else(|| diff.read(cx).thread_near_cursor(cx))
    }

    /// `review: reply`: opens a reply editor under the thread the thread commands act on.
    pub fn reply(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        let Some(diff) = self.diff.clone() else {
            return;
        };
        let Some(thread_id) = self.target_thread(&diff, cx) else {
            return;
        };
        diff.update(cx, |diff, cx| diff.open_reply(&thread_id, window, cx));
    }

    /// `review: resolve thread` (`resolved` true) and `review: unresolve thread`: asks, then sets
    /// the state of the thread the thread commands act on.
    pub fn set_thread_resolved(
        &mut self,
        resolved: bool,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let Some(diff) = self.diff.clone() else {
            return;
        };
        let Some(thread_id) = self.target_thread(&diff, cx) else {
            return;
        };
        diff.update(cx, |diff, cx| {
            diff.set_thread_resolved(&thread_id, resolved, window, cx)
        });
    }

    /// `review: new thread`: opens an editor for a new thread at the cursor line or the selection.
    pub fn new_thread(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        if let Some(diff) = self.diff.clone() {
            diff.update(cx, |diff, cx| diff.open_new_thread(window, cx));
        }
    }

    /// The address `review: open in browser` opens: rebuilt from the pull request's key alone,
    /// never taken from fetched data.
    pub fn browser_url(&self, cx: &App) -> String {
        self.session.read(cx).key().url()
    }

    /// `review: open in browser`.
    pub fn open_in_browser(&self, cx: &mut gpui::Context<Self>) {
        let url = self.browser_url(cx);
        cx.open_url(&url);
    }

    /// `review: toggle description`: collapses or expands the description.
    pub fn toggle_description(&mut self, cx: &mut gpui::Context<Self>) {
        self.description_open = !self.description_open;
        cx.notify();
    }

    pub fn description_open(&self) -> bool {
        self.description_open
    }

    /// `review: show threads`: moves the focus to the threads list.
    pub fn show_threads(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        window.focus(&self.threads_focus, cx);
        cx.notify();
    }

    /// The tab for `key` in the task `task_id`, on the app's review store. Refused while
    /// `review.enabled` is false.
    pub fn open_for(
        task_id: &str,
        key: PrKey,
        repository: Option<PathBuf>,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        anyhow::ensure!(
            ReviewSettings::get_global(cx).enabled,
            "Review mode is off (review.enabled)"
        );
        let store = ReviewStore::global(cx);
        let session = store
            .update(cx, |store, cx| store.session(task_id, key, repository, cx))
            .map_err(|error: StoreError| anyhow::anyhow!("{error}"))?;
        Ok(cx.new(|cx| Self::new(session, ViewStateStore::global(), Arc::new(SystemClock), cx)))
    }

    /// Opens the tab for `key` in the active pane of `workspace`.
    pub fn open_in_workspace(
        workspace: &mut Workspace,
        task_id: &str,
        key: PrKey,
        repository: Option<PathBuf>,
        window: &mut Window,
        cx: &mut gpui::Context<Workspace>,
    ) -> Result<Entity<Self>> {
        let view = Self::open_for(task_id, key, repository, cx)?;
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
        Ok(view)
    }

    /// The tab saved as `row`.
    pub fn from_row(
        row: &ViewRow,
        repository: Option<PathBuf>,
        state_store: ViewStateStore,
        clock: Arc<dyn Clock>,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        anyhow::ensure!(
            ReviewSettings::get_global(cx).enabled,
            "Review mode is off (review.enabled)"
        );
        let key = row.key()?;
        let store = ReviewStore::global(cx);
        let session = store
            .update(cx, |store, cx| {
                store.session(&row.task_id, key, repository, cx)
            })
            .map_err(|error: StoreError| anyhow::anyhow!("{error}"))?;
        Ok(cx.new(|cx| Self::new(session, state_store, clock, cx)))
    }

    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub fn key(&self, cx: &App) -> PrKey {
        self.session.read(cx).key().clone()
    }

    /// The head commit of the pull request, once its data is loaded.
    pub fn head(&self, cx: &App) -> Option<String> {
        self.session
            .read(cx)
            .data()
            .map(|data| data.pr.head_oid.clone())
    }

    /// The diff of the open file, once the tab is in a workspace.
    pub fn diff(&self) -> Option<&Entity<DiffSurface>> {
        self.diff.as_ref()
    }

    /// The files column.
    pub fn file_list(&self) -> &Entity<FileList> {
        &self.files
    }

    /// The changed files of the pull request, in list order.
    pub fn files(&self, cx: &App) -> Vec<PrFileSummary> {
        self.pr_files(cx).iter().map(PrFileSummary::from).collect()
    }

    pub(crate) fn pr_files(&self, cx: &App) -> Vec<PrFile> {
        self.session
            .read(cx)
            .data()
            .map(|data| data.files.clone())
            .unwrap_or_default()
    }

    /// The hunks of `path`; empty until the file is loaded in the diff.
    pub fn hunks(&self, path: &str, cx: &App) -> Vec<HunkSummary> {
        self.diff
            .as_ref()
            .map(|diff| diff.read(cx).hunks(path))
            .unwrap_or_default()
    }

    /// The place of the cursor in the diff: its file, its line of the head, the right side and the
    /// hunk that holds the line, when one does. `None` before a file is shown. The hunk is the
    /// position in `hunks(file)`, which is the `index` of its summary. The side is always the right
    /// one: the cursor lives in the head editor, where a deleted line shows as a row with no head
    /// line of its own, so it reports the line of the head it sits at.
    pub fn place_at_cursor(&self, cx: &App) -> Option<RevealTarget> {
        let diff = self.diff.as_ref()?.read(cx);
        let (file, point) = diff.cursor(cx)?;
        let line = point.row + 1;
        let hunk = diff.hunks(&file).iter().position(|hunk| {
            hunk.new_range.start <= line && line < hunk.new_range.end.max(hunk.new_range.start + 1)
        });
        Some(RevealTarget {
            file,
            line: Some(line),
            side: Side::Right,
            hunk,
        })
    }

    /// Follows a box of a diagram (`Some`) or stops (`None`): the chip shows beside the banners,
    /// and `n` and `p` move among the box's hunks until `Esc` or `None` clears it.
    pub fn set_node_chip(&mut self, chip: Option<NodeChip>, cx: &mut gpui::Context<Self>) {
        self.node_chip = chip;
        self.chip_at = 0;
        cx.notify();
    }

    /// The box this tab follows.
    pub fn node_chip(&self) -> Option<&NodeChip> {
        self.node_chip.as_ref()
    }

    /// What the chip beside the banners says: `from diagram: <title>`.
    pub fn chip_label(&self) -> Option<String> {
        let chip = self.node_chip.as_ref()?;
        Some(format!("from diagram: {}", chip.title))
    }

    /// Shows `target` in the diff: loads its file if needed, scrolls, puts the cursor there and
    /// focuses the diff. When the file still has to load, the cursor moves when it is loaded.
    pub fn reveal(
        &mut self,
        target: RevealTarget,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> Result<(), RevealError> {
        let file = self
            .pr_files(cx)
            .into_iter()
            .find(|file| file.path == target.file)
            .ok_or_else(|| RevealError::NoSuchFile(target.file.clone()))?;
        let diff = self.diff.clone().ok_or(RevealError::NoDiff)?;
        let path = target.file.clone();
        diff.update(cx, |diff, cx| diff.reveal(file, target, window, cx))?;
        cx.emit(ReviewEvent::FileFocused(path));
        Ok(())
    }

    /// The file of a thread: a changed file, or a synthetic one when the thread's file left the
    /// diff (see [`is_outdated_only`]).
    fn thread_file(&self, path: &str, cx: &App) -> Option<PrFile> {
        let files = self.pr_files(cx);
        if let Some(file) = files.iter().find(|file| file.path == path) {
            return Some(file.clone());
        }
        let data = self.session.read(cx).data()?;
        outdated_only_files(&files, &data.threads)
            .into_iter()
            .find(|file| file.path == path)
    }

    /// Shows the thread `id` of `path` in the diff: selects its file, loads it when needed,
    /// scrolls to the thread's block and puts the cursor there. This is what `ThreadChosen` does.
    pub fn reveal_thread(
        &mut self,
        id: &str,
        path: &str,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        let (Some(file), Some(diff)) = (self.thread_file(path, cx), self.diff.clone()) else {
            return;
        };
        self.current_thread = Some(id.to_string());
        if is_outdated_only(&file) {
            self.all_files = false;
        }
        self.files
            .update(cx, |files, cx| files.select(&format!("f:{path}"), cx));
        diff.update(cx, |diff, cx| diff.reveal_thread(file, id, window, cx));
        cx.emit(ReviewEvent::FileFocused(path.to_string()));
        cx.notify();
    }

    /// `review: next thread` and `review: previous thread`: moves `delta` threads on (back when
    /// negative) from the thread last visited, else from the cursor, across files, and reveals it.
    /// From the last thread of a file the next one is the first of the next file, which loads.
    pub fn step_thread(&mut self, delta: isize, window: &mut Window, cx: &mut gpui::Context<Self>) {
        let Some(data) = self.session.read(cx).data() else {
            return;
        };
        let order = navigation_order(&data.threads);
        let current = self
            .current_thread
            .clone()
            .filter(|id| order.iter().any(|stop| stop.id == *id));
        let cursor = self.diff.as_ref().and_then(|diff| diff.read(cx).cursor(cx));
        let target = match (&current, &cursor) {
            (Some(id), _) => step(&order, At::Thread(id), delta),
            (None, Some((path, point))) => step(
                &order,
                At::Position {
                    path,
                    line: point.row + 1,
                },
                delta,
            ),
            (None, None) if delta > 0 => order.first(),
            (None, None) => order.last(),
        };
        if let Some(stop) = target.cloned() {
            self.reveal_thread(&stop.id, &stop.path, window, cx);
        }
    }

    /// Whether the diff shows every file.
    pub fn all_files(&self) -> bool {
        self.all_files
    }

    /// `review: toggle all files`: switches the diff between the chosen file and every file.
    pub fn toggle_all_files(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        self.all_files = !self.all_files;
        let Some(diff) = self.diff.clone() else {
            cx.notify();
            return;
        };
        let files = self.pr_files(cx);
        if self.all_files {
            let policy = CollapsePolicy::from_settings(ReviewSettings::get_global(cx));
            diff.update(cx, |diff, cx| diff.show_all(files, policy, window, cx));
        } else {
            let selected = self.files.read(cx).selected().map(str::to_string);
            let file = selected.and_then(|path| files.into_iter().find(|file| file.path == path));
            match file {
                Some(file) => diff.update(cx, |diff, cx| diff.open_file(file, window, cx)),
                None => {
                    let session = self.session.clone();
                    diff.update(cx, |diff, cx| diff.set_session(session, cx));
                }
            }
        }
        cx.notify();
    }

    /// `review: expand context`: shows more unchanged lines around the hunk under the cursor.
    pub fn expand_context(
        &mut self,
        count: u32,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if let Some(diff) = self.diff.clone() {
            diff.update(cx, |diff, cx| diff.expand_context(count, window, cx));
        }
    }

    pub fn layout(&self) -> ReviewLayout {
        self.state.layout
    }

    pub fn row(&self, cx: &App) -> ViewRow {
        ViewRow::new(&self.task_id, self.session.read(cx).key())
    }

    /// The top bar, or `None` before the pull request was fetched.
    pub fn top_bar(&self, cx: &App) -> Option<TopBar> {
        let data = self.session.read(cx).data()?;
        Some(TopBar::from_data(
            &data,
            self.state.trunk_diff,
            self.clock.now(),
        ))
    }

    /// `review: toggle layout`: moves the right column and saves the view state.
    pub fn toggle_layout(&mut self, cx: &mut gpui::Context<Self>) {
        self.state.layout = flipped(self.state.layout);
        // Read the state again: the files column keeps its own marks in the same file.
        let mut saved = self
            .state_store
            .load(&self.task_id, ReviewSettings::get_global(cx));
        saved.layout = self.state.layout;
        if let Err(error) = self.state_store.save(&self.task_id, &saved) {
            log::warn!(
                "could not save the review view state of {}: {error}",
                self.task_id
            );
        }
        cx.emit(ReviewViewEvent::LayoutChanged);
        cx.notify();
    }

    /// Whether the diff is against the trunk (the default branch) rather than the base.
    pub fn trunk_diff(&self) -> bool {
        self.state.trunk_diff
    }

    /// `review: diff against trunk`: swaps the diff base between the pull request's own base and
    /// the trunk, and saves the view state. Returns the new value.
    pub fn toggle_trunk_diff(&mut self, cx: &mut gpui::Context<Self>) -> bool {
        self.state.trunk_diff = !self.state.trunk_diff;
        // Read the state again: the files column keeps its own marks in the same file.
        let mut saved = self
            .state_store
            .load(&self.task_id, ReviewSettings::get_global(cx));
        saved.trunk_diff = self.state.trunk_diff;
        if let Err(error) = self.state_store.save(&self.task_id, &saved) {
            log::warn!(
                "could not save the review view state of {}: {error}",
                self.task_id
            );
        }
        self.apply_diff_base(cx);
        cx.emit(ReviewViewEvent::Updated);
        cx.notify();
        self.state.trunk_diff
    }

    /// Takes the file list and the diff against the base the view state names: the trunk or the
    /// pull request's own base. The files are listed again, and the diff is built again once no
    /// editor is open.
    pub fn apply_diff_base(&mut self, cx: &mut gpui::Context<Self>) {
        let base = if self.state.trunk_diff {
            DiffBase::Trunk
        } else {
            DiffBase::Own
        };
        let reload = self
            .session
            .update(cx, |session, cx| session.set_diff_base(base, cx));
        let Some(reload) = reload else {
            return;
        };
        // The new list arrives with the session's update; the diff is built again then.
        self.rebuild_pending = true;
        cx.spawn(async move |this, cx| {
            let refreshed = reload.await;
            this.update(cx, |_, cx| {
                if refreshed.message().is_some() {
                    log::warn!("could not list the files against the other base");
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// `review: refresh`: fetches the pull request again, or joins the refresh that is running.
    pub fn refresh(&mut self, cx: &mut gpui::Context<Self>) -> RefreshTask {
        let task = self.session.update(cx, |session, cx| session.refresh(cx));
        cx.notify();
        task
    }

    /// Starts refreshing the copy (see [`Self::focus_refresh`]) whenever the window gives the tab
    /// the focus.
    pub(crate) fn watch_focus(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        self._focus_subscription =
            Some(
                cx.on_focus_in(&self.focus_handle, window, |this, _window, cx| {
                    this.focus_refresh(cx);
                }),
            );
    }

    /// The tab gained the focus: refreshes when the copy is older than
    /// `review.refresh_after_seconds` by the clock of the session, and joins a refresh that runs.
    /// Gives `None` when the copy is recent enough.
    pub fn focus_refresh(&mut self, cx: &mut gpui::Context<Self>) -> Option<RefreshTask> {
        let settings = ReviewSettings::get_global(cx);
        if !settings.enabled {
            return None;
        }
        let max_age = Duration::from_secs(settings.refresh_after_seconds.into());
        let task = self
            .session
            .update(cx, |session, cx| session.refresh_if_older_than(max_age, cx));
        if task.is_some() {
            cx.notify();
        }
        task
    }

    /// The head moved: marks the changed files in the list and asks for the diff to be built
    /// again.
    fn note_head_moved(&mut self, moved: HeadMoved, cx: &mut gpui::Context<Self>) {
        // A second move before the diff is built again adds to the first: the banner keeps the
        // sha the tab last showed, and the marks of the earlier move stay.
        // Once the diff was built again the earlier move is shown and the new one replaces it.
        let moved = match self.head_moved.take() {
            Some(first) if self.rebuild_pending => {
                let mut changed_files = first.changed_files;
                changed_files.extend(moved.changed_files);
                changed_files.sort();
                changed_files.dedup();
                HeadMoved {
                    old: first.old,
                    new: moved.new,
                    changed_files,
                }
            }
            _ => moved,
        };
        let paths = moved.changed_files.clone();
        self.files
            .update(cx, |files, cx| files.set_changed(&paths, cx));
        self.head_moved = Some(moved);
        self.rebuild_pending = true;
    }

    /// The head move the banner talks about, if the tab saw one.
    pub fn head_moved(&self) -> Option<&HeadMoved> {
        self.head_moved.as_ref()
    }

    /// Whether the diff has to be built again but an editor is open.
    pub fn rebuild_waiting(&self, cx: &App) -> bool {
        self.rebuild_pending
            && self
                .diff
                .as_ref()
                .is_some_and(|diff| diff.read(cx).has_open_input())
    }

    /// The banners under the top bar.
    pub fn banners(&self, cx: &App) -> Vec<Banner> {
        let session = self.session.read(cx);
        banners(&BannerInputs {
            status: GhStatusModel::current(cx),
            problem: session.problem(),
            as_of: session.data().map(|data| data.fetched_at),
            head_moved: self.head_moved.as_ref(),
            rebuild_waiting: self.rebuild_waiting(cx),
        })
    }

    /// Builds the diff again at the new head or base, unless an editor is open: what is typed is
    /// never rebuilt under the cursor, the rebuild waits for the editor to close.
    fn rebuild_if_free(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) {
        if !self.rebuild_pending {
            return;
        }
        let Some(diff) = self.diff.clone() else {
            return;
        };
        if diff.read(cx).has_open_input() || self.session.read(cx).is_refreshing() {
            return;
        }
        self.rebuild_pending = false;
        let files = self.pr_files(cx);
        let open_path = diff.read(cx).path().map(str::to_string);
        let open_file = open_path
            .as_deref()
            .and_then(|path| files.iter().find(|file| file.path == path).cloned());
        let threads_only = match (&open_path, &open_file) {
            (Some(path), None) => self.thread_file(path, cx),
            _ => None,
        };
        let session = self.session.clone();
        let all_files = self.all_files;
        let policy = CollapsePolicy::from_settings(ReviewSettings::get_global(cx));
        window.defer(cx, move |window, cx| {
            diff.update(cx, |diff, cx| {
                if all_files {
                    diff.show_all(files, policy, window, cx);
                } else if let Some(file) = open_file {
                    diff.open_file(file, window, cx);
                } else if let Some(file) = threads_only {
                    // The open file left the list: its threads alone, not the stale diff.
                    diff.open_file(file, window, cx);
                } else if open_path.is_some() {
                    diff.set_session(session, cx);
                }
            });
        });
    }

    /// `review: toggle file tree`: switches the files column between the list and the tree.
    pub fn toggle_file_tree(&mut self, cx: &mut gpui::Context<Self>) {
        self.files.update(cx, |files, cx| files.toggle_tree(cx));
    }

    /// The text of `review: dump state`.
    pub fn dump(&self, cx: &App) -> String {
        let mut out = dump_state(
            self.session.read(cx).key(),
            self.top_bar(cx).as_ref(),
            self.state.layout,
        );
        if let Some(data) = self.session.read(cx).data() {
            out.push_str(&dump_description(&Description::from_data(
                &data.pr,
                &data.stack,
            )));
            out.push_str(&format!(
                "description: {}\n",
                if self.description_open {
                    "expanded"
                } else {
                    "collapsed"
                }
            ));
            out.push_str(&dump_threads(&data.threads, self.threads_list.filter));
        }
        out.push_str(&crate::strip::dump_artifacts(&self.strip));
        for banner in self.banners(cx) {
            out.push_str(&format!("banner: {}\n", banner.text));
        }
        if let Some(label) = self.chip_label() {
            out.push_str(&format!("node chip: {label}\n"));
        }
        out.push_str(&self.dump_files_and_notes(cx));
        out
    }

    /// The files column and the notes of the pull request, for [`Self::dump`].
    fn dump_files_and_notes(&self, cx: &App) -> String {
        let files = self.files.read(cx);
        let mut out = format!("files: {}\n", files.file_rows().count());
        for row in files.file_rows() {
            out.push_str(&format!(
                "file: {} +{} -{}{}{}\n",
                row.file.path,
                row.file.added,
                row.file.removed,
                if row.viewed { " viewed" } else { "" },
                if row.changed { " changed" } else { "" },
            ));
        }
        if let Some(selected) = files.selected() {
            out.push_str(&format!("selected file: {selected}\n"));
        }
        if let Some((path, point)) = self.diff.as_ref().and_then(|diff| diff.read(cx).cursor(cx)) {
            out.push_str(&format!("cursor: {path}:{}\n", point.row + 1));
        }
        if let Some(id) = &self.current_thread {
            out.push_str(&format!("current thread: {id}\n"));
        }
        let doc = self.notes.as_ref().map(|notes| notes.read(cx).doc());
        let notes = doc.as_ref().map(|doc| doc.notes()).unwrap_or_default();
        out.push_str(&format!("notes: {}\n", notes.len()));
        for note in notes {
            let place = match note.anchor() {
                bongos_review_model::NoteAnchor::Pr => "pr".to_string(),
                bongos_review_model::NoteAnchor::Line { path, line, .. } => {
                    format!("{path}:{line}")
                }
            };
            let state = note
                .state()
                .map_or("none".to_string(), |state| state.to_string());
            out.push_str(&format!(
                "note: {place} by: {} state: {state} | {}\n",
                note.author().name,
                note.heading()
            ));
        }
        out
    }

    /// Writes [`Self::dump`] to `<logs>/review-state.txt`. Only a debug build writes.
    pub fn write_dump(&self, cx: &App) -> Result<Option<PathBuf>> {
        if !cfg!(debug_assertions) {
            return Ok(None);
        }
        let path = paths::logs_dir().join("review-state.txt");
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, self.dump(cx))?;
        Ok(Some(path))
    }
}

/// The tone color of a checks badge.
fn tone_color(tone: ChecksTone, cx: &App) -> Hsla {
    match tone {
        ChecksTone::Success => cx.theme().status().success,
        ChecksTone::Error => cx.theme().status().error,
        ChecksTone::Muted => cx.theme().colors().text_muted,
    }
}

fn pill(text: String, color: Hsla) -> gpui::Div {
    div()
        .px(px(6.))
        .rounded(px(9.))
        .bg(color.opacity(0.16))
        .text_color(color)
        .text_xs()
        .child(text)
}

impl ReviewView {
    fn render_top_bar(&self, cx: &App) -> gpui::Div {
        let colors = cx.theme().colors();
        let bar = h_flex()
            .h(px(TOP_BAR_HEIGHT))
            .flex_none()
            .px_3()
            .gap_2()
            .items_center()
            .border_b_1()
            .border_color(colors.border_variant);
        let Some(top) = self.top_bar(cx) else {
            return bar.child(Label::new("Loading pull request").size(LabelSize::Small));
        };
        let state_color = match top.state {
            PrState::Open if top.is_draft => colors.text_muted,
            PrState::Open => cx.theme().status().info,
            PrState::Merged => cx.theme().status().success,
            PrState::Closed => cx.theme().status().error,
        };
        let mut bar = bar
            .child(
                div()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(colors.text_accent)
                    .child(format!("#{}", top.number)),
            )
            .child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(colors.text)
                    .child(top.title.clone()),
            )
            .child(pill(top.state_word().to_string(), state_color))
            .child(
                div()
                    .text_color(colors.text_muted)
                    .child(top.base_label.clone()),
            );
        if let Some(parent) = &top.stacked_on {
            bar = bar.child(
                h_flex()
                    .gap_1()
                    .child(div().text_color(colors.text_muted).child("stacked on"))
                    .child(
                        div()
                            .text_color(colors.text_accent)
                            .child(format!("#{}", parent.number())),
                    ),
            );
        }
        bar.child(
            h_flex()
                .gap_1()
                .child(div().text_color(colors.text_muted).child("head"))
                .child(
                    div()
                        .text_color(colors.text_muted)
                        .child(top.head_sha.clone()),
                ),
        )
        .child(div().flex_1())
        .child(pill(top.checks.text(), tone_color(top.checks.tone(), cx)))
        .child(
            div()
                .text_color(colors.text_muted)
                .child(format!("updated {}", top.age)),
        )
    }

    /// The banners of the CLI, of a refresh that gave no new copy and of a head that moved.
    fn render_banners(&self, cx: &App) -> Vec<gpui::Div> {
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        self.banners(cx)
            .into_iter()
            .map(|banner| {
                let color = match banner.kind {
                    BannerKind::Cli | BannerKind::Failed => status.error,
                    BannerKind::Offline | BannerKind::HeadMoved => status.warning,
                };
                h_flex()
                    .flex_none()
                    .px_3()
                    .py_1()
                    .border_b_1()
                    .border_color(colors.border_variant)
                    .bg(color.opacity(0.12))
                    .text_color(color)
                    .text_xs()
                    .child(banner.text)
            })
            .collect()
    }

    /// The chip of the box of a diagram this tab follows.
    fn render_chip(&self, cx: &App) -> Option<gpui::Div> {
        let label = self.chip_label()?;
        let colors = cx.theme().colors();
        Some(
            h_flex()
                .flex_none()
                .px_3()
                .py_1()
                .border_b_1()
                .border_color(colors.border_variant)
                .text_color(colors.text_accent)
                .text_xs()
                .child(label),
        )
    }

    /// The files column.
    fn files_slot(&self, cx: &App) -> gpui::Div {
        div()
            .w(px(LEFT_COLUMN_WIDTH))
            .h_full()
            .flex_none()
            .border_r_1()
            .border_color(cx.theme().colors().border_variant)
            .child(self.files.clone())
    }

    /// The diff of the open file.
    fn diff_slot(&self, cx: &App) -> gpui::Div {
        let slot = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(cx.theme().colors().editor_background);
        match &self.diff {
            Some(diff) => slot.child(diff.clone()),
            None => slot,
        }
    }

    /// The right region: the description and the threads list.
    fn details_slot(&self, cx: &App) -> gpui::Div {
        let colors = cx.theme().colors();
        let slot = div()
            .flex_none()
            .bg(colors.panel_background)
            .border_color(colors.border_variant);
        match self.state.layout {
            ReviewLayout::Right => slot.w(px(RIGHT_COLUMN_WIDTH)).h_full().border_l_1(),
            ReviewLayout::Bottom => slot.w_full().h(px(RIGHT_COLUMN_WIDTH)).border_t_1(),
        }
    }
}

impl Render for ReviewView {
    fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        self.rebuild_if_free(window, cx);
        if let Some(diff) = self.diff.clone()
            && let Some(file) = self.pending_file.take()
        {
            let all_files = self.all_files;
            window.defer(cx, move |window, cx| {
                diff.update(cx, |diff, cx| {
                    if all_files {
                        let target = RevealTarget {
                            file: file.path.clone(),
                            line: None,
                            side: Side::Right,
                            hunk: None,
                        };
                        if let Err(error) = diff.reveal(file, target, window, cx) {
                            log::warn!("could not reveal the file: {error}");
                        }
                    } else {
                        diff.open_file(file, window, cx);
                    }
                });
            });
        }
        let colors = cx.theme().colors().clone();
        let border = colors.border_variant;
        let details = v_flex()
            .id("review-details")
            .size_full()
            .overflow_y_scroll()
            .child(self.render_description(window, cx))
            .child(div().border_t_1().border_color(border))
            .child(self.render_threads(window, cx));
        let details = self.details_slot(cx).child(details);
        let body = match self.state.layout {
            ReviewLayout::Right => h_flex()
                .size_full()
                .child(self.files_slot(cx))
                .child(self.diff_slot(cx))
                .child(details),
            ReviewLayout::Bottom => h_flex().size_full().child(self.files_slot(cx)).child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.diff_slot(cx))
                    .child(details),
            ),
        };
        v_flex()
            .key_context("ReviewView")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(colors.editor_background)
            .text_color(colors.text)
            .child(self.render_top_bar(cx))
            .children(self.render_banners(cx))
            .children(self.render_chip(cx))
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" && this.node_chip.is_some() {
                    this.set_node_chip(None, cx);
                    cx.stop_propagation();
                }
            }))
            .children(self.render_strip(cx))
            .child(div().flex_1().min_h_0().child(body))
    }
}

impl Item for ReviewView {
    type Event = ReviewViewEvent;

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("review-mode"))
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            ReviewViewEvent::LayoutChanged | ReviewViewEvent::ThreadChosen { .. } => {}
            ReviewViewEvent::Updated => f(ItemEvent::UpdateTab),
        }
    }

    fn tab_content_text(&self, _detail: usize, cx: &App) -> gpui::SharedString {
        format!("Review #{}", self.session.read(cx).key().number()).into()
    }

    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) {
        if self.diff.is_some() {
            return;
        }
        let this_view = cx.entity();
        self.watch_focus(window, cx);
        self._thread_subscription = Some(cx.subscribe_in(
            &this_view,
            window,
            |this, _, event: &ReviewViewEvent, window, cx| {
                if let ReviewViewEvent::ThreadChosen { id, path, .. } = event {
                    this.reveal_thread(id, path, window, cx);
                }
            },
        ));
        let session = self.session.clone();
        let project = workspace.project().clone();
        let fs = project.read(cx).fs().clone();
        let workspace = workspace.weak_handle();
        let this = cx.weak_entity();
        self.open_notes(fs, cx);
        // The workspace is being updated now; the diff needs its handle, so it is made after.
        window.defer(cx, move |window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let diff = cx.new(|cx| DiffSurface::new(session, project, workspace, window, cx));
            this.update(cx, |this, cx| {
                if let Some(notes) = this.notes.clone() {
                    diff.update(cx, |diff, cx| diff.set_notes_file(notes, cx));
                }
                // An editor that closes lets a waiting rebuild go on.
                this._diff_subscription = Some(cx.subscribe(&diff, |_, _, _: &DiffEvent, cx| {
                    cx.notify();
                }));
                this.diff = Some(diff);
                // Runs that ended while no tab was open have their outputs recorded now.
                this.catch_up_runs(cx);
                cx.emit(ReviewEvent::Opened);
                cx.notify();
            })
            .ok();
        });
    }
}

impl SerializableItem for ReviewView {
    fn serialized_item_kind() -> &'static str {
        "ReviewView"
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let db = persistence::ReviewViewDb::global(cx);
        workspace::delete_unloaded_items(alive_items, workspace_id, "review_views", &db, cx)
    }

    fn deserialize(
        _project: Entity<Project>,
        _workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let db = persistence::ReviewViewDb::global(cx);
        window.spawn(cx, async move |cx| {
            let (task_id, pr) = db
                .get_view(item_id, workspace_id)?
                .context("no saved Review tab")?;
            let row = ViewRow { task_id, pr };
            cx.update(|_, cx| {
                Self::from_row(
                    &row,
                    None,
                    ViewStateStore::global(),
                    Arc::new(SystemClock),
                    cx,
                )
            })?
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _closing: bool,
        _window: &mut Window,
        cx: &mut gpui::Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let row = self.row(cx);
        let db = persistence::ReviewViewDb::global(cx);
        Some(cx.background_spawn(async move {
            db.save_view(item_id, workspace_id, row.task_id, row.pr)
                .await
        }))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        matches!(event, ReviewViewEvent::LayoutChanged)
    }
}

mod persistence {
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };
    use workspace::{ItemId, WorkspaceDb, WorkspaceId};

    pub struct ReviewViewDb(ThreadSafeConnection);

    impl Domain for ReviewViewDb {
        const NAME: &str = stringify!(ReviewViewDb);

        const MIGRATIONS: &[&str] = &[sql!(
            CREATE TABLE review_views (
                workspace_id INTEGER,
                item_id INTEGER,
                task_id TEXT NOT NULL,
                pr TEXT NOT NULL,

                PRIMARY KEY(workspace_id, item_id),
                FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                ON DELETE CASCADE
            ) STRICT;
        )];
    }

    db::static_connection!(ReviewViewDb, [WorkspaceDb]);

    impl ReviewViewDb {
        query! {
            pub async fn save_view(
                item_id: ItemId,
                workspace_id: WorkspaceId,
                task_id: String,
                pr: String
            ) -> Result<()> {
                INSERT OR REPLACE INTO review_views(item_id, workspace_id, task_id, pr)
                VALUES (?, ?, ?, ?)
            }
        }

        query! {
            pub fn get_view(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<(String, String)>> {
                SELECT task_id, pr
                FROM review_views
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}
