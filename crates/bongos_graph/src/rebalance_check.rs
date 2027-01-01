//! The `rebalance` amending check: before a change that adds, removes or redefines tasks, or edits
//! the lane table, lands, it analyzes the change's graph ([`analyze`]) and refreshes
//! `definitions/lanes/stamp.toml` to the stamp of the change's structure, so the picker keeps
//! picking once it lands.
//!
//! - Off without `definitions/lanes/lanes.toml` in the change, or with `[rebalance] on_landing =
//!   false`: no verdict but `Unchanged`, stamp [`OFF_STAMP`], no stamp file written.
//! - Fast path: the stamp is written in the amendment's checkout when it differs from the one in
//!   the change (a project with a lane table and no stamp gets its first one), and the report is
//!   recorded in the project state as the `kv` row `graph`/[`rebalance_key`] with `agent = false`.
//!   No agent and no workflow run.
//! - Agent path, when the analysis leaves something to judge: the project's rebalancer workflow
//!   (`[rebalance] workflow`, by default the shipped `rebalance`) runs on the change as a landing
//!   run in the change's tree, its proposal is applied within the amendment's bound, the stamp of
//!   the amended tree is written, and the row records `agent = true`. A change waits with no
//!   verdict while the workflow engine is off ([`NO_ENGINE`]), when the run fails, is cancelled
//!   or needs a person, and when the proposal stays outside its bounds.
//! - Rerun skip: when the stamp recorded in the change equals the stamp of its structure and an
//!   `agent = true` row has that digest, the check is `Unchanged` without analyzing, so what the
//!   agent rightly left alone never starts a second run. An author commit drops the amendment
//!   and with it the matching stamp, so the agent runs again.
//!
//! The check's stamp is the digest of the change's structure, so the landing queue, recomputing it
//! on the rebased tree, sends back a change whose structure another landing changed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_graph_model::StartedFacts;
use bongos_graph_model::rebalance::{
    Analysis, Bound, Proposal, ProposalApplied, ProposalCtx, RebalanceSettings, analyze,
    apply_proposal, report,
};
use bongos_lanes::{LANES_FILE, LANES_FOLDER, STAMP_FILE};
use bongos_lanes_model::{LaneTable, StampFile, from_work_tree, parse, stamp};
use bongos_project_repo::{AmendOutcome, AmendingCheck, CheckInput, ProjectRepo, Stamp};
use bongos_project_repo_model::checks::LiveFacts;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{
    ChangeSummary, DefinitionTree, RelPath, StateLookup, work_tree_from,
};
use bongos_work_model::store::WorkTree;
use bongos_workflow::EngineWiring;
use bongos_workflow::landing::{ChangeRun, LandingRunEnd, LandingRunReport, LandingRuns};
use bongos_workflow::worktrees::short_id;
use bongos_workflow_model::inputs::InputValue;
use bongos_workflow_model::validate::REBALANCE_VERIFY;
use futures::FutureExt as _;
use futures::future::BoxFuture;

use crate::edits::GRAPH_NAMESPACE;
use crate::ops_writer::write_ops;
use crate::rebalance_nodes::{MASTER_INPUT, parse_proposal};

/// The name of the check.
pub const REBALANCE_CHECK: &str = "rebalance";
/// The stamp of the check while it is off.
pub const OFF_STAMP: &str = "off";
/// The message of the amendment that refreshes the stamp.
pub const STAMP_REFRESHED: &str = "stamp refreshed";
/// Why a change that needs the rebalancer waits while the workflow engine is off.
pub const NO_ENGINE: &str = "the rebalancer needs the workflow engine (workflows.enabled)";
/// Why a change waits when the rebalancer's run succeeded with no verified proposal.
pub const NO_VERIFY_NODE: &str = "rebalancer workflow needs a rebalance-verify node";
/// The output field of the verify node that names the problems of a refused proposal.
pub const PROBLEMS_FIELD: &str = "problems";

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
    /// Who starts the rebalancer's runs; `None` asks the workflow engine of the process.
    runs: Option<Arc<dyn LandingRuns>>,
    /// The wiring of the workflow engine whose runs are asked when `runs` is `None`.
    wiring: Arc<EngineWiring>,
}

impl RebalanceCheck {
    pub fn new(repos: RepoLookup) -> Self {
        Self {
            repos,
            runs: None,
            wiring: Arc::default(),
        }
    }

    /// The check asking the engine of `wiring` for its rebalancer runs.
    pub fn with_wiring(mut self, wiring: Arc<EngineWiring>) -> Self {
        self.wiring = wiring;
        self
    }

    /// The check over the app's open project repositories.
    pub fn over(projects: bongos_work_engine::project_repos::OpenProjectRepos) -> Self {
        Self::new(Arc::new(move |id: &str| {
            projects
                .list()
                .into_iter()
                .find(|loaded| loaded.repo().location().id == id)
                .map(|loaded| loaded.repo().clone())
        }))
    }

    /// The check starting its rebalancer runs with `runs` instead of the process's engine.
    pub fn with_runs(mut self, runs: Arc<dyn LandingRuns>) -> Self {
        self.runs = Some(runs);
        self
    }

    fn repo(&self, input: &CheckInput) -> Option<ProjectRepo> {
        (self.repos)(input.project.id.as_deref()?)
    }

    fn runs(&self) -> Option<Arc<dyn LandingRuns>> {
        self.runs.clone().or_else(|| self.wiring.landing_runs())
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
pub fn tree_at(root: &Path, states: &impl StateLookup) -> Option<WorkTree> {
    let definitions = DefinitionTree::parse_dir(&root.join(DEFINITIONS_DIR)).ok()?;
    Some(work_tree_from(&definitions, states, &no_files(root)))
}

fn no_files(root: &Path) -> PathBuf {
    root.join(DEFINITIONS_DIR).join(".no-files")
}

/// The stamp of the structure of `tree` and `table`; statuses, todos and run state are no part of
/// it.
pub(crate) fn stamp_of(tree: &WorkTree, table: &LaneTable) -> Option<StampFile> {
    let project = tree.projects.first()?;
    let graph = from_work_tree(
        tree,
        &project.slug,
        &bongos_lanes_model::LiveFacts::default(),
    )?;
    Some(StampFile::from_stamp(&stamp::compute(&graph, table)))
}

/// The stamp recorded in the tree at `root`; `None` when it has none or it does not parse.
pub fn recorded_stamp(root: &Path) -> Option<StampFile> {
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
struct Live(LiveFacts);

impl StartedFacts for Live {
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
    /// The agent path: the analysis before the agent, and what the check reads.
    Agent {
        analysis: Box<Analysis>,
        on: On,
    },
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
        // Exactly the stamp of the structure: a stamp that differs in a task's name is not one
        // the rebalancer recorded for this tree.
        let accepted = recorded.as_ref() == Some(&current);
        if accepted && repo.is_some_and(|repo| has_agent_row(repo, &current.digest)) {
            return Decision::Unchanged;
        }
        let master = tree_at(input.master_root, input.live.states()).unwrap_or_default();
        let analysis = analyze(
            &change,
            &master,
            input.summary,
            Some(&on.table),
            &on.settings,
            &Live(input.live.clone()),
        );
        if !analysis.fast {
            return Decision::Agent {
                analysis: Box::new(analysis),
                on,
            };
        }
        let write = recorded.as_ref() != Some(&current);
        Decision::Fast {
            analysis: Box::new(analysis),
            current,
            write,
        }
    }
}

/// Whether a row with `agent = true` records the rebalance of the structure `digest`.
fn has_agent_row(repo: &ProjectRepo, digest: &str) -> bool {
    let Some(writer) = repo.state().and_then(|state| state.writer()) else {
        return false;
    };
    writer
        .read(|read| read.kv(GRAPH_NAMESPACE).get(&rebalance_key(digest)))
        .ok()
        .flatten()
        .and_then(|row| row.get("agent").and_then(toml::Value::as_bool))
        .unwrap_or(false)
}

/// Records the report of the rebalance of the structure whose stamp digest is `digest`, and
/// whether an agent's proposal made it.
pub(crate) fn write_row(
    repo: &ProjectRepo,
    digest: &str,
    agent: bool,
    report: String,
) -> Result<()> {
    let writer = repo
        .state()
        .and_then(|state| state.writer())
        .context("the project is open in another bongos process")?;
    let mut row = toml::Table::new();
    row.insert("digest".to_string(), digest.into());
    row.insert("agent".to_string(), agent.into());
    row.insert("report".to_string(), report.into());
    row.insert(
        "at".to_string(),
        chrono::Utc::now()
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            .into(),
    );
    writer.transact(|tx| {
        tx.kv(GRAPH_NAMESPACE)
            .put(&rebalance_key(digest), toml::Value::Table(row))
    })
}

pub(crate) fn write_stamp(writable: &Path, stamp: &StampFile) -> Result<()> {
    let path = writable.join(DEFINITIONS_DIR).join(stamp_path());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&path, stamp.render()?).with_context(|| format!("writing {}", path.display()))
}

/// What the agent path carries from the check's input past the run.
struct AgentJob {
    repo: Option<ProjectRepo>,
    root: PathBuf,
    master_root: PathBuf,
    writable: PathBuf,
    summary: ChangeSummary,
    live: LiveFacts,
    before: Box<Analysis>,
    on: On,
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
            Decision::Fast {
                analysis,
                current,
                write,
            } => {
                let report = report(&analysis, &analysis, &Proposal::default());
                if let Some(repo) = &repo
                    && let Err(error) = write_row(repo, &current.digest, false, report)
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
            Decision::Agent { analysis, on } => {
                return self.agent(input, writable, repo, analysis, on);
            }
        };
        std::future::ready(outcome).boxed()
    }
}

impl RebalanceCheck {
    /// Starts the rebalancer on the change and applies what it verified.
    fn agent(
        &self,
        input: CheckInput,
        writable: &Path,
        repo: Option<ProjectRepo>,
        before: Box<Analysis>,
        on: On,
    ) -> BoxFuture<'static, AmendOutcome> {
        let ready = |outcome| std::future::ready(outcome).boxed();
        let Some(runs) = self.runs() else {
            return ready(AmendOutcome::no_verdict(NO_ENGINE));
        };
        let Some(mut change) = ChangeRun::of(&input) else {
            return ready(AmendOutcome::no_verdict(
                "the project has no id to start its rebalancer on",
            ));
        };
        change.inputs.insert(
            MASTER_INPUT.to_string(),
            InputValue::Text(input.master.0.clone()),
        );
        change.result_of = Some(REBALANCE_VERIFY.to_string());
        change.failure_text = Some(PROBLEMS_FIELD.to_string());
        let run = runs.run_on_change_report(&on.settings.workflow, change);
        let job = AgentJob {
            repo,
            root: input.root.to_path_buf(),
            master_root: input.master_root.to_path_buf(),
            writable: writable.to_path_buf(),
            summary: input.summary.clone(),
            live: input.live.clone(),
            before,
            on,
        };
        async move { job.finish(run.await) }.boxed()
    }
}

/// The first problem of a refused proposal, for the change's waiting line.
fn first_problem(problems: &str) -> &str {
    problems
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no problem was named")
}

impl AgentJob {
    fn finish(self, report: LandingRunReport) -> AmendOutcome {
        let short = report.run.as_deref().map(short_id).unwrap_or_default();
        let field = |name: &str| {
            report
                .result
                .as_ref()
                .and_then(|result| result.get(name))
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        let failed = |reason: &str| {
            AmendOutcome::no_verdict(format!("rebalancer run {short} failed: {reason}"))
        };
        match &report.end {
            LandingRunEnd::NotStarted(why) => {
                return AmendOutcome::no_verdict(format!("the rebalancer did not start: {why}"));
            }
            LandingRunEnd::Cancelled => return failed("it was cancelled"),
            LandingRunEnd::Failed(detail) => {
                // Only the `stuck` end says the proposal never got inside its bounds; a run that
                // failed anywhere else failed for its own reason.
                if report.failure_end && field("result").as_deref() == Some("revise") {
                    let problems = field(PROBLEMS_FIELD).unwrap_or_default();
                    return AmendOutcome::no_verdict(format!(
                        "rebalancer proposal outside its bounds: {} (run {short})",
                        first_problem(&problems)
                    ));
                }
                return failed(detail);
            }
            LandingRunEnd::Succeeded => {}
        }
        if field("result").as_deref() != Some("ok") {
            return AmendOutcome::no_verdict(format!("{NO_VERIFY_NODE} (run {short})"));
        }
        let proposal = match parse_proposal(&field("proposal").unwrap_or_default()) {
            Ok(proposal) => proposal,
            Err(problem) => {
                return AmendOutcome::no_verdict(format!(
                    "rebalancer proposal outside its bounds: {problem}"
                ));
            }
        };
        match self.apply(&proposal) {
            Ok(outcome) => outcome,
            Err(error) => AmendOutcome::no_verdict(format!("{error:#}")),
        }
    }

    /// Applies the verified proposal within the amendment's bound, writes the stamp of the
    /// amended tree and records the report with `agent = true`.
    fn apply(&self, proposal: &Proposal) -> Result<AmendOutcome> {
        let definitions = DefinitionTree::parse_dir(&self.root.join(DEFINITIONS_DIR))
            .map_err(|problems| anyhow::anyhow!("the change's definitions: {problems:?}"))?;
        let live = Live(self.live.clone());
        let new_id = bongos_work_model::new_id;
        let ctx = ProposalCtx {
            bound: Bound::Amendment,
            change: &self.summary,
            live: &live,
            new_id: &new_id,
            edge_scope: crate::edge_scope::edge_scope(),
        };
        let applied = match apply_proposal(&definitions, proposal, &ctx) {
            Ok(applied) => applied,
            Err(refusal) => {
                return Ok(AmendOutcome::no_verdict(format!(
                    "rebalancer proposal outside its bounds: {}",
                    first_problem(&refusal.to_string())
                )));
            }
        };
        write_ops(&self.writable, &applied.ops)?;
        let states = self.live.states();
        let amended =
            tree_at(&self.writable, states).context("the amended definitions do not parse")?;
        let current = stamp_of(&amended, &self.on.table)
            .context("the amended tree has no project to stamp")?;
        let master = tree_at(&self.master_root, states).unwrap_or_default();
        let after = analyze(
            &amended,
            &master,
            &self.summary,
            Some(&self.on.table),
            &self.on.settings,
            &live,
        );
        let report = report(&self.before, &after, proposal);
        if let Some(repo) = &self.repo
            && let Err(error) = write_row(repo, &current.digest, true, report)
        {
            log::error!("recording the rebalance of {}: {error:#}", current.digest);
        }
        let in_writable = recorded_stamp(&self.writable);
        let stamp_written = in_writable.as_ref() != Some(&current);
        if stamp_written {
            write_stamp(&self.writable, &current)?;
        }
        if applied.ops.is_empty() && !stamp_written {
            return Ok(AmendOutcome::Unchanged);
        }
        Ok(AmendOutcome::Amended {
            message: amended_message(&applied, &after, &amended),
        })
    }
}

/// "<n> edges, <m> tags, <k> splits; <reasons>", and a line for each task still over the size
/// limit that this landing may not split.
fn amended_message(applied: &ProposalApplied, after: &Analysis, tree: &WorkTree) -> String {
    let reasons: Vec<&str> = applied
        .edges
        .iter()
        .map(|edge| edge.reason.as_str())
        .chain(applied.tags.iter().map(|tags| tags.reason.as_str()))
        .chain(applied.sizes.iter().map(|size| size.reason.as_str()))
        .chain(applied.splits.iter().map(|split| split.reason.as_str()))
        .map(str::trim)
        .filter(|reason| !reason.is_empty())
        .collect();
    let mut message = format!(
        "{} edges, {} tags, {} splits",
        applied.edges.len(),
        applied.tags.len(),
        applied.splits.len()
    );
    if !reasons.is_empty() {
        message.push_str("; ");
        message.push_str(&reasons.join("; "));
    }
    for oversized in after.oversized.iter().filter(|task| !task.splittable) {
        let name = tree
            .task_by_id(&oversized.task)
            .map_or(oversized.task.as_str(), |task| task.goal());
        message.push_str(&format!(
            "\n{name} (size {} over {}) needs a split: run graph: rebalance",
            oversized.size, oversized.limit
        ));
    }
    message
}
