//! Tests of the runner seam: the context a runtime gives its runner (`bind`, `unbind`,
//! `start_node`) and the app runner's dispatch of nodes to their kinds. No process runs.

use std::sync::{Arc, Mutex};

use bongos_workflow_model::record::{Route, RoutedTry};
use bongos_workflow_model::{Definition, Failure, FailureReason, Limits, NodeKey, RunState, parse};
use tempfile::TempDir;

use crate::dispatch::{AppRunner, NodeKind, RunnerInputs, RunnerSnapshot};
use crate::lifecycle::StartChecks;
use crate::process::ProcessRecord;
use crate::runtime::{Finish, NodeStart, RunBinding, RunSpec, Runner, Runtime};
use crate::worktrees::{RunWorktree, TaskCheckout};

const SINGLE: &str = r#"
schema = 1
name = "single"
start = "work"

[nodes.work]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const MIXED: &str = r#"
schema = 1
name = "mixed"
start = "claude"

[nodes.claude]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "script" }]

[nodes.script]
kind = "program"
script = "run.py"
output = { summary = { type = "text" } }
routes = [{ to = "shipped" }]

[nodes.shipped]
kind = "program"
use = "ghost"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

fn definition(text: &str) -> Definition {
    parse(text).unwrap()
}

fn run_id(n: u32) -> String {
    format!("01890a5d-ac96-774b-bcce-b302{n:08x}")
}

pub(crate) fn binding(root: &std::path::Path, workflow: &str) -> RunBinding {
    RunBinding {
        workflow: workflow.to_string(),
        task_id: "task".to_string(),
        task_dir: root.join("task"),
        run_dir: root.join("task/runs/r"),
        attempt_dir: root.join("task/runs/r/attempts/1"),
        worktree: RunWorktree {
            run_dir: root.join("wt"),
            path: root.join("wt/tree"),
            branch: "branch-1".to_string(),
            git_dir: root.join("wt/git"),
        },
        checkout: TaskCheckout {
            slug: "task".to_string(),
            worktree: None,
            branch: None,
        },
        inputs: Vec::new(),
        setup: Default::default(),
    }
}

/// A runner that records the calls it gets, in order, in a shared log.
#[derive(Clone, Default)]
pub(crate) struct Recorder {
    pub log: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    pub fn lines(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn push(&self, line: String) {
        self.log.lock().unwrap().push(line);
    }
}

impl Runner for Recorder {
    fn start(
        &mut self,
        _run: &str,
        _definition: &Definition,
        key: &NodeKey,
        _try_number: u32,
    ) -> Result<ProcessRecord, Failure> {
        self.push(format!("start {}", key.node));
        Ok(ProcessRecord {
            pid: 1,
            start_time: 0,
        })
    }

    fn bind(&mut self, run: &str, binding: RunBinding) {
        self.push(format!("bind {run} {}", binding.worktree.path.display()));
    }

    fn unbind(&mut self, run: &str) {
        self.push(format!("unbind {run}"));
    }

    fn start_node(&mut self, node: NodeStart<'_>) -> Result<ProcessRecord, Failure> {
        let tree = node.binding.map_or("unbound".to_string(), |b| {
            b.worktree.path.display().to_string()
        });
        self.push(format!("start_node {} {tree}", node.key.node));
        Ok(ProcessRecord {
            pid: 1,
            start_time: 0,
        })
    }

    fn poll(&mut self) -> Vec<Finish> {
        Vec::new()
    }

    fn stop(&mut self, _tries: &[crate::supervisor::TryRef]) {}

    fn merge_branch(
        &mut self,
        _run: &str,
        _join: &str,
        _branch: &bongos_workflow_model::scheduler::Branch,
    ) -> Result<String, Failure> {
        Ok(String::new())
    }
}

fn spec(root: &std::path::Path, n: u32, text: &str) -> RunSpec {
    RunSpec {
        id: run_id(n),
        definition: definition(text),
        attempt_dir: root.join(format!("runs/{}/attempts/1", run_id(n))),
        loop_bound: 5,
    }
}

#[test]
fn a_bound_run_is_started_with_its_binding_after_the_bind_and_unbound_at_remove() {
    let temp = TempDir::new().unwrap();
    let recorder = Recorder::default();
    let mut runtime = Runtime::new(Limits::default(), recorder.clone());
    runtime.add(spec(temp.path(), 1, SINGLE)).unwrap();
    runtime.add(spec(temp.path(), 2, SINGLE)).unwrap();
    runtime.bind(&run_id(1), binding(temp.path(), "single"));
    runtime.tick();

    let lines = recorder.lines();
    let tree = temp.path().join("wt/tree");
    let bound = format!("bind {} {}", run_id(1), tree.display());
    assert_eq!(lines[0], bound);
    assert!(
        lines.contains(&format!("start_node work {}", tree.display())),
        "{lines:?}"
    );
    assert!(
        lines.contains(&"start_node work unbound".to_string()),
        "a run that was never bound starts with no binding: {lines:?}"
    );

    assert!(runtime.remove(&run_id(1)));
    assert_eq!(
        recorder.lines().last().unwrap(),
        &format!("unbind {}", run_id(1))
    );
}

#[test]
fn start_checks_give_the_default_validation_context() {
    struct Checks;
    impl StartChecks for Checks {
        fn agent(&self, _kind: bongos_workflow_model::definition::AgentKind) -> Result<(), String> {
            Ok(())
        }
        fn interpreter(&self) -> Result<(), String> {
            Ok(())
        }
        fn mcp_servers(
            &self,
            _kind: bongos_workflow_model::definition::AgentKind,
        ) -> Option<std::collections::BTreeSet<String>> {
            None
        }
    }
    assert_eq!(
        Checks.validation(),
        bongos_workflow_model::validate::ValidationContext::default()
    );
}

/// A kind that records what it is asked.
#[derive(Clone, Default)]
struct KindLog {
    log: Arc<Mutex<Vec<String>>>,
}

struct Plugged {
    name: &'static str,
    log: KindLog,
}

impl NodeKind for Plugged {
    fn start(
        &mut self,
        node: &NodeStart<'_>,
        binding: &RunBinding,
        _inputs: &RunnerSnapshot,
    ) -> Result<ProcessRecord, Failure> {
        self.log.log.lock().unwrap().push(format!(
            "{} start {} {} {}",
            self.name, node.run, node.key.node, binding.workflow
        ));
        Ok(ProcessRecord {
            pid: 7,
            start_time: 0,
        })
    }

    fn poll(&mut self) -> Vec<Finish> {
        self.log
            .log
            .lock()
            .unwrap()
            .push(format!("{} poll", self.name));
        vec![Finish::ok(
            self.name,
            NodeKey::new("work", 1),
            1,
            serde_json::json!({}),
        )]
    }

    fn stop(&mut self, tries: &[crate::supervisor::TryRef]) {
        self.log
            .log
            .lock()
            .unwrap()
            .push(format!("{} stop {}", self.name, tries.len()));
    }
}

fn start(
    runner: &mut AppRunner,
    definition: &Definition,
    node: &str,
) -> Result<ProcessRecord, Failure> {
    let key = NodeKey::new(node, 1);
    let state = RunState::default();
    runner.start_node(NodeStart {
        run: "run",
        definition,
        key: &key,
        try_number: 1,
        state: &state,
        budget_left_usd: None,
        binding: None,
        grant: None,
        resume: None,
        reply: None,
        routed: None,
        frozen: None,
    })
}

#[test]
fn kinds_not_plugged_in_fail_agent_and_program_nodes() {
    let definition = definition(MIXED);
    let mut runner = AppRunner::default();
    for node in ["claude", "script"] {
        let failure = start(&mut runner, &definition, node).unwrap_err();
        assert_eq!(
            failure.detail,
            "no runner is plugged in for this kind of node"
        );
        assert_eq!(failure.node, Some(NodeKey::new(node, 1)));
    }
}

#[test]
fn a_builtin_node_fails_with_its_own_text() {
    let definition = definition(MIXED);
    let mut runner = AppRunner::default();
    let builtin = start(&mut runner, &definition, "shipped").unwrap_err();
    assert_eq!(builtin.detail, "built-in `ghost` is not registered");
}

#[test]
fn a_plugged_in_kind_gets_the_start_with_its_binding_and_polls_and_stops_fan_out() {
    let temp = TempDir::new().unwrap();
    let definition = definition(MIXED);
    let log = KindLog::default();
    let mut runner = AppRunner::new(RunnerInputs::default());
    runner.kinds_mut().set_agent(Box::new(Plugged {
        name: "agent",
        log: log.clone(),
    }));
    runner.kinds_mut().set_program(Box::new(Plugged {
        name: "program",
        log: log.clone(),
    }));

    let unbound = start(&mut runner, &definition, "claude").unwrap_err();
    assert_eq!(unbound.reason, FailureReason::WorktreeUnavailable);

    runner.bind("run", binding(temp.path(), "mixed"));
    assert_eq!(start(&mut runner, &definition, "claude").unwrap().pid, 7);
    assert_eq!(start(&mut runner, &definition, "script").unwrap().pid, 7);

    assert_eq!(runner.poll().len(), 2);
    runner.stop(&[crate::supervisor::TryRef {
        run: "run".to_string(),
        key: NodeKey::new("claude", 1),
    }]);
    assert_eq!(
        log.log.lock().unwrap().clone(),
        vec![
            "agent start run claude mixed",
            "program start run script mixed",
            "agent poll",
            "program poll",
            "agent stop 1",
            "program stop 1",
        ]
    );
}

fn start_routed(
    runner: &mut AppRunner,
    definition: &Definition,
    runner_name: &str,
) -> Result<ProcessRecord, Failure> {
    let key = NodeKey::new("claude", 1);
    let state = RunState::default();
    let routed = RoutedTry {
        route: Route {
            tier: "heavy".to_string(),
            runner: runner_name.to_string(),
            model: Some("m-heavy".to_string()),
            effort: None,
            rule: "rule-a".to_string(),
            escalated_from: None,
        },
        commit: "c0ffee".to_string(),
        effort_dropped: false,
    };
    runner.start_node(NodeStart {
        run: "run",
        definition,
        key: &key,
        try_number: 1,
        state: &state,
        budget_left_usd: None,
        binding: None,
        grant: None,
        resume: None,
        reply: None,
        routed: Some(routed),
        frozen: None,
    })
}

#[test]
fn a_route_to_a_retired_runner_fails_the_try_and_a_route_to_claude_is_unchanged() {
    let temp = TempDir::new().unwrap();
    let definition = definition(MIXED);
    let log = KindLog::default();
    let mut runner = AppRunner::new(RunnerInputs::default());
    runner.kinds_mut().set_agent(Box::new(Plugged {
        name: "agent",
        log: log.clone(),
    }));
    runner.bind("run", binding(temp.path(), "mixed"));

    let failure = start_routed(&mut runner, &definition, "codex").unwrap_err();
    assert_eq!(failure.reason, FailureReason::AgentNotInstalledOrLoggedOut);
    assert_eq!(failure.detail, bongos_workflow_model::RETIRED_AGENT_TEXT);
    assert_eq!(failure.node, Some(NodeKey::new("claude", 1)));
    assert!(log.log.lock().unwrap().is_empty());

    assert_eq!(
        start_routed(&mut runner, &definition, "claude")
            .unwrap()
            .pid,
        7
    );
    // An unknown runner name still falls back to the node's own agent.
    assert_eq!(
        start_routed(&mut runner, &definition, "other").unwrap().pid,
        7
    );
}

#[test]
fn bind_and_unbind_track_bindings() {
    let temp = TempDir::new().unwrap();
    let definition = definition(MIXED);
    let mut runner = AppRunner::default();
    let log = KindLog::default();
    runner
        .kinds_mut()
        .set_agent(Box::new(Plugged { name: "agent", log }));
    runner.bind("run", binding(temp.path(), "mixed"));
    assert!(start(&mut runner, &definition, "claude").is_ok());
    runner.unbind("run");
    let failure = start(&mut runner, &definition, "claude").unwrap_err();
    assert_eq!(failure.reason, FailureReason::WorktreeUnavailable);
}

#[test]
fn runner_inputs_replace_and_copy_the_snapshot() {
    let inputs = RunnerInputs::default();
    let shared = inputs.clone();
    shared.set(RunnerSnapshot::default());
    assert_eq!(inputs.snapshot(), RunnerSnapshot::default());
}

/// A process request running `script` with `sh`.
fn shell(script: &str) -> crate::runtime::ProcessRequest {
    crate::runtime::ProcessRequest {
        program: "sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        ..Default::default()
    }
}

#[test]
fn app_runner_runs_a_verification_process_and_polls_its_output_and_exit() {
    let temp = TempDir::new().unwrap();
    let mut runner = AppRunner::default();
    let key = NodeKey::verify_pre();
    let unbound = runner.start_process("run", &key, 1, &shell("exit 0"));
    assert_eq!(
        unbound.unwrap_err().reason,
        FailureReason::WorktreeUnavailable
    );

    let binding = binding(temp.path(), "single");
    std::fs::create_dir_all(&binding.attempt_dir).unwrap();
    std::fs::create_dir_all(&binding.worktree.path).unwrap();
    runner.bind("run", binding.clone());
    let record = runner
        .start_process("run", &key, 1, &shell("echo out; echo err >&2; exit 3"))
        .unwrap();
    assert!(record.pid > 0);
    runner.wait_processes();
    let finishes = runner.poll();
    assert_eq!(finishes.len(), 1);
    assert_eq!((finishes[0].run.as_str(), &finishes[0].key), ("run", &key));
    let output: crate::runtime::ProcessOutput =
        serde_json::from_value(finishes[0].outcome.clone().unwrap()).unwrap();
    assert_eq!(output.exit_code, Some(3));
    assert_eq!(output.output, "out\nerr\n");
    assert!(binding.attempt_dir.join("verify-pre-1.log").exists());
    assert!(runner.poll().is_empty(), "a finish is given once");

    let missing = crate::runtime::ProcessRequest {
        program: temp.path().join("no-such-program").display().to_string(),
        ..Default::default()
    };
    let failure = runner.start_process("run", &key, 2, &missing).unwrap_err();
    assert_eq!(failure.reason, FailureReason::ProgramInterpreterMissing);
}

#[test]
fn app_runner_feeds_a_verification_process_its_stdin_file() {
    let temp = TempDir::new().unwrap();
    let mut runner = AppRunner::default();
    let binding = binding(temp.path(), "single");
    std::fs::create_dir_all(&binding.attempt_dir).unwrap();
    std::fs::create_dir_all(&binding.worktree.path).unwrap();
    runner.bind("run", binding.clone());
    let key = NodeKey::verify_pre();
    let prompt = binding.attempt_dir.join("judge-prompt.txt");
    std::fs::write(&prompt, "read me\n").unwrap();
    let request = crate::runtime::ProcessRequest {
        stdin: Some(prompt),
        ..shell("cat")
    };
    runner.start_process("run", &key, 1, &request).unwrap();
    runner.wait_processes();
    let finishes = runner.poll();
    let output: crate::runtime::ProcessOutput =
        serde_json::from_value(finishes[0].outcome.clone().unwrap()).unwrap();
    assert_eq!(output.output, "read me\n");

    let missing = crate::runtime::ProcessRequest {
        stdin: Some(temp.path().join("no-such-prompt")),
        ..shell("cat")
    };
    let failure = runner.start_process("run", &key, 2, &missing).unwrap_err();
    assert_eq!(failure.reason, FailureReason::WorktreeUnavailable);
}

#[test]
fn app_runner_stops_a_verification_process_and_gives_no_finish_for_it() {
    let temp = TempDir::new().unwrap();
    let mut runner = AppRunner::default();
    let binding = binding(temp.path(), "single");
    std::fs::create_dir_all(&binding.attempt_dir).unwrap();
    std::fs::create_dir_all(&binding.worktree.path).unwrap();
    runner.bind("run", binding);
    let key = NodeKey::verify_pre();
    runner
        .start_process("run", &key, 1, &shell("exec tail -f /dev/null"))
        .unwrap();
    assert!(runner.poll().is_empty(), "it runs");
    runner.stop(&[crate::supervisor::TryRef {
        run: "other".to_string(),
        key: key.clone(),
    }]);
    assert!(runner.poll().is_empty(), "another run's stop leaves it");
    runner.stop(&[crate::supervisor::TryRef {
        run: "run".to_string(),
        key,
    }]);
    runner.wait_processes();
    assert!(runner.poll().is_empty(), "a stopped process has no finish");
}

#[test]
fn app_runner_output_tail_keeps_only_the_end_of_a_long_output() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("long.log");
    let cap = crate::dispatch::PROCESS_OUTPUT_CAP;
    let mut text = "a".repeat(cap);
    text.push_str("tail");
    std::fs::write(&path, &text).unwrap();
    let tail = crate::dispatch::output_tail(&path);
    assert_eq!(tail.len(), cap);
    assert!(tail.ends_with("aaatail"));
    assert_eq!(crate::dispatch::output_tail(&temp.path().join("none")), "");
}
