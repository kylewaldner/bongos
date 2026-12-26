//! The text of the empty states.

use gpui::SharedString;

/// The key text callers pass to [`no_tasks_lines`] when the add-task command has its default
/// binding.
pub const DEFAULT_ADD_TASK_KEY: &str = "C-c w n";

/// The two lines of a project with no tasks. `project_name` is the already resolved name (see
/// `project_name`), never an id; `add_task_key` is the key text of the add-task command.
pub fn no_tasks_lines(project_name: &str, add_task_key: &str) -> [SharedString; 2] {
    [
        SharedString::from(format!("{project_name} has no tasks yet")),
        SharedString::from(format!("press `{add_task_key}` to add the first task")),
    ]
}

/// The line of a project with no repositories.
pub fn no_repositories_text() -> SharedString {
    SharedString::new_static("no repository: press `a` to add one")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_name_the_project_and_the_key() {
        let [first, second] = no_tasks_lines("Alpha", DEFAULT_ADD_TASK_KEY);
        assert_eq!(first.as_ref(), "Alpha has no tasks yet");
        assert_eq!(second.as_ref(), "press `C-c w n` to add the first task");
    }
}
