//! The `project_profile` actions, in the command palette and hidden from it while
//! `project_profile.enabled` is false (dispatched by name then, they show a toast that project
//! profiles are off). None is bound to a key here.
//!
//! - `project profile: verify` and `project profile: deep verify` verify the active profile of
//!   the project open in the window and show the report in a read-only buffer; only the deep
//!   one runs the `deep` requirements.
//! - `project profile: dump` writes `project-profile.txt` in the logs folder: the active
//!   profile, the environment facts and the last verify, with no secret value.

use std::any::TypeId;
use std::path::{Path, PathBuf};

use bongos_lanes::open_text_buffer;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Window};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::ProjectProfileSettings;
use crate::profiles::ProjectProfiles;
use crate::verify::VerifyScope;

pub mod project_profile {
    use gpui::actions;

    actions!(
        project_profile,
        [
            /// Verifies the active project profile on this machine and shows the report.
            Verify,
            /// Verifies the active project profile with its deep requirements too.
            DeepVerify,
            /// Writes the project profile's state to a file in the logs folder, for debugging.
            Dump,
        ]
    );
}

/// The toast an action shows while `project_profile.enabled` is false.
pub const OFF_MESSAGE: &str = "Project profiles are off (project_profile.enabled)";

/// The toast of an action with no single project repository open in the window.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to use its project profile";

/// The file `project profile: dump` writes in the logs folder.
pub const DUMP_FILE: &str = "project-profile.txt";

pub fn init(cx: &mut App) {
    cx.observe_new(
        |workspace: &mut Workspace, _, cx: &mut Context<Workspace>| {
            watch_refusals(workspace, cx);
        },
    )
    .detach();
}

/// Shows a notification in the window for every run the preflight refuses, with the problems and
/// a button that runs `project profile: verify`.
fn watch_refusals(_workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(profiles) = ProjectProfiles::try_global(cx).cloned() else {
        return;
    };
    let events = profiles.events();
    cx.spawn(async move |workspace, cx| {
        crate::run_preflight::pump_refusals(events, |message| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::unique::<ProjectProfileToast>(), message)
                            .on_click(crate::run_preflight::VERIFY_BUTTON, |window, cx| {
                                window.dispatch_action(Box::new(project_profile::Verify), cx)
                            }),
                        cx,
                    )
                })
                .is_ok()
        })
        .await;
    })
    .detach();
}

/// Every action of this feature, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<project_profile::Verify>(),
        TypeId::of::<project_profile::DeepVerify>(),
        TypeId::of::<project_profile::Dump>(),
    ]
}

/// Hides the actions from the command palette while `project_profile.enabled` is false and
/// shows them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = ProjectProfileSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// A toast of the actions.
pub struct ProjectProfileToast;

fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    workspace.show_toast(
        Toast::new(
            NotificationId::unique::<ProjectProfileToast>(),
            message.to_string(),
        ),
        cx,
    );
}

/// The profiles and the id of the only project repository open, or a toast saying why an
/// action cannot go on.
fn gate(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<(ProjectProfiles, String)> {
    let profiles = ProjectProfiles::try_global(cx)
        .filter(|_| ProjectProfileSettings::get_global(cx).enabled)
        .cloned();
    let Some(profiles) = profiles else {
        show_toast(workspace, OFF_MESSAGE, cx);
        return None;
    };
    let repos = bongos_work::OpenProjectRepos::listed(cx);
    let [project] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return None;
    };
    Some((profiles, project.repo().location().id.clone()))
}

/// Verifies the project of the window with `scope` and opens the report in a read-only buffer.
fn verify_into_buffer(
    workspace: &mut Workspace,
    scope: VerifyScope,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((profiles, project)) = gate(workspace, cx) else {
        return;
    };
    let title = format!("Project profile {}", crate::report::scope_title(&scope));
    let verifying = profiles.verify(&project, scope, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let report = verifying.await;
        let text = crate::report::report_text(&project, &report);
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_text_buffer(title, text, workspace, window, cx)
            })
            .ok();
    })
    .detach();
}

fn verify_action(
    workspace: &mut Workspace,
    _: &project_profile::Verify,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    verify_into_buffer(workspace, VerifyScope::Fast, window, cx);
}

fn deep_verify_action(
    workspace: &mut Workspace,
    _: &project_profile::DeepVerify,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    verify_into_buffer(workspace, VerifyScope::Deep, window, cx);
}

/// The file `project profile: dump` writes in `dir`.
pub fn dump_path(dir: &Path) -> PathBuf {
    dir.join(DUMP_FILE)
}

/// The dump of `project`, as [`crate::facts::dump_text`] writes it with the names of the
/// secrets this process keeps for it.
pub fn dump_of(profiles: &ProjectProfiles, project: &str, cx: &App) -> String {
    let cached = crate::lane_source::global_source(cx)
        .map(|source| source.cached_secret_names(project))
        .unwrap_or_default();
    crate::facts::dump_text(profiles, project, &cached)
}

/// Writes `text` to `path`, whole, making its folder first.
pub fn write_dump(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    bongos_work_model::files::write_atomic(path, text.as_bytes())
}

fn dump_action(
    workspace: &mut Workspace,
    _: &project_profile::Dump,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((profiles, project)) = gate(workspace, cx) else {
        return;
    };
    let text = dump_of(&profiles, &project, cx);
    let path = dump_path(paths::logs_dir());
    let message = format!("Wrote {}", path.display());
    let writing = cx
        .background_executor()
        .spawn(async move { write_dump(&path, &text) });
    cx.spawn(async move |workspace, cx| {
        let message = match writing.await {
            Ok(()) => message,
            Err(error) => format!("Could not write the project profile dump: {error}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}

/// Registers the handlers of the actions on `workspace`.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(verify_action);
    workspace.register_action(deep_verify_action);
    workspace.register_action(dump_action);
}
