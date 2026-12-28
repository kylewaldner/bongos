//! `project: remove` driven in a window over real project repositories: the list and its rows, the
//! listing buffer, the removal and its toast, a failure that serves the project again, the
//! project leaving the views, and a second remove of the same project.

use std::sync::Arc;

use bongos_project_repo::{
    ActivitySource, ActivitySources, Location, OpenError, RepositoryLocations, StateStore,
};
use db::AppDatabase;
use db::kvp::KeyValueStore;
use editor::Editor;
use gpui::{AppContext as _, TestAppContext, UpdateGlobal as _, VisualTestContext};
use settings::SettingsStore;
use zed_actions::minibuffer;

use bongos_minibuffer::{HistoryStore, SessionView};

use crate::command_tests::{Harness, Input, dispatch, harness, wait_until};
use crate::commands::LastWorkToast;
use crate::panel_tests::{lines, open_panel};
use crate::projects_tests::{enable_repositories, projects_folder, quick};
use crate::{Focus, FocusStatus, OpenProjectRepos, focus};

/// The location of the open project repository whose folder holds `inside`.
fn location_of(inside: &std::path::Path, cx: &mut VisualTestContext) -> Location {
    cx.update(|_, cx| {
        OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().location().clone())
            .find(|location| bongos_project_repo::is_within(inside, &location.folder))
            .expect("the project is open")
    })
}

/// A store with project repositories on and the open projects `billing` and `payroll`.
async fn two_projects(
    cx: &mut TestAppContext,
) -> (Harness, &mut VisualTestContext, Location, Location) {
    let (harness, cx) = harness(cx, true, false).await;
    enable_repositories(cx, &projects_folder(&harness), None);
    let billing = quick(&harness, cx, "billing").await.unwrap();
    let payroll = quick(&harness, cx, "payroll").await.unwrap();
    let billing = location_of(&billing.notes_dir, cx);
    let payroll = location_of(&payroll.notes_dir, cx);
    cx.update(|_, cx| {
        cx.set_global(AppDatabase::test_new());
        focus::init(cx);
    });
    (harness, cx, billing, payroll)
}

fn focus_project(harness: &Harness, cx: &mut VisualTestContext, slug: &str) {
    let id = harness
        .tree(cx)
        .projects
        .iter()
        .find(|project| project.slug == slug)
        .and_then(|project| project.task.id().map(str::to_string))
        .expect("the project has a top task id");
    cx.update(|_, cx| {
        Focus::global(cx)
            .unwrap()
            .update(cx, |focus, cx| focus.set(Some(id), cx))
    });
    cx.run_until_parked();
}

fn last_toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| {
        cx.try_global::<LastWorkToast>()
            .map(|toast| toast.0.clone())
    })
}

async fn wait_toast(cx: &mut VisualTestContext, starts_with: &'static str) -> String {
    wait_until(cx, starts_with, |cx| {
        last_toast(cx).is_some_and(|toast| toast.starts_with(starts_with))
    })
    .await;
    last_toast(cx).unwrap()
}

/// The text of the listing buffer in the active pane.
fn listing(harness: &Harness, cx: &mut VisualTestContext) -> String {
    harness.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<Editor>(cx)
            .map(|editor| editor.read(cx).text(cx))
            .unwrap_or_default()
    })
}

/// What the listing deletes: the text before its kept parts.
fn deleted_part(text: &str) -> &str {
    text.split("Keep:").next().unwrap_or_default()
}

fn rows(harness: &Harness, cx: &mut VisualTestContext) -> Vec<String> {
    if harness.picker(cx).is_some() {
        harness.choices(cx)
    } else {
        Vec::new()
    }
}

/// Waits until the list of a removal is open and `shows` says its rows are the ones wanted.
async fn wait_rows(
    harness: &Harness,
    cx: &mut VisualTestContext,
    what: &str,
    shows: impl Fn(&[String]) -> bool,
) -> Vec<String> {
    wait_until(cx, what, |cx| {
        let rows = rows(harness, cx);
        rows.first().is_some_and(|row| row == "Cancel") && shows(&rows)
    })
    .await;
    rows(harness, cx)
}

/// Dispatches `project: remove` with `slug` focused and waits for its list.
async fn open_list(harness: &Harness, cx: &mut VisualTestContext, slug: &str) -> Vec<String> {
    focus_project(harness, cx, slug);
    dispatch(cx, "project::Remove");
    wait_rows(harness, cx, "the list of the removal", |_| true).await
}

fn running_source(project: &Location) {
    struct Running(String);
    impl ActivitySource for Running {
        fn name(&self) -> &str {
            "test lane"
        }

        fn activity(&self, project_id: &str) -> Vec<String> {
            if project_id == self.0 {
                vec!["lane 1 running".to_string()]
            } else {
                Vec::new()
            }
        }

        fn hold_new_work(&self, _: &str) {}

        fn release_new_work(&self, _: &str) {}
    }
    ActivitySources::global().register(Arc::new(Running(project.id.clone())));
}

fn in_record(harness: &Harness, cx: &mut VisualTestContext, id: &str) -> bool {
    let path = cx.update(|_, cx| crate::projects_engine::locations_path(cx));
    let _ = harness;
    RepositoryLocations::load(path)
        .unwrap()
        .location(id)
        .is_some()
}

fn shows(harness: &Harness, cx: &mut VisualTestContext, slug: &str) -> bool {
    harness
        .store
        .read_with(cx, |store, _| store.snapshot())
        .is_some_and(|tree| tree.projects.iter().any(|project| project.slug == slug))
}

#[gpui::test]
async fn the_list_has_cancel_first_and_the_listing_names_the_project(cx: &mut TestAppContext) {
    let (harness, cx, billing, _) = two_projects(cx).await;
    // Nothing is focused: the project is picked.
    cx.update(|_, cx| {
        Focus::global(cx)
            .unwrap()
            .update(cx, |focus, cx| focus.set(None, cx))
    });
    dispatch(cx, "project::Remove");
    let choices = harness.choices(cx);
    assert_eq!(choices.len(), 2, "{choices:?}");
    assert!(choices.iter().any(|choice| choice.contains("billing")));
    harness.answer(cx, &Input::Pick("billing")).await;

    let rows = wait_rows(&harness, cx, "the list of the removal", |_| true).await;
    assert_eq!(
        rows,
        [
            "Cancel",
            "Delete repository: no",
            "Delete task files: no",
            "Remove"
        ]
    );
    let title = harness.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .map(|item| item.tab_content_text(0, cx).to_string())
    });
    assert_eq!(title.as_deref(), Some("Remove billing"));
    let text = listing(&harness, cx);
    assert!(
        text.starts_with(&format!("Remove billing (id {})", billing.id)),
        "{text}"
    );
    assert!(
        text.contains(&billing.repository.display().to_string()),
        "{text}"
    );

    // The row selected first is Cancel: confirming at once removes nothing.
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    assert!(harness.picker(cx).is_none());
    assert!(shows(&harness, cx, "billing"));
    assert!(in_record(&harness, cx, &billing.id));
}

#[gpui::test]
async fn remove_deletes_the_project_and_the_toast_names_what_was_kept(cx: &mut TestAppContext) {
    let (harness, cx, billing, _) = two_projects(cx).await;
    open_list(&harness, cx, "billing").await;
    harness.answer(cx, &Input::Pick("Remove")).await;

    let toast = wait_toast(cx, "Removed project billing").await;
    assert!(
        toast.contains(&billing.repository.display().to_string())
            && toast.contains(&billing.files.display().to_string()),
        "the repository and the files were kept: {toast}"
    );
    assert!(!billing.state.exists());
    assert!(billing.repository.is_dir() && billing.files.is_dir());
    assert!(!in_record(&harness, cx, &billing.id));
    wait_until(cx, "billing to leave the tree", |cx| {
        !shows(&harness, cx, "billing")
    })
    .await;
    assert!(shows(&harness, cx, "payroll"));
    assert!(listing(&harness, cx).starts_with("Removed."));
}

#[gpui::test]
async fn a_box_toggles_replans_the_listing_and_reopens_the_list(cx: &mut TestAppContext) {
    let (harness, cx, billing, _) = two_projects(cx).await;
    let files = billing.files.display().to_string();
    open_list(&harness, cx, "billing").await;
    assert!(!deleted_part(&listing(&harness, cx)).contains(&files));

    // On the modal route.
    harness.answer(cx, &Input::Pick("files")).await;
    let rows = wait_rows(&harness, cx, "the box to flip", |rows| {
        rows.get(2)
            .is_some_and(|row| row == "Delete task files: yes")
    })
    .await;
    assert_eq!(rows[1], "Delete repository: no");
    assert!(deleted_part(&listing(&harness, cx)).contains(&files));
    // The reopened list has the toggled row selected: confirming flips it back.
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
    wait_rows(&harness, cx, "the box to flip back", |rows| {
        rows.get(2)
            .is_some_and(|row| row == "Delete task files: no")
    })
    .await;
    assert!(!deleted_part(&listing(&harness, cx)).contains(&files));
    harness.answer(cx, &Input::Pick("Cancel")).await;
    assert!(harness.picker(cx).is_none());

    // On the minibuffer route.
    let history = HistoryStore::new(KeyValueStore::open_test_db("work_remove_route").await);
    cx.update(|_, cx| {
        bongos_minibuffer::init(cx);
        history.install(cx);
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec!["work".to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    let session_open = |cx: &mut VisualTestContext| {
        harness.workspace.read_with(cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx).is_some()
        })
    };
    dispatch(cx, "project::Remove");
    wait_until(cx, "the session of the list", session_open).await;
    assert!(harness.picker(cx).is_none(), "the list is in the strip");
    cx.simulate_input("files");
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
    wait_until(cx, "the files to be deleted in the listing", |cx| {
        deleted_part(&listing(&harness, cx)).contains(&files) && session_open(cx)
    })
    .await;
    // The reopened session has the toggled row selected: confirming flips it back.
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
    wait_until(cx, "the files to be kept again", |cx| {
        !deleted_part(&listing(&harness, cx)).contains(&files) && session_open(cx)
    })
    .await;
    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    assert!(!session_open(cx));
    assert!(shows(&harness, cx, "billing"));
}

#[gpui::test]
async fn discard_is_offered_only_when_every_refusal_may_be_overridden(cx: &mut TestAppContext) {
    let (harness, cx, billing, payroll) = two_projects(cx).await;

    // Commits that are not pushed refuse deleting the repository, and a discard overrides that.
    open_list(&harness, cx, "billing").await;
    harness.answer(cx, &Input::Pick("repository")).await;
    let rows = wait_rows(&harness, cx, "the repository box to flip", |rows| {
        rows.get(1)
            .is_some_and(|row| row == "Delete repository: yes")
    })
    .await;
    assert!(
        listing(&harness, cx).contains("Refused: The branch"),
        "{}",
        listing(&harness, cx)
    );
    assert_eq!(
        rows,
        [
            "Cancel",
            "Delete repository: yes",
            "Delete task files: no",
            "Remove",
            "Remove and discard"
        ]
    );
    // Remove alone stays refused and removes nothing.
    harness.answer(cx, &Input::Pick("Remove")).await;
    let toast = wait_toast(cx, "Not removed").await;
    assert!(toast.contains("not pushed"), "{toast}");
    assert!(in_record(&harness, cx, &billing.id));

    open_list(&harness, cx, "billing").await;
    harness.answer(cx, &Input::Pick("repository")).await;
    wait_rows(&harness, cx, "the repository box to flip", |rows| {
        rows.get(1)
            .is_some_and(|row| row == "Delete repository: yes")
    })
    .await;
    harness.answer(cx, &Input::Pick("discard")).await;
    wait_toast(cx, "Removed project billing").await;
    assert!(!billing.repository.exists());
    assert!(!in_record(&harness, cx, &billing.id));

    // Running work is never overridden: no discard row, though the commits alone would offer it.
    running_source(&payroll);
    open_list(&harness, cx, "payroll").await;
    harness.answer(cx, &Input::Pick("repository")).await;
    let rows = wait_rows(&harness, cx, "the repository box to flip", |rows| {
        rows.get(1)
            .is_some_and(|row| row == "Delete repository: yes")
    })
    .await;
    assert_eq!(
        rows,
        [
            "Cancel",
            "Delete repository: yes",
            "Delete task files: no",
            "Remove"
        ]
    );
    let text = listing(&harness, cx);
    assert!(text.contains("Refused: Work is running"), "{text}");
    harness.answer(cx, &Input::Pick("Remove")).await;
    let toast = wait_toast(cx, "Not removed").await;
    assert!(toast.contains("Work is running"), "{toast}");
    assert!(in_record(&harness, cx, &payroll.id));
}

#[gpui::test]
async fn a_failed_removal_serves_the_project_again(cx: &mut TestAppContext) {
    let (harness, cx, billing, _) = two_projects(cx).await;
    open_list(&harness, cx, "billing").await;

    // The project changes between the listing and the answer.
    if billing.working_copies.exists() {
        std::fs::remove_dir_all(&billing.working_copies).unwrap();
    } else {
        std::fs::create_dir_all(&billing.working_copies).unwrap();
    }
    harness.answer(cx, &Input::Pick("Remove")).await;

    let toast = wait_toast(cx, "Could not remove project billing").await;
    assert!(toast.contains("the project was kept"), "{toast}");
    assert!(billing.state.is_dir());
    assert!(in_record(&harness, cx, &billing.id));
    wait_until(cx, "billing to be served again", |cx| {
        shows(&harness, cx, "billing")
            && cx.update(|_, cx| {
                OpenProjectRepos::listed(cx)
                    .iter()
                    .any(|loaded| loaded.repo().location().id == billing.id)
            })
    })
    .await;
    assert!(
        matches!(
            StateStore::open_writer(&billing),
            Err(OpenError::HeldBy { .. })
        ),
        "the reopened project holds its writer"
    );
    assert!(listing(&harness, cx).starts_with("Remove did not finish"));

    // The failed remove let go of the project: it can be removed again.
    open_list(&harness, cx, "billing").await;
}

#[gpui::test]
async fn the_removed_project_leaves_the_work_tree_and_the_focus(cx: &mut TestAppContext) {
    let (harness, cx, billing, _) = two_projects(cx).await;
    let panel = open_panel(&harness, cx).await;
    let status = cx.update(|_, cx| cx.new(FocusStatus::new));
    let closed: std::rc::Rc<std::cell::RefCell<Vec<String>>> = Default::default();
    let seen = closed.clone();
    cx.update(|_, cx| {
        crate::close::set_project_closed(
            cx,
            std::rc::Rc::new(move |slug, _| seen.borrow_mut().push(slug.to_string())),
        )
    });
    open_list(&harness, cx, "billing").await;
    assert!(status.read_with(cx, |status, cx| status.text(cx)).is_some());
    assert!(
        lines(&panel, cx)
            .iter()
            .any(|line| line.contains("billing"))
    );

    harness.answer(cx, &Input::Pick("Remove")).await;
    wait_toast(cx, "Removed project billing").await;
    wait_until(cx, "the Work tree to drop billing", |cx| {
        !lines(&panel, cx)
            .iter()
            .any(|line| line.contains("billing"))
    })
    .await;
    assert!(
        lines(&panel, cx)
            .iter()
            .any(|line| line.contains("payroll"))
    );
    let focused = cx.update(|_, cx| {
        Focus::global(cx)
            .unwrap()
            .read(cx)
            .task_id()
            .map(str::to_string)
    });
    assert_eq!(focused, None, "the focus on the project was cleared");
    assert_eq!(status.read_with(cx, |status, cx| status.text(cx)), None);
    assert!(
        status
            .read_with(cx, |status, cx| status.label(cx))
            .is_none()
    );
    assert_eq!(*closed.borrow(), ["billing"], "the project view was closed");
    assert!(!in_record(&harness, cx, &billing.id));
}

#[gpui::test]
async fn a_second_remove_of_a_project_being_removed_is_refused(cx: &mut TestAppContext) {
    let (harness, cx, billing, _) = two_projects(cx).await;
    open_list(&harness, cx, "billing").await;

    dispatch(cx, "project::Remove");
    let toast = wait_toast(cx, "Project ").await;
    assert!(toast.ends_with("is already being removed"), "{toast}");
    assert!(toast.contains(&billing.id), "{toast}");

    // Cancelling the first lets the next one start.
    harness.answer(cx, &Input::Pick("Cancel")).await;
    assert!(harness.picker(cx).is_none());
    dispatch(cx, "project::Remove");
    wait_rows(&harness, cx, "the list of the next removal", |_| true).await;
    // Dismissing the list lets go as well.
    cx.dispatch_action(menu::Cancel);
    cx.run_until_parked();
    dispatch(cx, "project::Remove");
    wait_rows(&harness, cx, "the list after a dismissal", |_| true).await;
}

#[gpui::test]
async fn with_no_project_there_is_nothing_to_remove(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, false).await;
    enable_repositories(cx, &projects_folder(&harness), None);
    dispatch(cx, "project::Remove");
    let toast = wait_toast(cx, "There is no project").await;
    assert_eq!(toast, "There is no project");
    assert!(harness.picker(cx).is_none());
}
