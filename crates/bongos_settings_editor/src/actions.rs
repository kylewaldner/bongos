//! The settings editor actions, hidden from the command palette while `settings_editor.enabled`
//! is false, and their handlers. While it is false each handler only says that the editor is off.
//! While it is true `settings: open editor`, `bongos: open settings` and `bongos: open settings at`
//! open or focus the editor (the last at one row), and save, apply and revert act on the editor
//! (apply with none open loads the settings file). `bongos: open settings` also has a global
//! handler for when no workspace window has focus.

use std::any::TypeId;
use std::rc::Rc;
use std::sync::Arc;

use command_palette_hooks::{FeatureGate, register_gated_action};
use fs::Fs;
#[cfg(test)]
use gpui::Global;
use gpui::{App, Context, Entity, TaskExt as _, Window, WindowHandle};
use settings::Settings as _;
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, OpenOptions, Toast, Workspace};
use zed_actions::{OpenSettings, OpenSettingsAt, OpenSettingsAtTarget};

use crate::SettingsEditorSettings;

/// The toast a handler shows while `settings_editor.enabled` is false.
pub const OFF_MESSAGE: &str = "The settings editor is off. To turn it on, set \"settings_editor\": { \"enabled\": true } in your settings file (bongos: open settings file).";

/// The names of the actions this crate gates, for tests and docs.
pub const ENABLED_ACTIONS: [&str; 6] = [
    "settings::OpenEditor",
    "bongos::OpenSettings",
    "bongos::OpenSettingsAt",
    "settings::Save",
    "settings::Apply",
    "settings::Revert",
];

/// A toast of the settings editor actions.
pub struct SettingsEditorToast;

/// The message of the last toast of the settings editor actions, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl Global for LastToast {}

/// Every gated action, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<zed_actions::settings::OpenEditor>(),
        TypeId::of::<OpenSettings>(),
        TypeId::of::<OpenSettingsAt>(),
        TypeId::of::<zed_actions::settings::Save>(),
        TypeId::of::<zed_actions::settings::Apply>(),
        TypeId::of::<zed_actions::settings::Revert>(),
    ]
}

/// Opens the project settings file of a worktree (by `WorktreeId` number) in a buffer. The
/// application sets it, as it owns the file's name and starting content.
pub type OpenProjectSettingsFile =
    Rc<dyn Fn(&mut Workspace, usize, &mut Window, &mut Context<Workspace>)>;

struct ProjectSettingsOpener(OpenProjectSettingsFile);

impl gpui::Global for ProjectSettingsOpener {}

/// Sets what `OpenSettingsAt` with a project target does: the editor has no project layer, so it
/// opens that worktree's project settings file instead.
pub fn set_project_settings_opener(opener: OpenProjectSettingsFile, cx: &mut App) {
    cx.set_global(ProjectSettingsOpener(opener));
}

pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| register(workspace))
        .detach();
    cx.on_action(|_: &OpenSettings, cx| {
        if editor_enabled(cx) {
            in_frontmost_or_new_workspace(crate::view::open_or_focus, cx);
        } else {
            in_frontmost_or_new_workspace(show_off_toast, cx);
        }
    });
    init_palette(cx);
}

/// Runs `f` on the workspace of the frontmost workspace window, or of a new empty workspace window
/// when no workspace window is open.
fn in_frontmost_or_new_workspace(
    f: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
    cx: &mut App,
) {
    match frontmost_workspace_window(cx) {
        Some(handle) => cx.defer(move |cx| {
            let result = handle.update(cx, |multi_workspace, window, cx| {
                window.activate_window();
                let workspace = multi_workspace.workspace().clone();
                workspace.update(cx, |workspace, cx| f(workspace, window, cx));
            });
            if let Err(error) = result {
                log::error!("the settings editor could not open in a window: {error}");
            }
        }),
        None => match AppState::try_global(cx) {
            Some(app_state) => {
                workspace::open_new(OpenOptions::default(), app_state, cx, f).detach_and_log_err(cx)
            }
            None => log::error!("the settings editor has no window to open in"),
        },
    }
}

fn frontmost_workspace_window(cx: &App) -> Option<WindowHandle<MultiWorkspace>> {
    let stack = cx
        .window_stack()
        .unwrap_or_else(|| cx.active_window().into_iter().chain(cx.windows()).collect());
    stack
        .into_iter()
        .find_map(|window| window.downcast::<MultiWorkspace>())
}

/// The palette gate of the settings editor actions: shown while `settings_editor.enabled` is true.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("settings_editor", action_types(), editor_enabled)
}

/// Hides the settings editor actions from the command palette while `settings_editor.enabled` is
/// false and shows them while it is true.
pub(crate) fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
}

fn editor_enabled(cx: &App) -> bool {
    SettingsEditorSettings::get_global(cx).enabled
}

pub(crate) fn register(workspace: &mut Workspace) {
    register_gated_action::<zed_actions::settings::OpenEditor>(
        workspace,
        editor_enabled,
        show_off_toast,
        |workspace, _, window, cx| crate::view::open_or_focus(workspace, window, cx),
    );
    register_gated_action::<OpenSettings>(
        workspace,
        editor_enabled,
        show_off_toast,
        |workspace, _, window, cx| crate::view::open_or_focus(workspace, window, cx),
    );
    register_gated_action::<OpenSettingsAt>(
        workspace,
        editor_enabled,
        show_off_toast,
        |workspace, action, window, cx| match &action.target {
            Some(OpenSettingsAtTarget::Project { worktree_id }) => {
                match cx
                    .try_global::<ProjectSettingsOpener>()
                    .map(|opener| opener.0.clone())
                {
                    Some(opener) => opener(workspace, *worktree_id, window, cx),
                    None => {
                        log::error!("no project settings file opener is set");
                        crate::view::open_at_path(workspace, &action.path, window, cx);
                    }
                }
            }
            _ => crate::view::open_at_path(workspace, &action.path, window, cx),
        },
    );
    register_gated_action::<zed_actions::settings::Save>(
        workspace,
        editor_enabled,
        show_off_toast,
        |workspace, _, _, cx| {
            if let Some((file, fs, restart)) = focused_editor(workspace, cx) {
                crate::header::save(&file, fs, restart, cx);
            }
        },
    );
    register_gated_action::<zed_actions::settings::Apply>(
        workspace,
        editor_enabled,
        show_off_toast,
        |workspace, _, _, cx| {
            let fs = workspace.project().read(cx).fs().clone();
            match focused_editor(workspace, cx) {
                Some((file, fs, restart)) => crate::header::apply(&file, fs, restart, cx),
                None => crate::header::load_file(fs, cx),
            }
        },
    );
    register_gated_action::<zed_actions::settings::Revert>(
        workspace,
        editor_enabled,
        show_off_toast,
        |workspace, _, _, cx| {
            if let Some((file, _, _)) = focused_editor(workspace, cx) {
                crate::header::revert(&file, cx);
            }
        },
    );
}

/// The file of the settings editor, with the workspace's file system: the active item when it is
/// one, else the one open in another tab. The commands run from any tab, and the editor's own page
/// cannot always take the key that opens the command palette.
fn focused_editor(
    workspace: &Workspace,
    cx: &App,
) -> Option<(
    Entity<crate::EditorFile>,
    Arc<dyn Fs>,
    Vec<(bongos_settings_model::SettingPath, String)>,
)> {
    let view = workspace
        .active_item_as::<crate::SettingsEditorView>(cx)
        .or_else(|| workspace.item_of_type::<crate::SettingsEditorView>(cx))?;
    let fs = workspace.project().read(cx).fs().clone();
    let view = view.read(cx);
    Some((view.file().clone(), fs, view.restart_settings()))
}

/// Shows the off toast while `settings_editor.enabled` is false.
fn show_off_toast(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    log::info!("settings editor: off: {OFF_MESSAGE}");
    #[cfg(test)]
    cx.set_global(LastToast(OFF_MESSAGE.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<SettingsEditorToast>(), OFF_MESSAGE),
        cx,
    );
}
