//! The edit match keys of a policy rule: `edit_paths`, `edit_keys` and `edit_outside`, which
//! apply to the tools that write files (`Write`, `Edit`, `MultiEdit`, `NotebookEdit`).
//!
//! ```toml
//! [[rules]]
//! id = "keep-caps"
//! match = { edit_paths = ["/work/copy/policy/**"], edit_keys = { files = ["/work/copy/workflows/*/workflow.toml"], keys = ["nodes.*.max_turns"] } }
//! action = "refuse"
//! message = "caps are kept by a person"
//! ```
//!
//! The edited path is resolved against the call's working directory and its `.` and `..` parts
//! are removed; a glob is matched against that path and against the path with its symbolic links
//! resolved, so a link never hides a target. `*` stays inside one path segment and `**` crosses
//! directories.
//!
//! - `edit_paths`: the edited path matches a glob.
//! - `edit_keys`: the edited path matches one of `files`, and after the edit is applied in memory
//!   to the file on disk (an `Edit`'s old and new strings, a `MultiEdit`'s edits in order, a
//!   `Write`'s whole content; a missing file is an empty document) a listed key path has another
//!   value. A key path is dotted, `*` stands for one segment (a table key or an array index), and
//!   a key path naming a table covers everything under it. A file that does not parse after the
//!   edit (or before it), or an edit that cannot be applied in memory (among them an `Edit` or
//!   `MultiEdit` step whose non-empty old string is not in the text, or is there more than once
//!   without `replace_all`), matches (fail closed), with a message saying so.
//! - `edit_outside`: the edited path is not inside any of the listed directories.
//!
//! A rule with several of these matches when any of them does; with a `tool` as well, the tool
//! must match too. A call of an edit tool that names no path, or a relative path with no working
//! directory, matches every edit key (fail closed).

use std::path::{Component, Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use toml::Value as TomlValue;

/// The Claude tools that write files, which the edit keys apply to.
pub const EDIT_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];

/// One `edit_keys` entry: the files it watches and the key paths that may not change.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EditKeys {
    pub files: Vec<String>,
    pub keys: Vec<String>,
    /// Why these keys are kept, shown with the rule; never matched.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

/// The message of a match on a file whose keys cannot be checked after the edit.
pub fn unparseable_after(path: &Path) -> String {
    format!(
        "could not parse {} after the edit; protected keys cannot be checked",
        path.display()
    )
}

/// The message of a match on a file whose keys cannot be checked before the edit.
pub fn unparseable_before(path: &Path) -> String {
    format!(
        "could not parse {} before the edit; protected keys cannot be checked",
        path.display()
    )
}

/// What an edit key found for a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditHit {
    /// The call is no edit, or no key matched.
    None,
    /// A key matched: the rule's own message applies.
    Matched,
    /// A key matched because the edited file could not be checked: this message replaces the
    /// rule's.
    Unchecked(String),
}

/// Whether `tool` writes files.
pub fn is_edit_tool(tool: &str) -> bool {
    EDIT_TOOLS.contains(&tool)
}

/// The path an edit tool call writes, as given.
fn target(tool: &str, input: &Value) -> Option<String> {
    let field = if tool == "NotebookEdit" {
        "notebook_path"
    } else {
        "file_path"
    };
    input
        .get(field)
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(str::to_string)
}

/// `path` with its `.` and `..` parts removed, without reading the disk.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path` (absolute, lexical) with its longest existing ancestor's symbolic links resolved.
fn real(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path.to_path_buf();
    loop {
        if let Ok(canonical) = std::fs::canonicalize(&existing) {
            let mut out = canonical;
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (
            existing.file_name().map(|name| name.to_os_string()),
            existing.parent(),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The edited path resolved against `cwd`: its lexical form and its form with links resolved.
/// `None` when the path is relative and there is no working directory.
fn resolve(path: &str, cwd: Option<&Path>) -> Option<(PathBuf, PathBuf)> {
    let given = Path::new(path);
    let joined = if given.is_absolute() {
        given.to_path_buf()
    } else {
        cwd?.join(given)
    };
    if !joined.is_absolute() {
        return None;
    }
    let plain = lexical(&joined);
    let resolved = real(&plain);
    Some((plain, resolved))
}

/// Globs compiled as the protected section compiles them; `None` when one is invalid, which
/// then matches every path (fail closed).
fn globs(patterns: &[String]) -> Option<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(
            GlobBuilder::new(pattern)
                .literal_separator(true)
                .build()
                .ok()?,
        );
    }
    builder.build().ok()
}

/// Whether `pattern` is a valid edit glob.
pub fn valid_glob(pattern: &str) -> bool {
    globs(&[pattern.to_string()]).is_some()
}

fn any_match(patterns: &[String], paths: &(PathBuf, PathBuf)) -> bool {
    match globs(patterns) {
        None => true,
        Some(set) => set.is_match(&paths.0) || set.is_match(&paths.1),
    }
}

/// Whether `path` is inside `dir` (both lexical or both resolved).
fn inside(path: &Path, dir: &Path) -> bool {
    path.starts_with(dir)
}

fn outside(dirs: &[String], paths: &(PathBuf, PathBuf)) -> bool {
    let plain_in = dirs
        .iter()
        .any(|dir| inside(&paths.0, &lexical(Path::new(dir))));
    let real_in = dirs
        .iter()
        .any(|dir| inside(&paths.1, &real(&lexical(Path::new(dir)))));
    !(plain_in && real_in)
}

/// The message of a match on a file whose edit names an old string the file does not hold
/// exactly once (or at all, with `replace_all`): the tool may still edit it after normalizing
/// quotes or line ends, so its keys cannot be checked.
pub fn unmatched_old_string(path: &Path) -> String {
    format!(
        "the old string of the edit of {} is not found exactly once in the file; protected keys cannot be checked",
        path.display()
    )
}

/// Why an edit could not be applied in memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unapplied {
    /// A notebook edit or a malformed input.
    Malformed,
    /// A non-empty old string is not in the text, or is there more than once without
    /// `replace_all`.
    Unmatched,
}

/// The text of the file at `path` after the call's edit, applied in memory to `before`; an
/// error when the call cannot be applied (a notebook edit, a malformed input, or an old string
/// the text does not hold as the edit needs it, each `MultiEdit` step included).
fn after_edit(tool: &str, input: &Value, before: &str) -> Result<String, Unapplied> {
    fn text<'a>(value: &'a Value, field: &str) -> Result<&'a str, Unapplied> {
        value
            .get(field)
            .and_then(Value::as_str)
            .ok_or(Unapplied::Malformed)
    }
    let apply = |current: String, edit: &Value| -> Result<String, Unapplied> {
        let old = text(edit, "old_string")?;
        let new = text(edit, "new_string")?;
        let all = edit
            .get("replace_all")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if old.is_empty() {
            return Ok(format!("{new}{current}"));
        }
        let found = current.matches(old).take(2).count();
        if found == 0 || (found > 1 && !all) {
            return Err(Unapplied::Unmatched);
        }
        Ok(if all {
            current.replace(old, new)
        } else {
            current.replacen(old, new, 1)
        })
    };
    match tool {
        "Write" => text(input, "content").map(str::to_string),
        "Edit" => apply(before.to_string(), input),
        "MultiEdit" => {
            let edits = input
                .get("edits")
                .and_then(Value::as_array)
                .ok_or(Unapplied::Malformed)?;
            edits
                .iter()
                .try_fold(before.to_string(), |current, edit| apply(current, edit))
        }
        _ => Err(Unapplied::Malformed),
    }
}

fn parse(text: &str) -> Option<TomlValue> {
    toml_edit::de::from_str::<toml::Table>(text)
        .ok()
        .map(TomlValue::Table)
}

fn child<'a>(value: Option<&'a TomlValue>, segment: &str) -> Option<&'a TomlValue> {
    match value? {
        TomlValue::Table(table) => table.get(segment),
        TomlValue::Array(items) => segment.parse::<usize>().ok().and_then(|at| items.get(at)),
        _ => None,
    }
}

fn children(value: Option<&TomlValue>) -> Vec<String> {
    match value {
        Some(TomlValue::Table(table)) => table.keys().cloned().collect(),
        Some(TomlValue::Array(items)) => (0..items.len()).map(|at| at.to_string()).collect(),
        _ => Vec::new(),
    }
}

fn is_container(value: Option<&TomlValue>) -> bool {
    matches!(value, Some(TomlValue::Table(_) | TomlValue::Array(_)))
}

/// Whether a key matching `pattern` has another value in `new` than in `old`, appears or
/// disappears.
fn differs(pattern: &[&str], old: Option<&TomlValue>, new: Option<&TomlValue>) -> bool {
    if old == new {
        return false;
    }
    let Some((segment, rest)) = pattern.split_first() else {
        return true;
    };
    if !is_container(old) && !is_container(new) {
        return false;
    }
    if *segment == "*" {
        let mut names = children(old);
        names.extend(children(new));
        names
            .iter()
            .any(|name| differs(rest, child(old, name), child(new, name)))
    } else {
        differs(rest, child(old, segment), child(new, segment))
    }
}

/// Whether any of `keys` differs between the documents `before` and `after`.
pub fn keys_differ(keys: &[String], before: &TomlValue, after: &TomlValue) -> bool {
    keys.iter().any(|key| {
        let pattern: Vec<&str> = key.split('.').collect();
        differs(&pattern, Some(before), Some(after))
    })
}

/// What the keys of `entry` say of the edit of the file at `paths`.
fn keys_hit(entry: &EditKeys, tool: &str, input: &Value, paths: &(PathBuf, PathBuf)) -> EditHit {
    if !any_match(&entry.files, paths) {
        return EditHit::None;
    }
    let shown = &paths.0;
    let before = match std::fs::read_to_string(&paths.1) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(_) => return EditHit::Unchecked(unparseable_before(shown)),
    };
    let Some(old) = parse(&before) else {
        return EditHit::Unchecked(unparseable_before(shown));
    };
    let after = match after_edit(tool, input, &before) {
        Ok(after) => after,
        Err(Unapplied::Unmatched) => return EditHit::Unchecked(unmatched_old_string(shown)),
        Err(Unapplied::Malformed) => return EditHit::Unchecked(unparseable_after(shown)),
    };
    let Some(new) = parse(&after) else {
        return EditHit::Unchecked(unparseable_after(shown));
    };
    if keys_differ(&entry.keys, &old, &new) {
        EditHit::Matched
    } else {
        EditHit::None
    }
}

/// What the edit keys of a rule say of a call of `tool` with `input` in `cwd`.
pub fn edit_hit(
    edit_paths: &[String],
    edit_keys: &[EditKeys],
    edit_outside: &[String],
    tool: &str,
    input: &Value,
    cwd: Option<&Path>,
) -> EditHit {
    if !is_edit_tool(tool) {
        return EditHit::None;
    }
    let Some(paths) = target(tool, input).and_then(|path| resolve(&path, cwd)) else {
        return EditHit::Matched;
    };
    if !edit_outside.is_empty() && outside(edit_outside, &paths) {
        return EditHit::Matched;
    }
    if !edit_paths.is_empty() && any_match(edit_paths, &paths) {
        return EditHit::Matched;
    }
    let mut found = EditHit::None;
    for entry in edit_keys {
        match keys_hit(entry, tool, input, &paths) {
            EditHit::None => {}
            EditHit::Matched => return EditHit::Matched,
            unchecked => found = unchecked,
        }
    }
    found
}
