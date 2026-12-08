//! How a landed change can reach running lanes.
//!
//! Every changed file gets a class: outside the roll (read where it is used, never by a running
//! lane), live (read again at a lane's next job boundary), stop-first (applies only to a stopped
//! lane), or never safe (lane, queue and pool files, the dispatcher's workflow and the paths the
//! project declares shared). The change's kind follows from its files and its mark.
//!
//! Precedence for a file: never safe, then the pinned check declarations and profiles, then the
//! built-in outside paths, then the declared `stop_first` globs, then the declared `live` globs,
//! and an undeclared file is stop-first.

use std::collections::BTreeSet;
use std::fmt;

use bongos_project_profile_model::{ChangeClass, Profile, classify::changes, parse_profile};
use serde::{Deserialize, Serialize};
use toml::Value;

use crate::FileSet;
use crate::glob::{Globs, parse_toml};
use crate::protected::DEFINITION_GLOBS;

/// The project's declaration file.
pub const DECLARATION_FILE: &str = "supervision/compatibility.toml";
/// A project profile.
pub const PROFILE_GLOB: &str = "profiles/*/profile.toml";
/// Task files: the top group's and every task's.
pub const TASK_FILE_GLOBS: [&str; 2] = ["task.toml", "tasks/**/task.toml"];
/// The table of a task file that pins its checks.
pub const CHECKS_TABLE: &str = "checks";

/// The kind of a whole change, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Nothing a running lane reads.
    Outside,
    /// Every lane picks it up at its next job boundary.
    Live,
    /// Would need stopping, but the change carries a `safe` mark.
    Marked,
    /// Lands only once every lane has stopped.
    StopFirst,
}

/// The class of one changed file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PathClass {
    Outside,
    Live,
    StopFirst,
    /// Never rolls to running lanes, whatever the mark; the reason names the class.
    NeverSafe(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileClass {
    pub path: String,
    pub class: PathClass,
    /// Why the file has its class.
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeKind {
    pub kind: Kind,
    /// The first never-safe file, as `<path> (<class>)`.
    pub never_safe: Option<String>,
    pub per_file: Vec<FileClass>,
}

/// The mark a change carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    #[default]
    None,
    /// The author says the change is safe to roll to running lanes.
    Safe,
    /// The author says every lane must stop first.
    NeedsEveryLaneStopped,
}

/// The project's `supervision/compatibility.toml`: globs of paths that are live, stop-first or
/// shared by every lane (never safe).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Declaration {
    pub live: Vec<String>,
    pub stop_first: Vec<String>,
    pub shared: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatError {
    Parse(String),
    UnknownKey(String),
    NotStrings(String),
    BadGlob {
        key: String,
        glob: String,
        reason: String,
    },
}

impl fmt::Display for CompatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(reason) => write!(f, "{DECLARATION_FILE}: {reason}"),
            Self::UnknownKey(key) => write!(f, "{DECLARATION_FILE}: unknown key `{key}`"),
            Self::NotStrings(key) => {
                write!(f, "{DECLARATION_FILE}: `{key}` must be an array of strings")
            }
            Self::BadGlob { key, glob, reason } => {
                write!(f, "{DECLARATION_FILE}: `{key}` glob {glob:?}: {reason}")
            }
        }
    }
}

impl std::error::Error for CompatError {}

impl Declaration {
    pub fn parse(text: &str) -> Result<Self, CompatError> {
        let document = parse_toml(text).map_err(CompatError::Parse)?;
        let mut declaration = Self::default();
        let Value::Table(root) = document else {
            return Err(CompatError::Parse("not a table".into()));
        };
        for (key, value) in root {
            let target = match key.as_str() {
                "live" => &mut declaration.live,
                "stop_first" => &mut declaration.stop_first,
                "shared" => &mut declaration.shared,
                _ => return Err(CompatError::UnknownKey(key)),
            };
            let Value::Array(items) = value else {
                return Err(CompatError::NotStrings(key));
            };
            for item in items {
                let Value::String(glob) = item else {
                    return Err(CompatError::NotStrings(key));
                };
                Globs::new(&[&glob]).map_err(|(_, reason)| CompatError::BadGlob {
                    key: key.clone(),
                    glob: glob.clone(),
                    reason,
                })?;
                target.push(glob);
            }
        }
        Ok(declaration)
    }
}

/// The built-in classes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Builtin {
    /// Outside the roll.
    pub outside: Vec<String>,
    /// Pinned check declarations: classed by the declaration, never outside.
    pub pinned: Vec<String>,
    /// Never safe, with the class each glob names.
    pub never_safe: Vec<(String, String)>,
}

pub fn builtin() -> Builtin {
    let strings = |items: &[&str]| items.iter().map(|item| item.to_string()).collect();
    Builtin {
        outside: strings(&[
            "project.toml",
            "plan.md",
            "documents/**",
            "tasks/**/documents/**",
            "tasks/**",
            "watchers/**",
            "supervision/**",
            "healing/**",
        ]),
        pinned: strings(&["checks/**"]),
        never_safe: [
            ("lanes/**", "lane files"),
            ("queues/**", "queue files"),
            ("pools/**", "pool files"),
        ]
        .iter()
        .map(|(glob, class)| (glob.to_string(), class.to_string()))
        .collect(),
    }
}

/// Classifies the change of `files` (the changed paths) from `master_tree` to `change_tree`.
/// Pure and deterministic: the files are taken in order, without repeats.
pub fn classify(
    files: &[String],
    master_tree: &FileSet,
    change_tree: &FileSet,
    decl: &Declaration,
    mark: Mark,
) -> ChangeKind {
    let builtin = builtin();
    let classifier = Classifier {
        outside: Globs::lossy(&builtin.outside),
        pinned: Globs::lossy(&builtin.pinned),
        never_safe: builtin
            .never_safe
            .iter()
            .map(|(glob, class)| (Globs::lossy(&[glob]), class.clone()))
            .chain(decl.shared.iter().map(|glob| {
                (
                    Globs::lossy(&[glob]),
                    format!("shared by every lane: {glob}"),
                )
            }))
            .collect(),
        dispatcher_folders: dispatcher_folders(master_tree)
            .into_iter()
            .chain(dispatcher_folders(change_tree))
            .collect(),
        task_files: Globs::lossy(&TASK_FILE_GLOBS),
        profiles: Globs::lossy(&[PROFILE_GLOB]),
        live: Globs::lossy(&decl.live),
        stop_first: Globs::lossy(&decl.stop_first),
    };

    let paths: BTreeSet<&str> = files.iter().map(String::as_str).collect();
    let per_file: Vec<FileClass> = paths
        .into_iter()
        .map(|path| {
            let (class, reason) = classifier.file(path, master_tree, change_tree);
            FileClass {
                path: path.to_string(),
                class,
                reason,
            }
        })
        .collect();

    let (kind, never_safe) = kind_of(&per_file, mark);
    ChangeKind {
        kind,
        never_safe,
        per_file,
    }
}

/// The kind of a change whose files have the classes `per_file`, with `mark`, and its first
/// never-safe file as `<path> (<class>)`: never safe wins; else every file outside or live is
/// `Live` (`Outside` when all are outside); else a `safe` mark makes it `Marked`; else it is
/// stop-first.
pub fn kind_of(per_file: &[FileClass], mark: Mark) -> (Kind, Option<String>) {
    let never_safe = per_file.iter().find_map(|file| match &file.class {
        PathClass::NeverSafe(class) => Some(format!("{} ({class})", file.path)),
        _ => None,
    });
    let kind = if never_safe.is_some() {
        Kind::StopFirst
    } else if per_file.iter().all(|file| file.class == PathClass::Outside) {
        Kind::Outside
    } else if mark == Mark::NeedsEveryLaneStopped {
        Kind::StopFirst
    } else if per_file
        .iter()
        .all(|file| matches!(file.class, PathClass::Outside | PathClass::Live))
    {
        Kind::Live
    } else if mark == Mark::Safe {
        Kind::Marked
    } else {
        Kind::StopFirst
    };
    (kind, never_safe)
}

struct Classifier {
    outside: Globs,
    pinned: Globs,
    never_safe: Vec<(Globs, String)>,
    dispatcher_folders: BTreeSet<String>,
    task_files: Globs,
    profiles: Globs,
    live: Globs,
    stop_first: Globs,
}

impl Classifier {
    fn file(&self, path: &str, master: &FileSet, change: &FileSet) -> (PathClass, String) {
        if let Some((_, class)) = self
            .never_safe
            .iter()
            .find(|(globs, _)| globs.is_match(path))
        {
            return (PathClass::NeverSafe(class.clone()), class.clone());
        }
        if let Some(folder) = self
            .dispatcher_folders
            .iter()
            .find(|folder| path.starts_with(folder.as_str()))
        {
            let class = format!("the dispatcher's workflow {}", folder.trim_end_matches('/'));
            return (PathClass::NeverSafe(class.clone()), class);
        }
        if self.task_files.is_match(path) {
            if !checks_differ(master.get(path), change.get(path)) {
                return (
                    PathClass::Outside,
                    "a task file whose checks are unchanged".into(),
                );
            }
            return self.declared(path, "a task file's pinned checks");
        }
        if self.pinned.is_match(path) {
            return self.declared(path, "a pinned check declaration");
        }
        if self.profiles.is_match(path) {
            return profile_class(master.get(path), change.get(path));
        }
        if path.starts_with("profiles/") {
            return (
                PathClass::Outside,
                "a profile's script, run from the confirmed copy".into(),
            );
        }
        if self.outside.is_match(path) {
            return (PathClass::Outside, "outside the roll".into());
        }
        self.declared(path, "undeclared")
    }

    /// The declared class of a path that is neither never safe nor outside.
    fn declared(&self, path: &str, what: &str) -> (PathClass, String) {
        if self.stop_first.is_match(path) {
            (PathClass::StopFirst, format!("{what}, declared stop-first"))
        } else if self.live.is_match(path) {
            (PathClass::Live, format!("{what}, declared live"))
        } else {
            (PathClass::StopFirst, format!("{what}, not declared live"))
        }
    }
}

/// Whether the `checks` table of a task file differs. A side that does not parse counts as a
/// difference (fail closed); a missing file has no checks.
fn checks_differ(old: Option<&str>, new: Option<&str>) -> bool {
    let checks = |text: Option<&str>| -> Result<Option<Value>, String> {
        match text {
            None => Ok(None),
            Some(text) => Ok(parse_toml(text)?.get(CHECKS_TABLE).cloned()),
        }
    };
    match (checks(old), checks(new)) {
        (Ok(old), Ok(new)) => old != new,
        _ => true,
    }
}

/// A profile's class: its strongest changed value. A side that does not parse is stop-first; a
/// missing side is an empty profile.
fn profile_class(old: Option<&str>, new: Option<&str>) -> (PathClass, String) {
    let parse = |text: Option<&str>| match text {
        None => Ok(Profile::default()),
        Some(text) => parse_profile("profile.toml", text),
    };
    let (Ok(old), Ok(new)) = (parse(old), parse(new)) else {
        return (
            PathClass::StopFirst,
            "a profile that could not be parsed".into(),
        );
    };
    let changed = changes(&old, &new);
    let first = |class: ChangeClass| {
        changed
            .iter()
            .find(|change| change.class == class)
            .map(|change| change.key.clone())
    };
    if let Some(key) = first(ChangeClass::StopFirst) {
        (
            PathClass::StopFirst,
            format!("profile value {key} is stop-first"),
        )
    } else if let Some(key) = first(ChangeClass::Live) {
        (PathClass::Live, format!("profile value {key} is live"))
    } else {
        (
            PathClass::Outside,
            "profile values that take effect on install or from the confirmed copy".into(),
        )
    }
}

/// The folders (with a trailing slash) of the workflow definitions in `tree` that declare
/// `dispatcher = true`.
fn dispatcher_folders(tree: &FileSet) -> Vec<String> {
    let definitions = Globs::lossy(&DEFINITION_GLOBS);
    tree.paths()
        .filter(|path| definitions.is_match(path))
        .filter(|path| {
            tree.get(path)
                .and_then(|text| parse_toml(text).ok())
                .and_then(|document| document.get("dispatcher").and_then(Value::as_bool))
                == Some(true)
        })
        .filter_map(|path| path.rfind('/').map(|slash| path[..=slash].to_string()))
        .collect()
}
