//! The deterministic checks of an unattended run's success end (D11), registered with the
//! engine's [`RunEndChecks`]. None of them calls a model, and none reads what the agent said
//! about its work: each re-reads what exists when it runs, so a crash, a drain or a wait may run
//! it again. Before the advance of the run's todo (`Pre`), in this order:
//! 1. Claimed merges: every `merged_pr` outcome is a pull request `gh pr view <url> --json state`
//!    says is `MERGED`. `gh` missing waits (`ProgramInterpreterMissing`), a network or host error
//!    waits (`NetworkUnavailable`), a `gh` the runtime refused or stopped waits (it said nothing
//!    of the claim), anything else `gh` says fails (`ClaimNotVerified`); never a pass.
//! 2. Promised documents: every `document` outcome is in the run's final tree, else
//!    `OutcomePromisedNotDelivered`.
//! 3. Progress: the digest of what the attempt started from (`StartFingerprint`, recorded at its
//!    start) equal to the digest at its end is `NoProgress`, unless the run claims a merge (check 1
//!    confirmed it), which is progress made on the repository host.
//! 4. (below, after the advance)
//! 5. Unfinished work: a Task-tool child started in an agent's session with no result when the
//!    session ended is `UnfinishedWork`. Background shells are not checked: no shape of theirs
//!    is read from the stream anywhere yet.
//! 6. The workflow's `[verify] program`, run as a program step: its result's `verdict` `fail` is
//!    `VerificationFailed`, `no_verdict` (or no readable verdict) waits on the environment.
//!
//! After the advance and the completion hooks (`Post`):
//! 4. A task that owes its checks (a `checks.owed/<task id>` marker) passes with a readable done
//!    record; otherwise its checks' satisfaction decides: a check missing, failing or stale is
//!    `ChecksNotSatisfied` naming them, one with no verdict waits (`CheckNoVerdict`). The advance
//!    stands either way, and the marker keeps the task from counting as done.
//!
//! A run that passes every check is told as [`VerificationEvent::Passed`].

use std::io::{BufRead as _, BufReader};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use bongos_checks_model::evidence::Satisfaction;
use bongos_workflow::run_end_checks::DocumentClaim;
use bongos_workflow::worktrees::Git;
use bongos_workflow::{
    ProcessOutput, ProcessRequest, RunEndCheck, RunEndChecks, RunRef, VerifyStep,
};
use bongos_workflow_model::{Failure, FailureClass, FailureReason, RunState, VerifyPhase};
use gpui::{App, AppContext as _, Global, Task};
use sha2::{Digest as _, Sha256};

/// How `gh` is run: the program, and any edit of its environment (tests point `PATH` at a fake).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GhCommand {
    pub program: String,
    pub env: Vec<(String, String)>,
}

impl Default for GhCommand {
    fn default() -> Self {
        Self {
            program: "gh".to_string(),
            env: Vec::new(),
        }
    }
}

impl GhCommand {
    /// `gh pr view <url> --json state`.
    pub fn pr_state(&self, url: &str) -> ProcessRequest {
        ProcessRequest {
            program: self.program.clone(),
            args: ["pr", "view", url, "--json", "state"]
                .into_iter()
                .map(str::to_string)
                .collect(),
            env: self.env.clone(),
            ..ProcessRequest::default()
        }
    }
}

/// Runs a check's process: the run's own through the runtime, a direct one in tests.
pub type RunProcess = Rc<dyn Fn(ProcessRequest, &mut App) -> Task<Result<ProcessOutput, Failure>>>;

/// Words of a `gh` error that name the network or the host.
const NETWORK_WORDS: [&str; 12] = [
    "could not resolve host",
    "no such host",
    "network is unreachable",
    "network unreachable",
    "connection refused",
    "connection reset",
    "connection timed out",
    "i/o timeout",
    "timed out",
    "error connecting to",
    "tls handshake",
    "temporary failure in name resolution",
];

/// The name of the environment wait of a claimed merge whose `gh` never ran or answered.
pub const CLAIM_UNCHECKED: &str = "claimed merge could not be checked";

/// What one `gh pr view <url> --json state` says of the claim that `url` is merged.
pub fn judge_pr(url: &str, output: Result<ProcessOutput, Failure>) -> VerifyStep {
    let output = match output {
        Ok(output) => output,
        Err(failure) if failure.reason == FailureReason::ProgramInterpreterMissing => {
            return VerifyStep::Wait(Failure::new(
                FailureReason::ProgramInterpreterMissing,
                None,
                "gh not found",
            ));
        }
        // `gh` never ran or never answered (the runtime refused or stopped the process): that
        // says nothing of the claim, so it waits and is asked again, never a failure for good.
        Err(failure) => {
            let mut wait = Failure::declared(CLAIM_UNCHECKED, FailureClass::Environment, None);
            wait.detail = format!("PR {url} could not be checked: {}", failure.detail);
            return VerifyStep::Wait(wait);
        }
    };
    let text = output.output.trim();
    if !output.succeeded() {
        let lower = text.to_lowercase();
        let first = text.lines().next().unwrap_or("gh failed").to_string();
        if NETWORK_WORDS.iter().any(|word| lower.contains(word)) {
            return VerifyStep::Wait(Failure::new(FailureReason::NetworkUnavailable, None, first));
        }
        return VerifyStep::Fail(Failure::new(
            FailureReason::ClaimNotVerified,
            None,
            format!("PR {url} could not be checked: {first}"),
        ));
    }
    let state = text.lines().rev().find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
        value.get("state")?.as_str().map(str::to_string)
    });
    match state.as_deref() {
        Some("MERGED") => VerifyStep::Pass,
        Some(state) => VerifyStep::Fail(Failure::new(
            FailureReason::ClaimNotVerified,
            None,
            format!("PR {url} is {state}, not merged"),
        )),
        None => VerifyStep::Fail(Failure::new(
            FailureReason::ClaimNotVerified,
            None,
            format!("PR {url} could not be checked: gh gave no state"),
        )),
    }
}

/// Check 1: every URL in `urls` is a merged pull request, asked of `gh` one at a time; the
/// first that is not decides.
pub fn check_merged_prs(
    urls: Vec<String>,
    gh: &GhCommand,
    run: RunProcess,
    cx: &mut App,
) -> Task<VerifyStep> {
    if urls.is_empty() {
        return Task::ready(VerifyStep::Pass);
    }
    let gh = gh.clone();
    cx.spawn(async move |cx| {
        for url in urls {
            let output = cx.update(|cx| run(gh.pr_state(&url), cx)).await;
            let step = judge_pr(&url, output);
            if step != VerifyStep::Pass {
                return step;
            }
        }
        VerifyStep::Pass
    })
}

/// Check 2: every promised document is in the run's final tree.
pub fn check_documents(documents: &[DocumentClaim]) -> VerifyStep {
    let missing = documents.iter().find(|document| {
        bongos_workflow::outcomes::source_file(&document.root, &document.path).is_err()
    });
    match missing {
        Some(missing) => VerifyStep::Fail(Failure::new(
            FailureReason::OutcomePromisedNotDelivered,
            None,
            format!("document {} is not in the run's tree", missing.path),
        )),
        None => VerifyStep::Pass,
    }
}

/// What an attempt's progress is read from: its task's state record (as text), the head of
/// each of its trees (`None` for one that has none yet) and its task's definition file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FingerprintParts {
    pub state_record: Option<String>,
    pub heads: Vec<Option<String>>,
    pub definition: Option<Vec<u8>>,
}

impl FingerprintParts {
    /// The digest `StartFingerprint` records: SHA-256 over every part, each tagged and length
    /// prefixed so no two sets of parts run together.
    pub fn digest(&self) -> String {
        let mut hasher = Sha256::new();
        let mut part = |tag: &str, bytes: Option<&[u8]>| {
            hasher.update(tag.as_bytes());
            match bytes {
                Some(bytes) => {
                    hasher.update((bytes.len() as u64).to_le_bytes());
                    hasher.update(bytes);
                }
                None => hasher.update([0xff]),
            }
        };
        part("state", self.state_record.as_deref().map(str::as_bytes));
        for head in &self.heads {
            part("head", head.as_deref().map(str::as_bytes));
        }
        part("definition", self.definition.as_deref());
        let digest = hasher.finalize();
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("sha256:{hex}")
    }
}

/// Reads what an attempt's progress is read from.
pub trait Fingerprints {
    /// The parts for `run` now; `None` for a run with no task, or a task that cannot be read.
    fn parts(&self, run: &RunRef, cx: &mut App) -> Task<Option<FingerprintParts>>;
}

/// The name of the environment wait of an end whose progress cannot be read.
pub const PROGRESS_UNREAD: &str = "progress could not be read";

/// The name of the environment wait of a task whose checks cannot be read after the advance.
pub const CHECKS_UNREAD: &str = "task checks could not be read";

/// A wait of the environment named `name`, saying why.
fn unread(name: &str, why: impl std::fmt::Display) -> VerifyStep {
    let mut failure = Failure::declared(name, FailureClass::Environment, None);
    failure.detail = format!("{name}: {why}");
    VerifyStep::Wait(failure)
}

/// Check 3: `end` equal to what the attempt started from is no progress. With no start (an
/// attempt that started before the checks were on, or that recorded none) nothing is known,
/// which passes; a start with no readable end cannot be compared, which waits (fails closed)
/// until the task reads again.
pub fn judge_progress(start: Option<&str>, end: Option<&str>) -> VerifyStep {
    match (start, end) {
        (Some(start), Some(end)) if start == end => VerifyStep::Fail(Failure::new(
            FailureReason::NoProgress,
            None,
            "the end state equals the start state",
        )),
        (Some(_), None) => unread(PROGRESS_UNREAD, "the task's state at the end"),
        _ => VerifyStep::Pass,
    }
}

/// Whether one of `prs` (a run's `pr` outcomes) is not yet in the task's result, read from its
/// state record (the JSON of the record, as the fingerprint reads it; `None` for a task with no
/// state yet).
pub fn gives_a_new_pr(prs: &[String], state_record: Option<&str>) -> bool {
    let record = state_record.and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok());
    let result = record.as_ref().and_then(|record| record.get("result"));
    let held: Vec<&str> = result
        .into_iter()
        .flat_map(|result| {
            let url = result.get("url").and_then(serde_json::Value::as_str);
            let urls = result
                .get("urls")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str);
            url.into_iter().chain(urls)
        })
        .collect();
    prs.iter().any(|pr| !held.contains(&pr.as_str()))
}

/// The tool names of a Task-tool child (the subagent tool has had both).
use bongos_unattended_model::policy::CHILD_AGENT_TOOLS as CHILD_TOOLS;

/// Check 5 for one session's stream (`stream.jsonl`): the ids of the Task-tool children it
/// started (`tool_use`) with no `tool_result`, in the order they started.
pub fn unfinished_children(stream: impl std::io::Read) -> Vec<String> {
    let mut started: Vec<String> = Vec::new();
    let mut finished: Vec<String> = Vec::new();
    for line in BufReader::new(stream).lines() {
        let Ok(line) = line else {
            break;
        };
        let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let Some(blocks) = event
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for block in blocks {
            match block.get("type").and_then(serde_json::Value::as_str) {
                Some("tool_use") => {
                    let name = block.get("name").and_then(serde_json::Value::as_str);
                    if name.is_some_and(|name| CHILD_TOOLS.contains(&name))
                        && let Some(id) = block.get("id").and_then(serde_json::Value::as_str)
                    {
                        started.push(id.to_string());
                    }
                }
                Some("tool_result") => {
                    if let Some(id) = block.get("tool_use_id").and_then(serde_json::Value::as_str) {
                        finished.push(id.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    started.retain(|id| !finished.contains(id));
    started
}

/// Check 5 over the run's sessions: a child left unfinished in any of them fails.
pub fn check_unfinished(sessions: &[PathBuf]) -> VerifyStep {
    for session in sessions {
        let Ok(file) = std::fs::File::open(session) else {
            continue;
        };
        let unfinished = unfinished_children(file);
        if !unfinished.is_empty() {
            return VerifyStep::Fail(Failure::new(
                FailureReason::UnfinishedWork,
                None,
                format!(
                    "{} Task-tool child{} started and not finished: {}",
                    unfinished.len(),
                    if unfinished.len() == 1 { "" } else { "ren" },
                    unfinished.join(", ")
                ),
            ));
        }
    }
    VerifyStep::Pass
}

/// The name of the environment wait of a verification program with no verdict.
pub const PROGRAM_NO_VERDICT: &str = "verification program gave no verdict";

/// The file a verification program writes its result to, in the attempt's directory.
pub const PROGRAM_RESULT_FILE: &str = "verify-result.json";

/// The program step of `[verify] program`: `<python> -I -B <script>` in the run's tree, with its
/// result at `$BONGOS_RESULT`.
pub fn program_request(python: &str, script: &Path, result: &Path) -> ProcessRequest {
    ProcessRequest {
        program: python.to_string(),
        args: vec![
            "-I".to_string(),
            "-B".to_string(),
            script.display().to_string(),
        ],
        env: vec![("BONGOS_RESULT".to_string(), result.display().to_string())],
        ..ProcessRequest::default()
    }
}

/// What a verification program's run says: its exit and its result (`None` when it wrote none).
/// `verdict = "fail"` fails with its `summary`; `pass` with a clean exit passes; anything else
/// (`no_verdict`, no result, an unreadable one, a pass with a failed exit) waits.
pub fn judge_program(output: Result<ProcessOutput, Failure>, result: Option<&str>) -> VerifyStep {
    let no_verdict = |why: String| {
        let mut failure = Failure::declared(PROGRAM_NO_VERDICT, FailureClass::Environment, None);
        failure.detail = format!("{PROGRAM_NO_VERDICT}: {why}");
        VerifyStep::Wait(failure)
    };
    let output = match output {
        Ok(output) => output,
        Err(failure) if failure.reason == FailureReason::ProgramInterpreterMissing => {
            return VerifyStep::Wait(failure);
        }
        Err(failure) => return no_verdict(failure.detail),
    };
    let Some(result) = result else {
        return no_verdict("it wrote no result".to_string());
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(result) else {
        return no_verdict("its result is not JSON".to_string());
    };
    let summary = value
        .get("summary")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|summary| !summary.is_empty())
        .map(str::to_string);
    match value.get("verdict").and_then(serde_json::Value::as_str) {
        Some("fail") => VerifyStep::Fail(Failure::new(
            FailureReason::VerificationFailed,
            None,
            summary.unwrap_or_else(|| "the verification program failed".to_string()),
        )),
        Some("pass") if output.succeeded() => VerifyStep::Pass,
        Some("pass") => no_verdict(format!(
            "it said pass but exited with {}",
            output
                .exit_code
                .map_or("no code".to_string(), |code| code.to_string())
        )),
        _ => no_verdict(summary.unwrap_or_else(|| "no verdict".to_string())),
    }
}

/// Check 6: runs `script` and judges it, its result read from `result`.
pub fn check_program(
    python: &str,
    script: &Path,
    result: PathBuf,
    run: RunProcess,
    cx: &mut App,
) -> Task<VerifyStep> {
    // A result left by an earlier run of the check is never read as this one's.
    std::fs::remove_file(&result).ok();
    let request = program_request(python, script, &result);
    let process = run(request, cx);
    cx.background_spawn(async move {
        let output = process.await;
        let written = std::fs::read_to_string(&result).ok();
        judge_program(output, written.as_deref())
    })
}

/// What check 4 reads of a task's checks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoneEvidence {
    /// The task has a `checks.owed/<task id>` marker.
    pub owed: bool,
    /// It has a done record that reads.
    pub done: bool,
    /// Its checks against their records now; `None` when they cannot be read.
    pub satisfaction: Option<Satisfaction>,
}

/// Reads a task's checks.
pub trait TaskEvidence {
    /// `Ok(None)` when the task has no checks to owe (no checks engine, or a task it does not
    /// know with a project); `Err` with why when the task has a project whose checks cannot be
    /// read now.
    fn read(&self, task_id: &str, cx: &App) -> Result<Option<DoneEvidence>, String>;
}

/// Check 4 on what was read of the task: no marker, or a done record, passes; otherwise a check
/// missing, failing or stale fails naming them, and one with no verdict waits. Checks that could
/// not be read wait (fail closed) until they read.
pub fn judge_read_done(read: Result<Option<DoneEvidence>, String>) -> VerifyStep {
    match read {
        Ok(evidence) => judge_done(evidence.as_ref()),
        Err(why) => unread(CHECKS_UNREAD, why),
    }
}

/// [`judge_read_done`] on checks that were read.
pub fn judge_done(evidence: Option<&DoneEvidence>) -> VerifyStep {
    let Some(evidence) = evidence.filter(|evidence| evidence.owed && !evidence.done) else {
        return VerifyStep::Pass;
    };
    let Some(satisfaction) = &evidence.satisfaction else {
        return VerifyStep::Fail(Failure::new(
            FailureReason::ChecksNotSatisfied,
            None,
            "the task owes its checks and has no done record",
        ));
    };
    let mut named = Vec::new();
    for (label, checks) in [
        ("missing", &satisfaction.missing),
        ("failing", &satisfaction.failing),
        ("stale", &satisfaction.stale),
    ] {
        if !checks.is_empty() {
            named.push(format!("{label}: {}", checks.join(", ")));
        }
    }
    if !named.is_empty() {
        return VerifyStep::Fail(Failure::new(
            FailureReason::ChecksNotSatisfied,
            None,
            named.join("; "),
        ));
    }
    if !satisfaction.no_verdict.is_empty() {
        return VerifyStep::Wait(Failure::new(
            FailureReason::CheckNoVerdict,
            None,
            format!("no verdict: {}", satisfaction.no_verdict.join(", ")),
        ));
    }
    VerifyStep::Pass
}

/// Check 1 against the run.
pub struct ClaimsCheck {
    pub gh: GhCommand,
}

impl RunEndCheck for ClaimsCheck {
    fn phase(&self) -> VerifyPhase {
        VerifyPhase::Pre
    }

    fn check(&self, run: &RunRef, _state: &RunState, cx: &mut App) -> Task<VerifyStep> {
        check_merged_prs(run.claims.merged_prs.clone(), &self.gh, through(run), cx)
    }
}

/// Check 2 against the run.
pub struct DocumentsCheck;

impl RunEndCheck for DocumentsCheck {
    fn phase(&self) -> VerifyPhase {
        VerifyPhase::Pre
    }

    fn check(&self, run: &RunRef, _state: &RunState, _cx: &mut App) -> Task<VerifyStep> {
        Task::ready(check_documents(&run.claims.documents))
    }
}

/// Check 3 against the run; it also gives what an attempt starts from.
pub struct ProgressCheck {
    pub fingerprints: Rc<dyn Fingerprints>,
}

impl RunEndCheck for ProgressCheck {
    fn phase(&self) -> VerifyPhase {
        VerifyPhase::Pre
    }

    fn check(&self, run: &RunRef, state: &RunState, cx: &mut App) -> Task<VerifyStep> {
        // A run that claims a merge (check 1 has confirmed it merged) made progress, though the
        // merge happened on the repository host and left the task's tree as it was.
        if !run.claims.merged_prs.is_empty() {
            return Task::ready(VerifyStep::Pass);
        }
        // So did a run that wrote a document or pushed an item to its project: the write lands
        // in the project repository or its queues, outside the task's trees and records.
        if !run.claims.project_writes.is_empty() {
            return Task::ready(VerifyStep::Pass);
        }
        let start = state.start_fingerprint.clone();
        let end = self.fingerprints.parts(run, cx);
        let prs = run.claims.prs.clone();
        cx.background_spawn(async move {
            let end = end.await;
            // A pull request the task's result does not hold yet is progress: the result is
            // written when the run settles, after this check, and the pull request was opened on
            // the repository host (a group's finish leaves its tree as it was).
            if let Some(parts) = &end
                && gives_a_new_pr(&prs, parts.state_record.as_deref())
            {
                return VerifyStep::Pass;
            }
            let end = end.map(|parts| parts.digest());
            judge_progress(start.as_deref(), end.as_deref())
        })
    }

    fn start_fingerprint(&self, run: &RunRef, cx: &mut App) -> Task<Option<String>> {
        let parts = self.fingerprints.parts(run, cx);
        cx.background_spawn(async move { parts.await.map(|parts| parts.digest()) })
    }
}

/// Check 5 against the run.
pub struct UnfinishedCheck;

impl RunEndCheck for UnfinishedCheck {
    fn phase(&self) -> VerifyPhase {
        VerifyPhase::Pre
    }

    fn check(&self, run: &RunRef, _state: &RunState, _cx: &mut App) -> Task<VerifyStep> {
        Task::ready(check_unfinished(&run.sessions))
    }
}

/// Check 6 against the run: nothing to run without a `[verify] program`.
pub struct ProgramCheck {
    pub python: String,
}

impl RunEndCheck for ProgramCheck {
    fn phase(&self) -> VerifyPhase {
        VerifyPhase::Pre
    }

    fn check(&self, run: &RunRef, _state: &RunState, cx: &mut App) -> Task<VerifyStep> {
        let (Some(script), Some(attempt_dir)) = (&run.verify_program, &run.attempt_dir) else {
            return Task::ready(VerifyStep::Pass);
        };
        check_program(
            &self.python,
            script,
            attempt_dir.join(PROGRAM_RESULT_FILE),
            through(run),
            cx,
        )
    }
}

/// Check 4 against the run: nothing for a run with no task.
pub struct DoneCheck {
    pub evidence: Rc<dyn TaskEvidence>,
}

impl RunEndCheck for DoneCheck {
    fn phase(&self) -> VerifyPhase {
        VerifyPhase::Post
    }

    fn check(&self, run: &RunRef, _state: &RunState, cx: &mut App) -> Task<VerifyStep> {
        let Some(task_id) = run.task_id.as_deref() else {
            return Task::ready(VerifyStep::Pass);
        };
        Task::ready(judge_read_done(self.evidence.read(task_id, cx)))
    }
}

/// A check's process through the run's runtime.
fn through(run: &RunRef) -> RunProcess {
    let run = run.clone();
    Rc::new(move |request, cx| run.run_process(request, cx))
}

/// What other features are told of a run's verification (D19; feature 50's canary).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationEvent {
    /// The run's success end passed every check.
    Passed {
        run: String,
        lane: Option<String>,
        definition_commit: Option<String>,
    },
}

/// The subscribers of [`VerificationEvent`]s.
#[derive(Default)]
pub struct VerificationEvents(Vec<Rc<dyn Fn(&VerificationEvent, &mut App)>>);

impl Global for VerificationEvents {}

impl VerificationEvents {
    /// Tells `subscriber` of every event from now on.
    pub fn subscribe(subscriber: Rc<dyn Fn(&VerificationEvent, &mut App)>, cx: &mut App) {
        cx.default_global::<Self>().0.push(subscriber);
    }

    /// Tells every subscriber of `event`.
    pub fn emit(event: &VerificationEvent, cx: &mut App) {
        let subscribers = cx
            .try_global::<Self>()
            .map(|events| events.0.clone())
            .unwrap_or_default();
        for subscriber in subscribers {
            subscriber(event, cx);
        }
    }
}

/// The event of a run whose success end passed.
pub fn passed_event(run: &RunRef) -> VerificationEvent {
    VerificationEvent::Passed {
        run: run.id.clone(),
        lane: run.lane.clone(),
        definition_commit: run.definition_commit.clone(),
    }
}

/// What the checks read, so tests can put their own in.
pub struct CheckSources {
    pub gh: GhCommand,
    pub python: String,
    pub fingerprints: Rc<dyn Fingerprints>,
    pub evidence: Rc<dyn TaskEvidence>,
}

impl CheckSources {
    /// The app's: `gh` and `python3` on `PATH`, the open projects' state and the checks engine.
    pub fn system() -> Self {
        Self {
            gh: GhCommand::default(),
            python: "python3".to_string(),
            fingerprints: Rc::new(SystemFingerprints),
            evidence: Rc::new(SystemEvidence),
        }
    }
}

/// Registers the checks in their order (1, 2, 3, 5, 6 before the advance, 4 after it) and the
/// [`VerificationEvent::Passed`] of a run that passes them.
pub fn register(sources: CheckSources, cx: &mut App) {
    let checks: [Rc<dyn RunEndCheck>; 6] = [
        Rc::new(ClaimsCheck { gh: sources.gh }),
        Rc::new(DocumentsCheck),
        Rc::new(ProgressCheck {
            fingerprints: sources.fingerprints,
        }),
        Rc::new(UnfinishedCheck),
        Rc::new(ProgramCheck {
            python: sources.python,
        }),
        Rc::new(DoneCheck {
            evidence: sources.evidence,
        }),
    ];
    for check in checks {
        RunEndChecks::register(check, cx);
    }
    RunEndChecks::observe_passed(
        Rc::new(|run, cx| VerificationEvents::emit(&passed_event(run), cx)),
        cx,
    );
}

/// The app's fingerprint parts: the task's state record from its project's state store, the
/// head of each of the run's trees and the task's `task.toml`.
pub(crate) struct SystemFingerprints;

impl Fingerprints for SystemFingerprints {
    fn parts(&self, run: &RunRef, cx: &mut App) -> Task<Option<FingerprintParts>> {
        let Some(task_id) = run.task_id.as_deref() else {
            return Task::ready(None);
        };
        let Some(tree) =
            bongos_work_engine::WorkStore::global(cx).and_then(|store| store.read(cx).snapshot())
        else {
            return Task::ready(None);
        };
        let Some(task) = tree.task_by_id(task_id) else {
            return Task::ready(None);
        };
        let Some(repo) = bongos_work_engine::project_repo_of(task, cx) else {
            return Task::ready(None);
        };
        let state_record = repo
            .state()
            .and_then(|state| state.read(|read| read.task(task_id)).ok())
            .flatten()
            .and_then(|record| serde_json::to_string(&record).ok());
        let task_toml = task.definition.as_ref().map(|definition| {
            let definitions = repo
                .location()
                .repository
                .join(bongos_project_repo_model::layout::DEFINITIONS_DIR);
            bongos_work_model::layout::task_file(&definitions.join(definition))
        });
        let trees = run.trees.clone();
        cx.background_spawn(async move {
            let git = Git::new("git");
            let mut heads = Vec::new();
            for tree in &trees {
                heads.push(git.run(tree, &["rev-parse", "--verify", "HEAD"]).await.ok());
            }
            Some(FingerprintParts {
                state_record,
                heads,
                definition: task_toml.and_then(|path| std::fs::read(path).ok()),
            })
        })
    }
}

/// Whether the Work tree has task `task_id` in an open project repository. An enabled work store
/// that has not read its first snapshot cannot tell (a reload re-enters runs before it has), which
/// is an error so that the check waits; no store, or a disabled one, has no project.
pub(crate) fn in_a_project(task_id: &str, cx: &App) -> Result<bool, String> {
    let Some(store) = bongos_work_engine::WorkStore::global(cx) else {
        return Ok(false);
    };
    let store = store.read(cx);
    let Some(tree) = store.snapshot() else {
        return if store.is_enabled() {
            Err(format!(
                "the work tree is not loaded yet, so task {task_id} cannot be told from one of no project"
            ))
        } else {
            Ok(false)
        };
    };
    Ok(tree
        .task_by_id(task_id)
        .is_some_and(|task| bongos_work_engine::project_repo_of(task, cx).is_some()))
}

/// The evidence of a task the checks engine does not know: none owed when the task is in no
/// project (nothing owes checks there); but a task of an open project the engine cannot read
/// yet (its definitions not loaded at a reload, or not parsing) cannot be told, so the check
/// waits instead of passing.
pub(crate) fn unknown_task(
    task_id: &str,
    in_a_project: bool,
) -> Result<Option<DoneEvidence>, String> {
    if in_a_project {
        Err(format!("the checks of task {task_id} are not loaded yet"))
    } else {
        Ok(None)
    }
}

/// The app's evidence: the marker and done record in the task's project state, and the checks
/// engine's satisfaction of its checks. With no checks engine, or a task it does not know that
/// is in no project, no check is owed; a task of a project that the engine does not know yet,
/// or whose project state is not open or does not read, cannot be told, which is an error (the
/// check waits).
pub(crate) struct SystemEvidence;

impl TaskEvidence for SystemEvidence {
    fn read(&self, task_id: &str, cx: &App) -> Result<Option<DoneEvidence>, String> {
        let Some(engine) = bongos_checks::ChecksEngine::global(cx) else {
            return Ok(None);
        };
        let engine = engine.read(cx);
        let Some(task) = engine.task(task_id, cx) else {
            return unknown_task(task_id, in_a_project(task_id, cx)?);
        };
        let Some(state) = task.project.state() else {
            return Err(format!("the project state of task {task_id} is not open"));
        };
        let read = state.read(|read| {
            let owed = read
                .kv(bongos_checks::OWED_NAMESPACE)
                .get(task_id)?
                .is_some();
            let done = bongos_checks::done_record(read, task_id)
                .ok()
                .flatten()
                .is_some();
            let records =
                bongos_checks::scan_records(read, &bongos_checks::task_prefix(task_id)).ok();
            Ok((owed, done, records))
        });
        let (owed, done, records) = match read {
            Ok(read) => read,
            Err(error) => {
                log::warn!(
                    "unattended runs: could not read the checks of task {task_id}: {error:#}"
                );
                return Err(format!(
                    "the checks of task {task_id} do not read: {error:#}"
                ));
            }
        };
        let satisfaction = records.map(|records| {
            bongos_checks_model::evidence::satisfied(
                task.set.judged(),
                &records,
                &engine.current(task_id),
                task_id,
            )
        });
        Ok(Some(DoneEvidence {
            owed,
            done,
            satisfaction,
        }))
    }
}
