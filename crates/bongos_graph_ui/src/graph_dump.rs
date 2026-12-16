//! `graph: dump`, a debugging action: writes `graph.txt` in the logs folder (overwritten each time)
//! for the focused project, with five sections in order: `Declarations` (each workflow
//! definition of the three layers with a `[graph_edits]` table), `Stamp` (the one master records
//! and whether the verified commit still matches it), `Last rebalancer proposal`, `Submitted`
//! (every `graph/submitted` row) and `Rebalance rows` (every `graph/rebalance` row).
//!
//! It writes nothing else: no prompt, script or definition file content, no environment and no
//! setting values. Every line passes the project's secret patterns ([`Secrets`]) before it is
//! written. The text is made by [`render`], a pure function over [`DumpData`]; [`gather`] reads
//! the data and [`dump_action`] is the thin wrapper. The action is unbound and hidden from the
//! command palette while `graph_edits.enabled` is false.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use bongos_lanes::LANES_FILE;
use bongos_lanes_model::{StampFile, from_work_tree, parse as parse_lanes, stamp};
use bongos_project_repo::{ProjectRepo, Secrets};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_workflow::WorkflowEngine;
use bongos_workflow::definitions::project_layer_in;
use bongos_workflow_model::layers::{self, DEFINITION_FILE};
use bongos_workflow_model::{Layer, LayerDirs, parse};
use gpui::{Context, Window, actions};

use bongos_graph::edits::{GRAPH_NAMESPACE, app_projects};
use bongos_graph::rebalance_check::{recorded_stamp, tree_at};

actions!(
    graph,
    [
        /// Writes the graph edits state of the focused project to a file in the logs folder, for
        /// debugging.
        Dump,
    ]
);

/// The file the dump is written to, in the logs folder.
pub const DUMP_FILE: &str = "graph.txt";

/// The section titles, in the order they are written.
pub const SECTIONS: [&str; 5] = [
    "Declarations",
    "Stamp",
    "Last rebalancer proposal",
    "Submitted",
    "Rebalance rows",
];

/// One workflow definition with a `[graph_edits]` table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclarationRow {
    pub name: String,
    pub layer: String,
    pub scope: String,
    pub projects: Vec<String>,
    pub land_at: String,
    pub digest: String,
}

/// What is known of the stamp.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StampData {
    /// The stamp could not be read, and why.
    Unavailable(String),
    Read {
        /// The digest in master's `lanes/stamp.toml`; `None` when it has none.
        recorded: Option<String>,
        /// The digest of the verified commit's structure; `None` without a lane table.
        current: Option<String>,
        /// The lines of `stamp::diff` when the two differ.
        diff: Vec<String>,
    },
}

/// A `graph/rebalance/<digest>` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebalanceRow {
    pub digest: String,
    pub agent: Option<bool>,
    /// When the row was written (RFC 3339); older rows have none.
    pub at: Option<String>,
    pub report: String,
}

/// A `graph/submitted/<change id>` row: its fields, as `name = value` text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubmittedRow {
    pub change_id: String,
    pub fields: Vec<(String, String)>,
}

/// Everything the dump says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DumpData {
    pub project: String,
    pub declarations: Vec<DeclarationRow>,
    pub stamp: StampData,
    pub rebalance: Vec<RebalanceRow>,
    pub submitted: Vec<SubmittedRow>,
}

impl RebalanceRow {
    fn from_value(key: &str, value: &toml::Value) -> Self {
        let text = |name: &str| value.get(name).and_then(toml::Value::as_str);
        Self {
            digest: text("digest")
                .map(str::to_string)
                .unwrap_or_else(|| key.trim_start_matches("rebalance/").to_string()),
            agent: value.get("agent").and_then(toml::Value::as_bool),
            at: text("at").map(str::to_string),
            report: text("report").unwrap_or_default().to_string(),
        }
    }
}

impl SubmittedRow {
    fn from_value(key: &str, value: &toml::Value) -> Self {
        let fields = value
            .as_table()
            .map(|table| {
                table
                    .iter()
                    .map(|(name, value)| (name.clone(), plain(value)))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            change_id: key.trim_start_matches("submitted/").to_string(),
            fields,
        }
    }
}

/// A value as one line of text.
fn plain(value: &toml::Value) -> String {
    match value {
        toml::Value::String(text) => text.clone(),
        toml::Value::Array(items) => {
            let items: Vec<String> = items.iter().map(plain).collect();
            format!("[{}]", items.join(", "))
        }
        other => other.to_string(),
    }
}

/// The newest rebalance row: the latest `at`, a row with none before any with one, ties by
/// digest.
fn newest(rows: &[RebalanceRow]) -> Option<&RebalanceRow> {
    rows.iter()
        .max_by(|a, b| (&a.at, &a.digest).cmp(&(&b.at, &b.digest)))
}

/// The text of `graph.txt`: pure, and each line passed through `secrets`.
pub fn render(data: &DumpData, secrets: &Secrets) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("graph dump of project {}", data.project));

    lines.push(String::new());
    lines.push(format!("{}:", SECTIONS[0]));
    if data.declarations.is_empty() {
        lines.push("  none".to_string());
    }
    for decl in &data.declarations {
        let projects = if decl.projects.is_empty() {
            "-".to_string()
        } else {
            decl.projects.join(", ")
        };
        lines.push(format!(
            "  {} (layer {}): scope {}, projects {}, land_at {}, digest {}",
            decl.name, decl.layer, decl.scope, projects, decl.land_at, decl.digest
        ));
    }

    lines.push(String::new());
    lines.push(format!("{}:", SECTIONS[1]));
    match &data.stamp {
        StampData::Unavailable(why) => lines.push(format!("  unavailable: {why}")),
        StampData::Read {
            recorded,
            current,
            diff,
        } => {
            lines.push(format!(
                "  recorded digest: {}",
                recorded.as_deref().unwrap_or("none")
            ));
            lines.push(format!(
                "  verified commit digest: {}",
                current.as_deref().unwrap_or("none (no lane table)")
            ));
            match (recorded, current) {
                (Some(recorded), Some(current)) => {
                    lines.push(format!("  matches: {}", recorded == current));
                }
                _ => lines.push("  matches: no".to_string()),
            }
            lines.extend(diff.iter().map(|line| format!("  {line}")));
        }
    }

    lines.push(String::new());
    lines.push(format!("{}:", SECTIONS[2]));
    match newest(&data.rebalance) {
        None => lines.push("  none".to_string()),
        Some(row) => {
            lines.push(format!("  digest: {}", row.digest));
            lines.push(format!("  agent: {}", flag(row.agent)));
            lines.push(format!(
                "  time: {}",
                row.at.as_deref().unwrap_or("unknown")
            ));
            let sections = report_sections(&row.report);
            for title in ["Edges", "Tags", "Sizes", "Splits"] {
                let count = sections
                    .iter()
                    .find(|(name, _)| name == title)
                    .map_or(0, |(_, items)| items.len());
                lines.push(format!("  {title} changed: {count}"));
            }
            for (title, items) in &sections {
                lines.push(format!("  {title}:"));
                lines.extend(items.iter().map(|item| format!("    {item}")));
            }
        }
    }

    lines.push(String::new());
    lines.push(format!("{}:", SECTIONS[3]));
    if data.submitted.is_empty() {
        lines.push("  none".to_string());
    }
    for row in &data.submitted {
        let fields: Vec<String> = row
            .fields
            .iter()
            .map(|(name, value)| format!("{name} = {value}"))
            .collect();
        lines.push(format!("  {}: {}", row.change_id, fields.join(", ")));
    }

    lines.push(String::new());
    lines.push(format!("{}:", SECTIONS[4]));
    if data.rebalance.is_empty() {
        lines.push("  none".to_string());
    }
    for row in &data.rebalance {
        lines.push(format!(
            "  {}: agent {}, time {}",
            row.digest,
            flag(row.agent),
            row.at.as_deref().unwrap_or("unknown")
        ));
    }

    let mut text = String::new();
    for line in lines {
        text.push_str(&secrets.clean(&line));
        text.push('\n');
    }
    text
}

fn flag(agent: Option<bool>) -> &'static str {
    match agent {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    }
}

/// The sections of a rebalance report: a line ending in `:` opens one, the `- ` lines under it
/// are its items.
fn report_sections(report: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    for line in report.lines().filter(|line| !line.trim().is_empty()) {
        if let Some(item) = line.strip_prefix("- ") {
            if let Some((_, items)) = sections.last_mut() {
                items.push(item.to_string());
            }
        } else if let Some(title) = line.strip_suffix(':') {
            sections.push((title.to_string(), Vec::new()));
        }
    }
    sections
}

/// Every definition with a `[graph_edits]` table, of each layer on its own so a shadowed one is
/// listed too. The text of a definition is read only to parse it.
pub fn declarations(dirs: &LayerDirs) -> Vec<DeclarationRow> {
    let mut rows = Vec::new();
    for (layer, only) in [
        (
            Layer::Shipped,
            LayerDirs {
                shipped: dirs.shipped.clone(),
                ..LayerDirs::default()
            },
        ),
        (
            Layer::Profile,
            LayerDirs {
                profile: dirs.profile.clone(),
                ..LayerDirs::default()
            },
        ),
        (
            Layer::Project,
            LayerDirs {
                project: dirs.project.clone(),
                ..LayerDirs::default()
            },
        ),
    ] {
        for resolved in layers::resolve(&only).resolved {
            let Ok(text) = std::fs::read_to_string(resolved.dir.join(DEFINITION_FILE)) else {
                continue;
            };
            let Ok(definition) = parse(&text) else {
                continue;
            };
            let Some(decl) = definition.graph_edits.as_ref() else {
                continue;
            };
            rows.push(DeclarationRow {
                name: resolved.name,
                layer: layer.label().to_string(),
                scope: decl.scope.value.as_str().to_string(),
                projects: decl.projects.iter().map(|p| p.value.clone()).collect(),
                land_at: decl.land_at.as_str().to_string(),
                digest: decl.digest(),
            });
        }
    }
    rows
}

/// The stamp master records and the stamp of the verified commit's structure.
async fn stamp_data(repo: &ProjectRepo) -> StampData {
    let commit = match repo.verified_commit() {
        Ok(Some(commit)) => commit,
        Ok(None) => return StampData::Unavailable("no commit is verified yet".to_string()),
        Err(error) => return StampData::Unavailable(format!("{error:#}")),
    };
    let pin = match repo.materialize(&commit.0).await {
        Ok(pin) => pin,
        Err(error) => return StampData::Unavailable(format!("{error:#}")),
    };
    let root = pin.path();
    let recorded: Option<StampFile> = recorded_stamp(root);
    let lanes = std::fs::read_to_string(
        root.join(DEFINITIONS_DIR)
            .join(bongos_lanes::LANES_FOLDER)
            .join(LANES_FILE),
    )
    .ok()
    .and_then(|text| parse_lanes(&text).ok());
    let current = lanes.and_then(|table| {
        let tree = tree_at(root, &BTreeMap::new())?;
        let project = tree.projects.first()?;
        let graph = from_work_tree(
            &tree,
            &project.slug,
            &bongos_lanes_model::LiveFacts::default(),
        )?;
        Some(stamp::compute(&graph, &table))
    });
    let diff = match (&recorded, &current) {
        (Some(recorded), Some(current)) if !current.matches(recorded) => {
            stamp::diff(recorded, current)
                .to_string()
                .lines()
                .map(str::to_string)
                .collect()
        }
        _ => Vec::new(),
    };
    StampData::Read {
        recorded: recorded.map(|file| file.digest),
        current: current.map(|stamp| stamp.digest_hex()),
        diff,
    }
}

/// Reads what the dump says of `repo` under the layers `dirs`.
pub async fn gather(repo: &ProjectRepo, title: &str, dirs: &LayerDirs) -> Result<DumpData> {
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .context("the project is open in another bongos process")?;
    let (rebalance, submitted) = writer.read(|read| -> Result<_> {
        let kv = read.kv(GRAPH_NAMESPACE);
        Ok((kv.scan("rebalance/")?, kv.scan("submitted/")?))
    })?;
    Ok(DumpData {
        project: title.to_string(),
        declarations: declarations(dirs),
        stamp: stamp_data(repo).await,
        rebalance: rebalance
            .iter()
            .map(|(key, value)| RebalanceRow::from_value(key, value))
            .collect(),
        submitted: submitted
            .iter()
            .map(|(key, value)| SubmittedRow::from_value(key, value))
            .collect(),
    })
}

/// Writes `text` to `graph.txt` in `logs`, replacing the file.
pub fn write_dump(logs: &Path, text: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(logs).with_context(|| format!("creating {}", logs.display()))?;
    let path = logs.join(DUMP_FILE);
    std::fs::write(&path, text).with_context(|| format!("writing {}", path.display()))?;
    Ok(path)
}

/// The secret filter of the project's landing options.
pub fn secrets_of(repo: &ProjectRepo) -> Result<Secrets> {
    Secrets::new(&repo.land_options().secret_patterns, &[])
}

/// Dumps `repo` into `logs`: gather, render, write.
pub async fn dump_to(
    repo: &ProjectRepo,
    title: &str,
    dirs: &LayerDirs,
    logs: &Path,
) -> Result<PathBuf> {
    let secrets = secrets_of(repo)?;
    let data = gather(repo, title, dirs).await?;
    write_dump(logs, &render(&data, &secrets))
}

pub(crate) fn dump_action(
    workspace: &mut workspace::Workspace,
    _: &Dump,
    window: &mut Window,
    cx: &mut Context<workspace::Workspace>,
) {
    use crate::rebalance_action::show_toast;
    use bongos_graph::rebalance_host::OFF_MESSAGE;
    if !bongos_graph::is_on() {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let Some(project) = app_projects()(cx).into_iter().next() else {
        show_toast(workspace, "Open a project repository to dump its graph", cx);
        return;
    };
    let mut dirs = WorkflowEngine::ensure(cx)
        .map(|engine| engine.dirs().clone())
        .unwrap_or_default();
    // Kept until the dump is written: the project layer is read from files pinned under it.
    let layer = project_layer_in(&project.repo, None).ok();
    dirs.project = layer.as_ref().map(|layer| layer.dir.clone());
    cx.spawn_in(window, async move |workspace, cx| {
        let logs = paths::logs_dir().clone();
        let message = match dump_to(&project.repo, &project.title, &dirs, &logs).await {
            Ok(path) => format!("Wrote {}", path.display()),
            // A fixed message: the error text has not passed the secret filter.
            Err(_) => "graph: dump failed".to_string(),
        };
        drop(layer);
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}
