//! The project view: one buffer per project, in `project-view-mode`, with a heading of three
//! views (graph, notes, repositories) above the content. The graph view draws the project's task
//! graph. Every view of one project shares one model, so two windows show the same active view.

mod code;
mod list;
mod model;
mod view;

#[cfg(test)]
mod code_tests;
#[cfg(test)]
mod view_tests;

pub use code::{
    CheckoutStatus, ProjectWorkspaces, checkout_label_of, code_project, current_project,
};
pub use list::{
    OnPick, PROJECTS_LIST_MODE, PROJECTS_LIST_NAME, ProjectsList, ProjectsListModel,
    open_picker_then, open_projects_list, projects_list_of,
};
pub use model::ProjectViewModel;
pub use view::{
    PROJECT_VIEW_MODE, ProjectView, close_project_view, open_project_view, project_view_of,
};

use std::rc::Rc;

use gpui::{App, actions};
use workspace::Workspace;

actions!(
    project_view,
    [
        /// Shows the graph of the project's tasks.
        ShowGraph,
        /// Shows the project's notes.
        ShowNotes,
        /// Shows the project's repositories.
        ShowRepositories,
        /// Shows the next view of the project.
        NextView,
        /// Shows the previous view of the project.
        PreviousView,
        /// Does what RET does on the selected row: switches to the selected task.
        Activate,
        /// Selects the next row.
        Next,
        /// Selects the previous row.
        Previous,
        /// Asks for the name of a new note.
        NewNote,
        /// Asks for a repository to add to the project.
        AddRepository,
        /// Removes the selected repository from the project.
        RemoveRepository,
        /// Removes the project the view shows, asking what to delete first; the view closes when
        /// the project is gone.
        RemoveProject,
    ]
);

#[cfg(debug_assertions)]
actions!(
    project_view,
    [
        /// Debug builds only: writes the visible text of the view to `project-view.txt` in the
        /// logs directory.
        Dump,
    ]
);

/// Actions in the `projects_list` namespace.
pub mod projects_list {
    use gpui::actions;

    actions!(
        projects_list,
        [
            /// Opens the project under the cursor.
            Activate,
            /// Selects the next project.
            Next,
            /// Selects the previous project.
            Previous,
            /// Asks for a name and makes a project, then opens its view.
            New,
            /// Archives the project under the cursor.
            Archive,
            /// Unarchives the project under the cursor.
            Unarchive,
            /// Shows or hides the archived projects.
            ToggleArchived,
            /// Asks for a name filter that narrows the rows.
            Filter,
            /// In the `project: open` picker: closes it and shows the list, filtered by the text.
            OpenFromPicker,
        ]
    );
}

/// Registers the project view's commands in every workspace, makes focusing a project's top
/// task land on the project's view, and names the title of a workspace on a repository checkout
/// or a task worktree.
pub fn init(cx: &mut App) {
    view::register_task_at_point(cx);
    code::install_title_hook(cx);
    bongos_work::set_project_landing(
        cx,
        Rc::new(|slug, workspace, window, cx| open_project_view(slug, workspace, window, cx)),
    );
    bongos_work::set_project_closed(cx, Rc::new(close_project_view));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        view::register(workspace);
        list::register(workspace);
        code::register(workspace);
    })
    .detach();
}
