//! The diagram tab: [`DiagramView`], a workspace item showing one diagram of a task on a canvas.
//! It loads the diagram through the [`DiagramStore`], makes it the store's active diagram, and
//! paints it at a [`ViewportTransform`] with the per-box [`Decorations`] other parts of diagrams
//! fill. Painting is in [`crate::paint`].
//!
//! The view pans and zooms: the scroll wheel pans, with control or command it zooms, a pinch
//! zooms, a drag on empty canvas pans, and the `diagram` pan, zoom and fit actions work while the
//! tab has focus. A zoom keeps the diagram point under the pointer where it is. The pure steps are
//! [`zoom_at`], [`pan_by`] and [`fit`]. Where the view is, is kept per user and restored when the
//! tab opens again, see [`crate::view_state`].
//!
//! Boxes are selected by keyboard (Tab, the arrows, following arrows, parent and first child, see
//! [`crate::select`]) or by a click, which also shows a popover about the box without taking
//! focus. The selected box has an outline. Expand and collapse, auto-layout and the direction are
//! written to the diagram file through the store. A drag on a box moves it on screen and, on the
//! drop, writes its position there with a pin (one atomic write per drop). A drop whose write fails
//! stays on screen with the error and is tried again with the next edit, unless its box is gone
//! from the file, which is reported once and dropped; a change of the file that arrives during a
//! drag is shown after the drop.
//!
//! Notes: `diagram: add note` writes the selected box's note (see [`notes_commands`]) and
//! `diagram: show notes` lists the diagram's notes beside the canvas; a box's badge shows its
//! count.
//!
//! Search (`diagram: search boxes`, see [`crate::search`]) selects the boxes whose title, kind,
//! path or note match, and the minimap (`diagram: toggle minimap`, see [`crate::minimap`]) shows
//! the whole diagram small in a corner and pans the canvas on a click.
//!
//! Bound code is watched and resolved live, and boxes are rebound, in [`stale`].
//!
//! Focus mode (RET on the selected box, or a double click on a box) shows the box's code and note
//! beside the canvas, which narrows to a strip of the box and its neighbors; see [`crate::focus`].
//!
//! A tab is saved as its task id and diagram slug, and restores from them while `diagram.enabled`
//! is true. Nothing opens a tab while it is false.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_diagram_model::layout::{Point, Rect};
use bongos_diagram_model::nav::NavDirection;
use bongos_diagram_model::{Diagram, Direction};
use bongos_minibuffer::{Candidate, Outcome, Session, Source};
use bongos_review_model::{Clock, SystemClock};
use bongos_work::WorkStore;
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels,
    ScrollWheelEvent, ShapedLine, SharedString, Size, Subscription, Task, WeakEntity, Window,
    canvas, div, point, prelude::*, px,
};
use project::Project;
use settings::Settings as _;
use theme::ActiveTheme as _;
use workspace::item::{Item, ItemEvent, SerializableItem};
use workspace::{ItemId, Workspace, WorkspaceId};

use crate::DiagramSettings;
use crate::actions::{
    AcceptProposals, AcceptSuggestion, AddNote, AutoLayout, ClearSelection, Close, Collapse,
    CollapseAll, Expand, ExpandAll, Fit, FitSelection, FollowEdgeIn, FollowEdgeOut, NextSuggestion,
    PanDown, PanLargeDown, PanLargeLeft, PanLargeRight, PanLargeUp, PanLeft, PanRight, PanUp,
    PreviousSuggestion, SearchBoxes, SelectDown, SelectFirstChild, SelectLeft, SelectNextBox,
    SelectParent, SelectPreviousBox, SelectRight, SelectUp, ShowNotes, ToggleDirection,
    ToggleMinimap, ToggleSuggestions, ZoomIn, ZoomOut,
};
use crate::layout_run::{direction_of, flipped, layout_edits};
use crate::notes::DiagramNotes;
use crate::paint::{self, CanvasScene, Decoration, Decorations, PaintPlan, ViewportTransform};
use crate::proposals::{self, ProposalState};
use crate::select::{self, BoxSummary, EdgeChoice, Follow, Move, Placed};
use crate::store::disk::WriteFailure;
use crate::store::edit::DiagramEdit;
use crate::store::{ActiveDiagram, DiagramEvent, DiagramStore, PendingEdit};
use crate::suggest::ghost::{self, GhostState};
use crate::text_cache::{TextCache, zoom_bucket};
use crate::view_state::{self, SAVE_DEBOUNCE};
use settings::DiagramReviewClickMode as ClickMode;

/// The smallest and largest zoom.
pub const MIN_ZOOM: f64 = 0.05;
pub const MAX_ZOOM: f64 = 8.0;
/// How far a pan action moves the view, in pixels, and how far its large variant does.
pub const PAN_STEP: f64 = 48.0;
pub const PAN_LARGE_STEP: f64 = 480.0;
/// The factor a zoom action multiplies the zoom by.
pub const ZOOM_STEP: f64 = 1.2;
/// The room [`fit`] leaves around the boxes, in pixels.
pub const FIT_MARGIN: f64 = 24.0;
/// How far the pointer moves with the button down on a box, in pixels, before the box is dragged.
pub const DRAG_THRESHOLD: f32 = 3.0;
/// The room between a box and its popover, in pixels.
const POPOVER_GAP: f32 = 6.0;
/// The actions the tab handles while it has focus, by name.
pub const CANVAS_ACTIONS: &[&str] = &[
    "diagram::PanLeft",
    "diagram::PanRight",
    "diagram::PanUp",
    "diagram::PanDown",
    "diagram::PanLargeLeft",
    "diagram::PanLargeRight",
    "diagram::PanLargeUp",
    "diagram::PanLargeDown",
    "diagram::ZoomIn",
    "diagram::ZoomOut",
    "diagram::Fit",
    "diagram::SelectNextBox",
    "diagram::SelectPreviousBox",
    "diagram::SelectUp",
    "diagram::SelectDown",
    "diagram::SelectLeft",
    "diagram::SelectRight",
    "diagram::FollowEdgeOut",
    "diagram::FollowEdgeIn",
    "diagram::SelectParent",
    "diagram::SelectFirstChild",
    "diagram::Expand",
    "diagram::Collapse",
    "diagram::ExpandAll",
    "diagram::CollapseAll",
    "diagram::FitSelection",
    "diagram::AutoLayout",
    "diagram::ToggleDirection",
    "diagram::ClearSelection",
    "diagram::Close",
    "diagram::AddNote",
    "diagram::ShowNotes",
    "diagram::SearchBoxes",
    "diagram::ToggleMinimap",
    "diagram::OpenCode",
    "diagram::OpenDiff",
    "diagram::AcceptProposals",
    "diagram::AcceptSuggestion",
    "diagram::NextSuggestion",
    "diagram::PreviousSuggestion",
    "diagram::ToggleSuggestions",
];

/// How many pixels a line of the scroll wheel is.
const LINE_PIXELS: f32 = 20.0;
/// The zoom factor of a pixel of the scroll wheel with control or command held, as an exponent.
const WHEEL_ZOOM_PER_PIXEL: f64 = 0.01;

/// `zoom` held between [`MIN_ZOOM`] and [`MAX_ZOOM`]; 1 when it is not a number.
pub fn clamp_zoom(zoom: f64) -> f64 {
    if zoom.is_finite() {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

/// `transform` zoomed by `factor`, keeping the diagram point under `anchor` (a point of the
/// canvas, in pixels from its top-left corner) where it is.
pub fn zoom_at(
    transform: &ViewportTransform,
    anchor: gpui::Point<Pixels>,
    factor: f64,
) -> ViewportTransform {
    if !(factor.is_finite() && factor > 0.0) {
        return *transform;
    }
    let zoom = clamp_zoom(transform.zoom * factor);
    let (x, y) = (f64::from(anchor.x), f64::from(anchor.y));
    ViewportTransform::new(
        Point::new(
            transform.pan.x + x / transform.zoom - x / zoom,
            transform.pan.y + y / transform.zoom - y / zoom,
        ),
        zoom,
    )
}

/// `transform` with the viewport moved by `dx` and `dy` pixels, right and down being positive.
pub fn pan_by(transform: &ViewportTransform, dx: f64, dy: f64) -> ViewportTransform {
    ViewportTransform::new(
        Point::new(
            transform.pan.x + dx / transform.zoom,
            transform.pan.y + dy / transform.zoom,
        ),
        transform.zoom,
    )
}

/// The transform that shows all of `bounds` in a canvas of `viewport` size, centered, with
/// [`FIT_MARGIN`] around it, and not larger than actual size. The default for no bounds.
pub fn fit(bounds: Option<Rect>, viewport: Size<Pixels>) -> ViewportTransform {
    let (width, height) = (f64::from(viewport.width), f64::from(viewport.height));
    let Some(bounds) = bounds else {
        return ViewportTransform::default();
    };
    if !(width > 0.0 && height > 0.0) {
        return ViewportTransform::default();
    }
    let room_x = (width - 2.0 * FIT_MARGIN).max(1.0);
    let room_y = (height - 2.0 * FIT_MARGIN).max(1.0);
    let zoom = clamp_zoom(
        (room_x / bounds.width.max(1.0))
            .min(room_y / bounds.height.max(1.0))
            .min(1.0),
    );
    ViewportTransform::new(
        Point::new(
            bounds.x + bounds.width / 2.0 - width / (2.0 * zoom),
            bounds.y + bounds.height / 2.0 - height / (2.0 * zoom),
        ),
        zoom,
    )
}

/// The smallest rectangle holding every box of `scene`.
pub fn scene_bounds(scene: &CanvasScene) -> Option<Rect> {
    let mut boxes = scene.boxes.iter().map(|scene_box| scene_box.rect);
    let first = boxes.next()?;
    let (mut left, mut top) = (first.x, first.y);
    let (mut right, mut bottom) = (first.x + first.width, first.y + first.height);
    for rect in boxes {
        left = left.min(rect.x);
        top = top.min(rect.y);
        right = right.max(rect.x + rect.width);
        bottom = bottom.max(rect.y + rect.height);
    }
    Some(Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    })
}

/// What a diagram tab does: shows a diagram for review, or (in a later version) edits a freeform
/// one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CanvasMode {
    #[default]
    Review,
    Freeform,
}

/// The row a diagram tab is saved as: its task and the diagram's slug.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewRow {
    pub task_id: String,
    pub slug: String,
}

impl ViewRow {
    pub fn new(task_id: impl Into<String>, slug: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            slug: slug.into(),
        }
    }
}

/// The events of a diagram tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiagramViewEvent {
    /// The diagram shown changed.
    Updated,
    /// The tab asks to be closed (`diagram: close`).
    Close,
}

/// What the popover of a clicked box shows: the box, and the start of its note once read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Popover {
    pub summary: BoxSummary,
    pub excerpt: Option<String>,
}

/// Picks one of several arrows for `f` and `B` in place of the minibuffer: the index of the
/// choice, or `None` for no pick.
pub type EdgePicker = Box<dyn FnMut(&[EdgeChoice]) -> Option<usize>>;

/// A press of the left button on a box, which is a click or, once the pointer moves far enough,
/// a drag of the box.
#[derive(Clone, Debug)]
struct BoxPress {
    id: String,
    /// Where the press was, in the window.
    start: gpui::Point<Pixels>,
    /// Where the box was shown when pressed: its top-left corner.
    origin: (f64, f64),
    /// How far the box is dragged, in diagram units.
    offset: (f64, f64),
    moved: bool,
}

/// A box nudged whose write has not gone through: where it is shown.
#[derive(Clone, Copy, Debug)]
struct PlacedBox {
    x: f64,
    y: f64,
    /// Which nudge placed it, so only that nudge's write takes it off.
    generation: u64,
    /// Its write failed, so the next edit tries it again.
    failed: bool,
}

/// See the module documentation.
pub struct DiagramView {
    row: ViewRow,
    task_dir: PathBuf,
    mode: CanvasMode,
    pub(crate) store: Entity<DiagramStore>,
    /// The project the tab is open in; invalid when it has none (a test).
    project: WeakEntity<Project>,
    /// The suggestions shown over the canvas, never in the diagram; see [`crate::suggest::ghost`].
    pub(crate) ghosts: GhostState,
    /// When suggestions are asked for, see [`crate::suggest::schedule`].
    pub(crate) suggest: crate::suggest::schedule::State,
    diagram: Option<Arc<Diagram>>,
    load_error: Option<String>,
    pub(crate) scene: Rc<CanvasScene>,
    transform: ViewportTransform,
    decorations: Rc<Decorations>,
    text_cache: Rc<RefCell<TextCache<ShapedLine>>>,
    focus_handle: FocusHandle,
    /// Where the canvas was last painted, in window coordinates.
    pub(crate) viewport: Rc<Cell<Bounds<Pixels>>>,
    /// Where the last mouse event of a drag that pans was.
    drag: Option<gpui::Point<Pixels>>,
    /// The diagram as shown: the store's, with nudged boxes not written yet and the box being
    /// dragged where they are on screen.
    shown: Option<Arc<Diagram>>,
    selected: Option<String>,
    popover: Option<Popover>,
    popover_read: Option<Task<()>>,
    press: Option<BoxPress>,
    placed: HashMap<String, PlacedBox>,
    generation: u64,
    /// The store changed during a drag; the change is shown after the drop.
    reload_waiting: bool,
    /// Why the last write or layout failed, until one succeeds.
    pub(crate) error: Option<String>,
    /// What the parts of freeform diagrams keep, see [`crate::freeform`].
    pub(crate) freeform: crate::freeform::State,
    edge_picker: Option<EdgePicker>,
    /// What the dated heading of a note reads the date from.
    clock: Arc<dyn Clock>,
    /// The work store that writes a note's manifest entry; the global one when none is set.
    work: Option<Entity<WorkStore>>,
    /// The notes of the diagram that exist, as last read: what the badges and the side list show.
    notes: DiagramNotes,
    /// Whether the side list of the notes shows.
    notes_open: bool,
    notes_read: Option<Task<()>>,
    /// Whether a note is being written; a second `diagram: add note` waits for it to finish.
    note_busy: bool,
    /// Where the cursor was put in the note written last.
    note_cursor: Option<NoteCursor>,
    /// Whether the person moved the view, so a restored one no longer replaces it.
    moved: bool,
    /// Whether the view moved since it was written.
    unsaved: bool,
    /// In focus mode, whether the strip shows instead of the canvas; `None` outside it.
    focus_strip: Option<bool>,
    /// The search over the boxes going on, see [`crate::search`].
    pub(crate) search: Option<crate::search::BoxSearch>,
    /// Whether the minimap shows, see [`crate::minimap`].
    pub(crate) minimap: bool,
    /// Where the minimap was last painted, in window coordinates.
    pub(crate) minimap_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// What a click on a box opens in a review of this task, as saved; `None` leaves it to the
    /// setting, see [`crate::review_clicks`].
    pub(crate) click_mode: Option<settings::DiagramReviewClickMode>,
    /// The mode was set in this tab, so a restored one no longer replaces it.
    pub(crate) click_mode_set: bool,
    /// The write of the mode that came last; the next one waits for it.
    pub(crate) click_save: Task<()>,
    /// What the last click or show in diagram said, until the next one.
    pub(crate) notice: Option<String>,
    /// A box clicked in a review, whose click acts once the window is at hand.
    pub(crate) pending_click: Option<String>,
    /// The agent proposal next to the canvas, see [`crate::proposals`].
    proposal: ProposalState,
    proposal_read: Option<Task<()>>,
    save: Option<Task<()>>,
    /// The live state of the boxes' bindings and the watch of their files.
    stale: stale::Tracker,
    _load: Task<()>,
    _restore: Task<()>,
    _store_subscription: Subscription,
    _theme_subscription: Subscription,
    _settings_subscription: Subscription,
    /// Makes this tab's diagram the active one when the tab gets the keyboard.
    _focus_subscription: Option<Subscription>,
}

impl EventEmitter<DiagramViewEvent> for DiagramView {}

impl Focusable for DiagramView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The directory of the task `task_id`, when the work store knows it.
pub fn task_dir_of(task_id: &str, cx: &App) -> Option<PathBuf> {
    let work = bongos_work::WorkStore::global(cx)?;
    let tree = work.read(cx).snapshot()?;
    Some(tree.task_by_id(task_id)?.dir.clone())
}

impl DiagramView {
    /// A tab on the diagram `row.slug` of the task in `task_dir`, loaded through `store`, which it
    /// makes the active diagram, open in `project`.
    pub fn new(
        row: ViewRow,
        task_dir: PathBuf,
        store: Entity<DiagramStore>,
        project: WeakEntity<Project>,
        cx: &mut Context<Self>,
    ) -> Self {
        let ours = ActiveDiagram {
            task_id: row.task_id.clone(),
            task_dir: task_dir.clone(),
            slug: row.slug.clone(),
        };
        let view_id = cx.entity_id();
        let (load, state_path) = store.update(cx, |store, cx| {
            store.attach_view(view_id, ours);
            let state_path = view_state::state_path(&store.state_dir(), &row.task_id);
            (store.load(&task_dir, &row.slug, cx), state_path)
        });
        let load = cx.spawn(async move |this, cx| {
            let loaded = load.await;
            this.update(cx, |this, cx| match loaded {
                Ok(diagram) => this.show(Some(diagram), cx),
                Err(error) => {
                    log::warn!("could not load the diagram {}: {error}", this.row.slug);
                    this.load_error = Some(error.to_string());
                    cx.notify();
                }
            })
            .ok();
        });
        let restore = cx.spawn({
            let (path, slug) = (state_path, row.slug.clone());
            async move |this, cx| {
                let (saved, click_mode) = cx
                    .background_spawn(async move {
                        let mut state = view_state::read(&path);
                        let saved = state.diagrams.remove(&slug).unwrap_or_default();
                        (saved, state.review_click_mode)
                    })
                    .await;
                this.update(cx, |this, cx| {
                    if !this.click_mode_set {
                        this.click_mode = click_mode;
                    }
                    if !this.moved {
                        this.transform = saved.transform();
                    }
                    this.minimap = saved
                        .minimap
                        .unwrap_or_else(|| DiagramSettings::get_global(cx).minimap);
                    cx.notify();
                })
                .ok();
            }
        });
        let subscription = cx.subscribe(&store, |this, store, event: &DiagramEvent, cx| {
            let DiagramEvent::Changed { task_dir } = event;
            if *task_dir != this.task_dir {
                return;
            }
            // An edit, from this tab or another, dismisses the suggestions shown and cancels the
            // one being asked for. A change of the task that leaves the diagram as it is (a file
            // listed, a note) cancels nothing: a reply that no longer fits is not shown anyway.
            this.clear_ghosts(cx);
            let edited = store
                .read(cx)
                .diagram(&this.task_dir, &this.row.slug)
                .as_deref()
                != this.diagram.as_deref();
            if edited {
                crate::suggest::schedule::cancel(this, cx);
            }
            if this.press.is_some() {
                // Never move a box under the pointer: the change shows after the drop.
                this.reload_waiting = true;
                return;
            }
            crate::freeform::commit::settle(this, store.read(cx));
            let diagram = store.read(cx).diagram(&this.task_dir, &this.row.slug);
            // A diagram that is gone from the store leaves the view empty, but a load that
            // has not finished (or has failed) has nothing to clear.
            if diagram.is_some() || this.diagram.is_some() {
                // The canvas can be the same while a note changed (an agent annotated a box),
                // and the badges read the notes.
                let same =
                    diagram.as_ref().map(Arc::as_ptr) == this.diagram.as_ref().map(Arc::as_ptr);
                this.show(diagram, cx);
                if same {
                    this.read_notes(cx);
                }
                this.read_proposal(cx);
            }
        });
        let theme_subscription = cx.observe_global::<theme::GlobalTheme>(|this, cx| {
            // Shaped titles carry the colors of the theme they were shaped in.
            this.text_cache.borrow_mut().clear();
            cx.notify();
        });
        let settings_subscription = cx.observe_global::<settings::SettingsStore>(|this, cx| {
            this.choose_mode(cx);
        });
        cx.on_release(move |this, cx| {
            crate::suggest::schedule::cancel(this, cx);
            this.store.update(cx, |store, _| store.detach_view(view_id));
            if this.unsaved {
                this.write_state(cx);
            }
        })
        .detach();
        Self {
            row,
            task_dir,
            mode: CanvasMode::Review,
            store,
            project,
            ghosts: GhostState::default(),
            suggest: crate::suggest::schedule::State::opened(cx),
            diagram: None,
            load_error: None,
            scene: Rc::new(CanvasScene::default()),
            transform: ViewportTransform::default(),
            decorations: Rc::new(Decorations::new()),
            text_cache: Rc::new(RefCell::new(TextCache::default())),
            focus_handle: cx.focus_handle(),
            viewport: Rc::new(Cell::new(Bounds::default())),
            drag: None,
            shown: None,
            selected: None,
            popover: None,
            popover_read: None,
            press: None,
            placed: HashMap::new(),
            generation: 0,
            reload_waiting: false,
            error: None,
            freeform: crate::freeform::State::default(),
            edge_picker: None,
            clock: Arc::new(SystemClock),
            work: None,
            notes: DiagramNotes::default(),
            notes_open: false,
            notes_read: None,
            note_busy: false,
            note_cursor: None,
            moved: false,
            unsaved: false,
            focus_strip: None,
            search: None,
            minimap: DiagramSettings::get_global(cx).minimap,
            minimap_bounds: Rc::new(Cell::new(Bounds::default())),
            click_mode: None,
            click_mode_set: false,
            click_save: Task::ready(()),
            notice: None,
            pending_click: None,
            proposal: ProposalState::None,
            proposal_read: None,
            save: None,
            stale: stale::Tracker::new(),
            _load: load,
            _restore: restore,
            _store_subscription: subscription,
            _theme_subscription: theme_subscription,
            _settings_subscription: settings_subscription,
            _focus_subscription: None,
        }
    }

    /// The tab saved as `row`, its task in `task_dir` (`None` when the work store does not know
    /// the task), open in `project`. Refused while `diagram.enabled` is false.
    pub fn from_row(
        row: &ViewRow,
        task_dir: Option<PathBuf>,
        store: Entity<DiagramStore>,
        project: WeakEntity<Project>,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        anyhow::ensure!(
            DiagramSettings::get_global(cx).enabled,
            "Diagrams are off (diagram.enabled)"
        );
        let task_dir = task_dir.with_context(|| format!("no task {}", row.task_id))?;
        let row = row.clone();
        let view = cx.new(|cx| Self::new(row, task_dir, store, project, cx));
        crate::review_artifacts::follow_head(&view, cx);
        Ok(view)
    }

    /// The tab saved as `item_id` of the workspace `workspace_id`, its task's directory found by
    /// `task_dir_for`.
    pub(crate) fn restore(
        project: Entity<Project>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        task_dir_for: impl Fn(&str, &App) -> Option<PathBuf> + 'static,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let db = persistence::DiagramViewDb::global(cx);
        window.spawn(cx, async move |cx| {
            let (task_id, slug) = db
                .get_view(item_id, workspace_id)?
                .context("no saved diagram tab")?;
            let row = ViewRow { task_id, slug };
            cx.update(|_, cx| {
                let fs = project.read(cx).fs().clone();
                let store = DiagramStore::install(fs, cx);
                let task_dir = task_dir_for(&row.task_id, cx);
                Self::from_row(&row, task_dir, store, project.downgrade(), cx)
            })?
        })
    }

    /// The row this tab is saved as.
    pub fn row(&self) -> ViewRow {
        self.row.clone()
    }

    /// The project the tab is open in.
    pub fn project(&self) -> &WeakEntity<Project> {
        &self.project
    }

    pub fn task_dir(&self) -> &PathBuf {
        &self.task_dir
    }

    pub fn mode(&self) -> CanvasMode {
        self.mode
    }

    /// Chooses the mode: freeform when the file says `kind: freeform` and `diagram.freeform` is
    /// on, else review, which is read-only for a freeform file.
    fn choose_mode(&mut self, cx: &mut Context<Self>) {
        let freeform = self
            .diagram
            .as_ref()
            .is_some_and(|diagram| diagram.is_freeform())
            && DiagramSettings::get_global(cx).freeform;
        let mode = if freeform {
            CanvasMode::Freeform
        } else {
            CanvasMode::Review
        };
        if mode != self.mode {
            self.mode = mode;
            cx.notify();
        }
    }

    /// The diagram shown, once loaded.
    pub fn diagram(&self) -> Option<&Arc<Diagram>> {
        self.diagram.as_ref()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn scene(&self) -> &CanvasScene {
        &self.scene
    }

    pub fn transform(&self) -> ViewportTransform {
        self.transform
    }

    /// Moves the view to `transform`, paints it and keeps it for the next time the tab opens.
    pub fn set_transform(&mut self, transform: ViewportTransform, cx: &mut Context<Self>) {
        self.moved = true;
        if transform == self.transform {
            return;
        }
        self.transform = transform;
        if self.mode == CanvasMode::Freeform {
            crate::freeform::title_edit::on_transform(self, cx);
        }
        self.unsaved = true;
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            this.update(cx, |this, cx| this.write_state(cx)).ok();
        }));
        cx.notify();
    }

    /// The per-user view state file of this tab's task.
    pub fn state_file(&self, cx: &App) -> PathBuf {
        view_state::state_path(&self.store.read(cx).state_dir(), &self.row.task_id)
    }

    /// In focus mode, whether the strip shows instead of the canvas; `None` outside it.
    pub fn focus_strip(&self) -> Option<bool> {
        self.focus_strip
    }

    /// Enters (`Some`, with whether the strip shows) or leaves (`None`) focus mode's look.
    pub fn set_focus_strip(&mut self, strip: Option<bool>, cx: &mut Context<Self>) {
        if self.focus_strip != strip {
            self.focus_strip = strip;
            cx.notify();
        }
    }

    /// Writes where the view is to the state file, on a background thread.
    fn write_state(&mut self, cx: &mut App) {
        self.unsaved = false;
        let path = view_state::state_path(&self.store.read(cx).state_dir(), &self.row.task_id);
        let (slug, transform) = (self.row.slug.clone(), self.transform);
        cx.background_spawn(async move {
            if let Err(error) = view_state::write(&path, &slug, &transform) {
                log::warn!("could not write the view state {}: {error}", path.display());
            }
        })
        .detach();
    }

    /// Where the pointer at `position` (in the window) is on the canvas.
    fn on_canvas(&self, position: gpui::Point<Pixels>) -> gpui::Point<Pixels> {
        position - self.viewport.get().origin
    }

    /// The pan actions: moves the view `count` steps (or large steps) toward (`dx`, `dy`).
    fn pan_step(
        &mut self,
        dx: f64,
        dy: f64,
        large: bool,
        count: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let step =
            if large { PAN_LARGE_STEP } else { PAN_STEP } * f64::from(count.unwrap_or(1).max(1));
        self.set_transform(pan_by(&self.transform, dx * step, dy * step), cx);
    }

    /// The zoom actions: zooms `count` steps about the selected box while it is in view, else
    /// about the center of the canvas.
    fn zoom_step(&mut self, zoom_in: bool, count: Option<u32>, cx: &mut Context<Self>) {
        let size = self.viewport.get().size;
        let mut center = point(size.width / 2.0, size.height / 2.0);
        if let Some(rect) = self.selected_rect() {
            let anchor = self.transform.to_screen(rect.center());
            if anchor.x >= px(0.0)
                && anchor.y >= px(0.0)
                && anchor.x <= size.width
                && anchor.y <= size.height
            {
                center = anchor;
            }
        }
        let mut factor = ZOOM_STEP.powi(count.unwrap_or(1).max(1) as i32);
        if !zoom_in {
            factor = 1.0 / factor;
        }
        self.set_transform(zoom_at(&self.transform, center, factor), cx);
    }

    /// Zooms and pans so every box shows.
    pub fn fit_all(&mut self, cx: &mut Context<Self>) {
        let size = self.viewport.get().size;
        self.set_transform(fit(scene_bounds(&self.scene), size), cx);
    }

    /// The scroll wheel pans; with control or command it zooms about the pointer.
    pub fn on_scroll(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let delta = event.delta.pixel_delta(px(LINE_PIXELS));
        if event.modifiers.control || event.modifiers.platform {
            let factor = (f64::from(delta.y) * WHEEL_ZOOM_PER_PIXEL).exp();
            let anchor = self.on_canvas(event.position);
            self.set_transform(zoom_at(&self.transform, anchor, factor), cx);
        } else {
            let (dx, dy) = (f64::from(delta.x), f64::from(delta.y));
            self.set_transform(pan_by(&self.transform, -dx, -dy), cx);
        }
    }

    /// A pinch zooms about the pointer.
    pub fn on_pinch(&mut self, event: &PinchEvent, cx: &mut Context<Self>) {
        let anchor = self.on_canvas(event.position);
        self.set_transform(
            zoom_at(&self.transform, anchor, 1.0 + f64::from(event.delta)),
            cx,
        );
    }

    /// The box under `position` (in the window), the innermost when boxes overlap.
    pub fn box_at(&self, position: gpui::Point<Pixels>) -> Option<String> {
        let on_canvas = self.on_canvas(position);
        let world = Point::new(
            self.transform.pan.x + f64::from(on_canvas.x) / self.transform.zoom,
            self.transform.pan.y + f64::from(on_canvas.y) / self.transform.zoom,
        );
        // Groups come first in the scene, so the last box found is the innermost.
        self.scene
            .boxes
            .iter()
            .rev()
            .find(|scene_box| {
                let rect = &scene_box.rect;
                world.x >= rect.x
                    && world.x <= rect.x + rect.width
                    && world.y >= rect.y
                    && world.y <= rect.y + rect.height
            })
            .map(|scene_box| scene_box.id.to_string())
    }

    /// A press of the left button on a box starts a click or a drag of the box. A press on empty
    /// canvas, or the middle button anywhere, starts a drag that pans.
    pub fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode == CanvasMode::Freeform
            && event.button == MouseButton::Left
            && (crate::freeform::tools::pan_with_space(self, event, cx)
                || crate::freeform::pointer::press(self, event, window, cx))
        {
            return;
        }
        if let Some(press) = self.press.take() {
            self.finish_press(press, cx);
        }
        if event.button == MouseButton::Left
            && let Some(id) = self.box_at(event.position)
        {
            let origin = self
                .rect_of(&id)
                .map_or((0.0, 0.0), |rect| (rect.x, rect.y));
            self.press = Some(BoxPress {
                id,
                start: event.position,
                origin,
                offset: (0.0, 0.0),
                moved: false,
            });
            return;
        }
        self.close_popover();
        self.drag = Some(event.position);
        cx.notify();
    }

    pub fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if self.mode == CanvasMode::Freeform && crate::freeform::pointer::drag(self, event, cx) {
            return;
        }
        if self.press.is_some() {
            if event.pressed_button.is_none() {
                if let Some(press) = self.press.take() {
                    self.finish_press(press, cx);
                }
                return;
            }
            let zoom = self.transform.zoom;
            let Some(press) = self.press.as_mut() else {
                return;
            };
            let delta = event.position - press.start;
            let threshold = px(DRAG_THRESHOLD);
            if !press.moved && delta.x.abs() < threshold && delta.y.abs() < threshold {
                return;
            }
            press.moved = true;
            press.offset = (f64::from(delta.x) / zoom, f64::from(delta.y) / zoom);
            self.close_popover();
            self.rebuild(cx);
            return;
        }
        let Some(last) = self.drag else {
            return;
        };
        if event.pressed_button.is_none() {
            self.drag = None;
            return;
        }
        let delta = event.position - last;
        self.drag = Some(event.position);
        let (dx, dy) = (f64::from(delta.x), f64::from(delta.y));
        self.set_transform(pan_by(&self.transform, -dx, -dy), cx);
    }

    pub fn on_mouse_up(
        &mut self,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.mode == CanvasMode::Freeform
            && crate::freeform::pointer::release(self, event, window, cx)
        {
            return;
        }
        if let Some(press) = self.press.take() {
            self.finish_press(press, cx);
        }
        if self.drag.take().is_some() {
            cx.notify();
        }
    }

    /// Ends a press on a box: a drag is dropped (and written as a nudge), anything else is a
    /// click that selects the box and shows its popover. A change of the file that came during
    /// the press shows now.
    fn finish_press(&mut self, press: BoxPress, cx: &mut Context<Self>) {
        if press.moved {
            self.drop_box(&press, cx);
        } else {
            self.select_box(Some(press.id.clone()), false, cx);
            if crate::review_clicks::in_review(&self.row.task_id, cx) {
                self.pending_click = Some(press.id.clone());
            } else {
                self.open_popover(&press.id, cx);
            }
        }
        if std::mem::take(&mut self.reload_waiting) {
            let diagram = self.store.read(cx).diagram(&self.task_dir, &self.row.slug);
            if diagram.is_some() || self.diagram.is_some() {
                self.show(diagram, cx);
            }
        }
        self.rebuild(cx);
    }

    /// Writes a dropped box where it was dropped: its position (not how far it moved, so a change
    /// of the file meanwhile or a retry cannot put it anywhere else) and a pin, in one write. It is
    /// shown there until the write goes through, and kept there when it fails.
    fn drop_box(&mut self, press: &BoxPress, cx: &mut Context<Self>) {
        if press.offset.0.round() == 0.0 && press.offset.1.round() == 0.0 {
            return;
        }
        let x = (press.origin.0 + press.offset.0).round() as i64;
        let y = (press.origin.1 + press.offset.1).round() as i64;
        self.generation += 1;
        let generation = self.generation;
        self.placed.insert(
            press.id.clone(),
            PlacedBox {
                x: x as f64,
                y: y as f64,
                generation,
                failed: false,
            },
        );
        self.select_box(Some(press.id.clone()), false, cx);
        let id = press.id.clone();
        self.submit(
            vec![
                DiagramEdit::MoveTo {
                    id: id.clone(),
                    x,
                    y,
                },
                DiagramEdit::SetPinned {
                    id: id.clone(),
                    pinned: true,
                },
            ],
            Some((id, generation)),
            cx,
        );
    }

    /// Writes `edits` through the store. Edits that failed before are tried again first, in
    /// order. `nudge` is the box and generation of a dropped box, taken off the screen overlay
    /// once written.
    fn submit(
        &mut self,
        edits: Vec<DiagramEdit>,
        nudge: Option<(String, u64)>,
        cx: &mut Context<Self>,
    ) {
        let (task_dir, slug) = (self.task_dir.clone(), self.row.slug.clone());
        let retrying: Vec<(String, u64)> = self
            .placed
            .iter()
            .filter(|(_, placed)| placed.failed)
            .map(|(id, placed)| (id.clone(), placed.generation))
            .collect();
        let (retry, write) = self.store.update(cx, |store, cx| {
            let pending = store.pending(&task_dir).to_vec();
            let retry =
                (!pending.is_empty()).then(|| (pending, store.retry_pending(&task_dir, cx)));
            (retry, store.edit(&task_dir, &slug, edits, cx))
        });
        cx.spawn(async move |this, cx| {
            let retried = match retry {
                Some((pending, retry)) => Some((pending, retry.await)),
                None => None,
            };
            let written = write.await;
            this.update(cx, |this, cx| {
                this.finish_write(retrying, retried, written, nudge, cx)
            })
            .ok();
        })
        .detach();
    }

    fn finish_write(
        &mut self,
        retrying: Vec<(String, u64)>,
        retried: Option<(Vec<PendingEdit>, Vec<Result<Arc<Diagram>, WriteFailure>>)>,
        written: Result<Arc<Diagram>, WriteFailure>,
        nudge: Option<(String, u64)>,
        cx: &mut Context<Self>,
    ) {
        let mut failure = None;
        if let Some((pending, results)) = retried {
            // Whether the last retry of each dropped box settled it: written, or dropped by the
            // store because the edit no longer fits the file. Either way its overlay goes.
            let mut settled: HashMap<String, bool> = HashMap::new();
            for (pending, result) in pending.iter().zip(&results) {
                let done = !matches!(result, Err(error) if !matches!(error, WriteFailure::Edit(_)));
                if pending.slug == self.row.slug {
                    for edit in &pending.edits {
                        if let DiagramEdit::MoveTo { id, .. } = edit {
                            settled.insert(id.clone(), done);
                        }
                    }
                }
            }
            for (id, generation) in retrying {
                if settled.get(&id) == Some(&true)
                    && self
                        .placed
                        .get(&id)
                        .is_some_and(|placed| placed.generation == generation)
                {
                    self.placed.remove(&id);
                }
            }
            failure = results.into_iter().find_map(Result::err);
        }
        let ours = |placed: &PlacedBox| Some(placed.generation) == nudge.as_ref().map(|n| n.1);
        let nudged = nudge.as_ref().map(|(id, _)| id.as_str());
        match written {
            Ok(_) => {
                if let Some(id) = nudged
                    && self.placed.get(id).is_some_and(ours)
                {
                    self.placed.remove(id);
                }
            }
            Err(error) => {
                if let Some(id) = nudged
                    && let Some(placed) = self.placed.get_mut(id)
                    && ours(placed)
                {
                    // An edit that does not fit the file is dropped, not tried again.
                    if matches!(error, WriteFailure::Edit(_)) {
                        self.placed.remove(id);
                    } else {
                        placed.failed = true;
                    }
                }
                failure = Some(error);
            }
        }
        self.error = failure.map(|error| match error {
            WriteFailure::Edit(_) => format!("Could not save the diagram: {error}"),
            _ => format!(
                "Could not save the diagram: {error}. The change stays and is tried again with the next edit"
            ),
        });
        self.rebuild(cx);
    }

    /// Why the last write or layout failed, until one succeeds.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether a box is being dragged.
    pub fn is_dragging_box(&self) -> bool {
        self.press.as_ref().is_some_and(|press| press.moved)
    }

    /// The diagram as shown: the store's, with nudges not written yet and a dragged box where
    /// they are on screen.
    pub fn shown(&self) -> Option<&Arc<Diagram>> {
        self.shown.as_ref()
    }

    /// The selected box.
    pub fn selected(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// The popover of the box clicked last, while it shows.
    pub fn popover(&self) -> Option<&Popover> {
        self.popover.as_ref()
    }

    /// Lets `picker` choose among several arrows for `f` and `B` instead of the minibuffer.
    pub fn set_edge_picker(&mut self, picker: Option<EdgePicker>) {
        self.edge_picker = picker;
    }

    /// Where the box `id` is shown.
    fn rect_of(&self, id: &str) -> Option<Rect> {
        self.scene
            .boxes
            .iter()
            .find(|scene_box| scene_box.id.as_ref() == id)
            .map(|scene_box| scene_box.rect)
    }

    /// A point inside the box `id` on screen, as last painted.
    #[cfg(test)]
    pub(crate) fn screen_point_in(&self, id: &str) -> Option<gpui::Point<Pixels>> {
        let rect = self.rect_of(id)?;
        let on_canvas = self
            .transform()
            .to_screen(bongos_diagram_model::layout::Point::new(
                rect.x + 10.0,
                rect.y + 10.0,
            ));
        Some(self.viewport.get().origin + on_canvas)
    }

    fn selected_rect(&self) -> Option<Rect> {
        self.rect_of(self.selected.as_deref()?)
    }

    /// Selects `id` (or nothing) and outlines it. With `reveal` the view moves to show it.
    pub fn select_box(&mut self, id: Option<String>, reveal: bool, cx: &mut Context<Self>) {
        if self.popover.as_ref().map(|popover| &popover.summary.id) != id.as_ref() {
            self.close_popover();
        }
        if self.selected != id {
            let decorations = Rc::make_mut(&mut self.decorations);
            if let Some(old) = self.selected.take()
                && let Some(decoration) = decorations.get_mut(&old)
            {
                decoration.selected = false;
                if *decoration == Decoration::default() {
                    decorations.remove(&old);
                }
            }
            if let Some(new) = &id {
                decorations.entry(new.clone()).or_default().selected = true;
            }
            self.selected = id;
            // Suggestions are about the selection they were made for.
            self.ghosts.clear();
            crate::suggest::schedule::selection_changed(self, cx);
        }
        if reveal {
            self.reveal_selected(cx);
        }
        cx.notify();
    }

    /// Moves the view so the selected box shows, when it is not wholly in view.
    fn reveal_selected(&mut self, cx: &mut Context<Self>) {
        let size = self.viewport.get().size;
        let Some(rect) = self.selected_rect() else {
            return;
        };
        if size.width <= px(0.0) || size.height <= px(0.0) {
            return;
        }
        let visible = self.transform.visible(size);
        if visible.contains(&rect) {
            return;
        }
        let zoom = self.transform.zoom;
        let center = rect.center();
        let pan = Point::new(
            center.x - f64::from(size.width) / (2.0 * zoom),
            center.y - f64::from(size.height) / (2.0 * zoom),
        );
        self.set_transform(ViewportTransform::new(pan, zoom), cx);
    }

    /// A selection command, `count` times: from the selected box, or from the first box when
    /// nothing is selected.
    pub fn move_selection(&mut self, step: Move, count: Option<u32>, cx: &mut Context<Self>) {
        let Some(shown) = self.shown.clone() else {
            return;
        };
        let mut current = self.selected.clone();
        let mut step = step;
        if current.is_none() && !matches!(step, Move::Next | Move::Previous) {
            step = Move::Next;
        }
        for _ in 0..count.unwrap_or(1).max(1) {
            match select::step(&shown, current.as_deref(), step) {
                Some(next) => current = Some(next),
                None => break,
            }
        }
        if current.is_some() {
            self.select_box(current, true, cx);
        }
    }

    /// `f` (`out`) and `B`: follows the arrow out of or into the selected box. With several, the
    /// person picks one: through the picker set with [`Self::set_edge_picker`], else in the
    /// minibuffer.
    pub fn follow_edge(
        &mut self,
        out: bool,
        count: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.shown.clone() else {
            return;
        };
        let mut current = self.selected.clone();
        for _ in 0..count.unwrap_or(1).max(1) {
            let Some(from) = current.clone() else {
                break;
            };
            match select::follow(&shown, &from, out) {
                Follow::Nowhere => break,
                Follow::One(target) => current = Some(target),
                Follow::Several(choices) => {
                    if current != self.selected {
                        self.select_box(current, true, cx);
                    }
                    self.pick_edge(choices, window, cx);
                    return;
                }
            }
        }
        if current != self.selected {
            self.select_box(current, true, cx);
        }
    }

    fn pick_edge(&mut self, choices: Vec<EdgeChoice>, window: &mut Window, cx: &mut Context<Self>) {
        self.pick_among(choices, "Follow arrow: ", window, cx);
    }

    /// Selects one of `choices` (the box each leads to), asking in the minibuffer with `prompt`, or
    /// through the picker a test supplies.
    pub(crate) fn pick_among(
        &mut self,
        choices: Vec<EdgeChoice>,
        prompt: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pick_with(
            choices,
            prompt,
            |this, target, _window, cx| this.select_box(Some(target), true, cx),
            window,
            cx,
        );
    }

    /// Asks which of `choices` and hands the `target` of the pick to `on_pick`, in the minibuffer
    /// with `prompt`, or through the picker a test supplies.
    pub(crate) fn pick_with(
        &mut self,
        choices: Vec<EdgeChoice>,
        prompt: &str,
        on_pick: impl Fn(&mut Self, String, &mut Window, &mut Context<Self>) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(picker) = &mut self.edge_picker {
            if let Some(choice) = picker(&choices).and_then(|index| choices.get(index)) {
                on_pick(self, choice.target.clone(), window, cx);
            }
            return;
        }
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let this = cx.entity().downgrade();
        let candidates = choices
            .iter()
            .enumerate()
            .map(|(index, choice)| Candidate::new(choice.label.clone(), index))
            .collect();
        let session = Session::completing_read("diagram", prompt.to_string())
            .source(Source::Fixed(candidates))
            .no_history()
            .on_confirm(move |outcome, window, cx| {
                if let Outcome::Candidate(value) = outcome
                    && let Some(&index) = value.downcast_ref::<usize>()
                    && let Some(choice) = choices.get(index)
                {
                    let target = choice.target.clone();
                    this.update(cx, |this, cx| on_pick(this, target, window, cx))
                        .ok();
                }
            });
        workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::open(workspace, session, window, cx);
        });
    }

    /// `+` and `-`: expands or collapses the selected box, in the file.
    pub fn set_selected_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        let (Some(shown), Some(id)) = (self.shown.clone(), self.selected.clone()) else {
            return;
        };
        let edits = select::collapse_edits(&shown, &id, collapsed);
        if !edits.is_empty() {
            self.submit(edits, None, cx);
        }
    }

    /// `*` and `_`: expands or collapses every group, in the file.
    pub fn set_all_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        let Some(shown) = self.shown.clone() else {
            return;
        };
        let edits = select::collapse_all_edits(&shown, collapsed);
        if !edits.is_empty() {
            self.submit(edits, None, cx);
        }
    }

    /// `diagram: auto-layout`: lays the diagram out again with the engine and writes it. Pinned
    /// (nudged) boxes stay where they are; with `clear_pins` (`C-u L`) they are unpinned and laid
    /// out too.
    pub fn auto_layout(&mut self, clear_pins: bool, cx: &mut Context<Self>) {
        self.relayout(None, clear_pins, cx);
    }

    /// `diagram: toggle direction`: flips the diagram between left to right and top to bottom,
    /// in the file, and lays it out again keeping its pins.
    pub fn toggle_direction(&mut self, cx: &mut Context<Self>) {
        let Some(shown) = &self.shown else {
            return;
        };
        let direction = flipped(&direction_of(shown));
        self.relayout(Some(direction), false, cx);
    }

    fn relayout(
        &mut self,
        new_direction: Option<Direction>,
        clear_pins: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(shown) = self.shown.clone() else {
            return;
        };
        let direction = new_direction
            .clone()
            .unwrap_or_else(|| direction_of(&shown));
        let layout =
            cx.background_spawn(async move { layout_edits(&shown, direction, clear_pins) });
        cx.spawn(async move |this, cx| {
            let edits = layout.await;
            this.update(cx, |this, cx| match edits {
                Ok(mut edits) => {
                    if let Some(direction) = new_direction {
                        edits.insert(
                            0,
                            DiagramEdit::SetDirection {
                                direction: Some(direction),
                            },
                        );
                    }
                    this.submit(edits, None, cx);
                }
                Err(error) => {
                    this.error = Some(format!("Could not lay out the diagram: {error}"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// `.`: zooms and pans so the selected box fills the view; every box when none is selected.
    pub fn fit_selection(&mut self, cx: &mut Context<Self>) {
        match self.selected_rect() {
            Some(rect) => {
                let size = self.viewport.get().size;
                self.set_transform(fit(Some(rect), size), cx);
            }
            None => self.fit_all(cx),
        }
    }

    /// `Esc`: selects nothing.
    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        if self.mode == CanvasMode::Freeform {
            crate::freeform::tools::cancel(self, cx);
        }
        self.select_box(None, false, cx);
    }

    /// Starts a drag that pans, from `position`.
    pub(crate) fn begin_pan(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) {
        self.close_popover();
        self.drag = Some(position);
        cx.notify();
    }

    /// `q`: asks the pane to close the tab.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(DiagramViewEvent::Close);
    }

    fn close_popover(&mut self) {
        self.popover = None;
        self.popover_read = None;
    }

    /// Shows the popover of the box `id` and reads the start of its note.
    fn open_popover(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(summary) = self
            .shown
            .as_deref()
            .and_then(|shown| select::summary(shown, id))
        else {
            return;
        };
        // A box whose note was never written into the file still has the note its id names.
        let named = summary
            .note
            .clone()
            .or_else(|| self.notes.note_of(id).map(str::to_string));
        let note = named
            .as_deref()
            .and_then(|note| note_path(&self.task_dir, note));
        self.popover_read = note.map(|path| {
            let id = id.to_string();
            let read = cx.background_spawn(async move {
                std::fs::read_to_string(&path)
                    .ok()
                    .map(|text| select::note_excerpt(&text))
            });
            cx.spawn(async move |this, cx| {
                let excerpt = read.await;
                this.update(cx, |this, cx| {
                    if let Some(popover) = &mut this.popover
                        && popover.summary.id == id
                    {
                        popover.excerpt = excerpt;
                        cx.notify();
                    }
                })
                .ok();
            })
        });
        self.popover = Some(Popover {
            summary,
            excerpt: None,
        });
        cx.notify();
    }

    /// What the tab knows of the agent proposal for its diagram.
    pub fn proposal(&self) -> &ProposalState {
        &self.proposal
    }

    /// Why the proposal for this diagram is ignored, when it is.
    pub fn proposal_notice(&self) -> Option<String> {
        self.proposal.notice()
    }

    /// Reads the proposal file again, checks it, and shows it dimmed or shows why it is ignored.
    /// The newest read wins.
    pub(crate) fn read_proposal(&mut self, cx: &mut Context<Self>) {
        let Some(base) = self.diagram.clone() else {
            return;
        };
        let (dir, slug) = (self.task_dir.clone(), self.row.slug.clone());
        let root = self.code_root(cx).unwrap_or_else(|| dir.clone());
        let read = cx.background_spawn(async move { proposals::load(&dir, &slug, &root, &base) });
        self.proposal_read = Some(cx.spawn(async move |this, cx| {
            let state = read.await;
            this.update(cx, |this, cx| {
                if this.proposal != state {
                    this.proposal = state;
                    this.rebuild(cx);
                }
            })
            .ok();
        }));
    }

    /// Dims the proposed boxes and no others.
    fn dim_proposed(&mut self) {
        let proposed: std::collections::HashSet<&str> = match &self.proposal {
            ProposalState::Valid(merged) => merged.ids().chain(merged.bound_ids()).collect(),
            _ => Default::default(),
        };
        let decorations = Rc::make_mut(&mut self.decorations);
        for decoration in decorations.values_mut() {
            decoration.dimmed = false;
        }
        for id in proposed {
            decorations.entry(id.to_string()).or_default().dimmed = true;
        }
        decorations.retain(|_, decoration| *decoration != Decoration::default());
    }

    /// `diagram: accept proposals`: adds the proposed boxes and arrows to the canvas as normal ones
    /// in one write, then removes the proposal file unless it changed since it was read.
    pub fn accept_proposals(&mut self, cx: &mut Context<Self>) {
        let ProposalState::Valid(merged) = self.proposal.clone() else {
            self.error = Some(match self.proposal.notice() {
                Some(notice) => format!("Nothing to accept. {notice}"),
                None => "There is no proposal to accept".to_string(),
            });
            cx.notify();
            return;
        };
        let (task_dir, slug) = (self.task_dir.clone(), self.row.slug.clone());
        let write = self.store.update(cx, |store, cx| {
            store.edit(&task_dir, &slug, merged.edits(), cx)
        });
        let path = proposals::proposal_path(&task_dir, &slug);
        cx.spawn(async move |this, cx| {
            let written = write.await;
            let removed = match &written {
                Ok(_) => {
                    let text = merged.text.clone();
                    cx.background_spawn(async move {
                        // A proposal the agent rewrote meanwhile was never shown: it stays.
                        if std::fs::read_to_string(&path).is_ok_and(|now| now == text) {
                            std::fs::remove_file(&path).map_err(|error| error.to_string())
                        } else {
                            Ok(())
                        }
                    })
                    .await
                }
                Err(_) => Ok(()),
            };
            this.update(cx, |this, cx| {
                match written {
                    Ok(_) => {
                        this.error = removed
                            .err()
                            .map(|error| format!("Could not remove the proposal file: {error}"));
                        if this.proposal == ProposalState::Valid(merged) {
                            this.proposal = ProposalState::None;
                        }
                        this.read_proposal(cx);
                    }
                    Err(error) => {
                        this.error = Some(format!("Could not accept the proposal: {error}"));
                    }
                }
                this.rebuild(cx);
            })
            .ok();
        })
        .detach();
    }

    pub fn decorations(&self) -> &Decorations {
        &self.decorations
    }

    /// Changes the decorations of the boxes and paints them.
    pub fn update_decorations(
        &mut self,
        update: impl FnOnce(&mut Decorations),
        cx: &mut Context<Self>,
    ) {
        update(Rc::make_mut(&mut self.decorations));
        cx.notify();
    }

    /// The plan of a frame of a canvas of `viewport` size.
    pub fn plan(&self, viewport: gpui::Size<gpui::Pixels>) -> PaintPlan {
        paint::plan(&self.scene, &self.transform, viewport, &self.decorations)
    }

    fn show(&mut self, diagram: Option<Arc<Diagram>>, cx: &mut Context<Self>) {
        if diagram.as_ref().map(Arc::as_ptr) == self.diagram.as_ref().map(Arc::as_ptr) {
            return;
        }
        self.diagram = diagram;
        self.load_error = None;
        self.choose_mode(cx);
        self.rebuild(cx);
        self.read_notes(cx);
        self.read_proposal(cx);
        self.bindings_changed(cx);
        crate::freeform::outline_file::changed(self, cx);
        cx.emit(DiagramViewEvent::Updated);
    }

    /// Makes the scene again from the diagram, the boxes nudged and not written yet, and the box
    /// being dragged. A selected box that no longer shows gives the selection to its group.
    pub(crate) fn rebuild(&mut self, cx: &mut Context<Self>) {
        let mut placed: Placed = self
            .placed
            .iter()
            .map(|(id, placed)| (id.clone(), (placed.x, placed.y)))
            .collect();
        if let Some(press) = self.press.as_ref().filter(|press| press.moved) {
            placed.insert(
                press.id.clone(),
                (
                    press.origin.0 + press.offset.0,
                    press.origin.1 + press.offset.1,
                ),
            );
        }
        let base = self
            .diagram
            .clone()
            .map(|diagram| self.freeform.commit.with_unwritten(diagram));
        let shown = base.as_ref().map(|diagram| {
            if placed.is_empty() {
                diagram.clone()
            } else {
                Arc::new(select::with_placed(diagram, &placed))
            }
        });
        let shown = match (&self.proposal, shown) {
            (ProposalState::Valid(merged), Some(shown)) => {
                Some(Arc::new(merged.shown_with(&shown)))
            }
            (_, shown) => shown,
        };
        let scene = shown
            .as_deref()
            .map(|shown| {
                if self.mode == CanvasMode::Freeform {
                    CanvasScene::freeform(shown)
                } else {
                    CanvasScene::new(shown)
                }
            })
            .unwrap_or_default();
        let ids: std::collections::HashSet<SharedString> = scene
            .boxes
            .iter()
            .map(|scene_box| scene_box.id.clone())
            .collect();
        self.text_cache
            .borrow_mut()
            .prune(zoom_bucket(self.transform.zoom), |id| ids.contains(id));
        self.scene = Rc::new(scene);
        self.shown = shown;
        self.dim_proposed();
        if let Some(selected) = self.selected.clone() {
            let still = self
                .shown
                .as_deref()
                .and_then(|shown| select::shown_or_group(shown, &selected));
            if still.as_ref() != Some(&selected) {
                self.select_box(still, false, cx);
            }
        }
        cx.notify();
    }

    fn title(&self) -> SharedString {
        let title = self
            .diagram
            .as_ref()
            .and_then(|diagram| diagram.bongos.as_ref()?.title.clone());
        title.unwrap_or_else(|| self.row.slug.clone()).into()
    }
}

/// The file of the note `note` (relative to the task's directory, with `/` between names); `None`
/// for a path that leaves the directory.
fn note_path(task_dir: &Path, note: &str) -> Option<PathBuf> {
    let relative = Path::new(note);
    relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
        .then(|| task_dir.join(relative))
}

impl Render for DiagramView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scene = self.scene.clone();
        let transform = self.transform;
        let decorations = self.decorations.clone();
        let cache = self.text_cache.clone();
        let viewport = self.viewport.clone();
        let popover = self.render_popover(cx);
        let notes_list = self.render_notes_list(cx);
        let strip = self.render_strip(cx);
        let minimap = self.render_minimap(cx);
        let strip_shown = strip.is_some();
        let freeform = self.mode == CanvasMode::Freeform;
        let overlays = crate::freeform::overlays(self, cx);
        // Painted after the scene; drops the ghosts whose boxes are gone first.
        let ghost_overlay = if strip_shown {
            None
        } else {
            ghost::overlay(self, cx)
        };
        let key_context = ghost::key_context(
            self.focus_strip.is_some(),
            crate::freeform::title_edit::is_editing(self),
            freeform,
            self.ghosts.is_showing(),
        );
        let click_notice = self.notice.clone().map(|notice| {
            div()
                .px_2()
                .py_1()
                .bg(cx.theme().colors().surface_background)
                .text_color(cx.theme().colors().text_muted)
                .text_sm()
                .child(notice)
        });
        let notice = self.proposal.notice().map(|notice| {
            let status = cx.theme().status();
            div()
                .px_2()
                .py_1()
                .bg(status.warning_background)
                .text_color(status.warning)
                .text_sm()
                .child(notice)
        });
        let retry = freeform
            && (self.freeform.commit.unwritten() > 0
                || crate::freeform::undo::has_failed(self, cx));
        let error = self.error.clone().map(|error| {
            let status = cx.theme().status();
            let banner = div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .px_2()
                .py_1()
                .flex()
                .justify_between()
                .gap_2()
                .bg(status.error_background)
                .text_color(status.error)
                .text_sm()
                .child(error);
            if retry {
                banner.child(
                    div()
                        .id("diagram-retry-write")
                        .cursor_pointer()
                        .font_weight(FontWeight::BOLD)
                        .child("Retry")
                        .on_click(cx.listener(|this, _: &gpui::ClickEvent, _, cx| {
                            crate::freeform::retry(this, cx);
                        })),
                )
            } else {
                banner
            }
        });
        let root = div()
            .key_context(key_context)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(|this, action: &SelectNextBox, _, cx| {
                this.move_selection(Move::Next, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectPreviousBox, _, cx| {
                this.move_selection(Move::Previous, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectUp, _, cx| {
                this.move_selection(Move::Toward(NavDirection::Up), action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectDown, _, cx| {
                this.move_selection(Move::Toward(NavDirection::Down), action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectLeft, _, cx| {
                this.move_selection(Move::Toward(NavDirection::Left), action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectRight, _, cx| {
                this.move_selection(Move::Toward(NavDirection::Right), action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectParent, _, cx| {
                this.move_selection(Move::Parent, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &SelectFirstChild, _, cx| {
                this.move_selection(Move::FirstChild, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &FollowEdgeOut, window, cx| {
                this.follow_edge(true, action.count, window, cx)
            }))
            .on_action(cx.listener(|this, action: &FollowEdgeIn, window, cx| {
                this.follow_edge(false, action.count, window, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Expand, _, cx| this.set_selected_collapsed(false, cx)),
            )
            .on_action(
                cx.listener(|this, _: &Collapse, _, cx| this.set_selected_collapsed(true, cx)),
            )
            .on_action(cx.listener(|this, _: &ExpandAll, _, cx| this.set_all_collapsed(false, cx)))
            .on_action(cx.listener(|this, _: &CollapseAll, _, cx| this.set_all_collapsed(true, cx)))
            .on_action(cx.listener(|this, _: &AutoLayout, window, cx| {
                let clear_pins = bongos_emacs::prefix_arg::take(window, cx).is_some();
                this.auto_layout(clear_pins, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleDirection, _, cx| this.toggle_direction(cx)))
            .on_action(cx.listener(|this, _: &FitSelection, _, cx| this.fit_selection(cx)))
            .on_action(cx.listener(|this, _: &ClearSelection, window, cx| {
                // Esc dismisses the suggestions shown, and does nothing else then.
                crate::suggest::schedule::cancel(this, cx);
                if this.clear_ghosts(cx) {
                    return;
                }
                if this.mode == CanvasMode::Freeform
                    && crate::freeform::arrows::cancel_pending(this, cx)
                {
                    return;
                }
                // Esc in a title edit commits the title and gives the canvas its keys back.
                if this.mode == CanvasMode::Freeform
                    && crate::freeform::title_edit::commit_focus(this, window, cx)
                {
                    return;
                }
                this.clear_selection(cx)
            }))
            .on_action(cx.listener(|this, _: &Close, _, cx| this.close(cx)))
            .on_action(cx.listener(|this, _: &AddNote, window, cx| {
                this.add_note(window, cx).detach();
            }))
            .on_action(cx.listener(|this, _: &ShowNotes, _, cx| this.toggle_notes(cx)))
            .on_action(
                cx.listener(|this, _: &crate::actions::OpenCode, window, cx| {
                    this.open_selected(Some(ClickMode::Code), window, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &crate::actions::OpenDiff, window, cx| {
                    this.open_selected(Some(ClickMode::Diff), window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ToggleMinimap, _, cx| this.toggle_minimap(cx)))
            .on_action(cx.listener(|this, _: &AcceptProposals, _, cx| this.accept_proposals(cx)))
            .on_action(cx.listener(|this, _: &AcceptSuggestion, window, cx| {
                // Tab while a ghost shows. With nothing to accept (the ghost went away before
                // the key context caught up) a review canvas's Tab selects the next box, as it
                // did before.
                if !crate::suggest::accept::on_tab(this, window, cx)
                    && this.mode == CanvasMode::Review
                {
                    this.move_selection(Move::Next, None, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NextSuggestion, _, cx| {
                crate::suggest::accept::cycle(this, true, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousSuggestion, _, cx| {
                crate::suggest::accept::cycle(this, false, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleSuggestions, _, cx| {
                crate::suggest::commands::toggle(this, cx);
            }))
            .on_action(
                cx.listener(|this, _: &SearchBoxes, window, cx| {
                    this.start_search_prompt(window, cx)
                }),
            )
            .on_action(cx.listener(|this, action: &PanLeft, _, cx| {
                this.pan_step(-1.0, 0.0, false, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &PanRight, _, cx| {
                this.pan_step(1.0, 0.0, false, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &PanUp, _, cx| {
                this.pan_step(0.0, -1.0, false, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &PanDown, _, cx| {
                this.pan_step(0.0, 1.0, false, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &PanLargeLeft, _, cx| {
                this.pan_step(-1.0, 0.0, true, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &PanLargeRight, _, cx| {
                this.pan_step(1.0, 0.0, true, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &PanLargeUp, _, cx| {
                this.pan_step(0.0, -1.0, true, action.count, cx)
            }))
            .on_action(cx.listener(|this, action: &PanLargeDown, _, cx| {
                this.pan_step(0.0, 1.0, true, action.count, cx)
            }))
            .on_action(
                cx.listener(|this, action: &ZoomIn, _, cx| this.zoom_step(true, action.count, cx)),
            )
            .on_action(
                cx.listener(|this, action: &ZoomOut, _, cx| {
                    this.zoom_step(false, action.count, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &Fit, _, cx| this.fit_all(cx)))
            .on_scroll_wheel(cx.listener(|this, event, _, cx| this.on_scroll(event, cx)));
        let root = if freeform {
            crate::freeform::bind(root, cx)
        } else {
            root
        };
        root.on_pinch(cx.listener(|this, event, _, cx| this.on_pinch(event, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    // A click on a box selects it without taking focus.
                    let on_box = this.box_at(event.position);
                    if on_box.is_some() {
                        window.prevent_default();
                    }
                    this.on_mouse_down(event, window, cx);
                    this.flush_click(window, cx);
                    // A double click on a box enters focus mode on it.
                    if event.click_count == 2
                        && let Some(id) = on_box
                    {
                        this.press = None;
                        this.select_box(Some(id), false, cx);
                        if this.mode == CanvasMode::Freeform {
                            crate::freeform::title_edit::begin_selected(this, window, cx);
                        } else {
                            enter_focus_later(window, cx);
                        }
                    } else if event.click_count == 2
                        && this.mode == CanvasMode::Freeform
                        && on_box.is_none()
                        && crate::freeform::arrows::double_click(this, event.position, window, cx)
                    {
                        this.press = None;
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event, window, cx| this.on_mouse_down(event, window, cx)),
            )
            .on_mouse_move(cx.listener(|this, event, window, cx| {
                this.on_mouse_move(event, cx);
                this.flush_click(window, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.on_mouse_up(event, window, cx);
                    this.flush_click(window, cx);
                }),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, event, window, cx| this.on_mouse_up(event, window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event, window, cx| {
                    this.on_mouse_up(event, window, cx);
                    this.flush_click(window, cx);
                }),
            )
            .when_some(strip, |this, strip| this.child(strip))
            .when(!strip_shown, |this| {
                this.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, cx| {
                            viewport.set(bounds);
                            let plan = paint::plan(&scene, &transform, bounds.size, &decorations);
                            let mut cache = cache.borrow_mut();
                            paint::submit(&plan, bounds, &mut cache, window, cx);
                            cache.prune(zoom_bucket(transform.zoom), |_| true);
                        },
                    )
                    .size_full(),
                )
            })
            .children(ghost_overlay)
            .children(popover)
            .children(overlays)
            .children(notes_list)
            .children(minimap)
            .children(error)
            .when(click_notice.is_some() || notice.is_some(), |this| {
                // The bars stack from the bottom edge, so one never covers the other.
                this.child(
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .flex()
                        .flex_col()
                        .children(click_notice)
                        .children(notice),
                )
            })
    }
}

/// Enters focus mode on the selected box once the tab is no longer being updated.
fn enter_focus_later(window: &mut Window, cx: &mut Context<DiagramView>) {
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    let workspace = workspace.downgrade();
    // The click took no focus, so the active pane may be another one: enter on this tab.
    let view = cx.entity();
    window.defer(cx, move |window, cx| {
        if !DiagramSettings::get_global(cx).enabled {
            return;
        }
        workspace
            .update(cx, |workspace, cx| {
                crate::focus::enter_on(workspace, Some(view), window, cx)
            })
            .ok();
    });
}

impl DiagramView {
    /// Focus mode's strip in place of the canvas: the selected box and its neighbors, top to
    /// bottom. `None` when the strip does not show.
    fn render_strip(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.focus_strip != Some(true) {
            return None;
        }
        let colors = cx.theme().colors();
        let entries = match (self.shown.as_deref(), self.selected.as_deref()) {
            (Some(shown), Some(selected)) => crate::focus::strip(shown, selected),
            _ => Vec::new(),
        };
        Some(
            div()
                .id("diagram-focus-strip")
                .size_full()
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .overflow_y_scroll()
                .text_color(colors.text)
                .text_sm()
                .children(entries.into_iter().map(|entry| {
                    let current = entry.role == crate::focus::StripRole::Current;
                    let label = match entry.role {
                        crate::focus::StripRole::Parent => "in",
                        crate::focus::StripRole::Previous => "before",
                        crate::focus::StripRole::Current => "",
                        crate::focus::StripRole::Next => "after",
                        crate::focus::StripRole::Child => "holds",
                    };
                    div()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .border_1()
                        .border_color(if current {
                            colors.border_focused
                        } else {
                            colors.border
                        })
                        .bg(colors.elevated_surface_background)
                        .when(current, |this| this.font_weight(FontWeight::BOLD))
                        .when(!label.is_empty(), |this| {
                            this.child(div().text_xs().text_color(colors.text_muted).child(label))
                        })
                        .child(entry.title)
                })),
        )
    }

    /// The popover beside the clicked box: its title, kind, binding and the start of its note.
    fn render_popover(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        let popover = self.popover.as_ref()?;
        let rect = self.rect_of(&popover.summary.id)?;
        let bounds = self.transform.rect_to_screen(&rect);
        let colors = cx.theme().colors();
        let summary = &popover.summary;
        Some(
            div()
                .absolute()
                .left(bounds.origin.x)
                .top(bounds.origin.y + bounds.size.height + px(POPOVER_GAP))
                .max_w(px(360.0))
                .px_2()
                .py_1()
                .rounded_md()
                .border_1()
                .border_color(colors.border)
                .bg(colors.elevated_surface_background)
                .text_color(colors.text)
                .text_sm()
                .child(
                    div()
                        .font_weight(FontWeight::BOLD)
                        .child(summary.title.clone()),
                )
                .child(
                    div()
                        .text_color(colors.text_muted)
                        .child(summary.kind.clone()),
                )
                .children(summary.binding.clone().map(|binding| div().child(binding)))
                .children(
                    popover
                        .excerpt
                        .clone()
                        .filter(|excerpt| !excerpt.is_empty())
                        .map(|excerpt| div().text_color(colors.text_muted).child(excerpt)),
                ),
        )
    }
}

impl Item for DiagramView {
    type Event = DiagramViewEvent;

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("diagram-mode"))
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            DiagramViewEvent::Updated => f(ItemEvent::UpdateTab),
            DiagramViewEvent::Close => f(ItemEvent::CloseItem),
        }
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        format!("Diagram {}", self.title()).into()
    }

    fn added_to_workspace(
        &mut self,
        _workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A tab already open becomes the active diagram when it is shown again, not only when it is made.
        let focus_handle = self.focus_handle.clone();
        self._focus_subscription = Some(cx.on_focus_in(&focus_handle, window, |this, _, cx| {
            let ours = ActiveDiagram {
                task_id: this.row.task_id.clone(),
                task_dir: this.task_dir.clone(),
                slug: this.row.slug.clone(),
            };
            let view_id = cx.entity_id();
            this.store.update(cx, |store, _| {
                if store.active() != Some(&ours) {
                    store.attach_view(view_id, ours);
                }
            });
        }));
    }
}

impl SerializableItem for DiagramView {
    fn serialized_item_kind() -> &'static str {
        "DiagramView"
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let db = persistence::DiagramViewDb::global(cx);
        workspace::delete_unloaded_items(alive_items, workspace_id, "diagram_views", &db, cx)
    }

    fn deserialize(
        project: Entity<Project>,
        _workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        Self::restore(project, workspace_id, item_id, task_dir_of, window, cx)
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _closing: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let row = self.row();
        let db = persistence::DiagramViewDb::global(cx);
        Some(cx.background_spawn(async move {
            db.save_view(item_id, workspace_id, row.task_id, row.slug)
                .await
        }))
    }

    fn should_serialize(&self, _event: &Self::Event) -> bool {
        false
    }
}

mod persistence {
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };
    use workspace::{ItemId, WorkspaceDb, WorkspaceId};

    pub struct DiagramViewDb(ThreadSafeConnection);

    impl Domain for DiagramViewDb {
        const NAME: &str = stringify!(DiagramViewDb);

        const MIGRATIONS: &[&str] = &[sql!(
            CREATE TABLE diagram_views (
                workspace_id INTEGER,
                item_id INTEGER,
                task_id TEXT NOT NULL,
                slug TEXT NOT NULL,

                PRIMARY KEY(workspace_id, item_id),
                FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                ON DELETE CASCADE
            ) STRICT;
        )];
    }

    db::static_connection!(DiagramViewDb, [WorkspaceDb]);

    impl DiagramViewDb {
        query! {
            pub async fn save_view(
                item_id: ItemId,
                workspace_id: WorkspaceId,
                task_id: String,
                slug: String
            ) -> Result<()> {
                INSERT OR REPLACE INTO diagram_views(item_id, workspace_id, task_id, slug)
                VALUES (?, ?, ?, ?)
            }
        }

        query! {
            pub fn get_view(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<(String, String)>> {
                SELECT task_id, slug
                FROM diagram_views
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}

/// Registers this part of diagrams: makes a diagram tab restorable.
pub fn register(cx: &mut App) {
    workspace::register_serializable_item::<DiagramView>(cx);
}

/// Makes Tab on a freeform canvas accept a title or canvas ghost before it creates a box; with
/// nothing to accept it creates the box as before. See [`crate::suggest::accept`].
pub fn set_tab_hook(cx: &mut App) {
    crate::freeform::keyflow::TabHook::set(cx, crate::suggest::accept::on_tab);
}

#[path = "view_notes.rs"]
mod notes_commands;

pub use notes_commands::NoteCursor;

#[path = "stale.rs"]
pub mod stale;

#[path = "view_dump.rs"]
mod dump;

pub use dump::write_file as write_dump_file;

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "view_select_tests.rs"]
mod select_tests;

#[cfg(test)]
#[path = "review_clicks_tests.rs"]
mod click_tests;
