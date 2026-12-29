//! The actions `github::Requirements`, `github::Status` and `github::Sync`, their palette
//! filter and their handlers. While `github_lanes.enabled` is false the actions are hidden from
//! the command palette and a handler only says that GitHub-hosted lanes are off. While it is
//! true a handler reads on a background thread and opens the result in a read-only buffer.

use std::any::TypeId;

use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_lanes::github_host::GITHUB_OFF;
use bongos_lanes_ui::{open_text_buffer, open_text_buffer_with};
use bongos_project_repo::{GithubLanesSettings, ProjectRepo};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, AppContext as _, Context, Task, Window};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::render::REFUSAL_TITLE;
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
            /// Releases a task kept halted on GitHub-hosted lanes, picked from a list, after
            /// confirmation.
            ReleaseTask,
            /// Clears the recorded pause of GitHub-hosted lanes, after confirmation.
            ClearPause,
            /// Shows the evidence record of a run, picked from the tasks kept halted.
            ShowEvidence,
            /// Acts on the line under the cursor of the status buffer: releases a held task or
            /// clears the pause, after confirmation.
            ActOnStatusLine,
        ]
    );

    /// Shows the evidence record of the named run (the Runs view's `e` on a hosted run).
    #[derive(
        Clone, Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action,
    )]
    #[action(namespace = github)]
    #[serde(deny_unknown_fields)]
    pub struct ShowEvidenceFor {
        /// The id of the run whose evidence to show.
        pub run: String,
    }

    /// Releases a task kept halted on GitHub-hosted lanes, offering `task` first, after
    /// confirmation.
    #[derive(
        Clone, Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action,
    )]
    #[action(namespace = github)]
    #[serde(deny_unknown_fields)]
    pub struct ReleaseTaskFor {
        /// The id of the task to offer first.
        pub task: String,
    }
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
        TypeId::of::<github::ReleaseTask>(),
        TypeId::of::<github::ReleaseTaskFor>(),
        TypeId::of::<github::ClearPause>(),
        TypeId::of::<github::ShowEvidence>(),
        TypeId::of::<github::ShowEvidenceFor>(),
        TypeId::of::<github::ActOnStatusLine>(),
    ]
}

pub(crate) fn enabled(cx: &App) -> bool {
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

/// The open project repositories, each with its project id.
fn open_repos(cx: &App) -> Vec<(String, ProjectRepo)> {
    bongos_work::OpenProjectRepos::listed(cx)
        .iter()
        .map(|project| (project.repo().location().id.clone(), project.repo().clone()))
        .collect()
}

/// The project repository a window command acts on, once it may act there: [`hosted_target_among`]
/// over the open projects, a project under local authority refused.
pub(crate) fn hosted_target(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Task<Option<ProjectRepo>>> {
    hosted_target_among(
        open_repos(cx),
        |repo| smol::block_on(bongos_lanes::github_host::in_transaction(repo)),
        workspace,
        window,
        cx,
    )
}

/// The target a window command acts on among `targets` (each named): `None` with a toast of
/// [`OFF_MESSAGE`] while `github_lanes.enabled` is false, or of [`ONE_PROJECT_MESSAGE`] with no
/// target. One target is taken; with several a prompt names each and the answer is taken. Then a
/// target under local authority (`local_authority`, run on a background thread) shows
/// [`AUTHORITY_REFUSAL`] in the result buffer and the task ends with `None`, before anything else
/// is read.
pub(crate) fn hosted_target_among<T: Clone + Send + 'static>(
    targets: Vec<(String, T)>,
    local_authority: fn(&T) -> bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Task<Option<T>>> {
    if !enabled(cx) {
        show_toast(workspace, OFF_MESSAGE, cx);
        return None;
    }
    if targets.is_empty() {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return None;
    }
    let picked = if targets.len() == 1 {
        None
    } else {
        let mut labels: Vec<String> = targets.iter().map(|(name, _)| name.clone()).collect();
        labels.push("Cancel".to_string());
        let buttons: Vec<&str> = labels.iter().map(String::as_str).collect();
        let detail = targets
            .iter()
            .map(|(name, _)| name.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        Some(window.prompt(
            gpui::PromptLevel::Info,
            "Which project?",
            Some(&detail),
            &buttons,
            cx,
        ))
    };
    Some(cx.spawn_in(window, async move |workspace, cx| {
        let target = match picked {
            None => targets.into_iter().next()?.1,
            Some(answer) => {
                let index = answer.await.ok()?;
                targets.into_iter().nth(index)?.1
            }
        };
        let for_check = target.clone();
        let local = cx
            .background_spawn(async move { local_authority(&for_check) })
            .await;
        if local {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_result(
                        REFUSAL_TITLE.to_string(),
                        format!("{AUTHORITY_REFUSAL}\n"),
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok();
            return None;
        }
        Some(target)
    }))
}

/// The buffers a command opened, for tests: title and text.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct OpenedResults(pub Vec<(String, String)>);

#[cfg(test)]
impl gpui::Global for OpenedResults {}

/// Opens `text` in the hosted result buffer titled `title`. Under test it is recorded instead.
pub(crate) fn open_result(
    title: String,
    text: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    #[cfg(test)]
    {
        let _ = (workspace, window);
        cx.default_global::<OpenedResults>().0.push((title, text));
    }
    #[cfg(not(test))]
    open_text_buffer(title, text, workspace, window, cx);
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
                    if command == Command::Status {
                        open_text_buffer_with(
                            buffer.title,
                            buffer.text,
                            crate::status_line::attach,
                            workspace,
                            window,
                            cx,
                        )
                    } else {
                        open_text_buffer(buffer.title, buffer.text, workspace, window, cx)
                    }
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
    set_up_for(project.repo().clone(), workspace, window, cx);
}

/// `github: set up` for `repo`: reads the input and the listing on a background thread, then runs
/// the set up session on a blocking thread while one task on the window answers its asks (the
/// confirmation, the set up buffer, the verify buffer). Once the window closes no ask is answered:
/// a pending confirmation is a no and nothing is written.
pub fn set_up_for(
    repo: ProjectRepo,
    _workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    use crate::set_up::{
        CONFIRM_QUESTION, SET_UP_TITLE, SetUpEvents, WaitClock, WindowAsk, WindowFrontEnd,
        confirmation_detail, propose_error_text, scrub_for_input, with_call_token,
    };
    use bongos_hosted_setup::session::{SetUpEnding, SetUpSession, propose};
    use bongos_hosted_setup::set_up::SetUpVerify;

    let settings = bongos_lanes::github_host::plan_settings(cx);
    let seam = Seam::current(cx);
    let times = crate::set_up::verify_times(cx);
    let limits = bongos_lanes::github_host::api_limits(cx);
    let events = SetUpEvents::current(cx);
    let window_id = window.window_handle().window_id();
    let (closed_tx, closed) = smol::channel::bounded::<()>(1);
    let closing = cx.on_window_closed(move |_, closed_id| {
        if closed_id == window_id {
            closed_tx.try_send(()).ok();
        }
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let _closing = closing;
        let open = |title: &str, text: String, cx: &mut gpui::AsyncWindowContext| {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    open_result(title.to_string(), text, workspace, window, cx)
                })
                .is_ok()
        };
        let for_read = seam.clone();
        let for_repo = repo.clone();
        let read = cx
            .background_spawn(async move {
                let call = (for_read.call)();
                let mut input = match (for_read.input)(&for_repo, settings) {
                    Ok(input) => input,
                    Err(error) => {
                        let env = |name: &str| std::env::var(name).ok();
                        let scrub =
                            with_call_token(bongos_hosted_setup::plan::fallback_scrub(&env), &call);
                        return Err(scrub.text(&error));
                    }
                };
                input.call = call;
                let scrub = scrub_for_input(&input);
                match propose(&input, &*for_read.forge) {
                    Ok(proposed) => Ok((input, proposed, scrub)),
                    Err(error) => Err(scrub.text(&propose_error_text(&error))),
                }
            })
            .await;
        let (input, proposed, scrub) = match read {
            Ok(read) => read,
            Err(text) => {
                let text = if text.ends_with('\n') {
                    text
                } else {
                    format!("{text}\n")
                };
                open(SET_UP_TITLE, text, cx);
                events.note("done");
                return;
            }
        };

        let (asks, answers) = smol::channel::unbounded();
        let front = WindowFrontEnd::new(asks, scrub.clone());
        let session_events = events.clone();
        smol::unblock(move || {
            let writes = (seam.writes)(&proposed.proposal);
            let mut read_record = || (seam.record)(&repo);
            let wait_clock = WaitClock(&*seam.clock);
            let ending = smol::block_on(
                SetUpSession {
                    input: &input,
                    forge: &*seam.forge,
                    writes: &*writes,
                    limits,
                    clock: &*seam.clock,
                    verify: Some(SetUpVerify {
                        times,
                        nonce: bongos_hosted::verify_wait::new_nonce(),
                        no_wait: false,
                        clock: &wait_clock,
                        read_record: &mut read_record,
                        rules: bongos_hosted::offline::RULES,
                    }),
                }
                .run(&proposed, &front),
            );
            drop(front);
            session_events.note(match ending {
                SetUpEnding::Declined => "session declined",
                SetUpEnding::Finished(_) => "session finished",
            });
        })
        .detach();

        // Answers until the session drops its front end, or the window closes.
        while let Some(Ok(ask)) = unless_closed(answers.recv(), &closed).await {
            match ask {
                WindowAsk::Confirm(listing, answer) => {
                    let detail = confirmation_detail(&listing, &scrub);
                    let prompt = workspace.update_in(cx, |_, window, cx| {
                        window.prompt(
                            gpui::PromptLevel::Info,
                            CONFIRM_QUESTION,
                            Some(&detail),
                            &["Set up", "Cancel"],
                            cx,
                        )
                    });
                    let Ok(prompt) = prompt else { break };
                    events.note("prompt");
                    let Some(response) = unless_closed(prompt, &closed).await else {
                        break;
                    };
                    answer.try_send(response == Ok(0)).ok();
                }
                WindowAsk::Report(title, text) => {
                    if !open(&title, text, cx) {
                        break;
                    }
                    events.note(&format!("report {title}"));
                }
            }
        }
        events.note("done");
    })
    .detach();
}

/// `future`'s output, or `None` once the window closed (`closed` received, or its sender is gone).
/// A close that comes with the output wins.
async fn unless_closed<T>(
    future: impl std::future::Future<Output = T>,
    closed: &smol::channel::Receiver<()>,
) -> Option<T> {
    smol::future::or(
        async {
            closed.recv().await.ok();
            None
        },
        async { Some(future.await) },
    )
    .await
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
    let seam = Seam::current(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let for_plan = repo.clone();
        let reader = seam.proposal.clone();
        let forge = seam.forge.clone();
        let call = (seam.call)();
        let for_forge = forge.clone();
        let for_call = call.clone();
        let planned = cx
            .background_spawn(async move {
                let proposal = reader(&for_plan, settings)?;
                let plan = crate::regenerate::plan_for(&proposal, &*for_forge, &for_call)?;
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
                let report =
                    crate::regenerate::apply_chosen(&proposal, &plan, &choices, &*forge, &call);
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
    let seam = Seam::current(cx);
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
        let reader = seam.proposal.clone();
        let call = (seam.call)();
        let context = cx
            .background_spawn(async move {
                let proposal = reader(&for_read, settings)?;
                crate::switch::read_context(&for_read, proposal, call)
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
                let lines =
                    crate::switch::change_switch(&input, key, on, &*seam.forge, &context.writes);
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
        |workspace, _: &github::ReleaseTask, window: &mut Window, cx: &mut Context<Workspace>| {
            crate::release::release_task(None, workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace,
         action: &github::ReleaseTaskFor,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            crate::release::release_task(Some(action.task.clone()), workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace, _: &github::ClearPause, window: &mut Window, cx: &mut Context<Workspace>| {
            crate::clear_pause::clear_pause(workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace, _: &github::ShowEvidence, window: &mut Window, cx: &mut Context<Workspace>| {
            crate::evidence::show_evidence(None, workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace,
         action: &github::ShowEvidenceFor,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            crate::evidence::show_evidence(Some(action.run.clone()), workspace, window, cx);
        },
    );
    workspace.register_action(
        |workspace,
         _: &github::ActOnStatusLine,
         window: &mut Window,
         cx: &mut Context<Workspace>| {
            crate::status_line::act_on_status_line(workspace, window, cx);
        },
    );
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
