//! The landing check `heal-tiers`: a healing tier a change names (a workflow definition's
//! `[heal.review] tier`, or a `triage_tier`, `fix_tier` or `review.tier` in the project's
//! `[heal]` or `[heal.workflow.<name>]` tables) must be declared in the routing table. The table
//! is the app setting `unattended_runs.routing.table`, read from the change's tree.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use bongos_project_repo::{CheckInput, CheckOutcome, CheckPhase, LandingCheck};
use bongos_project_repo_model::checks::Stamp;
use bongos_project_repo_model::layout::{
    DEFINITIONS_DIR, PROJECT_FILE, WORKFLOW_FILE, WORKFLOWS_DIR,
};
use bongos_project_repo_model::{ChangeSummary, FileChange};
use bongos_unattended_model::routing::RoutingTable;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::App;
use settings::Settings as _;

use crate::SupervisionSettings;

/// The name of the landing check.
pub const HEAL_TIERS_CHECK: &str = "heal-tiers";

/// The routing table's path when no setting is read yet (`unattended_runs.routing.table`).
const DEFAULT_TABLE: &str = "routing/routing.toml";

/// The files of a change's tree, with paths relative to `definitions/`.
pub trait HealTree {
    /// The text of the file at `path`; `None` when there is none.
    fn read(&self, path: &str) -> Option<String>;
    /// The folders directly under `workflows/`.
    fn workflow_dirs(&self) -> Vec<String>;
}

struct DirTree(PathBuf);

impl HealTree for DirTree {
    fn read(&self, path: &str) -> Option<String> {
        let relative = Path::new(path);
        if !relative
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        {
            return None;
        }
        std::fs::read_to_string(self.0.join(relative)).ok()
    }

    fn workflow_dirs(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.0.join(WORKFLOWS_DIR)) else {
            return Vec::new();
        };
        let mut dirs: Vec<String> = entries
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        dirs.sort();
        dirs
    }
}

/// The `heal-tiers` check. It holds the app values it reads when it runs, which the settings
/// observer keeps current.
#[derive(Clone)]
pub struct HealTiers {
    table: Arc<RwLock<String>>,
    enabled: Arc<AtomicBool>,
}

impl HealTiers {
    /// A check with supervision off and the shipped table path.
    pub fn new() -> Self {
        Self {
            table: Arc::new(RwLock::new(DEFAULT_TABLE.to_string())),
            enabled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Sets the routing table's path the next run reads.
    pub fn set_table(&self, path: &str) {
        *self.table.write().unwrap_or_else(PoisonError::into_inner) = path.to_string();
    }

    /// Sets whether supervision is on for the next run.
    pub fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn table(&self) -> String {
        self.table
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Reads the current settings into the shared values.
    pub fn sync(&self, cx: &App) {
        self.set_enabled(SupervisionSettings::get_global(cx).enabled);
        if let Some(unattended) = unattended_table(cx) {
            self.set_table(&unattended);
        }
    }
}

impl Default for HealTiers {
    fn default() -> Self {
        Self::new()
    }
}

/// The app setting `unattended_runs.routing.table`, when that feature's settings are registered.
fn unattended_table(cx: &App) -> Option<String> {
    cx.global::<settings::SettingsStore>()
        .merged_settings()
        .unattended_runs
        .clone()
        .and_then(|unattended| unattended.routing)
        .and_then(|routing| routing.table)
}

impl LandingCheck for HealTiers {
    fn name(&self) -> &str {
        HEAL_TIERS_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        self.enabled() && !relevant_files(&summary.files, &self.table()).is_empty()
    }

    fn stamp(&self, input: &CheckInput) -> Stamp {
        Stamp(format!(
            "{}:{}:{}",
            input.tree.0,
            self.table(),
            self.enabled()
        ))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let tree = DirTree(input.root.join(DEFINITIONS_DIR));
        let files = input.summary.files.clone();
        let table = self.table();
        let enabled = self.enabled();
        async move { CheckOutcome::from_refusals(heal_tier_problems(&tree, &files, &table, enabled)) }
            .boxed()
    }
}

fn is_workflow_file(path: &str) -> bool {
    let mut parts = path.split('/');
    parts.next() == Some(WORKFLOWS_DIR)
        && parts.next().is_some()
        && parts.next() == Some(WORKFLOW_FILE)
        && parts.next().is_none()
}

fn relevant_files<'a>(files: &'a [(String, FileChange)], table: &str) -> Vec<&'a str> {
    files
        .iter()
        .filter(|(_, change)| *change != FileChange::Removed)
        .map(|(path, _)| path.as_str())
        .filter(|path| *path == PROJECT_FILE || *path == table || is_workflow_file(path))
        .collect()
}

/// The refusals of the change `files` (relative to `definitions/`) made to `tree`: every heal tier
/// of a changed workflow definition, or of `project.toml`, that the routing table at `table` does
/// not declare. A change to the table or to `project.toml` checks every definition and the project
/// file. Nothing is refused while `enabled` is false or when the tree has no sound table there.
pub fn heal_tier_problems(
    tree: &dyn HealTree,
    files: &[(String, FileChange)],
    table: &str,
    enabled: bool,
) -> Vec<String> {
    if !enabled {
        return Vec::new();
    }
    let Some(text) = tree.read(table) else {
        return Vec::new();
    };
    let Ok(parsed) = RoutingTable::parse(&text) else {
        return Vec::new();
    };
    let declared: BTreeSet<&str> = parsed.tiers.iter().map(|tier| tier.name.as_str()).collect();
    let changed = relevant_files(files, table);
    let project_or_table = changed
        .iter()
        .any(|path| *path == PROJECT_FILE || *path == table);
    let mut tiers: Vec<String> = Vec::new();
    if project_or_table && let Some(project) = tree.read(PROJECT_FILE) {
        tiers.extend(project_tiers(&project));
    }
    let dirs: BTreeSet<String> = if changed.iter().any(|path| *path == table) {
        tree.workflow_dirs().into_iter().collect()
    } else {
        changed
            .iter()
            .filter(|path| is_workflow_file(path))
            .filter_map(|path| path.split('/').nth(1).map(str::to_string))
            .collect()
    };
    for dir in dirs {
        let file = format!("{WORKFLOWS_DIR}/{dir}/{WORKFLOW_FILE}");
        let Some(definition) = tree
            .read(&file)
            .and_then(|text| bongos_workflow_model::parse(&text).ok())
        else {
            continue;
        };
        tiers.extend(
            definition
                .heal
                .and_then(|heal| heal.review)
                .and_then(|review| review.value.tier)
                .map(|tier| tier.value),
        );
    }
    let mut refusals: Vec<String> = Vec::new();
    for tier in tiers {
        let message = format!("heal tier {tier} is not in {table}");
        if !declared.contains(tier.as_str()) && !refusals.contains(&message) {
            refusals.push(message);
        }
    }
    refusals
}

/// The tier names of a `project.toml`'s `[heal]` table and of each `[heal.workflow.<name>]`.
fn project_tiers(text: &str) -> Vec<String> {
    let Ok(project) = text.parse::<toml::Table>() else {
        return Vec::new();
    };
    let Some(heal) = project.get("heal").and_then(toml::Value::as_table) else {
        return Vec::new();
    };
    let mut tiers = table_tiers(heal);
    if let Some(workflows) = heal.get("workflow").and_then(toml::Value::as_table) {
        for table in workflows.values().filter_map(toml::Value::as_table) {
            tiers.extend(table_tiers(table));
        }
    }
    tiers
}

fn table_tiers(table: &toml::Table) -> Vec<String> {
    let mut tiers: Vec<String> = ["triage_tier", "fix_tier"]
        .iter()
        .filter_map(|key| table.get(*key).and_then(toml::Value::as_str))
        .map(str::to_string)
        .collect();
    tiers.extend(
        table
            .get("review")
            .and_then(toml::Value::as_table)
            .and_then(|review| review.get("tier"))
            .and_then(toml::Value::as_str)
            .map(str::to_string),
    );
    tiers
}
