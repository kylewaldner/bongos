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
//! A tab is saved as its task id and diagram slug, and restores from them while `diagram.enabled`
//! is true. Nothing opens a tab while it is false.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_diagram_model::Diagram;
use bongos_diagram_model::layout::{Point, Rect};
use gpui::{
    App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle, Focusable,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PinchEvent, Pixels,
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
    Fit, PanDown, PanLargeDown, PanLargeLeft, PanLargeRight, PanLargeUp, PanLeft, PanRight, PanUp,
    ZoomIn, ZoomOut,
};
use crate::paint::{self, CanvasScene, Decorations, PaintPlan, ViewportTransform};
use crate::store::{ActiveDiagram, DiagramEvent, DiagramStore};
use crate::text_cache::{TextCache, zoom_bucket};
use crate::view_state::{self, SAVE_DEBOUNCE};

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
}

/// See the module documentation.
pub struct DiagramView {
    row: ViewRow,
    task_dir: PathBuf,
    mode: CanvasMode,
    store: Entity<DiagramStore>,
    diagram: Option<Arc<Diagram>>,
    load_error: Option<String>,
    scene: Rc<CanvasScene>,
    transform: ViewportTransform,
    decorations: Rc<Decorations>,
    text_cache: Rc<RefCell<TextCache<ShapedLine>>>,
    focus_handle: FocusHandle,
    /// Where the canvas was last painted, in window coordinates.
    viewport: Rc<Cell<Bounds<Pixels>>>,
    /// Where the last mouse event of a drag that pans was.
    drag: Option<gpui::Point<Pixels>>,
    /// Whether the person moved the view, so a restored one no longer replaces it.
    moved: bool,
    /// Whether the view moved since it was written.
    unsaved: bool,
    save: Option<Task<()>>,
    _load: Task<()>,
    _restore: Task<()>,
    _store_subscription: Subscription,
    _theme_subscription: Subscription,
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
    /// makes the active diagram.
    pub fn new(
        row: ViewRow,
        task_dir: PathBuf,
        store: Entity<DiagramStore>,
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
            let (path, slug) = (state_path.clone(), row.slug.clone());
            async move |this, cx| {
                let saved = cx
                    .background_spawn(async move { view_state::read_diagram(&path, &slug) })
                    .await;
                this.update(cx, |this, cx| {
                    if !this.moved {
                        this.transform = saved.transform();
                        cx.notify();
                    }
                })
                .ok();
            }
        });
        let subscription = cx.subscribe(&store, |this, store, event: &DiagramEvent, cx| {
            let DiagramEvent::Changed { task_dir } = event;
            if *task_dir != this.task_dir {
                return;
            }
            let diagram = store.read(cx).diagram(&this.task_dir, &this.row.slug);
            // A diagram that is gone from the store leaves the view empty, but a load that
            // has not finished (or has failed) has nothing to clear.
            if diagram.is_some() || this.diagram.is_some() {
                this.show(diagram, cx);
            }
        });
        let theme_subscription = cx.observe_global::<theme::GlobalTheme>(|this, cx| {
            // Shaped titles carry the colors of the theme they were shaped in.
            this.text_cache.borrow_mut().clear();
            cx.notify();
        });
        cx.on_release(move |this, cx| {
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
            diagram: None,
            load_error: None,
            scene: Rc::new(CanvasScene::default()),
            transform: ViewportTransform::default(),
            decorations: Rc::new(Decorations::new()),
            text_cache: Rc::new(RefCell::new(TextCache::default())),
            focus_handle: cx.focus_handle(),
            viewport: Rc::new(Cell::new(Bounds::default())),
            drag: None,
            moved: false,
            unsaved: false,
            save: None,
            _load: load,
            _restore: restore,
            _store_subscription: subscription,
            _theme_subscription: theme_subscription,
        }
    }

    /// The tab saved as `row`, its task in `task_dir` (`None` when the work store does not know
    /// the task). Refused while `diagram.enabled` is false.
    pub fn from_row(
        row: &ViewRow,
        task_dir: Option<PathBuf>,
        store: Entity<DiagramStore>,
        cx: &mut App,
    ) -> Result<Entity<Self>> {
        anyhow::ensure!(
            DiagramSettings::get_global(cx).enabled,
            "Diagrams are off (diagram.enabled)"
        );
        let task_dir = task_dir.with_context(|| format!("no task {}", row.task_id))?;
        let row = row.clone();
        Ok(cx.new(|cx| Self::new(row, task_dir, store, cx)))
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
                Self::from_row(&row, task_dir, store, cx)
            })?
        })
    }

    /// The row this tab is saved as.
    pub fn row(&self) -> ViewRow {
        self.row.clone()
    }

    pub fn task_dir(&self) -> &PathBuf {
        &self.task_dir
    }

    pub fn mode(&self) -> CanvasMode {
        self.mode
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
        self.unsaved = true;
        self.save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DEBOUNCE).await;
            this.update(cx, |this, cx| this.write_state(cx)).ok();
        }));
        cx.notify();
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

    /// The zoom actions: zooms `count` steps about the center of the canvas.
    fn zoom_step(&mut self, zoom_in: bool, count: Option<u32>, cx: &mut Context<Self>) {
        let size = self.viewport.get().size;
        let center = point(size.width / 2.0, size.height / 2.0);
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

    /// Whether a box of the diagram is under `position` (in the window).
    fn box_at(&self, position: gpui::Point<Pixels>) -> bool {
        let on_canvas = self.on_canvas(position);
        let world = Point::new(
            self.transform.pan.x + f64::from(on_canvas.x) / self.transform.zoom,
            self.transform.pan.y + f64::from(on_canvas.y) / self.transform.zoom,
        );
        self.scene.boxes.iter().any(|scene_box| {
            let rect = &scene_box.rect;
            world.x >= rect.x
                && world.x <= rect.x + rect.width
                && world.y >= rect.y
                && world.y <= rect.y + rect.height
        })
    }

    /// A press on empty canvas, or the middle button anywhere, starts a drag that pans.
    pub fn on_mouse_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        if event.button == MouseButton::Middle || !self.box_at(event.position) {
            self.drag = Some(event.position);
            cx.notify();
        }
    }

    pub fn on_mouse_move(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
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

    pub fn on_mouse_up(&mut self, _event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            cx.notify();
        }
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
        let scene = diagram.as_deref().map(CanvasScene::new).unwrap_or_default();
        let ids: std::collections::HashSet<SharedString> = scene
            .boxes
            .iter()
            .map(|scene_box| scene_box.id.clone())
            .collect();
        self.text_cache
            .borrow_mut()
            .prune(zoom_bucket(self.transform.zoom), |id| ids.contains(id));
        self.scene = Rc::new(scene);
        self.diagram = diagram;
        self.load_error = None;
        cx.emit(DiagramViewEvent::Updated);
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

impl Render for DiagramView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scene = self.scene.clone();
        let transform = self.transform;
        let decorations = self.decorations.clone();
        let cache = self.text_cache.clone();
        let viewport = self.viewport.clone();
        div()
            .key_context("DiagramCanvas")
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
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
            .on_scroll_wheel(cx.listener(|this, event, _, cx| this.on_scroll(event, cx)))
            .on_pinch(cx.listener(|this, event, _, cx| this.on_pinch(event, cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event, _, cx| this.on_mouse_down(event, cx)),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, event, _, cx| this.on_mouse_down(event, cx)),
            )
            .on_mouse_move(cx.listener(|this, event, _, cx| this.on_mouse_move(event, cx)))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event, _, cx| this.on_mouse_up(event, cx)),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|this, event, _, cx| this.on_mouse_up(event, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event, _, cx| this.on_mouse_up(event, cx)),
            )
            .child(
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
    }
}

impl Item for DiagramView {
    type Event = DiagramViewEvent;

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            DiagramViewEvent::Updated => f(ItemEvent::UpdateTab),
        }
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        format!("Diagram {}", self.title()).into()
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

#[cfg(test)]
#[path = "view_tests.rs"]
mod tests;
