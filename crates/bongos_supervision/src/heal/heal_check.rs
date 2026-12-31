//! The `heal-check` built-in: the `check` node of the shipped `heal` workflow.
//!
//! It commits the heal's working copy, runs `workflow: validate` on every changed workflow with
//! the working copy as the project layer, runs the protected-section test (the heal's second
//! defense: a protected change goes to a proposal, never to review), then the healed workflow's
//! tests in test mode on that commit (live cases are skipped). Its result is
//! `{ verdict: pass | fail | protected, untested, review, problems, refusals }`, where `review`
//! says whether the change is reviewed one tier up.
//!
//! What needs the project and the engine (the commit, the trees, the test runs) is asked of the
//! engine port's check methods ([`EnginePort::check_context`] and the ones after it); the
//! decision is the model's pure [`evaluate`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_supervision_model::heal_run::{
    CheckInput, CheckOutput, ReviewRaising, TestsReport, changed_paths, evaluate,
};
use bongos_workflow::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use bongos_workflow::definitions::check_definition_in;
use bongos_workflow::runtime::Finish;
use bongos_workflow_model::{
    Failure, FailureReason, Layer, NodeKey, NodeKeyRule, Resolved, ValidationContext,
};
use gpui::App;

use crate::core::heal_error::HealError;
pub(crate) use crate::core::ports::{CheckContext, CheckTrees};
use crate::core::ports::EnginePort;
use crate::heal::heal_starter::WORKFLOWS_DIR;

/// The `use` name of the built-in.
pub(crate) const HEAL_CHECK: &str = "heal-check";

/// The errors `workflow: validate` reports for `workflows/<dir>` of the working copy `copy`,
/// with `needs` as the rule for a node's `needs`.
pub(crate) fn validate_in_copy(copy: &Path, dir: &str, needs: Option<NodeKeyRule>) -> Vec<String> {
    let resolved = Resolved {
        name: dir.to_string(),
        layer: Layer::Project,
        dir: copy.join(DEFINITIONS_DIR).join(WORKFLOWS_DIR).join(dir),
        overrides: Vec::new(),
    };
    let report = check_definition_in(
        &resolved,
        ValidationContext::default().with_needs(needs),
        |_, _| {},
    );
    let mut problems: Vec<String> = report
        .load_error
        .iter()
        .map(|error| format!("{WORKFLOWS_DIR}/{dir}: {error}"))
        .collect();
    problems.extend(
        report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.is_error())
            .map(|diagnostic| {
                format!(
                    "{WORKFLOWS_DIR}/{dir}/workflow.toml line {}: {}",
                    diagnostic.line, diagnostic.message
                )
            }),
    );
    problems
}

/// The workflow folders a change touches (`workflows/<dir>/...`), in order.
fn changed_workflows(paths: &[&str]) -> BTreeSet<String> {
    paths
        .iter()
        .filter_map(|path| {
            let rest = path.strip_prefix(WORKFLOWS_DIR)?.strip_prefix('/')?;
            let (dir, _) = rest.split_once('/')?;
            Some(dir.to_string())
        })
        .collect()
}

fn merge(reports: Vec<TestsReport>) -> Option<TestsReport> {
    if reports.is_empty() {
        return None;
    }
    let mut cases = Vec::new();
    for report in reports {
        if let TestsReport::Cases(more) = report {
            cases.extend(more);
        }
    }
    Some(if cases.is_empty() {
        TestsReport::Untested
    } else {
        TestsReport::Cases(cases)
    })
}

/// The check of heal run `run` in the working copy `copy`. An error is a failure of the try
/// (the copy could not be committed or the project read), not a verdict.
pub(crate) fn run_check(
    work: &dyn EnginePort,
    run: &str,
    copy: &Path,
) -> Result<CheckOutput, HealError> {
    let context = work.check_context(run, copy)?;
    let trees = work.commit_check(run, copy)?;
    let paths = changed_paths(&trees.master, &trees.change);
    let workflows = changed_workflows(&paths);
    let mut validation = Vec::new();
    for dir in &workflows {
        let file = format!("{WORKFLOWS_DIR}/{dir}/workflow.toml");
        if trees.change.get(&file).is_some() {
            validation.extend(work.validate_copy(copy, dir));
        }
    }
    let raising = ReviewRaising {
        routing_table: context.routing_table.as_deref(),
        shared: &context.shared,
    };
    let probe = CheckInput {
        master: &trees.master,
        change: &trees.change,
        section: &context.section,
        validation: Vec::new(),
        tests: None,
        raising,
    };
    let protected = !bongos_supervision_model::heal_run::protected_problems(&probe).is_empty();
    // Tests run only on a valid change that touches nothing protected.
    let tests = if protected || !validation.is_empty() {
        None
    } else {
        let mut dirs: BTreeSet<String> = context.healed.iter().cloned().collect();
        if dirs.is_empty() {
            dirs = workflows;
        }
        merge(
            dirs.iter()
                .map(|dir| work.check_tests(run, copy, &trees.commit, dir))
                .collect(),
        )
    };
    Ok(evaluate(CheckInput {
        validation,
        tests,
        ..probe
    }))
}

type Spawn = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;
type TryId = (String, NodeKey, u32);

#[derive(Default)]
struct Tries {
    running: BTreeSet<(String, NodeKey)>,
    ended: BTreeMap<(String, NodeKey), Finish>,
}

/// The built-in node. Each try runs on its own thread (or wherever `spawn` puts it).
pub(crate) struct HealCheckNode {
    work: Arc<dyn EnginePort>,
    spawn: Spawn,
    tries: Arc<Mutex<Tries>>,
}

impl HealCheckNode {
    pub fn new(work: Arc<dyn EnginePort>) -> Self {
        Self::with_spawn(
            work,
            Arc::new(|job| {
                if let Err(error) = std::thread::Builder::new()
                    .name("heal-check".into())
                    .spawn(job)
                {
                    log::error!("supervision: could not start a heal check: {error}");
                }
            }),
        )
    }

    /// With the place each try runs (a test runs it at once).
    pub fn with_spawn(work: Arc<dyn EnginePort>, spawn: Spawn) -> Self {
        Self {
            work,
            spawn,
            tries: Arc::default(),
        }
    }

    fn lock(tries: &Mutex<Tries>) -> std::sync::MutexGuard<'_, Tries> {
        tries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BuiltinNode for HealCheckNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let copy = start
            .binding
            .map(|binding| binding.worktree.path.clone())
            .or_else(|| self.work.check_copy(start.run))
            .ok_or_else(|| {
                Failure::new(
                    FailureReason::WorktreeUnavailable,
                    Some(start.key.clone()),
                    "the heal run has no working copy to check",
                )
            })?;
        let id: TryId = (start.run.to_string(), start.key.clone(), start.try_number);
        Self::lock(&self.tries)
            .running
            .insert((id.0.clone(), id.1.clone()));
        let work = self.work.clone();
        let tries = self.tries.clone();
        (self.spawn)(Box::new(move || {
            let (run, key, try_number) = id;
            let outcome = match run_check(work.as_ref(), &run, &copy) {
                Ok(output) => Ok(output.to_result()),
                Err(error) => Err(Failure::new(
                    FailureReason::ProgramExitedNonzero,
                    Some(key.clone()),
                    error.to_string(),
                )),
            };
            let finish = Finish {
                outcome,
                ..Finish::ok(
                    run.clone(),
                    key.clone(),
                    try_number,
                    serde_json::Value::Null,
                )
            };
            let mut tries = Self::lock(&tries);
            // A stopped try is never reported.
            if tries.running.remove(&(run.clone(), key.clone())) {
                tries.ended.insert((run, key), finish);
            }
        }));
        Ok(())
    }

    fn poll(&self) -> Vec<Finish> {
        std::mem::take(&mut Self::lock(&self.tries).ended)
            .into_values()
            .collect()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        let mut state = Self::lock(&self.tries);
        for id in tries {
            state.running.remove(id);
            state.ended.remove(id);
        }
    }
}

/// Registers `heal-check`, working through the engine port `work`.
pub(crate) fn register_heal_check(work: Arc<dyn EnginePort>, cx: &mut App) {
    BuiltinNodes::register(HEAL_CHECK, Arc::new(HealCheckNode::new(work)), cx);
}
