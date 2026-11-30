//! The rebalancer's built-in program nodes, `rebalance-analyze` and `rebalance-verify`, which the
//! shipped `rebalance` workflow runs around its agent.
//!
//! Neither reads its cwd. Both load the definitions from the project repository: the change from
//! the tree its `change_tree` input names and master from the commit its `master` input names,
//! when the run has them (a landing check gave them); otherwise both from the run's pinned
//! master (`Attempt.definition_commit`). A run is a landing run exactly when its record says
//! `StartedBy::Landing`; then the change is what the author's part adds or redefines, and the
//! proposal is checked within [`Bound::Amendment`]. Any other run treats every task as redefined
//! and checks within [`Bound::Full`].
//!
//! - `rebalance-analyze` runs [`analyze`], writes the analysis as JSON to its scratch directory
//!   ([`ANALYSIS_FILE`]) and returns it as `brief` with the run's mode, and as `problems` what
//!   the last `rebalance-verify` of the run refused ([`NO_PROBLEMS`] the first time).
//! - `rebalance-verify` reads the `proposal` the last node before it returned, parses it as a
//!   [`Proposal`] and checks it with [`verify`]: `result = "ok"` with the proposal as compact
//!   JSON, or `result = "revise"` with every problem.
//!
//! Like every built-in they run in the process with no OS process of their own (pid 0); the
//! work, which reads git and the project state, is handed to a thread so `start` returns at once.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow};
use bongos_graph_model::rebalance::{
    Analysis, Bound, Proposal, ProposalCtx, RebalanceSettings, analyze, verify,
};
use bongos_lanes::{LANES_FILE, LANES_FOLDER};
use bongos_lanes_model::{LaneTable, parse};
use bongos_project_repo::{CommitId, ProjectRepo, TreeId, TreeRef, load_definition_tree};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{ChangeSummary, DefinitionTree, summarize};
use bongos_work_model::store::WorkTree;
use bongos_workflow::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use bongos_workflow::lifecycle::RUN_FILE;
use bongos_workflow::runtime::{Finish, RunBinding};
use bongos_workflow_model::inputs::InputValue;
use bongos_workflow_model::record::{RunToml, StartedBy};
use bongos_workflow_model::validate::{REBALANCE_ANALYZE, REBALANCE_VERIFY};
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use serde_json::{Value, json};

use crate::facts::RepoFacts;
use crate::rebalance_check::RepoLookup;

/// The input naming the tree of the change a landing rebalances.
pub const CHANGE_TREE_INPUT: &str = "change_tree";
/// The input naming the master commit the change is compared with.
pub const MASTER_INPUT: &str = "master";
/// The file in the analyze node's scratch directory that holds the analysis.
pub const ANALYSIS_FILE: &str = "analysis.json";
/// `problems` of the first analysis, before any proposal.
pub const NO_PROBLEMS: &str = "none: this is the first proposal";
/// The `mode` of a landing run's brief.
pub const LANDING_MODE: &str = "landing";
/// The `mode` of any other run's brief.
pub const FULL_MODE: &str = "full";

/// Registers both built-ins over the app's open project repositories.
pub fn register(projects: bongos_work::OpenProjectRepos, cx: &mut gpui::App) {
    let repos: RepoLookup = Arc::new(move |id: &str| {
        projects
            .list()
            .into_iter()
            .find(|loaded| loaded.repo().location().id == id)
            .map(|loaded| loaded.repo().clone())
    });
    let (analyze, verify) = nodes(repos, Spawn::Thread);
    BuiltinNodes::register(REBALANCE_ANALYZE, analyze, cx);
    BuiltinNodes::register(REBALANCE_VERIFY, verify, cx);
}

/// The two built-ins over `repos`, as `(analyze, verify)`.
pub fn nodes(repos: RepoLookup, spawn: Spawn) -> (Arc<dyn BuiltinNode>, Arc<dyn BuiltinNode>) {
    let analyze = RebalanceNode {
        kind: Kind::Analyze,
        repos: repos.clone(),
        tries: Tries::new(spawn),
    };
    let verify = RebalanceNode {
        kind: Kind::Verify,
        repos,
        tries: Tries::new(spawn),
    };
    (Arc::new(analyze), Arc::new(verify))
}

/// Where a try's work runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spawn {
    /// On a thread of its own; `start` returns at once.
    Thread,
    /// On a thread `start` waits for, so the try has ended when it returns: for tests that drive
    /// a runtime by hand, from inside an executor of their own.
    Inline,
}

type TryId = (String, NodeKey, u32);

#[derive(Default)]
struct TryState {
    running: HashSet<TryId>,
    stopped: HashSet<TryId>,
    finished: Vec<Finish>,
}

/// The tries of one built-in and the ones that ended.
struct Tries {
    state: Arc<Mutex<TryState>>,
    spawn: Spawn,
}

impl Tries {
    fn new(spawn: Spawn) -> Self {
        Self {
            state: Arc::default(),
            spawn,
        }
    }

    fn run(
        &self,
        id: TryId,
        work: impl FnOnce() -> Result<Value, Failure> + Send + 'static,
    ) -> Result<(), Failure> {
        lock(&self.state).running.insert(id.clone());
        let key = id.1.clone();
        let state = self.state.clone();
        let job = move || {
            let began = Instant::now();
            let outcome = work();
            let (run, key, try_number) = id.clone();
            let finish = Finish {
                outcome,
                elapsed_ms: began.elapsed().as_millis() as u64,
                ..Finish::ok(run, key, try_number, Value::Null)
            };
            let mut state = lock(&state);
            state.running.remove(&id);
            if !state.stopped.remove(&id) {
                state.finished.push(finish);
            }
        };
        match self.spawn {
            Spawn::Inline => std::thread::scope(|scope| {
                scope.spawn(job).join().map_err(|_| {
                    Failure::new(
                        FailureReason::ProgramExitedNonzero,
                        Some(key),
                        "the rebalancer's work panicked",
                    )
                })
            }),
            Spawn::Thread => std::thread::Builder::new()
                .name("workflow-rebalance".to_string())
                .spawn(job)
                .map(|_| ())
                .map_err(|error| {
                    Failure::new(
                        FailureReason::ProgramExitedNonzero,
                        Some(key),
                        format!("could not start a thread: {error}"),
                    )
                }),
        }
    }

    fn poll(&self) -> Vec<Finish> {
        std::mem::take(&mut lock(&self.state).finished)
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        let mut state = lock(&self.state);
        let matches = |run: &str, key: &NodeKey| {
            tries
                .iter()
                .any(|(stopped_run, stopped_key)| stopped_run == run && stopped_key == key)
        };
        state
            .finished
            .retain(|finish| !matches(&finish.run, &finish.key));
        let ids: Vec<TryId> = state
            .running
            .iter()
            .filter(|(run, key, _)| matches(run, key))
            .cloned()
            .collect();
        state.stopped.extend(ids);
    }
}

fn lock(state: &Mutex<TryState>) -> std::sync::MutexGuard<'_, TryState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Analyze,
    Verify,
}

struct RebalanceNode {
    kind: Kind,
    repos: RepoLookup,
    tries: Tries,
}

impl BuiltinNode for RebalanceNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let job = Job::read(&start, &self.repos)?;
        let key = start.key.clone();
        let id = (start.run.to_string(), key.clone(), start.try_number);
        match self.kind {
            Kind::Analyze => {
                let problems = last_problems(start.definition, start.state);
                let scratch = start.scratch();
                self.tries
                    .run(id, move || run_analyze(&job, problems, scratch, &key))
            }
            Kind::Verify => {
                let text = last_proposal(start.state, &key.node);
                self.tries.run(id, move || run_verify(&job, text, &key))
            }
        }
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}

/// What a try of either built-in reads of its run.
pub(crate) struct Job {
    pub(crate) repo: ProjectRepo,
    pub(crate) change: TreeRef,
    pub(crate) master: TreeRef,
    pub(crate) landing: bool,
}

impl Job {
    fn read(start: &BuiltinStart<'_>, repos: &RepoLookup) -> Result<Self, Failure> {
        let refuse = |detail: String| {
            Failure::new(
                FailureReason::WorktreeUnavailable,
                Some(start.key.clone()),
                detail,
            )
        };
        let binding = start
            .binding
            .ok_or_else(|| refuse("the rebalancer's run has no binding".to_string()))?;
        let record = read_record(binding);
        let repo = project_ids(binding, record.as_ref())
            .iter()
            .find_map(|id| repos(id))
            .ok_or_else(|| refuse("the rebalancer's project is not open".to_string()))?;
        let started_by = binding
            .setup
            .facts
            .started_by
            .or(record.as_ref().map(|record| record.started_by));
        let landing = started_by == Some(StartedBy::Landing);
        let pinned = record
            .as_ref()
            .and_then(|record| record.current_attempt())
            .and_then(|attempt| attempt.definition_commit.clone());
        let change_tree = text_input(binding, CHANGE_TREE_INPUT);
        let master = text_input(binding, MASTER_INPUT);
        let (change, master) = match (change_tree, master, pinned) {
            (Some(tree), Some(master), _) => (
                TreeRef::Tree(TreeId(tree)),
                TreeRef::Commit(CommitId(master)),
            ),
            (_, _, Some(commit)) => (
                TreeRef::Commit(CommitId(commit.clone())),
                TreeRef::Commit(CommitId(commit)),
            ),
            _ => {
                return Err(refuse(
                    "the rebalancer has no change and no pinned master to read".to_string(),
                ));
            }
        };
        Ok(Self {
            repo,
            change,
            master,
            landing,
        })
    }

    fn mode(&self) -> &'static str {
        if self.landing {
            LANDING_MODE
        } else {
            FULL_MODE
        }
    }
}

fn read_record(binding: &RunBinding) -> Option<RunToml> {
    let text = std::fs::read_to_string(binding.run_dir.join(RUN_FILE)).ok()?;
    RunToml::parse(&text).ok()
}

/// The ids the run's project may go by: its `project.toml` id, its top task's id, and the
/// subject of its record.
fn project_ids(binding: &RunBinding, record: Option<&RunToml>) -> Vec<String> {
    let mut ids = Vec::new();
    if let Some(source) = &binding.setup.project {
        ids.extend(
            source
                .project
                .file
                .as_ref()
                .and_then(|file| file.id.clone()),
        );
        ids.extend(source.project.task.id().map(str::to_string));
    }
    if let Some(bongos_workflow_model::record::RunSubject::Project { id }) =
        record.map(|record| &record.subject)
    {
        ids.push(id.clone());
    }
    ids
}

fn text_input(binding: &RunBinding, name: &str) -> Option<String> {
    binding
        .inputs
        .iter()
        .find(|input| input.name == name)
        .and_then(|input| match &input.value {
            Some(InputValue::Text(text)) if !text.trim().is_empty() => {
                Some(text.trim().to_string())
            }
            _ => None,
        })
}

/// The problems the last `rebalance-verify` of the run sent back, or [`NO_PROBLEMS`].
fn last_problems(definition: &bongos_workflow_model::Definition, state: &RunState) -> String {
    let verifiers: Vec<&str> = definition
        .nodes
        .iter()
        .filter(|node| {
            node.use_node
                .as_ref()
                .is_some_and(|used| used.value == REBALANCE_VERIFY)
        })
        .map(|node| node.name.as_str())
        .collect();
    state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.succeeded() && verifiers.contains(&finished.key.node.as_str()))
        .find_map(|finished| finished.result.as_ref()?.get("problems")?.as_str())
        .filter(|problems| !problems.trim().is_empty())
        .map_or_else(|| NO_PROBLEMS.to_string(), str::to_string)
}

/// The `proposal` of the last successful try of another node that returned one.
fn last_proposal(state: &RunState, own: &str) -> Option<String> {
    state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.succeeded() && finished.key.node != own)
        .find_map(|finished| {
            Some(
                finished
                    .result
                    .as_ref()?
                    .get("proposal")?
                    .as_str()?
                    .to_string(),
            )
        })
}

/// What both built-ins load: the definitions and work trees of the change and master, the
/// change's summary, the lane table, the settings and the live facts.
pub(crate) struct Loaded {
    pub(crate) definitions: DefinitionTree,
    pub(crate) change: WorkTree,
    pub(crate) master: WorkTree,
    pub(crate) summary: ChangeSummary,
    pub(crate) table: Option<LaneTable>,
    pub(crate) settings: RebalanceSettings,
    pub(crate) facts: RepoFacts,
}

impl Job {
    /// The job of a full rebalance of `repo`'s master at `commit`: every task is the
    /// rebalancer's to judge.
    pub(crate) fn full_at(repo: ProjectRepo, commit: CommitId) -> Self {
        Self {
            repo,
            change: TreeRef::Commit(commit.clone()),
            master: TreeRef::Commit(commit),
            landing: false,
        }
    }

    fn load(&self) -> Result<Loaded> {
        futures::executor::block_on(self.load_async())
    }

    pub(crate) async fn load_async(&self) -> Result<Loaded> {
        let repository = &self.repo.location().repository;
        let git = self.repo.git();
        let definitions = load_definition_tree(git, repository, &self.change).await?;
        let master_definitions = load_definition_tree(git, repository, &self.master).await?;
        let mut summary = summarize(&master_definitions, &definitions);
        if !self.landing {
            // Outside a landing every task is the rebalancer's to judge.
            summary.tasks_redefined = definitions
                .nodes()
                .iter()
                .map(|node| node.definition.id.clone())
                .filter(|id| !summary.tasks_added.contains(id))
                .collect();
        }
        let table_path = format!("{DEFINITIONS_DIR}/{LANES_FOLDER}/{LANES_FILE}");
        let table = match file_at(&self.repo, self.change.treeish(), &table_path).await? {
            Some(text) => Some(parse(&text).map_err(|error| {
                anyhow!("{table_path}: line {}: {}", error.line, error.message)
            })?),
            None => None,
        };
        let settings = definitions
            .project
            .as_ref()
            .map(RebalanceSettings::from_project)
            .transpose()
            .map_err(|refusal| anyhow!("{refusal}"))?
            .unwrap_or_default();
        let change = self.repo.join_with_state(&definitions)?;
        let master = self.repo.join_with_state(&master_definitions)?;
        let ids: Vec<String> = definitions
            .nodes()
            .iter()
            .map(|node| node.definition.id.clone())
            .collect();
        let facts = RepoFacts {
            live: self.repo.live_facts_for(&ids)?,
            files: self.repo.location().files.clone(),
        };
        Ok(Loaded {
            definitions,
            change,
            master,
            summary,
            table,
            settings,
            facts,
        })
    }
}

/// The text of `path` in the tree `treeish`, `None` when it has none.
async fn file_at(repo: &ProjectRepo, treeish: &str, path: &str) -> Result<Option<String>> {
    let repository = &repo.location().repository;
    let listed = repo
        .git()
        .run(repository, &["ls-tree", "--name-only", treeish, "--", path])
        .await?;
    if listed.trim().is_empty() {
        return Ok(None);
    }
    let text = repo
        .git()
        .run(repository, &["show", &format!("{treeish}:{path}")])
        .await?;
    Ok(Some(text))
}

fn program_failure(key: &NodeKey, error: anyhow::Error) -> Failure {
    Failure::new(
        FailureReason::ProgramExitedNonzero,
        Some(key.clone()),
        format!("{error:#}"),
    )
}

/// The analysis as the agent's brief reads it.
pub fn brief(analysis: &Analysis, mode: &str) -> Value {
    json!({
        "mode": mode,
        "needs": analysis.needs,
        "conflicts": analysis.conflicts,
        "oversized": analysis.oversized,
        "numbers": analysis.numbers,
    })
}

fn run_analyze(
    job: &Job,
    problems: String,
    scratch: Option<PathBuf>,
    key: &NodeKey,
) -> Result<Value, Failure> {
    let loaded = job.load().map_err(|error| program_failure(key, error))?;
    let analysis = analyze(
        &loaded.change,
        &loaded.master,
        &loaded.summary,
        loaded.table.as_ref(),
        &loaded.settings,
        &loaded.facts,
    );
    let brief = brief(&analysis, job.mode());
    let text = serde_json::to_string_pretty(&brief).unwrap_or_else(|_| brief.to_string());
    if let Some(scratch) = scratch {
        let written = std::fs::create_dir_all(&scratch)
            .and_then(|()| std::fs::write(scratch.join(ANALYSIS_FILE), &text))
            .with_context(|| format!("writing the analysis in {}", scratch.display()));
        if let Err(error) = written {
            return Err(program_failure(key, error));
        }
    }
    Ok(json!({ "brief": text, "problems": problems }))
}

/// The proposal's JSON: the text itself, or the one fenced block it holds.
fn proposal_json(text: &str) -> &str {
    let trimmed = text.trim();
    let Some(rest) = trimmed.strip_prefix("```") else {
        return trimmed;
    };
    let rest = rest.split_once('\n').map_or("", |(_, body)| body);
    rest.rsplit_once("```")
        .map_or(rest, |(body, _)| body)
        .trim()
}

/// Parses a proposal the agent returned.
pub fn parse_proposal(text: &str) -> Result<Proposal, String> {
    serde_json::from_str(proposal_json(text))
        .map_err(|error| format!("the proposal is not a proposal in JSON: {error}"))
}

fn revise(problems: &[String]) -> Value {
    json!({ "result": "revise", "problems": problems.join("\n"), "proposal": "" })
}

fn run_verify(job: &Job, text: Option<String>, key: &NodeKey) -> Result<Value, Failure> {
    let Some(text) = text else {
        return Ok(revise(&[
            "no node before verify returned a proposal".to_string()
        ]));
    };
    let proposal = match parse_proposal(&text) {
        Ok(proposal) => proposal,
        Err(problem) => return Ok(revise(&[problem])),
    };
    let loaded = job.load().map_err(|error| program_failure(key, error))?;
    let new_id = bongos_work_model::new_id;
    let ctx = ProposalCtx {
        bound: if job.landing {
            Bound::Amendment
        } else {
            Bound::Full
        },
        change: &loaded.summary,
        live: &loaded.facts,
        new_id: &new_id,
    };
    let problems = verify(&loaded.definitions, &proposal, &ctx);
    if !problems.is_empty() {
        return Ok(revise(&problems));
    }
    let compact = serde_json::to_string(&proposal).unwrap_or_default();
    Ok(json!({ "result": "ok", "problems": "", "proposal": compact }))
}
