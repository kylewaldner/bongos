//! The `notion` actions and `project: set docs home`, hidden from the command palette while
//! `notion.enabled` is false, and their handlers. While it is false each handler only says that
//! the sync is off; while it is true `notion: pull` asks which page to pull, `notion: push` which
//! note to push, `notion: new page` publishes the note in the active editor, and the other
//! handlers do nothing yet beyond the gate. The actions have no key
//! bindings and are reachable from the command palette.

use std::any::TypeId;

use command_palette_hooks::{FeatureGate, register_gated_action};
#[cfg(test)]
use gpui::Global;
use gpui::{App, Context, Window};
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

use crate::bridge;
use crate::docs_home::{self, require_notion_home};
use crate::new_page;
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

/// The palette gate of the sync's actions: shown while `notion.enabled` is true and hidden while
/// it is false.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("notion", action_types(), notion_enabled)
}

/// Hides the sync's actions from the command palette while `notion.enabled` is false and shows
/// them while it is true. [`crate::init`] calls it; calling it again does nothing.
pub fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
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

fn show_off_toast(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    show_toast(workspace, OFF_MESSAGE.to_string(), cx);
}

/// Registers the handler of `$action`: the off toast while `notion.enabled` is false, and nothing
/// yet while it is true.
macro_rules! register_gated {
    ($workspace:expr, $action:ty, $name:expr) => {
        register_gated_action::<$action>(
            $workspace,
            notion_enabled,
            show_off_toast,
            |_, _, _, _cx| {
                #[cfg(test)]
                _cx.set_global(LastHandled($name));
            },
        )
    };
}

/// Registers the handler of `$action` that runs `$handler` while `notion.enabled` is true and
/// shows the off toast while it is false.
macro_rules! register_direct {
    ($workspace:expr, $action:ty, $name:expr, $handler:path) => {
        register_gated_action::<$action>(
            $workspace,
            notion_enabled,
            show_off_toast,
            |workspace, _, window, cx| {
                #[cfg(test)]
                cx.set_global(LastHandled($name));
                $handler(workspace, window, cx);
            },
        )
    };
}

/// Registers the handler of `$action`, a `notion:` command that runs `$handler`: the off toast
/// while `notion.enabled` is false, the git-home toast in a project that keeps its docs in git,
/// and `$handler` otherwise.
macro_rules! register_direct_in_home {
    ($workspace:expr, $action:ty, $name:expr, $handler:path) => {
        register_gated_action::<$action>(
            $workspace,
            notion_enabled,
            show_off_toast,
            |workspace, _, window, cx| {
                #[cfg(test)]
                cx.set_global(LastHandled($name));
                if !require_notion_home(workspace, cx) {
                    return;
                }
                $handler(workspace, window, cx);
            },
        )
    };
}

/// Registers the handlers of the sync's actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    register_direct!(
        workspace,
        notion::SetToken,
        "notion::SetToken",
        token::set_token
    );
    register_direct!(
        workspace,
        notion::ClearToken,
        "notion::ClearToken",
        token::clear_token
    );
    register_direct_in_home!(
        workspace,
        notion::Pull,
        "notion::Pull",
        bridge::pull_command
    );
    register_direct_in_home!(
        workspace,
        notion::Push,
        "notion::Push",
        bridge::push_command
    );
    register_direct_in_home!(
        workspace,
        notion::NewPage,
        "notion::NewPage",
        new_page::command
    );
    register_gated!(workspace, notion::DumpState, "notion::DumpState");
    register_direct!(
        workspace,
        project_actions::SetDocsHome,
        "project::SetDocsHome",
        docs_home::set_docs_home
    );
}
