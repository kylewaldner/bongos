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
];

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
        let action = cx
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"));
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

    assert_eq!(NAMES.len(), action_types().len(), "every action is listed");
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows by default");
    }

    set_enabled(cx, false);
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }

    set_enabled(cx, true);
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }

    set_enabled(cx, false);
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden again while off");
    }
}

async fn workspace_with_actions(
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
        let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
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
fn open_project(id: &str, cx: &mut TestAppContext) -> tempfile::TempDir {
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
