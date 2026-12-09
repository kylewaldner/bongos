//! The diagram tab: [`DiagramView`], a workspace item showing one diagram of a task on a canvas.
//! It loads the diagram through the [`DiagramStore`], makes it the store's active diagram, and
//! paints it at a fixed [`ViewportTransform`] (pan and zoom have no input yet) with the per-box
//! [`Decorations`] other parts of diagrams fill. Painting is in [`crate::paint`].
//!
//! A tab is saved as its task id and diagram slug, and restores from them while `diagram.enabled`
//! is true. Nothing opens a tab while it is false.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_diagram_model::Diagram;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, ShapedLine,
    SharedString, Subscription, Task, WeakEntity, Window, canvas, div, prelude::*,
};
use project::Project;
use settings::Settings as _;
use theme::ActiveTheme as _;
use workspace::item::{Item, ItemEvent, SerializableItem};
use workspace::{ItemId, Workspace, WorkspaceId};

use crate::DiagramSettings;
use crate::paint::{self, CanvasScene, Decorations, PaintPlan, ViewportTransform};
use crate::store::{ActiveDiagram, DiagramEvent, DiagramStore};
use crate::text_cache::{TextCache, zoom_bucket};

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
    _load: Task<()>,
    _store_subscription: Subscription,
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
        let load = store.update(cx, |store, cx| {
            store.set_active(Some(ActiveDiagram {
                task_id: row.task_id.clone(),
                task_dir: task_dir.clone(),
                slug: row.slug.clone(),
            }));
            store.load(&task_dir, &row.slug, cx)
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
        let subscription = cx.subscribe(&store, |this, store, event: &DiagramEvent, cx| {
            let DiagramEvent::Changed { task_dir } = event;
            if *task_dir != this.task_dir {
                return;
            }
            let diagram = store.read(cx).diagram(&this.task_dir, &this.row.slug);
            if diagram.is_some() {
                this.show(diagram, cx);
            }
        });
        cx.on_release(|this, cx| {
            let ours = ActiveDiagram {
                task_id: this.row.task_id.clone(),
                task_dir: this.task_dir.clone(),
                slug: this.row.slug.clone(),
            };
            this.store.update(cx, |store, _| {
                if store.active() == Some(&ours) {
                    store.set_active(None);
                }
            });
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
            _load: load,
            _store_subscription: subscription,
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

    pub fn set_transform(&mut self, transform: ViewportTransform, cx: &mut Context<Self>) {
        self.transform = transform;
        cx.notify();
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
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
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
        let db = persistence::DiagramViewDb::global(cx);
        window.spawn(cx, async move |cx| {
            let (task_id, slug) = db
                .get_view(item_id, workspace_id)?
                .context("no saved diagram tab")?;
            let row = ViewRow { task_id, slug };
            cx.update(|_, cx| {
                let fs = project.read(cx).fs().clone();
                let store = DiagramStore::install(fs, cx);
                let task_dir = task_dir_of(&row.task_id, cx);
                Self::from_row(&row, task_dir, store, cx)
            })?
        })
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
