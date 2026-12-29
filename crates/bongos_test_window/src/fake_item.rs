use std::cell::Cell;
use std::rc::Rc;

use anyhow::anyhow;
use bongos_buffers_model::ModeName;
use gpui::{
    App, Context, Entity, EventEmitter, FocusHandle, Focusable, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Task, Window, div,
};
use project::{Project, ProjectPath};
use workspace::item::{Item, ItemBufferKind, ItemEvent, SaveOptions};

/// What saving a [`FakeItem`] does.
#[derive(Clone, Default)]
pub enum SaveOutcome {
    /// The save succeeds and the item is clean afterwards.
    #[default]
    Saved,
    /// The save fails with this message and the item stays dirty.
    Fails(String),
    /// The save succeeds without writing the changes: the item stays dirty.
    LeavesDirty,
    /// The outcome is decided at each save, by a function that may also act on the app.
    Decided(Rc<dyn Fn(&mut App) -> SaveOutcome>),
}

impl std::fmt::Debug for SaveOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Saved => f.write_str("Saved"),
            Self::Fails(message) => f.debug_tuple("Fails").field(message).finish(),
            Self::LeavesDirty => f.write_str("LeavesDirty"),
            Self::Decided(_) => f.write_str("Decided(..)"),
        }
    }
}

type SaveWith = Rc<dyn Fn(&mut Context<FakeItem>) -> Task<anyhow::Result<()>>>;

/// A workspace item with settable answers and counters tests can read through shared handles.
pub struct FakeItem {
    title: SharedString,
    project_path: Option<ProjectPath>,
    dirty: Rc<Cell<bool>>,
    can_split: bool,
    buffer_kind: ItemBufferKind,
    on_save: SaveOutcome,
    save_with: Option<SaveWith>,
    point: usize,
    major_mode: Option<ModeName>,
    minor_modes: Vec<ModeName>,
    focus_handle: FocusHandle,
    closed: Rc<Cell<usize>>,
    deactivated: Rc<Cell<usize>>,
    saved: Rc<Cell<usize>>,
}

impl FakeItem {
    pub fn new(title: impl Into<SharedString>, cx: &mut App) -> Self {
        Self {
            title: title.into(),
            project_path: None,
            dirty: Rc::default(),
            can_split: false,
            buffer_kind: ItemBufferKind::None,
            on_save: SaveOutcome::Saved,
            save_with: None,
            point: 0,
            major_mode: None,
            minor_modes: Vec::new(),
            focus_handle: cx.focus_handle(),
            closed: Rc::default(),
            deactivated: Rc::default(),
            saved: Rc::default(),
        }
    }

    pub fn title(mut self, title: impl Into<SharedString>) -> Self {
        self.title = title.into();
        self
    }

    /// The path the item answers for; a path makes the item a singleton buffer.
    pub fn project_path(mut self, path: ProjectPath) -> Self {
        self.project_path = Some(path);
        self.buffer_kind = ItemBufferKind::Singleton;
        self
    }

    pub fn dirty(self, dirty: bool) -> Self {
        self.dirty.set(dirty);
        self
    }

    /// Keeps the item's dirty state in `cell`, which the test (or what the item stands for) can
    /// read and write; a successful save clears it.
    pub fn dirty_cell(mut self, cell: Rc<Cell<bool>>) -> Self {
        self.dirty = cell;
        self
    }

    /// Replaces the save with a task of the test's own, for a save that waits on something: the
    /// counter still counts the run, and `save` decides the result and whether the item stays
    /// dirty (through [`FakeItem::dirty_cell`]). It takes the place of [`FakeItem::on_save`].
    pub fn save_with(
        mut self,
        save: impl Fn(&mut Context<FakeItem>) -> Task<anyhow::Result<()>> + 'static,
    ) -> Self {
        self.save_with = Some(Rc::new(save));
        self
    }

    /// Makes the item dirty or clean after it exists.
    pub fn set_dirty(&mut self, dirty: bool) {
        self.dirty.set(dirty);
    }

    /// A position in the item that stays with it, for tests of a view being kept and shown again.
    pub fn point(&self) -> usize {
        self.point
    }

    pub fn set_point(&mut self, point: usize) {
        self.point = point;
    }

    /// The major and minor modes the item reports, as an Emacs buffer would.
    pub fn modes(mut self, major: &str, minors: &[&str]) -> Self {
        self.major_mode = Some(ModeName::new(major));
        self.minor_modes = minors.iter().map(|name| ModeName::new(*name)).collect();
        self
    }

    pub fn can_split(mut self, can_split: bool) -> Self {
        self.can_split = can_split;
        self
    }

    pub fn buffer_kind(mut self, buffer_kind: ItemBufferKind) -> Self {
        self.buffer_kind = buffer_kind;
        self
    }

    pub fn focus_handle(mut self, focus_handle: FocusHandle) -> Self {
        self.focus_handle = focus_handle;
        self
    }

    pub fn on_save(mut self, outcome: SaveOutcome) -> Self {
        self.on_save = outcome;
        self
    }

    /// Decides the outcome of each save when it runs, and lets the function act on the app first.
    pub fn on_save_with(mut self, decide: impl Fn(&mut App) -> SaveOutcome + 'static) -> Self {
        self.on_save = SaveOutcome::Decided(Rc::new(decide));
        self
    }

    /// How many times the item was removed from a pane.
    pub fn closed(&self) -> Rc<Cell<usize>> {
        self.closed.clone()
    }

    /// How many times the item stopped being its pane's active item.
    pub fn deactivated(&self) -> Rc<Cell<usize>> {
        self.deactivated.clone()
    }

    /// How many times a save ran, whatever its outcome.
    pub fn saved(&self) -> Rc<Cell<usize>> {
        self.saved.clone()
    }
}

impl EventEmitter<ItemEvent> for FakeItem {}

impl Focusable for FakeItem {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for FakeItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .track_focus(&self.focus_handle)
            .child(self.title.clone())
    }
}

impl Item for FakeItem {
    type Event = ItemEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        f(*event)
    }

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title.clone()
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        self.buffer_kind
    }

    fn active_project_path(&self, _: &App) -> Option<ProjectPath> {
        self.project_path.clone()
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        self.major_mode.clone()
    }

    fn minor_modes(&self, _: &App) -> Vec<ModeName> {
        self.minor_modes.clone()
    }

    fn can_split(&self) -> bool {
        self.can_split
    }

    fn deactivated(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.deactivated.set(self.deactivated.get() + 1);
    }

    fn on_removed(&self, _: &mut Context<Self>) {
        self.closed.set(self.closed.get() + 1);
    }

    fn is_dirty(&self, _: &App) -> bool {
        self.dirty.get()
    }

    fn can_save(&self, _: &App) -> bool {
        true
    }

    fn save(
        &mut self,
        _: SaveOptions,
        _: Entity<Project>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        self.saved.set(self.saved.get() + 1);
        if let Some(save) = self.save_with.clone() {
            return save(cx);
        }
        let mut outcome = self.on_save.clone();
        while let SaveOutcome::Decided(decide) = outcome {
            outcome = decide(cx);
        }
        match outcome {
            SaveOutcome::Saved => {
                self.dirty.set(false);
                Task::ready(Ok(()))
            }
            SaveOutcome::LeavesDirty => Task::ready(Ok(())),
            SaveOutcome::Fails(message) => Task::ready(Err(anyhow!(message))),
            SaveOutcome::Decided(_) => unreachable!("decided outcomes are resolved above"),
        }
    }
}
