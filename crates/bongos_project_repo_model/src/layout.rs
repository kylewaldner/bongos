//! The names of the repository layout (everything under `definitions/`) and of the project
//! folder around the repository.

/// The one folder master holds: the top group's task folder in the nested task layout.
pub const DEFINITIONS_DIR: &str = "definitions";
/// `ProjectFile`, directly inside `definitions/`.
pub const PROJECT_FILE: &str = "project.toml";
/// A task's definition file; the top group's sits directly inside `definitions/`.
pub const TASK_FILE: &str = "task.toml";
/// The top group's plan, directly inside `definitions/`.
pub const PLAN_FILE: &str = "plan.md";
/// Documents of the project (under `definitions/`) or of a task (under its folder).
pub const DOCUMENTS_DIR: &str = "documents";
/// The folder holding a task's child tasks, one folder per task.
pub const TASKS_DIR: &str = "tasks";
/// Project workflows: `workflows/<dir>/workflow.toml` and the files it names.
pub const WORKFLOWS_DIR: &str = "workflows";
/// A workflow's definition file.
pub const WORKFLOW_FILE: &str = "workflow.toml";
/// Project profiles: `profiles/<name>/...`.
pub const PROFILES_DIR: &str = "profiles";
/// Record logs: `records/<name>/<YYYY-MM-DD>.jsonl`.
pub const RECORDS_DIR: &str = "records";

/// The folders `definitions/` holds before any is registered, besides the files named above.
pub const KNOWN_FOLDERS: [&str; 5] = [
    DOCUMENTS_DIR,
    TASKS_DIR,
    WORKFLOWS_DIR,
    PROFILES_DIR,
    RECORDS_DIR,
];

/// The only file committed outside `definitions/`, in the first commit.
pub const GITATTRIBUTES_FILE: &str = ".gitattributes";
/// Its contents: line endings never create textual conflicts across editors.
pub const GITATTRIBUTES_CONTENTS: &str = "* text=auto\n";

/// The folder of `definitions/` that holds the GitHub-hosted lanes' settings (`github.toml`).
pub const GITHUB_DIR: &str = "github";
/// The lane table's folder and file inside `definitions/`: `lanes/lanes.toml`.
pub const LANES_TABLE_FILE: &str = "lanes/lanes.toml";
/// A profile's own file, inside `definitions/profiles/<name>/`.
pub const PROFILE_FILE: &str = "profile.toml";
/// The generated workflows of hosted lanes, the only files committed outside `definitions/`
/// besides [`GITATTRIBUTES_FILE`]: `.github/workflows/bongos-<name>.yml`.
pub const HOSTED_WORKFLOW_PREFIX: &str = ".github/workflows/bongos-";
/// The extension of a hosted workflow file.
pub const HOSTED_WORKFLOW_SUFFIX: &str = ".yml";

/// Whether `path` (from the repository root) is a hosted workflow file,
/// `.github/workflows/bongos-<name>.yml` with a non-empty name, directly in
/// `.github/workflows/`.
pub fn is_hosted_workflow_file(path: &str) -> bool {
    path.strip_prefix(HOSTED_WORKFLOW_PREFIX)
        .and_then(|rest| rest.strip_suffix(HOSTED_WORKFLOW_SUFFIX))
        .is_some_and(|name| !name.is_empty() && !name.contains('/'))
}

/// The project folder's non-bare clone, `main` checked out.
pub const REPOSITORY_DIR: &str = "repository";
/// The default place of working copies; never inside [`REPOSITORY_DIR`].
pub const WORKING_COPIES_DIR: &str = "working-copies";
/// The per-machine state of a project.
pub const STATE_DIR: &str = "state";
/// Files of tasks, one folder per task id (and one for the project id).
pub const FILES_DIR: &str = "files";
/// The folder of a project folder that lanes' named directories default to:
/// `lanes/<lane>/<name>`.
pub const LANES_DIR: &str = "lanes";
/// The folder of bongos's data folder that project folders default to: `projects/<slug>`.
pub const PROJECTS_DIR: &str = "projects";

/// The state store, in [`STATE_DIR`].
pub const STATE_DB_FILE: &str = "state.db";
/// The host lock, in [`STATE_DIR`].
pub const HOST_LOCK_FILE: &str = "host.lock";
/// The landing lock, in [`STATE_DIR`].
pub const LANDING_LOCK_FILE: &str = "landing.lock";
/// Pinned commits, in [`STATE_DIR`].
pub const PINS_DIR: &str = "pins";
/// Replaced files, in [`STATE_DIR`].
pub const REPLACED_DIR: &str = "replaced";
/// The snapshot index, in [`STATE_DIR`].
pub const SNAPSHOT_INDEX_FILE: &str = "snapshot.index";

/// The only token of a layout template (the user setting `project_repository.layout`).
pub const FOLDER_TOKEN: &str = "{folder}";

/// The default template of each part, resolved once when a project is created.
pub const DEFAULT_REPOSITORY_TEMPLATE: &str = "{folder}/repository";
pub const DEFAULT_WORKING_COPIES_TEMPLATE: &str = "{folder}/working-copies";
pub const DEFAULT_STATE_TEMPLATE: &str = "{folder}/state";
pub const DEFAULT_FILES_TEMPLATE: &str = "{folder}/files";

/// `template` with [`FOLDER_TOKEN`] replaced by `folder`.
pub fn resolve_template(template: &str, folder: &str) -> String {
    template.replace(FOLDER_TOKEN, folder)
}

/// Whether `name` is one of [`KNOWN_FOLDERS`].
pub fn is_known_folder(name: &str) -> bool {
    KNOWN_FOLDERS.contains(&name)
}
