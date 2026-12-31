//! The registries other features fill (D13) that need no view: needs-you, live modes, done holds
//! and the observers of the Work view being opened. Row chips and chat start hooks, whose
//! signatures name view types, stay in `registry`. This crate stores none of what a source
//! reports: a source is asked every time, and the answers are only folded into the roll-ups and
//! badges the store computes.
//!
//! [`NeedsYouRegistry`] holds sources of tasks that need the owner (gates, waiting todos and review
//! comments), each with a short reason. Every ancestor of a reported task counts it in its
//! roll-up (`Rollup::needs_you`), at any depth, until the source stops reporting it or is removed.
//!
//! [`LiveModesRegistry`] holds sources of the live modes of a task: open chats and the active
//! run. It also answers "one active run per leaf" ([`LiveModesRegistry::can_start_run`]), which
//! the workflow engine enforces.
//!
//! [`DoneHolds`] holds sources that keep a finished task from Done; the store fills each task's
//! `done_hold` from them. [`observe_view_opened`] holds observers told when the Work panel is
//! shown or `task: focus` runs. With nothing registered, neither changes anything.
//!
//! Adding or removing a source, and a source telling the registry its answer changed, notify the
//! store, which recomputes and emits an event. None of these calls may be made from inside an
//! update of the store.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_registry::{LocalRegistry, LocalSlot, Registry};
use bongos_work_model::rollup::{self, Rollup};
use gpui::{App, Context, Global};

use crate::{WorkStore, WorkStoreEvent};

/// Everything other features register into the work engine, in one global. Created on first use
/// (`default_global`); readers that find none see empty registries. Fields are public so later
/// steps can extend it.
#[derive(Default)]
pub struct WorkEngineExtensions {
    pub needs_you_sources: LocalRegistry<dyn NeedsYouSource>,
    pub live_modes_sources: LocalRegistry<dyn LiveModesSource>,
    pub done_hold_sources: LocalRegistry<dyn DoneHoldSource>,
    /// Shared with the store's background reader, so a refresher added after the store started
    /// is seen by its next read.
    pub done_hold_refreshers: Arc<Registry<dyn DoneHoldRefresher>>,
    pub view_opened_observers: LocalRegistry<dyn Fn(&mut App)>,
    pub builtin_chips: LocalSlot<fn(&mut App)>,
}

impl WorkEngineExtensions {
    pub fn new() -> Self {
        Self::default()
    }
}

impl Global for WorkEngineExtensions {}

/// Adds `entry` under `name`, replacing one of the same name by removing it and appending, so a
/// replaced source moves to the end.
fn replace_by_name<T: ?Sized>(registry: &LocalRegistry<T>, name: &str, entry: Rc<T>) {
    registry.remove(name);
    registry.insert(name, entry);
}

/// A task that needs the owner, and why in a few words.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NeedsYou {
    pub task_id: String,
    pub reason: String,
}

/// Something that knows which tasks need the owner.
pub trait NeedsYouSource: 'static {
    fn needs_you(&self, cx: &App) -> Vec<NeedsYou>;
}

/// The sources of "needs you". A namespace for the global registry.
pub struct NeedsYouRegistry;

impl NeedsYouRegistry {
    /// Adds the source `name`, replacing one of the same name, and notifies the store.
    pub fn add_source(name: &str, source: Rc<dyn NeedsYouSource>, cx: &mut App) {
        let extensions = cx.default_global::<WorkEngineExtensions>();
        replace_by_name(&extensions.needs_you_sources, name, source);
        Self::changed(cx);
    }

    /// Removes the source `name` and notifies the store.
    pub fn remove_source(name: &str, cx: &mut App) {
        cx.default_global::<WorkEngineExtensions>()
            .needs_you_sources
            .remove(name);
        Self::changed(cx);
    }

    /// Tells the store that what a source reports changed.
    pub fn changed(cx: &mut App) {
        if let Some(store) = WorkStore::global(cx) {
            store.update(cx, |store, cx| store.refresh_needs_you(cx));
        }
    }

    /// Every reported task id with its reasons, in the order the sources gave them.
    pub fn collect(cx: &App) -> BTreeMap<String, Vec<String>> {
        let sources = cx
            .try_global::<WorkEngineExtensions>()
            .map(|extensions| extensions.needs_you_sources.snapshot())
            .unwrap_or_else(|| Rc::from(Vec::new()));
        let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for source in sources.iter() {
            for item in source.needs_you(cx) {
                let reasons = found.entry(item.task_id).or_default();
                if !reasons.contains(&item.reason) {
                    reasons.push(item.reason);
                }
            }
        }
        found
    }
}

/// The run active on a task, as its source reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveRun {
    pub workflow: String,
    pub status: String,
    pub step: String,
    /// Runs of this task that already ended.
    pub past_runs: usize,
}

impl ActiveRun {
    /// The text of the run chip on a row.
    pub fn chip(&self) -> String {
        format!(
            "Run in progress: {}, {}, step {}",
            self.workflow, self.status, self.step
        )
    }
}

/// What a source knows about the live modes of one task.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveModes {
    /// Chat sessions open on the task.
    pub open_chats: usize,
    /// The run active on the task, if any.
    pub run: Option<ActiveRun>,
}

/// Something that knows the live modes of a task: chats (feature 04) or runs (feature 20).
pub trait LiveModesSource: 'static {
    fn live_modes(&self, task_id: &str, cx: &App) -> LiveModes;
}

/// Something that may hold a task back from Done although its files say it is finished, such
/// as a required check with no pass on the task's current tree.
pub trait DoneHoldSource: 'static {
    /// Why `task_id` is held now, from what the source already knows; `None` when it is not.
    /// Synchronous: it never computes anything new. The store asks it while it updates, so it
    /// must not read the store.
    fn hold(&self, task_id: &str, cx: &App) -> Option<String>;

    /// Why `task_id` would be held if it were finished now; `None` when it would not. It may
    /// take time (a fresh look at the task's tree), so it answers through a task.
    fn would_hold(&self, task_id: &str, cx: &mut App) -> gpui::Task<Option<String>>;
}

/// Brings what a done hold source knows up to date from the place it reads (run state, say). The
/// store calls every registered refresher on its background executor each time it reads its
/// tree, right after it read the projects, so the holds it asks the sources for next are at least
/// as new as that tree: a hold that commits together with the write that finishes a task is
/// never missing from the snapshot that shows the task finished.
pub trait DoneHoldRefresher: Send + Sync + 'static {
    fn refresh(&self);
}

/// The registered refreshers. Cloning shares the registry, so the store's session sees a
/// refresher added after it started.
#[derive(Clone, Default)]
pub(crate) struct DoneHoldRefreshers(Arc<Registry<dyn DoneHoldRefresher>>);

impl DoneHoldRefreshers {
    #[doc(hidden)]
    pub fn global(cx: &mut App) -> Self {
        Self(
            cx.default_global::<WorkEngineExtensions>()
                .done_hold_refreshers
                .clone(),
        )
    }

    /// Calls every refresher, in the order they were added.
    #[doc(hidden)]
    pub fn refresh(&self) {
        for refresher in self.0.snapshot().iter() {
            refresher.refresh();
        }
    }
}

/// The sources of done holds. A namespace for the global registry. With no source, nothing is
/// ever held: [`DoneHolds::hold`] is `None` and [`DoneHolds::would_hold`] resolves to `None` at
/// once.
pub struct DoneHolds;

impl DoneHolds {
    /// Adds the source `name`, replacing one of the same name, and notifies the store.
    pub fn add_source(name: &str, source: Rc<dyn DoneHoldSource>, cx: &mut App) {
        let extensions = cx.default_global::<WorkEngineExtensions>();
        replace_by_name(&extensions.done_hold_sources, name, source);
        Self::changed(cx);
    }

    /// Removes the source `name` and notifies the store.
    pub fn remove_source(name: &str, cx: &mut App) {
        cx.default_global::<WorkEngineExtensions>()
            .done_hold_sources
            .remove(name);
        Self::changed(cx);
    }

    /// Adds the refresher `name`, replacing one of the same name. It runs from the store's next
    /// tree read on.
    pub fn add_refresher(name: &str, refresher: Arc<dyn DoneHoldRefresher>, cx: &mut App) {
        let refreshers = DoneHoldRefreshers::global(cx).0;
        refreshers.remove(name);
        refreshers.insert(name, refresher);
    }

    /// Removes the refresher `name`.
    pub fn remove_refresher(name: &str, cx: &mut App) {
        DoneHoldRefreshers::global(cx).0.remove(name);
    }

    /// Tells the store that what a source holds changed, so it fills the holds of its tree again.
    pub fn changed(cx: &mut App) {
        if let Some(store) = WorkStore::global(cx) {
            store.update(cx, |store, cx| store.refresh_done_holds(cx));
        }
    }

    /// Whether any source is registered.
    pub fn has_sources(cx: &App) -> bool {
        cx.try_global::<WorkEngineExtensions>()
            .is_some_and(|extensions| !extensions.done_hold_sources.is_empty())
    }

    fn sources(cx: &App) -> Vec<Rc<dyn DoneHoldSource>> {
        cx.try_global::<WorkEngineExtensions>()
            .map(|extensions| extensions.done_hold_sources.snapshot().to_vec())
            .unwrap_or_default()
    }

    /// Why `task_id` is held now: the answer of the first source, in the order they were added,
    /// that holds it.
    pub fn hold(task_id: &str, cx: &App) -> Option<String> {
        Self::sources(cx)
            .into_iter()
            .find_map(|source| source.hold(task_id, cx))
    }

    /// Why `task_id` would be held if it were finished now: the answer of the first source, in
    /// the order they were added, that would hold it. Every source is asked at once.
    pub fn would_hold(task_id: &str, cx: &mut App) -> gpui::Task<Option<String>> {
        let sources = Self::sources(cx);
        if sources.is_empty() {
            return gpui::Task::ready(None);
        }
        let answers: Vec<_> = sources
            .into_iter()
            .map(|source| source.would_hold(task_id, cx))
            .collect();
        cx.background_executor().spawn(async move {
            futures::future::join_all(answers)
                .await
                .into_iter()
                .flatten()
                .next()
        })
    }
}

/// Calls `f` each time the Work panel becomes active and each time `task: focus` runs. Observers
/// stay for the life of the app.
pub fn observe_view_opened(cx: &mut App, f: impl Fn(&mut App) + 'static) {
    cx.default_global::<WorkEngineExtensions>()
        .view_opened_observers
        .push(Rc::new(f));
}

/// Tells the observers of [`observe_view_opened`]. Does nothing with none.
#[doc(hidden)]
pub fn view_opened(cx: &mut App) {
    let observers = cx
        .try_global::<WorkEngineExtensions>()
        .map(|extensions| extensions.view_opened_observers.snapshot())
        .unwrap_or_else(|| Rc::from(Vec::new()));
    for observer in observers.iter() {
        observer(cx);
    }
}

/// The answer to "may a run start on this leaf".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStart {
    pub allowed: bool,
    /// Why not, in the words of the run chip.
    pub chip: Option<String>,
}

/// The sources of live modes. A namespace for the global registry.
pub struct LiveModesRegistry;

impl LiveModesRegistry {
    /// Adds the source `name`, replacing one of the same name, and notifies the store.
    pub fn add_source(name: &str, source: Rc<dyn LiveModesSource>, cx: &mut App) {
        let extensions = cx.default_global::<WorkEngineExtensions>();
        replace_by_name(&extensions.live_modes_sources, name, source);
        Self::changed(cx);
    }

    /// Removes the source `name` and notifies the store.
    pub fn remove_source(name: &str, cx: &mut App) {
        cx.default_global::<WorkEngineExtensions>()
            .live_modes_sources
            .remove(name);
        Self::changed(cx);
    }

    /// Tells the store that what a source reports changed.
    pub fn changed(cx: &mut App) {
        if let Some(store) = WorkStore::global(cx) {
            store.update(cx, |store, cx| store.live_modes_changed(cx));
        }
    }

    /// The live modes of `task_id` across all sources: chats add up, the first run found wins.
    pub fn live_modes(task_id: &str, cx: &App) -> LiveModes {
        let sources = cx
            .try_global::<WorkEngineExtensions>()
            .map(|extensions| extensions.live_modes_sources.snapshot())
            .unwrap_or_else(|| Rc::from(Vec::new()));
        let mut live = LiveModes::default();
        for source in sources.iter() {
            let reported = source.live_modes(task_id, cx);
            live.open_chats += reported.open_chats;
            if live.run.is_none() {
                live.run = reported.run;
            }
        }
        live
    }

    /// One active run per leaf: not allowed while a source reports a run on `task_id`.
    pub fn can_start_run(task_id: &str, cx: &App) -> RunStart {
        match Self::live_modes(task_id, cx).run {
            Some(run) => RunStart {
                allowed: false,
                chip: Some(run.chip()),
            },
            None => RunStart {
                allowed: true,
                chip: None,
            },
        }
    }
}

impl WorkStore {
    /// The tasks sources say need the owner, with the reasons.
    pub fn needs_you(&self) -> &BTreeMap<String, Vec<String>> {
        &self.needs_you
    }

    /// Why the task `id` itself needs the owner. Empty when it does not.
    pub fn needs_you_reasons(&self, id: &str) -> &[String] {
        self.needs_you.get(id).map_or(&[], Vec::as_slice)
    }

    /// The roll-up of the task `id` and everything under it, with the reported tasks as the
    /// needs-you set. `None` while there is no snapshot or no such task.
    pub fn rollup(&self, id: &str) -> Option<Rollup> {
        let tree = self.snapshot()?;
        let task = tree.task_by_id(id)?;
        let set = self.needs_you.keys().cloned().collect();
        Some(rollup::rollup(task, &tree, &set))
    }

    /// Asks every needs-you source again and emits [`WorkStoreEvent::NeedsYouChanged`] when the
    /// answer differs.
    pub fn refresh_needs_you(&mut self, cx: &mut Context<Self>) {
        let found = NeedsYouRegistry::collect(cx);
        if found != self.needs_you {
            self.needs_you = found;
            cx.emit(WorkStoreEvent::NeedsYouChanged);
            cx.notify();
        }
    }

    /// Emits [`WorkStoreEvent::LiveModesChanged`].
    pub fn live_modes_changed(&mut self, cx: &mut Context<Self>) {
        cx.emit(WorkStoreEvent::LiveModesChanged);
        cx.notify();
    }
}

/// Tells the store that what a row chip source reports changed, as `RowChipsRegistry::changed`
/// does (row chips are in `registry`, since their sources may answer with view badges).
#[doc(hidden)]
pub fn row_chips_changed(cx: &mut App) {
    if let Some(store) = WorkStore::global(cx) {
        store.update(cx, |store, cx| store.live_modes_changed(cx));
    }
}

/// What registers the built-in row chip sources (pending marks, what is missing on this machine,
/// master warnings) when a project repository opens. `registry` installs it; with none
/// installed, opening a repository registers no chips.
/// Installs `register` as what registers the built-in row chips, replacing any earlier one.
#[doc(hidden)]
pub fn set_builtin_chips(register: fn(&mut App), cx: &mut App) {
    cx.default_global::<WorkEngineExtensions>()
        .builtin_chips
        .set(Rc::new(register));
}

/// Registers the built-in row chips through the installed hook, if there is one.
#[doc(hidden)]
pub fn register_builtin_chips(cx: &mut App) {
    let register = cx
        .try_global::<WorkEngineExtensions>()
        .and_then(|extensions| extensions.builtin_chips.get());
    if let Some(register) = register {
        register(cx);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gpui::TestAppContext;

    use super::*;

    struct Needs(&'static str);

    impl NeedsYouSource for Needs {
        fn needs_you(&self, _: &App) -> Vec<NeedsYou> {
            vec![NeedsYou {
                task_id: "t".into(),
                reason: self.0.into(),
            }]
        }
    }

    struct Modes(usize);

    impl LiveModesSource for Modes {
        fn live_modes(&self, _: &str, _: &App) -> LiveModes {
            LiveModes {
                open_chats: self.0,
                run: None,
            }
        }
    }

    struct Hold(&'static str);

    impl DoneHoldSource for Hold {
        fn hold(&self, _: &str, _: &App) -> Option<String> {
            Some(self.0.into())
        }

        fn would_hold(&self, _: &str, _: &mut App) -> gpui::Task<Option<String>> {
            gpui::Task::ready(Some(self.0.into()))
        }
    }

    struct Counter(Arc<AtomicUsize>);

    impl DoneHoldRefresher for Counter {
        fn refresh(&self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn names<T: ?Sized>(registry: &LocalRegistry<T>) -> Vec<String> {
        registry.names().iter().map(|n| n.to_string()).collect()
    }

    #[gpui::test]
    fn needs_you_order_and_replace_by_name(cx: &mut TestAppContext) {
        cx.update(|cx| {
            NeedsYouRegistry::add_source("a", Rc::new(Needs("one")), cx);
            NeedsYouRegistry::add_source("b", Rc::new(Needs("two")), cx);
            NeedsYouRegistry::add_source("a", Rc::new(Needs("three")), cx);
            let ext = cx.global::<WorkEngineExtensions>();
            assert_eq!(names(&ext.needs_you_sources), ["b", "a"]);
            assert_eq!(NeedsYouRegistry::collect(cx)["t"], ["two", "three"]);
            NeedsYouRegistry::remove_source("b", cx);
            assert_eq!(NeedsYouRegistry::collect(cx)["t"], ["three"]);
        });
    }

    #[gpui::test]
    fn live_modes_order_and_replace_by_name(cx: &mut TestAppContext) {
        cx.update(|cx| {
            LiveModesRegistry::add_source("a", Rc::new(Modes(1)), cx);
            LiveModesRegistry::add_source("b", Rc::new(Modes(2)), cx);
            LiveModesRegistry::add_source("a", Rc::new(Modes(4)), cx);
            let ext = cx.global::<WorkEngineExtensions>();
            assert_eq!(names(&ext.live_modes_sources), ["b", "a"]);
            assert_eq!(LiveModesRegistry::live_modes("x", cx).open_chats, 6);
            LiveModesRegistry::remove_source("b", cx);
            assert_eq!(LiveModesRegistry::live_modes("x", cx).open_chats, 4);
        });
    }

    #[gpui::test]
    fn done_holds_order_and_replace_by_name(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert!(!DoneHolds::has_sources(cx));
            DoneHolds::add_source("a", Rc::new(Hold("one")), cx);
            DoneHolds::add_source("b", Rc::new(Hold("two")), cx);
            assert_eq!(DoneHolds::hold("t", cx).as_deref(), Some("one"));
            DoneHolds::add_source("a", Rc::new(Hold("three")), cx);
            let ext = cx.global::<WorkEngineExtensions>();
            assert_eq!(names(&ext.done_hold_sources), ["b", "a"]);
            assert_eq!(DoneHolds::hold("t", cx).as_deref(), Some("two"));
            DoneHolds::remove_source("b", cx);
            DoneHolds::remove_source("a", cx);
            assert!(!DoneHolds::has_sources(cx));
        });
    }

    #[gpui::test]
    fn refresher_added_after_store_started_is_seen(cx: &mut TestAppContext) {
        let first = Arc::new(AtomicUsize::new(0));
        let second = Arc::new(AtomicUsize::new(0));
        let (handle, replaced) = cx.update(|cx| {
            DoneHolds::add_refresher("a", Arc::new(Counter(first.clone())), cx);
            // What the store keeps for its background reader.
            let handle = DoneHoldRefreshers::global(cx);
            DoneHolds::add_refresher("b", Arc::new(Counter(second.clone())), cx);
            let replaced = Arc::new(AtomicUsize::new(0));
            DoneHolds::add_refresher("a", Arc::new(Counter(replaced.clone())), cx);
            (handle, replaced)
        });
        handle.refresh();
        assert_eq!(first.load(Ordering::SeqCst), 0);
        assert_eq!(second.load(Ordering::SeqCst), 1);
        assert_eq!(replaced.load(Ordering::SeqCst), 1);
        cx.update(|cx| DoneHolds::remove_refresher("b", cx));
        handle.refresh();
        assert_eq!(second.load(Ordering::SeqCst), 1);
        assert_eq!(replaced.load(Ordering::SeqCst), 2);
    }

    #[gpui::test]
    fn view_opened_observers_run_in_order(cx: &mut TestAppContext) {
        let seen = Rc::new(RefCell::new(Vec::new()));
        cx.update(|cx| {
            view_opened(cx);
            for id in 1..=3 {
                let seen = seen.clone();
                observe_view_opened(cx, move |_| seen.borrow_mut().push(id));
            }
            view_opened(cx);
        });
        assert_eq!(*seen.borrow(), [1, 2, 3]);
    }

    #[gpui::test]
    fn builtin_chips_hook_replaces(cx: &mut TestAppContext) {
        thread_local! {
            static CALLS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
        }
        cx.update(|cx| {
            register_builtin_chips(cx);
            set_builtin_chips(|_| CALLS.with(|c| c.borrow_mut().push("first")), cx);
            set_builtin_chips(|_| CALLS.with(|c| c.borrow_mut().push("second")), cx);
            register_builtin_chips(cx);
        });
        assert_eq!(CALLS.with(|c| c.borrow().clone()), ["second"]);
    }
}
