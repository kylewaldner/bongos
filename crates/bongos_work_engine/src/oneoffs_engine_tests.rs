use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::{
    AuthorityFactory, Git, LoadedProject, Location, ProjectHooks, ProjectRepo, StateApplyHooks,
    StateHandle, StateStore, set_project_hooks,
};
use gpui::TestAppContext;
use tempfile::TempDir;

use super::{Opened, serve};
use crate::opening::{OpenedProject, ProjectOpening};

fn location(root: &TempDir) -> Location {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    }
}

fn factory() -> AuthorityFactory {
    Arc::new(|_| Err(anyhow::anyhow!("this test opens no system")))
}

#[gpui::test]
fn a_served_project_finds_the_systems_registered_in_the_installed_hooks(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        bongos_project_repo::init(cx);
    });
    let root = TempDir::new().unwrap();
    let location = location(&root);
    let writer =
        StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    let repo = ProjectRepo::new(location, git).with_state(StateHandle::Writer(Arc::new(writer)));
    let loaded = LoadedProject::new(repo);

    let hooks = Arc::new(ProjectHooks::new());
    hooks.authority_systems.register("github", factory());
    // What the served hook sees of the project the moment it runs, before the project is
    // registered: the engine host opens the project's authority system here.
    let seen: Rc<RefCell<Vec<(bool, bool)>>> = Rc::default();
    let record = seen.clone();
    let installed = hooks.clone();
    cx.update(|cx| {
        set_project_hooks(hooks.clone(), cx);
        let opener = |_: &Location| -> anyhow::Result<OpenedProject> {
            Err(anyhow::anyhow!("this test opens nothing"))
        };
        let served = Rc::new(move |loaded: &Arc<LoadedProject>, _cx: &mut gpui::App| {
            let hooks = loaded.repo().hooks();
            record.borrow_mut().push((
                Arc::ptr_eq(&hooks, &installed),
                hooks.authority_systems.factory("github").is_some(),
            ));
        });
        ProjectOpening::install(Arc::new(opener), Some(served), cx);
        serve(
            Opened {
                loaded,
                changes: None,
            },
            cx,
        );
    });

    assert_eq!(*seen.borrow(), [(true, true)]);
}
