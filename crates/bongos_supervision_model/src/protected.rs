//! The protected section: files and TOML keys a change may not touch without the owner (the
//! bounds of a workflow, the sandbox, the gates, the supervision files and the healer itself).
//!
//! Keys are compared as parsed values, so reformatting, comments and key order never count. A
//! file that cannot be parsed fails closed: every key rule matching it reports it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;

use toml::Value;

use crate::FileSet;
use crate::glob::{Globs, parse_toml};

/// Where project workflow definitions live.
pub const DEFINITION_GLOBS: [&str; 1] = ["workflows/*/workflow.toml"];
/// The project file.
pub const PROJECT_FILE: &str = "project.toml";
/// The project's own additions to the protected section.
pub const PROJECT_ADDITIONS_FILE: &str = "supervision/protected.toml";
/// The id of the rule that reports a route edit that skips a gate or the merge node.
pub const ROUTE_SKIPS_GATE_OR_MERGE: &str = "route-skips-gate-or-merge";

/// One protected rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtectedRule {
    /// Whole files: any change to a matching path.
    Paths {
        id: String,
        globs: Vec<String>,
        why: String,
    },
    /// TOML keys inside matching files. A key path is dotted, `*` stands for one segment (a
    /// table key or an array index), and a key path naming a table covers everything under it.
    Keys {
        id: String,
        file_globs: Vec<String>,
        key_paths: Vec<String>,
        why: String,
    },
    /// Workflow definitions in which no gate or merge node reached before may stop being
    /// reached from the start node.
    GateReach {
        id: String,
        file_globs: Vec<String>,
        why: String,
    },
}

impl ProtectedRule {
    pub fn id(&self) -> &str {
        match self {
            Self::Paths { id, .. } | Self::Keys { id, .. } | Self::GateReach { id, .. } => id,
        }
    }

    pub fn why(&self) -> &str {
        match self {
            Self::Paths { why, .. } | Self::Keys { why, .. } | Self::GateReach { why, .. } => why,
        }
    }

    fn file_globs(&self) -> &[String] {
        match self {
            Self::Paths { globs, .. } => globs,
            Self::Keys { file_globs, .. } | Self::GateReach { file_globs, .. } => file_globs,
        }
    }
}

/// Every protected rule, the built-in ones first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedSection {
    pub rules: Vec<ProtectedRule>,
}

/// One protected change.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Violation {
    /// The id of the rule.
    pub rule: String,
    /// The file.
    pub path: String,
    /// The concrete dotted key that differs; `None` for a whole file or a file that could not
    /// be parsed.
    pub key: Option<String>,
    pub why: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtectedError {
    /// The additions file is not valid TOML or not of the expected shape.
    Parse(String),
    /// A rule that cannot be added, by id.
    Rule { id: String, reason: String },
}

impl fmt::Display for ProtectedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(reason) => write!(f, "{PROJECT_ADDITIONS_FILE}: {reason}"),
            Self::Rule { id, reason } => {
                write!(f, "{PROJECT_ADDITIONS_FILE}: rule \"{id}\": {reason}")
            }
        }
    }
}

impl std::error::Error for ProtectedError {}

impl ProtectedSection {
    /// The built-in section with the project's additions. With no additions file it is
    /// [`baked_in`] alone.
    pub fn new(project_additions: Option<&str>) -> Result<Self, ProtectedError> {
        match project_additions {
            Some(text) => baked_in().with_project(parse_project_additions(text)?),
            None => Ok(baked_in()),
        }
    }

    /// Adds the project's rules. A rule can only add: an id already in the section, a repeated
    /// id, an empty id, list or why, or an invalid glob is an error naming the id.
    pub fn with_project(mut self, additions: Vec<ProtectedRule>) -> Result<Self, ProtectedError> {
        let mut ids: BTreeSet<String> = self.rules.iter().map(|rule| rule.id().into()).collect();
        for rule in &additions {
            check_rule(rule)?;
            if !ids.insert(rule.id().to_string()) {
                return Err(ProtectedError::Rule {
                    id: rule.id().into(),
                    reason: "the id is already protected; a project rule can only add".into(),
                });
            }
        }
        self.rules.extend(additions);
        Ok(self)
    }
}

fn check_rule(rule: &ProtectedRule) -> Result<(), ProtectedError> {
    let fail = |reason: String| ProtectedError::Rule {
        id: rule.id().into(),
        reason,
    };
    if rule.id().trim().is_empty() {
        return Err(fail("the id is empty".into()));
    }
    if rule.why().trim().is_empty() {
        return Err(fail("`why` is empty".into()));
    }
    if rule.file_globs().is_empty() {
        return Err(fail("it names no globs".into()));
    }
    Globs::new(rule.file_globs())
        .map_err(|(glob, error)| fail(format!("glob {glob:?}: {error}")))?;
    if let ProtectedRule::Keys { key_paths, .. } = rule {
        if key_paths.is_empty() {
            return Err(fail("it names no key paths".into()));
        }
        if let Some(bad) = key_paths
            .iter()
            .find(|path| path.split('.').any(|segment| segment.trim().is_empty()))
        {
            return Err(fail(format!("key path {bad:?} has an empty segment")));
        }
    }
    Ok(())
}

/// Parses `supervision/protected.toml`: `[[paths]]` tables with `id`, `globs`, `why` and
/// `[[keys]]` tables with `id`, `file_globs`, `key_paths`, `why`.
pub fn parse_project_additions(text: &str) -> Result<Vec<ProtectedRule>, ProtectedError> {
    let document = parse_toml(text).map_err(ProtectedError::Parse)?;
    let Value::Table(root) = document else {
        return Err(ProtectedError::Parse("not a table".into()));
    };
    let mut rules = Vec::new();
    for (key, value) in &root {
        let kind = key.as_str();
        if kind != "paths" && kind != "keys" {
            return Err(ProtectedError::Parse(format!("unknown key `{kind}`")));
        }
        let Value::Array(entries) = value else {
            return Err(ProtectedError::Parse(format!(
                "`{kind}` is not an array of tables"
            )));
        };
        for entry in entries {
            let Value::Table(entry) = entry else {
                return Err(ProtectedError::Parse(format!(
                    "`{kind}` is not an array of tables"
                )));
            };
            let allowed: &[&str] = if kind == "paths" {
                &["id", "globs", "why"]
            } else {
                &["id", "file_globs", "key_paths", "why"]
            };
            if let Some(unknown) = entry.keys().find(|key| !allowed.contains(&key.as_str())) {
                return Err(ProtectedError::Parse(format!(
                    "unknown key `{unknown}` in `{kind}`"
                )));
            }
            let id = string(entry, "id", kind)?;
            let why = string(entry, "why", kind)?;
            let rule = if kind == "paths" {
                ProtectedRule::Paths {
                    globs: strings(entry, "globs", &id)?,
                    id,
                    why,
                }
            } else {
                ProtectedRule::Keys {
                    file_globs: strings(entry, "file_globs", &id)?,
                    key_paths: strings(entry, "key_paths", &id)?,
                    id,
                    why,
                }
            };
            rules.push(rule);
        }
    }
    Ok(rules)
}

fn string(entry: &toml::Table, key: &str, kind: &str) -> Result<String, ProtectedError> {
    match entry.get(key) {
        Some(Value::String(text)) => Ok(text.clone()),
        _ => Err(ProtectedError::Parse(format!(
            "every `{kind}` entry needs a string `{key}`"
        ))),
    }
}

fn strings(entry: &toml::Table, key: &str, id: &str) -> Result<Vec<String>, ProtectedError> {
    let fail = || ProtectedError::Rule {
        id: id.into(),
        reason: format!("`{key}` must be an array of strings"),
    };
    let Some(Value::Array(items)) = entry.get(key) else {
        return Err(fail());
    };
    items
        .iter()
        .map(|item| item.as_str().map(str::to_string).ok_or_else(fail))
        .collect()
}

fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn keys(id: &str, file_globs: &[&str], key_paths: &[&str], why: &str) -> ProtectedRule {
    ProtectedRule::Keys {
        id: id.into(),
        file_globs: owned(file_globs),
        key_paths: owned(key_paths),
        why: why.into(),
    }
}

fn paths(id: &str, globs: &[&str], why: &str) -> ProtectedRule {
    ProtectedRule::Paths {
        id: id.into(),
        globs: owned(globs),
        why: why.into(),
    }
}

/// The built-in protected section.
pub fn baked_in() -> ProtectedSection {
    let definitions = &DEFINITION_GLOBS[..];
    ProtectedSection {
        rules: vec![
            keys(
                "workflow-keys",
                definitions,
                &[
                    "nodes.*.gate",
                    "nodes.*.max_turns",
                    "nodes.*.max_cost_usd",
                    "nodes.*.max_minutes",
                    "nodes.*.retries",
                    "nodes.*.permission_mode",
                    "nodes.*.allowed_tools",
                    "nodes.*.permissions",
                    "nodes.*.use",
                    "nodes.*.polls",
                    "nodes.*.join",
                    "nodes.*.tier",
                    "nodes.*.routes.*.max_passes",
                    "nodes.*.routes.*.fan_out.width",
                    "nodes.*.routes.*.fan_out.min_width",
                    "nodes.*.routes.*.fan_out.max_width",
                    "nodes.*.routes.*.fan_out.beside",
                    "instances",
                    "dispatcher",
                ],
                "the bounds, gates and permissions of a workflow's nodes",
            ),
            keys(
                "workflow-defaults",
                definitions,
                &["defaults"],
                "the default bounds of a workflow's nodes",
            ),
            keys(
                "verify-judge-failure-reasons",
                definitions,
                &["verify", "judge", "failure_reasons"],
                "how a workflow's results are verified, judged and failed",
            ),
            keys(
                "workflow-heal",
                definitions,
                &["heal"],
                "the healing bounds a workflow declares",
            ),
            keys(
                "graph-edits",
                definitions,
                &["graph_edits"],
                "where a workflow may edit the task graph",
            ),
            keys(
                "sandbox-env",
                definitions,
                &["nodes.*.with.env"],
                "the variables a wait receives",
            ),
            ProtectedRule::GateReach {
                id: ROUTE_SKIPS_GATE_OR_MERGE.into(),
                file_globs: owned(definitions),
                why: "a route edit may not skip a gate or the merge node".into(),
            },
            keys(
                "sandbox",
                &[PROJECT_FILE],
                &["runs.unsandboxed"],
                "the workflow sandbox refusal",
            ),
            keys(
                "project-tables",
                &[PROJECT_FILE],
                &[
                    "heal",
                    "watch",
                    "roll",
                    "runs",
                    "unattended",
                    "approval",
                    "landing.checks",
                ],
                "the project's supervision, approval and landing settings",
            ),
            keys(
                "project-routing",
                &[PROJECT_FILE],
                &["routing.ceiling", "routing.escalate"],
                "the project's model ceiling and escalation",
            ),
            keys(
                "routing-table",
                &["routing/**/*.toml"],
                &["ceiling", "escalate"],
                "the routing table's model ceiling and escalation",
            ),
            paths("policy-files", &["policy/**"], "the project's policies"),
            paths(
                "supervision-files",
                &["supervision/**"],
                "the supervision files, which decide what is protected and what is compatible",
            ),
            paths("healer", &["workflows/heal/**"], "the healer itself"),
        ],
    }
}

/// Every protected change from `master` to `change`, ordered by path, rule and key, without
/// repeats. A path present in one tree only counts as changed.
pub fn violations(
    master: &FileSet,
    change: &FileSet,
    section: &ProtectedSection,
) -> Vec<Violation> {
    let globs: Vec<Globs> = section
        .rules
        .iter()
        .map(|rule| Globs::lossy(rule.file_globs()))
        .collect();
    let all: BTreeSet<&str> = master.paths().chain(change.paths()).collect();
    let mut found: Vec<(String, usize, Option<String>, Violation)> = Vec::new();
    for path in all {
        let before = master.get(path);
        let after = change.get(path);
        if before == after {
            continue;
        }
        for (index, (rule, globs)) in section.rules.iter().zip(&globs).enumerate() {
            if !globs.is_match(path) {
                continue;
            }
            let mut report = |key: Option<String>, why: String| {
                found.push((
                    path.to_string(),
                    index,
                    key.clone(),
                    Violation {
                        rule: rule.id().into(),
                        path: path.into(),
                        key,
                        why,
                    },
                ));
            };
            match rule {
                ProtectedRule::Paths { why, .. } => report(None, why.clone()),
                ProtectedRule::Keys { key_paths, why, .. } => {
                    let parsed = (parse_side(before), parse_side(after));
                    let (Ok(old), Ok(new)) = parsed else {
                        report(
                            None,
                            format!(
                                "the file could not be parsed, so its protected keys cannot be \
                                 checked ({why})"
                            ),
                        );
                        continue;
                    };
                    let mut keys = BTreeSet::new();
                    for key_path in key_paths {
                        let pattern: Vec<&str> = key_path.split('.').collect();
                        differing(
                            &pattern,
                            String::new(),
                            old.as_ref(),
                            new.as_ref(),
                            &mut keys,
                        );
                    }
                    for key in keys {
                        report(Some(key), why.clone());
                    }
                }
                ProtectedRule::GateReach { why, .. } => {
                    match unreached(before.unwrap_or(""), after.unwrap_or("")) {
                        None => report(
                            None,
                            format!(
                                "the file could not be parsed, so its gates cannot be checked \
                                 ({why})"
                            ),
                        ),
                        Some(lost) if !lost.is_empty() => report(
                            None,
                            format!("{why}: no longer reached: {}", lost.join(", ")),
                        ),
                        Some(_) => {}
                    }
                    let skipped = newly_bypassed(before.unwrap_or(""), after.unwrap_or(""));
                    if !skipped.is_empty() {
                        report(
                            None,
                            format!(
                                "{why}: now bypassed by a route to an end: {}",
                                skipped.join(", ")
                            ),
                        );
                    }
                }
            }
        }
    }
    found.sort_by(|a, b| (&a.0, a.1, &a.2).cmp(&(&b.0, b.1, &b.2)));
    found.dedup_by(|a, b| a.3.rule == b.3.rule && a.0 == b.0 && a.2 == b.2);
    found.into_iter().map(|entry| entry.3).collect()
}

/// A missing file is `Ok(None)`; a file that does not parse is an error.
fn parse_side(text: Option<&str>) -> Result<Option<Value>, String> {
    text.map(parse_toml).transpose()
}

fn child<'a>(value: Option<&'a Value>, segment: &str) -> Option<&'a Value> {
    match value? {
        Value::Table(table) => table.get(segment),
        Value::Array(items) => segment.parse::<usize>().ok().and_then(|at| items.get(at)),
        _ => None,
    }
}

fn children(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Table(table)) => table.keys().cloned().collect(),
        Some(Value::Array(items)) => (0..items.len()).map(|at| at.to_string()).collect(),
        _ => Vec::new(),
    }
}

fn is_container(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Table(_) | Value::Array(_)))
}

/// Adds to `out` every concrete key matching `pattern` whose value differs between `old` and
/// `new`, appears or disappears.
fn differing(
    pattern: &[&str],
    prefix: String,
    old: Option<&Value>,
    new: Option<&Value>,
    out: &mut BTreeSet<String>,
) {
    if old == new {
        return;
    }
    let Some((segment, rest)) = pattern.split_first() else {
        out.insert(prefix);
        return;
    };
    if !is_container(old) && !is_container(new) {
        return;
    }
    let join = |name: &str| {
        if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}.{name}")
        }
    };
    if *segment == "*" {
        let names: BTreeSet<String> = children(old).into_iter().chain(children(new)).collect();
        for name in names {
            differing(rest, join(&name), child(old, &name), child(new, &name), out);
        }
    } else {
        differing(
            rest,
            join(segment),
            child(old, segment),
            child(new, segment),
            out,
        );
    }
}

/// Whether a route edit from `old` to `new` leaves a gate or the merge node, reached from the
/// start node in `old`, no longer reached (or no longer a gate or the merge node, or deleted).
/// It also reports a route edit after which some path from the start node to a success end avoids
/// a gate or the merge node that the paths of `old` all went through. A path that already avoided
/// the node in `old` is not newly reported, and an end that is not a success end never counts.
/// Adding routes or nodes that keep every success path through them is not a skip. Fails closed:
/// `true` when `new` does not parse; when `old` does not parse there is nothing known to protect,
/// so `false`.
pub fn skips_gate_or_merge(old: &str, new: &str) -> bool {
    let Some(lost) = unreached(old, new) else {
        return true;
    };
    !lost.is_empty() || bypasses(old, new)
}

/// Whether `new` has a start-to-success-end path that avoids a gate or merge node which `old` had
/// no such path around.
fn bypasses(old: &str, new: &str) -> bool {
    !newly_bypassed(old, new).is_empty()
}

/// The gate and merge nodes that some success path of `new` avoids and no success path of `old`
/// did, sorted. Empty when either side does not parse.
fn newly_bypassed(old: &str, new: &str) -> Vec<String> {
    let (Ok(old), Ok(new)) = (parse_toml(old), parse_toml(new)) else {
        return Vec::new();
    };
    let already = Graph::of(&old).bypassed();
    Graph::of(&new)
        .bypassed()
        .into_iter()
        .filter(|name| !already.contains(name))
        .collect()
}

/// The gate and merge nodes `new` loses, sorted; `None` when `new` does not parse.
fn unreached(old: &str, new: &str) -> Option<Vec<String>> {
    let new = Graph::of(&parse_toml(new).ok()?);
    let Ok(old) = parse_toml(old) else {
        return Some(Vec::new());
    };
    let old = Graph::of(&old);
    let reached_new = new.reached();
    let lost = old
        .reached()
        .into_iter()
        .filter_map(|name| {
            let role = old.nodes.get(&name)?.role();
            if role == (false, false) {
                return None;
            }
            let kept = new.nodes.get(&name).is_some_and(|node| {
                let (gate, merge) = node.role();
                (gate || !role.0) && (merge || !role.1) && reached_new.contains(&name)
            });
            (!kept).then_some(name)
        })
        .collect();
    Some(lost)
}

struct GraphNode {
    gate: bool,
    merge: bool,
    targets: Vec<String>,
}

impl GraphNode {
    fn role(&self) -> (bool, bool) {
        (self.gate, self.merge)
    }
}

struct Graph {
    start: Option<String>,
    nodes: BTreeMap<String, GraphNode>,
    success_ends: BTreeSet<String>,
}

impl Graph {
    fn of(document: &Value) -> Self {
        let start = document
            .get("start")
            .and_then(Value::as_str)
            .map(str::to_string);
        let mut nodes = BTreeMap::new();
        if let Some(Value::Table(table)) = document.get("nodes") {
            for (name, node) in table {
                let gate = node.get("gate").is_some();
                let merge = node.get("use").and_then(Value::as_str) == Some("merge");
                let mut targets = Vec::new();
                match node.get("routes") {
                    Some(Value::Array(routes)) => {
                        for route in routes {
                            route_targets(route, &mut targets);
                        }
                    }
                    Some(route @ Value::Table(_)) => route_targets(route, &mut targets),
                    _ => {}
                }
                nodes.insert(
                    name.clone(),
                    GraphNode {
                        gate,
                        merge,
                        targets,
                    },
                );
            }
        }
        let mut success_ends = BTreeSet::new();
        if let Some(Value::Table(table)) = document.get("ends") {
            for (name, end) in table {
                if end.get("kind").and_then(Value::as_str) == Some("success") {
                    success_ends.insert(name.clone());
                }
            }
        }
        Self {
            start,
            nodes,
            success_ends,
        }
    }

    /// The reached gate and merge nodes that some start-to-success-end path avoids.
    fn bypassed(&self) -> BTreeSet<String> {
        self.reached()
            .into_iter()
            .filter(|name| {
                self.nodes
                    .get(name)
                    .is_some_and(|node| node.role() != (false, false))
            })
            .filter(|name| self.success_without(name))
            .collect()
    }

    /// Whether a success end is reached from the start node without passing through `avoid`.
    fn success_without(&self, avoid: &str) -> bool {
        let mut seen = BTreeSet::new();
        let mut queue: VecDeque<&str> = self.start.iter().map(String::as_str).collect();
        while let Some(name) = queue.pop_front() {
            if name == avoid {
                continue;
            }
            if self.success_ends.contains(name) {
                return true;
            }
            let Some(node) = self.nodes.get(name) else {
                continue;
            };
            if seen.insert(name) {
                queue.extend(node.targets.iter().map(String::as_str));
            }
        }
        false
    }

    /// The nodes reached from the start node.
    fn reached(&self) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut queue: VecDeque<String> = self.start.iter().cloned().collect();
        while let Some(name) = queue.pop_front() {
            let Some(node) = self.nodes.get(&name) else {
                continue;
            };
            if !seen.insert(name) {
                continue;
            }
            queue.extend(node.targets.iter().cloned());
        }
        seen
    }
}

fn route_targets(route: &Value, targets: &mut Vec<String>) {
    names(route.get("to"), targets);
    names(route.get("on_bound"), targets);
    if let Some(fan_out) = route.get("fan_out") {
        names(fan_out.get("to"), targets);
    }
}

fn names(value: Option<&Value>, targets: &mut Vec<String>) {
    match value {
        Some(Value::String(name)) => targets.push(name.clone()),
        Some(Value::Array(items)) => {
            targets.extend(items.iter().filter_map(Value::as_str).map(str::to_string))
        }
        _ => {}
    }
}
