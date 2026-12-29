//! Tests of the actions: shown by default, hidden while `github_lanes.enabled` is false,
//! and a toast instead of an action while it is false.

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::action_types;
use crate::actions::{HostedToast, LastToast, OFF_MESSAGE, ONE_PROJECT_MESSAGE};

const NAMES: &[&str] = &[
    "github::Requirements",
    "github::Status",
    "github::Sync",
    "github::SetUp",
    "github::RegenerateWorkflows",
    "github::Switch",
    "github::CancelRun",
    "github::ReleaseTask",
    "github::ReleaseTaskFor",
    "github::ClearPause",
    "github::ShowEvidence",
    "github::ShowEvidenceFor",
];

/// Shown and hidden with the setting like the rest, but acts only on the status buffer, so it
/// toasts nothing while the setting is off.
const STATUS_ONLY: &str = "github::ActOnStatusLine";

fn build(name: &str, cx: &gpui::App) -> Box<dyn gpui::Action> {
    let data = match name {
        "github::ReleaseTaskFor" => Some(serde_json::json!({ "task": "t-a" })),
        "github::ShowEvidenceFor" => Some(serde_json::json!({ "run": "r-a" })),
        _ => None,
    };
    cx.build_action(name, data)
        .unwrap_or_else(|_| panic!("{name} is registered"))
}

fn use_default_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        <bongos_project_repo::GithubLanesSettings as settings::Settings>::register(cx);
    });
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.github_lanes.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn palette_hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = build(name, cx);
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

#[gpui::test]
async fn the_actions_are_hidden_while_the_setting_is_off_and_shown_while_it_is_on(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| command_palette_hooks::init(cx));
    use_default_settings(cx);
    cx.update(crate::init_palette);

    let names: Vec<&str> = NAMES.iter().copied().chain([STATUS_ONLY]).collect();
    assert_eq!(names.len(), action_types().len(), "every action is listed");
    for name in &names {
        assert!(!palette_hidden(name, cx), "{name} shows by default");
    }

    set_enabled(cx, false);
    for name in &names {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }

    set_enabled(cx, true);
    for name in &names {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }

    set_enabled(cx, false);
    for name in &names {
        assert!(palette_hidden(name, cx), "{name} is hidden again while off");
    }
}

pub(crate) async fn workspace_with_actions(
    cx: &mut TestAppContext,
) -> (gpui::Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(AppState::test);
    use_default_settings(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    (workspace, cx)
}

#[gpui::test]
async fn dispatching_an_action_while_the_setting_is_off_shows_the_off_toast(
    cx: &mut TestAppContext,
) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.github_lanes.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    for name in NAMES {
        workspace.update(cx, |workspace, cx| {
            workspace.dismiss_notification(&NotificationId::unique::<HostedToast>(), cx)
        });
        let action = cx.update(|_, cx| build(name, cx));
        cx.update(|window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
        let shown = workspace.read_with(cx, |workspace, _| {
            workspace
                .notification_ids()
                .contains(&NotificationId::unique::<HostedToast>())
        });
        assert!(shown, "{name} shows the off toast");
        cx.update(|_, cx| assert_eq!(cx.global::<LastToast>().0, OFF_MESSAGE, "{name}"));
    }
}

/// Lists a project repository with no state as open, under `id`.
pub(crate) fn open_project(id: &str, cx: &mut TestAppContext) -> tempfile::TempDir {
    use bongos_project_repo::{Git, LoadedProject, Location, ProjectRepo};
    let temp = tempfile::TempDir::new().unwrap();
    let folder = std::fs::canonicalize(temp.path()).unwrap().join(id);
    let location = Location {
        id: id.to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    let git = Git::locate().expect("git is installed").isolated();
    let repo = ProjectRepo::new(location, git);
    cx.update(|cx| bongos_work::OpenProjectRepos::list_for_test(LoadedProject::new(repo), cx));
    temp
}

#[gpui::test]
async fn the_actions_refuse_with_two_projects_open(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    let _first = open_project("project-1", cx);
    let _second = open_project("project-2", cx);
    for name in ["github::Sync", "github::CancelRun"] {
        cx.update(|_, cx| cx.set_global(LastToast(String::new())));
        let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
        cx.update(|window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(cx.global::<LastToast>().0, ONE_PROJECT_MESSAGE, "{name}"));
    }
    drop(workspace);
}

fn run_info(id: u64, status: &str) -> bongos_forge::RunInfo {
    bongos_forge::RunInfo {
        id,
        status: status.to_string(),
        conclusion: None,
        attempt: 1,
        workflow: String::new(),
        url: String::new(),
        created_at: String::new(),
        name: format!("bongos lane-{id}"),
    }
}

/// A seam over `forge` whose proposal and cancel target need no project state.
fn fake_seam(forge: std::sync::Arc<bongos_forge::FakeForge>) -> crate::seam::Seam {
    let proposal = crate::set_up_tests::proposal();
    crate::seam::Seam {
        forge,
        proposal: std::sync::Arc::new(move |_, _| Ok(proposal.clone())),
        target: std::sync::Arc::new(|_, read, run| {
            Ok(crate::cancel::CancelTarget {
                run_id: run.run_id,
                host: read.host.clone(),
                call: read.call.clone(),
                progress_seconds: read.progress_seconds,
                lane_holds_task: false,
            })
        }),
        ..crate::seam::Seam::default()
    }
}

fn two_live_runs() -> std::sync::Arc<bongos_forge::FakeForge> {
    let forge = bongos_forge::FakeForge::new();
    forge.default_runs_list(Ok(vec![run_info(7, "in_progress"), run_info(9, "queued")]));
    forge
}

pub(crate) fn only_repo(cx: &mut TestAppContext) -> bongos_project_repo::ProjectRepo {
    cx.update(|cx| bongos_work::OpenProjectRepos::listed(cx)[0].repo().clone())
}

#[gpui::test]
async fn cancelling_a_preselected_live_run_skips_the_pick_and_asks_about_that_run(
    cx: &mut TestAppContext,
) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    let _project = open_project("project-1", cx);
    let repo = only_repo(cx);
    cx.update(|_, cx| cx.set_global(fake_seam(two_live_runs())));
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::cancel_run_for(repo, Some("7".to_string()), workspace, window, cx)
    });
    cx.run_until_parked();
    let (question, _) = cx.pending_prompt().expect("the confirmation is asked");
    assert_eq!(question, "Ask run 7 to cancel?");
}

#[gpui::test]
async fn cancelling_with_two_live_runs_and_none_selected_asks_which_first(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    let _project = open_project("project-1", cx);
    let repo = only_repo(cx);
    cx.update(|_, cx| cx.set_global(fake_seam(two_live_runs())));
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::cancel_run_for(repo, None, workspace, window, cx)
    });
    cx.run_until_parked();
    let (question, _) = cx.pending_prompt().expect("the pick is asked");
    assert_eq!(question, "Which run should cancel?");
    cx.simulate_prompt_answer("run 9 (bongos lane-9)");
    cx.run_until_parked();
    let (question, _) = cx.pending_prompt().expect("the confirmation is asked");
    assert_eq!(question, "Ask run 9 to cancel?");
}

#[gpui::test]
async fn sync_for_two_open_projects_reads_only_the_given_repository(cx: &mut TestAppContext) {
    use std::sync::Arc;

    let (workspace, cx) = workspace_with_actions(cx).await;
    let _first = open_project("project-1", cx);
    let _second = open_project("project-2", cx);
    let repos = cx.update(|_, cx| bongos_work::OpenProjectRepos::listed(cx));
    let second = repos
        .iter()
        .find(|project| project.repo().location().id == "project-2")
        .expect("the second project is listed")
        .repo()
        .clone();

    struct Reads {
        id: String,
        forge: Arc<dyn bongos_forge::Forge>,
    }
    impl crate::HostedSource for Reads {
        fn local_authority(&self) -> bool {
            false
        }
        fn requirements(&self) -> Result<crate::source::RequirementsData, String> {
            Err("not read".to_string())
        }
        fn status(&self) -> Result<crate::render::StatusData, String> {
            Err("not read".to_string())
        }
        fn sync(&self) -> Result<crate::render::SyncData, String> {
            let repo = bongos_forge::RepoRef::parse(&format!("owner/{}", self.id)).unwrap();
            self.forge
                .runs_list(&bongos_forge::CallOptions::default(), &repo, "lane.yml", 1)
                .map_err(|error| error.to_string())?;
            Ok(crate::render::SyncData {
                changed: Vec::new(),
                read_at: None,
                runs: Vec::new(),
            })
        }
    }

    let forge = bongos_forge::FakeForge::new();
    forge.default_runs_list(Ok(Vec::new()));
    let seam = crate::seam::Seam {
        forge: forge.clone(),
        source: Arc::new(|repo, _, forge| {
            Box::new(Reads {
                id: repo.location().id.clone(),
                forge,
            })
        }),
        ..crate::seam::Seam::default()
    };
    cx.update(|_, cx| cx.set_global(seam));
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::sync_for(second, workspace, window, cx)
    });
    cx.run_until_parked();
    let read: Vec<String> = forge
        .calls()
        .into_iter()
        .filter(|call| call.method == "runs_list")
        .map(|call| call.args[0].clone())
        .collect();
    assert_eq!(read, vec!["owner/project-2".to_string()]);
}

#[gpui::test]
async fn regenerating_reads_every_repository_with_the_token_of_the_seam(cx: &mut TestAppContext) {
    use std::sync::Arc;

    let (workspace, cx) = workspace_with_actions(cx).await;
    let _project = open_project("project-1", cx);
    let proposal = crate::set_up_tests::proposal();
    // Nothing is seeded, so the plan stops at the first listing: an error buffer, not an empty
    // listing; every call it made carries the seam's token.
    let forge = bongos_forge::FakeForge::new();
    let call =
        bongos_forge::CallOptions::with_token(bongos_forge::Token::new("seam-token-not-ambient"));
    let seam = crate::seam::Seam {
        forge: forge.clone(),
        call: Arc::new({
            let call = call.clone();
            move || call.clone()
        }),
        proposal: Arc::new(move |_, _| Ok(proposal.clone())),
        ..crate::seam::Seam::default()
    };
    cx.update(|_, cx| cx.set_global(seam));
    let action = cx.update(|_, cx| build("github::RegenerateWorkflows", cx));
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    let recorded = forge.recorded();
    assert!(
        !recorded.is_empty(),
        "the plan reads through the seam's forge"
    );
    assert!(
        recorded.iter().all(|recorded| recorded.options == call),
        "{recorded:?}"
    );
    assert!(
        recorded
            .iter()
            .any(|recorded| recorded.call.method == "list_dir"),
        "{recorded:?}"
    );
    drop(workspace);
}
