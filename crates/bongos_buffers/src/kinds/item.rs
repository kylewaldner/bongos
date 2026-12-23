//! Item buffers: every pane item no other kind claims is an entry of the live buffer registry,
//! with the mode the item gives (its own, or the one derived from its type name).
//!
//! An item that can split is shown in a second pane with a second view, cloned the way a split
//! clones it; any other item has one view, which moves. Closing a tab hides the buffer, and the
//! registry keeps its view, so showing it again brings it back as it was.
//!
//! A session restores an item buffer through the tables of this module: a restorer, registered per
//! item kind with [`register_item_restorer`], records what its item needs and rebuilds it; an item
//! kind with no restorer rebuilds empty from its constructor ([`register_item_constructor`]).

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use anyhow::{Result, anyhow};
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use editor::Editor;
use gpui::{App, Context, Entity, Global, SharedString, Task, Window, WindowId};
use language::Buffer;
use workspace::{
    Workspace,
    item::{ItemHandle, WeakItemHandle},
};

/// What a second view of an item buffer waits as, until a show asks for it: its window and the view.
type Spare = Rc<RefCell<Option<(WindowId, Box<dyn ItemHandle>)>>>;

/// What an item type registers to be restored with its payload.
#[derive(Clone, Copy)]
pub struct ItemRestorer {
    /// What the live item records, or `None` when the kind records no payload.
    pub record: fn(&dyn ItemHandle, &App) -> Option<serde_json::Value>,
    /// Rebuilds the item from its recorded payload.
    pub restore: fn(
        &serde_json::Value,
        &Entity<Workspace>,
        &mut Window,
        &mut App,
    ) -> Task<Result<Box<dyn ItemHandle>>>,
}

/// Makes a new, empty item of a kind with no restorer.
pub type ItemConstructor =
    fn(&Entity<Workspace>, &mut Window, &mut App) -> Option<Box<dyn ItemHandle>>;

#[derive(Default)]
struct ItemTables {
    restorers: HashMap<String, ItemRestorer>,
    constructors: HashMap<String, ItemConstructor>,
}

impl Global for ItemTables {}

/// Registers the restorer of items of `kind`: the serialized kind of a `SerializableItem`, or the
/// mode name of any other item type. A later registration of the same kind replaces the first.
pub fn register_item_restorer(kind: &str, restorer: ItemRestorer, cx: &mut App) {
    cx.default_global::<ItemTables>()
        .restorers
        .insert(kind.to_string(), restorer);
}

/// Registers the constructor of items of `kind`, which rebuilds an empty item when `kind` has no
/// restorer.
pub fn register_item_constructor(kind: &str, constructor: ItemConstructor, cx: &mut App) {
    cx.default_global::<ItemTables>()
        .constructors
        .insert(kind.to_string(), constructor);
}

/// Rebuilds the item a [`RestoreRecord::Item`] recorded, with its restorer, or empty from its
/// constructor when its kind has no restorer. Resolves with an error when the kind has neither.
/// The caller adds the item to a pane.
pub fn restore_item(
    record: &RestoreRecord,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<Result<Box<dyn ItemHandle>>> {
    let RestoreRecord::Item { kind, payload } = record else {
        return Task::ready(Err(anyhow!("not an item record")));
    };
    let (restorer, constructor) = match cx.try_global::<ItemTables>() {
        Some(tables) => (
            tables.restorers.get(kind).copied(),
            tables.constructors.get(kind).copied(),
        ),
        None => (None, None),
    };
    if let Some(restorer) = restorer {
        return (restorer.restore)(payload, workspace, window, cx);
    }
    match constructor.and_then(|construct| construct(workspace, window, cx)) {
        Some(item) => Task::ready(Ok(item)),
        None => Task::ready(Err(anyhow!("no way to rebuild an item of kind {kind}"))),
    }
}

/// The model of an item buffer: the views are the item itself, kept by the registry.
pub struct ItemBuffer {
    id: RefCell<Option<BufferId>>,
    /// The first view, kept weakly for when the registry holds none.
    first: Box<dyn WeakItemHandle>,
    show_rule: ShowRule,
    /// The name and mode last read from a view.
    last: RefCell<(SharedString, ModeName)>,
    spare: Spare,
    /// The item a session restored hidden, kept here until a show takes it as its first view.
    kept: RefCell<Option<Box<dyn ItemHandle>>>,
}

impl ItemBuffer {
    /// The view the buffer reads its name and mode from.
    fn view(&self, cx: &App) -> Option<Box<dyn ItemHandle>> {
        let held = self.id.borrow().and_then(|id| {
            LiveBuffers::global(cx)?
                .read(cx)
                .held_views(id)
                .first()
                .map(|view| view.item.boxed_clone())
        });
        held.or_else(|| self.first.upgrade())
    }

    /// Whether a view of another entry of the registry acts as an editor on `buffer`: a note
    /// opened in two panes, or a preview following an untitled editor, share one buffer, which
    /// stays while any of their entries lives.
    fn shown_by_another_entry(&self, buffer: &Entity<Buffer>, cx: &App) -> bool {
        let own = *self.id.borrow();
        let Some(registry) = LiveBuffers::global(cx) else {
            return false;
        };
        let registry = registry.read(cx);
        live::list(cx)
            .into_iter()
            .filter(|row| Some(row.id) != own)
            .any(|row| {
                registry.held_views(row.id).iter().any(|view| {
                    view.item
                        .act_as::<Editor>(cx)
                        .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
                        .is_some_and(|other| other == *buffer)
                })
            })
    }

    /// The kind key of the item in the restore tables.
    fn restore_kind(item: &dyn ItemHandle, cx: &App) -> String {
        match item.to_serializable_item_handle(cx) {
            Some(serializable) => serializable.serialized_item_kind().to_string(),
            None => item.major_mode(cx).as_str().to_string(),
        }
    }
}

impl BufferKind for ItemBuffer {
    fn kind_name(&self) -> &'static str {
        "item"
    }

    fn name(&self, cx: &App) -> SharedString {
        if let Some(view) = self.view(cx) {
            self.last.borrow_mut().0 = view.tab_content_text(0, cx);
        }
        self.last.borrow().0.clone()
    }

    fn major_mode(&self, cx: &App) -> ModeName {
        if let Some(view) = self.view(cx) {
            self.last.borrow_mut().1 = view.major_mode(cx);
        }
        self.last.borrow().1.clone()
    }

    fn show_rule(&self) -> ShowRule {
        self.show_rule
    }

    fn new_view(
        &self,
        _workspace: &Entity<Workspace>,
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        if let Some(kept) = self.kept.borrow_mut().take() {
            return Some(kept);
        }
        let window_id = window.window_handle().window_id();
        let mut spare = self.spare.borrow_mut();
        if spare
            .as_ref()
            .is_some_and(|(window, _)| *window == window_id)
        {
            return spare.take().map(|(_, view)| view);
        }
        None
    }

    fn kill_check(&self, _cx: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _window: &mut Window, cx: &mut App) -> Task<Result<()>> {
        // The buffer of an editor the item acts as leaves the session only when no file or
        // scratch entry owns it: a preview's source belongs to its entry, which forgets it
        // when that entry is killed, but a note view's own buffer has no other owner.
        let buffer = self
            .view(cx)
            .and_then(|view| view.act_as::<Editor>(cx))
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton());
        if let Some(buffer) = buffer
            && crate::kinds::registry_id_of(&buffer, cx).is_none()
            && !self.shown_by_another_entry(&buffer, cx)
        {
            workspace::forget_killed_session_buffer(&buffer, cx);
        }
        // The registry drops this model with the entry, and the held views with it.
        self.spare.borrow_mut().take();
        self.kept.borrow_mut().take();
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _cx: &App) -> bool {
        false
    }

    fn restore_record(&self, cx: &App) -> Option<RestoreRecord> {
        let item = self.view(cx)?;
        let kind = Self::restore_kind(item.as_ref(), cx);
        let recorded = cx
            .try_global::<ItemTables>()
            .and_then(|tables| tables.restorers.get(&kind))
            .and_then(|restorer| (restorer.record)(item.as_ref(), cx));
        let payload = match recorded {
            Some(payload) => payload,
            None if item.to_serializable_item_handle(cx).is_some() => {
                serde_json::json!({ "item_id": item.item_id().as_u64() })
            }
            None => serde_json::Value::Null,
        };
        Some(RestoreRecord::Item { kind, payload })
    }

    fn prepare_show(&self, cx: &mut App) -> Option<Task<Result<()>>> {
        // Only a `Twice` buffer shown somewhere needs a second view, made before the show asks.
        if self.show_rule != ShowRule::Twice || self.spare.borrow().is_some() {
            return None;
        }
        let id = (*self.id.borrow())?;
        let (item, held_window) = LiveBuffers::global(cx)?
            .read(cx)
            .held_views(id)
            .iter()
            .find(|view| view.pane.is_some())
            .map(|view| (view.item.boxed_clone(), view.window))?;
        let window = cx.active_window().unwrap_or(held_window);
        let spare = self.spare.clone();
        Some(cx.spawn(async move |cx| {
            let cloning =
                window.update(cx, |_, window, cx| item.clone_on_split(None, window, cx))?;
            let view = cloning
                .await
                .ok_or_else(|| anyhow!("it cannot make a second view"))?;
            *spare.borrow_mut() = Some((window.window_id(), view));
            Ok(())
        }))
    }
}

/// Registers every pane item no other kind claims as an item buffer when a pane of any workspace
/// gets it.
pub(crate) fn init(cx: &mut App) {
    cx.default_global::<ItemTables>();
    cx.observe_new(
        |_: &mut Workspace, window: Option<&mut Window>, cx: &mut Context<Workspace>| {
            let Some(window) = window else {
                return;
            };
            let workspace = cx.entity();
            cx.subscribe_in(&workspace, window, |_, entity, event, window, cx| {
                if let workspace::Event::ItemAdded { item } = event {
                    item_added(entity, item.boxed_clone(), window, cx);
                }
            })
            .detach();
        },
    )
    .detach();
}

fn item_added(
    entity: &Entity<Workspace>,
    item: Box<dyn ItemHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    // The other kinds claim their items as the event reaches them; this one looks after they have.
    let window_handle = window.window_handle();
    let workspace = entity.downgrade();
    cx.defer(move |cx| {
        let Some(workspace) = workspace.upgrade() else {
            return;
        };
        window_handle
            .update(cx, |_, window, cx| claim(&workspace, item, window, cx))
            .ok();
    });
}

/// Registers `item` as an item buffer unless a kind claimed it.
fn claim(
    workspace: &Entity<Workspace>,
    item: Box<dyn ItemHandle>,
    window: &mut Window,
    cx: &mut App,
) {
    // Editors are the file and scratch kinds' to claim; one neither claims (a multibuffer) is no
    // buffer of its own.
    if item.downcast::<Editor>().is_some() || live::id_for_item(item.as_ref(), cx).is_some() {
        return;
    }
    let Some(pane) = workspace
        .read(cx)
        .panes()
        .iter()
        .find(|pane| {
            pane.read(cx)
                .items()
                .any(|held| held.item_id() == item.item_id())
        })
        .cloned()
    else {
        return;
    };
    let show_rule = if item.can_split(cx) {
        ShowRule::Twice
    } else {
        ShowRule::Moves
    };
    let kind = Rc::new(ItemBuffer {
        id: RefCell::new(None),
        first: item.downgrade_item(),
        show_rule,
        last: RefCell::new((item.tab_content_text(0, cx), item.major_mode(cx))),
        spare: Rc::default(),
        kept: RefCell::new(None),
    });
    let project = workspace.read(cx).project().downgrade();
    let Some(id) = live::register(kind.clone(), Some(project), cx) else {
        return;
    };
    *kind.id.borrow_mut() = Some(id);
    live::adopt_view(id, workspace, &pane, item, window, cx);
}

/// Registers `item`, which no pane holds, as a hidden item buffer of `workspace`'s project: the
/// buffer keeps the item until a show adds it to a pane. A session restore calls it with the item
/// [`restore_item`] rebuilt. Returns `None` without the registry.
pub fn register_hidden(
    workspace: &Entity<Workspace>,
    item: Box<dyn ItemHandle>,
    cx: &mut App,
) -> Option<BufferId> {
    let show_rule = if item.can_split(cx) {
        ShowRule::Twice
    } else {
        ShowRule::Moves
    };
    let kind = Rc::new(ItemBuffer {
        id: RefCell::new(None),
        first: item.downgrade_item(),
        show_rule,
        last: RefCell::new((item.tab_content_text(0, cx), item.major_mode(cx))),
        spare: Rc::default(),
        kept: RefCell::new(Some(item)),
    });
    let project = workspace.read(cx).project().downgrade();
    let id = live::register(kind.clone(), Some(project), cx)?;
    *kind.id.borrow_mut() = Some(id);
    Some(id)
}

#[cfg(test)]
#[path = "item_tests.rs"]
mod tests;
