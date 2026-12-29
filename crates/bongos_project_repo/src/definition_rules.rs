//! The rules check 1 applies to the folders of `definitions/` that other features own, held
//! apart from the app: a [`DefinitionRuleSet`] is built from a registry or by the owning
//! crates' `contribute` functions, and answers over any file list without an `App`. A set under
//! construction is a `&mut DefinitionRuleSet`; every folder validator, tree check and hook in it
//! is known by its name.

use std::collections::BTreeMap;
use std::path::Path;

use bongos_project_repo_model::{Diagnostic, Problem, RelPath};
use bongos_workflow_model::{Definition, DefinitionSource, NamedHook, NodeKeyRule};

use crate::landing_checks::{
    CheckKindParser, CheckRegistry, FolderValidator, WorkflowResolver, add_named,
};
use crate::rules::RuleContext;
use crate::tree_checks::{TreeCheck, TreeFiles, TreeProblem};

/// The folders of `definitions/` that other features own, each with the validator check 1 runs
/// over its files, in the order they were added.
#[derive(Clone, Default)]
pub struct DefinitionRuleSet {
    context: RuleContext,
    folders: Vec<(String, FolderValidator)>,
    kinds: BTreeMap<String, CheckKindParser>,
    check_names: Vec<String>,
    /// The amending checks' names, each with the files under `definitions/` it may write.
    amending: Vec<(String, Vec<String>)>,
    workflows: Option<WorkflowResolver>,
    tree_checks: Vec<TreeCheck>,
    hooks: Vec<NamedHook>,
    /// Files with the keys they accept besides their own, in the order they were declared.
    extends: Vec<(String, Vec<String>)>,
    node_keys: Vec<(String, NodeKeyRule)>,
}

/// What a rule set holds, as plain values: every folder with its validator's name, the kind,
/// check, amending, tree check and hook names, the extended keys and node keys, in the order
/// they were added. Two sets built the same way give equal snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuleSetSnapshot {
    pub folders: Vec<(String, String)>,
    pub kinds: Vec<String>,
    pub checks: Vec<String>,
    pub amending: Vec<(String, Vec<String>)>,
    pub tree_checks: Vec<String>,
    pub hooks: Vec<String>,
    pub extends: Vec<(String, Vec<String>)>,
    pub node_keys: Vec<String>,
    pub has_workflow_resolver: bool,
}

impl DefinitionRuleSet {
    /// A set with no rules, built with `context`.
    pub fn new(context: RuleContext) -> Self {
        Self {
            workflows: context.workflow_resolver().cloned(),
            context,
            ..Self::default()
        }
    }

    /// The context the set was built with.
    pub fn context(&self) -> &RuleContext {
        &self.context
    }

    /// Adds the folder `name` with the `validator` of its files, which gives problems; the
    /// validator is named by its function's type.
    pub fn add_folder<F>(&mut self, name: &str, validator: F)
    where
        F: Fn(&Path, &str) -> Vec<Problem> + Send + Sync + 'static,
    {
        self.add_folder_validator(name, FolderValidator::from_problems(validator));
    }

    /// Adds the folder `name` with the `validator` of its files.
    pub fn add_folder_validator(&mut self, name: &str, validator: FolderValidator) {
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

    /// Adds the check kind `name`, parsed by `parse`.
    pub fn add_kind(&mut self, name: &str, parse: CheckKindParser) {
        self.kinds.insert(name.to_string(), parse);
    }

    /// The parser of `kind`: an added one, or the `script` kind this crate ships.
    pub fn kind(&self, kind: &str) -> Option<CheckKindParser> {
        self.kinds.get(kind).copied().or_else(|| {
            (kind == crate::script_check::SCRIPT_KIND)
                .then_some(crate::script_check::parse_script as CheckKindParser)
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

    /// Adds the name of a registered landing check; a name held already is not added again.
    pub fn add_check_name(&mut self, name: &str) {
        if !self.has_check(name) {
            self.check_names.push(name.to_string());
        }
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
        if !self.amending.iter().any(|(held, _)| held == name) {
            self.amending.push((name.to_string(), paths));
        }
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

    /// Adds the check `name`, a function over the files of one tree that gives problems.
    pub fn add_tree_check(
        &mut self,
        name: &str,
        run: impl Fn(&TreeFiles, &DefinitionRuleSet) -> Vec<TreeProblem> + Send + Sync + 'static,
    ) {
        self.add_tree_rule(name, move |files, rules| {
            run(files, rules)
                .iter()
                .map(TreeProblem::to_diagnostic)
                .collect()
        });
    }

    /// Adds the check `name`, a function over the files of one tree.
    pub fn add_tree_rule(
        &mut self,
        name: &str,
        run: impl Fn(&TreeFiles, &DefinitionRuleSet) -> Vec<Diagnostic> + Send + Sync + 'static,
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

    /// What every tree check finds in `files`, in the order the checks were added, each finding
    /// under its check's name.
    pub fn tree_diagnostics(&self, files: &TreeFiles) -> Vec<Diagnostic> {
        self.tree_checks
            .iter()
            .flat_map(|check| check.diagnostics(files, self))
            .collect()
    }

    /// [`Self::tree_diagnostics`] as problems.
    pub fn tree_problems(&self, files: &TreeFiles) -> Vec<TreeProblem> {
        self.tree_checks
            .iter()
            .flat_map(|check| check.problems(files, self))
            .collect()
    }

    /// Adds the workflow validation `hook`; a second hook of its name is not added. Whether it
    /// was added.
    pub fn add_hook(&mut self, hook: NamedHook) -> bool {
        add_named(&mut self.hooks, hook)
    }

    /// Adds the workflow validation function `hook`, named by its function's type; adding the
    /// same function twice keeps one.
    pub fn add_fn_hook<F>(&mut self, hook: F) -> bool
    where
        F: Fn(&Definition, &dyn DefinitionSource) -> Vec<bongos_workflow_model::Diagnostic>
            + Send
            + Sync
            + 'static,
    {
        self.add_hook(NamedHook::from_fn(hook))
    }

    /// Removes the workflow validation hook `name`; whether it was in the set.
    pub fn remove_hook(&mut self, name: &str) -> bool {
        let before = self.hooks.len();
        self.hooks.retain(|known| known.name != name);
        self.hooks.len() != before
    }

    /// Removes the hook [`Self::add_fn_hook`] adds for `hook`; whether it was in the set.
    pub fn remove_fn_hook<F>(&mut self, hook: F) -> bool
    where
        F: Fn(&Definition, &dyn DefinitionSource) -> Vec<bongos_workflow_model::Diagnostic>
            + Send
            + Sync
            + 'static,
    {
        self.remove_hook(std::any::type_name_of_val(&hook))
    }

    /// The hook `name`.
    pub fn hook(&self, name: &str) -> Option<&NamedHook> {
        self.hooks.iter().find(|hook| hook.name == name)
    }

    /// The hooks whose names are not in `names`, in the order they were added.
    pub fn hooks_except(&self, names: &[&str]) -> Vec<NamedHook> {
        self.hooks
            .iter()
            .filter(|hook| !names.contains(&hook.name))
            .cloned()
            .collect()
    }

    /// The workflow validation hooks, in the order they were added.
    pub fn hooks(&self) -> &[NamedHook] {
        &self.hooks
    }

    /// The diagnostics every hook reports on `definition`, read through `source` (rooted at the
    /// project's definitions).
    pub fn hook_diagnostics(
        &self,
        definition: &Definition,
        source: &dyn DefinitionSource,
    ) -> Vec<bongos_workflow_model::Diagnostic> {
        run_hooks(&self.hooks, definition, source)
    }

    /// Lets the file `file` (relative to `definitions/`) carry `keys` besides its own.
    pub fn extends(&mut self, file: &str, keys: &[&str]) {
        self.extends.push((
            file.to_string(),
            keys.iter().map(|key| key.to_string()).collect(),
        ));
    }

    /// The keys `file` accepts besides its own, in the order they were declared, each once.
    pub fn accepted_keys(&self, file: &str) -> Vec<String> {
        let mut keys: Vec<String> = Vec::new();
        for (_, declared) in self.extends.iter().filter(|(name, _)| name == file) {
            for key in declared {
                if !keys.contains(key) {
                    keys.push(key.clone());
                }
            }
        }
        keys
    }

    /// Lets a workflow node carry the key `key`, judged by `rule`.
    pub fn node_key(&mut self, key: &str, rule: NodeKeyRule) {
        self.node_keys.push((key.to_string(), rule));
    }

    /// The rule of the node key `key`: the first one declared for it, `None` when no contributor
    /// declared the key.
    pub fn node_key_rule(&self, key: &str) -> Option<NodeKeyRule> {
        self.node_keys
            .iter()
            .find(|(declared, _)| declared == key)
            .map(|(_, rule)| rule.clone())
    }

    /// The node keys with their rules, in the order they were added.
    pub fn node_keys(&self) -> &[(String, NodeKeyRule)] {
        &self.node_keys
    }

    /// What every validator of the folder that holds `path` (relative to `definitions/`) finds
    /// in its `bytes`, each finding under the folder's name; none for a file outside every
    /// folder.
    pub fn folder_file_diagnostics(&self, path: &str, bytes: &[u8]) -> Vec<Diagnostic> {
        let Some((folder, _)) = path.split_once('/') else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(bytes);
        self.folders
            .iter()
            .filter(|(name, _)| name == folder)
            .flat_map(|(name, validator)| {
                let mut found = (validator.validate)(Path::new(path), &text, self);
                for diagnostic in &mut found {
                    if diagnostic.rule.is_empty() {
                        diagnostic.rule = name.clone();
                    }
                }
                found
            })
            .collect()
    }

    /// [`Self::folder_file_diagnostics`] as problems.
    pub fn folder_file_problems(&self, path: &str, bytes: &[u8]) -> Vec<Problem> {
        self.folder_file_diagnostics(path, bytes)
            .iter()
            .map(Diagnostic::to_problem)
            .collect()
    }

    /// Adds every rule of `other` after this set's own (its context is not read): a kind or
    /// workflow resolver of `other` wins, and a hook whose name is here already is not added.
    pub fn add_rules_of(&mut self, other: &DefinitionRuleSet) {
        self.folders.extend(other.folders.iter().cloned());
        self.kinds.extend(
            other
                .kinds
                .iter()
                .map(|(name, parse)| (name.clone(), *parse)),
        );
        for name in &other.check_names {
            self.add_check_name(name);
        }
        for (name, paths) in &other.amending {
            if !self.amending.iter().any(|(held, _)| held == name) {
                self.amending.push((name.clone(), paths.clone()));
            }
        }
        if other.workflows.is_some() {
            self.workflows = other.workflows.clone();
        }
        self.tree_checks.extend(other.tree_checks.iter().cloned());
        for hook in &other.hooks {
            add_named(&mut self.hooks, hook.clone());
        }
        self.extends.extend(other.extends.iter().cloned());
        self.node_keys.extend(other.node_keys.iter().cloned());
    }

    /// What the set holds, as plain values.
    pub fn snapshot(&self) -> RuleSetSnapshot {
        RuleSetSnapshot {
            folders: self
                .folders
                .iter()
                .map(|(name, validator)| (name.clone(), validator.name.to_string()))
                .collect(),
            kinds: self.kind_names().map(str::to_string).collect(),
            checks: self.check_names.clone(),
            amending: self.amending.clone(),
            tree_checks: self
                .tree_checks
                .iter()
                .map(|check| check.name.clone())
                .collect(),
            hooks: self
                .hooks
                .iter()
                .map(|hook| hook.name.to_string())
                .collect(),
            extends: self.extends.clone(),
            node_keys: self.node_keys.iter().map(|(key, _)| key.clone()).collect(),
            has_workflow_resolver: self.has_workflow_resolver(),
        }
    }
}

/// Two sets are equal when they were built with equal contexts and hold the same rules by name
/// ([`DefinitionRuleSet::snapshot`]).
impl PartialEq for DefinitionRuleSet {
    fn eq(&self, other: &Self) -> bool {
        self.context == other.context && self.snapshot() == other.snapshot()
    }
}

impl std::fmt::Debug for DefinitionRuleSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DefinitionRuleSet")
            .field("context", &self.context)
            .field("rules", &self.snapshot())
            .finish()
    }
}

impl From<&CheckRegistry> for DefinitionRuleSet {
    fn from(registry: &CheckRegistry) -> Self {
        Self {
            context: RuleContext::default(),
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
            extends: Vec::new(),
            node_keys: Vec::new(),
        }
    }
}

impl CheckRegistry {
    /// `self` with the folders, kinds and workflow validation hooks of `rules` that it does not
    /// hold added: what contributors installed beside the registration functions.
    pub(crate) fn with_rules_of(mut self, rules: &DefinitionRuleSet) -> Self {
        let held = self.folders.clone();
        for (name, validator) in &rules.folders {
            let known = held
                .iter()
                .any(|(other, held)| other == name && held.name == validator.name);
            if !known {
                self.folders.push((name.clone(), validator.clone()));
            }
        }
        for (name, parse) in &rules.kinds {
            self.kinds.entry(name.clone()).or_insert(*parse);
        }
        for hook in &rules.hooks {
            add_named(&mut self.hooks, hook.clone());
        }
        self
    }

    /// The folder rules this registry holds.
    pub fn definition_rule_set(&self) -> DefinitionRuleSet {
        DefinitionRuleSet::from(self)
    }
}

/// The diagnostics every one of `hooks` reports on `definition`, read through `source`.
pub fn run_hooks(
    hooks: &[NamedHook],
    definition: &Definition,
    source: &dyn DefinitionSource,
) -> Vec<bongos_workflow_model::Diagnostic> {
    hooks
        .iter()
        .flat_map(|hook| hook.run(definition, source))
        .collect()
}
