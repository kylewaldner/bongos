//! The notes under the `work.repositories` cards of the settings editor: what is wrong with each
//! repository folder ("Folder not found" and the like). The health of the folders is checked on the
//! background executor, again after every settings change.

use std::path::Path;

use bongos_settings_editor::RowNotes;
use bongos_setup_model::health;
use bongos_work::{RepositoryRow, RootLayer, RootLayers, WorkStore};
use gpui::{App, AppContext as _, Global, Subscription, Task};
use settings::SettingsStore;

use crate::controls::problem_text;

/// The path of the list the cards belong to, and the start of every card's note path.
const LIST_PATH: &str = "work.repositories";

/// The check that runs now, dropped (and so cancelled) when the next one starts.
struct CheckTask(#[allow(dead_code)] Task<()>);

impl Global for CheckTask {}

/// The subscription to the work store's repository overview, once the store exists.
struct StoreSubscription(#[allow(dead_code)] Subscription);

impl Global for StoreSubscription {}

/// Shown above the cards while some repository still has tasks under the old worktree directory.
const OLD_WORKTREE_NOTICE: &str =
    "Existing worktrees in .bongos-worktrees are left where they are; new tasks use the new root.";

pub(crate) fn init(cx: &mut App) {
    refresh(cx);
    refresh_info(cx);
    cx.observe_global::<SettingsStore>(|cx| {
        refresh(cx);
        refresh_info(cx);
    })
    .detach();
}

/// Registers the info notes from the work store's repository overview, and follows the store from
/// now on once it exists.
fn refresh_info(cx: &mut App) {
    let Some(store) = WorkStore::global(cx) else {
        RowNotes::replace_info_under(LIST_PATH, [], cx);
        return;
    };
    if cx.try_global::<StoreSubscription>().is_none() {
        let subscription = cx.observe(&store, |_, cx| refresh_info(cx));
        cx.set_global(StoreSubscription(subscription));
    }
    let (rows, notice) = {
        let store = store.read(cx);
        (
            store.repository_overview().to_vec(),
            store.shows_old_worktree_notice(),
        )
    };
    let winners: Vec<RootLayer> = rows
        .iter()
        .map(|row| RootLayers::winning(row, cx))
        .collect();
    RowNotes::replace_info_under(LIST_PATH, info_notes(&rows, &winners, notice), cx);
}

/// "Worktree root: ..." for the root that won, with the layer that set it ("own", "default",
/// "project", "from project profile <name>" or "lane").
fn root_line(winner: &RootLayer) -> String {
    match &winner.template {
        None => "Worktree root: central".to_string(),
        Some(template) => format!("Worktree root: {template} ({})", winner.source.label()),
    }
}

/// The facts the old Repositories page showed for each repository, as info notes keyed by card,
/// and the old-worktree notice under the list's own path. `winners` has the layer that decided
/// each row's root.
pub(crate) fn info_notes(
    rows: &[RepositoryRow],
    winners: &[RootLayer],
    old_worktree_notice: bool,
) -> Vec<(String, String)> {
    let mut notes = Vec::new();
    if old_worktree_notice {
        notes.push((LIST_PATH.to_string(), OLD_WORKTREE_NOTICE.to_string()));
    }
    for (index, (row, winner)) in rows.iter().zip(winners).enumerate() {
        let mut lines = vec![root_line(winner)];
        if !row.preview.is_empty() {
            lines.push(format!("New worktrees go to: {}", row.preview));
        }
        if let Some(problem) = &row.problem {
            lines.push(problem.to_string());
        }
        if row.slow_poll {
            lines.push("checked every 5 minutes".to_string());
        }
        lines.extend(
            row.old_root
                .iter()
                .map(|(_, slug)| format!("{slug} (old root)")),
        );
        notes.push((card_path(index), lines.join("\n")));
    }
    notes
}

/// Checks the folders of `work.repositories` and registers a note for each card with a problem.
pub(crate) fn refresh(cx: &mut App) {
    let paths: Vec<String> = bongos_work::RepositorySource::all(cx)
        .iter()
        .map(|repository| repository.path.clone())
        .collect();
    let home = paths::home_dir().clone();
    let task = cx.spawn(async move |cx| {
        let notes = cx
            .background_spawn(async move { notes_for(&paths, &home) })
            .await;
        cx.update(|cx| RowNotes::replace_under(&format!("{LIST_PATH}."), notes, cx));
    });
    cx.set_global(CheckTask(task));
}

/// The note path of the card at `index`.
pub(crate) fn card_path(index: usize) -> String {
    format!("{LIST_PATH}.#{index}")
}

/// A note for each of `paths` that has a problem, keyed by the path of its card.
pub(crate) fn notes_for(paths: &[String], home: &Path) -> Vec<(String, String)> {
    paths
        .iter()
        .enumerate()
        .filter_map(|(index, path)| {
            problem_text(&health(path, home)).map(|note| (card_path(index), note))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use bongos_setup_model::RepositoryHealth;
    use bongos_work::{RepositoryRow, RootLayer, RootSource};

    use super::{OLD_WORKTREE_NOTICE, info_notes};

    #[test]
    fn the_root_the_preview_and_the_old_worktree_notice_show_as_info_notes() {
        let row = RepositoryRow {
            name: "app".into(),
            path: "/code/app".into(),
            root_source: RootSource::Own,
            template: Some("~/trees/{repo}".into()),
            preview: "~/trees/app/<task>".into(),
            problem: None,
            slow_poll: true,
            old_root: vec![("t1".into(), "fix-it".into())],
            checkout: RepositoryHealth::Ok,
        };
        let winner = RootLayer {
            template: Some("~/trees/{repo}".into()),
            source: RootSource::Own,
        };
        let notes = info_notes(std::slice::from_ref(&row), &[winner], true);
        let label = RootSource::Own.label();
        let expected = format!(
            "Worktree root: ~/trees/{{repo}} ({label})\nNew worktrees go to: ~/trees/app/<task>\nchecked every 5 minutes\nfix-it (old root)"
        );
        assert_eq!(
            notes,
            vec![
                (
                    "work.repositories".to_string(),
                    OLD_WORKTREE_NOTICE.to_string()
                ),
                ("work.repositories.#0".to_string(), expected),
            ]
        );
        let central = RootLayer {
            template: None,
            source: RootSource::Default,
        };
        let bare = RepositoryRow {
            preview: String::new(),
            slow_poll: false,
            old_root: Vec::new(),
            ..row
        };
        assert_eq!(
            info_notes(&[bare], &[central], false),
            vec![(
                "work.repositories.#0".to_string(),
                "Worktree root: central".to_string()
            )]
        );
    }
}
