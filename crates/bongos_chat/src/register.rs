//! The `chat` actions that act on the windows chats live in: the list surface, the prompts
//! window, the archive and the debug dump. A chat shows as a buffer (see [`crate::buffer`]) and
//! the list of chats is a surface buffer (see [`crate::list_view`]); [`init_surface`] makes the
//! list hidden in each workspace while `chats.enabled` is true.

use bongos_buffers_core::surface;
use bongos_work::WorkStore;
use bongos_work_model::layout;
use fs::CreateOptions;
use gpui::{Context, Entity, TaskExt as _, Window};
use settings::{Settings as _, SettingsStore};
use workspace::{OpenOptions, Workspace};

use crate::actions::chat;
use crate::list_view::ChatListView;
use crate::send::show_toast;
use crate::{ChatRuntime, ChatsSettings, SendError};

/// What is said while no chat is shown.
pub(crate) const NO_CHAT: &str = "No chat is shown";

/// Makes the Chats list surface in `workspace` (hidden) while `chats.enabled` is true, now and
/// whenever the settings change. Nothing is made when the runtime is missing.
pub fn init_surface(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    sync_surface(workspace, window, cx);
    cx.observe_global_in::<SettingsStore>(window, |workspace, window, cx| {
        sync_surface(workspace, window, cx)
    })
    .detach();
}

fn sync_surface(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let enabled = ChatsSettings::get_global(cx).enabled && ChatRuntime::global(cx).is_some();
    if enabled && crate::buffer::buffers_enabled(cx) {
        let this = cx.entity();
        window.defer(cx, move |window, cx| {
            surface::create_hidden(&this, window, cx)
        });
    }
}

/// Registers `chat: show list`, `chat: toggle prompt editor`, `chat: focus terminal`,
/// `chat: focus prompts` and the list's actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|workspace, _: &chat::ShowList, window, cx| {
            list_surface(workspace, window, cx);
        })
        .register_action(|workspace, _: &chat::TogglePromptEditor, window, cx| {
            let Some(chat_id) = crate::buffer::active_chat_or_prompts(workspace, cx) else {
                return;
            };
            if let Err(message) = crate::buffer::toggle_prompts(&chat_id, window, cx) {
                show_toast(workspace, message.to_string(), cx);
            }
        })
        .register_action(|workspace, _: &chat::FocusTerminal, window, cx| {
            let Some(chat_id) = crate::buffer::shown_chat(workspace, cx) else {
                show_toast(workspace, NO_CHAT.to_string(), cx);
                return;
            };
            crate::buffer::show_chat_buffer(&chat_id, workspace, window, cx);
        })
        .register_action(|workspace, _: &chat::FocusPrompts, window, cx| {
            focus_prompts(workspace, window, cx)
        })
        .register_action(|workspace, _: &chat::ShowArchive, window, cx| {
            if let Some(list) = list_surface(workspace, window, cx) {
                list.update(cx, |list, cx| list.set_archived_expanded(true, cx));
            }
        })
        .register_action(|workspace, _: &chat::ToggleAllTasks, window, cx| {
            let Some(list) = list_surface(workspace, window, cx) else {
                return;
            };
            list.update(cx, |list, cx| list.toggle_all_tasks(cx));
        })
        .register_action(|workspace, _: &chat::Filter, window, cx| {
            let Some(list) = list_surface(workspace, window, cx) else {
                return;
            };
            list.update(cx, |list, cx| list.ask_filter(window, cx));
        });
    #[cfg(debug_assertions)]
    workspace.register_action(|workspace, _: &chat::DumpView, window, cx| {
        dump_view(workspace, window, cx)
    });
}

/// The Chats list surface shown (made when it was killed), or a toast saying chats are off.
fn list_surface(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Entity<ChatListView>> {
    if !ChatsSettings::get_global(cx).enabled {
        show_toast(workspace, SendError::Off.to_string(), cx);
        return None;
    }
    workspace::buffers::show_surface::<ChatListView>(workspace, true, window, cx)
}

/// The file `chat: dump view` writes in the logs directory.
#[cfg(debug_assertions)]
pub(crate) const DUMP_FILE: &str = "chat-view.txt";

/// Writes `text` to [`DUMP_FILE`] in `logs_dir` and returns the path.
#[cfg(debug_assertions)]
pub(crate) fn write_view(
    text: &str,
    logs_dir: &std::path::Path,
) -> anyhow::Result<std::path::PathBuf> {
    std::fs::create_dir_all(logs_dir)?;
    let path = logs_dir.join(DUMP_FILE);
    std::fs::write(&path, text)?;
    Ok(path)
}

/// `chat: dump view` (debug builds): writes the text of the Chats list.
#[cfg(debug_assertions)]
fn dump_view(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(list) = list_surface(workspace, window, cx) else {
        return;
    };
    let text = list.read(cx).view_text(cx);
    let message = match write_view(&text, paths::logs_dir()) {
        Ok(path) => format!("Wrote {}", path.display()),
        Err(error) => format!("Could not write the chat view: {error}"),
    };
    show_toast(workspace, message, cx);
}

/// `chat: focus prompts`: the prompts window of the chat shown, else the prompts file of the
/// focused task as an ordinary buffer in the center.
pub fn focus_prompts(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some(chat_id) = crate::buffer::active_chat_or_prompts(workspace, cx) {
        if let Err(message) = crate::buffer::focus_prompts_window(&chat_id, window, cx) {
            show_toast(workspace, message.to_string(), cx);
        }
        return;
    }
    open_prompts_in_center(workspace, window, cx);
}

/// Opens the `prompts.txt` of the focused task in the center, creating it empty when it is not
/// there.
pub fn open_prompts_in_center(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let dir = WorkStore::global(cx)
        .and_then(|store| store.read(cx).snapshot())
        .and_then(|tree| {
            let id = bongos_work::focused(&tree, cx)?;
            Some(tree.task_by_id(&id)?.dir.clone())
        });
    let Some(dir) = dir else {
        show_toast(
            workspace,
            "Focus a task to open its prompts file".to_string(),
            cx,
        );
        return;
    };
    let path = layout::prompts_file(&dir);
    let fs = workspace.app_state().fs.clone();
    cx.spawn_in(window, async move |workspace, cx| {
        fs.create_file(
            &path,
            CreateOptions {
                overwrite: false,
                ignore_if_exists: true,
            },
        )
        .await?;
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(path, OpenOptions::default(), window, cx)
            })?
            .await?;
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}
