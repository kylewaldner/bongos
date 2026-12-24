//! The handlers of the scratch `buffer` actions. Every one is registered on every workspace; while
//! `scratch_buffers.enabled` is false each only echoes [`OFF_MESSAGE`].

use bongos_buffers_model::names;
use bongos_emacs::prefix_arg;
use bongos_minibuffer::{Outcome, Session};
use bongos_navigation::target::{PaneChoice, realize, resolve};
use editor::Editor;
use gpui::{Action as _, App, Context, Entity, Window};
use language::{Buffer, Capability};
use settings::Settings as _;
use workspace::{CloseActiveItem, ItemHandle, MinibufferMessageKind, MinibufferRouting, Workspace};

use crate::ScratchBuffersSettings;
use crate::actions::{
    FundamentalMode, KillScratch, NewScratch, OFF_MESSAGE, Scratch, ToggleReadOnly,
};
use crate::registry::{Origin, ScratchBuffers};

/// The name the name prompt is routed under (`minibuffer.enabled_for`).
const NAME_PROMPT_HOST: &str = "scratch_buffer_name";

/// What the echo area says after fundamental mode is turned on.
pub const FUNDAMENTAL_MESSAGE: &str = "Fundamental mode";

/// What the echo area says when the active item is not a text buffer.
pub const NOT_A_TEXT_BUFFER: &str = "Not a text buffer";

/// What the echo area says after the active buffer became read-only.
pub const READ_ONLY_MESSAGE: &str = "Buffer is read-only";

/// What the echo area says after the active buffer became editable.
pub const EDITABLE_MESSAGE: &str = "Buffer is editable";

/// What the echo area says when the project cannot hold scratch buffers.
pub const UNAVAILABLE_MESSAGE: &str = "Scratch buffers are not available in this project";

/// What the echo area says when the name is a file buffer's tab title.
pub fn name_taken_message(name: &str) -> String {
    format!("Name is taken by a file buffer: {name}")
}

pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &Scratch, window, cx| {
        scratch(workspace, window, cx);
    });
    workspace.register_action(|workspace, _: &NewScratch, window, cx| {
        new_scratch(workspace, window, cx);
    });
    workspace.register_action(|workspace, _: &FundamentalMode, window, cx| {
        fundamental_mode(workspace, window, cx);
    });
    workspace.register_action(|workspace, _: &KillScratch, window, cx| {
        kill_scratch(workspace, window, cx);
    });
    workspace.register_action(|workspace, _: &ToggleReadOnly, window, cx| {
        toggle_read_only(workspace, window, cx);
    });
}

fn echo(window: &mut Window, cx: &mut App, text: &str) {
    MinibufferRouting::message(window, cx, text, MinibufferMessageKind::Message);
}

/// Whether the commands are on; when they are not, says so in the echo area.
fn enabled(window: &mut Window, cx: &mut App) -> bool {
    let enabled = ScratchBuffersSettings::get_global(cx).enabled;
    if !enabled {
        echo(window, cx, OFF_MESSAGE);
    }
    enabled
}

/// The buffer `item` shows, when it is an editor on one buffer.
pub(crate) fn singleton_buffer(item: &dyn ItemHandle, cx: &App) -> Option<Entity<Buffer>> {
    item.downcast::<Editor>()?
        .read(cx)
        .buffer()
        .read(cx)
        .as_singleton()
}

fn active_text_buffer(workspace: &Workspace, cx: &App) -> Option<Entity<Buffer>> {
    singleton_buffer(workspace.active_item(cx)?.as_ref(), cx)
}

/// Reveals `*scratch*`, creating it first. With a prefix argument it goes to the next pane, or
/// to a pane split off to the right when there is only one.
fn scratch(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let other_pane = prefix_arg::take(window, cx).is_some();
    if !enabled(window, cx) {
        return;
    }
    open_scratch(workspace, names::DEFAULT, other_pane, window, cx);
}

fn open_scratch(
    workspace: &mut Workspace,
    name: &str,
    other_pane: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if ScratchBuffers::create(workspace, name, Origin::User, window, cx).is_none() {
        echo(window, cx, UNAVAILABLE_MESSAGE);
        return;
    }
    let pane = if other_pane {
        let resolved = resolve(workspace, &PaneChoice::OtherPane, cx);
        realize(workspace, resolved, window, cx)
    } else {
        workspace.active_pane().clone()
    };
    ScratchBuffers::reveal(name, workspace, &pane, window, cx);
}

/// Asks for a name, then reveals the scratch buffer of that name or creates it.
fn new_scratch(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !enabled(window, cx) {
        return;
    }
    let taken = ScratchBuffers::global(cx)
        .map(|registry| {
            registry
                .read(cx)
                .names()
                .map(str::to_string)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let weak_workspace = cx.weak_entity();
    let session = Session::string(NAME_PROMPT_HOST, "Scratch buffer name: ")
        .default(names::next_free(&taken))
        .default_as_placeholder()
        .accept(|input| names::validate(input).is_ok(), "Empty name")
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Input(input) = outcome else {
                return;
            };
            weak_workspace
                .update(cx, |workspace, cx| {
                    let pane = workspace.active_pane().clone();
                    open_named_scratch(workspace, &input, &pane, window, cx);
                })
                .ok();
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

/// Reveals the scratch buffer called `input` (validated as a name) in `pane`, creating it first.
/// Echoes why when the scratch buffers are off, the name is a file buffer's tab title, or the
/// project cannot hold scratch buffers. Shared by `buffer: new scratch` and the buffer switcher.
pub(crate) fn open_named_scratch(
    workspace: &mut Workspace,
    input: &str,
    pane: &Entity<workspace::Pane>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !enabled(window, cx) {
        return;
    }
    let Ok(name) = names::validate(input) else {
        return;
    };
    let known =
        ScratchBuffers::global(cx).is_some_and(|registry| registry.read(cx).get(&name).is_some());
    if !known && file_buffer_titled(workspace, &name, cx) {
        echo(window, cx, &name_taken_message(&name));
        return;
    }
    if ScratchBuffers::create(workspace, &name, Origin::User, window, cx).is_none() {
        echo(window, cx, UNAVAILABLE_MESSAGE);
        return;
    }
    ScratchBuffers::reveal(&name, workspace, pane, window, cx);
}

/// Whether a pane of `workspace` holds a file buffer whose tab title is `name`.
fn file_buffer_titled(workspace: &Workspace, name: &str, cx: &App) -> bool {
    workspace.panes().iter().any(|pane| {
        pane.read(cx).items().any(|item| {
            item.project_path(cx).is_some() && item.tab_content_text(0, cx).as_ref() == name
        })
    })
}

/// Turns fundamental mode on for the active buffer. A file buffer keeps its path.
fn fundamental_mode(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !enabled(window, cx) {
        return;
    }
    let Some(buffer) = active_text_buffer(workspace, cx) else {
        echo(window, cx, NOT_A_TEXT_BUFFER);
        return;
    };
    workspace.project().update(cx, |project, cx| {
        project.set_fundamental(&buffer, true, cx);
    });
    echo(window, cx, FUNDAMENTAL_MESSAGE);
}

/// Kills the active scratch buffer through the registry, and closes any other item as the close
/// command does.
fn kill_scratch(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !enabled(window, cx) {
        return;
    }
    let name = active_text_buffer(workspace, cx).and_then(|buffer| {
        ScratchBuffers::global(cx)?
            .read(cx)
            .name_of(&buffer)
            .map(str::to_string)
    });
    match name {
        Some(name) => {
            ScratchBuffers::kill(&name, cx);
        }
        None => window.dispatch_action(CloseActiveItem::default().boxed_clone(), cx),
    }
}

/// Switches the active buffer between read-only and editable. The tab's own read-only state
/// (`Capability::Read`) is the one that toggles, as in a file's tab; a replica that is read-only
/// by nature stays so.
fn toggle_read_only(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !enabled(window, cx) {
        return;
    }
    let Some(buffer) = active_text_buffer(workspace, cx) else {
        echo(window, cx, NOT_A_TEXT_BUFFER);
        return;
    };
    let capability = buffer.update(cx, |buffer, cx| {
        let next = match buffer.capability() {
            Capability::ReadWrite => Capability::Read,
            Capability::Read => Capability::ReadWrite,
            Capability::ReadOnly => Capability::ReadOnly,
        };
        buffer.set_capability(next, cx);
        next
    });
    let message = if capability.editable() {
        EDITABLE_MESSAGE
    } else {
        READ_ONLY_MESSAGE
    };
    echo(window, cx, message);
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
