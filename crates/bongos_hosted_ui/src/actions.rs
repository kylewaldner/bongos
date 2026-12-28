//! The actions `github::Requirements`, `github::Status` and `github::Sync`, their palette
//! filter and their handlers. While `github_lanes.enabled` is false the actions are hidden from
//! the command palette and a handler only says that GitHub-hosted lanes are off. While it is
//! true a handler reads on a background thread and opens the result in a read-only buffer.

use std::any::TypeId;

use bongos_lanes::github_host::GITHUB_OFF;
use bongos_lanes_ui::open_text_buffer;
use bongos_project_repo::{GithubLanesSettings, ProjectRepo};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, AppContext as _, Context, Window};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::seam::Seam;
use crate::source::{Command, produce_with_view};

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
            /// Generates the workflow files again and opens one pull request (or landing) with
            /// the changes; edited files are kept unless replaced.
            RegenerateWorkflows,
            /// Turns one of the GitHub-hosted switches on or off, after confirmation, as your
            /// own change to the settings file.
            Switch,
            /// Asks a live GitHub-hosted run to stop.
            CancelRun,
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
        TypeId::of::<github::RegenerateWorkflows>(),
        TypeId::of::<github::Switch>(),
        TypeId::of::<github::CancelRun>(),
    ]
}

fn enabled(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// Hides the actions from the command palette while `github_lanes.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and after the settings are
/// registered.
pub fn init_palette(cx: &mut App) {
    crate::graph_mark::register_section(cx);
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
    run_for(command, project.repo().clone(), true, workspace, window, cx);
}

/// `github: sync` for `repo`, whichever other projects are open: reads only that repository.
pub fn sync_for(
    repo: ProjectRepo,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    run_for(Command::Sync, repo, true, workspace, window, cx);
}

/// `github: sync` for `repo` that publishes the hosted view and opens no buffer, so the view
/// that asked for it stays on screen.
pub fn refresh_for(
    repo: ProjectRepo,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    run_for(Command::Sync, repo, false, workspace, window, cx);
}

fn run_for(
    command: Command,
    repo: ProjectRepo,
    open_buffer: bool,
    _workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project_id = repo.location().id.clone();
    let settings = bongos_lanes::github_host::plan_settings(cx);
    let seam = Seam::current(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let (buffer, view) = cx
            .background_spawn(async move {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs());
                let source = (seam.source)(repo, settings, seam.forge.clone());
                produce_with_view(command, &*source, now)
            })
            .await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                match view {
                    Some(Ok(view)) => {
                        bongos_lanes::github_host::publish_hosted_view(&project_id, view, cx)
                    }
                    Some(Err(error)) => {
                        show_toast(workspace, &format!("the hosted lanes: {error}"), cx)
                    }
                    None => {}
                }
                if open_buffer {
                    open_text_buffer(buffer.title, buffer.text, workspace, window, cx)
                }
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
    let settings = bongos_lanes::github_host::plan_settings(cx);
    let seam = Seam::current(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let for_proposal = repo.clone();
        let reader = seam.proposal.clone();
        let proposal = cx
            .background_spawn(async move { reader(&for_proposal, settings) })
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
        let for_detail = proposal.clone();
        let forge = seam.forge.clone();
        let detail = cx
            .background_spawn(
                async move { crate::set_up::confirmation_detail(&for_detail, &*forge) },
            )
            .await;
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
        let forge = seam.forge.clone();
        let text = cx
            .background_spawn(async move {
                crate::set_up::report_text(
                    &crate::set_up::apply_confirmed(&for_apply, &*forge),
                    &crate::set_up::scrub_for(&for_apply),
                )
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
        // Once the files are on the host's default branch (a pull request merged, a landing
        // done, within a bound): the verify job, and its record.
        let times = cx
            .update(|_, cx| crate::set_up::verify_times(cx))
            .unwrap_or_default();
        let forge = seam.forge.clone();
        let text = smol::unblock(move || {
            crate::set_up::verify_after_set_up(&proposal, &repo, &times, &*forge)
        })
        .await;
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
    })
    .detach();
}

fn regenerate(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
    let settings = bongos_lanes::github_host::plan_settings(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let for_plan = repo.clone();
        let planned = cx
            .background_spawn(async move {
                let proposal = crate::set_up::proposal_for(&for_plan, settings)?;
                let plan = crate::regenerate::plan_for(&proposal)?;
                Ok::<_, String>((proposal, plan))
            })
            .await;
        let open = |title: String, text: String, cx: &mut gpui::AsyncWindowContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_text_buffer(title, text, workspace, window, cx)
                })
                .ok();
        };
        let (proposal, plan) = match planned {
            Ok(planned) => planned,
            Err(text) => {
                let text = if text.ends_with('\n') {
                    text
                } else {
                    format!("{text}\n")
                };
                open(crate::regenerate::REGENERATE_TITLE.to_string(), text, cx);
                return;
            }
        };
        if !plan.has_changes() {
            open(
                crate::regenerate::REGENERATE_TITLE.to_string(),
                crate::regenerate::listing_text(&plan),
                cx,
            );
            return;
        }
        open(
            crate::regenerate::REGENERATE_TITLE.to_string(),
            crate::regenerate::listing_text(&plan),
            cx,
        );
        for file in plan.files.iter().filter(|file| file.shows_diff()) {
            open(
                crate::regenerate::diff_title(&file.path),
                crate::regenerate::diff_text(file),
                cx,
            );
        }
        let mut choices = bongos_hosted::set_up::Choices::default();
        for file in plan.questions() {
            let Some((question, label)) = crate::regenerate::question(file) else {
                continue;
            };
            let answer = workspace.update_in(cx, |_, window, cx| {
                window.prompt(
                    gpui::PromptLevel::Info,
                    &question,
                    None,
                    &[label, "Keep"],
                    cx,
                )
            });
            let Ok(answer) = answer else { return };
            crate::regenerate::record(&mut choices, file, answer.await == Ok(0));
        }
        let text = cx
            .background_spawn(async move {
                let report = crate::regenerate::apply_chosen(&proposal, &plan, &choices);
                crate::regenerate::report_text(&plan, &report, &crate::set_up::scrub_for(&proposal))
            })
            .await;
        open(crate::regenerate::REGENERATE_TITLE.to_string(), text, cx);
    })
    .detach();
}

fn switch(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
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
    let settings = bongos_lanes::github_host::plan_settings(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let open = |text: String, cx: &mut gpui::AsyncWindowContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_text_buffer(
                        crate::switch::SWITCH_TITLE.to_string(),
                        text,
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok();
        };
        let for_read = repo.clone();
        let context = cx
            .background_spawn(async move {
                let proposal = crate::set_up::proposal_for(&for_read, settings)?;
                crate::switch::read_context(
                    &for_read,
                    proposal,
                    bongos_lanes::github_host::actions_call(),
                )
            })
            .await;
        let context = match context {
            Ok(context) => context,
            Err(text) => {
                let text = if text.ends_with('\n') {
                    text
                } else {
                    format!("{text}\n")
                };
                open(text, cx);
                return;
            }
        };
        let current = bongos_hosted_model::HostedSettings::parse(&context.text)
            .map(|settings| settings.switches)
            .unwrap_or_default();
        let mut labels: Vec<String> = crate::switch::SWITCH_KEYS
            .iter()
            .map(|key| {
                let on = crate::switch::switch_value(&current, key).unwrap_or(false);
                format!("{key} ({})", if on { "on" } else { "off" })
            })
            .collect();
        labels.push("Cancel".to_string());
        let buttons: Vec<&str> = labels.iter().map(String::as_str).collect();
        let picked = workspace.update_in(cx, |_, window, cx| {
            window.prompt(gpui::PromptLevel::Info, "Which switch?", None, &buttons, cx)
        });
        let Ok(picked) = picked else { return };
        let Ok(index) = picked.await else { return };
        let Some(key) = crate::switch::SWITCH_KEYS.get(index).copied() else {
            return;
        };
        let on = !crate::switch::switch_value(&current, key).unwrap_or(false);
        let question = crate::switch::confirm_question(key, on);
        let answer = workspace.update_in(cx, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Info,
                &question,
                None,
                &["Change", "Cancel"],
                cx,
            )
        });
        let Ok(answer) = answer else { return };
        if answer.await != Ok(0) {
            return;
        }
        let author = workspace.update_in(cx, |_, window, cx| {
            bongos_work_model::commands::Context::at_keyboard(
                bongos_work_model::PersonAtKeyboard::from_action(window, cx),
            )
            .author
        });
        let Ok(author) = author else { return };
        let text = cx
            .background_spawn(async move {
                let input = crate::switch::SwitchInput {
                    text: &context.text,
                    author,
                    records: &context.records,
                    options: &context.options,
                };
                let lines = crate::switch::change_switch(
                    &input,
                    key,
                    on,
                    &bongos_forge::GhForge::new(),
                    &context.writes,
                );
                crate::switch::report_text(&lines)
            })
            .await;
        open(text, cx);
    })
    .detach();
}

fn cancel_run(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let repos = bongos_work::OpenProjectRepos::listed(cx);
    let [project] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    // The run selected in the Runs view, when the view shows one.
    let selected = workspace::buffers::surface::<bongos_workflow_ui::RunsPanel>(workspace, cx)
        .and_then(|panel| panel.read(cx).selected(cx));
    cancel_run_for(project.repo().clone(), selected, workspace, window, cx);
}

/// `github: cancel run` for `repo`. A live run `selected` skips the pick; the confirmation is
/// asked as ever.
pub fn cancel_run_for(
    repo: ProjectRepo,
    selected: Option<String>,
    _workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let settings = bongos_lanes::github_host::plan_settings(cx);
    let seam = Seam::current(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let open = |text: String, cx: &mut gpui::AsyncWindowContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_text_buffer(
                        crate::cancel::CANCEL_TITLE.to_string(),
                        text,
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok();
        };
        let for_live = repo.clone();
        let for_seam = seam.clone();
        let read = cx
            .background_spawn(
                async move { crate::cancel::read_live(&for_live, settings, &for_seam) },
            )
            .await;
        let read = match read {
            Ok(read) => read,
            Err(text) => {
                open(text, cx);
                return;
            }
        };
        let run = match crate::cancel::choose_run(read.live.clone(), selected.as_deref()) {
            crate::cancel::CancelChoice::Run(run) => run,
            crate::cancel::CancelChoice::Nothing => {
                open(
                    "no hosted lane run is live; nothing to cancel\n".to_string(),
                    cx,
                );
                return;
            }
            crate::cancel::CancelChoice::Pick(runs) => {
                let mut labels: Vec<String> = runs.iter().map(|run| run.label()).collect();
                labels.push("Keep".to_string());
                let buttons: Vec<&str> = labels.iter().map(String::as_str).collect();
                let picked = workspace.update_in(cx, |_, window, cx| {
                    window.prompt(
                        gpui::PromptLevel::Info,
                        "Which run should cancel?",
                        None,
                        &buttons,
                        cx,
                    )
                });
                let Ok(picked) = picked else { return };
                let Ok(index) = picked.await else { return };
                let Some(run) = runs.get(index).cloned() else {
                    return;
                };
                run
            }
        };
        let for_target = repo.clone();
        let read_target = seam.target.clone();
        let target = cx
            .background_spawn(async move { read_target(&for_target, &read, &run) })
            .await;
        let target = match target {
            Ok(target) => target,
            Err(text) => {
                open(text, cx);
                return;
            }
        };
        let question = format!("Ask run {} to cancel?", target.run_id);
        let answer = workspace.update_in(cx, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Info,
                &question,
                None,
                &["Cancel run", "Keep"],
                cx,
            )
        });
        let Ok(answer) = answer else { return };
        if answer.await != Ok(0) {
            return;
        }
        let for_write = repo.clone();
        let run_id = target.run_id.to_string();
        let progress_seconds = target.progress_seconds;
        let holds = target.lane_holds_task;
        let written = cx
            .background_spawn(async move {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |elapsed| elapsed.as_secs());
                let store = crate::cancel::RepoCancelStore { repo: &for_write };
                crate::cancel::request_cancel(&store, &run_id, now).map(|outcome| (outcome, now))
            })
            .await;
        let (outcome, now) = match written {
            Ok(written) => written,
            Err(error) => {
                open(format!("FAILED, writing the cancel record: {error}\n"), cx);
                return;
            }
        };
        let offered = match &outcome {
            crate::cancel::CancelOutcome::AlreadyRequested { at: Some(at) } => {
                crate::cancel::offer_run_cancel(
                    crate::cancel::intervals_elapsed(*at, now, progress_seconds),
                    holds,
                )
            }
            _ => false,
        };
        let mut text =
            crate::cancel::outcome_lines(&target.run_id.to_string(), &outcome, offered).join("\n");
        text.push('\n');
        open(text.clone(), cx);
        if !offered {
            return;
        }
        let answer = workspace.update_in(cx, |_, window, cx| {
            window.prompt(
                gpui::PromptLevel::Info,
                "Cancel the run through GitHub now?",
                None,
                &["Cancel through GitHub", "Keep"],
                cx,
            )
        });
        let Ok(answer) = answer else { return };
        if answer.await != Ok(0) {
            return;
        }
        let forge = seam.forge.clone();
        let line = cx
            .background_spawn(async move {
                crate::cancel::cancel_through_forge(
                    &*forge,
                    &target.call,
                    &target.host,
                    target.run_id,
                )
            })
            .await;
        open(format!("{line}\n"), cx);
    })
    .detach();
}

/// Registers the handlers of the actions on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(
        |workspace, _: &github::Switch, window: &mut Window, cx: &mut Context<Workspace>| {
            switch(workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace, _: &github::CancelRun, window: &mut Window, cx: &mut Context<Workspace>| {
            cancel_run(workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace,
         _: &github::RegenerateWorkflows,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            regenerate(workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace, _: &github::SetUp, window: &mut Window, cx: &mut Context<Workspace>| {
            set_up(workspace, window, cx);
        },
    );
    register_command::<github::Requirements>(workspace, Command::Requirements);
    register_command::<github::Status>(workspace, Command::Status);
    register_command::<github::Sync>(workspace, Command::Sync);
}
