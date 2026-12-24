//! The code repositories and gates a project declares in its `project.toml`: the
//! `[code_repository.<name>]` tables and the `[[gates]]` rules. Both live in the file's `extra`
//! map, so a project with neither reads as empty and nothing else about the file changes. The
//! `[repository]` settings table is another table and reads beside them.

use bongos_work_model::ProjectFile;

use crate::definitions::Problem;
use crate::layout::PROJECT_FILE;

/// The table of declared code repositories.
pub const CODE_REPOSITORY_TABLE: &str = "code_repository";
/// The list of gate rules.
pub const GATES_TABLE: &str = "gates";
/// The merge methods a declared repository may name; the first is the default.
pub const MERGE_METHODS: [&str; 3] = ["squash", "merge", "rebase"];
/// The layers a gate rule may name.
pub const GATE_LAYERS: [&str; 3] = ["shipped", "profile", "project"];

/// One `[code_repository.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredRepository {
    pub name: String,
    pub url: String,
    pub default_branch: Option<String>,
    pub setup_command: Option<String>,
    pub merge_method: String,
    pub merge_is_ship: bool,
    pub deployments: bool,
    pub branch_template: Option<String>,
    pub token: Option<String>,
    pub read_token: Option<String>,
}

/// One `[[gates]]` entry. A field the entry lacks reads as empty (or false); the
/// `declarations-valid` check refuses such an entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateRule {
    pub workflow: String,
    pub layer: String,
    pub hash: String,
    pub node: String,
    pub repository: Option<String>,
    pub ask: bool,
}

fn text(table: &toml::Table, key: &str) -> Option<String> {
    table
        .get(key)
        .and_then(|value| value.as_str())
        .map(str::to_string)
}

fn flag(table: &toml::Table, key: &str, default: bool) -> bool {
    table
        .get(key)
        .and_then(|value| value.as_bool())
        .unwrap_or(default)
}

/// The project's declared code repositories, in name order. Empty when it declares none.
pub fn declared_repositories(project: &ProjectFile) -> Vec<DeclaredRepository> {
    let Some(tables) = project
        .extra
        .get(CODE_REPOSITORY_TABLE)
        .and_then(|value| value.as_table())
    else {
        return Vec::new();
    };
    tables
        .iter()
        .filter_map(|(name, value)| {
            let table = value.as_table()?;
            Some(DeclaredRepository {
                name: name.clone(),
                url: text(table, "url").unwrap_or_default(),
                default_branch: text(table, "default_branch"),
                setup_command: text(table, "setup_command"),
                merge_method: text(table, "merge_method")
                    .unwrap_or_else(|| MERGE_METHODS[0].to_string()),
                merge_is_ship: flag(table, "merge_is_ship", false),
                deployments: flag(table, "deployments", false),
                branch_template: text(table, "branch_template"),
                token: text(table, "token"),
                read_token: text(table, "read_token"),
            })
        })
        .collect()
}

/// The project's gate rules, in file order. Empty when it declares none.
pub fn gate_rules(project: &ProjectFile) -> Vec<GateRule> {
    let Some(entries) = project
        .extra
        .get(GATES_TABLE)
        .and_then(|value| value.as_array())
    else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let table = entry.as_table()?;
            Some(GateRule {
                workflow: text(table, "workflow").unwrap_or_default(),
                layer: text(table, "layer").unwrap_or_default(),
                hash: text(table, "hash").unwrap_or_default(),
                node: text(table, "node").unwrap_or_default(),
                repository: text(table, "repository"),
                ask: flag(table, "ask", false),
            })
        })
        .collect()
}

/// Whether `url` is https, ssh, or scp-like (`git@host:path`).
fn url_is_allowed(url: &str) -> bool {
    if let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("ssh://"))
    {
        return !rest.is_empty() && !rest.contains(char::is_whitespace);
    }
    if url.contains("://") || url.contains(char::is_whitespace) {
        return false;
    }
    // scp-like: [user@]host:path
    match url.split_once(':') {
        Some((host, path)) => {
            let host = host.rsplit('@').next().unwrap_or(host);
            !host.is_empty() && !host.contains('/') && !path.is_empty()
        }
        None => false,
    }
}

/// The problems of the project's `[code_repository.*]` tables and `[[gates]]` rules, one line each
/// naming the entry. A repository without its tokens is not a problem here.
pub fn declaration_problems(project: &ProjectFile) -> Vec<Problem> {
    let mut reasons = Vec::new();
    if let Some(value) = project.extra.get(CODE_REPOSITORY_TABLE) {
        match value.as_table() {
            None => reasons.push(format!("{CODE_REPOSITORY_TABLE} must be a table of tables")),
            Some(tables) => {
                for (name, value) in tables {
                    let at = format!("{CODE_REPOSITORY_TABLE}.{name}");
                    let Some(table) = value.as_table() else {
                        reasons.push(format!("{at} must be a table"));
                        continue;
                    };
                    if !project.repositories.contains(name) {
                        reasons.push(format!("{at} is not in the project's repositories"));
                    }
                    if let Some(method) = table.get("merge_method") {
                        match method.as_str() {
                            Some(method) if MERGE_METHODS.contains(&method) => {}
                            _ => reasons.push(format!(
                                "{at}: merge_method must be squash, merge or rebase"
                            )),
                        }
                    }
                    match table.get("url").and_then(|url| url.as_str()) {
                        Some(url) if url_is_allowed(url) => {}
                        Some(url) => reasons.push(format!(
                            "{at}: url {url} must be https, ssh or scp-like (git@host:path)"
                        )),
                        None => reasons.push(format!("{at}: url is missing")),
                    }
                }
            }
        }
    }
    if let Some(value) = project.extra.get(GATES_TABLE) {
        match value.as_array() {
            None => reasons.push(format!("{GATES_TABLE} must be a list of tables")),
            Some(entries) => {
                for (index, entry) in entries.iter().enumerate() {
                    let at = format!("gates entry {}", index + 1);
                    let Some(table) = entry.as_table() else {
                        reasons.push(format!("{at} must be a table"));
                        continue;
                    };
                    for key in ["workflow", "layer", "node", "hash"] {
                        let present = text(table, key).is_some_and(|word| !word.is_empty());
                        if !present {
                            reasons.push(format!("{at} needs a {key}"));
                        }
                    }
                    if let Some(layer) = text(table, "layer")
                        && !layer.is_empty()
                        && !GATE_LAYERS.contains(&layer.as_str())
                    {
                        reasons.push(format!(
                            "{at}: layer {layer} must be shipped, profile or project"
                        ));
                    }
                    if let Some(node) = text(table, "node")
                        && node.starts_with('@')
                    {
                        reasons.push(format!("{at}: node {node} may not start with @"));
                    }
                    if flag(table, "ask", false) {
                        reasons.push(format!("{at}: ask = true is not allowed"));
                    }
                }
            }
        }
    }
    let mut problems: Vec<Problem> = reasons
        .into_iter()
        .map(|reason| Problem {
            path: PROJECT_FILE.to_string(),
            reason,
        })
        .collect();
    problems.extend(crate::records::records_problems(project));
    problems
}
