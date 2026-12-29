//! The `prompts` actions, hidden from the command palette while `prompts.enabled` is false, and
//! their handlers. While it is false each handler only says that the prompts mode is off. The
//! navigation, new and copy commands live in [`crate::commands`], the send commands in
//! [`crate::send`], the auto-submit toggle in [`crate::attach`] and the file commands in
//! [`crate::files`]. No key is bound to any of them.

use std::any::TypeId;

use command_palette_hooks::{FeatureGate, register_gated_action};
use gpui::{App, Context, Window};
use settings::Settings as _;
use workspace::Toast;
use workspace::Workspace;
use workspace::notifications::NotificationId;

use editor::Editor;

use crate::send::{self, SendKind};
use crate::{LANGUAGE_NAME, PromptsSettings, attach, commands, files};

/// Actions in the `prompts` namespace.
pub mod prompts {
    use gpui::actions;

    actions!(
        prompts,
        [
            /// Sends the prompt at point to the chat.
            Send,
            /// Sends the prompt at point without marking it as sent.
            SendWithoutMarking,
            /// Sends the selection exactly, or else the prompt at point, to the chat.
            SendRegion,
            /// Adds a new prompt.
            New,
            /// Moves to the next prompt that was not sent.
            NextPending,
            /// Copies the prompt at point.
            Copy,
            /// Picks the file the chat reads its prompts from.
            UseFile,
            /// Goes back to the default prompts file of the chat.
            UseDefault,
            /// Turns the automatic submit of the chat on or off.
            ToggleAutoSubmit,
            /// Opens the prompts of the chat.
            Open,
            /// Turns the prompts mode on for the current file.
            Mode,
        ]
    );

    /// Moves to the previous prompt, or back by `count` prompts.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = prompts)]
    #[serde(deny_unknown_fields)]
    pub struct Previous {
        /// How many prompts to move; 1 when absent. Feature 09's prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    /// Moves to the next prompt, or forward by `count` prompts.
    #[derive(PartialEq, Clone, Default, serde::Deserialize, schemars::JsonSchema, gpui::Action)]
    #[action(namespace = prompts)]
    #[serde(deny_unknown_fields)]
    pub struct Next {
        /// How many prompts to move; 1 when absent. Feature 09's prefix argument fills it.
        #[serde(default)]
        pub count: Option<u32>,
    }

    #[cfg(debug_assertions)]
    actions!(
        prompts,
        [
            /// Debug builds only: writes the text of the prompts view to `prompts-view.txt` in
            /// the logs directory.
            DumpView,
        ]
    );
}

/// Every `prompts` action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    #[allow(unused_mut)]
    let mut types = vec![
        TypeId::of::<prompts::Send>(),
        TypeId::of::<prompts::SendWithoutMarking>(),
        TypeId::of::<prompts::SendRegion>(),
        TypeId::of::<prompts::New>(),
        TypeId::of::<prompts::Previous>(),
        TypeId::of::<prompts::Next>(),
        TypeId::of::<prompts::NextPending>(),
        TypeId::of::<prompts::Copy>(),
        TypeId::of::<prompts::UseFile>(),
        TypeId::of::<prompts::UseDefault>(),
        TypeId::of::<prompts::ToggleAutoSubmit>(),
        TypeId::of::<prompts::Open>(),
        TypeId::of::<prompts::Mode>(),
    ];
    #[cfg(debug_assertions)]
    types.push(TypeId::of::<prompts::DumpView>());
    types
}

/// The palette gate of the `prompts` actions: shown while `prompts.enabled` is true.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("prompts", action_types(), prompts_enabled)
}

/// Hides the `prompts` actions from the command palette while `prompts.enabled` is false and
/// shows them while it is true. [`crate::init`] calls it; calling it again does nothing.
pub fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
}

fn prompts_enabled(cx: &App) -> bool {
    PromptsSettings::get_global(cx).enabled
}

/// A toast of the prompts commands.
pub struct PromptsToast;

/// The toast a command shows while `prompts.enabled` is false.
pub(crate) const OFF_MESSAGE: &str = "Prompts mode is off (prompts.enabled)";

pub(crate) fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    TOASTS.with(|toasts| toasts.borrow_mut().push(message.clone()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<PromptsToast>(), message),
        cx,
    );
}

#[cfg(test)]
thread_local! {
    /// Every toast message shown on this thread, for tests.
    pub(crate) static TOASTS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn show_off_toast(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    show_toast(workspace, OFF_MESSAGE.to_string(), cx);
}

/// Registers the handler of `$action` that runs `$handler` while `prompts.enabled` is true and
/// shows the off toast while it is false.
macro_rules! register_gated {
    ($workspace:expr, $action:ty, $handler:expr) => {
        register_gated_action::<$action>(
            $workspace,
            prompts_enabled,
            show_off_toast,
            |workspace, _, window, cx| ($handler)(workspace, window, cx),
        )
    };
}

/// Registers the handler of `$action` that reads the action, behind the off toast.
macro_rules! register_gated_with {
    ($workspace:expr, $action:ty, $handler:path) => {
        register_gated_action::<$action>($workspace, prompts_enabled, show_off_toast, $handler)
    };
}

/// Registers the handlers of the `prompts` actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    register_gated!(workspace, prompts::Send, |workspace, window, cx| {
        send::send_command(SendKind::Mark, workspace, window, cx)
    });
    register_gated!(
        workspace,
        prompts::SendWithoutMarking,
        |workspace, window, cx| send::send_command(SendKind::WithoutMarking, workspace, window, cx)
    );
    register_gated!(workspace, prompts::SendRegion, |workspace, window, cx| {
        send::send_command(SendKind::Region, workspace, window, cx)
    });
    register_gated!(workspace, prompts::New, commands::new);
    register_gated_with!(workspace, prompts::Previous, commands::previous);
    register_gated_with!(workspace, prompts::Next, commands::next);
    register_gated!(workspace, prompts::NextPending, commands::next_pending);
    register_gated!(workspace, prompts::Copy, commands::copy);
    register_gated!(workspace, prompts::UseFile, files::use_file);
    register_gated!(workspace, prompts::UseDefault, files::use_default);
    register_gated!(
        workspace,
        prompts::ToggleAutoSubmit,
        attach::toggle_auto_submit
    );
    register_gated!(workspace, prompts::Open, files::open);
    register_gated!(workspace, prompts::Mode, prompts_mode);
    #[cfg(debug_assertions)]
    register_gated!(workspace, prompts::DumpView, dump_view);
}

/// `prompts: mode`: gives the active file the `Prompts` language, the call the language selector
/// makes, so the mode attaches and holds while the buffer lives.
fn prompts_mode(workspace: &mut Workspace, _window: &mut Window, cx: &mut Context<Workspace>) {
    let buffer = workspace
        .active_item_as::<Editor>(cx)
        .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton());
    let Some(buffer) = buffer else {
        show_toast(workspace, "No file to put in prompts mode".to_string(), cx);
        return;
    };
    let project = workspace.project().clone();
    let languages = project.read(cx).languages().clone();
    cx.spawn(async move |workspace, cx| {
        let language = languages.language_for_name(LANGUAGE_NAME).await;
        match language {
            Ok(language) => project.update(cx, |project, cx| {
                project.set_language_for_buffer(&buffer, language, cx)
            }),
            Err(error) => {
                log::warn!("prompts: no Prompts language: {error}");
                workspace
                    .update(cx, |workspace, cx| {
                        show_toast(workspace, "The Prompts language is missing".to_string(), cx)
                    })
                    .ok();
            }
        }
    })
    .detach();
}

/// `prompts: dump view` (debug builds): writes the state of the prompts editor focused last, else
/// of the active one, to `prompts-view.txt` in the logs directory.
#[cfg(debug_assertions)]
fn dump_view(workspace: &mut Workspace, _window: &mut Window, cx: &mut Context<Workspace>) {
    let editor = crate::mode::last_focused(cx).or_else(|| {
        workspace
            .active_item_as::<Editor>(cx)
            .filter(|editor| crate::mode::is_attached(editor.read(cx)))
    });
    let Some(text) = editor.and_then(|editor| crate::dump::dump_text(&editor, cx)) else {
        show_toast(workspace, "No prompts view to dump".to_string(), cx);
        return;
    };
    let path = crate::dump::dump_path();
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, text));
    let message = match written {
        Ok(()) => format!("Wrote {}", path.display()),
        Err(error) => format!("Could not write {}: {error}", path.display()),
    };
    show_toast(workspace, message, cx);
}
