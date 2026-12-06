//! The tool-call policy's place in a project's definitions: the `policy` folder (validated on
//! landing), a workflow's `[policy]` table and a node's `policy` key (checked by `workflow:
//! validate`), the effective rules of a node, and the change summary lines of a change to them.
//! The rules themselves and the hook are in [`bongos_unattended_model::policy`].

use std::collections::BTreeSet;
use std::path::Path;

use bongos_project_repo::DefinitionFolders;
use bongos_project_repo_model::Problem;
use bongos_unattended_model::policy::{
    Builtins, LayerDecl, Mode, POLICY_FOLDER, POLICY_KEY, PolicyFolder, PolicySet, Rule, effective,
    parse_layer, parse_policy_file, summary_line,
};
use bongos_workflow::ValidationHooks;
use bongos_workflow_model::{Definition, Diagnostic, Severity};
use gpui::App;

/// The workflows folder of `definitions/` and the definition file in each workflow's folder.
const WORKFLOWS_DIR: &str = "workflows";
const WORKFLOW_FILE: &str = "workflow.toml";

/// Registers the `policy` definition folder and the check of `[policy]` tables in workflow
/// validation.
pub fn register(cx: &mut App) {
    DefinitionFolders::register(POLICY_FOLDER, validate_folder, cx);
    ValidationHooks::register(workflow_diagnostics);
}

/// The stem of `path` (relative to `definitions/`) when it is `policy/<stem>.toml`.
fn policy_stem(path: &Path) -> Option<String> {
    let mut parts = path.components();
    let folder = parts.next()?;
    let file = parts.next()?;
    if folder.as_os_str() != POLICY_FOLDER || parts.next().is_some() {
        return None;
    }
    let name = file.as_os_str().to_str()?;
    name.strip_suffix(".toml")
        .filter(|stem| !stem.is_empty())
        .map(str::to_string)
}

/// The problems of one file of the `policy` folder (`path` relative to `definitions/`): only
/// `policy/<name>.toml` files, each a valid policy file; each problem names its line.
pub fn validate_folder(path: &Path, text: &str) -> Vec<Problem> {
    let shown = path.to_string_lossy().replace('\\', "/");
    if policy_stem(path).is_none() {
        return vec![Problem {
            path: shown,
            reason: format!("the `{POLICY_FOLDER}` folder holds only `<name>.toml` files"),
        }];
    }
    match parse_policy_file(text) {
        Ok(_) => Vec::new(),
        Err(problems) => problems
            .into_iter()
            .map(|problem| Problem {
                path: shown.clone(),
                reason: format!("line {}: {}", problem.line, problem.message),
            })
            .collect(),
    }
}

/// The policy files of the definitions at `definitions`, by stem. A file that does not parse is
/// an error naming it, so no rule is silently left out.
pub fn read_folder(definitions: &Path) -> Result<PolicyFolder, String> {
    let mut folder = PolicyFolder::default();
    let dir = definitions.join(POLICY_FOLDER);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Ok(folder);
    };
    for entry in entries.flatten() {
        let relative = Path::new(POLICY_FOLDER).join(entry.file_name());
        let Some(stem) = policy_stem(&relative) else {
            continue;
        };
        let text = std::fs::read_to_string(entry.path())
            .map_err(|error| format!("{}: {error}", relative.display()))?;
        let file = parse_policy_file(&text).map_err(|problems| {
            let first = problems.first();
            format!(
                "{}: line {}: {}",
                relative.display(),
                first.map_or(1, |problem| problem.line),
                first.map_or("", |problem| problem.message.as_str())
            )
        })?;
        folder.files.insert(stem, file);
    }
    Ok(folder)
}

/// A workflow's `[policy]` table (`node` `None`) or a node's `policy` key, with its line.
struct Declared<'a> {
    node: Option<&'a str>,
    line: usize,
    value: &'a toml::Value,
}

fn declared(definition: &Definition) -> Vec<Declared<'_>> {
    definition
        .unknown_keys
        .iter()
        .filter(|key| key.key == POLICY_KEY)
        .map(|key| Declared {
            node: key.node.as_deref(),
            line: key.line,
            value: &key.value,
        })
        .collect()
}

/// `workflow: validate`'s check of a workflow's `[policy]` table and its nodes' `policy` keys:
/// each must parse, and each file a `use` names must be in the project's `policy` folder.
pub fn workflow_diagnostics(definition: &Definition, dir: &Path) -> Vec<Diagnostic> {
    let all = declared(definition);
    if all.is_empty() {
        return Vec::new();
    }
    let folder = dir
        .parent()
        .and_then(Path::parent)
        .map(read_folder)
        .unwrap_or_else(|| Ok(PolicyFolder::default()));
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

/// The effective policy of `node` of `definition`, with the project's definitions at
/// `definitions`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodePolicy {
    pub rules: Vec<Rule>,
    /// The mode the project default and the workflow state; [`Mode::layered`] adds the app's.
    pub project_mode: Option<Mode>,
    pub workflow_mode: Option<Mode>,
}

impl NodePolicy {
    pub fn mode(&self, app: Option<Mode>) -> Mode {
        Mode::layered(app, self.project_mode, self.workflow_mode)
    }
}

fn layer(definition: &Definition, node: Option<&str>) -> Result<LayerDecl, String> {
    match declared(definition)
        .into_iter()
        .find(|found| found.node == node)
    {
        None => Ok(LayerDecl::default()),
        Some(found) => parse_layer(found.value, node.is_none())
            .map_err(|problems| format!("line {}: {}", found.line, problems.join("; "))),
    }
}

/// The union of the project default, the workflow's `[policy]` and the node's `policy`, with
/// the built-in rules ([`effective`]). A declaration that does not parse or a `use` that names
/// no file is an error: a step never runs under fewer rules than declared.
pub fn node_policy(
    definitions: &Path,
    definition: &Definition,
    node: &str,
    builtins: &Builtins,
) -> Result<NodePolicy, String> {
    let folder = read_folder(definitions)?;
    let project = folder.default_file();
    let project_rules: Vec<Rule> = project
        .rules
        .iter()
        .cloned()
        .map(|mut rule| {
            rule.source = format!("project {POLICY_FOLDER}/default.toml");
            rule
        })
        .collect();
    let workflow = layer(definition, None)?;
    let mut workflow_rules = folder.used(&workflow.uses, "workflow")?;
    workflow_rules.extend(workflow.rules);
    let node_layer = layer(definition, Some(node))?;
    let mut node_rules = folder.used(&node_layer.uses, "node")?;
    node_rules.extend(node_layer.rules);
    Ok(NodePolicy {
        rules: effective(&project_rules, &workflow_rules, &node_rules, builtins),
        project_mode: project.mode,
        workflow_mode: workflow.mode,
    })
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
