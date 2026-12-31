//! The `heal-check` built-in: its verdict through the program-node interface, and the checks it
//! runs on the working copy.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_supervision_model::FileSet;
use bongos_supervision_model::heal_run::{
    CaseReport, CaseVerdict, CheckOutput, CheckVerdict, TestsReport,
};
use bongos_supervision_model::protected::ProtectedSection;
use bongos_workflow::builtin_nodes::{BuiltinNode, BuiltinStart};
use bongos_workflow_model::unsandboxed::{Mode, Permit};
use bongos_workflow_model::{FailureReason, NodeKey, RunState};

use crate::core::heal_error::HealError;
use crate::heal::heal_check::*;
use crate::test_support::FakeEngine;

const WORKFLOW: &str = "workflows/build/workflow.toml";
const DEFINITION: &str =
    "schema = 1\nname = \"build\"\n[nodes.work]\nkind = \"agent\"\nmax_turns = 10\n";

struct Work {
    change: FileSet,
    tests: TestsReport,
    validated: Mutex<Vec<String>>,
    tested: Mutex<Vec<String>>,
}

impl Work {
    fn new(workflow: &str, tests: TestsReport) -> Arc<Self> {
        Arc::new(Self {
            change: FileSet::new([
                (WORKFLOW, workflow),
                ("workflows/build/work.md", "Name the output `summary`."),
                ("workflows/other/notes.md", "unchanged"),
            ]),
            tests,
            validated: Mutex::new(Vec::new()),
            tested: Mutex::new(Vec::new()),
        })
    }
}

impl Work {
    fn context() -> Result<CheckContext, HealError> {
        Ok(CheckContext {
            section: ProtectedSection::new(None).unwrap(),
            healed: Some("build".into()),
            routing_table: None,
            shared: Vec::new(),
        })
    }

    fn commit(&self) -> Result<CheckTrees, HealError> {
        Ok(CheckTrees {
            commit: "c1".into(),
            master: FileSet::new([
                (WORKFLOW, DEFINITION),
                ("workflows/build/work.md", "Write it."),
                ("workflows/other/notes.md", "unchanged"),
            ]),
            change: self.change.clone(),
        })
    }

    fn validate(&self, dir: &str) -> Vec<String> {
        self.validated.lock().unwrap().push(dir.into());
        Vec::new()
    }

    fn tests(&self, commit: &str, dir: &str) -> TestsReport {
        self.tested.lock().unwrap().push(format!("{dir}@{commit}"));
        self.tests.clone()
    }

    /// The shared engine fake, whose check methods answer through this work.
    fn engine(self: &Arc<Self>) -> Arc<FakeEngine> {
        let engine = Arc::new(FakeEngine::default());
        let (commits, validates, tests) = (self.clone(), self.clone(), self.clone());
        engine.hook(|hooks| {
            hooks.check_copy = Some(Arc::new(|run| {
                (run == "heal-run").then(|| PathBuf::from("/copy"))
            }));
            hooks.check_context = Some(Arc::new(|_, _| Work::context()));
            hooks.commit_check = Some(Arc::new(move |_, _| commits.commit()));
            hooks.validate_copy = Some(Arc::new(move |_, dir| validates.validate(dir)));
            hooks.check_tests = Some(Arc::new(move |_, _, commit, dir| tests.tests(commit, dir)));
        });
        engine
    }
}

fn passed() -> TestsReport {
    TestsReport::Cases(vec![CaseReport {
        name: "greets".into(),
        verdict: CaseVerdict::Passed,
        why: String::new(),
        refusals: vec!["merge".into()],
    }])
}

/// A node whose tries run when the test says.
fn node(work: Arc<Work>) -> (HealCheckNode, Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>) {
    let jobs: Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>> = Arc::default();
    let queued = jobs.clone();
    let node = HealCheckNode::with_spawn(
        work.engine(),
        Arc::new(move |job| queued.lock().unwrap().push(job)),
    );
    (node, jobs)
}

fn start(node: &HealCheckNode, run: &str) -> Result<(), bongos_workflow_model::Failure> {
    let definition = bongos_workflow_model::parse(
        "schema = 1\nname = \"heal\"\nstart = \"check\"\n[nodes.check]\nkind = \"program\"\nuse = \"heal-check\"\nroutes = [{ to = \"done\" }]\n[ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    node.start(BuiltinStart {
        run,
        definition: &definition,
        state: &RunState::default(),
        key: &NodeKey::new("check", 1),
        try_number: 1,
        binding: None,
        facts: bongos_workflow::RunFacts::default(),
        permit: Permit::Refuse,
        mode: Mode::default(),
        unattended_approvals: false,
    })
}

fn run_jobs(jobs: &Mutex<Vec<Box<dyn FnOnce() + Send>>>) {
    for job in std::mem::take(&mut *jobs.lock().unwrap()) {
        job();
    }
}

#[test]
fn heal_check_node_validates_the_changed_workflow_and_runs_its_tests_on_the_commit() {
    let work = Work::new(DEFINITION, passed());
    let (node, jobs) = node(work.clone());
    start(&node, "heal-run").unwrap();
    assert!(node.poll().is_empty(), "nothing ends before the try ran");
    run_jobs(&jobs);
    let finishes = node.poll();
    assert_eq!(finishes.len(), 1);
    let output = CheckOutput::from_result(finishes[0].outcome.as_ref().unwrap()).unwrap();
    assert_eq!(output.verdict, CheckVerdict::Pass);
    assert!(!output.untested);
    assert_eq!(output.refusals, vec!["merge".to_string()]);
    assert_eq!(*work.validated.lock().unwrap(), vec!["build".to_string()]);
    assert_eq!(*work.tested.lock().unwrap(), vec!["build@c1".to_string()]);
}

#[test]
fn heal_check_node_reports_protected_without_running_tests() {
    let raised = DEFINITION.replace("max_turns = 10", "max_turns = 40");
    let work = Work::new(&raised, passed());
    let output = run_check(work.engine().as_ref(), "heal-run", Path::new("/copy")).unwrap();
    assert_eq!(output.verdict, CheckVerdict::Protected);
    assert!(work.tested.lock().unwrap().is_empty());
}

#[test]
fn heal_check_node_never_reports_a_stopped_try() {
    let (node, jobs) = node(Work::new(DEFINITION, passed()));
    start(&node, "heal-run").unwrap();
    node.stop(&[("heal-run".into(), NodeKey::new("check", 1))]);
    run_jobs(&jobs);
    assert!(node.poll().is_empty());
}

#[test]
fn heal_check_node_fails_a_try_with_no_working_copy() {
    let (node, _jobs) = node(Work::new(DEFINITION, passed()));
    let failure = start(&node, "other-run").unwrap_err();
    assert_eq!(failure.reason, FailureReason::WorktreeUnavailable);
}

#[test]
fn heal_check_validate_in_copy_reports_a_broken_definition() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("definitions/workflows/build");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("workflow.toml"),
        "schema = 1\nname = \"build\"\nstart = \"missing\"\n[ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    let problems = validate_in_copy(temp.path(), "build", None);
    assert!(!problems.is_empty());
    assert!(problems[0].starts_with("workflows/build"), "{problems:?}");
}

const NEEDS_DEFINITION: &str = "schema = 1\nname = \"build\"\nstart = \"work\"\n\n[nodes.work]\nkind = \"agent\"\nprompt = \"p\"\nneeds = [\"m\"]\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"done\" }]\n\n[ends.done]\nkind = \"success\"\n";

#[test]
fn heal_check_validate_in_copy_takes_needs_only_with_a_declared_rule() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().join("definitions/workflows/build");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("workflow.toml"), NEEDS_DEFINITION).unwrap();
    std::fs::write(dir.join("p"), "Work.").unwrap();
    let declared: bongos_workflow_model::NodeKeyRule = Arc::new(|_| Vec::new());
    assert_eq!(
        validate_in_copy(temp.path(), "build", Some(declared)),
        Vec::<String>::new()
    );
    let refused = validate_in_copy(temp.path(), "build", None);
    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refused[0].ends_with(bongos_workflow::NEEDS_NOT_AVAILABLE),
        "{refused:?}"
    );
}
