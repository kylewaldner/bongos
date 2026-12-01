//! The files of `definitions/` the project profile checks read: every profile, the lane table,
//! the pools and the triggers. Reading them is separate from checking them, so the checks are
//! pure over a [`DefinitionFiles`] and tests build one from text.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use bongos_project_profile_model::confirmation::Files;

pub const PROFILES_FOLDER: &str = "profiles";
pub const LANES_FOLDER: &str = "lanes";
pub const POOLS_FOLDER: &str = "pools";
pub const TRIGGERS_FOLDER: &str = "triggers";
pub const LANE_TABLE: &str = "lanes/lanes.toml";
pub const POOLS_FILE: &str = "pools/pools.toml";
pub const TRIGGERS_FILE: &str = "triggers/triggers.toml";
pub const PROFILE_FILE: &str = "profile.toml";

/// The largest file read; a bigger one is left out (the schema check limits file sizes).
const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// The texts of the relevant files, by path relative to `definitions/`, the bytes of every
/// file under `profiles/` (what a confirmation copies and compares), and the links among them
/// that leave the folder.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DefinitionFiles {
    files: BTreeMap<String, String>,
    profile_bytes: BTreeMap<String, Vec<u8>>,
    escaping: BTreeSet<String>,
}

impl DefinitionFiles {
    /// The files given as texts; those under `profiles/` are also the profile folders' bytes.
    pub fn new(files: impl IntoIterator<Item = (String, String)>) -> Self {
        let files: BTreeMap<String, String> = files.into_iter().collect();
        let profile_bytes = files
            .iter()
            .filter(|(path, _)| path.starts_with("profiles/"))
            .map(|(path, text)| (path.clone(), text.clone().into_bytes()))
            .collect();
        Self {
            files,
            profile_bytes,
            escaping: BTreeSet::new(),
        }
    }

    /// Every file of the folder `profiles/<slug>/`, by path inside that folder. A symbolic link
    /// is not a file of the folder.
    pub fn profile_folder(&self, slug: &str) -> Files {
        let prefix = format!("profiles/{slug}/");
        self.profile_bytes
            .iter()
            .filter_map(|(path, bytes)| {
                Some((path.strip_prefix(&prefix)?.to_string(), bytes.clone()))
            })
            .collect()
    }

    /// Marks `path` as a symbolic link that leaves the project.
    pub fn with_escaping(mut self, path: &str) -> Self {
        self.escaping.insert(path.to_string());
        self
    }

    pub fn text(&self, path: &str) -> Option<&str> {
        self.files.get(path).map(String::as_str)
    }

    /// The paths of the symbolic links under `profiles/` that leave the project.
    pub fn escaping(&self) -> impl Iterator<Item = &str> {
        self.escaping
            .iter()
            .map(String::as_str)
            .filter(|path| path.starts_with("profiles/"))
    }

    /// Every `profiles/<slug>/profile.toml`, as (slug, path, text), ordered by slug.
    pub fn profiles(&self) -> Vec<(String, String, String)> {
        self.files
            .iter()
            .filter_map(|(path, text)| {
                let rest = path.strip_prefix("profiles/")?;
                let (slug, file) = rest.split_once('/')?;
                (file == PROFILE_FILE).then(|| (slug.to_string(), path.clone(), text.clone()))
            })
            .collect()
    }

    /// Reads the files of `definitions` (the folder, not the repository). A symbolic link is
    /// never followed: one that resolves outside `definitions` is recorded as escaping.
    pub fn load(definitions: &Path) -> Self {
        let mut found = Self::default();
        let Ok(root) = definitions.canonicalize() else {
            return found;
        };
        for folder in [PROFILES_FOLDER, LANES_FOLDER, POOLS_FOLDER, TRIGGERS_FOLDER] {
            found.walk(&definitions.join(folder), folder, &root);
        }
        found
    }

    fn walk(&mut self, dir: &Path, relative: &str, root: &Path) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            let relative = format!("{relative}/{name}");
            let path = entry.path();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                let inside = path
                    .canonicalize()
                    .is_ok_and(|target| target.starts_with(root));
                if !inside {
                    self.escaping.insert(relative);
                }
            } else if kind.is_dir() {
                self.walk(&path, &relative, root);
            } else if kind.is_file() {
                let small = entry
                    .metadata()
                    .is_ok_and(|metadata| metadata.len() <= MAX_FILE_BYTES);
                if !small {
                    continue;
                }
                if relative.starts_with("profiles/")
                    && let Ok(bytes) = std::fs::read(&path)
                {
                    self.profile_bytes.insert(relative.clone(), bytes);
                }
                if is_read(&relative)
                    && let Ok(text) = std::fs::read_to_string(&path)
                {
                    self.files.insert(relative, text);
                }
            }
        }
    }
}

fn is_read(path: &str) -> bool {
    matches!(path, LANE_TABLE | POOLS_FILE | TRIGGERS_FILE)
        || path
            .strip_prefix("profiles/")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(_, file)| file == PROFILE_FILE)
}
