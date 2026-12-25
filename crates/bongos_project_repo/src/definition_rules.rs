//! The rules check 1 applies to the folders of `definitions/` that other features own, held
//! apart from the app: a [`DefinitionRuleSet`] is built from a registry or by the owning
//! crates' `contribute` functions, and answers over any file list without an `App`.

use std::path::Path;

use bongos_project_repo_model::Problem;

use crate::landing_checks::{CheckRegistry, FolderValidator};

/// The folders of `definitions/` that other features own, each with the validator check 1 runs
/// over its files, in the order they were added.
#[derive(Clone, Default)]
pub struct DefinitionRuleSet {
    folders: Vec<(String, FolderValidator)>,
}

impl DefinitionRuleSet {
    /// A set with no folders.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the folder `name` with the `validator` of its files.
    pub fn add_folder(&mut self, name: &str, validator: FolderValidator) {
        self.folders.push((name.to_string(), validator));
    }

    /// The folders with their validators, in the order they were added.
    pub fn folders(&self) -> &[(String, FolderValidator)] {
        &self.folders
    }

    /// The folder names, in the order they were added.
    pub fn folder_names(&self) -> impl Iterator<Item = &str> {
        self.folders.iter().map(|(name, _)| name.as_str())
    }

    /// Whether `name` is one of the folders.
    pub fn has_folder(&self, name: &str) -> bool {
        self.folder_names().any(|folder| folder == name)
    }

    /// The problems every validator of the folder that holds `path` (relative to `definitions/`)
    /// finds in its `bytes`; none for a file outside every folder.
    pub fn folder_file_problems(&self, path: &str, bytes: &[u8]) -> Vec<Problem> {
        let Some((folder, _)) = path.split_once('/') else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(bytes);
        self.folders
            .iter()
            .filter(|(name, _)| name == folder)
            .flat_map(|(_, validator)| validator(Path::new(path), &text))
            .collect()
    }
}

impl From<&CheckRegistry> for DefinitionRuleSet {
    fn from(registry: &CheckRegistry) -> Self {
        Self {
            folders: registry.folders.clone(),
        }
    }
}

impl CheckRegistry {
    /// The folder rules this registry holds.
    pub fn definition_rule_set(&self) -> DefinitionRuleSet {
        DefinitionRuleSet::from(self)
    }
}
