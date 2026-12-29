//! The palette gate of the work actions refreshes the palette filter once per settings change and
//! keeps each group behind its own settings: the main actions behind `work.enabled`, the
//! repository, key and authority actions also behind `project_repository.enabled` (authority also
//! behind `project_authority.enabled`), and the group branch actions behind `task_groups.branches`.

use std::cell::Cell;

use bongos_project_repo::{AuthoritySettings, ProjectRepositorySettings};
use bongos_work_engine::group_settings::TaskGroupsSettings;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::WorkSettings;
use crate::actions::{project, task};

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn updates() -> usize {
    FILTER_UPDATES.with(Cell::get)
}

/// Whether a group branch, an authority, a main, a `project: remove`, a repository and a key
/// action are hidden.
fn hidden(cx: &mut TestAppContext) -> [bool; 6] {
    cx.update(|cx| {
        let filter = CommandPaletteFilter::try_global(cx).expect("the palette filter exists");
        let actions: [&dyn Action; 6] = [
            &task::OwnBranch,
            &project::ShowAuthority,
            &task::New,
            &project::Remove,
            &project::Land,
            &project::ShowApprovalKey,
        ];
        actions.map(|action| filter.is_hidden(action))
    })
}

fn update_settings(cx: &mut TestAppContext, work: bool, repositories: bool, branches: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(work);
                content.project_repository.get_or_insert_default().enabled = Some(repositories);
                content.project_authority.get_or_insert_default().enabled = Some(repositories);
                content.task_groups.get_or_insert_default().branches = Some(branches);
            });
        });
    });
}

fn start(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        WorkSettings::register(cx);
        ProjectRepositorySettings::register(cx);
        AuthoritySettings::register(cx);
        TaskGroupsSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        crate::init_palette(cx);
        crate::init_palette(cx);
    });
}

#[gpui::test]
fn the_palette_gate_refreshes_once_per_settings_change(cx: &mut TestAppContext) {
    start(cx);
    // (work, repositories, branches) and which of the six sample actions are hidden.
    let steps = [
        ((true, true, true), [false; 6]),
        (
            (true, true, false),
            [true, false, false, false, false, false],
        ),
        ((true, false, true), [false, true, false, false, true, true]),
        ((true, false, false), [true, true, false, false, true, true]),
        ((false, true, true), [true; 6]),
        ((false, false, false), [true; 6]),
        ((true, true, true), [false; 6]),
    ];
    for ((work, repositories, branches), expected) in steps {
        let before = updates();
        update_settings(cx, work, repositories, branches);
        assert_eq!(
            hidden(cx),
            expected,
            "work = {work}, repositories = {repositories}, branches = {branches}"
        );
        assert_eq!(
            updates(),
            before + 1,
            "one filter update, work = {work}, repositories = {repositories}, branches = {branches}"
        );
    }
}

#[gpui::test]
fn the_work_gate_is_installed_once(cx: &mut TestAppContext) {
    start(cx);
    cx.update(|cx| {
        let ids: Vec<_> = command_palette_hooks::installed_gates(cx)
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, ["work"]);
    });
}
