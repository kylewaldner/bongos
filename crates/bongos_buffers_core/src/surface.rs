//! Surfaces as buffers: a view a workspace keeps one of, such as a panel, held by a buffer of the
//! live registry and shown in a pane like any other buffer.
//!
//! A view type becomes a surface with [`register_surface`]. Each workspace then gets at most one
//! [`SurfaceBuffer`] per registered type, made hidden by [`create_hidden`] or on the first
//! `show_surface`. The buffer holds the view itself, so a hidden surface keeps its state, and
//! each pane shows it through a [`SurfaceItem`] wrapping that view.
//!
//! While `buffers.enabled` is on, every registered type answers `workspace::buffers::surface`,
//! `show_surface` and `close_surface` through a surface hook; while it is off the hooks are
//! absent and those calls read the docks as before.

use std::{
    any::{Any, TypeId},
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    rc::Rc,
};

use anyhow::{Context as _, Result, bail};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use db::sqlez::statement::Statement;
use gpui::{
    AnyView, App, AppContext as _, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable,
    Global, IntoElement, ParentElement as _, Render, SharedString, Styled as _, Subscription, Task,
    WeakEntity, Window, div,
};
use project::Project;
use settings::SettingsStore;
use workspace::{
    ItemId, Pane, Workspace, WorkspaceId,
    buffers::SurfaceHook,
    item::{Item, ItemHandle, SerializableItem},
};

use crate::live::{self, BufferKind, LiveBuffers};

/// The side of a window a surface is shown on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Left,
    Right,
    Bottom,
}

/// How much room a surface takes on its side.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SurfaceSize {
    /// A share of the window's width (left and right) or height (bottom), between 0 and 1.
    Fraction(f32),
    /// A fixed width (left and right) or height (bottom), in pixels.
    Pixels(f32),
}

/// Makes the view of a surface for a workspace, or `None` when it cannot be made there. It may
/// run while the workspace is being updated, so it must not read or update the workspace before
/// it returns.
pub type SurfaceConstructor<V> =
    Rc<dyn Fn(WeakEntity<Workspace>, &mut Window, &mut App) -> Option<Entity<V>>>;

/// Called with true when a surface becomes the active item of a pane and with false when it
/// stops being it.
pub type OnActive<V> = Rc<dyn Fn(&mut V, bool, &mut Window, &mut Context<V>)>;

/// Shows surface buffer `id` of `workspace` on `side`, taking `size`.
pub type SideHandler =
    Rc<dyn Fn(BufferId, Side, SurfaceSize, &Entity<Workspace>, &mut Window, &mut App)>;

/// What [`register_surface`] needs to know about a surface type.
pub struct SurfaceSpec<V> {
    /// The tab title and buffer name.
    pub title: SharedString,
    /// The major mode of the surface buffer.
    pub mode: ModeName,
    /// The side the side handler shows it on.
    pub side: Side,
    /// The room it takes there.
    pub size: SurfaceSize,
    /// Makes the view.
    pub constructor: SurfaceConstructor<V>,
    /// Told when the surface is shown and hidden.
    pub on_active: Option<OnActive<V>>,
    /// What showing the surface in a second pane does: `Moves` takes its one view there,
    /// `Twice` makes a new view (from the constructor) for that pane.
    pub show_rule: ShowRule,
}

/// A view type whose surface items can be saved with the workspace and restored.
/// [`register_surface_restorer`] registers the items (`SurfaceItem<V>`) as serializable and lets
/// the hidden surface buffer be saved with the session.
pub trait SurfaceView: Render + Focusable {
    /// The kind the items are saved under; it must differ from every other item kind.
    const KIND: &'static str;

    /// The state saved with the item.
    fn payload(&self, _cx: &App) -> String {
        String::new()
    }

    /// Restores the state saved with [`SurfaceView::payload`].
    fn restore(&mut self, _payload: &str, _window: &mut Window, _cx: &mut Context<Self>) {}
}

/// What a session saves of a surface item: its kind and its view's payload.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SurfaceRecord {
    pub kind: String,
    pub payload: String,
}

/// The pane item of a surface: renders the surface's view unchanged and forwards focus to it.
pub struct SurfaceItem<V> {
    view: Entity<V>,
    title: SharedString,
    mode: ModeName,
    buffer: Option<BufferId>,
    on_active: Option<OnActive<V>>,
    active: bool,
    /// The pane holding the item, watched for the item becoming its active item.
    pane: Option<(EntityId, Subscription)>,
}

impl<V: 'static> SurfaceItem<V> {
    /// An item over `view`, tracked as a view of `buffer` when one is given.
    pub fn new(
        view: Entity<V>,
        title: SharedString,
        mode: ModeName,
        buffer: Option<BufferId>,
        on_active: Option<OnActive<V>>,
    ) -> Self {
        Self {
            view,
            title,
            mode,
            buffer,
            on_active,
            active: false,
            pane: None,
        }
    }

    /// The surface's view.
    pub fn view(&self) -> &Entity<V> {
        &self.view
    }

    /// The surface buffer the item shows.
    pub fn buffer(&self) -> Option<BufferId> {
        self.buffer
    }

    /// A surface is one view: showing it in a second pane moves it.
    pub fn show_rule(&self) -> ShowRule {
        ShowRule::Moves
    }

    /// Whether the item was last told it is shown.
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Tells the view it is shown (true) or hidden (false), once per change.
    pub fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if let Some(on_active) = self.on_active.clone() {
            self.view
                .update(cx, |view, cx| on_active(view, active, window, cx));
        }
    }

    /// Watches `pane`, which holds the item: the view is told it is shown whenever the item is
    /// the pane's active item. Leaving that place is told through `Item::deactivated`.
    fn watch_pane(&mut self, pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        if self.pane.as_ref().map(|(id, _)| *id) != Some(pane.entity_id()) {
            let subscription = cx.subscribe_in(pane, window, |this, pane, _, window, cx| {
                this.follow_pane(pane, window, cx)
            });
            self.pane = Some((pane.entity_id(), subscription));
        }
        self.follow_pane(pane, window, cx);
    }

    fn follow_pane(&mut self, pane: &Entity<Pane>, window: &mut Window, cx: &mut Context<Self>) {
        let item_id = cx.entity_id();
        let pane = pane.read(cx);
        if pane.items().any(|item| item.item_id() == item_id) {
            let active = pane
                .active_item()
                .is_some_and(|item| item.item_id() == item_id);
            self.set_active(active, window, cx);
        }
    }
}

impl<V: SurfaceView> SurfaceItem<V> {
    /// What a session saves of the item.
    pub fn record(&self, cx: &App) -> SurfaceRecord {
        SurfaceRecord {
            kind: V::KIND.to_string(),
            payload: self.view.read(cx).payload(cx),
        }
    }
}

impl<V: 'static> EventEmitter<()> for SurfaceItem<V> {}

impl<V: Focusable> Focusable for SurfaceItem<V> {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.view.read(cx).focus_handle(cx)
    }
}

impl<V: Render> Render for SurfaceItem<V> {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.view.clone())
    }
}

impl<V: Render + Focusable> Item for SurfaceItem<V> {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.title.clone()
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(self.mode.clone())
    }

    fn deactivated(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_active(false, window, cx);
    }

    // Once its pane holds it, the item watches that pane to tell the view when it is shown, and
    // a restored item, not yet a view of its buffer, is adopted.
    fn added_to_workspace(
        &mut self,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buffer = self.buffer;
        let workspace = workspace.weak_handle();
        let item = cx.entity();
        window.defer(cx, move |window, cx| {
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            let Some(pane) = workspace
                .read(cx)
                .panes()
                .iter()
                .find(|pane| pane.read(cx).items().any(|i| i.item_id() == item.item_id()))
                .cloned()
            else {
                return;
            };
            if let Some(id) = buffer
                && live::id_for_item(&item, cx).is_none()
            {
                live::adopt_view(id, &workspace, &pane, Box::new(item.clone()), window, cx);
            }
            item.update(cx, |item, cx| item.watch_pane(&pane, window, cx));
        });
    }
}

impl<V: SurfaceView> SerializableItem for SurfaceItem<V> {
    fn serialized_item_kind() -> &'static str {
        V::KIND
    }

    fn cleanup(
        workspace_id: WorkspaceId,
        alive_items: Vec<ItemId>,
        _: &mut Window,
        cx: &mut App,
    ) -> Task<Result<()>> {
        let db = persistence::SurfaceItemDb::global(cx);
        cx.background_spawn(async move {
            let placeholders = vec!["?"; alive_items.len()].join(", ");
            let query = format!(
                "DELETE FROM surface_items WHERE workspace_id = ? AND kind = ? AND item_id NOT IN ({placeholders})"
            );
            db.write(move |conn| {
                let mut statement = Statement::prepare(conn, query)?;
                let mut next = statement.bind(&workspace_id, 1)?;
                next = statement.bind(&V::KIND, next)?;
                for id in alive_items {
                    next = statement.bind(&id, next)?;
                }
                statement.exec()
            })
            .await
        })
    }

    fn deserialize(
        _: Entity<Project>,
        workspace: WeakEntity<Workspace>,
        workspace_id: WorkspaceId,
        item_id: ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Result<Entity<Self>>> {
        let db = persistence::SurfaceItemDb::global(cx);
        window.spawn(cx, async move |cx| {
            let (kind, payload) = db
                .get_item(item_id, workspace_id)?
                .context("no saved surface")?;
            let workspace = workspace.upgrade().context("workspace closed")?;
            cx.update(|window, cx| {
                restore_item::<V>(SurfaceRecord { kind, payload }, &workspace, window, cx)
            })?
        })
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: ItemId,
        _: bool,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let record = self.record(cx);
        let db = persistence::SurfaceItemDb::global(cx);
        Some(cx.background_spawn(async move {
            db.save_item(item_id, workspace_id, record.kind, record.payload)
                .await
        }))
    }

    fn should_serialize(&self, _: &Self::Event) -> bool {
        false
    }
}

/// Makes the item a saved record restores in `workspace`: the workspace's surface of type `V`,
/// made when it has none, with the record's payload restored into its view. Fails when the record
/// is of another kind or the surface cannot be made.
pub fn restore_item<V: SurfaceView>(
    record: SurfaceRecord,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<Entity<SurfaceItem<V>>> {
    if record.kind != V::KIND {
        bail!(
            "a {} record cannot restore a {} surface",
            record.kind,
            V::KIND
        );
    }
    let (id, buffer) =
        ensure::<V>(workspace, window, cx).context("the surface cannot be made here")?;
    let view = buffer.view().context("the surface was killed")?;
    view.update(cx, |view, cx| view.restore(&record.payload, window, cx));
    Ok(cx.new(|_| {
        SurfaceItem::new(
            view,
            buffer.spec.title.clone(),
            buffer.spec.mode.clone(),
            Some(id),
            buffer.spec.on_active.clone(),
        )
    }))
}

/// The buffer of one workspace's surface of type `V`. It holds the view, so the surface keeps its
/// state while hidden; killing it drops the view and the buffer.
pub struct SurfaceBuffer<V> {
    spec: Rc<SurfaceSpec<V>>,
    workspace: WeakEntity<Workspace>,
    view: RefCell<Option<Entity<V>>>,
    id: Cell<Option<BufferId>>,
}

impl<V: 'static> SurfaceBuffer<V> {
    /// The workspace the surface belongs to.
    pub fn workspace(&self) -> &WeakEntity<Workspace> {
        &self.workspace
    }

    /// The side the surface is shown on.
    pub fn side(&self) -> Side {
        self.spec.side
    }

    /// The room the surface takes on its side.
    pub fn size(&self) -> SurfaceSize {
        self.spec.size
    }

    /// The surface's view, or `None` once the buffer is killed.
    pub fn view(&self) -> Option<Entity<V>> {
        self.view.borrow().clone()
    }

    /// Whether a pane shows a view of the buffer.
    fn is_shown(&self, cx: &App) -> bool {
        self.id.get().is_some_and(|id| {
            LiveBuffers::global(cx).is_some_and(|registry| {
                registry
                    .read(cx)
                    .held_views(id)
                    .iter()
                    .any(|view| view.pane.is_some())
            })
        })
    }

    fn is_alive(&self, cx: &App) -> bool {
        self.view.borrow().is_some()
            && self.id.get().is_some_and(|id| {
                LiveBuffers::global(cx).is_some_and(|registry| registry.read(cx).kind(id).is_some())
            })
    }
}

impl<V: Render + Focusable> BufferKind for SurfaceBuffer<V> {
    fn kind_name(&self) -> &'static str {
        "surface"
    }

    fn name(&self, _: &App) -> SharedString {
        self.spec.title.clone()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        self.spec.mode.clone()
    }

    fn show_rule(&self) -> ShowRule {
        self.spec.show_rule
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let mut view = self.view()?;
        if self.spec.show_rule == ShowRule::Twice && self.is_shown(cx) {
            // The buffer's own view is in a pane: this pane gets one of its own.
            view = (self.spec.constructor)(workspace.downgrade(), window, cx)?;
        }
        let item = cx.new(|_| {
            SurfaceItem::new(
                view,
                self.spec.title.clone(),
                self.spec.mode.clone(),
                self.id.get(),
                self.spec.on_active.clone(),
            )
        });
        Some(Box::new(item))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, window: &mut Window, cx: &mut App) -> Task<Result<()>> {
        if let Some(id) = self.id.get() {
            let window_id = window.window_handle().window_id();
            let held: Vec<_> = LiveBuffers::global(cx)
                .map(|registry| {
                    registry
                        .read(cx)
                        .held_views(id)
                        .iter()
                        .map(|view| (view.window, view.item.boxed_clone()))
                        .collect()
                })
                .unwrap_or_default();
            for (held_window, item) in held {
                if held_window.window_id() == window_id {
                    live::hide(item.as_ref(), window, cx);
                } else {
                    held_window
                        .update(cx, |_, window, cx| live::hide(item.as_ref(), window, cx))
                        .ok();
                }
            }
            live::remove(id, cx);
        }
        let view = self.view.borrow_mut().take();
        drop(view);
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    /// A surface whose type registered with [`register_surface_restorer`] records its kind and
    /// its view's payload (as a JSON string); any other surface is not restored.
    fn restore_record(&self, cx: &App) -> Option<RestoreRecord> {
        let restorer = cx
            .try_global::<Surfaces>()?
            .restorers
            .get(&TypeId::of::<V>())
            .copied()?;
        let payload = (restorer.payload)(self, cx)?;
        Some(RestoreRecord::Item {
            kind: restorer.kind.to_string(),
            payload: serde_json::Value::String(payload),
        })
    }
}

/// The kind name of surface buffers in the live registry and in a session's saved rows.
pub const SURFACE_KIND: &str = "surface";

/// How a surface type that can be saved records and rebuilds its buffer.
#[derive(Clone, Copy)]
struct SurfaceRestorer {
    kind: &'static str,
    /// The payload of a `SurfaceBuffer<V>`'s view, or `None` once it was killed.
    payload: fn(&dyn Any, &App) -> Option<String>,
    /// Makes the workspace's surface of the type, hidden, with the payload restored.
    restore: fn(&str, &Entity<Workspace>, &mut Window, &mut App) -> Option<BufferId>,
}

fn payload_of<V: SurfaceView>(buffer: &dyn Any, cx: &App) -> Option<String> {
    let buffer = buffer.downcast_ref::<SurfaceBuffer<V>>()?;
    Some(buffer.view()?.read(cx).payload(cx))
}

fn restore_hidden<V: SurfaceView>(
    payload: &str,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<BufferId> {
    let (id, buffer) = ensure::<V>(workspace, window, cx)?;
    let view = buffer.view()?;
    view.update(cx, |view, cx| view.restore(payload, window, cx));
    Some(id)
}

/// Lets the hidden surface buffers of type `V` be saved with a session and restored, hidden, at
/// the next start ([`restore_surface`]), and registers `SurfaceItem<V>` as a serializable item, so
/// a shown surface is saved with its pane and comes back in it. Call after [`register_surface`].
pub fn register_surface_restorer<V: SurfaceView>(cx: &mut App) {
    let restorer = SurfaceRestorer {
        kind: V::KIND,
        payload: payload_of::<V>,
        restore: restore_hidden::<V>,
    };
    let surfaces = cx.default_global::<Surfaces>();
    surfaces.restorers.insert(TypeId::of::<V>(), restorer);
    surfaces.restorer_kinds.insert(V::KIND, TypeId::of::<V>());
    workspace::register_serializable_item::<SurfaceItem<V>>(cx);
}

/// Restores a surface buffer a session saved as `RestoreRecord::Item { kind, payload }` (see
/// [`BufferKind::restore_record`] of a surface): the workspace's surface of that kind, made when
/// it has none, hidden, with the payload put back in its view. Fails when no registered type has
/// that kind or the surface cannot be made in `workspace`.
pub fn restore_surface(
    record: &RestoreRecord,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<BufferId> {
    let RestoreRecord::Item { kind, payload } = record else {
        bail!("not a surface record");
    };
    let restorer = cx
        .try_global::<Surfaces>()
        .and_then(|surfaces| {
            let type_id = surfaces.restorer_kinds.get(kind.as_str())?;
            surfaces.restorers.get(type_id).copied()
        })
        .with_context(|| format!("no surface of kind {kind} is registered"))?;
    let payload = payload.as_str().unwrap_or_default();
    (restorer.restore)(payload, workspace, window, cx)
        .with_context(|| format!("the {kind} surface cannot be made here"))
}

/// One registered surface type.
struct Registered {
    /// The type's `Rc<SurfaceSpec<V>>`.
    spec: Rc<dyn Any>,
    create_hidden: fn(&Entity<Workspace>, &mut Window, &mut App),
    install_hook: fn(&mut App),
    clear_hook: fn(&mut App),
}

/// A workspace's surface buffer of one type, alive or killed.
struct Made {
    id: BufferId,
    /// The `Rc<SurfaceBuffer<V>>` the registry also holds.
    buffer: Rc<dyn Any>,
}

#[derive(Default)]
struct Surfaces {
    registered: HashMap<TypeId, Registered>,
    made: HashMap<(EntityId, TypeId), Made>,
    /// The workspaces whose release drops their entries of `made`.
    watched: HashSet<EntityId>,
    side_handler: Option<SideHandler>,
    hooks_installed: bool,
    /// The surface types a session saves, by type and by kind.
    restorers: HashMap<TypeId, SurfaceRestorer>,
    restorer_kinds: HashMap<&'static str, TypeId>,
}

impl Global for Surfaces {}

/// Keeps the surface hooks in step with `buffers.enabled`.
pub fn init(cx: &mut App) {
    cx.default_global::<Surfaces>();
    sync_hooks(cx);
    cx.observe_global::<SettingsStore>(sync_hooks).detach();
}

/// Installs the surface hook of every registered type while `buffers.enabled` is on and removes
/// them while it is off.
fn sync_hooks(cx: &mut App) {
    if !cx.has_global::<SettingsStore>() {
        return;
    }
    let enabled = live::enabled(cx);
    let surfaces = cx.default_global::<Surfaces>();
    if surfaces.hooks_installed == enabled {
        return;
    }
    surfaces.hooks_installed = enabled;
    let hooks: Vec<fn(&mut App)> = surfaces
        .registered
        .values()
        .map(|registered| {
            if enabled {
                registered.install_hook
            } else {
                registered.clear_hook
            }
        })
        .collect();
    for hook in hooks {
        hook(cx);
    }
}

/// Makes `V` a surface type. Replaces an earlier registration of `V`; workspaces keep the
/// surface buffers they already have.
pub fn register_surface<V: Render + Focusable>(spec: SurfaceSpec<V>, cx: &mut App) {
    let spec: Rc<dyn Any> = Rc::new(spec);
    let surfaces = cx.default_global::<Surfaces>();
    surfaces.registered.insert(
        TypeId::of::<V>(),
        Registered {
            spec,
            create_hidden: create_hidden_of::<V>,
            install_hook: install_hook::<V>,
            clear_hook: workspace::buffers::clear_surface_hook::<V>,
        },
    );
    if surfaces.hooks_installed {
        install_hook::<V>(cx);
    }
}

/// Makes one hidden surface buffer in `workspace` for every registered type that has none yet.
/// A surface killed in the workspace is not made again; only showing it does that.
/// Does nothing while `buffers.enabled` is off.
pub fn create_hidden(workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    if !live::enabled(cx) {
        return;
    }
    let creators: Vec<fn(&Entity<Workspace>, &mut Window, &mut App)> = cx
        .try_global::<Surfaces>()
        .map(|surfaces| {
            surfaces
                .registered
                .values()
                .map(|registered| registered.create_hidden)
                .collect()
        })
        .unwrap_or_default();
    for create in creators {
        create(workspace, window, cx);
    }
}

/// Installs the handler that shows a surface buffer on its side. With none, a surface is shown in
/// the workspace's active pane. Replaces any handler set before.
pub fn set_side_handler(
    handler: impl Fn(BufferId, Side, SurfaceSize, &Entity<Workspace>, &mut Window, &mut App) + 'static,
    cx: &mut App,
) {
    cx.default_global::<Surfaces>().side_handler = Some(Rc::new(handler));
}

/// The buffer id of `workspace`'s surface of type `V`, while it is alive.
pub fn surface_buffer<V: Render + Focusable>(
    workspace: &Entity<Workspace>,
    cx: &App,
) -> Option<BufferId> {
    alive::<V>(workspace.entity_id(), cx).map(|(id, _)| id)
}

fn spec_of<V: 'static>(cx: &App) -> Option<Rc<SurfaceSpec<V>>> {
    let registered = cx
        .try_global::<Surfaces>()?
        .registered
        .get(&TypeId::of::<V>())?;
    registered.spec.clone().downcast::<SurfaceSpec<V>>().ok()
}

/// The workspace's surface buffer of type `V`, when it was made and not killed since.
fn alive<V: Render + Focusable>(
    workspace: EntityId,
    cx: &App,
) -> Option<(BufferId, Rc<SurfaceBuffer<V>>)> {
    let made = cx
        .try_global::<Surfaces>()?
        .made
        .get(&(workspace, TypeId::of::<V>()))?;
    let buffer = made.buffer.clone().downcast::<SurfaceBuffer<V>>().ok()?;
    buffer.is_alive(cx).then_some((made.id, buffer))
}

/// Makes the workspace's surface buffer of type `V`, hidden, and records it.
fn make<V: Render + Focusable>(
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(BufferId, Rc<SurfaceBuffer<V>>)> {
    let spec = spec_of::<V>(cx)?;
    let view = (spec.constructor)(workspace.downgrade(), window, cx)?;
    let buffer = Rc::new(SurfaceBuffer {
        spec,
        workspace: workspace.downgrade(),
        view: RefCell::new(Some(view)),
        id: Cell::new(None),
    });
    let kind: Rc<dyn BufferKind> = buffer.clone();
    let id = live::register(kind, None, cx)?;
    buffer.id.set(Some(id));
    let any: Rc<dyn Any> = buffer.clone();
    let workspace_id = workspace.entity_id();
    let surfaces = cx.default_global::<Surfaces>();
    surfaces
        .made
        .insert((workspace_id, TypeId::of::<V>()), Made { id, buffer: any });
    if surfaces.watched.insert(workspace_id) {
        cx.observe_release(workspace, move |_, cx| forget_workspace(workspace_id, cx))
            .detach();
    }
    Some((id, buffer))
}

/// Drops the surface buffers of a released workspace, with the views they hold.
fn forget_workspace(workspace: EntityId, cx: &mut App) {
    if !cx.has_global::<Surfaces>() {
        return;
    }
    let surfaces = cx.global_mut::<Surfaces>();
    surfaces.watched.remove(&workspace);
    let keys: Vec<_> = surfaces
        .made
        .keys()
        .filter(|(owner, _)| *owner == workspace)
        .copied()
        .collect();
    let made: Vec<Made> = keys
        .iter()
        .filter_map(|key| surfaces.made.remove(key))
        .collect();
    for made in &made {
        live::remove(made.id, cx);
    }
    drop(made);
}

/// The workspace's surface buffer of type `V`, made again when it was killed.
fn ensure<V: Render + Focusable>(
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Option<(BufferId, Rc<SurfaceBuffer<V>>)> {
    alive::<V>(workspace.entity_id(), cx).or_else(|| make::<V>(workspace, window, cx))
}

fn create_hidden_of<V: Render + Focusable>(
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let made_before = cx.try_global::<Surfaces>().is_some_and(|surfaces| {
        surfaces
            .made
            .contains_key(&(workspace.entity_id(), TypeId::of::<V>()))
    });
    if !made_before {
        make::<V>(workspace, window, cx);
    }
}

/// The surface item of buffer `id` this window holds, when a pane shows it.
fn shown_item<V: Render + Focusable>(
    id: BufferId,
    window: &Window,
    cx: &App,
) -> Option<Entity<SurfaceItem<V>>> {
    let window_id = window.window_handle().window_id();
    LiveBuffers::global(cx)?
        .read(cx)
        .held_views(id)
        .iter()
        .find(|view| view.window.window_id() == window_id && view.pane.is_some())
        .and_then(|view| view.item.downcast::<SurfaceItem<V>>())
}

/// Shows buffer `id` through the side handler, or in the active pane without one, then tells
/// the view it is shown and focuses it when asked.
fn show_buffer<V: Render + Focusable>(
    id: BufferId,
    side: Side,
    size: SurfaceSize,
    workspace: &Entity<Workspace>,
    focus: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let handler = cx
        .try_global::<Surfaces>()
        .and_then(|surfaces| surfaces.side_handler.clone());
    match handler {
        Some(handler) => handler(id, side, size, workspace, window, cx),
        None => {
            let pane = workspace.read(cx).active_pane().clone();
            live::show(id, workspace, &pane, window, cx);
        }
    }
    let Some(item) = shown_item::<V>(id, window, cx) else {
        return;
    };
    item.update(cx, |item, cx| item.set_active(true, window, cx));
    if focus {
        let handle = item.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }
}

/// Installs the surface hook of `V`. The hook runs while the workspace is being updated, so the
/// registry work that reads the workspace's panes is deferred to the end of the update.
fn install_hook<V: Render + Focusable>(cx: &mut App) {
    workspace::buffers::set_surface_hook::<V>(
        SurfaceHook {
            find: Rc::new(|workspace, cx| {
                let (_, buffer) = alive::<V>(workspace.weak_handle().entity_id(), cx)?;
                buffer.view().map(AnyView::from)
            }),
            show: Rc::new(|_, focus, window, cx| {
                let workspace = cx.entity();
                let (id, buffer) = ensure::<V>(&workspace, window, cx)?;
                let (side, size) = (buffer.side(), buffer.size());
                window.defer(cx, move |window, cx| {
                    show_buffer::<V>(id, side, size, &workspace, focus, window, cx)
                });
                buffer.view().map(AnyView::from)
            }),
            close: Rc::new(|workspace, window, cx| {
                let Some((id, _)) = alive::<V>(workspace.weak_handle().entity_id(), cx) else {
                    return;
                };
                window.defer(cx, move |window, cx| {
                    if let Some(item) = shown_item::<V>(id, window, cx) {
                        live::hide(&item, window, cx);
                    }
                });
            }),
        },
        cx,
    );
}

mod persistence {
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };
    use workspace::{ItemId, WorkspaceDb, WorkspaceId};

    pub struct SurfaceItemDb(ThreadSafeConnection);

    impl Domain for SurfaceItemDb {
        const NAME: &str = stringify!(SurfaceItemDb);

        const MIGRATIONS: &[&str] = &[sql!(
            CREATE TABLE surface_items (
                workspace_id INTEGER,
                item_id INTEGER,
                kind TEXT NOT NULL,
                payload TEXT NOT NULL,

                PRIMARY KEY(workspace_id, item_id),
                FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                ON DELETE CASCADE
            ) STRICT;
        )];
    }

    db::static_connection!(SurfaceItemDb, [WorkspaceDb]);

    impl SurfaceItemDb {
        query! {
            pub async fn save_item(
                item_id: ItemId,
                workspace_id: WorkspaceId,
                kind: String,
                payload: String
            ) -> Result<()> {
                INSERT OR REPLACE INTO surface_items(item_id, workspace_id, kind, payload)
                VALUES (?, ?, ?, ?)
            }
        }

        query! {
            pub fn get_item(item_id: ItemId, workspace_id: WorkspaceId) -> Result<Option<(String, String)>> {
                SELECT kind, payload
                FROM surface_items
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}
