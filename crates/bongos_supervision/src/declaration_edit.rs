//! The files `watch: add`, `watch: stop` and the compatibility declaration template write into a
//! working copy of the project's definitions. The text is made here, purely and checked with the
//! parsers the host and the roll read the files with; [`write_into_copy`] puts it in the working
//! copy, and the person lands it through the project's usual landing.

use std::path::Path;

use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_supervision_model::compat::{DECLARATION_FILE, Declaration as CompatDeclaration};
use bongos_supervision_model::watchers::{self, BUILTINS};

use crate::heal::heal_rows::{has_symlink, safe_relative};
use crate::watch::watcher_folder::{SHIPPED_DECLARATIONS, WATCHERS_FOLDER, declaration_name};

/// A file to write into a working copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdit {
    /// Relative to the definitions folder, `/` separators.
    pub path: String,
    pub text: String,
}

/// Where a new watcher comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatcherSource {
    /// A shipped built-in, by name.
    Builtin(String),
    /// A script under `watchers/`, by its path relative to the definitions folder.
    Script(String),
}

fn declaration_path(name: &str) -> String {
    format!("{WATCHERS_FOLDER}/{name}.toml")
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn shipped_text(builtin: &str) -> Option<&'static str> {
    let path = declaration_path(builtin);
    SHIPPED_DECLARATIONS
        .iter()
        .find(|file| file.path == path)
        .map(|file| file.contents)
}

fn checked(edit: FileEdit) -> Result<FileEdit, String> {
    let file = edit.path.clone();
    let declaration = watchers::parse(&file, &edit.text).map_err(|errors| {
        errors
            .iter()
            .map(|e| crate::watch::watcher_folder::describe(&e.kind))
            .collect::<Vec<_>>()
            .join("; ")
    })?;
    match declaration.validate().first() {
        Some(error) => Err(crate::watch::watcher_folder::describe(&error.kind)),
        None => Ok(edit),
    }
}

/// `watch: add`: the declaration `watchers/<name>.toml`, written with `enabled = false` so
/// nothing runs until the person has read it and turned it on. A built-in starts from its shipped
/// declaration; a script from a template that watches the project and tells the person.
pub fn watch_add(name: &str, source: &WatcherSource) -> Result<FileEdit, String> {
    if !valid_name(name) {
        return Err(format!(
            "`{name}` is not a watcher name (letters, digits, - and _)"
        ));
    }
    let text = match source {
        WatcherSource::Builtin(builtin) => {
            let body = shipped_text(builtin).ok_or_else(|| {
                let names: Vec<&str> = BUILTINS.iter().map(|info| info.name).collect();
                format!(
                    "no built-in watcher is named `{builtin}` (the built-ins: {})",
                    names.join(", ")
                )
            })?;
            format!("enabled = false\n{body}")
        }
        WatcherSource::Script(program) => {
            if !program.starts_with(&format!("{WATCHERS_FOLDER}/")) || !safe_relative(program) {
                return Err(format!(
                    "the script `{program}` is not a file under {WATCHERS_FOLDER}/"
                ));
            }
            format!(
                "enabled = false\nprogram = \"{program}\"\nwatches = \"project\"\n\
                 severity = \"alert\"\nto = \"person\"\n"
            )
        }
    };
    checked(FileEdit {
        path: declaration_path(name),
        text,
    })
}

/// `watch: stop`: turns the watcher `name` off. `project_text` is the project's own declaration
/// of it when it has one (its `enabled` line is set to false and nothing else changes); a shipped
/// built-in the project does not declare gets a declaration of the shipped text with
/// `enabled = false`, which replaces the shipped one.
pub fn watch_stop(name: &str, project_text: Option<&str>) -> Result<FileEdit, String> {
    if !valid_name(name) {
        return Err(format!("`{name}` is not a watcher name"));
    }
    let text = match project_text {
        Some(text) => {
            let mut replaced = false;
            let mut lines: Vec<String> = text
                .lines()
                .map(|line| {
                    let is_enabled = line
                        .trim_start()
                        .strip_prefix("enabled")
                        .is_some_and(|rest| rest.trim_start().starts_with('='));
                    if is_enabled && !replaced {
                        replaced = true;
                        "enabled = false".to_string()
                    } else {
                        line.to_string()
                    }
                })
                .collect();
            if !replaced {
                lines.insert(0, "enabled = false".to_string());
            }
            format!("{}\n", lines.join("\n"))
        }
        None => format!(
            "enabled = false\n{}",
            shipped_text(name).ok_or_else(|| format!("no watcher is named `{name}` to stop"))?
        ),
    };
    debug_assert!(declaration_name(&declaration_path(name)).is_some());
    checked(FileEdit {
        path: declaration_path(name),
        text,
    })
}

/// The template of D17's "Add a compatibility declaration": generic example globs only, which the
/// person edits to fit the project. It parses as a [`CompatDeclaration`].
pub fn compatibility_template() -> FileEdit {
    let text = "# Which paths of the definitions folder a running lane takes, and which need\n\
        # every lane stopped first. Edit these examples to fit the project.\n\
        # live: lanes pick the change up at their next job boundary.\n\
        live = [\"workflows/*/prompts/**\"]\n\
        # stop_first: lanes must stop before the change lands.\n\
        stop_first = []\n\
        # shared: never safe to run beside the old version.\n\
        shared = []\n"
        .to_string();
    debug_assert!(CompatDeclaration::parse(&text).is_ok());
    FileEdit {
        path: DECLARATION_FILE.to_string(),
        text,
    }
}

/// The template when the project has no compatibility declaration (`existing` is `None`); `None`
/// when it has one.
pub fn compatibility_template_if_missing(existing: Option<&str>) -> Option<FileEdit> {
    existing.is_none().then(compatibility_template)
}

/// Writes `edit` into the working copy at `root` (under its definitions folder), creating the
/// folders above it. Refuses a path that leaves the folder or goes through a symlink.
pub fn write_into_copy(root: &Path, edit: &FileEdit) -> Result<(), String> {
    if !safe_relative(&edit.path) || has_symlink(root, &edit.path) {
        return Err(format!(
            "{} is not a path inside the definitions folder",
            edit.path
        ));
    }
    let full = root.join(DEFINITIONS_DIR).join(&edit.path);
    if let Some(parent) = full.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("{}: {error}", parent.display()))?;
    }
    std::fs::write(&full, &edit.text).map_err(|error| format!("{}: {error}", full.display()))
}
