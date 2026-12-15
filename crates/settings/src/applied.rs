//! A counter that advances each time the user settings file is loaded on purpose: by the
//! settings editor's Apply or by the `settings: apply` action. Saving a held write does not
//! advance it. Observe it with `cx.observe_global::<SettingsApplied>`.

use gpui::{App, BorrowAppContext as _, Global};

/// How many times the user settings file has been applied in this app.
#[derive(Default)]
pub struct SettingsApplied {
    count: u64,
}

impl Global for SettingsApplied {}

impl SettingsApplied {
    /// How many applies have happened so far; zero when none has.
    pub fn get(cx: &App) -> u64 {
        cx.try_global::<Self>().map_or(0, |applied| applied.count)
    }

    pub(crate) fn bump(cx: &mut App) {
        cx.update_default_global(|applied: &mut Self, _| applied.count += 1);
    }
}
