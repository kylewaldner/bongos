//! The `project_profile` actions, in the command palette and hidden from it while
//! `project_profile.enabled` is false (dispatched by name then, they show a toast that project
//! profiles are off). None is bound to a key here.
//!
//! - `project profile: verify` and `project profile: deep verify` verify the active profile of
//!   the project open in the window and show the report in a read-only buffer; only the deep
//!   one runs the `deep` requirements.
//! - `project profile: dump` writes `project-profile.txt` in the logs folder: the active
//!   profile, the environment facts, the last verify, the text of the status view and the rows of
//!   the Lanes view section, with no secret value.
//! - `project profile: install` picks a profile of master and opens its confirmation view
//!   (see [`crate::install_view`]); a prefix argument opens it to show only.
//! - `project profile: uninstall` and `project profile: show installed` (see
//!   [`crate::installed_view`]).
//! - `project profile: status` opens the view of the active project profile
//!   ([`crate::view::ProjectProfileView`]); `project profile: show changes` lists what a landed
//!   change left undone on this machine ([`crate::changes`]).
//! - `project profile: new` makes a working copy holding a copy of the active project profile
//!   (or a skeleton) and opens its `profile.toml`; `project profile: show` opens a project
//!   profile of master read-only; `project profile: validate` lists the problems of the working
//!   copy of the focused editor, else of master ([`crate::authoring`]).
//!
//! - `project: check definitions` runs the definitions check over the open project's repository and
//!   shows the report in the same view as `validate`, which shows the same report of the checked
//!   folder's checkout.
//! - `project profile: switch` sets which profile is active (see [`crate::switch`]).
//!
//! The handlers that change something take the person from the window's action: `new` builds its
//! context with `Context::at_keyboard(PersonAtKeyboard::from_action(window, cx))`.

use std::any::TypeId;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_definitions_check::MachineFacts;
use bongos_lanes_ui::open_text_buffer;
use bongos_project_repo::{ChangeFilter, ProjectRepositorySettings, clean_name};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use command_palette_hooks::{FeatureGate, register_gated_action};
use editor::Editor;
use gpui::{Action as _, App, AppContext as _, AsyncWindowContext, Context, Window};
use settings::Settings as _;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::check_report::{check_report, report_view};
use crate::install_view::project_profile_install;
use crate::problems_view::{ProblemsView, project_profile_problems};
use crate::view::project_profile_status;
use bongos_project_profile::ProjectProfileSettings;
use bongos_project_profile::authoring::{self, Folders};
use bongos_project_profile::commits::CommitProfiles;
use bongos_project_profile::dump::{OFF_MESSAGE, dump_of, dump_path, write_dump};
use bongos_project_profile::install_review::profile_choices;
use bongos_project_profile::lane_source::ProfileLaneSource;
use bongos_project_profile::profiles::ProjectProfiles;
use bongos_project_profile::verify::VerifyScope;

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
            /// Picks a project profile of master and shows what installing it does, for review
            /// and confirmation; with a prefix argument it only shows it.
            Install,
            /// Shows what uninstalling the installed project profile removes, keeps and cannot
            /// reverse, and uninstalls it once confirmed.
            Uninstall,
            /// Lists every project profile installed on this machine; `u` on a row uninstalls it.
            ShowInstalled,
            /// Shows the status of the active project profile: what is installed, the last
            /// verify, the effective values and what a landed change left undone.
            Status,
            /// Lists the differences between master's active project profile and what is
            /// installed on this machine.
            ShowChanges,
            /// Makes a working copy holding a copy of the active project profile, or a
            /// skeleton, and opens its profile.toml.
            New,
            /// Opens a project profile of master, read-only.
            Show,
            /// Lists the problems of the project profiles of the working copy of the focused
            /// editor, else of master.
            Validate,
            /// Makes another project profile the active one on this machine; it installs and
            /// uninstalls nothing, and is refused while a lane runs.
            Switch,
        ]
    );
}

pub mod project {
    use gpui::actions;

    actions!(
        project,
        [
            /// Checks the definitions of the open project's repository and lists the problems.
            CheckDefinitions,
        ]
    );
}

/// The toast of an action with no single project repository open in the window.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to use its project profile";

pub fn init(cx: &mut App) {
    // A prefix argument opens the install view in its show-only form.
    bongos_emacs::prefix_arg::declare(
        cx,
        project_profile::Install::name_for_type(),
        bongos_emacs::prefix_arg::Meaning::Reads,
    );
    cx.observe_new(
        |workspace: &mut Workspace, _, cx: &mut Context<Workspace>| {
            watch_refusals(workspace, cx);
            if let Some(profiles) = ProjectProfiles::try_global(cx)
                .filter(|profiles| profiles.is_enabled())
                .cloned()
            {
                crate::installed_view::show_misses(profiles.store().clone(), cx);
            }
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
        bongos_project_profile::run_preflight::pump_refusals(events, |message| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.show_toast(
                        Toast::new(NotificationId::unique::<ProjectProfileToast>(), message)
                            .on_click(
                                bongos_project_profile::run_preflight::VERIFY_BUTTON,
                                |window, cx| {
                                    window.dispatch_action(Box::new(project_profile::Verify), cx)
                                },
                            ),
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
        TypeId::of::<project_profile::Install>(),
        TypeId::of::<project_profile::Uninstall>(),
        TypeId::of::<project_profile::ShowInstalled>(),
        TypeId::of::<project_profile::Status>(),
        TypeId::of::<project_profile::ShowChanges>(),
        TypeId::of::<project_profile::New>(),
        TypeId::of::<project_profile::Show>(),
        TypeId::of::<project_profile::Validate>(),
        TypeId::of::<project::CheckDefinitions>(),
        TypeId::of::<project_profile_status::VerifyNow>(),
        TypeId::of::<project_profile_problems::OpenProblem>(),
        TypeId::of::<project_profile::Switch>(),
        TypeId::of::<project_profile_install::OpenFile>(),
        TypeId::of::<project_profile_install::Confirm>(),
        TypeId::of::<project_profile_install::InstallAnyway>(),
        TypeId::of::<project_profile_install::Cancel>(),
        TypeId::of::<project_profile_install::ToggleReplace>(),
        TypeId::of::<project_profile_install::ToggleCreated>(),
        TypeId::of::<project_profile_install::ToggleLoggedOut>(),
        TypeId::of::<project_profile_install::UninstallRow>(),
    ]
}

/// The palette gate of the actions: shown while `project_profile.enabled` is true.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("project_profile", action_types(), settings_enabled)
}

/// Hides the actions from the command palette while `project_profile.enabled` is false and
/// shows them while it is true. Call after `command_palette_hooks::init` and [`crate::init`];
/// calling it again does nothing.
pub fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
}

fn settings_enabled(cx: &App) -> bool {
    ProjectProfileSettings::get_global(cx).enabled
}

/// Whether a handler may act: the setting is on and the profiles exist.
fn profiles_enabled(cx: &App) -> bool {
    ProjectProfiles::try_global(cx).is_some() && settings_enabled(cx)
}

fn show_off_toast(workspace: &mut Workspace, _: &mut Window, cx: &mut Context<Workspace>) {
    show_toast(workspace, OFF_MESSAGE, cx);
}

/// The off answer of `project profile: install`: it still takes the prefix argument, as the
/// handler does.
fn show_install_off_toast(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    bongos_emacs::prefix_arg::take(window, cx);
    show_toast(workspace, OFF_MESSAGE, cx);
}

/// A toast of the actions.
pub struct ProjectProfileToast;

pub(crate) fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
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
    let title = format!(
        "Project profile {}",
        bongos_project_profile::report::scope_title(&scope)
    );
    let verifying = profiles.verify(&project, scope, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let report = verifying.await;
        let text = bongos_project_profile::report::report_text(&project, &report);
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

fn dump_action(
    workspace: &mut Workspace,
    _: &project_profile::Dump,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((profiles, project)) = gate(workspace, cx) else {
        return;
    };
    let mut text = dump_of(&profiles, &project, cx);
    // The status view and the Lanes view section as text, so a script can read what they say.
    let view = bongos_project_profile::lane_source::global_source(cx).map(|source| {
        let section = crate::view::section_rows(&source, std::slice::from_ref(&project));
        (crate::view::Inputs::gather(&source, &project), section)
    });
    let path = dump_path(paths::logs_dir());
    let message = format!("Wrote {}", path.display());
    let writing = cx.background_executor().spawn(async move {
        if let Some((inputs, section)) = view {
            text.push_str("\nstatus view:\n");
            text.push_str(&inputs.text());
            text.push_str("\nLanes view section:\n");
            for row in section {
                text.push_str(&format!("  {row}\n"));
            }
        }
        write_dump(&path, &text)
    });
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

fn install_action(
    workspace: &mut Workspace,
    _: &project_profile::Install,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let show_only = bongos_emacs::prefix_arg::take(window, cx).is_some();
    let Some((_, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = bongos_project_profile::lane_source::global_source(cx) else {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    };
    let repository = bongos_work::OpenProjectRepos::listed(cx)
        .iter()
        .map(|loaded| loaded.repo().location())
        .find(|location| location.id == project)
        .map(|location| location.repository.to_string_lossy().into_owned());
    crate::install_view::install_command(source, project, repository, show_only, window, cx);
}

fn status_action(
    workspace: &mut Workspace,
    _: &project_profile::Status,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, project)) = gate(workspace, cx) else {
        return;
    };
    crate::view::open(project, workspace, window, cx);
}

/// The text of `project profile: show changes`; reads the store and the machine's paths, so it
/// runs off the main thread.
fn show_changes_action(
    workspace: &mut Workspace,
    _: &project_profile::ShowChanges,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(inputs) = bongos_project_profile::lane_source::global_source(cx)
        .and_then(|source| bongos_project_profile::changes::PlanInputs::of(&source, &project))
    else {
        show_toast(workspace, crate::view::NO_ACTIVE, cx);
        return;
    };
    let changes = cx.background_spawn(async move { inputs.changes() });
    cx.spawn_in(window, async move |workspace, cx| {
        let text = changes.await.text();
        workspace
            .update_in(cx, |workspace, window, cx| {
                open_text_buffer(
                    "Project profile changes".to_string(),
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

/// Master's verified commit and its project profiles, read for `project`.
async fn read_master(
    source: &ProfileLaneSource,
    project: &str,
    cx: &mut AsyncWindowContext,
) -> Result<(String, Arc<CommitProfiles>), String> {
    let repos = source.repos().clone();
    let pinned = {
        let project = project.to_string();
        cx.background_spawn(async move { repos.verified_commit(&project) })
            .await
    };
    let Some(commit) = pinned else {
        return Err("The project has no verified master commit yet".to_string());
    };
    let loading = cx
        .update(|_, cx| source.load_commit(project, &commit, cx))
        .map_err(|error| format!("{error:#}"))?;
    match loading.await {
        Some(at) => Ok((commit, at)),
        None => Err(format!("Master commit {commit} cannot be read")),
    }
}

/// The project's repository open in the window, with the id `project`.
fn repo_of(project: &str, cx: &App) -> Option<bongos_project_repo::ProjectRepo> {
    bongos_work::OpenProjectRepos::listed(cx)
        .iter()
        .find(|loaded| loaded.repo().location().id == project)
        .map(|loaded| loaded.repo().clone())
}

fn show_action(
    workspace: &mut Workspace,
    _: &project_profile::Show,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = bongos_project_profile::lane_source::global_source(cx) else {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let read = read_master(&source, &project, cx).await;
        let (commit, at) = match read {
            Ok(read) => read,
            Err(message) => {
                workspace
                    .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
                    .ok();
                return;
            }
        };
        let facts = source.facts();
        let host = source.machine_tokens().host.clone();
        let listed = at.clone();
        let choices = cx
            .background_spawn(async move { profile_choices(&listed, &*facts, &host) })
            .await;
        if choices.is_empty() {
            let message = format!("Master has no project profile at {commit}");
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
                .ok();
            return;
        }
        let (slugs, labels): (Vec<String>, Vec<String>) = choices.into_iter().unzip();
        workspace
            .update_in(cx, |workspace, window, cx| {
                bongos_work::pick(
                    workspace,
                    "Show which project profile",
                    labels,
                    0,
                    Box::new(move |index, workspace, window, cx| {
                        let Some(slug) = slugs.get(index) else {
                            return;
                        };
                        match authoring::master_profile_text(&at, slug) {
                            Some(text) => open_text_buffer(
                                format!("Project profile {slug} (master)"),
                                text,
                                workspace,
                                window,
                                cx,
                            ),
                            None => show_toast(
                                workspace,
                                &format!("Project profile {slug} has no profile.toml on master"),
                                cx,
                            ),
                        }
                    }),
                    window,
                    cx,
                );
            })
            .ok();
    })
    .detach();
}

fn new_action(
    workspace: &mut Workspace,
    _: &project_profile::New,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((profiles, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = bongos_project_profile::lane_source::global_source(cx) else {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    };
    let Some(repo) = repo_of(&project, cx) else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let author = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx)).author;
    let active = profiles.active(&project);
    let host = source.machine_tokens().host.clone();
    let prefix = ProjectRepositorySettings::get_global(cx)
        .branch_prefix
        .clone();
    bongos_work::ask(
        workspace,
        "Name of the new project profile",
        "",
        false,
        Box::new(move |name, workspace, window, cx| {
            let start = move |copy_of: Option<String>,
                              workspace: &mut Workspace,
                              window: &mut Window,
                              cx: &mut Context<Workspace>| {
                make_new(
                    repo, author, prefix, name, copy_of, host, workspace, window, cx,
                )
            };
            match active {
                None => start(None, workspace, window, cx),
                Some(active) => {
                    let labels = vec![
                        format!("a copy of {} ({})", active.name, active.slug),
                        "an empty skeleton".to_string(),
                    ];
                    bongos_work::pick(
                        workspace,
                        "Start the new project profile from",
                        labels,
                        0,
                        Box::new(move |index, workspace, window, cx| {
                            let copy_of = (index == 0).then(|| active.slug.clone());
                            start(copy_of, workspace, window, cx)
                        }),
                        window,
                        cx,
                    );
                }
            }
        }),
        window,
        cx,
    );
}

/// Makes the working copy and the project profile folder in it, then opens its `profile.toml`.
#[allow(clippy::too_many_arguments)]
fn make_new(
    repo: bongos_project_repo::ProjectRepo,
    author: bongos_work_model::Author,
    prefix: String,
    name: String,
    copy_of: Option<String>,
    host: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let slug = match clean_name(&name) {
        Ok(slug) => slug,
        Err(error) => {
            show_toast(workspace, &format!("{error:#}"), cx);
            return;
        }
    };
    let creating = bongos_work::working_copy_to_edit(repo, slug.clone(), None, author, prefix, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let made = match creating.await {
            Ok(definitions) => {
                cx.background_spawn(async move {
                    authoring::make_profile_folder(
                        &definitions,
                        copy_of.as_deref(),
                        &slug,
                        &name,
                        &host,
                    )
                })
                .await
            }
            Err(error) => Err(error),
        };
        workspace
            .update_in(cx, |workspace, window, cx| match made {
                Ok(file) => bongos_work::open_file_at_line(file, 0, workspace, window, cx),
                Err(error) => show_toast(
                    workspace,
                    &format!("Could not make the project profile: {error:#}"),
                    cx,
                ),
            })
            .ok();
    })
    .detach();
}

/// The file of the focused editor's buffer.
fn focused_path(workspace: &Workspace, cx: &App) -> Option<PathBuf> {
    let editor = workspace.active_item_as::<Editor>(cx)?;
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let buffer = buffer.read(cx);
    let file = ::project::File::from_dyn(buffer.file())?;
    Some(file.worktree.read(cx).absolutize(&file.path))
}

fn validate_action(
    workspace: &mut Workspace,
    _: &project_profile::Validate,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((profiles, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(repo) = repo_of(&project, cx) else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let folders = Folders {
        repository: repo.location().repository.clone(),
        working_copies: repo
            .changes(&ChangeFilter::default())
            .unwrap_or_default()
            .into_iter()
            .map(|row| {
                let path = repo.working_copy_path(&row.name);
                (row.name, path)
            })
            .collect(),
    };
    let focused = focused_path(workspace, cx);
    let (checked, definitions) =
        authoring::checked_folder(focused.as_deref(), &folders, DEFINITIONS_DIR);
    let what = match &checked {
        authoring::Checked::WorkingCopy { name } => format!("working copy {name}"),
        authoring::Checked::Master => "master".to_string(),
    };
    let checkout = definitions
        .parent()
        .map_or_else(|| definitions.clone(), PathBuf::from);
    let facts = machine_facts(&profiles, &project);
    open_check_report(
        workspace,
        format!("Project profile problems of {what}"),
        checkout,
        facts,
        window,
        cx,
    );
}

/// The machine facts read cheaply from the running app: the active project profile's slug. Every
/// other fact stays unread, so its machine check is listed as not run.
fn machine_facts(profiles: &ProjectProfiles, project: &str) -> MachineFacts {
    MachineFacts {
        active_profile: profiles.active(project).map(|active| active.slug),
        ..MachineFacts::none()
    }
}

/// Runs the definitions check of `checkout` off the main thread and opens the report in a problems
/// view titled `title`, or shows a toast when the checkout cannot be checked. The one path of
/// `project: check definitions` and `project profile: validate`.
pub(crate) fn open_check_report(
    _workspace: &mut Workspace,
    title: String,
    checkout: PathBuf,
    facts: MachineFacts,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let weak = cx.entity().downgrade();
    let checking = {
        let checkout = checkout.clone();
        cx.background_spawn(async move { check_report(&checkout, &facts) })
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let report = checking.await;
        workspace
            .update_in(cx, |workspace, window, cx| match report {
                Ok(report) => {
                    let (text, rows) = report_view(&report, &checkout);
                    let view = cx.new(|cx| ProblemsView::new(title, text, rows, weak, window, cx));
                    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
                }
                Err(error) => show_toast(
                    workspace,
                    &format!("Could not check the definitions: {error}"),
                    cx,
                ),
            })
            .ok();
    })
    .detach();
}

fn check_definitions_action(
    workspace: &mut Workspace,
    _: &project::CheckDefinitions,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((profiles, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(repo) = repo_of(&project, cx) else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let facts = machine_facts(&profiles, &project);
    open_check_report(
        workspace,
        "Definitions check".to_string(),
        repo.location().repository.clone(),
        facts,
        window,
        cx,
    );
}

fn uninstall_action(
    workspace: &mut Workspace,
    _: &project_profile::Uninstall,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = bongos_project_profile::lane_source::global_source(cx) else {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    };
    crate::installed_view::uninstall_command(source, project, None, window, cx);
}

fn show_installed_action(
    workspace: &mut Workspace,
    _: &project_profile::ShowInstalled,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let enabled =
        ProjectProfiles::try_global(cx).is_some() && ProjectProfileSettings::get_global(cx).enabled;
    let source = bongos_project_profile::lane_source::global_source(cx).filter(|_| enabled);
    let Some(source) = source else {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    };
    crate::installed_view::show_installed(source, window, cx);
}

fn switch_action(
    workspace: &mut Workspace,
    _: &project_profile::Switch,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, project)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = bongos_project_profile::lane_source::global_source(cx) else {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    };
    crate::switch_command::switch_command(source, project, window, cx);
}

/// Registers the handlers of the actions on `workspace`; each answers with the off toast while
/// project profiles are off.
pub fn register(workspace: &mut Workspace) {
    register_gated_action::<project_profile::Status>(
        workspace,
        profiles_enabled,
        show_off_toast,
        status_action,
    );
    register_gated_action::<project_profile::ShowChanges>(
        workspace,
        profiles_enabled,
        show_off_toast,
        show_changes_action,
    );
    register_gated_action::<project_profile::Show>(
        workspace,
        profiles_enabled,
        show_off_toast,
        show_action,
    );
    register_gated_action::<project_profile::New>(
        workspace,
        profiles_enabled,
        show_off_toast,
        new_action,
    );
    register_gated_action::<project_profile::Validate>(
        workspace,
        profiles_enabled,
        show_off_toast,
        validate_action,
    );
    register_gated_action::<project::CheckDefinitions>(
        workspace,
        profiles_enabled,
        show_off_toast,
        check_definitions_action,
    );
    register_gated_action::<project_profile::Verify>(
        workspace,
        profiles_enabled,
        show_off_toast,
        verify_action,
    );
    register_gated_action::<project_profile::DeepVerify>(
        workspace,
        profiles_enabled,
        show_off_toast,
        deep_verify_action,
    );
    register_gated_action::<project_profile::Dump>(
        workspace,
        profiles_enabled,
        show_off_toast,
        dump_action,
    );
    register_gated_action::<project_profile::Install>(
        workspace,
        profiles_enabled,
        show_install_off_toast,
        install_action,
    );
    register_gated_action::<project_profile::Uninstall>(
        workspace,
        profiles_enabled,
        show_off_toast,
        uninstall_action,
    );
    register_gated_action::<project_profile::ShowInstalled>(
        workspace,
        profiles_enabled,
        show_off_toast,
        show_installed_action,
    );
    register_gated_action::<project_profile::Switch>(
        workspace,
        profiles_enabled,
        show_off_toast,
        switch_action,
    );
}
