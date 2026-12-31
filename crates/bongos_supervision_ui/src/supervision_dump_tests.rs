//! `supervision: dump` over a real project repository holding its writer, with the writer
//! participant wired as the app wires it. No run or lane is live, so no watcher host is started;
//! each test writes only into its own `TempDir`.

use std::sync::Arc;

use bongos_project_repo::{
    Git, LoadedProject, Location, ProjectRepo, StateApplyHooks, StateHandle, StateStore,
};
use bongos_supervision::{SupervisionSettings, init_writer};
use bongos_work::OpenProjectRepos;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::supervision_dump::dump_text;

const PROJECT: &str = "project-1";

/// A project repository whose state writer this process holds, listed as open.
fn open_project(cx: &mut TestAppContext) -> TempDir {
    let temp = TempDir::new().unwrap();
    let folder = std::fs::canonicalize(temp.path()).unwrap().join("project");
    let location = Location {
        id: PROJECT.to_string(),
        folder: folder.clone(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        remote: None,
        converted_from: None,
    };
    std::fs::create_dir_all(&location.state).unwrap();
    std::fs::create_dir_all(&location.files).unwrap();
    std::fs::create_dir_all(&location.repository).unwrap();
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    let git = Git::locate().expect("git is installed").isolated();
    let repo = ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer));
    cx.update(|cx| OpenProjectRepos::list_for_test(LoadedProject::new(repo), cx));
    temp
}

fn settings(enabled: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        SupervisionSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

#[gpui::test]
fn the_dump_names_the_writer_and_each_project_it_started(cx: &mut TestAppContext) {
    settings(true, cx);
    let _project = open_project(cx);
    cx.update(|cx| init_writer(true, Arc::new(bongos_core::time::FakeClock::new()), cx));
    cx.run_until_parked();

    let text = cx.update(|cx| dump_text(cx));
    assert!(text.starts_with("supervision: on\n"), "{text}");
    assert!(text.contains("writer: registered"), "{text}");
    assert!(
        text.contains("project project-1: snapshot timer on, router on, router timer on"),
        "{text}"
    );
    assert!(
        text.contains("snapshot present, watcher host absent"),
        "{text}"
    );
    assert!(text.contains("settings ("), "{text}");
}

#[gpui::test]
fn the_dump_says_when_supervision_is_off(cx: &mut TestAppContext) {
    settings(false, cx);
    let _project = open_project(cx);
    cx.update(|cx| init_writer(false, Arc::new(bongos_core::time::FakeClock::new()), cx));
    cx.run_until_parked();
    assert!(
        cx.update(|cx| dump_text(cx))
            .starts_with("supervision: off\n")
    );
}
