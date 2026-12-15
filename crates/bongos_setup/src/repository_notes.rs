//! The notes under the `work.repositories` cards of the settings editor: what is wrong with each
//! repository folder ("Folder not found" and the like). The health of the folders is checked on the
//! background executor, again after every settings change.

use std::path::Path;

use bongos_settings_editor::RowNotes;
use bongos_setup_model::health;
use bongos_work::WorkSettings;
use gpui::{App, AppContext as _, Global, Task};
use settings::{Settings as _, SettingsStore};

use crate::controls::problem_text;

/// The path of the list the cards belong to, and the start of every card's note path.
const LIST_PATH: &str = "work.repositories";

/// The check that runs now, dropped (and so cancelled) when the next one starts.
struct CheckTask(#[allow(dead_code)] Task<()>);

impl Global for CheckTask {}

pub(crate) fn init(cx: &mut App) {
    refresh(cx);
    cx.observe_global::<SettingsStore>(refresh).detach();
}

/// Checks the folders of `work.repositories` and registers a note for each card with a problem.
pub(crate) fn refresh(cx: &mut App) {
    let paths: Vec<String> = WorkSettings::get_global(cx)
        .repositories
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
