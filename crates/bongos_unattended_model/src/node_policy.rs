//! The effective policy of one node: the project default (`policy/default.toml`), the workflow's
//! `[policy]` table and the node's `policy` key, with the built-in rules. Read by the runner when
//! an agent step starts and by `workflow: validate`; nothing here starts a process.

use std::path::Path;

use bongos_workflow_model::source::utf8;
use bongos_workflow_model::{Definition, DefinitionSource};

use crate::policy::{
    Builtins, LayerDecl, Mode, POLICY_FOLDER, POLICY_KEY, PolicyFolder, Rule, effective,
    parse_layer, parse_policy_file,
};

/// The stem of `path` (relative to `definitions/`) when it is `policy/<stem>.toml`.
pub fn policy_stem(path: &Path) -> Option<String> {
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

/// [`read_folder`] over `source`, rooted at the definitions.
pub fn read_folder_from(source: &dyn DefinitionSource) -> Result<PolicyFolder, String> {
    let mut folder = PolicyFolder::default();
    let Ok(names) = source.list(POLICY_FOLDER) else {
        return Ok(folder);
    };
    for name in names.iter().filter(|name| !name.contains('/')) {
        let relative = Path::new(POLICY_FOLDER).join(name);
        let Some(stem) = policy_stem(&relative) else {
            continue;
        };
        let text = source
            .read(&format!("{POLICY_FOLDER}/{name}"))
            .and_then(utf8)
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
pub struct Declared<'a> {
    pub node: Option<&'a str>,
    pub line: usize,
    pub value: &'a toml::Value,
}

/// Every `[policy]` table and node `policy` key of `definition`.
pub fn declared(definition: &Definition) -> Vec<Declared<'_>> {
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

/// The effective policy of a node.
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
    node_policy_in(&read_folder(definitions)?, definition, node, builtins)
}

/// [`node_policy`] over a policy folder already read (empty for a run with no project).
pub fn node_policy_in(
    folder: &PolicyFolder,
    definition: &Definition,
    node: &str,
    builtins: &Builtins,
) -> Result<NodePolicy, String> {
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
