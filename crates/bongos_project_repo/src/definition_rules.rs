//! The rules check 1 applies to the folders of `definitions/` that other features own, held
//! apart from the app: a [`DefinitionRuleSet`] is built from a registry or by the owning
//! crates' `contribute` functions, and answers over any file list without an `App`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bongos_project_repo_model::{Problem, RelPath};
use bongos_workflow_model::{
    Definition, DefinitionSource, Diagnostic, NeedsValidator, ValidationHook,
};

use crate::landing_checks::{CheckKindParser, CheckRegistry, FolderValidator, WorkflowResolver};
use crate::tree_checks::{TreeCheck, TreeFiles, TreeProblem};

/// The folders of `definitions/` that other features own, each with the validator check 1 runs
/// over its files, in the order they were added.
#[derive(Clone, Default)]
pub struct DefinitionRuleSet {
    folders: Vec<(String, FolderValidator)>,
    kinds: BTreeMap<String, CheckKindParser>,
    check_names: Vec<String>,
    /// The amending checks' names, each with the files under `definitions/` it may write.
    amending: Vec<(String, Vec<String>)>,
    workflows: Option<WorkflowResolver>,
    tree_checks: Vec<TreeCheck>,
    hooks: Vec<ValidationHook>,
    /// The keys a lane table may hold beyond the lanes' own (`kind.pulls`, say).
    lane_table_keys: Vec<String>,
    /// The validator of a workflow node's `needs`; with none, `needs` is not available.
    needs: Option<NeedsValidator>,
}

impl DefinitionRuleSet {
    /// Accepts `key` in a lane table beyond the lanes' own keys.
    pub fn add_lane_table_key(&mut self, key: &str) {
        if !self.lane_table_keys.iter().any(|known| known == key) {
            self.lane_table_keys.push(key.to_string());
        }
    }

    /// The keys a lane table may hold beyond the lanes' own, in the order they were added.
    pub fn lane_table_keys(&self) -> Vec<&str> {
        self.lane_table_keys.iter().map(String::as_str).collect()
    }

    /// Judges a workflow node's `needs` with `validator`.
    pub fn set_needs(&mut self, validator: NeedsValidator) {
        self.needs = Some(validator);
    }

    /// The validator of a workflow node's `needs`, when one was set.
    pub fn needs(&self) -> Option<NeedsValidator> {
        self.needs
    }

    /// A set with no folders.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the folder `name` with the `validator` of its files.
    pub fn add_folder(
        &mut self,
        name: &str,
        validator: impl Fn(&Path, &str) -> Vec<Problem> + Send + Sync + 'static,
    ) {
        self.folders.push((name.to_string(), Arc::new(validator)));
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

    /// Adds the check kind `name`, parsed by `parse`.
    pub fn add_kind(&mut self, name: &str, parse: CheckKindParser) {
        self.kinds.insert(name.to_string(), parse);
    }

    /// The parser of `kind`: an added one, or the `script` kind this crate ships.
    pub fn kind(&self, kind: &str) -> Option<CheckKindParser> {
        self.kinds.get(kind).cloned().or_else(|| {
            (kind == crate::script_check::SCRIPT_KIND)
                .then(|| Arc::new(crate::script_check::parse_script) as CheckKindParser)
        })
    }

    /// The names of the added check kinds (not the built-in `script` kind), in name order.
    pub fn kind_names(&self) -> impl Iterator<Item = &str> {
        self.kinds.keys().map(String::as_str)
    }

    /// The names of the registered landing checks, in the order they were added.
    pub fn check_names(&self) -> impl Iterator<Item = &str> {
        self.check_names.iter().map(String::as_str)
    }

    /// Adds the name of a registered landing check.
    pub fn add_check_name(&mut self, name: &str) {
        self.check_names.push(name.to_string());
    }

    /// Whether `name` is a registered landing check.
    pub fn has_check(&self, name: &str) -> bool {
        self.check_names.iter().any(|known| known == name)
    }

    /// Adds an amending check named `name`, which may write `stamp_paths` under `definitions/`.
    pub fn add_amending(&mut self, name: &str, stamp_paths: &[RelPath]) {
        let paths = stamp_paths
            .iter()
            .map(|path| path.as_str().to_string())
            .collect();
        self.amending.push((name.to_string(), paths));
    }

    /// The amending checks' names, in the order they were added.
    pub fn amending_names(&self) -> impl Iterator<Item = &str> {
        self.amending.iter().map(|(name, _)| name.as_str())
    }

    /// The files under `definitions/` the amending checks may write.
    pub fn stamp_paths(&self) -> Vec<String> {
        self.amending
            .iter()
            .flat_map(|(_, paths)| paths.iter().cloned())
            .collect()
    }

    /// Sets the resolver the `references` built-in asks about a todo's workflow outside the
    /// project's own folder.
    pub fn set_workflow_resolver(&mut self, resolver: WorkflowResolver) {
        self.workflows = Some(resolver);
    }

    /// Whether a workflow resolver is installed.
    pub fn has_workflow_resolver(&self) -> bool {
        self.workflows.is_some()
    }

    /// Whether the workflow `name` resolves outside the project; true while no resolver is set,
    /// since nothing can be said.
    pub fn workflow_resolves(&self, name: &str) -> bool {
        self.workflows
            .as_ref()
            .is_none_or(|resolver| resolver(name))
    }

    /// Adds the check `name`, a function over the files of one tree.
    pub fn add_tree_check(
        &mut self,
        name: &str,
        run: impl Fn(&TreeFiles, &DefinitionRuleSet) -> Vec<TreeProblem> + Send + Sync + 'static,
    ) {
        self.tree_checks.push(TreeCheck {
            name: name.to_string(),
            run: std::sync::Arc::new(run),
        });
    }

    /// The tree checks, in the order they were added.
    pub fn tree_checks(&self) -> &[TreeCheck] {
        &self.tree_checks
    }

    /// The problems every tree check finds in `files`, in the order the checks were added.
    pub fn tree_problems(&self, files: &TreeFiles) -> Vec<TreeProblem> {
        self.tree_checks
            .iter()
            .flat_map(|check| (check.run)(files, self))
            .collect()
    }

    /// Adds the workflow validation `hook`; adding the same hook twice keeps one.
    pub fn add_hook(&mut self, hook: ValidationHook) {
        if !self
            .hooks
            .iter()
            .any(|known| std::ptr::fn_addr_eq(*known, hook))
        {
            self.hooks.push(hook);
        }
    }

    /// Removes the workflow validation `hook`; whether it was in the set.
    pub fn remove_hook(&mut self, hook: ValidationHook) -> bool {
        let before = self.hooks.len();
        self.hooks
            .retain(|known| !std::ptr::fn_addr_eq(*known, hook));
        self.hooks.len() != before
    }

    /// The workflow validation hooks, in the order they were added.
    pub fn hooks(&self) -> &[ValidationHook] {
        &self.hooks
    }

    /// The diagnostics every hook reports on `definition`, read through `source` (rooted at the
    /// project's definitions).
    pub fn hook_diagnostics(
        &self,
        definition: &Definition,
        source: &dyn DefinitionSource,
    ) -> Vec<Diagnostic> {
        run_hooks(&self.hooks, definition, source)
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
            kinds: registry.kinds.clone(),
            check_names: registry
                .checks
                .iter()
                .map(|check| check.name().to_string())
                .collect(),
            amending: registry
                .amending
                .iter()
                .map(|check| {
                    let paths = check
                        .stamp_paths()
                        .iter()
                        .map(|path| path.as_str().to_string())
                        .collect();
                    (check.name().to_string(), paths)
                })
                .collect(),
            workflows: registry.workflows.clone(),
            tree_checks: Vec::new(),
            hooks: registry.hooks.clone(),
            lane_table_keys: Vec::new(),
            needs: None,
        }
    }
}

impl CheckRegistry {
    /// The folder rules this registry holds.
    pub fn definition_rule_set(&self) -> DefinitionRuleSet {
        DefinitionRuleSet::from(self)
    }
}

/// The diagnostics every one of `hooks` reports on `definition`, read through `source`.
pub fn run_hooks(
    hooks: &[ValidationHook],
    definition: &Definition,
    source: &dyn DefinitionSource,
) -> Vec<Diagnostic> {
    hooks
        .iter()
        .flat_map(|hook| hook(definition, source))
        .collect()
}
