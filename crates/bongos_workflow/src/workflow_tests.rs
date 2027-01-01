//! Workflow tests: the cases a workflow definition keeps beside it, as
//! `workflows/<dir>/tests/<case>.toml`, and how one runs.
//!
//! ```toml
//! description = "..."
//! live = false                # optional, default false
//! [inputs]
//! goal = "Add a greeting"
//! [repo]
//! fixture = "fixtures/small"  # a folder under tests/, copied to a scratch git repository
//! [script.review]             # agent nodes are scripted unless the case says live
//! results = [ { verdict = "fix_first" }, { verdict = "ship" } ]
//! [expect]
//! end = "succeeded"           # succeeded | failed | halted
//! reached = ["merge"]         # test-mode refusals that must be recorded
//! ```
//!
//! A case runs as a project-subject run in test mode ([`run_case`]): a fresh run tree of a scratch
//! git repository holding a copy of the fixture, with no branch to merge into, its definition
//! read at the commit under test (the caller's [`StartContext::definition_commit`]), and each
//! scripted agent node finishing with its results and no process
//! ([`crate::runtime::Runtime::set_script`]). It passes when the run ends as `expect.end` says and
//! every refusal of `expect.reached` was recorded. A live case (`live = true`) runs its agents for
//! real and is skipped for a heal; a case whose program node cannot run in the OS sandbox gets no
//! verdict.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use bongos_project_repo::CommitId;
use bongos_workflow_model::definition::NodeKind;
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::{
    Definition, FailureReason, InputValue, LayerDirs, RunState, TestModeRefusal,
};
use serde::Deserialize;

use crate::lifecycle::{
    Lifecycle, RunStatus, RunTree, StartChecks, StartContext, StartRequest, StartSubject,
};
use crate::runtime::{Runner, Settlement};
use crate::worktrees::Git;

/// The folder of a definition that holds its cases (and their fixtures).
pub const TESTS_DIR: &str = "tests";

/// The branch of a case's scratch repository the run starts from.
pub const SCRATCH_BRANCH: &str = "main";

/// How a case's run must end.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedEnd {
    Succeeded,
    Failed,
    /// Halted, or held for a person (a gate, a question, a wait only a person clears).
    Halted,
}

impl ExpectedEnd {
    pub fn word(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Halted => "halted",
        }
    }
}

/// `[repo]`: the fixture the scratch repository starts with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseRepo {
    /// A folder under `tests/`.
    pub fixture: PathBuf,
}

/// `[script.<node>]`: the results the agent node's tries finish with, in order.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeScript {
    pub results: Vec<toml::Value>,
}

/// `[expect]`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Expect {
    pub end: ExpectedEnd,
    /// The `what` of each test-mode refusal the run must record.
    #[serde(default)]
    pub reached: Vec<String>,
}

/// One case file, `tests/<case>.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseFile {
    #[serde(default)]
    pub description: String,
    /// The agent nodes run for real; such a case is skipped for a heal.
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub inputs: BTreeMap<String, toml::Value>,
    #[serde(default)]
    pub repo: Option<CaseRepo>,
    #[serde(default)]
    pub script: BTreeMap<String, NodeScript>,
    pub expect: Expect,
}

impl CaseFile {
    /// Parses a case file's text.
    pub fn parse(text: &str) -> Result<Self, String> {
        toml::from_str(text).map_err(|error| error.message().to_string())
    }

    /// Every problem of the case against `definition`, in plain words: a script of a node that is
    /// not an agent node of it, an agent node a case that is not live leaves unscripted, an input
    /// it does not declare or of a type no input has, a fixture that is not a relative path
    /// inside `tests/`, an empty `expect.reached` entry.
    pub fn validate(&self, definition: &Definition) -> Vec<String> {
        let mut problems = Vec::new();
        let agents: Vec<&str> = definition
            .nodes
            .iter()
            .filter(|node| node.kind.value == NodeKind::Agent)
            .map(|node| node.name.as_str())
            .collect();
        for node in self.script.keys() {
            if !agents.contains(&node.as_str()) {
                problems.push(format!(
                    "script.{node}: the workflow has no agent node '{node}'"
                ));
            }
        }
        if !self.live {
            for agent in &agents {
                if !self.script.contains_key(*agent) {
                    problems.push(format!(
                        "agent node '{agent}' has no script; script it or set live = true"
                    ));
                }
            }
        }
        for (name, value) in &self.inputs {
            if !definition.inputs.iter().any(|input| &input.name == name) {
                problems.push(format!(
                    "inputs.{name}: the workflow declares no such input"
                ));
            }
            if input_value(value).is_none() {
                problems.push(format!(
                    "inputs.{name}: a value is text, a list of text or true/false"
                ));
            }
        }
        if let Some(repo) = &self.repo
            && !is_inside(&repo.fixture)
        {
            problems.push(format!(
                "repo.fixture '{}' must be a relative path inside tests/",
                repo.fixture.display()
            ));
        }
        if self
            .expect
            .reached
            .iter()
            .any(|what| what.trim().is_empty())
        {
            problems.push("expect.reached has an empty entry".to_string());
        }
        problems
    }

    /// The case's inputs as start overrides; a value of no input type is left out
    /// ([`CaseFile::validate`] reports it).
    pub fn overrides(&self) -> BTreeMap<String, InputValue> {
        self.inputs
            .iter()
            .filter_map(|(name, value)| Some((name.clone(), input_value(value)?)))
            .collect()
    }
}

fn input_value(value: &toml::Value) -> Option<InputValue> {
    match value {
        toml::Value::String(text) => Some(InputValue::Text(text.clone())),
        toml::Value::Boolean(value) => Some(InputValue::Bool(*value)),
        toml::Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .map(InputValue::List),
        _ => None,
    }
}

/// Whether `path` is relative and never leaves the folder it is read in.
fn is_inside(path: &Path) -> bool {
    !path.as_os_str().is_empty()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

/// One case found beside a definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Case {
    /// The file's stem.
    pub name: String,
    pub path: PathBuf,
    /// The parsed file, or why it does not parse.
    pub file: Result<CaseFile, String>,
}

/// The cases of one definition.
#[derive(Debug, Clone, PartialEq)]
pub enum Discovery {
    /// The definition has no `tests/` folder.
    Untested,
    /// The cases of its `tests/` folder, by name (possibly none).
    Cases(Vec<Case>),
}

/// The cases of the definition in `definition_dir`: every `tests/*.toml`, in name order. A
/// definition with no `tests/` folder is [`Discovery::Untested`].
pub fn discover(definition_dir: &Path) -> Discovery {
    let dir = definition_dir.join(TESTS_DIR);
    let Ok(entries) = fs::read_dir(&dir) else {
        return Discovery::Untested;
    };
    let mut cases: Vec<Case> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "toml"))
        .filter_map(|path| {
            let name = path.file_stem()?.to_string_lossy().into_owned();
            let file = fs::read_to_string(&path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))
                .and_then(|text| CaseFile::parse(&text));
            Some(Case { name, path, file })
        })
        .collect();
    cases.sort_by(|a, b| a.name.cmp(&b.name));
    Discovery::Cases(cases)
}

/// What came of a case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseVerdict {
    Passed,
    Failed,
    /// Not run: a live case run for a heal. Counted neither passed nor failed.
    Skipped,
    /// Run, but nothing can be concluded (a program node cannot run in the OS sandbox, the
    /// scratch repository could not be made, the caller gave up waiting). Counted neither passed
    /// nor failed.
    NoVerdict,
}

/// The outcome of [`run_case`].
#[derive(Debug, Clone, PartialEq)]
pub struct CaseOutcome {
    pub verdict: CaseVerdict,
    /// `verdict == Passed`.
    pub passed: bool,
    /// Why it did not pass (the mismatch, the skip, the missing verdict); empty when it passed.
    pub why: String,
    /// The refusals the run recorded, in log order.
    pub refusals: Vec<TestModeRefusal>,
    /// What the run cost (live agents only; scripted nodes cost nothing).
    pub cost: f64,
    /// The case's run, once started.
    pub run: Option<String>,
}

impl CaseOutcome {
    fn new(verdict: CaseVerdict, why: impl Into<String>) -> Self {
        Self {
            verdict,
            passed: verdict == CaseVerdict::Passed,
            why: why.into(),
            refusals: Vec::new(),
            cost: 0.0,
            run: None,
        }
    }
}

/// Where and how a case runs.
pub struct CaseRun<'a> {
    /// The project the run is a project-subject run of.
    pub project_id: String,
    /// The workflow under test.
    pub workflow: String,
    /// The definition's folder, whose `tests/` holds the case's fixture.
    pub definition_dir: &'a Path,
    /// The layers to read the workflow from, read at the commit under test.
    pub dirs: &'a LayerDirs,
    /// The start context; its `definition_commit` is the commit under test.
    pub context: &'a StartContext<'a>,
    /// A directory of the caller's the scratch repository is made in (`<scratch>/repo`).
    pub scratch: &'a Path,
    /// Who the run is started by.
    pub started_by: StartedBy,
    /// The case runs for a heal: a live case is skipped.
    pub for_heal: bool,
}

/// Runs `case` in `lifecycle` and judges it. A case [`CaseFile::validate`] finds problems with
/// against its definition fails with them and starts nothing.
///
/// The lifecycle should be one of the case's own: a success end held for settling
/// ([`Lifecycle::take_settling`]) is settled here as succeeded, merging nothing. The run is ticked
/// until it ends or waits on a person; whenever a tick changes nothing `wait` is called (to let a
/// live process get on), and when it returns `false` the case gets no verdict.
pub fn run_case<R: Runner>(
    lifecycle: &mut Lifecycle<R>,
    case: &CaseFile,
    run: &CaseRun<'_>,
    wait: &mut dyn FnMut() -> bool,
) -> CaseOutcome {
    // A case that does not fit its definition never runs: an unscripted agent node of a case
    // that is not live would run for real.
    let definition = crate::definitions::find_definition(run.dirs, Some(&run.workflow))
        .map_err(|error| error.to_string())
        .and_then(|resolved| crate::lifecycle::read_definition(&resolved.dir));
    let problems = match definition {
        Ok(definition) => case.validate(&definition),
        Err(why) => vec![format!("the workflow could not be read: {why}")],
    };
    if !problems.is_empty() {
        return CaseOutcome::new(
            CaseVerdict::Failed,
            format!("the case is invalid: {}", problems.join("; ")),
        );
    }
    if case.live && run.for_heal {
        return CaseOutcome::new(CaseVerdict::Skipped, "a live case is not run for a heal");
    }
    let repo = match scratch_repo(run.definition_dir, case, run.scratch) {
        Ok(repo) => repo,
        Err(why) => return CaseOutcome::new(CaseVerdict::NoVerdict, why),
    };
    let request = StartRequest {
        subject: StartSubject::Project {
            id: run.project_id.clone(),
        },
        workflow: Some(run.workflow.clone()),
        overrides: case.overrides(),
        started_by: run.started_by,
        tree: RunTree::Fresh {
            repo: Some(repo),
            base: Some(SCRATCH_BRANCH.to_string()),
            merge_into: None,
        },
        definition_commit: run.context.definition_commit.clone().map(CommitId),
        test_mode: true,
        ..StartRequest::project(run.project_id.clone())
    };
    let id = match lifecycle.start(request, run.dirs, run.context) {
        Ok(id) => id,
        Err(refusal) => {
            return CaseOutcome::new(
                CaseVerdict::Failed,
                format!("the run did not start: {refusal}"),
            );
        }
    };
    {
        let runtime = lifecycle.runtime_mut();
        runtime.set_test_mode(&id, true);
        for (node, script) in &case.script {
            let results = script
                .results
                .iter()
                .map(|value| serde_json::to_value(value).unwrap_or_default())
                .collect();
            runtime.set_script(&id, node, results);
        }
    }
    loop {
        let changed = lifecycle.tick();
        let settling = lifecycle.take_settling();
        let mut settled = false;
        for held in settling {
            if let Err(refusal) = lifecycle.settle(&held, Settlement::Succeed) {
                log::warn!("workflows: could not settle test run {held}: {refusal}");
            }
            settled = true;
        }
        let Some(status) = lifecycle.status(&id) else {
            return CaseOutcome {
                run: Some(id),
                ..CaseOutcome::new(CaseVerdict::NoVerdict, "the run was dropped")
            };
        };
        if !status.progresses_alone() {
            break;
        }
        if !changed && !settled && !wait() {
            let mut outcome = judge_state(case, lifecycle.state(&id).as_ref(), None);
            outcome.verdict = CaseVerdict::NoVerdict;
            outcome.passed = false;
            outcome.why = "gave up waiting for the run to end".to_string();
            outcome.run = Some(id);
            return outcome;
        }
    }
    let status = lifecycle.status(&id);
    let mut outcome = judge_state(case, lifecycle.state(&id).as_ref(), status);
    outcome.run = Some(id);
    outcome
}

/// One case to run on a [`CaseBench`]: [`CaseRun`] with owned parts.
#[derive(Debug, Clone)]
pub struct BenchCase {
    pub project_id: String,
    pub workflow: String,
    pub definition_dir: PathBuf,
    pub dirs: LayerDirs,
    /// The commit under test, recorded by the run when the workflow is in the project layer.
    pub definition_commit: Option<String>,
    /// A fresh directory the case's scratch repository is made in.
    pub scratch: PathBuf,
    pub started_by: StartedBy,
    pub for_heal: bool,
}

/// What the cases of `workflow: run tests` and of a heal's check run on in the app: a lifecycle
/// of their own (so [`run_case`] settles only their runs), driving the app's runner over a copy
/// of the engine's runner inputs in which every run the bench starts gets the extra policy rules
/// the app's sources add to a test run, the work tree and start checks of the app, and the
/// engine's runs, so a case that counts toward `max_concurrent_runs` waits for a free slot there.
/// Made by [`crate::WorkflowEngine::case_bench`]; run off the main thread.
pub struct CaseBench {
    pub(crate) lifecycle: Lifecycle<crate::EngineRunner>,
    pub(crate) checks: Box<dyn StartChecks + Send>,
    pub(crate) tree: std::sync::Arc<bongos_work_model::store::WorkTree>,
    pub(crate) engine_runs: Option<crate::SharedLifecycle>,
}

impl CaseBench {
    /// Runs `case` as `run` says ([`run_case`]). A case that counts toward `max_concurrent_runs`
    /// waits, calling `wait`, while the engine's hand-started runs fill every slot; when `wait`
    /// returns `false` first, the case gets no verdict and starts nothing.
    pub fn run(
        &mut self,
        case: &CaseFile,
        run: &BenchCase,
        wait: &mut dyn FnMut() -> bool,
    ) -> CaseOutcome {
        // The slot is held until the case ends, however it ends, so a hand-started run is not
        // admitted past the cap while the case runs in the bench's own lifecycle.
        let _slot = if run.started_by.counts_toward_run_limit() {
            loop {
                if let Some(slot) = self.take_slot() {
                    break Some(slot);
                }
                if !wait() {
                    return CaseOutcome::new(
                        CaseVerdict::NoVerdict,
                        "every slot for a hand-started run stayed taken",
                    );
                }
            }
        } else {
            None
        };
        let checks = CaseChecks {
            inner: self.checks.as_ref(),
            live: case.live,
        };
        let context = StartContext {
            tree: &self.tree,
            active_run: None,
            checks: &checks,
            definition_commit: run.definition_commit.clone(),
            definitions: None,
            repos: Vec::new(),
        };
        run_case(
            &mut self.lifecycle,
            case,
            &CaseRun {
                project_id: run.project_id.clone(),
                workflow: run.workflow.clone(),
                definition_dir: &run.definition_dir,
                dirs: &run.dirs,
                context: &context,
                scratch: &run.scratch,
                started_by: run.started_by,
                for_heal: run.for_heal,
            },
            wait,
        )
    }

    /// Takes a run slot in the engine's runtime when it admits a hand-started run (always
    /// when the bench has no engine runs); `None` while the cap is full.
    fn take_slot(&self) -> Option<CaseSlot> {
        let Some(runs) = &self.engine_runs else {
            return Some(CaseSlot(None));
        };
        let mut lifecycle = runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !lifecycle.runtime().admits_hand_started() {
            return None;
        }
        lifecycle.runtime_mut().take_case_slot();
        Some(CaseSlot(Some(runs.clone())))
    }

    /// The bench's lifecycle (tests).
    pub fn lifecycle(&self) -> &Lifecycle<crate::EngineRunner> {
        &self.lifecycle
    }
}

/// A run slot of the engine's runtime held by a case, released on drop.
struct CaseSlot(Option<crate::SharedLifecycle>);

impl Drop for CaseSlot {
    fn drop(&mut self) {
        if let Some(runs) = &self.0 {
            runs.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .runtime_mut()
                .release_case_slot();
        }
    }
}

/// The start checks of a case: the app's, except that a case that is not live needs no agent CLI
/// and no MCP server, since every agent node of it is scripted ([`CaseFile::validate`]) and runs no process.
struct CaseChecks<'a> {
    inner: &'a dyn StartChecks,
    live: bool,
}

impl StartChecks for CaseChecks<'_> {
    fn agent(&self, kind: bongos_workflow_model::definition::AgentKind) -> Result<(), String> {
        if self.live {
            self.inner.agent(kind)
        } else {
            Ok(())
        }
    }

    fn interpreter(&self) -> Result<(), String> {
        self.inner.interpreter()
    }

    fn mcp_servers(
        &self,
        kind: bongos_workflow_model::definition::AgentKind,
    ) -> Option<std::collections::BTreeSet<String>> {
        // `None` skips the check: a scripted node starts no CLI to have servers.
        self.live.then(|| self.inner.mcp_servers(kind)).flatten()
    }

    fn validation(&self) -> bongos_workflow_model::validate::ValidationContext {
        self.inner.validation()
    }

    fn mcp_exclude(&self) -> Vec<String> {
        self.inner.mcp_exclude()
    }

    fn merge_method(
        &self,
        tree: &bongos_work_model::store::WorkTree,
        task_id: &str,
    ) -> Option<String> {
        self.inner.merge_method(tree, task_id)
    }
}

/// The runner of a [`CaseBench`]: the app's runner, over inputs of the bench's own in which each
/// run gets `extra` as its extra policy rules when it is bound (before any of its nodes starts).
pub(crate) struct BenchRunner {
    pub(crate) inner: crate::EngineRunner,
    pub(crate) inputs: crate::dispatch::RunnerInputs,
    pub(crate) extra: crate::tool_policy::ExtraRunPolicy,
}

impl crate::runtime::Runner for BenchRunner {
    fn start(
        &mut self,
        run: &str,
        definition: &Definition,
        key: &bongos_workflow_model::NodeKey,
        try_number: u32,
    ) -> Result<crate::process::ProcessRecord, bongos_workflow_model::Failure> {
        self.inner.start(run, definition, key, try_number)
    }

    fn bind(&mut self, run: &str, binding: crate::runtime::RunBinding) {
        let mut snapshot = self.inputs.snapshot();
        snapshot.extra_policy.sources = true;
        snapshot
            .extra_policy
            .runs
            .insert(run.to_string(), self.extra.clone());
        self.inputs.set(snapshot);
        self.inner.bind(run, binding);
    }

    fn unbind(&mut self, run: &str) {
        self.inner.unbind(run);
    }

    fn unsandboxed_mode(&self, run: &str) -> bongos_workflow_model::unsandboxed::Mode {
        self.inner.unsandboxed_mode(run)
    }

    fn route(
        &mut self,
        run: &str,
        definition: &Definition,
        key: &bongos_workflow_model::NodeKey,
        state: &RunState,
    ) -> Option<bongos_workflow_model::record::RoutedTry> {
        self.inner.route(run, definition, key, state)
    }

    fn start_node(
        &mut self,
        node: crate::runtime::NodeStart<'_>,
    ) -> Result<crate::process::ProcessRecord, bongos_workflow_model::Failure> {
        self.inner.start_node(node)
    }

    fn can_resume(&self, definition: &Definition, key: &bongos_workflow_model::NodeKey) -> bool {
        self.inner.can_resume(definition, key)
    }

    fn deletions(
        &mut self,
        run: &str,
        key: &bongos_workflow_model::NodeKey,
    ) -> Option<crate::reports::Deletions> {
        self.inner.deletions(run, key)
    }

    fn policy_stop(
        &mut self,
        run: &str,
        key: &bongos_workflow_model::NodeKey,
        try_number: u32,
    ) -> Option<String> {
        self.inner.policy_stop(run, key, try_number)
    }

    fn policy_proof(
        &mut self,
        run: &str,
        key: &bongos_workflow_model::NodeKey,
        try_number: u32,
        start: Option<&bongos_unattended_model::enforcement::PolicyStart>,
    ) -> Option<bongos_unattended_model::enforcement::Proof> {
        self.inner.policy_proof(run, key, try_number, start)
    }

    fn start_process(
        &mut self,
        run: &str,
        key: &bongos_workflow_model::NodeKey,
        try_number: u32,
        request: &crate::runtime::ProcessRequest,
    ) -> Result<crate::process::ProcessRecord, bongos_workflow_model::Failure> {
        self.inner.start_process(run, key, try_number, request)
    }

    fn poll(&mut self) -> Vec<crate::runtime::Finish> {
        self.inner.poll()
    }

    fn stop(&mut self, tries: &[(String, bongos_workflow_model::NodeKey)]) {
        self.inner.stop(tries);
    }

    fn merge_branch(
        &mut self,
        run: &str,
        join: &str,
        branch: &bongos_workflow_model::scheduler::Branch,
    ) -> Result<String, bongos_workflow_model::Failure> {
        self.inner.merge_branch(run, join, branch)
    }
}

/// Judges a case's run from its state and status.
fn judge_state(
    case: &CaseFile,
    state: Option<&RunState>,
    status: Option<RunStatus>,
) -> CaseOutcome {
    let Some(state) = state else {
        return CaseOutcome::new(CaseVerdict::NoVerdict, "the run has no state");
    };
    let with_run = |outcome: CaseOutcome| CaseOutcome {
        refusals: state.test_mode_refusals.clone(),
        cost: state.cost_usd,
        ..outcome
    };
    // A program that cannot run in the sandbox says nothing about the workflow.
    if let Some(failure) = state
        .finished
        .iter()
        .filter_map(|finished| finished.failure.as_ref())
        .chain(state.held.values())
        .find(|failure| {
            matches!(
                failure.reason,
                FailureReason::SandboxRefused | FailureReason::SandboxRequired
            )
        })
    {
        let node = failure
            .node
            .as_ref()
            .map_or_else(String::new, |key| format!(" {}", key.node));
        return with_run(CaseOutcome::new(
            CaseVerdict::NoVerdict,
            format!("program node{node} cannot run in the OS sandbox"),
        ));
    }
    let end = match status.unwrap_or_else(|| RunStatus::of(state)) {
        RunStatus::Succeeded => ExpectedEnd::Succeeded,
        RunStatus::Failed => ExpectedEnd::Failed,
        _ => ExpectedEnd::Halted,
    };
    let mut why = Vec::new();
    if end != case.expect.end {
        why.push(format!(
            "expected end {}, run ended {}",
            case.expect.end.word(),
            end.word()
        ));
    }
    for what in &case.expect.reached {
        if !state
            .test_mode_refusals
            .iter()
            .any(|refusal| &refusal.what == what)
        {
            why.push(format!("required refusal {what} not recorded"));
        }
    }
    let verdict = if why.is_empty() {
        CaseVerdict::Passed
    } else {
        CaseVerdict::Failed
    };
    with_run(CaseOutcome::new(verdict, why.join("; ")))
}

/// Makes `<scratch>/repo`: a new git repository on [`SCRATCH_BRANCH`] holding a copy of the
/// case's fixture (none: an empty one) in one commit. Git runs with no system or global
/// configuration.
pub fn scratch_repo(
    definition_dir: &Path,
    case: &CaseFile,
    scratch: &Path,
) -> Result<PathBuf, String> {
    let repo = scratch.join("repo");
    if repo.exists() {
        return Err(format!("{} already exists", repo.display()));
    }
    fs::create_dir_all(&repo)
        .map_err(|error| format!("cannot make {}: {error}", repo.display()))?;
    if let Some(fixture) = &case.repo {
        if !is_inside(&fixture.fixture) {
            return Err(format!(
                "repo.fixture '{}' is not inside tests/",
                fixture.fixture.display()
            ));
        }
        let from = definition_dir.join(TESTS_DIR).join(&fixture.fixture);
        if !from.is_dir() {
            return Err(format!("the fixture {} is not a folder", from.display()));
        }
        copy_tree(&from, &repo)?;
    }
    let git = Git::new("git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "bongos workflow test")
        .env("GIT_AUTHOR_EMAIL", "workflow-test@bongos.invalid")
        .env("GIT_COMMITTER_NAME", "bongos workflow test")
        .env("GIT_COMMITTER_EMAIL", "workflow-test@bongos.invalid");
    let git = |args: &[&str]| -> Result<(), String> {
        futures::executor::block_on(git.run(&repo, args))
            .map(drop)
            .map_err(|error| error.to_string())
    };
    git(&["init", "-q", "-b", SCRATCH_BRANCH])?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "--allow-empty", "-m", "fixture"])?;
    Ok(repo)
}

/// Copies the files and folders under `from` into `to` (symbolic links are not followed or
/// copied).
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let entries =
        fs::read_dir(from).map_err(|error| format!("cannot read {}: {error}", from.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read {}: {error}", from.display()))?;
        let kind = entry
            .file_type()
            .map_err(|error| format!("cannot read {}: {error}", entry.path().display()))?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            fs::create_dir_all(&target)
                .map_err(|error| format!("cannot make {}: {error}", target.display()))?;
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(entry.path(), &target)
                .map_err(|error| format!("cannot copy to {}: {error}", target.display()))?;
        }
    }
    Ok(())
}
