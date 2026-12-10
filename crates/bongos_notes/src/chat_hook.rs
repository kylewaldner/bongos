//! A chat that was started or resumed opens its scope's default note beside it, while
//! `notes.enabled` and `notes.open_default_with_chat` are true. The chat keeps focus. Nothing opens
//! when the scope has no default note or the note is already open in a pane. The note goes to the
//! center pane activated most recently; the chat's own panes live in a dock, never in the center.
//! When every center pane is dedicated, a new pane is split off to the right of one and the note
//! opens there.

use std::path::PathBuf;
use std::rc::Rc;

use bongos_work::{ChatStartHooks, ChatStarted};
use bongos_work_model::notes::default_note;
use gpui::{App, Context, Entity, TaskExt as _, Window};
use settings::Settings as _;
use workspace::{OpenTarget, Pane, SplitDirection, Workspace};

use crate::NotesSettings;

/// The name the hook is registered under.
pub const HOOK: &str = "notes";

/// Registers the hook that opens the default note when a chat is shown.
pub fn init(cx: &mut App) {
    ChatStartHooks::add(HOOK, Rc::new(open_default_note), cx);
}

fn open_default_note(
    started: &ChatStarted,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let settings = NotesSettings::get_global(cx);
    if !settings.enabled || !settings.open_default_with_chat {
        return;
    }
    let Some(note) = default_note(&started.scope_dir) else {
        return;
    };
    open_beside_chat(note, workspace, window, cx);
}

/// Opens `note` without moving focus, unless some pane already shows it.
fn open_beside_chat(
    note: PathBuf,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let located = Workspace::project_path_for_path(workspace.project().clone(), &note, true, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let project_path = match located.await {
            Ok((_, project_path)) => project_path,
            Err(error) => {
                log::warn!("notes: could not locate the default note: {error:#}");
                return;
            }
        };
        workspace
            .update_in(cx, |workspace, window, cx| {
                let open = workspace.item_panes(cx).iter().any(|pane| {
                    pane.read(cx)
                        .item_for_path(project_path.clone(), cx)
                        .is_some()
                });
                if open {
                    return;
                }
                let pane = target_pane(workspace, window, cx);
                workspace
                    .open_path(project_path, Some(pane.downgrade()), false, window, cx)
                    .detach_and_log_err(cx);
            })
            .ok();
    })
    .detach();
}

/// The pane the note opens in, never a pane of a dock (the chat's own panes are there). That is the
/// center pane activated most recently, or, when it is dedicated and so is every other, a new pane
/// split to the right of it.
fn target_pane(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Entity<Pane> {
    let center = workspace.center_panes();
    let active = workspace.active_pane().clone();
    let preferred = if center.contains(&active) {
        active
    } else {
        center
            .iter()
            .max_by_key(|pane| pane.read(cx).last_activation_timestamp())
            .cloned()
            .unwrap_or(active)
    };
    match workspace.open_target(&preferred, cx) {
        OpenTarget::Pane(pane) => pane,
        OpenTarget::SplitRightOf(pane) => {
            // A new pane takes focus; the chat keeps it.
            let focused = window.focused(cx);
            let split = workspace.split_pane(pane, SplitDirection::Right, window, cx);
            if let Some(focused) = focused {
                window.focus(&focused, cx);
            }
            split
        }
    }
}
