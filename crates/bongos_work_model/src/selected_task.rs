use gpui::{App, Global};

/// The task selected in the view that last had a selection, or `None` when that selection is not
/// a task. The Work tree, the project view and the lanes view keep it current.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct SelectedTask(pub Option<String>);

impl Global for SelectedTask {}

impl SelectedTask {
    /// Records `task` as the selected task.
    pub fn set(task: Option<String>, cx: &mut App) {
        cx.set_global(SelectedTask(task));
    }

    /// The selected task id, if any.
    pub fn get(cx: &App) -> Option<String> {
        cx.try_global::<SelectedTask>()
            .and_then(|selected| selected.0.clone())
    }
}
