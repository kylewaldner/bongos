//! The tool-call policy's place in a project's definitions: the `policy` folder (validated on
//! landing), a workflow's `[policy]` table and a node's `policy` key (checked by `workflow:
//! validate`), the effective rules of a node, and the change summary lines of a change to them.
//! The rules themselves and the hook are in [`bongos_unattended_model::policy`], and the
//! effective set of a node in [`bongos_unattended_model::node_policy`], where the runner reads it.

use std::collections::BTreeSet;
use std::path::Path;

use bongos_project_repo::{DefinitionRuleSet, FolderValidator, RuleContext};
use bongos_project_repo_model::{Diagnostic as FolderDiagnostic, Problem};
use bongos_unattended_model::node_policy::read_folder_from;
pub use bongos_unattended_model::node_policy::{NodePolicy, node_policy, read_folder};
use bongos_unattended_model::node_policy::{declared, policy_stem};
use bongos_unattended_model::policy::{
    POLICY_FOLDER, PolicySet, parse_layer, parse_policy_file, summary_line,
};
use bongos_workflow_model::{Definition, DefinitionSource, Diagnostic, Severity};

/// The workflows folder of `definitions/` and the definition file in each workflow's folder.
const WORKFLOWS_DIR: &str = "workflows";
const WORKFLOW_FILE: &str = "workflow.toml";

/// The setting that turns unattended runs, and with them the `policy` folder, on.
const ENABLED_KEY: &str = "unattended_runs.enabled";

/// Adds the `policy` folder and the check of `[policy]` tables to `set` while
/// `unattended_runs.enabled` is on in the context's settings.
pub fn contribute(set: &mut DefinitionRuleSet, context: &RuleContext) {
    if context.settings().bool_at(ENABLED_KEY, false) {
        set.add_folder_validator(
            POLICY_FOLDER,
            FolderValidator::new(
                std::any::type_name_of_val(&validate_folder),
                |path, text, _| folder_diagnostics(path, text),
            ),
        );
        set.add_fn_hook(workflow_diagnostics);
    }
}

/// The problems of one file of the `policy` folder (`path` relative to `definitions/`), as the
/// landing check prints them.
pub fn validate_folder(path: &Path, text: &str) -> Vec<Problem> {
    folder_diagnostics(path, text)
        .iter()
        .map(FolderDiagnostic::to_problem)
        .collect()
}

/// The findings of one file of the `policy` folder: only `policy/<name>.toml` files, each a valid
/// policy file; each parse problem names its line.
pub fn folder_diagnostics(path: &Path, text: &str) -> Vec<FolderDiagnostic> {
    let shown = path.to_string_lossy().replace('\\', "/");
    if policy_stem(path).is_none() {
        return vec![FolderDiagnostic::new(
            shown,
            format!("the `{POLICY_FOLDER}` folder holds only `<name>.toml` files"),
        )];
    }
    match parse_policy_file(text) {
        Ok(_) => Vec::new(),
        Err(problems) => problems
            .into_iter()
            .map(|problem| {
                FolderDiagnostic::new(shown.clone(), problem.message)
                    .at(u32::try_from(problem.line).unwrap_or(u32::MAX))
            })
            .collect(),
    }
}

/// `workflow: validate`'s check of a workflow's `[policy]` table and its nodes' `policy` keys:
/// each must parse, and each file a `use` names must be in the project's `policy` folder.
pub fn workflow_diagnostics(
    definition: &Definition,
    source: &dyn DefinitionSource,
) -> Vec<Diagnostic> {
    let all = declared(definition);
    if all.is_empty() {
        return Vec::new();
    }
    let folder = read_folder_from(source);
    let mut out = Vec::new();
    for found in all {
        let error = |message: String| Diagnostic {
            node: found.node.map(str::to_string),
            line: found.line,
            severity: Severity::Error,
            message,
        };
        match parse_layer(found.value, found.node.is_none()) {
            Err(problems) => out.extend(problems.into_iter().map(error)),
            Ok(layer) => match &folder {
                Err(problem) => out.push(error(problem.clone())),
                Ok(folder) => {
                    if let Err(problem) = folder.used(&layer.uses, "") {
                        out.push(error(problem));
                    }
                }
            },
        }
    }
    out
}

/// Every policy place of the definitions at `definitions`: each `policy/<stem>.toml`, each
/// workflow's `[policy]` and each node's `policy`, by a name the summary shows. A place that
/// does not parse is left out (the landing's validators report it).
fn places(definitions: &Path) -> Vec<(String, PolicySet)> {
    let mut out = Vec::new();
    let folder = read_folder(definitions).unwrap_or_default();
    for (stem, file) in &folder.files {
        out.push((
            format!("{POLICY_FOLDER}/{stem}.toml"),
            PolicySet::from(file.clone()),
        ));
    }
    let Ok(entries) = std::fs::read_dir(definitions.join(WORKFLOWS_DIR)) else {
        return out;
    };
    let mut dirs: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    dirs.sort();
    for dir in dirs {
        let Ok(text) = std::fs::read_to_string(dir.join(WORKFLOW_FILE)) else {
            continue;
        };
        let Ok(definition) = bongos_workflow_model::parse(&text) else {
            continue;
        };
        let name = dir
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        for found in declared(&definition) {
            let Ok(layer) = parse_layer(found.value, found.node.is_none()) else {
                continue;
            };
            let place = match found.node {
                None => format!("{WORKFLOWS_DIR}/{name} [policy]"),
                Some(node) => format!("{WORKFLOWS_DIR}/{name} node {node} policy"),
            };
            // A changed `use` list shows as the rules it brings in or drops.
            let mut rules = folder.used(&layer.uses, "").unwrap_or_default();
            rules.extend(layer.rules);
            out.push((
                place,
                PolicySet {
                    mode: layer.mode,
                    rules,
                },
            ));
        }
    }
    out
}

/// The change summary lines of a change from the definitions at `master` to those at `changed`:
/// one line for each policy place it adds, removes or changes, with what it loosens.
pub fn change_lines(master: &Path, changed: &Path) -> Vec<String> {
    let old = places(master);
    let new = places(changed);
    let names: BTreeSet<&String> = old.iter().chain(&new).map(|(name, _)| name).collect();
    let find = |list: &[(String, PolicySet)], name: &str| {
        list.iter()
            .find(|(place, _)| place == name)
            .map(|(_, set)| set.clone())
            .unwrap_or_default()
    };
    names
        .into_iter()
        .filter_map(|name| summary_line(name, &find(&old, name), &find(&new, name)))
        .collect()
}
