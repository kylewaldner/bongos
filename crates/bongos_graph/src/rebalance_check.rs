//! The `rebalance` amending check: before a change that adds, removes or redefines tasks, or edits
//! the lane table, lands, it analyzes the change's graph ([`analyze`]) and, when nothing is left
//! to do (the fast path), refreshes `definitions/lanes/stamp.toml` to the stamp of the change's
//! structure, so the picker keeps picking once it lands.
//!
//! - Off without `definitions/lanes/lanes.toml` in the change, or with `[rebalance] on_landing =
//!   false`: no verdict but `Unchanged`, stamp [`OFF_STAMP`], no stamp file written.
//! - Fast path: the stamp is written in the amendment's checkout when it differs from the one in
//!   the change (a project with a lane table and no stamp gets its first one), and the report is
//!   recorded in the project state as the `kv` row `graph`/[`rebalance_key`] with `agent = false`.
//!   No agent and no workflow run.
//! - A change that is not fast waits with no verdict ([`NO_REBALANCER`]), so it never lands
//!   unbalanced.
//! - A row is used only when the stamp recorded in the change equals the stamp of its structure,
//!   so a row left by an amendment that was dropped is never matched.
//!
//! The check's stamp is the digest of the change's structure, so the landing queue, recomputing it
//! on the rebased tree, sends back a change whose structure another landing changed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_graph_model::StartedFacts;
use bongos_graph_model::rebalance::{Analysis, Proposal, RebalanceSettings, analyze, report};
use bongos_lanes::{LANES_FILE, LANES_FOLDER, STAMP_FILE};
use bongos_lanes_model::{LaneTable, StampFile, from_work_tree, parse, stamp};
use bongos_project_repo::{AmendOutcome, AmendingCheck, CheckInput, ProjectRepo, Stamp};
use bongos_project_repo_model::checks::LiveFacts;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{
    ChangeSummary, DefinitionTree, RelPath, StateLookup, work_tree_from,
};
use bongos_work_model::store::WorkTree;
use futures::FutureExt as _;
use futures::future::BoxFuture;

use crate::edits::GRAPH_NAMESPACE;

/// The name of the check.
pub const REBALANCE_CHECK: &str = "rebalance";
/// The stamp of the check while it is off.
pub const OFF_STAMP: &str = "off";
/// The message of the amendment that refreshes the stamp.
pub const STAMP_REFRESHED: &str = "stamp refreshed";
/// Why a change that needs rebalancing waits.
pub const NO_REBALANCER: &str = "the rebalancer workflow is not available";

/// The key, in the `graph` namespace, of the row recording the rebalance of the structure whose
/// stamp digest is `digest`.
pub fn rebalance_key(digest: &str) -> String {
    format!("rebalance/{digest}")
}

/// The path of the lane table, relative to `definitions/`.
pub fn lanes_path() -> String {
    format!("{LANES_FOLDER}/{LANES_FILE}")
}

/// The path of the stamp, relative to `definitions/`.
pub fn stamp_path() -> String {
    format!("{LANES_FOLDER}/{STAMP_FILE}")
}

/// Finds an open project's repository by its id, for the check's rows.
pub type RepoLookup = Arc<dyn Fn(&str) -> Option<ProjectRepo> + Send + Sync>;

/// `rebalance`; see the module documentation.
pub struct RebalanceCheck {
    repos: RepoLookup,
}

impl RebalanceCheck {
    pub fn new(repos: RepoLookup) -> Self {
        Self { repos }
    }

    /// The check over the app's open project repositories.
    pub fn over(projects: bongos_work::OpenProjectRepos) -> Self {
        Self::new(Arc::new(move |id: &str| {
            projects
                .list()
                .into_iter()
                .find(|loaded| loaded.repo().location().id == id)
                .map(|loaded| loaded.repo().clone())
        }))
    }

    fn repo(&self, input: &CheckInput) -> Option<ProjectRepo> {
        (self.repos)(input.project.id.as_deref()?)
    }
}

/// What the check reads of a tree while it is on.
struct On {
    table: LaneTable,
    settings: RebalanceSettings,
}

impl On {
    /// `None` while the check is off for the change: no lane table, `on_landing = false`, or a
    /// table or `[rebalance]` table the change's other checks refuse.
    fn read(input: &CheckInput) -> Option<Self> {
        let path = input.root.join(DEFINITIONS_DIR).join(lanes_path());
        let text = std::fs::read_to_string(path).ok()?;
        let table = parse(&text).ok()?;
        let settings = RebalanceSettings::from_project(input.project).ok()?;
        settings.on_landing.then_some(Self { table, settings })
    }
}

/// The work tree of the definitions under `root`, joined with `states`. The files folders are
/// never read: the analysis and the stamp read only definitions.
fn tree_at(root: &Path, states: &impl StateLookup) -> Option<WorkTree> {
    let definitions = DefinitionTree::parse_dir(&root.join(DEFINITIONS_DIR)).ok()?;
    Some(work_tree_from(&definitions, states, &no_files(root)))
}

fn no_files(root: &Path) -> PathBuf {
    root.join(DEFINITIONS_DIR).join(".no-files")
}

/// The stamp of the structure of `tree` and `table`; statuses, todos and run state are no part of
/// it.
fn stamp_of(tree: &WorkTree, table: &LaneTable) -> Option<StampFile> {
    let project = tree.projects.first()?;
    let graph = from_work_tree(
        tree,
        &project.slug,
        &bongos_lanes_model::LiveFacts::default(),
    )?;
    Some(StampFile::from_stamp(&stamp::compute(&graph, table)))
}

/// The stamp recorded in the tree at `root`; `None` when it has none or it does not parse.
fn recorded_stamp(root: &Path) -> Option<StampFile> {
    let text = std::fs::read_to_string(root.join(DEFINITIONS_DIR).join(stamp_path())).ok()?;
    StampFile::parse(&text).ok()
}

/// Whether the change does what the check judges: tasks added, removed or redefined, or the lane
/// table edited.
pub fn applies_to(summary: &ChangeSummary) -> bool {
    let table = lanes_path();
    !summary.tasks_added.is_empty()
        || !summary.tasks_removed.is_empty()
        || !summary.tasks_redefined.is_empty()
        || summary.files.iter().any(|(path, _)| *path == table)
}

/// `started` and `held` of the landing's live facts; the analysis never asks for runs.
struct Live<'a>(&'a LiveFacts);

impl StartedFacts for Live<'_> {
    fn started(&self, task: &str) -> bool {
        self.0.started(task)
    }

    fn held(&self, task: &str) -> Option<String> {
        self.0.held(task).map(|reason| reason.to_string())
    }

    fn has_runs(&self, _task: &str) -> bool {
        false
    }
}

/// What the check decided, before anything is written.
enum Decision {
    Unchanged,
    /// The fast path: the analysis, and the stamp to write when the change's differs.
    Fast {
        analysis: Box<Analysis>,
        current: StampFile,
        write: bool,
    },
    NoVerdict(String),
}

impl RebalanceCheck {
    fn decide(&self, input: &CheckInput, repo: Option<&ProjectRepo>) -> Decision {
        let Some(on) = On::read(input) else {
            return Decision::Unchanged;
        };
        // A change whose definitions do not parse is refused by the schema check.
        let Some(change) = tree_at(input.root, input.live.states()) else {
            return Decision::Unchanged;
        };
        let Some(current) = stamp_of(&change, &on.table) else {
            return Decision::Unchanged;
        };
        let recorded = recorded_stamp(input.root);
        let accepted = recorded
            .as_ref()
            .is_some_and(|recorded| recorded.digest == current.digest);
        if accepted && repo.is_some_and(|repo| has_row(repo, &current.digest)) {
            return Decision::Unchanged;
        }
        let master = tree_at(input.master_root, input.live.states()).unwrap_or_default();
        let analysis = analyze(
            &change,
            &master,
            input.summary,
            Some(&on.table),
            &on.settings,
            &Live(input.live),
        );
        if !analysis.fast {
            return Decision::NoVerdict(NO_REBALANCER.to_string());
        }
        let write = recorded.as_ref() != Some(&current);
        Decision::Fast {
            analysis: Box::new(analysis),
            current,
            write,
        }
    }
}

fn has_row(repo: &ProjectRepo, digest: &str) -> bool {
    let Some(writer) = repo.state().and_then(|state| state.writer()) else {
        return false;
    };
    writer
        .read(|read| read.kv(GRAPH_NAMESPACE).get(&rebalance_key(digest)))
        .ok()
        .flatten()
        .is_some()
}

/// Records the fast path's report for the structure whose stamp digest is `digest`.
fn write_row(repo: &ProjectRepo, digest: &str, analysis: &Analysis) -> Result<()> {
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .context("the project is open in another bongos process")?;
    let mut row = toml::Table::new();
    row.insert("digest".to_string(), digest.into());
    row.insert("agent".to_string(), false.into());
    row.insert(
        "report".to_string(),
        report(analysis, analysis, &Proposal::default()).into(),
    );
    writer.transact(|tx| {
        tx.kv(GRAPH_NAMESPACE)
            .put(&rebalance_key(digest), toml::Value::Table(row))
    })
}

fn write_stamp(writable: &Path, stamp: &StampFile) -> Result<()> {
    let path = writable.join(DEFINITIONS_DIR).join(stamp_path());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&path, stamp.render()?).with_context(|| format!("writing {}", path.display()))
}

impl AmendingCheck for RebalanceCheck {
    fn name(&self) -> &str {
        REBALANCE_CHECK
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        applies_to(summary)
    }

    /// [`OFF_STAMP`] while off, else the digest of the change's structure.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        let Some(on) = On::read(input) else {
            return Stamp(OFF_STAMP.to_string());
        };
        tree_at(input.root, &BTreeMap::new())
            .and_then(|tree| stamp_of(&tree, &on.table))
            .map_or_else(
                || Stamp::tree(input.tree.0.clone()),
                |current| Stamp(current.digest),
            )
    }

    fn stamp_paths(&self) -> Vec<RelPath> {
        RelPath::new(stamp_path()).into_iter().collect()
    }

    fn amend(&self, input: CheckInput, writable: &Path) -> BoxFuture<'static, AmendOutcome> {
        let repo = self.repo(&input);
        let outcome = match self.decide(&input, repo.as_ref()) {
            Decision::Unchanged => AmendOutcome::Unchanged,
            Decision::NoVerdict(reason) => AmendOutcome::no_verdict(reason),
            Decision::Fast {
                analysis,
                current,
                write,
            } => {
                if let Some(repo) = &repo
                    && let Err(error) = write_row(repo, &current.digest, &analysis)
                {
                    log::error!("recording the rebalance of {}: {error:#}", current.digest);
                }
                if !write {
                    AmendOutcome::Unchanged
                } else {
                    match write_stamp(writable, &current) {
                        Ok(()) => AmendOutcome::Amended {
                            message: STAMP_REFRESHED.to_string(),
                        },
                        Err(error) => AmendOutcome::no_verdict(format!("{error:#}")),
                    }
                }
            }
        };
        std::future::ready(outcome).boxed()
    }
}
