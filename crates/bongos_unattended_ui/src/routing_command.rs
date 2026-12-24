//! The action `routing::AddTable`: writes the routing table template into a new working copy of
//! the project and opens it, for the person to edit and land. The settings page's "Add routing
//! table" item dispatches it. It writes nothing in the project itself and leaves an existing table
//! alone.

use std::any::TypeId;
use std::path::{Path, PathBuf};

use bongos_project_repo::{ProjectRepositorySettings, fresh_name};
use bongos_unattended::UnattendedRunsSettings;
use bongos_unattended::routing::TEMPLATE;
use bongos_work::OpenProjectRepos;
use gpui::{Context, Window, actions};
use settings::Settings as _;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::decision_command::keyboard_context;
use crate::wait_command::OFF_MESSAGE;

actions!(
    routing,
    [
        /// Writes the routing table template into a new working copy of the project and opens it,
        /// for you to fill in and land.
        AddTable,
    ]
);

/// What the action says without one project repository open.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to add its routing table";

/// The actions of this file, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<AddTable>()]
}

/// Registers the action on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(add_table_action);
}

/// Writes [`TEMPLATE`] at `table` (relative to `definitions`) unless a file is there; the path
/// written, or the error text.
pub fn write_template(definitions: &Path, table: &str) -> Result<PathBuf, String> {
    let relative = Path::new(table);
    if !relative
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)))
    {
        return Err(format!("the routing table path {table:?} is not relative"));
    }
    let path = definitions.join(relative);
    if path.exists() {
        return Ok(path);
    }
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder).map_err(|error| format!("{error}"))?;
    }
    std::fs::write(&path, TEMPLATE).map_err(|error| format!("{error}"))?;
    Ok(path)
}

fn show_toast(workspace: &mut Workspace, message: String, cx: &mut Context<Workspace>) {
    struct RoutingToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<RoutingToast>(), message),
        cx,
    );
}

fn add_table_action(
    workspace: &mut Workspace,
    _: &AddTable,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !bongos_unattended::is_enabled(cx) {
        show_toast(workspace, OFF_MESSAGE.to_string(), cx);
        return;
    }
    let repos = OpenProjectRepos::listed(cx);
    let [loaded] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE.to_string(), cx);
        return;
    };
    let table = UnattendedRunsSettings::get_global(cx).routing.table.clone();
    let prefix = ProjectRepositorySettings::get_global(cx)
        .branch_prefix
        .clone();
    let author = keyboard_context(window, cx).author;
    let created = bongos_work::working_copy_to_edit(
        loaded.repo().clone(),
        fresh_name(),
        None,
        author,
        prefix,
        cx,
    );
    cx.spawn_in(window, async move |workspace, cx| {
        let written = match created.await {
            Ok(definitions) => write_template(&definitions, &table),
            Err(error) => Err(format!("{error:#}")),
        };
        workspace
            .update_in(cx, |workspace, window, cx| match written {
                Ok(path) => bongos_work::open_file_at_line(path, 0, workspace, window, cx),
                Err(error) => show_toast(
                    workspace,
                    format!("Could not add the routing table: {error}"),
                    cx,
                ),
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_is_written_once_and_an_existing_table_is_kept() {
        let folder = tempfile::tempdir().expect("a folder");
        let path = write_template(folder.path(), "routing/routing.toml").expect("written");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), TEMPLATE);
        std::fs::write(&path, "mine").unwrap();
        write_template(folder.path(), "routing/routing.toml").expect("kept");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    }

    #[test]
    fn a_table_path_outside_the_definitions_is_refused() {
        let folder = tempfile::tempdir().expect("a folder");
        assert!(write_template(folder.path(), "../routing.toml").is_err());
        assert!(write_template(folder.path(), "/etc/routing.toml").is_err());
    }

    #[test]
    fn a_landed_table_is_read_where_the_add_action_writes_it() {
        let copy = tempfile::tempdir().expect("a folder");
        let definitions = copy
            .path()
            .join(bongos_project_repo_model::layout::DEFINITIONS_DIR);
        let written = write_template(&definitions, "routing/routing.toml").expect("written");
        // The repository path the reader asks git for is the written file's path in the copy.
        assert_eq!(
            copy.path()
                .join(bongos_unattended::routing::repository_path(
                    "routing/routing.toml"
                )),
            written
        );
        assert!(written.is_file());
    }
}
