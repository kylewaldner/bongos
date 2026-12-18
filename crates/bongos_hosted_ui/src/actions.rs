//! The actions `github::Requirements`, `github::Status` and `github::Sync`, their palette
//! filter and their handlers. While `github_lanes.enabled` is false the actions are hidden from
//! the command palette and a handler only says that GitHub-hosted lanes are off. While it is
//! true a handler reads on a background thread and opens the result in a read-only buffer.

use std::any::TypeId;

use bongos_lanes::github_host::GITHUB_OFF;
use bongos_lanes_ui::open_text_buffer;
use bongos_project_repo::GithubLanesSettings;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, AppContext as _, Context, Window};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::repo_source::RepoSource;
use crate::source::{Command, produce};

/// The actions, in the `github` namespace.
pub mod github {
    use gpui::actions;

    actions!(
        github,
        [
            /// Shows what the GitHub-hosted lanes of the project need outside bongos.
            Requirements,
            /// Shows the caps, the switches, the last pass and the last verify.
            Status,
            /// Refreshes the shared state and lists the workflow runs.
            Sync,
            /// Writes the workflow files and the timer environment GitHub-hosted lanes need,
            /// after confirmation.
            SetUp,
        ]
    );
}

/// What a command says while `github_lanes.enabled` is false.
pub const OFF_MESSAGE: &str = GITHUB_OFF;

/// What a command says when it cannot tell which project it is for.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to use GitHub-hosted lanes";

/// A toast of the commands.
pub struct HostedToast;

/// The message of the last toast, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl gpui::Global for LastToast {}

/// Every action of the module, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<github::Requirements>(),
        TypeId::of::<github::Status>(),
        TypeId::of::<github::Sync>(),
        TypeId::of::<github::SetUp>(),
    ]
}

fn enabled(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// Hides the actions from the command palette while `github_lanes.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and after the settings are
/// registered.
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = enabled(cx);
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

pub(crate) fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<HostedToast>(), message.to_string()),
        cx,
    );
}

fn register_command<A: gpui::Action>(workspace: &mut Workspace, command: Command) {
    workspace.register_action(
        move |workspace, _: &A, window: &mut Window, cx: &mut Context<Workspace>| {
            run(command, workspace, window, cx);
        },
    );
}

fn run(
    command: Command,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let repos = bongos_work::OpenProjectRepos::listed(cx);
    let [project] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let repo = project.repo().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let buffer = cx
            .background_spawn(async move {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs());
                produce(command, &RepoSource::new(repo), now)
            })
            .await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_text_buffer(buffer.title, buffer.text, workspace, window, cx)
            })
            .ok();
    })
    .detach();
}

fn set_up(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let repos = bongos_work::OpenProjectRepos::listed(cx);
    let [project] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let repo = project.repo().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let for_proposal = repo.clone();
        let proposal = cx
            .background_spawn(async move { crate::set_up::proposal_for(&for_proposal) })
            .await;
        let proposal = match proposal {
            Ok(proposal) => proposal,
            Err(text) => {
                let text = if text.ends_with('\n') {
                    text
                } else {
                    format!("{text}\n")
                };
                workspace
                    .update_in(cx, |workspace, window, cx| {
                        open_text_buffer(
                            crate::set_up::SET_UP_TITLE.to_string(),
                            text,
                            workspace,
                            window,
                            cx,
                        )
                    })
                    .ok();
                return;
            }
        };
        let detail = crate::set_up::confirmation_detail(&proposal);
        let answer = workspace.update_in(cx, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Info,
                crate::set_up::CONFIRM_QUESTION,
                Some(&detail),
                &["Set up", "Cancel"],
                cx,
            )
        });
        let Ok(answer) = answer else { return };
        if answer.await != Ok(0) {
            return;
        }
        let for_apply = proposal.clone();
        let text = cx
            .background_spawn(async move {
                crate::set_up::report_text(&crate::set_up::apply_confirmed(&for_apply))
            })
            .await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_text_buffer(
                    crate::set_up::SET_UP_TITLE.to_string(),
                    text,
                    workspace,
                    window,
                    cx,
                )
            })
            .ok();
        // Once the files are on the host's default branch: the verify job, and its record.
        let verified =
            smol::unblock(move || crate::set_up::verify_after_set_up(&proposal, &repo)).await;
        if let Some(text) = verified {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_text_buffer(
                        crate::set_up::VERIFY_TITLE.to_string(),
                        text,
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok();
        }
    })
    .detach();
}

/// Registers the handlers of the four actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &github::SetUp, window: &mut Window, cx: &mut Context<Workspace>| {
            set_up(workspace, window, cx);
        },
    );
    register_command::<github::Requirements>(workspace, Command::Requirements);
    register_command::<github::Status>(workspace, Command::Status);
    register_command::<github::Sync>(workspace, Command::Sync);
}
