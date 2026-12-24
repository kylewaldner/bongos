//! Tests of the deterministic checks of a success end: claimed merges against a fake `gh` put on
//! a `PATH` of its own, promised documents, progress, unfinished Task-tool children, the
//! workflow's verification program and the done-record check after the advance. Every process
//! is a real one started directly (the engine's runner is not involved), in a temporary
//! directory of its own; the streams and results are synthetic.

use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use bongos_checks_model::evidence::Satisfaction;
use bongos_workflow::run_end_checks::DocumentClaim;
use bongos_workflow::{ProcessOutput, RunEndCheck as _, VerifyStep};
use bongos_workflow_model::{Failure, FailureClass, FailureReason, VerifyPhase};
use gpui::{App, Task, TestAppContext};
use tempfile::TempDir;

use crate::run_checks::*;

/// Runs each request at once as a process of this test, its standard output then its error as
/// its output; a program that cannot start is a missing interpreter, as the runtime's runner
/// reports it. The fake programs answer at once, so blocking on them is fine in a test.
#[allow(clippy::disallowed_methods)]
fn direct() -> RunProcess {
    Rc::new(|request, _cx: &mut App| {
        let mut command = std::process::Command::new(&request.program);
        command
            .args(&request.args)
            .envs(request.env.iter().map(|(name, value)| (name, value)))
            .stdin(std::process::Stdio::null());
        if let Some(dir) = &request.dir {
            command.current_dir(dir);
        }
        Task::ready(match command.output() {
            Ok(output) => Ok(ProcessOutput {
                exit_code: output.status.code(),
                output: String::from_utf8_lossy(&[output.stdout, output.stderr].concat())
                    .into_owned(),
            }),
            Err(error) => Err(Failure::new(
                FailureReason::ProgramInterpreterMissing,
                None,
                format!("{}: {error}", request.program),
            )),
        })
    })
}

/// A `gh` on a `PATH` of its own, in `dir`, that prints `stdout` and `stderr` and exits with
/// `code`, and records its arguments in `args.txt`.
fn fake_gh(dir: &Path, stdout: &str, stderr: &str, code: i32) -> GhCommand {
    let script = format!(
        "#!/bin/sh\nprintf '%s\\n' \"$*\" > '{args}'\nprintf '%s' '{stdout}'\nprintf '%s' '{stderr}' >&2\nexit {code}\n",
        args = dir.join("args.txt").display(),
    );
    let gh = dir.join("gh");
    std::fs::write(&gh, script).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    on_path(dir)
}

/// `gh` looked up on a `PATH` of only `dir`.
fn on_path(dir: &Path) -> GhCommand {
    GhCommand {
        program: "gh".to_string(),
        env: vec![("PATH".to_string(), dir.display().to_string())],
    }
}

async fn claims(gh: &GhCommand, urls: &[&str], cx: &mut TestAppContext) -> VerifyStep {
    let urls = urls.iter().map(|url| url.to_string()).collect();
    cx.update(|cx| check_merged_prs(urls, gh, direct(), cx))
        .await
}

fn failed(step: &VerifyStep) -> (FailureReason, String) {
    match step {
        VerifyStep::Fail(failure) => (failure.reason, failure.detail.clone()),
        other => panic!("not a failure: {other:?}"),
    }
}

fn waited(step: &VerifyStep) -> Failure {
    match step {
        VerifyStep::Wait(failure) => failure.clone(),
        other => panic!("not a wait: {other:?}"),
    }
}

const URL: &str = "https://github.com/example/app/pull/7";

#[gpui::test]
async fn run_checks_an_open_claimed_pr_is_claim_not_verified(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let gh = fake_gh(temp.path(), "{\"state\":\"OPEN\"}\n", "", 0);
    let step = claims(&gh, &[URL], cx).await;
    assert_eq!(
        failed(&step),
        (
            FailureReason::ClaimNotVerified,
            format!("PR {URL} is OPEN, not merged")
        )
    );
    let args = std::fs::read_to_string(temp.path().join("args.txt")).unwrap();
    assert_eq!(args.trim(), format!("pr view {URL} --json state"));
}

#[gpui::test]
async fn run_checks_a_merged_claimed_pr_passes_and_no_claim_runs_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let gh = fake_gh(temp.path(), "{\"state\":\"MERGED\"}\n", "", 0);
    assert_eq!(claims(&gh, &[URL], cx).await, VerifyStep::Pass);

    let unused = TempDir::new().unwrap();
    assert_eq!(
        claims(&on_path(unused.path()), &[], cx).await,
        VerifyStep::Pass
    );
}

#[gpui::test]
async fn run_checks_gh_missing_waits_on_the_interpreter(cx: &mut TestAppContext) {
    let empty = TempDir::new().unwrap();
    let step = claims(&on_path(empty.path()), &[URL], cx).await;
    let wait = waited(&step);
    assert_eq!(wait.reason, FailureReason::ProgramInterpreterMissing);
    assert_eq!(wait.detail, "gh not found");
    assert_eq!(wait.class, FailureClass::Environment);
}

#[gpui::test]
async fn run_checks_a_gh_network_error_waits_and_any_other_error_fails(cx: &mut TestAppContext) {
    let network = TempDir::new().unwrap();
    let gh = fake_gh(
        network.path(),
        "",
        "error connecting to api.github.com\\ncheck your internet connection",
        1,
    );
    let wait = waited(&claims(&gh, &[URL], cx).await);
    assert_eq!(wait.reason, FailureReason::NetworkUnavailable);
    assert_eq!(wait.class, FailureClass::Environment);

    let other = TempDir::new().unwrap();
    let gh = fake_gh(
        other.path(),
        "",
        "GraphQL: Could not resolve to a PullRequest with the number of 7.",
        1,
    );
    let (reason, detail) = failed(&claims(&gh, &[URL], cx).await);
    assert_eq!(reason, FailureReason::ClaimNotVerified);
    assert!(
        detail.contains("Could not resolve to a PullRequest"),
        "{detail}"
    );

    let garbled = TempDir::new().unwrap();
    let gh = fake_gh(garbled.path(), "not json", "", 0);
    let (reason, _) = failed(&claims(&gh, &[URL], cx).await);
    assert_eq!(reason, FailureReason::ClaimNotVerified, "never a pass");
}

#[test]
fn run_checks_a_promised_document_missing_from_the_tree_fails() {
    let temp = TempDir::new().unwrap();
    std::fs::write(temp.path().join("notes.md"), "notes").unwrap();
    let claim = |path: &str| DocumentClaim {
        path: path.to_string(),
        root: temp.path().to_path_buf(),
    };
    assert_eq!(check_documents(&[claim("notes.md")]), VerifyStep::Pass);
    assert_eq!(check_documents(&[]), VerifyStep::Pass);
    assert_eq!(
        failed(&check_documents(&[claim("notes.md"), claim("report.md")])),
        (
            FailureReason::OutcomePromisedNotDelivered,
            "document report.md is not in the run's tree".to_string()
        )
    );
}

#[test]
fn run_checks_a_promised_absolute_document_path_is_not_delivered() {
    let temp = TempDir::new().unwrap();
    let outside = temp.path().join("outside.md");
    std::fs::write(&outside, "x").unwrap();
    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    let path = outside.display().to_string();
    let step = check_documents(&[DocumentClaim {
        path: path.clone(),
        root: tree,
    }]);
    assert_eq!(
        failed(&step),
        (
            FailureReason::OutcomePromisedNotDelivered,
            format!("document {path} is not in the run's tree")
        )
    );
}

#[test]
fn run_checks_a_promised_parent_dir_document_path_is_not_delivered() {
    let temp = TempDir::new().unwrap();
    std::fs::write(temp.path().join("outside.md"), "x").unwrap();
    let tree = temp.path().join("tree");
    std::fs::create_dir(&tree).unwrap();
    let step = check_documents(&[DocumentClaim {
        path: "../outside.md".to_string(),
        root: tree,
    }]);
    assert_eq!(
        failed(&step),
        (
            FailureReason::OutcomePromisedNotDelivered,
            "document ../outside.md is not in the run's tree".to_string()
        )
    );
}

#[test]
fn run_checks_equal_fingerprints_stop_no_progress() {
    let start = FingerprintParts {
        state_record: Some("{\"status\":\"active\"}".to_string()),
        heads: vec![Some("abc".to_string()), None],
        definition: Some(b"goal = \"x\"".to_vec()),
    };
    let same = start.clone();
    assert_eq!(start.digest(), same.digest());
    assert!(start.digest().starts_with("sha256:"));
    assert_eq!(
        failed(&judge_progress(Some(&start.digest()), Some(&same.digest()))),
        (
            FailureReason::NoProgress,
            "the end state equals the start state".to_string()
        )
    );

    // A new commit, or a changed state record, is progress.
    let committed = FingerprintParts {
        heads: vec![Some("def".to_string()), None],
        ..start.clone()
    };
    let moved = FingerprintParts {
        state_record: Some("{\"status\":\"review\"}".to_string()),
        ..start.clone()
    };
    for end in [committed, moved] {
        assert_ne!(start.digest(), end.digest());
        assert_eq!(
            judge_progress(Some(&start.digest()), Some(&end.digest())),
            VerifyStep::Pass
        );
    }
    // Parts never run together: a head moved into the definition is another digest.
    let shifted = FingerprintParts {
        state_record: None,
        heads: vec![],
        definition: Some(b"ab".to_vec()),
    };
    let split = FingerprintParts {
        state_record: Some("a".to_string()),
        heads: vec![],
        definition: Some(b"b".to_vec()),
    };
    assert_ne!(shifted.digest(), split.digest());
    // Nothing known of the start is no verdict on progress.
    assert_eq!(
        judge_progress(None, Some(&start.digest())),
        VerifyStep::Pass
    );
    assert_eq!(judge_progress(None, None), VerifyStep::Pass);
}

#[test]
fn run_checks_a_start_with_no_readable_end_waits_instead_of_passing() {
    let start = FingerprintParts {
        state_record: Some("{\"status\":\"active\"}".to_string()),
        ..FingerprintParts::default()
    };
    let wait = waited(&judge_progress(Some(&start.digest()), None));
    assert_eq!(wait.class, FailureClass::Environment);
    assert!(wait.detail.starts_with(PROGRESS_UNREAD), "{}", wait.detail);
}

fn satisfaction(
    missing: &[&str],
    failing: &[&str],
    stale: &[&str],
    no_verdict: &[&str],
) -> Satisfaction {
    let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
    Satisfaction {
        missing: names(missing),
        failing: names(failing),
        no_verdict: names(no_verdict),
        stale: names(stale),
    }
}

/// Evidence read from a script, whatever task is asked.
struct FakeEvidence(RefCell<Option<DoneEvidence>>);

impl TaskEvidence for FakeEvidence {
    fn read(&self, _task_id: &str, _cx: &App) -> Result<Option<DoneEvidence>, String> {
        Ok(self.0.borrow().clone())
    }
}

#[test]
fn run_checks_a_final_todo_whose_check_has_no_pass_is_checks_not_satisfied_after_the_advance() {
    // The check reads the task's checks only: the run's result text is no input of it.
    let check = DoneCheck {
        evidence: Rc::new(FakeEvidence(RefCell::new(None))),
    };
    assert_eq!(check.phase(), VerifyPhase::Post);

    let owed = DoneEvidence {
        owed: true,
        done: false,
        satisfaction: Some(satisfaction(&["tests"], &["lint"], &["build"], &["e2e"])),
    };
    assert_eq!(
        failed(&judge_done(Some(&owed))),
        (
            FailureReason::ChecksNotSatisfied,
            "missing: tests; failing: lint; stale: build".to_string()
        )
    );
    let unreadable = DoneEvidence {
        satisfaction: None,
        ..owed
    };
    assert_eq!(
        failed(&judge_done(Some(&unreadable))).0,
        FailureReason::ChecksNotSatisfied
    );
}

#[test]
fn run_checks_a_check_with_no_verdict_waits_instead_of_failing() {
    let owed = DoneEvidence {
        owed: true,
        done: false,
        satisfaction: Some(satisfaction(&[], &[], &[], &["e2e", "fuzz"])),
    };
    let wait = waited(&judge_done(Some(&owed)));
    assert_eq!(wait.reason, FailureReason::CheckNoVerdict);
    assert_eq!(wait.detail, "no verdict: e2e, fuzz");
    assert_eq!(wait.class, FailureClass::Environment);
}

#[test]
fn run_checks_no_owed_marker_or_a_done_record_gets_no_done_record_check() {
    let unsatisfied = Some(satisfaction(&["tests"], &[], &[], &[]));
    let no_marker = DoneEvidence {
        owed: false,
        done: false,
        satisfaction: unsatisfied.clone(),
    };
    assert_eq!(judge_done(Some(&no_marker)), VerifyStep::Pass);
    let done = DoneEvidence {
        owed: true,
        done: true,
        satisfaction: unsatisfied,
    };
    assert_eq!(judge_done(Some(&done)), VerifyStep::Pass);
    assert_eq!(judge_done(None), VerifyStep::Pass, "no checks to owe");
    let satisfied = DoneEvidence {
        owed: true,
        done: false,
        satisfaction: Some(Satisfaction::default()),
    };
    assert_eq!(judge_done(Some(&satisfied)), VerifyStep::Pass);
}

fn assistant_use(id: &str, name: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "message": { "content": [{ "type": "tool_use", "id": id, "name": name, "input": {} }] }
    })
    .to_string()
}

fn user_result(id: &str) -> String {
    serde_json::json!({
        "type": "user",
        "message": { "content": [{ "type": "tool_result", "tool_use_id": id, "content": "done" }] }
    })
    .to_string()
}

fn stream(dir: &Path, name: &str, lines: &[String]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, lines.join("\n")).unwrap();
    path
}

#[test]
fn run_checks_a_task_tool_child_with_no_result_is_unfinished_work() {
    let temp = TempDir::new().unwrap();
    let result = serde_json::json!({ "type": "result", "subtype": "success" }).to_string();
    let finished = stream(
        temp.path(),
        "finished.jsonl",
        &[
            assistant_use("toolu_1", "Task"),
            "not json".to_string(),
            user_result("toolu_1"),
            result.clone(),
        ],
    );
    assert_eq!(
        check_unfinished(std::slice::from_ref(&finished)),
        VerifyStep::Pass
    );

    let unfinished = stream(
        temp.path(),
        "unfinished.jsonl",
        &[
            assistant_use("toolu_1", "Task"),
            user_result("toolu_1"),
            assistant_use("toolu_2", "Task"),
            result,
        ],
    );
    let (reason, detail) = failed(&check_unfinished(&[finished, unfinished]));
    assert_eq!(reason, FailureReason::UnfinishedWork);
    assert!(detail.contains("toolu_2"), "{detail}");
    assert!(!detail.contains("toolu_1"), "{detail}");
}

#[test]
fn run_checks_only_task_tool_children_are_checked_for_unfinished_work() {
    // A background shell has no shape read from the stream yet: a Bash use with no result
    // (or any other tool's) is not unfinished work.
    let temp = TempDir::new().unwrap();
    let other = stream(
        temp.path(),
        "other.jsonl",
        &[
            assistant_use("toolu_9", "Bash"),
            assistant_use("toolu_8", "Read"),
        ],
    );
    assert_eq!(check_unfinished(&[other]), VerifyStep::Pass);
    assert_eq!(
        check_unfinished(&[temp.path().join("none.jsonl")]),
        VerifyStep::Pass
    );
}

fn exited(code: i32) -> Result<ProcessOutput, Failure> {
    Ok(ProcessOutput {
        exit_code: Some(code),
        output: String::new(),
    })
}

#[test]
fn run_checks_the_verification_program_fails_or_waits_on_its_verdict() {
    assert_eq!(
        judge_program(exited(0), Some(r#"{"verdict": "pass"}"#)),
        VerifyStep::Pass
    );
    assert_eq!(
        failed(&judge_program(
            exited(1),
            Some(r#"{"verdict": "fail", "summary": "3 tests failed"}"#)
        )),
        (
            FailureReason::VerificationFailed,
            "3 tests failed".to_string()
        )
    );
    for (output, result) in [
        (
            exited(0),
            Some(r#"{"verdict": "no_verdict", "summary": "no network"}"#),
        ),
        (exited(0), None),
        (exited(0), Some("garbled")),
        (exited(2), Some(r#"{"verdict": "pass"}"#)),
    ] {
        let wait = waited(&judge_program(output, result));
        assert_eq!(wait.reason, FailureReason::ProgramDeclared);
        assert_eq!(wait.class, FailureClass::Environment);
        assert!(
            wait.detail.starts_with(PROGRAM_NO_VERDICT),
            "{}",
            wait.detail
        );
    }
    let missing = Failure::new(FailureReason::ProgramInterpreterMissing, None, "python3");
    assert_eq!(
        waited(&judge_program(Err(missing), None)).reason,
        FailureReason::ProgramInterpreterMissing
    );
}

#[gpui::test]
async fn run_checks_the_verification_program_runs_with_its_result_file(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    // A stand-in interpreter: `sh` given `-I -B <script>` would refuse the flags, so a wrapper
    // drops them and runs the script.
    let interpreter = temp.path().join("python");
    std::fs::write(&interpreter, "#!/bin/sh\nshift 2\nexec /bin/sh \"$@\"\n").unwrap();
    std::fs::set_permissions(&interpreter, std::fs::Permissions::from_mode(0o755)).unwrap();
    let script = temp.path().join("verify.sh");
    std::fs::write(
        &script,
        "printf '{\"verdict\": \"fail\", \"summary\": \"lint\"}' > \"$BONGOS_RESULT\"\n",
    )
    .unwrap();
    let result = temp.path().join(PROGRAM_RESULT_FILE);
    std::fs::write(&result, r#"{"verdict": "pass"}"#).unwrap();
    let python = interpreter.display().to_string();
    let step = cx
        .update(|cx| check_program(&python, &script, result.clone(), direct(), cx))
        .await;
    assert_eq!(
        failed(&step),
        (FailureReason::VerificationFailed, "lint".to_string()),
        "the stale result of an earlier run is never read"
    );
}

#[gpui::test]
fn run_checks_a_pass_is_told_to_the_subscribers(cx: &mut TestAppContext) {
    let told: Rc<RefCell<Vec<VerificationEvent>>> = Rc::default();
    let seen = told.clone();
    let event = VerificationEvent::Passed {
        run: "run-1".to_string(),
        lane: Some("lane-a".to_string()),
        definition_commit: Some("c0ffee".to_string()),
    };
    cx.update(|cx| {
        VerificationEvents::subscribe(
            Rc::new(move |event, _cx| seen.borrow_mut().push(event.clone())),
            cx,
        );
        VerificationEvents::emit(&event, cx);
    });
    assert_eq!(*told.borrow(), [event]);
}

#[test]
fn run_checks_checks_that_do_not_read_wait_instead_of_passing() {
    assert_eq!(judge_read_done(Ok(None)), VerifyStep::Pass);
    let wait = waited(&judge_read_done(Err(
        "the project state of task t-1 is not open".to_string(),
    )));
    assert_eq!(wait.class, FailureClass::Environment);
    assert!(wait.detail.starts_with(CHECKS_UNREAD), "{}", wait.detail);
    assert!(wait.detail.contains("t-1"));
}

#[gpui::test]
fn run_checks_the_app_evidence_owes_nothing_with_no_checks_engine(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert_eq!(SystemEvidence.read("t-1", cx), Ok(None));
    });
}

// A task the checks engine does not know owes nothing when it is in no project, but one of an
// open project (its definitions not loaded yet at a reload) waits instead of passing.
#[test]
fn run_checks_an_unknown_task_of_a_project_waits_and_one_in_no_project_owes_nothing() {
    assert_eq!(unknown_task("t-1", false), Ok(None));
    let refused = unknown_task("t-1", true).unwrap_err();
    assert!(refused.contains("t-1"), "{refused}");
    let wait = waited(&judge_read_done(Err(refused)));
    assert_eq!(wait.class, FailureClass::Environment);
}

// The app's fingerprint parts need the run's task in the Work tree: a run with no task, or one
// whose task is not loaded, has none, so its progress check waits instead of passing.
#[gpui::test]
async fn run_checks_the_app_fingerprints_read_nothing_without_a_loaded_task(
    cx: &mut TestAppContext,
) {
    let engine = cx.update(|_| {
        bongos_workflow::WorkflowEngine::with_lifecycle(
            bongos_workflow_model::LayerDirs::default(),
            bongos_workflow::lifecycle::Lifecycle::new(
                Box::new(bongos_workflow::runtime::fake::FakeRunner::new())
                    as bongos_workflow::EngineRunner,
                Box::new(NoWorktrees),
                bongos_workflow::WorkflowsSettings::default(),
            ),
        )
    });
    for task in [None, Some("t-1")] {
        let run = bongos_workflow::RunRef::for_test("run-1", task, Vec::new(), engine.clone());
        let parts = cx.update(|cx| SystemFingerprints.parts(&run, cx)).await;
        assert!(parts.is_none(), "{task:?}");
    }
}

/// No run of these tests makes a worktree.
pub(crate) struct NoWorktrees;

impl bongos_workflow::lifecycle::RunWorktrees for NoWorktrees {
    fn create(
        &mut self,
        _: &bongos_workflow::worktrees::TaskCheckout,
        _: &str,
        _: u32,
        _: &bongos_workflow::WorkflowsSettings,
    ) -> Result<bongos_workflow::worktrees::RunWorktree, bongos_workflow::worktrees::WorktreeError>
    {
        Err(bongos_workflow::worktrees::WorktreeError::NotStarted)
    }
}

#[test]
fn run_checks_a_refused_or_stopped_gh_waits_and_never_fails_the_claim() {
    for detail in [
        "run r runs a verification process already",
        "the verification process was stopped",
    ] {
        let refused = Failure::new(FailureReason::ProgramExitedNonzero, None, detail);
        let wait = waited(&judge_pr(URL, Err(refused)));
        assert_eq!(wait.class, FailureClass::Environment);
        assert_eq!(
            wait.detail,
            format!("PR {URL} could not be checked: {detail}")
        );
    }
}

/// Fingerprint parts that never change.
struct SameParts;

impl Fingerprints for SameParts {
    fn parts(
        &self,
        _run: &bongos_workflow::RunRef,
        _cx: &mut App,
    ) -> Task<Option<FingerprintParts>> {
        Task::ready(Some(FingerprintParts {
            state_record: Some("{}".to_string()),
            heads: vec![Some("abc".to_string())],
            definition: None,
        }))
    }
}

// A run whose tree and task are as they started is no progress, unless it claims a merge: the
// merge happened on the repository host (check 1 confirms it).
#[gpui::test]
async fn run_checks_a_claimed_merge_is_progress_though_the_tree_is_unchanged(
    cx: &mut TestAppContext,
) {
    let engine = cx.update(|_| {
        bongos_workflow::WorkflowEngine::with_lifecycle(
            bongos_workflow_model::LayerDirs::default(),
            bongos_workflow::lifecycle::Lifecycle::new(
                Box::new(bongos_workflow::runtime::fake::FakeRunner::new())
                    as bongos_workflow::EngineRunner,
                Box::new(NoWorktrees),
                bongos_workflow::WorkflowsSettings::default(),
            ),
        )
    });
    let check = ProgressCheck {
        fingerprints: Rc::new(SameParts),
    };
    let mut run = bongos_workflow::RunRef::for_test("run-1", Some("t-1"), Vec::new(), engine);
    let start = cx.update(|cx| check.start_fingerprint(&run, cx)).await;
    let state = bongos_workflow_model::RunState {
        start_fingerprint: start,
        ..Default::default()
    };
    let step = cx.update(|cx| check.check(&run, &state, cx)).await;
    assert_eq!(failed(&step).0, FailureReason::NoProgress);
    run.claims.merged_prs = vec!["https://github.com/o/r/pull/1".to_string()];
    let step = cx.update(|cx| check.check(&run, &state, cx)).await;
    assert!(matches!(step, VerifyStep::Pass), "{step:?}");
    // A pull request opened for a task whose result does not hold it yet is progress too (a
    // group's finish opens one and leaves its tree as it was).
    run.claims.merged_prs.clear();
    run.claims.prs = vec!["https://github.com/o/r/pull/2".to_string()];
    let step = cx.update(|cx| check.check(&run, &state, cx)).await;
    assert!(matches!(step, VerifyStep::Pass), "{step:?}");
    // So is a document landed or an item pushed in the project, which no tree shows.
    run.claims.prs.clear();
    run.claims.project_writes = vec!["requests#1".to_string()];
    let step = cx.update(|cx| check.check(&run, &state, cx)).await;
    assert!(matches!(step, VerifyStep::Pass), "{step:?}");
}

#[test]
fn run_checks_a_pull_request_the_result_already_holds_is_not_new() {
    let prs = ["https://github.com/o/r/pull/1".to_string()];
    assert!(gives_a_new_pr(&prs, None));
    assert!(gives_a_new_pr(&prs, Some(r#"{"status":"open"}"#)));
    let held = r#"{"result":{"kind":"pr","url":"https://github.com/o/r/pull/1"}}"#;
    assert!(!gives_a_new_pr(&prs, Some(held)));
    let other = r#"{"result":{"kind":"pr","url":"https://github.com/o/r/pull/10"}}"#;
    assert!(gives_a_new_pr(&prs, Some(other)));
    let set = r#"{"result":{"kind":"prs","urls":["https://github.com/o/r/pull/1"]}}"#;
    assert!(!gives_a_new_pr(&prs, Some(set)));
    assert!(!gives_a_new_pr(&[], None));
}
