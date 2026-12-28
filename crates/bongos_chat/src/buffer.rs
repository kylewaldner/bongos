//! Chat buffers: a chat is an entry of the live buffer registry, keyed by its chat id, and `chat: new`, `chat: open` and opening a chat from
//! the Chats list show it in the active window.
//!
//! The buffer holds no state of its own. The runtime owns the chat's terminal and process, and
//! reads its bell, output and reports with no view, so a hidden chat still updates the Chats list.
//! A view, [`ChatBufferView`], is a terminal view over the runtime's terminal under a mode line;
//! dropping it never ends the chat. Killing the buffer closes the chat through
//! [`ChatRuntime::close`]: its record is kept, so the chat stays listed and resumes. While the CLI
//! is in the middle of a turn the kill asks first. A close that fails keeps the buffer and says
//! why.
//!
//! A chat whose layout is `Dual` shows its prompts file beside it: an ordinary file buffer (in
//! `prompts-mode`) in a window below the chat's. `chat: toggle prompt editor` hides or shows that
//! window and records the layout; hiding keeps the buffer, and showing it again reuses it. The two
//! buffers are independent: killing one leaves the other.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_core::modes::{self, Mode, ModeKind, ModeRegistry};
use bongos_buffers_model::{
    Activity, BufferId, KillCheck, Location, ModeName, RestoreRecord, ShowRule,
};
use bongos_chat_model::{ChatRecord, Layout};
use fs::CreateOptions;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    InteractiveElement as _, IntoElement, KeyContext, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, WeakEntity, Window,
};
use project::{Project, ProjectPath};
use settings::Settings as _;
use terminal::Terminal;
use terminal_view::TerminalView;
use ui::{Color, Label, LabelCommon as _, LabelSize, h_flex, v_flex};
use util::ResultExt as _;
use workspace::item::{Item, ItemEvent, ItemHandle};
use workspace::{Pane, SplitDirection, Workspace};

use crate::layout::{self, PROMPT_PANE_OFF};
use crate::send::prompts_file;
use crate::session_view::prompt_pane_provider;
use crate::{ChatRuntime, ChatRuntimeEvent, ChatState, ChatStore, ChatStoreEvent, ChatsSettings};

/// The major mode of every chat buffer.
pub const CHAT_MODE: &str = "chat-mode";

/// The key context of a chat buffer's view.
pub const CHAT_BUFFER_CONTEXT: &str = "ChatBuffer";

/// What the buffer name of an archived chat ends with.
pub const ARCHIVED_SUFFIX: &str = "(archived)";

/// Why a kill asks first while the CLI is in the middle of a turn.
pub const RUNNING_TURN_REASON: &str = "Chat has a running turn";

/// The buffer of each chat shown as one, by chat id. An id whose entry the registry dropped (the
/// buffer was killed) is stale and is replaced by the next show.
#[derive(Default)]
struct ChatBuffers {
    ids: HashMap<String, BufferId>,
}

impl Global for ChatBuffers {}

/// Registers `chat-mode` in the mode registry, once.
pub(crate) fn register_mode(cx: &mut App) {
    let registry = cx.default_global::<ModeRegistry>();
    let name = ModeName::new(CHAT_MODE);
    if !registry.contains(&name) {
        registry
            .register(Mode::new(
                name,
                ModeKind::Major,
                "A chat with an agent CLI, running in a terminal",
            ))
            .log_err();
    }
}

/// The model side of a chat buffer: only the chat id. Everything else is read from the runtime and
/// the store.
pub struct ChatBuffer {
    chat_id: String,
}

/// What the buffer list shows of a chat's state.
pub(crate) fn activity_of(state: ChatState) -> Activity {
    match state {
        ChatState::Running => Activity::Running,
        ChatState::Waiting => Activity::Waiting,
        ChatState::Idle => Activity::Idle,
        ChatState::Exited { .. } | ChatState::Closed => Activity::Exited,
    }
}

/// The facts of a chat's buffer row, read from the runtime and the store.
fn facts_of(chat_id: &str, cx: &App) -> (Activity, String) {
    let state = ChatRuntime::global(cx)
        .map_or(ChatState::Closed, |runtime| runtime.read(cx).state(chat_id));
    (activity_of(state), chat_name(chat_id, cx))
}

impl ChatBuffer {
    pub fn new(chat_id: String) -> Self {
        Self { chat_id }
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }
}

/// The name of `chat_id` on record, else its id.
fn chat_name(chat_id: &str, cx: &App) -> String {
    crate::commands::chat_name(chat_id, cx)
}

/// Whether `chat_id` runs (has a live chat in the runtime whose process has not exited).
fn is_running(chat_id: &str, cx: &App) -> bool {
    ChatRuntime::global(cx).is_some_and(|runtime| {
        runtime
            .read(cx)
            .live(chat_id)
            .is_some_and(|chat| !matches!(chat.state(), crate::ChatState::Exited { .. }))
    })
}

impl BufferKind for ChatBuffer {
    fn kind_name(&self) -> &'static str {
        "chat"
    }

    /// The chat's name; an archived chat (archived elsewhere while its buffer stays) says so.
    fn name(&self, cx: &App) -> SharedString {
        let name = chat_name(&self.chat_id, cx);
        if chat_record(&self.chat_id, cx).is_some_and(|record| record.archived) {
            format!("{name} {ARCHIVED_SUFFIX}").into()
        } else {
            name.into()
        }
    }

    fn major_mode(&self, _cx: &App) -> ModeName {
        ModeName::new(CHAT_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Moves
    }

    fn new_view(
        &self,
        workspace: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let chat_id = self.chat_id.clone();
        let workspace = workspace.downgrade();
        let view = cx.new(|cx| ChatBufferView::new(chat_id, workspace, window, cx));
        Some(Box::new(view))
    }

    fn kill_check(&self, cx: &App) -> KillCheck {
        let mid_turn = ChatRuntime::global(cx).is_some_and(|runtime| {
            runtime
                .read(cx)
                .live(&self.chat_id)
                .is_some_and(|chat| chat.is_mid_turn())
        });
        if mid_turn {
            KillCheck::Live(RUNNING_TURN_REASON.to_string())
        } else {
            KillCheck::Clean
        }
    }

    fn kill(&self, _window: &mut Window, cx: &mut App) -> gpui::Task<Result<()>> {
        gpui::Task::ready(close_chat(&self.chat_id, cx))
    }

    fn has_live_process(&self, cx: &App) -> bool {
        is_running(&self.chat_id, cx)
    }

    fn location(&self, cx: &App) -> Location {
        Location::Session(chat_name(&self.chat_id, cx))
    }

    fn activity(&self, cx: &App) -> Activity {
        facts_of(&self.chat_id, cx).0
    }

    /// Tells the registry when the chat's state or name changes: the runtime says the first, the
    /// store the second. A change that leaves both as they were tells nothing.
    fn watch(&self, changed: Rc<dyn Fn(&mut App)>, cx: &mut App) -> Option<Subscription> {
        let runtime = ChatRuntime::global(cx)?;
        let store = runtime.read(cx).store().clone();
        let seen = Rc::new(RefCell::new(facts_of(&self.chat_id, cx)));
        let recheck = {
            let chat_id = self.chat_id.clone();
            move |cx: &mut App| {
                let facts = facts_of(&chat_id, cx);
                if *seen.borrow() == facts {
                    return;
                }
                *seen.borrow_mut() = facts;
                changed(cx);
            }
        };
        let recheck = Rc::new(recheck);
        let chat_id = self.chat_id.clone();
        let on_runtime = {
            let recheck = recheck.clone();
            cx.subscribe(&runtime, move |_, event: &ChatRuntimeEvent, cx| {
                let ChatRuntimeEvent::Changed(id) = event;
                if *id == chat_id {
                    recheck(cx);
                }
            })
        };
        let on_store = cx.subscribe(&store, move |_, _: &ChatStoreEvent, cx| recheck(cx));
        Some(Subscription::join(on_runtime, on_store))
    }

    fn restore_record(&self, _cx: &App) -> Option<RestoreRecord> {
        Some(RestoreRecord::Chat {
            chat_id: self.chat_id.clone(),
        })
    }
}

/// Registers how chat buffers come back at the next start: see [`restore_chat`].
pub(crate) fn register_restorer(cx: &mut App) {
    live::register_restorer("chat", restore_chat, cx);
}

/// Brings a chat buffer back hidden and ended: its process ended with the last run, so the
/// runtime has no live chat for it until `chat: open` or the Chats list resumes it, which then
/// shows this buffer. The chat's record may not be indexed yet this early in the start, so the
/// buffer is registered by id and takes its name from the record once it is. When the store has
/// indexed and has no record of the id, the chat is gone and nothing is restored.
pub fn restore_chat(
    record: RestoreRecord,
    workspace: &Entity<Workspace>,
    _window: &mut Window,
    cx: &mut App,
) -> gpui::Task<Result<Option<BufferId>>> {
    let RestoreRecord::Chat { chat_id } = record else {
        return gpui::Task::ready(Err(anyhow!("not a chat record")));
    };
    let gone = ChatRuntime::global(cx).is_some_and(|runtime| {
        let store = runtime.read(cx).store().read(cx);
        store.is_indexed() && store.find(&chat_id).is_none()
    });
    if gone {
        return gpui::Task::ready(Ok(None));
    }
    let project = workspace.read(cx).project().downgrade();
    gpui::Task::ready(Ok(chat_buffer(&chat_id, Some(project), cx)))
}

/// Closes `chat_id` through the runtime, keeping its record. A chat that is not live has nothing
/// to close. Fails when the runtime is gone or does not close the chat.
fn close_chat(chat_id: &str, cx: &mut App) -> Result<()> {
    #[cfg(test)]
    if let Some(FailClose(reason)) = cx.try_global::<FailClose>() {
        return Err(anyhow!("{reason}"));
    }
    let Some(runtime) = ChatRuntime::global(cx) else {
        return Err(anyhow!("chats are off"));
    };
    if runtime.read(cx).live(chat_id).is_none() {
        return Ok(());
    }
    if runtime.update(cx, |runtime, cx| runtime.close(chat_id, cx)) {
        Ok(())
    } else {
        Err(anyhow!("the chat could not be closed"))
    }
}

/// Makes every chat close of a chat buffer fail with this reason, for a test.
#[cfg(test)]
pub(crate) struct FailClose(pub String);

#[cfg(test)]
impl Global for FailClose {}

/// The buffer of `chat_id` while the registry holds one, without registering it.
pub(crate) fn existing_chat_buffer(chat_id: &str, cx: &App) -> Option<BufferId> {
    let registry = LiveBuffers::global(cx)?;
    let id = cx.try_global::<ChatBuffers>()?.ids.get(chat_id).copied()?;
    registry.read(cx).kind(id).is_some().then_some(id)
}

/// Drops the buffer of every chat whose record left the store (the chat was deleted elsewhere):
/// its views are hidden, then the registry forgets it. Nothing is dropped before the store has
/// indexed, while a missing record may only not be indexed yet.
pub(crate) fn drop_buffers_of_deleted_chats(store: &Entity<ChatStore>, cx: &mut App) {
    let gone: Vec<(String, BufferId)> = {
        let store = store.read(cx);
        if !store.is_indexed() {
            return;
        }
        let Some(buffers) = cx.try_global::<ChatBuffers>() else {
            return;
        };
        buffers
            .ids
            .iter()
            .filter(|(chat_id, _)| store.find(chat_id).is_none())
            .map(|(chat_id, id)| (chat_id.clone(), *id))
            .collect()
    };
    for (chat_id, id) in gone {
        drop_buffer(&chat_id, id, cx);
    }
}

/// Hides the views of the chat buffer `id` and drops it from the registry. The chat's record is
/// not touched.
fn drop_buffer(chat_id: &str, id: BufferId, cx: &mut App) {
    for (window, _, item) in live::views_of(id, cx) {
        window
            .update(cx, |_, window, cx| live::hide(item.as_ref(), window, cx))
            .log_err();
    }
    live::remove(id, cx);
    cx.default_global::<ChatBuffers>().ids.remove(chat_id);
}

/// Drops the buffer of `chat_id` when it has one, leaving the record on disk.
pub(crate) fn drop_chat_buffer(chat_id: &str, cx: &mut App) {
    if let Some(id) = existing_chat_buffer(chat_id, cx) {
        drop_buffer(chat_id, id, cx);
    }
}

/// The buffer of `chat_id`, registered when it has none yet (or its buffer was killed). `None`
/// while the registry is missing.
pub(crate) fn chat_buffer(
    chat_id: &str,
    project: Option<WeakEntity<project::Project>>,
    cx: &mut App,
) -> Option<BufferId> {
    let registry = LiveBuffers::global(cx)?;
    if let Some(id) = cx
        .try_global::<ChatBuffers>()
        .and_then(|buffers| buffers.ids.get(chat_id).copied())
        && registry.read(cx).kind(id).is_some()
    {
        return Some(id);
    }
    let kind: Rc<dyn BufferKind> = Rc::new(ChatBuffer::new(chat_id.to_string()));
    let id = live::register(kind, project, cx)?;
    cx.default_global::<ChatBuffers>()
        .ids
        .insert(chat_id.to_string(), id);
    Some(id)
}

/// Shows the buffer of `chat_id` in the active pane of `workspace`, registering it first when it
/// has none. Runs once the caller's update of the workspace ends. Returns whether the chat is
/// known (chats are on and a record has the id), which is when it is shown.
pub(crate) fn show_chat_buffer(
    chat_id: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if !ChatsSettings::get_global(cx).enabled {
        return false;
    }
    let known = ChatRuntime::global(cx)
        .is_some_and(|runtime| runtime.read(cx).store().read(cx).find(chat_id).is_some());
    if !known {
        return false;
    }
    let project = workspace.project().downgrade();
    let this = cx.entity();
    let chat_id = chat_id.to_string();
    window.defer(cx, move |window, cx| {
        let Some(id) = chat_buffer(&chat_id, Some(project), cx) else {
            let message = format!(
                "Could not show {}: buffers are not available",
                chat_name(&chat_id, cx)
            );
            this.update(cx, |workspace, cx| {
                crate::send::show_toast(workspace, message, cx)
            });
            return;
        };
        // Never a side window: opened from the Chats list, the active pane is the list's.
        let preferred = this.read(cx).active_pane().clone();
        let pane = this.update(cx, |workspace, cx| {
            workspace.pane_for_open(preferred, window, cx)
        });
        live::show(id, &this, &pane, window, cx);
        if shows_prompts(&chat_id, cx) {
            show_prompts_window(&chat_id, &this, false, window, cx);
        }
    });
    true
}

/// Whether the layout of `chat_id` shows its prompts window: the record's, unless
/// `chats.prompt_pane` is false.
fn shows_prompts(chat_id: &str, cx: &App) -> bool {
    let recorded = chat_record(chat_id, cx).map(|record| record.layout);
    let allowed = ChatsSettings::get_global(cx).prompt_pane;
    recorded.is_some_and(|recorded| layout::shows_prompts(layout::effective(recorded, allowed)))
}

fn chat_record(chat_id: &str, cx: &App) -> Option<ChatRecord> {
    let runtime = ChatRuntime::global(cx)?;
    let store = runtime.read(cx).store().read(cx);
    store.find(chat_id)?.entry.record().cloned()
}

/// The prompts file of `chat_id`: its `prompts_file`, else the `prompts.txt` of its scope.
fn prompts_path(chat_id: &str, cx: &App) -> Option<PathBuf> {
    let runtime = ChatRuntime::global(cx)?;
    let store = runtime.read(cx).store().read(cx);
    let chat = store.find(chat_id)?;
    Some(prompts_file(&chat.scope_dir, chat.entry.record()?))
}

/// The buffer of the file `path`, shown or hidden, when the registry has one. Looked up by project
/// path, so a hidden prompts buffer is found and never duplicated.
fn file_buffer_of(path: &Path, project: &Entity<Project>, cx: &App) -> Option<BufferId> {
    // The file may sit in an invisible worktree, which `find_project_path` skips.
    let (worktree, relative) = project.read(cx).find_worktree(path, cx)?;
    let project_path = ProjectPath {
        worktree_id: worktree.read(cx).id(),
        path: relative,
    };
    let registry = LiveBuffers::global(cx)?;
    live::list(cx)
        .into_iter()
        .filter(|row| row.kind == "file")
        .map(|row| row.id)
        .find(|id| {
            registry
                .read(cx)
                .kind(*id)
                .and_then(|kind| kind.project_path(cx))
                .as_ref()
                == Some(&project_path)
        })
}

/// The pane of `workspace` that shows buffer `id`, with its view.
fn pane_showing_buffer(
    workspace: &Entity<Workspace>,
    id: BufferId,
    cx: &App,
) -> Option<(Entity<Pane>, Box<dyn ItemHandle>)> {
    workspace.read(cx).panes().iter().find_map(|pane| {
        pane.read(cx)
            .items()
            .find(|item| live::id_for_item(item.as_ref(), cx) == Some(id))
            .map(|item| (pane.clone(), item.boxed_clone()))
    })
}

/// The buffer of the prompts file of `chat_id`, when the registry has one.
fn prompts_buffer_of(chat_id: &str, workspace: &Entity<Workspace>, cx: &App) -> Option<BufferId> {
    let path = prompts_path(chat_id, cx)?;
    let project = workspace.read(cx).project().clone();
    file_buffer_of(&path, &project, cx)
}

/// The chat whose prompts file the active item of `workspace` shows, when it is one.
fn chat_of_prompts_item(item: &dyn ItemHandle, cx: &App) -> Option<String> {
    let editor = item.act_as::<editor::Editor>(cx)?;
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let path = buffer.read(cx).file()?.as_local()?.abs_path(cx);
    crate::send::chat_for_prompts_file(&path, cx)
}

/// The chat the active item is the chat buffer or the prompts buffer of.
pub(crate) fn active_chat_or_prompts(workspace: &Workspace, cx: &App) -> Option<String> {
    if !ChatsSettings::get_global(cx).enabled {
        return None;
    }
    let item = workspace.active_item(cx)?;
    chat_of_item(item.as_ref(), cx).or_else(|| chat_of_prompts_item(item.as_ref(), cx))
}

/// The chat of the chat buffer shown in the most recent window of `workspace`: the active window
/// first, then the others in their order.
fn recent_chat_buffer(workspace: &Workspace, cx: &App) -> Option<String> {
    let active = workspace.active_pane().clone();
    std::iter::once(&active)
        .chain(workspace.panes().iter().filter(|pane| **pane != active))
        .find_map(|pane| chat_of_item(pane.read(cx).active_item()?.as_ref(), cx))
}

/// The chat the active window of `workspace` shows, as a chat buffer or as its prompts buffer,
/// else the chat shown in the most recent window that has one.
pub fn shown_chat(workspace: &Workspace, cx: &App) -> Option<String> {
    if !ChatsSettings::get_global(cx).enabled {
        return None;
    }
    active_chat_or_prompts(workspace, cx).or_else(|| recent_chat_buffer(workspace, cx))
}

/// The prompts editor of the active window and its chat, when the active item is the prompts
/// buffer of a chat.
pub fn focused_prompts(
    workspace: &Workspace,
    cx: &App,
) -> Option<(Entity<editor::Editor>, String)> {
    active_prompts(workspace, cx)
}

/// The chat whose prompts buffer `editor` is, when it is the prompts editor the chat views show
/// (the one of the active window).
pub fn prompts_chat(
    workspace: &Workspace,
    editor: &Entity<editor::Editor>,
    cx: &App,
) -> Option<String> {
    active_prompts(workspace, cx)
        .and_then(|(active, chat_id)| (active == *editor).then_some(chat_id))
}

/// The active item as a prompts editor with its chat.
fn active_prompts(workspace: &Workspace, cx: &App) -> Option<(Entity<editor::Editor>, String)> {
    if !ChatsSettings::get_global(cx).enabled {
        return None;
    }
    let item = workspace.active_item(cx)?;
    let chat_id = chat_of_prompts_item(item.as_ref(), cx)?;
    Some((item.act_as::<editor::Editor>(cx)?, chat_id))
}

fn focus_pane(pane: &Entity<Pane>, window: &mut Window, cx: &mut App) {
    pane.update(cx, |pane, cx| pane.focus_active_item(window, cx));
}

/// Shows the prompts buffer of `chat_id` in a window below the chat's, opening the file (created
/// empty when missing) and its buffer when the registry has none, reusing the buffer when it has.
/// A prompts window already open is kept. With `focus` the prompts window is selected.
fn show_prompts_window(
    chat_id: &str,
    workspace: &Entity<Workspace>,
    focus: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(path) = prompts_path(chat_id, cx) else {
        return;
    };
    let project = workspace.read(cx).project().clone();
    let fs = workspace.read(cx).app_state().fs.clone();
    let chat_id = chat_id.to_string();
    let workspace = workspace.clone();
    window
        .spawn(cx, async move |cx| {
            let opened = async {
                fs.create_file(
                    &path,
                    CreateOptions {
                        overwrite: false,
                        ignore_if_exists: true,
                    },
                )
                .await?;
                project
                    .update(cx, |project, cx| project.open_local_buffer(&path, cx))
                    .await
            }
            .await;
            match opened {
                Ok(buffer) => {
                    cx.update(|window, cx| {
                        place_prompts(&chat_id, &workspace, &path, buffer, focus, window, cx)
                    })
                    .ok();
                }
                Err(error) => log::warn!("chats: could not open the prompts file: {error}"),
            }
        })
        .detach();
}

fn place_prompts(
    chat_id: &str,
    workspace: &Entity<Workspace>,
    path: &Path,
    buffer: Entity<language::Buffer>,
    focus: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let project = workspace.read(cx).project().clone();
    let existing = file_buffer_of(path, &project, cx);
    if let Some((pane, _)) = existing.and_then(|id| pane_showing_buffer(workspace, id, cx)) {
        if focus {
            focus_pane(&pane, window, cx);
        }
        return;
    }
    let chat_pane = cx
        .try_global::<ChatBuffers>()
        .and_then(|buffers| buffers.ids.get(chat_id).copied())
        .and_then(|id| pane_showing_buffer(workspace, id, cx))
        .map(|(pane, _)| pane)
        .unwrap_or_else(|| workspace.read(cx).active_pane().clone());
    let pane = workspace.update(cx, |workspace, cx| {
        workspace.split_pane(chat_pane, SplitDirection::Down, window, cx)
    });
    match existing {
        Some(id) => live::show(id, workspace, &pane, window, cx),
        None => {
            let item = prompt_pane_provider(cx).build_item(buffer, project, window, cx);
            pane.update(cx, |pane, cx| {
                pane.add_item(item, false, false, None, window, cx)
            });
        }
    }
    if focus {
        focus_pane(&pane, window, cx);
    }
}

/// Hides the prompts window of `chat_id`: the buffer stays in the registry.
fn hide_prompts_window(
    chat_id: &str,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(id) = prompts_buffer_of(chat_id, workspace, cx) else {
        return;
    };
    let Some((pane, item)) = pane_showing_buffer(workspace, id, cx) else {
        return;
    };
    live::hide(item.as_ref(), window, cx);
    // The window goes with its only tab, as `C-x 0` would close it, rather than filling with
    // another buffer. A window with no sibling stays.
    workspace.update(cx, |workspace, cx| {
        let sibling = workspace
            .center_sibling(&pane)
            .filter(|sibling| *sibling != pane);
        if let Some(sibling) = sibling
            && let Err(error) = workspace.close_pane_keeping_tabs(&pane, &sibling, window, cx)
        {
            log::warn!("chats: could not close the prompts window: {error}");
        }
    });
}

/// Whether the prompts buffer of `chat_id` is shown in `workspace`.
fn prompts_shown(chat_id: &str, workspace: &Entity<Workspace>, cx: &App) -> bool {
    prompts_buffer_of(chat_id, workspace, cx)
        .is_some_and(|id| pane_showing_buffer(workspace, id, cx).is_some())
}

/// Writes `layout` to the record of `chat_id`.
fn record_layout(chat_id: &str, new: Layout, cx: &mut App) {
    let Some(runtime) = ChatRuntime::global(cx) else {
        return;
    };
    let store = runtime.read(cx).store().clone();
    let Some(path) = store
        .read(cx)
        .index()
        .iter()
        .find(|(_, chat)| chat.entry.id() == chat_id)
        .map(|(path, _)| path.clone())
    else {
        return;
    };
    let write = store.update(cx, |store, cx| {
        store.update(
            path,
            move |record: &mut ChatRecord| {
                record.layout = new;
                Ok(())
            },
            cx,
        )
    });
    cx.spawn(async move |_| {
        if let Err(error) = write.await {
            log::warn!("chats: could not record the layout: {error}");
        }
    })
    .detach();
}

/// `chat: toggle prompt editor` for a chat buffer: hides the prompts window when it is shown, else
/// shows it and selects it, and records the layout. Refused with the text to show while
/// `chats.prompt_pane` is false. Runs once the caller's update of the workspace ends.
pub(crate) fn toggle_prompts(
    chat_id: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<(), &'static str> {
    if !ChatsSettings::get_global(cx).prompt_pane {
        return Err(PROMPT_PANE_OFF);
    }
    let this = cx.entity();
    let chat_id = chat_id.to_string();
    window.defer(cx, move |window, cx| {
        if prompts_shown(&chat_id, &this, cx) {
            hide_prompts_window(&chat_id, &this, window, cx);
            record_layout(&chat_id, Layout::ChatOnly, cx);
        } else {
            show_prompts_window(&chat_id, &this, true, window, cx);
            record_layout(&chat_id, Layout::Dual, cx);
        }
    });
    Ok(())
}

/// `chat: focus prompts` for a chat buffer: selects the prompts window, showing it first when it
/// is hidden (and recording the layout). Refused with the text to show while `chats.prompt_pane`
/// is false.
pub(crate) fn focus_prompts_window(
    chat_id: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<(), &'static str> {
    if !ChatsSettings::get_global(cx).prompt_pane {
        return Err(PROMPT_PANE_OFF);
    }
    let this = cx.entity();
    let chat_id = chat_id.to_string();
    window.defer(cx, move |window, cx| {
        match prompts_buffer_of(&chat_id, &this, cx)
            .and_then(|id| pane_showing_buffer(&this, id, cx))
        {
            Some((pane, _)) => focus_pane(&pane, window, cx),
            None => {
                show_prompts_window(&chat_id, &this, true, window, cx);
                record_layout(&chat_id, Layout::Dual, cx);
            }
        }
    });
    Ok(())
}

/// The chat id of the chat buffer `item` shows, when it is a chat buffer view.
pub(crate) fn chat_of_item(item: &dyn ItemHandle, cx: &App) -> Option<String> {
    item.act_as::<ChatBufferView>(cx)
        .map(|view| view.read(cx).chat_id.clone())
}

/// What a chat buffer view tells its pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatBufferViewEvent {
    /// The chat's name or state changed: the tab says so.
    Changed,
}

/// A view of a chat buffer: the mode line, and a terminal view over the terminal the runtime
/// holds for the chat. A closed chat keeps showing what its terminal last showed; a resumed one
/// shows its new terminal.
pub struct ChatBufferView {
    chat_id: String,
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    terminal_view: Option<Entity<TerminalView>>,
    _subscriptions: Vec<Subscription>,
}

impl ChatBufferView {
    fn new(
        chat_id: String,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(runtime) = ChatRuntime::global(cx) {
            subscriptions.push(cx.subscribe_in(
                &runtime,
                window,
                |this, _, event: &ChatRuntimeEvent, window, cx| {
                    let ChatRuntimeEvent::Changed(id) = event;
                    if *id == this.chat_id {
                        this.sync_terminal(window, cx);
                        cx.emit(ChatBufferViewEvent::Changed);
                        cx.notify();
                    }
                },
            ));
            let store = runtime.read(cx).store().clone();
            subscriptions.push(cx.observe(&store, |_, _, cx| {
                cx.emit(ChatBufferViewEvent::Changed);
                cx.notify();
            }));
        }
        let mut this = Self {
            chat_id,
            workspace,
            focus_handle: cx.focus_handle(),
            terminal_view: None,
            _subscriptions: subscriptions,
        };
        this.sync_terminal(window, cx);
        this
    }

    pub fn chat_id(&self) -> &str {
        &self.chat_id
    }

    /// The terminal view, once the chat has a terminal.
    pub fn terminal_view(&self) -> Option<&Entity<TerminalView>> {
        self.terminal_view.as_ref()
    }

    /// The chat's terminal while it runs.
    fn live_terminal(&self, cx: &App) -> Option<Entity<Terminal>> {
        let runtime = ChatRuntime::global(cx)?;
        let runtime = runtime.read(cx);
        runtime
            .live(&self.chat_id)
            .map(|chat| chat.terminal().clone())
    }

    /// Makes the terminal view show the chat's terminal, a new one after a resume.
    fn sync_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.live_terminal(cx) else {
            return;
        };
        let current = self
            .terminal_view
            .as_ref()
            .map(|view| view.read(cx).terminal().clone());
        if current.as_ref() == Some(&terminal) {
            return;
        }
        let had_focus = self.focus_handle(cx).contains_focused(window, cx);
        let workspace = self.workspace.clone();
        let Some(project) = workspace
            .upgrade()
            .map(|workspace| workspace.read(cx).project().downgrade())
        else {
            return;
        };
        let view = cx.new(|cx| TerminalView::new(terminal, workspace, None, project, window, cx));
        self.terminal_view = Some(view.clone());
        if had_focus {
            window.focus(&view.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// The mode line: name, agent, type, state and the mode.
    pub fn mode_line(&self, cx: &App) -> String {
        let Some(runtime) = ChatRuntime::global(cx) else {
            return format!("{}  ({CHAT_MODE})", self.chat_id);
        };
        let runtime = runtime.read(cx);
        let state = runtime.state(&self.chat_id);
        let line = runtime
            .store()
            .read(cx)
            .find(&self.chat_id)
            .and_then(|chat| chat.entry.record())
            .map(|record| {
                format!(
                    "{} - {} - {} - {state}",
                    record.name, record.agent, record.chat_type
                )
            })
            .unwrap_or_else(|| format!("{} - {state}", self.chat_id));
        let estimated = runtime
            .live(&self.chat_id)
            .and_then(|live| live.estimate_reason())
            .map(|_| crate::list_view::ESTIMATED_SUFFIX)
            .unwrap_or("");
        let launch_error = runtime
            .live(&self.chat_id)
            .and_then(|live| live.launch_error())
            .map(|error| format!(" - {error}"))
            .unwrap_or_default();
        format!("{line}{estimated}{launch_error}  ({CHAT_MODE})")
    }

    fn dispatch_context(&self) -> KeyContext {
        let mut context = KeyContext::new_with_defaults();
        context.add(CHAT_BUFFER_CONTEXT);
        modes::apply(&mut context, &ModeName::new(CHAT_MODE), &[]);
        context
    }
}

impl EventEmitter<ChatBufferViewEvent> for ChatBufferView {}

impl Focusable for ChatBufferView {
    /// The terminal's, so keys typed in the buffer reach the CLI.
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.terminal_view {
            Some(view) => view.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl Render for ChatBufferView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mode_line = h_flex().px_2().py_1().child(
            Label::new(self.mode_line(cx))
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
        let body = match &self.terminal_view {
            Some(view) => v_flex().flex_1().size_full().child(view.clone()),
            None => v_flex().flex_1().size_full().p_2().child(
                Label::new(format!(
                    "{} is not running; chat: open resumes it",
                    chat_name(&self.chat_id, cx)
                ))
                .color(Color::Muted),
            ),
        };
        v_flex()
            .id("chat-buffer")
            .key_context(self.dispatch_context())
            .track_focus(&self.focus_handle)
            .size_full()
            .child(body)
            .child(mode_line)
    }
}

impl Item for ChatBufferView {
    type Event = ChatBufferViewEvent;

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        chat_name(&self.chat_id, cx).into()
    }

    fn to_item_events(event: &ChatBufferViewEvent, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            ChatBufferViewEvent::Changed => f(ItemEvent::UpdateTab),
        }
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(CHAT_MODE))
    }

    fn is_dirty(&self, _: &App) -> bool {
        false
    }
}
