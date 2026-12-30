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
/// The list of token grants.
pub const TOKEN_GRANTS_TABLE: &str = "token_grants";
/// The name of the implicit token of a repository that declares only `token`.
const DEFAULT_TOKEN_NAME: &str = "default";
/// The token the shipped ship workflows ask for at their merge node.
const SHIP_TOKEN_NAME: &str = "ship";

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
    /// The tokens of the `tokens` table, in name order; empty when the repository declares only
    /// `token` (see [`Self::tokens`]).
    pub named_tokens: Vec<RepositoryToken>,
}

/// One token of a repository: the name of the secret that holds it and what it may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepositoryToken {
    pub name: String,
    /// The secret's name, never its value.
    pub secret: String,
    pub purpose: String,
    /// Whether it may merge to the default branch.
    pub merges: bool,
    /// Whether it is the repository's default token (the one `token` names).
    pub default: bool,
}

/// One `[[token_grants]]` entry: a workflow version allowed to ask for a merging token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenGrant {
    pub repository: String,
    pub token: String,
    pub workflow: String,
    pub layer: String,
    pub hash: String,
}

impl DeclaredRepository {
    /// The repository's tokens, the default first. A repository with only `token` has one
    /// implicit token named `default`; one with neither has none.
    pub fn tokens(&self) -> Vec<RepositoryToken> {
        if self.named_tokens.is_empty() {
            return self
                .token
                .iter()
                .map(|secret| RepositoryToken {
                    name: DEFAULT_TOKEN_NAME.to_string(),
                    secret: secret.clone(),
                    purpose: "everything this repository needs".to_string(),
                    merges: false,
                    default: true,
                })
                .collect();
        }
        let mut tokens = self.named_tokens.clone();
        tokens.sort_by_key(|token| !token.default);
        tokens
    }

    /// Every declared secret name, the default token's first.
    pub fn token_secrets(&self) -> Vec<String> {
        self.tokens()
            .into_iter()
            .map(|token| token.secret)
            .collect()
    }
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
            let named_tokens = named_tokens(table);
            let default_secret = named_tokens
                .iter()
                .find(|token| token.default)
                .map(|token| token.secret.clone());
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
                token: text(table, "token").or(default_secret),
                read_token: text(table, "read_token"),
                named_tokens,
            })
        })
        .collect()
}

/// The tokens of a repository table's `tokens` table; a malformed entry reads with empty fields
/// and `declaration_problems` refuses it.
fn named_tokens(table: &toml::Table) -> Vec<RepositoryToken> {
    let Some(tokens) = table.get("tokens").and_then(|value| value.as_table()) else {
        return Vec::new();
    };
    tokens
        .iter()
        .filter_map(|(name, value)| {
            let token = value.as_table()?;
            Some(RepositoryToken {
                name: name.clone(),
                secret: text(token, "secret").unwrap_or_default(),
                purpose: text(token, "purpose").unwrap_or_default(),
                merges: flag(token, "merges", false),
                default: flag(token, "default", false),
            })
        })
        .collect()
}

/// The project's token grants, in file order. Empty when it declares none.
pub fn token_grants(project: &ProjectFile) -> Vec<TokenGrant> {
    let Some(entries) = project
        .extra
        .get(TOKEN_GRANTS_TABLE)
        .and_then(|value| value.as_array())
    else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(|entry| {
            let table = entry.as_table()?;
            Some(TokenGrant {
                repository: text(table, "repository").unwrap_or_default(),
                token: text(table, "token").unwrap_or_default(),
                workflow: text(table, "workflow").unwrap_or_default(),
                layer: text(table, "layer").unwrap_or_default(),
                hash: text(table, "hash").unwrap_or_default(),
            })
        })
        .collect()
}

/// Whether `name` matches `[a-z][a-z0-9_-]*`.
fn token_name_is_valid(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The problems of one repository table's `token` and `tokens` keys.
fn token_table_problems(at: &str, table: &toml::Table, reasons: &mut Vec<String>) {
    let Some(tokens) = table.get("tokens") else {
        return;
    };
    if table.contains_key("token") {
        reasons.push(format!("{at}: token and tokens may not both be set"));
    }
    let Some(tokens) = tokens.as_table() else {
        reasons.push(format!("{at}: tokens must be a table of tables"));
        return;
    };
    let mut defaults = 0;
    let mut secrets: Vec<(&str, String)> = Vec::new();
    for (name, value) in tokens {
        let at = format!("{at}.tokens.{name}");
        let Some(token) = value.as_table() else {
            reasons.push(format!("{at} must be a table"));
            continue;
        };
        if !token_name_is_valid(name) {
            reasons.push(format!("{at}: the name must match [a-z][a-z0-9_-]*"));
        }
        for key in ["secret", "purpose"] {
            if text(token, key).is_none_or(|word| word.trim().is_empty()) {
                reasons.push(format!("{at}: {key} is missing or empty"));
            }
        }
        let default = flag(token, "default", false);
        if default {
            defaults += 1;
            if flag(token, "merges", false) {
                reasons.push(format!("{at}: the default token may not merge"));
            }
        }
        if let Some(secret) = text(token, "secret").filter(|secret| !secret.is_empty()) {
            if let Some((other, _)) = secrets.iter().find(|(_, taken)| *taken == secret) {
                reasons.push(format!(
                    "{at}: secret {secret} is already the secret of {other}"
                ));
            }
            secrets.push((name, secret));
        }
    }
    if defaults != 1 {
        reasons.push(format!(
            "{at}.tokens: exactly one token must set default = true, found {defaults}"
        ));
    }
    if let Some(read) = text(table, "read_token")
        && let Some((name, _)) = secrets.iter().find(|(_, secret)| *secret == read)
    {
        reasons.push(format!(
            "{at}: read_token {read} is the secret of token {name}"
        ));
    }
}

/// The problems of the `[[token_grants]]` list.
fn grant_problems(project: &ProjectFile, reasons: &mut Vec<String>) {
    let Some(value) = project.extra.get(TOKEN_GRANTS_TABLE) else {
        return;
    };
    let Some(entries) = value.as_array() else {
        reasons.push(format!("{TOKEN_GRANTS_TABLE} must be a list of tables"));
        return;
    };
    let repositories = declared_repositories(project);
    for (index, entry) in entries.iter().enumerate() {
        let at = format!("token_grants entry {}", index + 1);
        let Some(table) = entry.as_table() else {
            reasons.push(format!("{at} must be a table"));
            continue;
        };
        for key in ["workflow", "layer"] {
            if text(table, key).is_none_or(|word| word.is_empty()) {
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
        let repository = text(table, "repository").unwrap_or_default();
        let token = text(table, "token").unwrap_or_default();
        let Some(declared) = repositories.iter().find(|r| r.name == repository) else {
            reasons.push(format!("{at}: repository {repository} is not declared"));
            continue;
        };
        let Some(found) = declared.tokens().into_iter().find(|t| t.name == token) else {
            reasons.push(format!(
                "{at}: repository {repository} declares no token {token}"
            ));
            continue;
        };
        if found.default {
            reasons.push(format!("{at}: the default token {token} needs no grant"));
        }
        if found.merges && text(table, "hash").is_none_or(|hash| hash.is_empty()) {
            reasons.push(format!(
                "{at}: token {token} merges, so the grant needs a hash"
            ));
        }
    }
}

/// Warnings about the declarations that never refuse: a repository with `tokens` and none named
/// `ship`.
pub fn declaration_warnings(project: &ProjectFile) -> Vec<Problem> {
    declared_repositories(project)
        .into_iter()
        .filter(|repository| {
            !repository.named_tokens.is_empty()
                && !repository
                    .named_tokens
                    .iter()
                    .any(|token| token.name == SHIP_TOKEN_NAME)
        })
        .map(|repository| Problem {
            path: PROJECT_FILE.to_string(),
            reason: format!(
                "{CODE_REPOSITORY_TABLE}.{}: shipped ship PR, babysit PR and ship group ask for token ship at their merge node; declare it or their manual starts are refused",
                repository.name
            ),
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
                    token_table_problems(&at, table, &mut reasons);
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
    grant_problems(project, &mut reasons);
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
