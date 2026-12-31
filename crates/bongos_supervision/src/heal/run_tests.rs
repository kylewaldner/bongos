//! Running a workflow's tests in the app, for `workflow: run tests` and for a heal's check: the
//! cases of `workflows/<dir>/tests/` ([`bongos_workflow::workflow_tests::discover`]), each run
//! in test mode on a case bench ([`bongos_workflow::workflow_tests::CaseBench`]) with a scratch
//! repository of its own and the definition read from the folder under test, one after another,
//! off the main thread.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bongos_supervision_model::heal_run::{self, CaseReport, TestsReport};
use bongos_workflow::workflow_tests::{
    BenchCase, Case, CaseBench, CaseOutcome, CaseVerdict, Discovery,
};
use bongos_workflow_model::LayerDirs;
use bongos_workflow_model::definition::NodeKind;
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::record::StartedBy;

/// How long a case may take before it gets no verdict.
pub(crate) const CASE_DEADLINE: Duration = Duration::from_secs(600);

/// How often a waiting case looks again.
const WAIT_STEP: Duration = Duration::from_millis(200);

/// The workflow whose tests are run.
#[derive(Debug, Clone)]
pub struct TestsTarget {
    /// The name in its `workflow.toml`.
    pub workflow: String,
    /// Its folder, whose `tests/` holds the cases.
    pub definition_dir: PathBuf,
    /// The layers it is read from: the folder holding it is the project layer.
    pub dirs: LayerDirs,
    pub definition_commit: Option<String>,
    pub project_id: String,
    /// Its agent nodes, whose extra policy rules the bench reads.
    pub agent_nodes: Vec<String>,
}

impl TestsTarget {
    /// The workflow in `definition_dir`, read over the shipped and profile layers of `base`.
    pub fn read(
        definition_dir: &Path,
        project_id: String,
        definition_commit: Option<String>,
        base: &LayerDirs,
    ) -> Result<Self, String> {
        let file = definition_dir.join(DEFINITION_FILE);
        let text = std::fs::read_to_string(&file)
            .map_err(|error| format!("cannot read {}: {error}", file.display()))?;
        let definition = bongos_workflow_model::parse(&text).map_err(|error| {
            format!("{} line {}: {}", file.display(), error.line, error.message)
        })?;
        let agent_nodes = definition
            .nodes
            .iter()
            .filter(|node| node.kind.value == NodeKind::Agent)
            .map(|node| node.name.clone())
            .collect();
        Ok(Self {
            workflow: definition.name,
            definition_dir: definition_dir.to_path_buf(),
            dirs: LayerDirs {
                shipped: base.shipped.clone(),
                profile: base.profile.clone(),
                project: definition_dir.parent().map(Path::to_path_buf),
            },
            definition_commit,
            project_id,
            agent_nodes,
        })
    }
}

/// The folder of the workflow definition `path` is in (or is): the nearest folder at or above it
/// holding a `workflow.toml`.
pub fn definition_dir_of(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|dir| dir.join(DEFINITION_FILE).is_file())
        .map(Path::to_path_buf)
}

/// One case and what came of it; `outcome` is `Err` for a case file that does not parse.
#[derive(Debug, Clone)]
pub struct CaseResult {
    pub name: String,
    pub outcome: Result<CaseOutcome, String>,
}

impl CaseResult {
    fn verdict(&self) -> CaseVerdict {
        match &self.outcome {
            Ok(outcome) => outcome.verdict,
            Err(_) => CaseVerdict::Failed,
        }
    }

    fn why(&self) -> String {
        match &self.outcome {
            Ok(outcome) => outcome.why.clone(),
            Err(why) => format!("the case does not parse: {why}"),
        }
    }
}

/// A new folder for the scratch repositories of one run of a workflow's tests.
pub(crate) fn scratch_root() -> Result<PathBuf, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = paths::temp_dir().join("workflow-tests").join(format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("cannot make {}: {error}", dir.display()))?;
    Ok(dir)
}

/// A `wait` for [`CaseBench::run`] that steps [`WAIT_STEP`] at a time until [`CASE_DEADLINE`]
/// has passed since it was made.
pub(crate) fn deadline_wait() -> impl FnMut() -> bool {
    let deadline = Instant::now() + CASE_DEADLINE;
    move || {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(WAIT_STEP);
        true
    }
}

/// Runs every case of `cases` of `target` on `bench`, each in a folder of its own under
/// `scratch`, calling `wait` whenever a case waits. Blocks: call it off the main thread.
pub(crate) fn run_cases(
    bench: &mut CaseBench,
    target: &TestsTarget,
    cases: &[Case],
    started_by: StartedBy,
    for_heal: bool,
    scratch: &Path,
    wait: &mut dyn FnMut() -> bool,
) -> Vec<CaseResult> {
    cases
        .iter()
        .map(|case| {
            let outcome = case.file.clone().map(|file| {
                bench.run(
                    &file,
                    &BenchCase {
                        project_id: target.project_id.clone(),
                        workflow: target.workflow.clone(),
                        definition_dir: target.definition_dir.clone(),
                        dirs: target.dirs.clone(),
                        definition_commit: target.definition_commit.clone(),
                        scratch: scratch.join(&case.name),
                        started_by,
                        for_heal,
                    },
                    wait,
                )
            });
            CaseResult {
                name: case.name.clone(),
                outcome,
            }
        })
        .collect()
}

/// The cases of a discovery; `None` for a workflow with no `tests/` folder.
pub(crate) fn cases_of(discovery: Discovery) -> Option<Vec<Case>> {
    match discovery {
        Discovery::Untested => None,
        Discovery::Cases(cases) => Some(cases),
    }
}

fn verdict_word(verdict: CaseVerdict) -> &'static str {
    match verdict {
        CaseVerdict::Passed => "passed",
        CaseVerdict::Failed => "failed",
        CaseVerdict::Skipped => "skipped",
        CaseVerdict::NoVerdict => "no verdict",
    }
}

/// The one line that sums `results` up: "workflow <name>: 2 passed, 1 failed, 0 skipped, 0 with
/// no verdict"; "workflow <name> is untested" for `None`.
pub(crate) fn summary_line(workflow: &str, results: Option<&[CaseResult]>) -> String {
    let Some(results) = results else {
        return format!("workflow {workflow} is untested: it has no tests folder");
    };
    let count = |verdict| {
        results
            .iter()
            .filter(|result| result.verdict() == verdict)
            .count()
    };
    format!(
        "workflow {workflow}: {} passed, {} failed, {} skipped, {} with no verdict",
        count(CaseVerdict::Passed),
        count(CaseVerdict::Failed),
        count(CaseVerdict::Skipped),
        count(CaseVerdict::NoVerdict),
    )
}

/// The text of the results: the summary line, then one line per case ("  <case>: <verdict>",
/// with why it did not pass and the refusals it recorded).
pub fn report_text(workflow: &str, results: Option<&[CaseResult]>) -> String {
    let mut out = summary_line(workflow, results);
    out.push('\n');
    for result in results.unwrap_or_default() {
        out.push_str(&format!(
            "  {}: {}",
            result.name,
            verdict_word(result.verdict())
        ));
        let why = result.why();
        if !why.is_empty() {
            out.push_str(&format!(" ({why})"));
        }
        if let Ok(outcome) = &result.outcome
            && !outcome.refusals.is_empty()
        {
            let whats: Vec<&str> = outcome
                .refusals
                .iter()
                .map(|refusal| refusal.what.as_str())
                .collect();
            out.push_str(&format!("; refused: {}", whats.join(", ")));
        }
        out.push('\n');
    }
    out
}

/// The results as a heal's check reports them: a skipped case and a case with no verdict are
/// both "no verdict", a case that does not parse failed.
pub(crate) fn tests_report(results: Option<&[CaseResult]>) -> TestsReport {
    let Some(results) = results else {
        return TestsReport::Untested;
    };
    TestsReport::Cases(
        results
            .iter()
            .map(|result| CaseReport {
                name: result.name.clone(),
                verdict: match result.verdict() {
                    CaseVerdict::Passed => heal_run::CaseVerdict::Passed,
                    CaseVerdict::Failed => heal_run::CaseVerdict::Failed,
                    CaseVerdict::Skipped | CaseVerdict::NoVerdict => {
                        heal_run::CaseVerdict::NoVerdict
                    }
                },
                why: result.why(),
                refusals: result
                    .outcome
                    .as_ref()
                    .map(|outcome| {
                        outcome
                            .refusals
                            .iter()
                            .map(|refusal| refusal.what.clone())
                            .collect()
                    })
                    .unwrap_or_default(),
            })
            .collect(),
    )
}

/// The bench `target`'s cases run on, made on the main thread from the app's workflow engine, or
/// why there is none.
pub fn bench_for(
    target: &TestsTarget,
    started_by: StartedBy,
    cx: &mut gpui::App,
) -> Result<CaseBench, String> {
    let engine = cx
        .try_global::<bongos_workflow::WorkflowEngine>()
        .cloned()
        .ok_or_else(|| "workflows are off: turn on workflows.enabled to run tests".to_string())?;
    engine
        .case_bench(started_by, &target.agent_nodes, cx)
        .ok_or_else(|| "the work tree is not loaded yet: try again in a moment".to_string())
}

/// The base layers of the app's workflow engine (the shipped and profile folders), empty while
/// it is off.
pub fn engine_dirs(cx: &gpui::App) -> LayerDirs {
    cx.try_global::<bongos_workflow::WorkflowEngine>()
        .map(|engine| engine.dirs().clone())
        .unwrap_or_default()
}

/// Discovers and runs every case of `target` on `bench` in a new scratch folder, which is
/// removed after; `Ok(None)` for a workflow with no `tests/` folder. Blocks: call it off the main
/// thread.
pub fn run_all(
    bench: &mut CaseBench,
    target: &TestsTarget,
    started_by: StartedBy,
    for_heal: bool,
) -> Result<Option<Vec<CaseResult>>, String> {
    let discovery = bongos_workflow::workflow_tests::discover(&target.definition_dir);
    let Some(cases) = cases_of(discovery) else {
        return Ok(None);
    };
    let scratch = scratch_root()?;
    // Each case gets a deadline of its own ([`CASE_DEADLINE`]).
    let results = cases
        .chunks(1)
        .flat_map(|case| {
            let mut wait = deadline_wait();
            run_cases(
                bench, target, case, started_by, for_heal, &scratch, &mut wait,
            )
        })
        .collect();
    std::fs::remove_dir_all(&scratch).ok();
    Ok(Some(results))
}
