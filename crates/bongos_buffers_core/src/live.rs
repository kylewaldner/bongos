//! The live buffer registry: every buffer the app keeps alive, whether a pane shows it or not.
//!
//! A buffer is an entry with a [`BufferKind`] (the model side, shared by all its views) and at
//! most one strong view per OS window. Closing a tab only hides a listed buffer: the pane drops
//! its handle and the registry keeps the view, so showing the buffer again in that window brings
//! back the same view with its point. Closing an OS window drops that window's views, never the
//! entry; a buffer with unsaved changes left with no view gets a hidden one in an open window.
//! Only [`remove`] drops an entry.
//!
//! The registry is a gpui global holding an `Entity<LiveBuffers>`. Its functions take `&mut App`
//! and update panes and workspaces, so callers must not hold a lease on the workspace or panes
//! passed in.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use anyhow::Result;
use bongos_buffers_model::{
    Activity, BufferId, KillCheck, Location, ModeName, RestoreRecord, ShowRule,
};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, EntityId, EventEmitter, Global,
    SharedString, Subscription, Task, WeakEntity, Window, WindowId,
};
use project::{Project, ProjectPath};
use workspace::{
    Pane, Toast, Workspace,
    item::{ItemHandle, WeakItemHandle},
    notifications::NotificationId,
    pane,
};

/// What the echo area says when `show` gets an id the registry does not know.
pub const NO_SUCH_BUFFER: &str = "No such buffer";
/// What the echo area says when a kill is asked for and no kill handler is installed.
pub const CANNOT_KILL_HERE: &str = "Cannot kill here";

/// What the echo area says when a buffer's kind cannot make a view in the asked for window.
pub fn cannot_show_message(name: &str) -> String {
    format!("Cannot show {name} here")
}

/// The model side of one kind of buffer, shared by every view of a buffer.
pub trait BufferKind {
    /// A short label for the kind, such as `file` or `terminal`, shown in the buffer list's
    /// kind column.
    fn kind_name(&self) -> &'static str;
    /// The buffer's name.
    fn name(&self, cx: &App) -> SharedString;
    /// The buffer's major mode.
    fn major_mode(&self, cx: &App) -> ModeName;
    /// How the buffer is shown in a second pane: with a second view, or by moving its one view.
    fn show_rule(&self) -> ShowRule;
    /// Makes a new view of the buffer for `workspace`, or `None` when the kind cannot show the
    /// buffer there.
    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>>;
    /// What killing the buffer would lose. `KillCheck::Modified` marks the buffer dirty in the
    /// list.
    fn kill_check(&self, _cx: &App) -> KillCheck {
        KillCheck::Clean
    }
    /// Kills the buffer's model: stops its process, releases its file.
    fn kill(&self, _window: &mut Window, _cx: &mut App) -> Task<Result<()>> {
        Task::ready(Ok(()))
    }
    /// Whether a process runs in the buffer.
    fn has_live_process(&self, _cx: &App) -> bool {
        false
    }
    /// What a session saves to restore the buffer, or `None` when it is not restored.
    fn restore_record(&self, _cx: &App) -> Option<RestoreRecord> {
        None
    }
    /// The project path of the file the buffer holds, or `None` when it holds no file.
    fn project_path(&self, _cx: &App) -> Option<ProjectPath> {
        None
    }
    /// Where the buffer lives.
    fn location(&self, _cx: &App) -> Location {
        Location::None
    }
    /// What the process in the buffer is doing.
    fn activity(&self, _cx: &App) -> Activity {
        Activity::None
    }
    /// Follows the facts a row shows (name, dirty flag, location, activity): the kind calls
    /// `changed` whenever one of them changes. The registry keeps the returned subscription for
    /// as long as the buffer lives.
    fn watch(&self, _changed: Rc<dyn Fn(&mut App)>, _cx: &mut App) -> Option<Subscription> {
        None
    }
    /// Loads the buffer's model again when it was released, before a view of it is made.
    /// Returns the loading task, or `None` when the model is loaded already.
    fn prepare_show(&self, _cx: &mut App) -> Option<Task<Result<()>>> {
        None
    }
}

type ReportName = Box<dyn Fn(&App) -> SharedString>;
type ReportView =
    Box<dyn Fn(&Entity<Workspace>, &mut Window, &mut App) -> Option<Box<dyn ItemHandle>>>;
type ReportKill = Box<dyn Fn(&mut Window, &mut App) -> Task<Result<()>>>;

/// A read-only report buffer: a name, a major mode and a view, clean, processless and not
/// restored. A report whose kill drops a model entry sets it with [`ReportKind::on_kill`].
pub struct ReportKind {
    kind_name: &'static str,
    name: ReportName,
    mode: ModeName,
    view: ReportView,
    rule: ShowRule,
    on_kill: Option<ReportKill>,
}

impl ReportKind {
    /// A report shown with `ShowRule::Twice`.
    pub fn new(
        kind_name: &'static str,
        name: impl Fn(&App) -> SharedString + 'static,
        mode: ModeName,
        view: impl Fn(&Entity<Workspace>, &mut Window, &mut App) -> Option<Box<dyn ItemHandle>>
        + 'static,
    ) -> Self {
        Self {
            kind_name,
            name: Box::new(name),
            mode,
            view: Box::new(view),
            rule: ShowRule::Twice,
            on_kill: None,
        }
    }

    /// Shows the report with `rule` instead of the default.
    pub fn show_rule(mut self, rule: ShowRule) -> Self {
        self.rule = rule;
        self
    }

    /// Runs `kill` when the buffer is killed.
    pub fn on_kill(
        mut self,
        kill: impl Fn(&mut Window, &mut App) -> Task<Result<()>> + 'static,
    ) -> Self {
        self.on_kill = Some(Box::new(kill));
        self
    }
}

impl BufferKind for ReportKind {
    fn kind_name(&self) -> &'static str {
        self.kind_name
    }

    fn name(&self, cx: &App) -> SharedString {
        (self.name)(cx)
    }

    fn major_mode(&self, _cx: &App) -> ModeName {
        self.mode.clone()
    }

    fn show_rule(&self) -> ShowRule {
        self.rule
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        (self.view)(workspace, window, cx)
    }

    fn kill(&self, window: &mut Window, cx: &mut App) -> Task<Result<()>> {
        match &self.on_kill {
            Some(on_kill) => on_kill(window, cx),
            None => Task::ready(Ok(())),
        }
    }
}

/// The strong view the registry keeps of a buffer in one OS window.
pub struct HeldView {
    /// The OS window the view belongs to.
    pub window: AnyWindowHandle,
    /// The workspace of that window the view was shown in.
    pub workspace: WeakEntity<Workspace>,
    /// The pane that shows the view, or `None` while it is hidden.
    pub pane: Option<WeakEntity<Pane>>,
    /// The view.
    pub item: Box<dyn ItemHandle>,
}

/// A view replaced as its window's held view (a second view of a `Twice` buffer). Only its pane
/// keeps it alive.
struct OlderView {
    window: AnyWindowHandle,
    item: Box<dyn WeakItemHandle>,
}

struct Entry {
    kind: Rc<dyn BufferKind>,
    views: Vec<HeldView>,
    older_views: Vec<OlderView>,
    recency: u64,
    project: Option<WeakEntity<Project>>,
    visited: Instant,
    _watch: Option<Subscription>,
}

impl Entry {
    fn held_in(&self, window: WindowId) -> Option<&HeldView> {
        self.views
            .iter()
            .find(|view| view.window.window_id() == window)
    }

    fn holds_item(&self, item_id: EntityId) -> bool {
        self.views.iter().any(|view| view.item.item_id() == item_id)
            || self
                .older_views
                .iter()
                .any(|view| view.item.id() == item_id)
    }
}

/// The project a buffer belongs to, as a row shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectLabel {
    /// The name of the project's first visible worktree.
    pub name: SharedString,
    /// That worktree's root.
    pub root: Arc<Path>,
}

/// One row of the buffer list.
#[derive(Clone, Debug, PartialEq)]
pub struct BufferRow {
    pub id: BufferId,
    pub name: SharedString,
    pub mode: ModeName,
    /// The kind's [`BufferKind::kind_name`].
    pub kind: &'static str,
    /// Whether the buffer has unsaved changes.
    pub dirty: bool,
    /// Whether a process runs in the buffer.
    pub live: bool,
    /// The OS windows where a pane shows the buffer; empty while it is hidden everywhere.
    pub shown_in: Vec<AnyWindowHandle>,
    /// Where the buffer lives.
    pub location: Location,
    /// What the process in the buffer is doing.
    pub activity: Activity,
    /// The project the buffer belongs to, or `None` when it has none.
    pub project: Option<ProjectLabel>,
    /// When the buffer was last made the most recent.
    pub visited: Instant,
}

/// A change to the registry, emitted once the entry is consistent, once per change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveBuffersEvent {
    Added(BufferId),
    Removed(BufferId),
    Changed(BufferId),
    /// A fact a row shows changed (name, dirty flag, location, activity). Never a switch of
    /// buffers.
    Updated(BufferId),
}

type KillHandler =
    Rc<dyn Fn(Vec<BufferId>, &Entity<Workspace>, &mut Window, &mut App) -> Task<Result<()>>>;
type CreateHandler =
    Rc<dyn Fn(&str, &Entity<Pane>, &mut Workspace, &mut Window, &mut Context<Workspace>)>;
type EmptyWindowFallback = Rc<dyn Fn(&Entity<Workspace>, &mut Window, &mut App)>;

/// A pane the registry follows the events of.
struct WatchedPane {
    pane: WeakEntity<Pane>,
    /// The pane's active item as the registry last accounted for it. An activation that leaves
    /// it unchanged, such as the one a registry operation caused, is not a change of recency.
    active: Option<EntityId>,
    _subscription: Subscription,
}

/// A show asked for while its buffer was being killed, run once the kill has ended.
struct PendingShow {
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    pane: WeakEntity<Pane>,
}

/// The registry's state. Reach it with [`LiveBuffers::global`].
pub struct LiveBuffers {
    entries: HashMap<BufferId, Entry>,
    next_id: u64,
    counter: u64,
    panes: HashMap<EntityId, WatchedPane>,
    kill_handler: Option<KillHandler>,
    create_handler: Option<CreateHandler>,
    empty_window_fallback: Option<EmptyWindowFallback>,
    /// The buffers a kill is under way for, with the shows that wait for its result.
    killing: HashMap<BufferId, Vec<PendingShow>>,
    /// The number of show requests made of each pane, so a show that waited on a load runs only
    /// when no later show for its pane came first.
    show_requests: HashMap<EntityId, u64>,
    /// How many shows moved a `Moves` buffer out of another OS window.
    #[cfg(test)]
    cross_window_moves: usize,
}

impl EventEmitter<LiveBuffersEvent> for LiveBuffers {}

struct GlobalLiveBuffers(Entity<LiveBuffers>);

impl Global for GlobalLiveBuffers {}

impl LiveBuffers {
    /// The registry, when [`init`] ran.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalLiveBuffers>()
            .map(|global| global.0.clone())
    }

    fn touch(&mut self, id: BufferId) {
        self.counter += 1;
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.recency = self.counter;
            entry.visited = Instant::now();
        }
    }

    fn id_for_item_id(&self, item_id: EntityId) -> Option<BufferId> {
        self.entries
            .iter()
            .find(|(_, entry)| entry.holds_item(item_id))
            .map(|(id, _)| *id)
    }

    /// The project the buffer belongs to, when it has one.
    pub fn project(&self, id: BufferId) -> Option<WeakEntity<Project>> {
        self.entries.get(&id)?.project.clone()
    }

    /// The buffer's kind.
    pub fn kind(&self, id: BufferId) -> Option<Rc<dyn BufferKind>> {
        self.entries.get(&id).map(|entry| entry.kind.clone())
    }

    /// How many shows moved a `Moves` buffer out of another OS window.
    #[cfg(test)]
    pub(crate) fn cross_window_moves(&self) -> usize {
        self.cross_window_moves
    }

    /// The strong views kept of the buffer, one per OS window.
    pub fn held_views(&self, id: BufferId) -> &[HeldView] {
        self.entries
            .get(&id)
            .map(|entry| entry.views.as_slice())
            .unwrap_or(&[])
    }

    /// Makes `item` the window's held view of `id`, shown in `pane`. A held view it replaces is
    /// kept weakly, alive only while its pane holds it.
    fn set_held(
        &mut self,
        id: BufferId,
        window: AnyWindowHandle,
        workspace: WeakEntity<Workspace>,
        pane: Option<WeakEntity<Pane>>,
        item: Box<dyn ItemHandle>,
    ) {
        let Some(entry) = self.entries.get_mut(&id) else {
            return;
        };
        let window_id = window.window_id();
        // An older view made the held view again is no longer tracked as older.
        entry
            .older_views
            .retain(|older| older.item.id() != item.item_id());
        if let Some(view) = entry
            .views
            .iter_mut()
            .find(|view| view.window.window_id() == window_id)
        {
            if view.item.item_id() != item.item_id() {
                entry.older_views.push(OlderView {
                    window,
                    item: view.item.downgrade_item(),
                });
                view.item = item;
            }
            view.workspace = workspace;
            view.pane = pane;
        } else {
            entry.views.push(HeldView {
                window,
                workspace,
                pane,
                item,
            });
        }
        entry
            .older_views
            .retain(|older| older.item.upgrade().is_some());
    }
}

/// Brings a buffer back at the start from its [`RestoreRecord`], hidden, in the given workspace.
/// Resolves with the new buffer's id, or `None` when the record has nothing to bring back.
pub type KindRestorer = Rc<
    dyn Fn(
        RestoreRecord,
        &Entity<Workspace>,
        &mut Window,
        &mut App,
    ) -> Task<Result<Option<BufferId>>>,
>;

/// The restorers of kinds whose crates sit above the restore, by kind name.
#[derive(Default)]
struct KindRestorers(HashMap<&'static str, KindRestorer>);

impl Global for KindRestorers {}

/// Registers how buffers of kind `kind_name` ([`BufferKind::kind_name`]) come back at the next
/// start. Replaces a restorer registered before for that kind.
pub fn register_restorer(
    kind_name: &'static str,
    restorer: impl Fn(
        RestoreRecord,
        &Entity<Workspace>,
        &mut Window,
        &mut App,
    ) -> Task<Result<Option<BufferId>>>
    + 'static,
    cx: &mut App,
) {
    cx.default_global::<KindRestorers>()
        .0
        .insert(kind_name, Rc::new(restorer));
}

/// The restorer registered for kind `kind_name`.
pub fn restorer(kind_name: &str, cx: &App) -> Option<KindRestorer> {
    cx.try_global::<KindRestorers>()?.0.get(kind_name).cloned()
}

/// Installs the registry, the hidden dirty items hook and the hide hook, and follows window
/// closes.
///
/// The hide hook answers true for any view the registry tracks, including the weakly tracked
/// older views of a `Twice` buffer, so closing one of them only drops it with no save prompt.
/// Kinds must therefore keep all unsaved state in the model, never in a view.
pub fn init(cx: &mut App) {
    let registry = cx.new(|_| LiveBuffers {
        entries: HashMap::new(),
        next_id: 0,
        counter: 0,
        panes: HashMap::new(),
        kill_handler: None,
        create_handler: None,
        empty_window_fallback: None,
        killing: HashMap::new(),
        show_requests: HashMap::new(),
        #[cfg(test)]
        cross_window_moves: 0,
    });
    cx.set_global(GlobalLiveBuffers(registry));
    cx.on_window_closed(|cx, window_id| window_closed(window_id, cx))
        .detach();
    crate::quit::install(cx);
    workspace::buffers::set_hide_hook(|item, cx| id_for_item(item, cx).is_some(), cx);
}

/// Every buffer with unsaved changes that no pane of any window shows, most recent first, each
/// once, as one of the views the registry keeps of it.
///
/// Reads only the registry and the panes it watches, never a workspace, so a workspace may call
/// it while it is being updated.
pub fn hidden_dirty_views(cx: &App) -> Vec<Box<dyn ItemHandle>> {
    let Some(registry) = LiveBuffers::global(cx) else {
        return Vec::new();
    };
    let this = registry.read(cx);
    let shown_items: Vec<EntityId> = this
        .panes
        .values()
        .filter_map(|watched| watched.pane.upgrade())
        .flat_map(|pane| {
            pane.read(cx)
                .items()
                .map(|item| item.item_id())
                .collect::<Vec<_>>()
        })
        .collect();
    let mut entries: Vec<&Entry> = this.entries.values().collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.recency));
    let open_windows: Vec<WindowId> = cx.windows().iter().map(|w| w.window_id()).collect();
    entries
        .into_iter()
        .filter(|entry| entry.kind.kill_check(cx) == KillCheck::Modified)
        .filter(|entry| !shown_items.iter().any(|item| entry.holds_item(*item)))
        .filter_map(|entry| {
            entry
                .views
                .iter()
                .find(|view| open_windows.contains(&view.window.window_id()))
                .or_else(|| entry.views.first())
                .map(|view| view.item.boxed_clone())
        })
        .collect()
}

/// The names of the buffers with unsaved changes that have no view at all, most recent first:
/// a window close left them with none and their kind made none in any open window, so no prompt
/// can save them.
pub fn unviewable_dirty_names(cx: &App) -> Vec<SharedString> {
    let Some(registry) = LiveBuffers::global(cx) else {
        return Vec::new();
    };
    let this = registry.read(cx);
    let mut entries: Vec<&Entry> = this
        .entries
        .values()
        .filter(|entry| entry.views.is_empty() && entry.older_views.is_empty())
        .filter(|entry| entry.kind.kill_check(cx) == KillCheck::Modified)
        .collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.recency));
    entries
        .into_iter()
        .map(|entry| entry.kind.name(cx))
        .collect()
}

/// Subscribes to registry changes.
pub fn subscribe(
    cx: &mut App,
    mut on_event: impl FnMut(&LiveBuffersEvent, &mut App) + 'static,
) -> Option<Subscription> {
    let registry = LiveBuffers::global(cx)?;
    Some(cx.subscribe(&registry, move |_, event, cx| on_event(event, cx)))
}

/// Adds a buffer and returns its id. It is the most recent buffer and has no view yet.
pub fn register(
    kind: Rc<dyn BufferKind>,
    project: Option<WeakEntity<Project>>,
    cx: &mut App,
) -> Option<BufferId> {
    let registry = LiveBuffers::global(cx)?;
    let watched = kind.clone();
    let id = registry.update(cx, |this, cx| {
        this.next_id += 1;
        let id = BufferId::new(this.next_id);
        this.entries.insert(
            id,
            Entry {
                kind,
                views: Vec::new(),
                older_views: Vec::new(),
                recency: 0,
                project,
                visited: Instant::now(),
                _watch: None,
            },
        );
        this.touch(id);
        cx.emit(LiveBuffersEvent::Added(id));
        id
    });
    // The kind's callback runs outside any registry update, so it may emit at once.
    let weak = registry.downgrade();
    let changed: Rc<dyn Fn(&mut App)> = Rc::new(move |cx| {
        if let Some(registry) = weak.upgrade() {
            registry.update(cx, |_, cx| cx.emit(LiveBuffersEvent::Updated(id)));
        }
    });
    if let Some(subscription) = watched.watch(changed, cx) {
        registry.update(cx, |this, _| {
            if let Some(entry) = this.entries.get_mut(&id) {
                entry._watch = Some(subscription);
            }
        });
    }
    Some(id)
}

/// Makes an existing view, already shown in `pane`, the window's held view of `id`. Returns
/// false when the id is unknown.
pub fn adopt_view(
    id: BufferId,
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    item: Box<dyn ItemHandle>,
    window: &Window,
    cx: &mut App,
) -> bool {
    let Some(registry) = LiveBuffers::global(cx) else {
        return false;
    };
    if !registry.read(cx).entries.contains_key(&id) {
        return false;
    }
    watch_pane(&registry, pane, cx);
    let window_handle = window.window_handle();
    let workspace = workspace.downgrade();
    let pane = pane.downgrade();
    registry.update(cx, |this, cx| {
        this.set_held(id, window_handle, workspace, Some(pane), item);
        cx.emit(LiveBuffersEvent::Changed(id));
    });
    true
}

/// Drops a buffer and its held views. The caller closes the views panes still show.
pub fn remove(id: BufferId, cx: &mut App) -> bool {
    let Some(registry) = LiveBuffers::global(cx) else {
        return false;
    };
    let removed = registry.update(cx, |this, cx| {
        let removed = this.entries.remove(&id);
        if removed.is_some() {
            cx.emit(LiveBuffersEvent::Removed(id));
        }
        removed
    });
    // The entry's views are dropped here, after the registry update.
    removed.is_some()
}

/// The buffer a view belongs to.
pub fn id_for_item(item: &dyn ItemHandle, cx: &App) -> Option<BufferId> {
    LiveBuffers::global(cx)?
        .read(cx)
        .id_for_item_id(item.item_id())
}

/// The project paths of the files the registry's buffers hold, shown and hidden.
pub fn file_paths(cx: &App) -> HashSet<ProjectPath> {
    let Some(registry) = LiveBuffers::global(cx) else {
        return HashSet::default();
    };
    registry
        .read(cx)
        .entries
        .values()
        .filter_map(|entry| entry.kind.project_path(cx))
        .collect()
}

/// The ids of every buffer, shown and hidden, most recent first. Unlike [`list`] it reads no
/// workspace or pane, so it may be called while one is being updated.
pub fn ids_by_recency(cx: &App) -> Vec<BufferId> {
    let Some(registry) = LiveBuffers::global(cx) else {
        return Vec::new();
    };
    let mut entries: Vec<(&BufferId, &Entry)> = registry.read(cx).entries.iter().collect();
    entries.sort_by_key(|(_, entry)| std::cmp::Reverse(entry.recency));
    entries.into_iter().map(|(id, _)| *id).collect()
}

/// Every buffer, shown and hidden, most recent first.
pub fn list(cx: &App) -> Vec<BufferRow> {
    let Some(registry) = LiveBuffers::global(cx) else {
        return Vec::new();
    };
    let this = registry.read(cx);
    let mut entries: Vec<(&BufferId, &Entry)> = this.entries.iter().collect();
    entries.sort_by_key(|(_, entry)| std::cmp::Reverse(entry.recency));
    entries
        .into_iter()
        .map(|(id, entry)| build_row(*id, entry, cx))
        .collect()
}

/// The row of buffer `id`, equal to its row in [`list`].
pub fn row(id: BufferId, cx: &App) -> Option<BufferRow> {
    let entry = LiveBuffers::global(cx)?.read(cx).entries.get(&id)?;
    Some(build_row(id, entry, cx))
}

fn build_row(id: BufferId, entry: &Entry, cx: &App) -> BufferRow {
    let mut shown_in = Vec::new();
    for view in &entry.views {
        if let Some(workspace) = view.workspace.upgrade()
            && pane_showing(&workspace, view.pane.as_ref(), view.item.item_id(), cx).is_some()
        {
            shown_in.push(view.window);
        }
    }
    for older in &entry.older_views {
        if older.item.upgrade().is_some() && !shown_in.contains(&older.window) {
            shown_in.push(older.window);
        }
    }
    let project = entry
        .project
        .as_ref()
        .and_then(|project| project.upgrade())
        .and_then(|project| {
            let worktree = project.read(cx).visible_worktrees(cx).next()?;
            let worktree = worktree.read(cx);
            Some(ProjectLabel {
                name: SharedString::from(worktree.root_name_str().to_string()),
                root: worktree.abs_path(),
            })
        });
    BufferRow {
        id,
        name: entry.kind.name(cx),
        mode: entry.kind.major_mode(cx),
        kind: entry.kind.kind_name(),
        dirty: entry.kind.kill_check(cx) == KillCheck::Modified,
        live: entry.kind.has_live_process(cx),
        shown_in,
        location: entry.kind.location(cx),
        activity: entry.kind.activity(cx),
        project,
        visited: entry.visited,
    }
}

/// The pane of `workspace` that holds `item_id`, checking `hint` first.
fn pane_showing(
    workspace: &Entity<Workspace>,
    hint: Option<&WeakEntity<Pane>>,
    item_id: EntityId,
    cx: &App,
) -> Option<Entity<Pane>> {
    let holds = |pane: &Entity<Pane>| pane.read(cx).items().any(|item| item.item_id() == item_id);
    if let Some(pane) = hint.and_then(|pane| pane.upgrade())
        && holds(&pane)
    {
        return Some(pane);
    }
    workspace
        .read(cx)
        .panes()
        .iter()
        .find(|pane| holds(pane))
        .cloned()
}

/// Shows buffer `id` in `pane` of `workspace`, following its [`ShowRule`].
///
/// A view the window already holds is reused when it is hidden, so it keeps its point. A `Twice`
/// buffer the window already shows in another pane gets a new view there, unless `pane` still
/// holds an older view of it, which is activated and made the window's held view. A `Moves`
/// buffer's view moves out of the other pane of this window, and views other windows show are
/// hidden; a pane left without tabs goes to the empty window fallback.
///
/// A show of a buffer whose kill is under way (see [`begin_kill`]) waits for the kill's result:
/// it runs once the kill ends, and then echoes [`NO_SUCH_BUFFER`] when the buffer was killed.
pub fn show(
    id: BufferId,
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(registry) = LiveBuffers::global(cx) else {
        return;
    };
    let window_handle = window.window_handle();
    let request = registry.update(cx, |this, _| {
        let requests = this.show_requests.entry(pane.entity_id()).or_default();
        *requests += 1;
        *requests
    });
    if registry.read(cx).killing.contains_key(&id) {
        let pending = PendingShow {
            window: window_handle,
            workspace: workspace.downgrade(),
            pane: pane.downgrade(),
        };
        registry.update(cx, |this, _| {
            if let Some(waiting) = this.killing.get_mut(&id) {
                waiting.push(pending);
            }
        });
        return;
    }
    // A released model loads again first; the show runs once it has, or echoes why it cannot. When
    // a later show was asked of the pane, or the pane moved to another item, while it loaded, the
    // show is dropped so the pane stays put.
    let loading = registry
        .read(cx)
        .entries
        .get(&id)
        .map(|entry| entry.kind.clone())
        .and_then(|kind| Some((kind.prepare_show(cx)?, kind)));
    if let Some((loading, kind)) = loading {
        let shown_before = pane.read(cx).active_item().map(|item| item.item_id());
        let workspace = workspace.downgrade();
        let pane = pane.downgrade();
        cx.spawn(async move |cx| {
            let loaded = loading.await;
            cx.update(|cx| {
                let Some(workspace) = workspace.upgrade() else {
                    return;
                };
                match loaded {
                    Ok(()) => {
                        let Some(pane) = pane.upgrade() else {
                            return;
                        };
                        let latest = LiveBuffers::global(cx).and_then(|registry| {
                            registry
                                .read(cx)
                                .show_requests
                                .get(&pane.entity_id())
                                .copied()
                        });
                        let shown_now = pane.read(cx).active_item().map(|item| item.item_id());
                        if latest != Some(request) || shown_now != shown_before {
                            return;
                        }
                        window_handle
                            .update(cx, |_, window, cx| show(id, &workspace, &pane, window, cx))
                            .ok();
                    }
                    Err(error) => {
                        let name = kind.name(cx);
                        echo(
                            &workspace,
                            format!("Could not reload {name}: {error:#}"),
                            cx,
                        );
                    }
                }
            });
        })
        .detach();
        return;
    }
    let window_id = window_handle.window_id();
    let Some(kind) = registry.read(cx).kind(id) else {
        echo(workspace, NO_SUCH_BUFFER, cx);
        return;
    };
    let rule = kind.show_rule();
    // A `Moves` buffer has one view in the app: the views of other OS windows go before this
    // window's view is made or added, in this same turn.
    let left = if rule == ShowRule::Moves {
        leave_other_windows(&registry, id, window_id, cx)
    } else {
        Vec::new()
    };
    let (held, older) = {
        let this = registry.read(cx);
        let Some(entry) = this.entries.get(&id) else {
            echo(workspace, NO_SUCH_BUFFER, cx);
            return;
        };
        let held = entry
            .held_in(window_id)
            .map(|view| (view.item.boxed_clone(), view.pane.clone()));
        let older: Vec<Box<dyn ItemHandle>> = entry
            .older_views
            .iter()
            .filter(|older| older.window.window_id() == window_id)
            .filter_map(|older| older.item.upgrade())
            .collect();
        (held, older)
    };
    let shown = held
        .as_ref()
        .and_then(|(item, hint)| pane_showing(workspace, hint.as_ref(), item.item_id(), cx));
    // An older view of a `Twice` buffer this pane already shows: activating it beats a new tab.
    let older_here = if shown.as_ref() == Some(pane) {
        None
    } else {
        let pane_items: Vec<EntityId> = pane.read(cx).items().map(|item| item.item_id()).collect();
        older
            .into_iter()
            .find(|older| pane_items.contains(&older.item_id()))
    };

    // The panes this show changes, whose active items it accounts for.
    let mut touched_panes = vec![pane.clone()];
    let item = match (held, shown, older_here) {
        (Some((item, _)), Some(shown), _) if shown == *pane => {
            activate_in(pane, item.as_ref(), window, cx);
            item
        }
        (_, _, Some(item)) => {
            activate_in(pane, item.as_ref(), window, cx);
            item
        }
        (Some((item, _)), Some(other), None) if rule == ShowRule::Moves => {
            other.update(cx, |other, cx| {
                other.remove_item(item.item_id(), false, false, window, cx)
            });
            add_to(pane, item.boxed_clone(), window, cx);
            touched_panes.push(other);
            item
        }
        (Some((item, _)), None, None) => {
            add_to(pane, item.boxed_clone(), window, cx);
            item
        }
        _ => {
            let Some(item) = kind.new_view(workspace, window, cx) else {
                let name = kind.name(cx);
                echo(workspace, cannot_show_message(&name), cx);
                // The other windows' views are already gone: their emptied panes still get filled.
                for left in left {
                    fill_left_pane(&registry, id, left, cx);
                }
                return;
            };
            add_to(pane, item.boxed_clone(), window, cx);
            item
        }
    };

    watch_pane(&registry, pane, cx);
    let workspace_weak = workspace.downgrade();
    let pane_weak = pane.downgrade();
    registry.update(cx, |this, cx| {
        this.set_held(id, window_handle, workspace_weak, Some(pane_weak), item);
        this.touch(id);
        cx.emit(LiveBuffersEvent::Changed(id));
    });
    touched_panes.extend(left.iter().map(|left| left.pane.clone()));
    note_active(&registry, &touched_panes, cx);
    for left in left {
        fill_left_pane(&registry, id, left, cx);
    }
}

/// A pane of another OS window that a `Moves` buffer's view left.
struct LeftPane {
    window: AnyWindowHandle,
    workspace: Entity<Workspace>,
    pane: Entity<Pane>,
}

/// Removes the views of `Moves` buffer `id` from the panes of OS windows other than `window_id`,
/// then drops them, and returns the panes they left. With one OS window there is nothing to do.
fn leave_other_windows(
    registry: &Entity<LiveBuffers>,
    id: BufferId,
    window_id: WindowId,
    cx: &mut App,
) -> Vec<LeftPane> {
    let (shown, any_other): (Vec<(LeftPane, EntityId)>, bool) = {
        let this = registry.read(cx);
        let Some(entry) = this.entries.get(&id) else {
            return Vec::new();
        };
        let any_other = entry
            .views
            .iter()
            .map(|view| view.window)
            .chain(entry.older_views.iter().map(|older| older.window))
            .any(|window| window.window_id() != window_id);
        let shown = entry
            .views
            .iter()
            .filter(|view| view.window.window_id() != window_id)
            .filter_map(|view| {
                let workspace = view.workspace.upgrade()?;
                let pane = pane_showing(&workspace, view.pane.as_ref(), view.item.item_id(), cx)?;
                Some((
                    LeftPane {
                        window: view.window,
                        workspace,
                        pane,
                    },
                    view.item.item_id(),
                ))
            })
            .collect();
        (shown, any_other)
    };
    if !any_other {
        return Vec::new();
    }
    registry.update(cx, |this, _| {
        #[cfg(test)]
        {
            this.cross_window_moves += 1;
        }
        // Marked hidden first, so the removals below are not taken for hides.
        if let Some(entry) = this.entries.get_mut(&id) {
            for view in &mut entry.views {
                if view.window.window_id() != window_id {
                    view.pane = None;
                }
            }
        }
    });
    for (left, item_id) in &shown {
        left.window
            .update(cx, |_, window, cx| {
                left.pane.update(cx, |pane, cx| {
                    pane.remove_item(*item_id, false, false, window, cx)
                })
            })
            .ok();
    }
    let dropped = registry.update(cx, |this, _| {
        let entry = this.entries.get_mut(&id)?;
        entry
            .older_views
            .retain(|older| older.window.window_id() == window_id);
        let (gone, kept): (Vec<HeldView>, Vec<HeldView>) = entry
            .views
            .drain(..)
            .partition(|view| view.window.window_id() != window_id);
        entry.views = kept;
        Some(gone)
    });
    // The old views are dropped here, after the registry update and before the new view exists.
    drop(dropped);
    shown.into_iter().map(|(left, _)| left).collect()
}

/// Fills a pane a `Moves` buffer `moved` left without tabs: with the most recent other buffer no
/// pane of its OS window shows (one shown elsewhere only when it can be shown twice, so it is not
/// pulled out of another window), else the empty window fallback.
fn fill_left_pane(registry: &Entity<LiveBuffers>, moved: BufferId, left: LeftPane, cx: &mut App) {
    if left.pane.read(cx).items_len() > 0 {
        return;
    }
    let other = list(cx).into_iter().find(|row| {
        row.id != moved
            && !row.shown_in.contains(&left.window)
            && (row.shown_in.is_empty()
                || registry
                    .read(cx)
                    .kind(row.id)
                    .is_some_and(|kind| kind.show_rule() == ShowRule::Twice))
    });
    match other {
        Some(row) => {
            left.window
                .update(cx, |_, window, cx| {
                    show(row.id, &left.workspace, &left.pane, window, cx)
                })
                .ok();
        }
        None => run_empty_window_fallback(
            registry,
            &left.pane,
            Some((left.window, left.workspace.downgrade())),
            cx,
        ),
    }
}

fn activate_in(pane: &Entity<Pane>, item: &dyn ItemHandle, window: &mut Window, cx: &mut App) {
    pane.update(cx, |pane, cx| {
        if let Some(index) = pane.index_for_item(item) {
            pane.activate_item(index, true, true, window, cx);
        }
    });
}

fn add_to(pane: &Entity<Pane>, item: Box<dyn ItemHandle>, window: &mut Window, cx: &mut App) {
    pane.update(cx, |pane, cx| {
        pane.add_item(item, true, true, None, window, cx)
    });
}

/// Hides a view: removes it from the panes of its workspace with no save prompt. The registry
/// keeps the view and its buffer; a pane left without tabs goes to the empty window fallback.
pub fn hide(item: &dyn ItemHandle, window: &mut Window, cx: &mut App) {
    let item_id = item.item_id();
    let Some(registry) = LiveBuffers::global(cx) else {
        return;
    };
    let window_id = window.window_handle().window_id();
    let workspace = {
        let this = registry.read(cx);
        this.id_for_item_id(item_id).and_then(|id| {
            let entry = this.entries.get(&id)?;
            entry
                .held_in(window_id)
                .or_else(|| entry.views.iter().find(|v| v.item.item_id() == item_id))
                .and_then(|view| view.workspace.upgrade())
        })
    };
    let Some(workspace) = workspace else {
        return;
    };
    let panes: Vec<Entity<Pane>> = workspace
        .read(cx)
        .panes()
        .iter()
        .filter(|pane| pane.read(cx).items().any(|item| item.item_id() == item_id))
        .cloned()
        .collect();
    for pane in &panes {
        pane.update(cx, |pane, cx| {
            pane.remove_item(item_id, false, false, window, cx)
        });
    }
    note_active(&registry, &panes, cx);
}

/// Installs the handler [`kill`] and [`kill_many`] forward to. Replaces any handler set before.
pub fn set_kill_handler(
    handler: impl Fn(Vec<BufferId>, &Entity<Workspace>, &mut Window, &mut App) -> Task<Result<()>>
    + 'static,
    cx: &mut App,
) {
    if let Some(registry) = LiveBuffers::global(cx) {
        registry.update(cx, |this, _| this.kill_handler = Some(Rc::new(handler)));
    }
}

/// Kills one buffer through the kill handler; with none set, echoes [`CANNOT_KILL_HERE`].
pub fn kill(
    id: BufferId,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    kill_many(vec![id], workspace, window, cx)
}

/// Kills buffers through the kill handler; with none set, echoes [`CANNOT_KILL_HERE`].
pub fn kill_many(
    ids: Vec<BufferId>,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<()>> {
    let handler =
        LiveBuffers::global(cx).and_then(|registry| registry.read(cx).kill_handler.clone());
    match handler {
        Some(handler) => handler(ids, workspace, window, cx),
        None => {
            echo(workspace, CANNOT_KILL_HERE, cx);
            Task::ready(Ok(()))
        }
    }
}

/// Marks a kill of `id` as under way. Returns false, marking nothing, when the id is unknown or a
/// kill of it is already under way: a second kill of the same buffer is then ignored. Shows of
/// the buffer wait until [`end_kill`].
pub fn begin_kill(id: BufferId, cx: &mut App) -> bool {
    let Some(registry) = LiveBuffers::global(cx) else {
        return false;
    };
    registry.update(cx, |this, _| {
        if !this.entries.contains_key(&id) || this.killing.contains_key(&id) {
            return false;
        }
        this.killing.insert(id, Vec::new());
        true
    })
}

/// Whether a kill of `id` is under way.
pub fn is_killing(id: BufferId, cx: &App) -> bool {
    LiveBuffers::global(cx).is_some_and(|registry| registry.read(cx).killing.contains_key(&id))
}

/// Ends the kill of `id` that [`begin_kill`] started, whether it killed the buffer or not. The
/// shows that waited for it run once the current update ends.
pub fn end_kill(id: BufferId, cx: &mut App) {
    let Some(registry) = LiveBuffers::global(cx) else {
        return;
    };
    let Some(waiting) = registry.update(cx, |this, _| this.killing.remove(&id)) else {
        return;
    };
    if waiting.is_empty() {
        return;
    }
    cx.defer(move |cx| {
        for pending in waiting {
            let (Some(workspace), Some(pane)) =
                (pending.workspace.upgrade(), pending.pane.upgrade())
            else {
                continue;
            };
            pending
                .window
                .update(cx, |_, window, cx| show(id, &workspace, &pane, window, cx))
                .ok();
        }
    });
}

/// Every view of buffer `id` a pane may show: the held views and the older views still alive,
/// each with its OS window and the workspace of that window it was shown in.
pub fn views_of(
    id: BufferId,
    cx: &App,
) -> Vec<(AnyWindowHandle, WeakEntity<Workspace>, Box<dyn ItemHandle>)> {
    let Some(registry) = LiveBuffers::global(cx) else {
        return Vec::new();
    };
    let Some(entry) = registry.read(cx).entries.get(&id) else {
        return Vec::new();
    };
    let mut views: Vec<_> = entry
        .views
        .iter()
        .map(|view| (view.window, view.workspace.clone(), view.item.boxed_clone()))
        .collect();
    for older in &entry.older_views {
        let (Some(item), Some(held)) = (
            older.item.upgrade(),
            entry.held_in(older.window.window_id()),
        ) else {
            continue;
        };
        views.push((older.window, held.workspace.clone(), item));
    }
    views
}

/// Drops every view kept of buffer `id` while no pane shows any, so its kind may release its
/// model. Returns false, dropping nothing, when the id is unknown, a kill of it is under way, or a
/// pane still holds one of its views.
pub fn release_views(id: BufferId, cx: &mut App) -> bool {
    let Some(registry) = LiveBuffers::global(cx) else {
        return false;
    };
    {
        let this = registry.read(cx);
        if this.killing.contains_key(&id) {
            return false;
        }
        let Some(entry) = this.entries.get(&id) else {
            return false;
        };
        let shown = entry.views.iter().any(|view| {
            view.workspace.upgrade().is_some_and(|workspace| {
                pane_showing(&workspace, view.pane.as_ref(), view.item.item_id(), cx).is_some()
            })
        });
        if shown
            || entry
                .older_views
                .iter()
                .any(|older| older.item.upgrade().is_some())
        {
            return false;
        }
    }
    let dropped = registry.update(cx, |this, cx| {
        let entry = this.entries.get_mut(&id)?;
        entry.older_views.clear();
        let dropped = std::mem::take(&mut entry.views);
        cx.emit(LiveBuffersEvent::Changed(id));
        Some(dropped)
    });
    // The views are dropped here, after the registry update.
    drop(dropped);
    true
}

/// Installs the hook called with the workspace of a pane a
/// `Moves` move or a hide left without tabs. With none set, nothing happens. Replaces any hook
/// set before.
pub fn set_empty_window_fallback(
    fallback: impl Fn(&Entity<Workspace>, &mut Window, &mut App) + 'static,
    cx: &mut App,
) {
    if let Some(registry) = LiveBuffers::global(cx) {
        registry.update(cx, |this, _| {
            this.empty_window_fallback = Some(Rc::new(fallback))
        });
    }
}

/// Installs the handler [`create`] forwards to: it makes a buffer of a typed name shown in a pane.
/// Replaces any handler set before.
pub fn set_create_handler(
    handler: impl Fn(&str, &Entity<Pane>, &mut Workspace, &mut Window, &mut Context<Workspace>)
    + 'static,
    cx: &mut App,
) {
    let registry = LiveBuffers::global(cx);
    if let Some(registry) = registry {
        registry.update(cx, |this, _| this.create_handler = Some(Rc::new(handler)));
    } else {
        // Call after the registry is installed: with none, the handler is dropped and the
        // switcher cannot create buffers. Tests that skip the registry hit this on purpose.
        log::warn!(
            "set_create_handler: no live buffer registry is installed, the handler is dropped"
        );
    }
}

/// Makes a buffer named `name` shown in `pane` through the create handler, as the switcher does
/// for a typed name that matches no row. Does nothing with none set.
pub fn create(
    name: &str,
    pane: &Entity<Pane>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let handler =
        LiveBuffers::global(cx).and_then(|registry| registry.read(cx).create_handler.clone());
    if let Some(handler) = handler {
        handler(name, pane, workspace, window, cx);
    }
}

/// Drops the views held for a closed OS window. Buffers stay.
pub fn window_closed(window_id: WindowId, cx: &mut App) {
    let Some(registry) = LiveBuffers::global(cx) else {
        return;
    };
    let dropped = registry.update(cx, |this, cx| {
        this.prune_panes();
        let mut dropped = Vec::new();
        let mut changed = Vec::new();
        for (id, entry) in &mut this.entries {
            let before = entry.views.len() + entry.older_views.len();
            let (gone, kept): (Vec<HeldView>, Vec<HeldView>) = entry
                .views
                .drain(..)
                .partition(|view| view.window.window_id() == window_id);
            entry.views = kept;
            entry
                .older_views
                .retain(|older| older.window.window_id() != window_id);
            if entry.views.len() + entry.older_views.len() != before {
                changed.push(*id);
            }
            dropped.extend(gone);
        }
        changed.sort();
        for id in changed {
            cx.emit(LiveBuffersEvent::Changed(id));
        }
        dropped
    });
    drop(dropped);
    // A buffer with unsaved changes must not lose its last view, or the quit could no longer ask
    // about it.
    rehome_unsaved(&registry, cx);
}

/// Gives every buffer with unsaved changes that a closed window left with no view a hidden view
/// in an open window, so it stays listed and quitting can still ask about it. A window that
/// stays open comes before one whose close is under way, and one on the buffer's project before
/// another; a window whose kind gives no view is passed over for the next. With no open window
/// there is nowhere to keep one: only the last window's close (which asked about every hidden
/// buffer) or the quit leaves none.
fn rehome_unsaved(registry: &Entity<LiveBuffers>, cx: &mut App) {
    let homeless: Vec<(BufferId, Rc<dyn BufferKind>, Option<WeakEntity<Project>>)> = registry
        .read(cx)
        .entries
        .iter()
        .filter(|(_, entry)| entry.views.is_empty() && entry.older_views.is_empty())
        .filter(|(_, entry)| entry.kind.kill_check(cx) == KillCheck::Modified)
        .map(|(id, entry)| (*id, entry.kind.clone(), entry.project.clone()))
        .collect();
    if homeless.is_empty() {
        return;
    }
    let homes: Vec<(AnyWindowHandle, Entity<Workspace>, bool)> = cx
        .windows()
        .into_iter()
        .filter_map(|window| {
            let multi_workspace = window.downcast::<workspace::MultiWorkspace>()?;
            let workspace = multi_workspace.read(cx).ok()?.workspace().clone();
            Some((window, workspace, workspace::window_is_closing(window, cx)))
        })
        .collect();
    for (id, kind, project) in homeless {
        let project = project.and_then(|project| project.upgrade());
        let mut candidates = homes.clone();
        candidates.sort_by_key(|(_, workspace, closing)| {
            (
                *closing,
                Some(workspace.read(cx).project()) != project.as_ref(),
            )
        });
        for (window, workspace, _) in candidates {
            let item = window
                .update(cx, |_, window, cx| kind.new_view(&workspace, window, cx))
                .ok()
                .flatten();
            if let Some(item) = item {
                let workspace = workspace.downgrade();
                registry.update(cx, |this, cx| {
                    this.set_held(id, window, workspace, None, item);
                    cx.emit(LiveBuffersEvent::Changed(id));
                });
                break;
            }
        }
    }
}

fn watch_pane(registry: &Entity<LiveBuffers>, pane: &Entity<Pane>, cx: &mut App) {
    let pane_id = pane.entity_id();
    if registry.read(cx).panes.contains_key(&pane_id) {
        return;
    }
    let subscription = cx.subscribe(pane, |pane, event: &pane::Event, cx| {
        on_pane_event(pane, event, cx)
    });
    let active = active_item_id(pane, cx);
    let weak = pane.downgrade();
    registry.update(cx, |this, _| {
        this.prune_panes();
        this.panes.insert(
            pane_id,
            WatchedPane {
                pane: weak,
                active,
                _subscription: subscription,
            },
        );
    });
}

impl LiveBuffers {
    /// Forgets panes that no longer exist.
    fn prune_panes(&mut self) {
        self.panes
            .retain(|_, watched| watched.pane.upgrade().is_some());
    }
}

fn active_item_id(pane: &Entity<Pane>, cx: &App) -> Option<EntityId> {
    pane.read(cx).active_item().map(|item| item.item_id())
}

/// Records the active items of panes a registry operation changed, so the activation events it
/// caused do not touch other buffers or repeat its `Changed`.
fn note_active(registry: &Entity<LiveBuffers>, panes: &[Entity<Pane>], cx: &mut App) {
    let actives: Vec<(EntityId, Option<EntityId>)> = panes
        .iter()
        .map(|pane| (pane.entity_id(), active_item_id(pane, cx)))
        .collect();
    registry.update(cx, |this, _| {
        for (pane_id, active) in actives {
            if let Some(watched) = this.panes.get_mut(&pane_id) {
                watched.active = active;
            }
        }
    });
}

fn on_pane_event(pane: Entity<Pane>, event: &pane::Event, cx: &mut App) {
    let Some(registry) = LiveBuffers::global(cx) else {
        return;
    };
    match event {
        pane::Event::ActivateItem { .. } => {
            let active = active_item_id(&pane, cx);
            let pane_id = pane.entity_id();
            registry.update(cx, |this, cx| {
                let Some(watched) = this.panes.get_mut(&pane_id) else {
                    return;
                };
                if watched.active == active {
                    return;
                }
                watched.active = active;
                let Some(id) = active.and_then(|active| this.id_for_item_id(active)) else {
                    return;
                };
                let already_most_recent = this
                    .entries
                    .get(&id)
                    .is_some_and(|entry| entry.recency == this.counter);
                if !already_most_recent {
                    this.touch(id);
                    cx.emit(LiveBuffersEvent::Changed(id));
                }
            });
        }
        pane::Event::RemovedItem { item } => {
            let item_id = item.item_id();
            let pane_empty = pane.read(cx).items_len() == 0;
            // The view's window and workspace, when it is a held view this pane showed.
            let found = registry.read(cx).entries.iter().find_map(|(id, entry)| {
                entry.views.iter().find_map(|view| {
                    (view.item.item_id() == item_id).then(|| {
                        let in_this_pane = view
                            .pane
                            .as_ref()
                            .is_some_and(|shown| shown.entity_id() == pane.entity_id());
                        (*id, view.window, view.workspace.clone(), in_this_pane)
                    })
                })
            });
            let registered = found.is_some() || registry.read(cx).id_for_item_id(item_id).is_some();
            if let Some((id, window, workspace, true)) = found.clone() {
                // It may have moved to another pane rather than been hidden.
                let now_in = workspace
                    .upgrade()
                    .and_then(|workspace| pane_showing(&workspace, None, item_id, cx));
                if now_in.is_none() {
                    registry.update(cx, |this, cx| {
                        if let Some(view) = this.entries.get_mut(&id).and_then(|entry| {
                            entry
                                .views
                                .iter_mut()
                                .find(|view| view.window.window_id() == window.window_id())
                        }) {
                            view.pane = None;
                        }
                        cx.emit(LiveBuffersEvent::Changed(id));
                    });
                } else if let Some(now_in) = now_in {
                    watch_pane(&registry, &now_in, cx);
                    let now_in = now_in.downgrade();
                    registry.update(cx, |this, _| {
                        if let Some(view) = this.entries.get_mut(&id).and_then(|entry| {
                            entry
                                .views
                                .iter_mut()
                                .find(|view| view.item.item_id() == item_id)
                        }) {
                            view.pane = Some(now_in);
                        }
                    });
                }
            }
            if registered && pane_empty {
                run_empty_window_fallback(&registry, &pane, found.map(|f| (f.1, f.2)), cx);
            }
        }
        _ => {}
    }
}

fn run_empty_window_fallback(
    registry: &Entity<LiveBuffers>,
    pane: &Entity<Pane>,
    held: Option<(AnyWindowHandle, WeakEntity<Workspace>)>,
    cx: &mut App,
) {
    let Some(fallback) = registry.read(cx).empty_window_fallback.clone() else {
        return;
    };
    // The pane's window and workspace: from the held view, else from any view in that pane.
    let target = held.or_else(|| {
        registry.read(cx).entries.values().find_map(|entry| {
            entry
                .views
                .iter()
                .find(|view| {
                    view.pane
                        .as_ref()
                        .is_some_and(|shown| shown.entity_id() == pane.entity_id())
                })
                .map(|view| (view.window, view.workspace.clone()))
        })
    });
    let Some((window, workspace)) = target else {
        return;
    };
    let Some(workspace) = workspace.upgrade() else {
        return;
    };
    // A pane closed along with its last tab leaves no window to fill.
    if !workspace.read(cx).item_panes(cx).contains(pane) {
        return;
    }
    window
        .update(cx, |_, window, cx| fallback(&workspace, window, cx))
        .ok();
}

/// Shows a message in the echo area of `workspace`.
fn echo(workspace: &Entity<Workspace>, message: impl Into<SharedString>, cx: &mut App) {
    let message: SharedString = message.into();
    workspace.update(cx, |workspace, cx| {
        workspace.show_toast(
            Toast::new(echo_id(&message), message.to_string()).autohide(),
            cx,
        )
    });
}

/// The notification id of an echoed message.
pub fn echo_id(message: &str) -> NotificationId {
    NotificationId::composite::<LiveBuffers>(SharedString::from(message.to_string()))
}
