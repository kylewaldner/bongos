//! The `notion` actions and `project: set docs home`, hidden from the command palette while
//! `notion.enabled` is false, and their handlers. While it is false each handler only says that
//! the sync is off; while it is true `notion: pull` asks which page to pull, `notion: push` which
//! note to push, and the other handlers do nothing yet beyond the gate. The actions have no key bindings and are reachable
//! from the command palette.

use std::any::TypeId;

use command_palette_hooks::CommandPaletteFilter;
#[cfg(test)]
use gpui::Global;
use gpui::{Action, App, Context, Window};
use settings::SettingsStore;
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

use crate::bridge;
use crate::docs_home::{self, require_notion_home};
use crate::settings::notion_enabled;
use crate::token;

/// Actions in the `notion` namespace.
pub mod notion {
    use gpui::actions;

    actions!(
        notion,
        [
            /// Asks for the Notion token and stores it.
            SetToken,
            /// Removes the stored Notion token.
            ClearToken,
            /// Reads the Notion page of the current document into it.
            Pull,
            /// Writes the current document to its Notion page.
            Push,
            /// Creates a Notion page for the current document.
            NewPage,
            /// Writes the state of the Notion sync to a file in the logs directory.
            DumpState,
        ]
    );
}

/// New actions in the `project` namespace, shared with the project's own; no name collides.
pub mod project_actions {
    use gpui::actions;

    actions!(
        project,
        [
            /// Chooses the Notion page that new pages of this project are created under.
            SetDocsHome,
        ]
    );
}

/// Every action of the sync, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<notion::SetToken>(),
        TypeId::of::<notion::ClearToken>(),
        TypeId::of::<notion::Pull>(),
        TypeId::of::<notion::Push>(),
        TypeId::of::<notion::NewPage>(),
        TypeId::of::<notion::DumpState>(),
        TypeId::of::<project_actions::SetDocsHome>(),
    ]
}

/// Hides the sync's actions from the command palette while `notion.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = notion_enabled(cx);
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// A toast of the sync's commands.
pub struct NotionToast;

/// The message of the last toast of the sync, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl Global for LastToast {}

/// The name of the action whose handler ran while the sync was on, for tests.
#[cfg(test)]
pub(crate) struct LastHandled(pub &'static str);

#[cfg(test)]
impl Global for LastHandled {}

/// The toast a command shows while `notion.enabled` is false.
pub(crate) const OFF_MESSAGE: &str = "Notion sync is off (notion.enabled)";

pub(crate) fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.clone()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<NotionToast>(), message),
        cx,
    );
}

/// Registers the handler of `A`: the off toast while `notion.enabled` is false, and nothing yet
/// while it is true.
fn register_gated<A: Action>(workspace: &mut Workspace, _name: &'static str) {
    workspace.register_action(move |workspace, _: &A, _window: &mut Window, cx| {
        if !notion_enabled(cx) {
            show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            return;
        }
        #[cfg(test)]
        cx.set_global(LastHandled(_name));
    });
}

/// Registers the handler of `A` that runs `handler` while `notion.enabled` is true and shows the
/// off toast while it is false.
fn register_direct<A: Action>(
    workspace: &mut Workspace,
    _name: &'static str,
    handler: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    workspace.register_action(move |workspace, _: &A, window: &mut Window, cx| {
        if !notion_enabled(cx) {
            show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            return;
        }
        #[cfg(test)]
        cx.set_global(LastHandled(_name));
        handler(workspace, window, cx);
    });
}

/// Registers the handler of `A`, a `notion:` command that runs `handler`: the off toast while
/// `notion.enabled` is false, the git-home toast in a project that keeps its docs in git, and
/// `handler` otherwise.
fn register_direct_in_home<A: Action>(
    workspace: &mut Workspace,
    _name: &'static str,
    handler: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
) {
    workspace.register_action(move |workspace, _: &A, window: &mut Window, cx| {
        if !notion_enabled(cx) {
            show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            return;
        }
        #[cfg(test)]
        cx.set_global(LastHandled(_name));
        if !require_notion_home(workspace, cx) {
            return;
        }
        handler(workspace, window, cx);
    });
}

/// Registers the handler of `A`, a `notion:` command: the off toast while `notion.enabled` is
/// false, the git-home toast in a project that keeps its docs in git, and nothing yet otherwise.
fn register_notion_home<A: Action>(workspace: &mut Workspace, _name: &'static str) {
    workspace.register_action(move |workspace, _: &A, _window: &mut Window, cx| {
        if !notion_enabled(cx) {
            show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            return;
        }
        #[cfg(test)]
        cx.set_global(LastHandled(_name));
        if !require_notion_home(workspace, cx) {
            return;
        }
    });
}

/// Registers the handlers of the sync's actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    register_direct::<notion::SetToken>(workspace, "notion::SetToken", token::set_token);
    register_direct::<notion::ClearToken>(workspace, "notion::ClearToken", token::clear_token);
    register_direct_in_home::<notion::Pull>(workspace, "notion::Pull", bridge::pull_command);
    register_direct_in_home::<notion::Push>(workspace, "notion::Push", bridge::push_command);
    register_notion_home::<notion::NewPage>(workspace, "notion::NewPage");
    register_gated::<notion::DumpState>(workspace, "notion::DumpState");
    register_direct::<project_actions::SetDocsHome>(
        workspace,
        "project::SetDocsHome",
        docs_home::set_docs_home,
    );
}
