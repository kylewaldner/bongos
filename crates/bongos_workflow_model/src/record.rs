//! The run record: `run.toml` (the run's identity) and the checkpoint log `events.jsonl` of each
//! attempt, one JSON object per line.
//!
//! The run state is never stored: [`replay`] rebuilds it from the events, so it cannot disagree with
//! the log. [`append`] writes each event with one `write_all` followed by `sync_data`, so a node
//! that finished is on disk before anything routes on it. A crash mid-write leaves at most a
//! truncated last line, which [`parse_log`] drops and reports and [`repair`] cuts off before the
//! next append.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::env::EnvEdit;
use crate::failure::{Failure, FailureClass, FailureReason};
use crate::inputs::InputValue;
use crate::prereq::{CannotArrive, PrereqCleared, PrereqReport, PrereqWait, REACHED_HEADER};

/// The `schema` of `run.toml` this crate writes.
pub const RUN_SCHEMA: u32 = 1;

/// The node of the pseudo key the verification processes of a run's success end run under: no
/// definition names a node with a `/`.
pub const VERIFY_PRE_NODE: &str = "verify/pre";

/// The two phases of a success end's verification: before the advance of the run's todo, and
/// after it and the completion hooks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyPhase {
    Pre,
    Post,
}

/// How a phase of a success end's verification came out (`Verified`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerifyOutcome {
    /// Every check of the phase passed.
    Passed,
    /// A person took the run on past the phase.
    PassedByPerson { by: String },
    /// A check failed the run.
    Failed(Failure),
}

impl VerifyOutcome {
    pub fn passed(&self) -> bool {
        matches!(self, Self::Passed | Self::PassedByPerson { .. })
    }
}

/// What the judge of a success end said (`Judged`), after every check before the advance
/// passed: `pass` lets the end go on, `halt` halts the run for a person to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JudgeVerdict {
    Pass,
    Halt,
}

/// The last finished judge call of a success end (`Judged`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Judgment {
    pub verdict: JudgeVerdict,
    pub why: String,
}

impl Judgment {
    /// What a run this judgment halted waits on a person for.
    pub fn halt_text(&self) -> String {
        format!(
            "Waiting on you: judge halted: {}; resume from a window",
            self.why
        )
    }
}

/// One node instance: the node, the fan-out branch it runs in (outermost fan first, as `(fan node,
/// item index)` pairs) and its pass (1 for the first, counted up by loops).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct NodeKey {
    pub node: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub branch: Vec<(String, u32)>,
    pub pass: u32,
}

impl NodeKey {
    pub fn new(node: impl Into<String>, pass: u32) -> Self {
        Self {
            node: node.into(),
            branch: Vec::new(),
            pass,
        }
    }

    /// The pseudo key the processes of a run's checks before its advance run under
    /// ([`VERIFY_PRE_NODE`]): recorded like a node's try, but no node of the run.
    pub fn verify_pre() -> Self {
        Self::new(VERIFY_PRE_NODE, 1)
    }

    /// Whether this is the pseudo key of the run's verification processes.
    pub fn is_verify(&self) -> bool {
        self.node == VERIFY_PRE_NODE && self.branch.is_empty()
    }

    pub fn in_branch(mut self, fan: impl Into<String>, index: u32) -> Self {
        self.branch.push((fan.into(), index));
        self
    }

    /// The branch as a directory name: `root` outside any fan-out, else `plan-0.items-2`.
    pub fn branch_label(&self) -> String {
        branch_label(&self.branch)
    }
}

/// [`NodeKey::branch_label`] for a bare branch.
pub fn branch_label(branch: &[(String, u32)]) -> String {
    if branch.is_empty() {
        return "root".to_string();
    }
    branch
        .iter()
        .map(|(fan, index)| format!("{fan}-{index}"))
        .collect::<Vec<_>>()
        .join(".")
}

/// The stable string form: `node#pass` with one `[fan=index]` per branch level before the `#`, as
/// in `review[plan=0][items=2]#1`.
impl fmt::Display for NodeKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.node)?;
        for (fan, index) in &self.branch {
            write!(formatter, "[{fan}={index}]")?;
        }
        write!(formatter, "#{}", self.pass)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a node key: '{0}'")]
pub struct NodeKeyError(pub String);

impl FromStr for NodeKey {
    type Err = NodeKeyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let error = || NodeKeyError(text.to_string());
        let (head, pass) = text.rsplit_once('#').ok_or_else(error)?;
        let pass = pass.parse().map_err(|_| error())?;
        let (node, mut rest) = match head.find('[') {
            Some(at) => (&head[..at], &head[at..]),
            None => (head, ""),
        };
        if node.is_empty() {
            return Err(error());
        }
        let mut branch = Vec::new();
        while !rest.is_empty() {
            let inner = rest.strip_prefix('[').ok_or_else(error)?;
            let close = inner.find(']').ok_or_else(error)?;
            let (fan, index) = inner[..close].split_once('=').ok_or_else(error)?;
            if fan.is_empty() {
                return Err(error());
            }
            branch.push((fan.to_string(), index.parse().map_err(|_| error())?));
            rest = &inner[close + 1..];
        }
        Ok(Self {
            node: node.to_string(),
            branch,
            pass,
        })
    }
}

/// How a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndState {
    Succeeded,
    Failed,
}

/// How a try stopped from outside (`stop_try`) counts, recorded on its finishing event so replay
/// agrees with what the stop asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StopOptions {
    /// The stopped try uses none of the node's retries.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uncounted: bool,
    /// The node's own retry does not follow: its branch fails, so the run ends `Failed` and
    /// waits for a retry step (on a fresh definition, for example).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_retry: bool,
}

impl StopOptions {
    /// Neither option: the stop counts as any failed try and the node's retries follow.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// One checkpoint in `events.jsonl`, tagged by `event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event")]
pub enum Event {
    Created,
    Queued,
    NodeStarted {
        key: NodeKey,
        #[serde(rename = "try")]
        try_number: u32,
        pid: u32,
        pid_start_time: u64,
    },
    /// Exactly one of `result` and `failure` is set.
    NodeFinished {
        key: NodeKey,
        #[serde(rename = "try")]
        try_number: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Failure>,
        #[serde(default)]
        cost_usd: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turns: Option<u32>,
        #[serde(default)]
        elapsed_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        /// The writes a confined agent step's sandbox refused, each as the annotation naming
        /// the rule. Absent in older logs and for an unconfined try.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        confinement_refusals: Vec<String>,
        /// The tokens the try used, from the agent's `usage`; absent in older logs and for a try
        /// that reported none (a program, a start that never ran).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tokens: Option<Tokens>,
        /// How a try stopped from outside counts: absent for every other finish.
        #[serde(default, skip_serializing_if = "StopOptions::is_default")]
        stop: StopOptions,
    },
    GateOpened {
        key: NodeKey,
        question: String,
        /// A start gate of a built-in: only a person at a window may close it, only as is (no
        /// edit, no revision), and the key's next start spends it. Absent in older logs.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        person_only: bool,
    },
    GateClosed {
        key: NodeKey,
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        edit: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        comment: Option<String>,
    },
    BranchMerged {
        join: String,
        branch: Vec<(String, u32)>,
        sha: String,
    },
    RouteTaken {
        from: NodeKey,
        to: String,
        pass: u32,
    },
    Paused,
    Halted,
    /// The run's cost reached the cap: `key` is the node whose finish crossed it. Replay treats it
    /// as a halt, so a crash before the `Halted` that follows it still leaves the run halted.
    CapReached {
        cap_usd: f64,
        cost_usd: f64,
        key: NodeKey,
    },
    Resumed,
    /// The run is held on `key` for a person, without failing: a check gave no verdict and the
    /// definition has no route for that. A resume reruns just the held key.
    Held {
        key: NodeKey,
        failure: Failure,
    },
    Interrupted {
        keys: Vec<NodeKey>,
    },
    DefinitionReloaded {
        rev: u32,
    },
    Ended {
        state: EndState,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Failure>,
        /// What a person should know about how the run ended, beside its state: a succeeded run
        /// whose cancel arrived after its graph edits landed says so.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        note: Option<String>,
    },
    Cancelled,
    /// The app handed the run to the app process `to_pid` after a drain. Informational: replay
    /// judges an interruption over the events before it exactly as it would without it, so a run
    /// with a started key and no finish still comes back interrupted.
    HandedOver {
        to_pid: u32,
    },
    /// A drain stopped the check of the checks key `key`. The key no longer runs and is not
    /// interrupted: the run continues from its checkpoint by starting the key again.
    ChecksDrained {
        key: NodeKey,
    },
    /// A start of `key` found no OS sandbox and needs a person's answer. The key is held; while an
    /// ask is pending, a later one joins it.
    ConsentAsked {
        key: NodeKey,
        reason: String,
    },
    /// A person answered the pending ask, at `at` (RFC 3339). Replay releases the held keys:
    /// allowed, they are ready to start again; stopped, each fails with `SandboxRefused`. The
    /// grant itself lives in the writer's memory only; replay never grants.
    ConsentAnswered {
        allowed: bool,
        by: String,
        at: String,
    },
    /// The graph edits of a `graph_edits` field of `key`'s try were made into the change
    /// `change_id` of the project `project` and its landing was asked for. The key stays running
    /// (holding no session slot) until its landing ends.
    GraphEditsSubmitted {
        key: NodeKey,
        project: String,
        change_id: String,
    },
    /// The change `change_id` landed as `commit` of `project`. `created` maps each ref of a
    /// create to the id it got. Appended only after the landing reported `Landed`, before the
    /// key's `NodeFinished`.
    GraphEditsLanded {
        key: NodeKey,
        project: String,
        change_id: String,
        commit: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        created: BTreeMap<String, String>,
    },
    /// The graph edits of try `try` of `key` (a run that lands at its end) were checked against
    /// master and staged for the run's end: `created` maps each ref of a create to the id it got,
    /// which a rebuild of the run-end change gives it again. Appended before the try's
    /// `NodeFinished`; the batch itself stays in the try's recorded result.
    GraphEditsStaged {
        key: NodeKey,
        #[serde(rename = "try")]
        try_number: u32,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        created: BTreeMap<String, String>,
    },
    /// The run reached its success end and its staged graph edits land before it ends:
    /// `change_id` is the change they were made into, `None` until it is made. Cleared only by
    /// `Ended`.
    Ending {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        change_id: Option<String>,
    },
    /// The merge node `key` merged its run branch of the repository `repo` into the task's branch
    /// there, whose new head is `head`. Appended after each repository's merge succeeded, so a
    /// retry step of `key` skips the repositories already merged in this attempt and nothing
    /// merged is merged again or undone.
    RepoMerged {
        key: NodeKey,
        repo: String,
        head: String,
    },
    /// The files the try of `key` collected from its branch, in declared order; replay keeps
    /// every one in log order. `round` is the pass of the fan the branch ran in.
    FilesLanded {
        key: NodeKey,
        #[serde(rename = "try")]
        try_number: u32,
        round: u32,
        files: Vec<crate::branch_files::FileEntry>,
    },
    /// The run waits on the environment at `key` (`None` for a wait of the whole run): the key's
    /// try failed with an environment failure, a start gate made it wait, or a check had no
    /// verdict. Nothing of the run starts while a wait is open; it holds no session and no slot.
    EnvWaitStarted {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<NodeKey>,
        wait: EnvWait,
    },
    /// A recheck of the wait at `key` read the environment: `ok` when it is fine again, with what
    /// it read.
    EnvRechecked {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<NodeKey>,
        ok: bool,
        #[serde(default)]
        reading: String,
    },
    /// A cleanup for the wait at `key` ran, its `try`-th, with what came of it.
    EnvCleanupRan {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<NodeKey>,
        #[serde(rename = "try")]
        try_n: u32,
        #[serde(default)]
        outcome: String,
    },
    /// The wait at `key` is over. A node key then reruns from its start as a new try that does
    /// not count against `retries`; every completed key keeps its result.
    EnvWaitCleared {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<NodeKey>,
        by: ClearedBy,
        /// When it cleared (RFC 3339); absent in older logs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<String>,
    },
    /// The agent of `key`'s try stopped at the usage limit of `runner`'s account, which resets at
    /// `resets_at` (RFC 3339) when the agent said so. `session_id` is the session it stopped in,
    /// which the key resumes once the limit resets. Appended right after the try's finish.
    UsageLimited {
        key: NodeKey,
        runner: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        resets_at: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
    },
    /// The try of `key` that follows runs on `route`, which model routing chose; `commit` is the
    /// commit the try starts from and `effort_dropped` when the runner cannot take the route's
    /// effort. Appended just before that try's `NodeStarted`.
    NodeRouted {
        key: NodeKey,
        route: Route,
        #[serde(default)]
        commit: String,
        #[serde(default, skip_serializing_if = "is_false")]
        effort_dropped: bool,
    },
    /// What the tool-call policy hook did in the try of `key` that just finished, summed from
    /// its `policy.jsonl`: calls refused, counted and stopped, and the `ask_once` rules that
    /// refused a call for want of consent. Appended right after the try's finish.
    PolicyTally {
        key: NodeKey,
        #[serde(default)]
        refused: u32,
        #[serde(default)]
        counted: u32,
        #[serde(default)]
        stopped: u32,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        asked: Vec<String>,
    },
    /// `by` allowed the `ask_once` policy rule `rule` for the rest of this run, answering the
    /// question its refusal asked at `key` with a yes. Every later try of the run carries the
    /// consent; another run never does.
    PolicyConsented {
        key: NodeKey,
        rule: String,
        by: String,
    },
    /// A probe of whether a usage limit has reset: the smallest call the runner allows. `ok`
    /// when it went through; it cost `cost_usd`. Informational: the probe is no try of a node.
    UsageProbe {
        ok: bool,
        #[serde(default)]
        cost_usd: f64,
    },
    /// The try of `key` that follows resumes the agent session `session_id`, the key's `n`-th
    /// resume, because of `why`. Appended just before that try's `NodeStarted`.
    SessionResumed {
        key: NodeKey,
        session_id: String,
        n: u32,
        why: ResumeWhy,
    },
    /// The session a try of `key` resumed could not be found or loaded: the key reruns from its
    /// start in a new session, and the lost try does not count against `retries`. Appended right
    /// after that try's finish.
    SessionLost {
        key: NodeKey,
        #[serde(default)]
        why: String,
    },
    /// The try of `key` asked `question` (its `bongos_question`) in a run where a person answers:
    /// the key holds with no process and no session until [`Event::QuestionAnswered`]. Appended
    /// right after the try's finish.
    QuestionHeld {
        key: NodeKey,
        question: Question,
    },
    /// `by` answered the question held at `key` with `answer`: the key resumes its session with
    /// the answer, or reruns with the question and answer appended when it cannot.
    QuestionAnswered {
        key: NodeKey,
        answer: String,
        by: String,
    },
    /// An unattended try of `key` made a choice a person may review later, recorded as
    /// `decision_id`. `resumes` when the decision answered the try's own question: the key then
    /// resumes its session told to take the default.
    DecisionRecorded {
        key: NodeKey,
        decision_id: String,
        decision: DecisionEntry,
        #[serde(default, skip_serializing_if = "is_false")]
        resumes: bool,
    },
    /// The step `key` stopped on the stop-list item `stop`: it ends blocked, not failed, holds no
    /// session and is never healed. Nothing of the run starts until [`Event::Unblocked`] or a
    /// cancel.
    Blocked {
        key: NodeKey,
        stop: StopItem,
    },
    /// `by` let the blocked step `key` go on: with an `answer` it resumes as an answered
    /// question does; with `rerun` (a retry step) it reruns from its start in a new session;
    /// with neither it goes on from where it stopped.
    Unblocked {
        key: NodeKey,
        by: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answer: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        rerun: bool,
    },
    /// The try of `key` reported a prerequisite (its `bongos_prerequisite`): the step parks with
    /// no process, no session and no run slot until the target arrives. Not a failure: the try
    /// is not retried and does not count against `retries`. Appended after the try's finish.
    PrereqWaitStarted {
        key: NodeKey,
        wait: PrereqWait,
    },
    /// The writer found that the prerequisite the step at `key` waits on cannot arrive, for
    /// `why`: the step stays parked (never failed) and waits on a person, a recovery of the
    /// target or a cancel. Appended once per distinct `why` in a row; a later finding that the
    /// target can arrive again appends nothing.
    PrereqCannotArrive {
        key: NodeKey,
        why: CannotArrive,
    },
    /// The prerequisite wait at `key` is over: the key resumes its session told `text`, or
    /// reruns with `text` under "Prerequisite reached:" when it cannot (a program node reruns
    /// from its start). A second clear finds no open wait and changes nothing.
    PrereqWaitCleared {
        key: NodeKey,
        by: PrereqCleared,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
    },
    /// The start preflight refused the start and the run waits on the environment instead of
    /// ending: `trees` is what the start left to make, made once the wait clears. Written just
    /// before the run's own `EnvWaitStarted`, so a reload keeps the wait.
    StartDeferred {
        trees: DeferredStart,
    },
    /// The run, held at its success end, runs the checks of `phase`. A reload re-runs the phase
    /// from its start unless it was verified since.
    Verifying {
        phase: VerifyPhase,
    },
    /// The checks of `phase` came out as `outcome`. A passed `Pre` is never run again for this
    /// success end; a passed `Post` with no `Ended` after it is ended succeeded at a reload.
    Verified {
        phase: VerifyPhase,
        outcome: VerifyOutcome,
    },
    /// The judge of the success end finished with `verdict`, once per finished judge call (a
    /// judge stopped by a crash or a drain appends nothing). A `halt` halts the run: replay
    /// treats it as `Halted`, so a reload never runs the checks or the judge past it.
    Judged {
        verdict: JudgeVerdict,
        why: String,
    },
    /// Appended immediately before the write that advances the run's todo `todo_id` (its stable
    /// id; absent for a todo written before todos had ids): from here the advance may have
    /// happened, so a reload advances that todo only if it is still open.
    Advancing {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        todo_id: Option<String>,
    },
    /// What the attempt started from: a digest over the task's state record, the head of each
    /// repository's tree of the run and the task's definition. A success end whose digest is
    /// the same made no progress. Written once per attempt, at its start.
    StartFingerprint {
        digest: String,
    },
    /// A test-mode run refused something that would have left the machine (a merge, a wait on
    /// the forge, a network connection, a tool call under a test-mode policy rule, graph edits)
    /// at `key`: `what` names it (`merge`, `wait:<condition>`, `network`, `graph-edits` or the
    /// policy rule's id) and `detail` says what was refused. Evidence only: the try goes on as
    /// the refusal says (a refused merge or wait succeeds, a network denial still fails).
    TestModeRefused {
        key: NodeKey,
        what: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        detail: String,
    },
    /// The branches of the spreading fan-out instance `fan` were placed elsewhere under the
    /// placement `request`: each of `keys` counts as running its first try, with no process here.
    FanPlaced {
        fan: NodeKey,
        request: String,
        keys: Vec<NodeKey>,
    },
    /// The spreading fan-out instance `fan` stays here, for `reason`: its keys start as the keys
    /// of a plain fan-out.
    FanKept {
        fan: NodeKey,
        reason: String,
    },
    /// The width of the auto fan-out instance `fan` was chosen once: `width` branches. A resumed
    /// run replays it and never asks again.
    FanWidthChosen {
        fan: NodeKey,
        width: u32,
        /// The route's `over` name: the fan's result then holds the auto items under it, so a
        /// reader of the fan's result sees them whether the branches run here or elsewhere.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        over: Option<String>,
    },
    /// The placed `key` came back unfinished, for `reason` (`lost` when its placement was lost
    /// rather than given back): it no longer runs, and its next start is a first try again,
    /// spending no retry.
    FanReturned {
        key: NodeKey,
        reason: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lost: bool,
    },
    /// A forward merge of the parent task `parent` into a worked-ahead child's tree, at
    /// `merged_at` (RFC 3339): `commits` of the parent's commits came in, changing `files`;
    /// `conflicts` are the paths left conflicted, `delayed` the reason the merge waits, and
    /// `told_at` when the agent was told of it. A checkpoint only.
    ForwardMerged {
        parent: String,
        #[serde(default)]
        commits: usize,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        files: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        conflicts: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        delayed: Option<String>,
        merged_at: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        told_at: Option<String>,
    },
    /// The work-ahead notice `n` was given to the agent at `at` (RFC 3339). A checkpoint only.
    WorkAheadNotice {
        n: u32,
        at: String,
    },
}

/// The trees a start held for its start preflight leaves to make (`StartDeferred`): the run
/// worktree from the task's checkout (`slug`, `worktree`, `branch`), and for a task run in several
/// repositories the tree of each further one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeferredStart {
    /// A task run: its run worktree of `primary_repo`, then one per entry of `repos`.
    Task {
        slug: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
        #[serde(default)]
        primary_repo: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        repos: Vec<RepoTree>,
    },
    /// A project run in a fresh worktree of a repository.
    Project {
        slug: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        worktree: Option<PathBuf>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    /// A run whose tree the start made already (a snapshot, a work directory): nothing is left.
    Nothing,
}

/// What is done about an environment wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitAction {
    /// Recheck until the environment is fine again.
    Wait,
    /// Run a cleanup, at most `tries` times, then recheck.
    Cleanup { tries: u32 },
    /// Only a person can fix it: ask, and wait for them.
    Ask,
}

/// Who or what ended an environment wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClearedBy {
    /// The environment probe's own recheck found it fine.
    Probe,
    /// A person cleared it.
    Person,
    /// A recheck a person asked for (`probe now`) found it fine.
    Recheck,
}

/// The tokens one agent try used, as its runner's `usage` reported them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    #[serde(default)]
    pub input: u64,
    #[serde(default)]
    pub output: u64,
    #[serde(default)]
    pub cache_read: u64,
    #[serde(default)]
    pub cache_write: u64,
}

/// Why a try resumed its key's agent session instead of starting a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeWhy {
    /// The usage limit that stopped it reset.
    UsageLimit,
    /// A person answered its question.
    Answer,
    /// A decision it waited on was recorded.
    Decision,
    /// The prerequisite it waited on arrived.
    Prerequisite,
}

/// Where model routing sent one try of a step: the tier, what the tier runs on and the rule that
/// chose it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Route {
    /// The tier name, empty when no routing table applied.
    pub tier: String,
    pub runner: String,
    /// The model; absent means the runner's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// The id of the rule that matched, or the reason no rule did.
    pub rule: String,
    /// The tier the rule named, when a failed fix round moved the try up from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalated_from: Option<String>,
}

/// One routed try of a key (`NodeRouted`).
#[derive(Debug, Clone, PartialEq)]
pub struct RoutedTry {
    pub route: Route,
    pub commit: String,
    pub effort_dropped: bool,
}

/// What the tool-call policy did in the tries of a key, summed over its `PolicyTally` events.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PolicyCounts {
    pub refused: u32,
    pub counted: u32,
    pub stopped: u32,
    /// The tallied tries.
    pub tries: u32,
}

/// The last usage limit a key's try stopped at (`UsageLimited`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageLimitStop {
    pub runner: String,
    pub resets_at: Option<String>,
    pub session_id: Option<String>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// A question an agent asked in its result (`bongos_question`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

impl Question {
    /// The question of a result's `bongos_question` value; `None` when it is absent, null or has
    /// no question text.
    pub fn from_value(value: &serde_json::Value) -> Option<Self> {
        let question = serde_json::from_value::<Question>(value.clone()).ok()?;
        (!question.question.trim().is_empty()).then_some(question)
    }

    /// What an unattended run takes: the recommended option, else the first option; `None` when
    /// the question has neither.
    pub fn default_option(&self) -> Option<&str> {
        self.recommended
            .as_deref()
            .filter(|recommended| !recommended.trim().is_empty())
            .or_else(|| {
                self.options
                    .iter()
                    .map(String::as_str)
                    .find(|option| !option.trim().is_empty())
            })
    }
}

/// One choice an agent made without a person (a `bongos_decisions` entry, or a question an
/// unattended run took the default of).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionEntry {
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    pub default: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
}

impl DecisionEntry {
    /// The entries of a result's `bongos_decisions` value; entries that are not objects with a
    /// question are left out.
    pub fn list_from_value(value: &serde_json::Value) -> Vec<Self> {
        value
            .as_array()
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| serde_json::from_value::<DecisionEntry>(entry.clone()).ok())
                    .filter(|entry| !entry.question.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A stop-list item a step stopped on: the item's id (`secret`, `fix-rounds`, `deletions`,
/// `merge-unresolved`, `permission-no-route` or a project's own), its text on the list, and what
/// happened.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopItem {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

impl StopItem {
    /// The item as a person reads it: its id, then what happened.
    pub fn label(&self) -> String {
        if self.detail.is_empty() {
            self.id.clone()
        } else {
            format!("{}: {}", self.id, self.detail)
        }
    }
}

/// A decision of the run as `DecisionRecorded` recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedDecision {
    pub key: NodeKey,
    pub id: String,
    pub decision: DecisionEntry,
}

/// What the next try of a key is told after a person or the unattended policy answered it: `text`
/// when it resumes its session, `answered` (under "Answered:") when it starts a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub why: ResumeWhy,
    pub text: String,
    pub answered: String,
}

impl Reply {
    /// The header `answered` goes under in a new session's prompt: "Prerequisite reached:" for
    /// a prerequisite that arrived, else "Answered:".
    pub fn header(&self) -> &'static str {
        match self.why {
            ResumeWhy::Prerequisite => REACHED_HEADER,
            _ => "Answered:",
        }
    }
}

/// The text an unattended try is resumed with after its question became a decision.
pub fn decision_resume_text(default: &str) -> String {
    format!("This run is unattended. Take `{default}` and continue.")
}

/// An environment wait: why, what is done about it and what it waits for. Times are RFC 3339.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvWait {
    pub reason: FailureReason,
    pub class: FailureClass,
    pub action: WaitAction,
    /// What the wait waits for, in a person's words (the failure's detail).
    #[serde(default)]
    pub waits_for: String,
    pub since: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check: Option<String>,
    /// What the last recheck read, set by replay from `EnvRechecked`; never written with the
    /// wait itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading: Option<String>,
}

impl EnvWait {
    /// The wait for `failure`, with `action`, since `since`.
    pub fn for_failure(failure: &Failure, action: WaitAction, since: impl Into<String>) -> Self {
        Self {
            reason: failure.reason,
            class: failure.class,
            action,
            waits_for: failure.detail.clone(),
            since: since.into(),
            next_check: None,
            reading: None,
        }
    }

    /// The text a person sees: "Waiting on environment: <reason>, <node>: <what it waits for>",
    /// with the last recheck's reading when there is one.
    pub fn text(&self, key: Option<&NodeKey>) -> String {
        let mut text = format!("Waiting on environment: {}", self.reason.label());
        if let Some(key) = key {
            text.push_str(&format!(", {}", key.node));
        }
        if !self.waits_for.is_empty() {
            text.push_str(&format!(": {}", self.waits_for));
        }
        if let Some(reading) = self
            .reading
            .as_deref()
            .filter(|reading| !reading.is_empty())
        {
            text.push_str(&format!(" (last check: {reading})"));
        }
        text
    }
}

/// The key of an environment wait: a node key, or `None` for a wait of the whole run.
pub type WaitKey = Option<NodeKey>;

/// The outcome of an `EnvCleanupRan` whose cleanup a handover stopped: a try not counted.
pub const CLEANUP_CANCELLED: &str = "cancelled";

/// What a run waits on a person or the environment for, with the text to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attention {
    WaitingOnYou(String),
    WaitingOnEnvironment(String),
    /// A step waits on another task's output (a prerequisite).
    WaitingOnWork(String),
}

impl Attention {
    pub fn text(&self) -> &str {
        match self {
            Self::WaitingOnYou(text)
            | Self::WaitingOnEnvironment(text)
            | Self::WaitingOnWork(text) => text,
        }
    }
}

impl Event {
    /// The event as one line of `events.jsonl`, with its newline.
    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).expect("events always serialize");
        line.push('\n');
        line
    }
}

/// A file the event log can be appended to: [`Write`] plus a data sync.
pub trait SyncWrite: Write {
    fn sync_data(&mut self) -> io::Result<()>;
}

impl SyncWrite for File {
    fn sync_data(&mut self) -> io::Result<()> {
        File::sync_data(self)
    }
}

/// Appends `event` to the open log: one line, written with a single `write_all`, then `sync_data`.
pub fn append<W: SyncWrite + ?Sized>(file: &mut W, event: &Event) -> io::Result<()> {
    file.write_all(event.to_line().as_bytes())?;
    file.sync_data()
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("events.jsonl line {line}: {message}")]
pub struct LogError {
    pub line: usize,
    pub message: String,
}

/// A parsed `events.jsonl`.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedLog {
    pub events: Vec<Event>,
    /// Whether the log ended in an unterminated or unparseable last line (a crash mid-write), which
    /// was dropped.
    pub dropped_tail: bool,
    /// The byte length of the valid, newline-terminated prefix the events came from. [`repair`]
    /// truncates the file to it so the next append starts on a fresh line.
    pub valid_len: usize,
}

/// Parses `events.jsonl`. An event counts only once its line, newline included, is in the file:
/// [`append`] writes the newline last, so an unterminated last line is a crash mid-write and is
/// dropped (`dropped_tail`), even when its JSON happens to be complete; nothing acted on it,
/// because `append` had not returned. Blank lines are skipped. A terminated last line that does
/// not parse, after at least one good line, is dropped the same way (a torn write that a later
/// writer's newline terminated; `valid_len` stops before it). Any other terminated line that does
/// not parse is an error, because the log was written one whole line at a time and something
/// else damaged it.
pub fn parse_log(bytes: impl AsRef<[u8]>) -> Result<ParsedLog, LogError> {
    let bytes = bytes.as_ref();
    let valid_len = bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| index + 1);
    let tail = &bytes[valid_len..];
    let tail_blank = tail.trim_ascii().is_empty();
    let mut events = Vec::new();
    let mut offset = 0;
    let mut kept_len = valid_len;
    let mut dropped_line = false;
    for (index, line) in bytes[..valid_len].split(|byte| *byte == b'\n').enumerate() {
        let start = offset;
        offset += line.len() + 1;
        if line.trim_ascii().is_empty() {
            continue;
        }
        match serde_json::from_slice::<Event>(line) {
            Ok(event) => events.push(event),
            Err(error) => {
                // A torn last line that still ended in a newline (another writer's partial
                // write) is dropped like a crash tail, but only after a good line and with
                // nothing after it.
                let is_last = bytes[offset.min(valid_len)..valid_len]
                    .trim_ascii()
                    .is_empty();
                if is_last && tail_blank && !events.is_empty() {
                    kept_len = start;
                    dropped_line = true;
                    break;
                }
                return Err(LogError {
                    line: index + 1,
                    message: error.to_string(),
                });
            }
        }
    }
    Ok(ParsedLog {
        events,
        dropped_tail: dropped_line || !tail_blank,
        valid_len: kept_len,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RepairError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Log(#[from] LogError),
}

/// Reads the open log from its start, truncates an unterminated or torn last line left by a crash (see
/// [`parse_log`]) and syncs, then leaves the cursor at the end, ready for [`append`]. A damaged
/// log is returned as an error and left untouched.
pub fn repair(file: &mut File) -> Result<ParsedLog, RepairError> {
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let parsed = parse_log(&bytes)?;
    if parsed.valid_len < bytes.len() {
        file.set_len(parsed.valid_len as u64)?;
        file.sync_data()?;
    }
    file.seek(SeekFrom::End(0))?;
    Ok(parsed)
}

/// Who started a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartedBy {
    /// Read `"kyle"` from older run files; always written as `"person"`.
    #[serde(alias = "kyle")]
    Person,
    TreeRun,
    Healer,
    /// A landing check of a project repository started it.
    Landing,
    /// A lane started it.
    Lane,
    /// It was started from the shell.
    Host,
    /// A project trigger fired it (a timer, a queue, a condition or a manual firing).
    Trigger,
}

impl StartedBy {
    /// Whether the run counts toward `workflows.max_concurrent_runs`: every run but a lane's, a
    /// landing check's or the healer's, which start whatever the hand-started runs hold.
    pub fn counts_toward_run_limit(self) -> bool {
        !matches!(self, Self::Lane | Self::Landing | Self::Healer)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TodoRef {
    pub index: usize,
    pub name: String,
}

/// What a run works on: a task, or a whole project (a run with no task).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunSubject {
    Task { id: String },
    Project { id: String },
}

impl RunSubject {
    /// The task id, `None` for a project subject.
    pub fn task_id(&self) -> Option<&str> {
        match self {
            Self::Task { id } => Some(id),
            Self::Project { .. } => None,
        }
    }

    /// The value `run.toml` mirrors in `task_id` for older readers: the task id, or empty.
    pub fn task_id_mirror(&self) -> String {
        self.task_id().unwrap_or_default().to_string()
    }
}

/// The lane a run belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LaneRef {
    pub id: String,
    pub kind: String,
}

/// Where an unattended choice came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnattendedSource {
    Start,
    /// A queue item, the lane's pull of its queue, or the queue's declaration.
    Queue,
    Lane,
    Project,
    /// The `unattended` of the trigger that started the run.
    Trigger,
}

/// The trigger that started a run, and the queue item it consumed when it consumed one.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RunOrigin {
    pub trigger: String,
    /// The id of the queue item the firing took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item: Option<String>,
}

/// Whether a run runs unattended, and who decided it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct UnattendedChoice {
    pub value: bool,
    pub source: UnattendedSource,
}

/// A resolved input as `run.toml` keeps it. A value that was missing is not written.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedInput {
    pub name: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<InputValue>,
}

/// One attempt of a run. A restart adds one; earlier attempts stay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attempt {
    pub n: u32,
    pub created: String,
    pub definition_hash: String,
    /// The commit of the project repository the attempt's definition was read from; `None` for
    /// an old-format project, the shipped and profile layers, and records older than the field.
    /// A restart and a fresh retry set it to the commit then verified, any other step keeps it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definition_commit: Option<String>,
    pub worktree: String,
    pub branch: String,
    /// The run worktree's linked git directory, read when the worktree was made, which host git
    /// names explicitly instead of discovering one from the tree. `None` for records older than
    /// the field; the lifecycle fills it in when it loads such a record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_dir: Option<String>,
    /// `workflows.loop_bound` as it was when the attempt began: the passes of a loop whose route
    /// sets no `max_passes`. A relaunch keeps it; `None` for records older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_bound: Option<u32>,
    /// The tree of each repository of the attempt, the primary (`worktree`) first, when the run
    /// works in more than one repository; empty for a run in one repository, as records older
    /// than the field read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trees: Vec<RepoTree>,
    /// The version of the bongos process that created the attempt; set once and never changed.
    /// `None` for records older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bongos_version: Option<String>,
}

/// The tree of one repository of a run: where it is and the branch it has out.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct RepoTree {
    /// The repository's name, as `work.repositories` and the task name it.
    pub repo: String,
    pub path: PathBuf,
    pub branch: String,
}

/// `runs/<run id>/run.toml`: the run's identity, written at create and when an attempt is added.
/// Times are RFC 3339 strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(from = "RunTomlFile")]
pub struct RunToml {
    pub schema: u32,
    /// A UUID v7 ([`is_uuid_v7`]).
    pub id: String,
    pub workflow: String,
    /// `shipped`, `profile` or `project`.
    pub layer: String,
    /// What the run works on. Authoritative: a record older than the field reads as the task of
    /// `task_id`.
    pub subject: RunSubject,
    /// A mirror of `subject` for older readers: the task id, or empty for a project subject.
    pub task_id: String,
    pub created: String,
    pub started_by: StartedBy,
    /// The run that started this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<LaneRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unattended: Option<UnattendedChoice>,
    /// The trigger that started the run; `None` for any other start and for records older than
    /// the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<RunOrigin>,
    /// The tree the run works in when it is not the task's own run worktree; `None` for a task
    /// run, as records older than the field read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree: Option<RunTreeRecord>,
    /// The definitions an agent of a project-subject run is pointed at; for a task run on a task
    /// of a new-format project, the definitions its `task.toml` is in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub definitions: Option<PathBuf>,
    /// Edits to the environment of the run's nodes, applied in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<EnvEdit>,
    /// The named directories of the run's lane, by name: in the nodes' environment and writable
    /// by its programs.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub lane_dirs: BTreeMap<String, PathBuf>,
    /// The todo the run completes; `None` for a project subject.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub todo: Option<TodoRef>,
    /// The task's own tree of each repository after the primary, with the task's branch there,
    /// which each attempt's fresh run worktree of that repository is made from; empty for a run
    /// in one repository, as records older than the field read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repos: Vec<RepoTree>,
    #[serde(default)]
    pub inputs: Vec<RecordedInput>,
    #[serde(default)]
    pub attempts: Vec<Attempt>,
    /// The run is a test-mode run: nothing it does leaves the machine (merges, waits on the forge,
    /// network, pushes and graph edits are refused and recorded), it sends no notification, no
    /// lane picks it up and it is never healed. Records older than the field read as `false`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub test_mode: bool,
    /// Limits the start put on routes of the definition, each only lowering a declared bound.
    /// Records older than the field read as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pass_limits: Vec<PassLimit>,
    /// Tiers the start put on nodes in place of their declared `tier`. Records older than the
    /// field read as none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_tiers: Vec<NodeTier>,
}

/// A limit on the passes of the route from node `from` to node `to`, for one run: it can only
/// lower the bound the definition declares.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PassLimit {
    pub from: String,
    pub to: String,
    pub max: u32,
}

/// The tier a node runs on in one run, in place of the tier its definition declares.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeTier {
    pub node: String,
    pub tier: String,
}

/// The tree a run works in, as `run.toml` keeps it when it is not the task's own run worktree.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunTreeRecord {
    /// A run worktree of the repository `repo`, on a run branch made from `base`; the success end
    /// merges the run branch into `merge_into` when it is set.
    Repository {
        repo: PathBuf,
        base: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        merge_into: Option<String>,
    },
    /// A materialized tree at `path` the run reads and never writes.
    Snapshot { path: PathBuf },
    /// The run's own work directory in its project's files folder, `work/<run id>`: no
    /// repository, no branch, nothing merged.
    Work,
    /// An existing directory at `path` the run works in as it is: no run branch, nothing merged,
    /// and the directory is left in place when the run ends.
    Existing { path: PathBuf },
    /// A lane's persistent tree at `path`, which the lane put on the run branch of the first
    /// attempt before the start; `run_dir` holds that attempt's fan-out worktrees and scratch. A
    /// later attempt runs in a fresh run worktree, as any task run does.
    Lane { path: PathBuf, run_dir: PathBuf },
}

/// `run.toml` as written, where `subject` may be missing (records older than the field).
#[derive(Deserialize)]
struct RunTomlFile {
    schema: u32,
    id: String,
    workflow: String,
    layer: String,
    #[serde(default)]
    subject: Option<RunSubject>,
    #[serde(default)]
    task_id: String,
    created: String,
    started_by: StartedBy,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    lane: Option<LaneRef>,
    #[serde(default)]
    unattended: Option<UnattendedChoice>,
    #[serde(default)]
    origin: Option<RunOrigin>,
    #[serde(default)]
    tree: Option<RunTreeRecord>,
    #[serde(default)]
    definitions: Option<PathBuf>,
    #[serde(default)]
    env: Vec<EnvEdit>,
    #[serde(default)]
    lane_dirs: BTreeMap<String, PathBuf>,
    #[serde(default)]
    todo: Option<TodoRef>,
    #[serde(default)]
    repos: Vec<RepoTree>,
    #[serde(default)]
    inputs: Vec<RecordedInput>,
    #[serde(default)]
    attempts: Vec<Attempt>,
    #[serde(default)]
    test_mode: bool,
    #[serde(default)]
    pass_limits: Vec<PassLimit>,
    #[serde(default)]
    node_tiers: Vec<NodeTier>,
}

impl From<RunTomlFile> for RunToml {
    fn from(file: RunTomlFile) -> Self {
        let subject = file.subject.unwrap_or_else(|| RunSubject::Task {
            id: file.task_id.clone(),
        });
        Self {
            schema: file.schema,
            id: file.id,
            workflow: file.workflow,
            layer: file.layer,
            task_id: subject.task_id_mirror(),
            subject,
            created: file.created,
            started_by: file.started_by,
            parent: file.parent,
            lane: file.lane,
            unattended: file.unattended,
            origin: file.origin,
            tree: file.tree,
            definitions: file.definitions,
            env: file.env,
            lane_dirs: file.lane_dirs,
            todo: file.todo,
            repos: file.repos,
            inputs: file.inputs,
            attempts: file.attempts,
            test_mode: file.test_mode,
            pass_limits: file.pass_limits,
            node_tiers: file.node_tiers,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RunTomlError {
    #[error("run.toml does not parse: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("run.toml has schema {0}, this version reads {RUN_SCHEMA}")]
    Schema(u32),
    #[error("run.toml id '{0}' is not a UUID v7")]
    Id(String),
    #[error("run.toml attempt {0} names a definition commit that is not a git commit id")]
    Commit(u32),
}

impl RunToml {
    pub fn parse(text: &str) -> Result<Self, RunTomlError> {
        let run: Self = toml::from_str(text)?;
        if run.schema != RUN_SCHEMA {
            return Err(RunTomlError::Schema(run.schema));
        }
        if !is_uuid_v7(&run.id) {
            return Err(RunTomlError::Id(run.id));
        }
        // The commit is handed to git later; only a full hexadecimal id may get there.
        if let Some(attempt) = run.attempts.iter().find(|attempt| {
            attempt
                .definition_commit
                .as_deref()
                .is_some_and(|commit| !is_commit_id(commit))
        }) {
            return Err(RunTomlError::Commit(attempt.n));
        }
        Ok(run)
    }

    pub fn to_toml(&self) -> String {
        toml::to_string(self).expect("run.toml always serializes")
    }

    /// Whether the run is a test-mode run ([`RunToml::test_mode`]).
    pub fn is_test_mode(&self) -> bool {
        self.test_mode
    }

    /// The newest attempt.
    pub fn current_attempt(&self) -> Option<&Attempt> {
        self.attempts.iter().max_by_key(|attempt| attempt.n)
    }
}

/// Whether `id` is a full git commit id: 40 (SHA-1) or 64 (SHA-256) lowercase hexadecimal digits.
pub fn is_commit_id(id: &str) -> bool {
    matches!(id.len(), 40 | 64)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Whether `id` is a hyphenated UUID of version 7 with the RFC 9562 variant.
pub fn is_uuid_v7(id: &str) -> bool {
    let bytes = id.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (index, byte) in bytes.iter().enumerate() {
        let hyphen = matches!(index, 8 | 13 | 18 | 23);
        if hyphen != (*byte == b'-') || (!hyphen && !byte.is_ascii_hexdigit()) {
            return false;
        }
    }
    bytes[14] == b'7' && matches!(bytes[19].to_ascii_lowercase(), b'8' | b'9' | b'a' | b'b')
}

/// A node try that started and has not finished.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningNode {
    pub try_number: u32,
    pub pid: u32,
    pub pid_start_time: u64,
}

/// A finished node try, as `NodeFinished` recorded it.
#[derive(Debug, Clone, PartialEq)]
pub struct FinishedNode {
    pub key: NodeKey,
    pub try_number: u32,
    pub result: Option<serde_json::Value>,
    pub failure: Option<Failure>,
    pub cost_usd: f64,
    pub turns: Option<u32>,
    pub elapsed_ms: u64,
    pub session_id: Option<String>,
    /// The tokens the try used, when its runner reported them.
    pub tokens: Option<Tokens>,
    /// How the try counts when it was stopped from outside; the default for any other finish.
    pub stop: StopOptions,
    /// Whether the log had a `NodeStarted` for this try. A finish without one is still recorded:
    /// replay never invents or discards what the log says. The one finish replay makes itself is
    /// a stopped `ConsentAnswered`'s `SandboxRefused`, try 0, for each key held on the ask.
    pub had_start: bool,
}

impl FinishedNode {
    pub fn succeeded(&self) -> bool {
        self.failure.is_none()
    }
}

/// Who closes a gate a `[[gates]]` rule of the project's verified definitions matched: the gate
/// opened and closed in one write and nobody was asked.
pub const BY_POLICY: &str = "project policy";

#[derive(Debug, Clone, PartialEq)]
pub struct ClosedGate {
    pub key: NodeKey,
    pub by: String,
    pub edit: Option<serde_json::Value>,
    pub comment: Option<String>,
    /// Whether the gate it closed was a built-in's start gate (`person_only`). A static gate of
    /// the node never counts such a close as its own.
    pub person_only: bool,
}

impl ClosedGate {
    /// Whether the close sent the node back for a revision: a comment of anyone but the project's
    /// policy, which carries the rule that closed the gate in its comment and approves.
    pub fn revises(&self) -> bool {
        self.comment.is_some() && self.by != BY_POLICY
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedBranch {
    pub join: String,
    pub branch: Vec<(String, u32)>,
    pub sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenRoute {
    pub from: NodeKey,
    pub to: String,
    pub pass: u32,
}

/// The run's lifecycle as one value, derived from [`RunState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    /// No `Created` event yet (an empty log).
    New,
    Created,
    Queued,
    Running,
    Paused,
    Halted,
    Ended(EndState),
    Cancelled,
}

/// A run halted by the cost cap.
#[derive(Debug, Clone, PartialEq)]
pub struct CapReached {
    pub cap_usd: f64,
    pub cost_usd: f64,
    pub key: NodeKey,
}

impl CapReached {
    /// The reason shown in the run view, the Runs panel and the needs-you text.
    pub fn reason(&self) -> String {
        format!(
            "cost cap of ${:.2} reached at node {}",
            self.cap_usd, self.key.node
        )
    }
}

/// The pending ask to run without an OS sandbox: why, and the keys held on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentPending {
    pub reason: String,
    pub keys: Vec<NodeKey>,
}

/// One answer to an ask to run without an OS sandbox, as `ConsentAnswered` recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentAnswer {
    pub allowed: bool,
    pub by: String,
    pub at: String,
}

/// One forward merge of a parent task into a worked-ahead child's tree (`ForwardMerged`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardMerge {
    pub parent: String,
    pub commits: usize,
    pub files: Vec<String>,
    pub conflicts: Vec<String>,
    pub delayed: Option<String>,
    pub merged_at: String,
    pub told_at: Option<String>,
}

/// The state of one attempt, rebuilt from its events by [`replay`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RunState {
    pub created: bool,
    pub queued: bool,
    /// Started and not finished or interrupted.
    pub running: BTreeMap<NodeKey, RunningNode>,
    /// Every finished try in log order.
    pub finished: Vec<FinishedNode>,
    /// The sum of `cost_usd` over every finished try.
    pub cost_usd: f64,
    /// Gates open now, with their question.
    pub open_gates: BTreeMap<NodeKey, String>,
    /// The keys of `open_gates` whose gate is a built-in's start gate (`person_only`).
    pub person_only_gates: BTreeSet<NodeKey>,
    pub closed_gates: Vec<ClosedGate>,
    pub merged: Vec<MergedBranch>,
    pub routes: Vec<TakenRoute>,
    /// The highest pass each node reached, from starts and routes.
    pub passes: BTreeMap<String, u32>,
    pub paused: bool,
    pub halted: bool,
    /// Set by `CapReached`, cleared by `Resumed`: the cap, the cost and the node that crossed it.
    pub cap_reached: Option<CapReached>,
    /// Keys the log marked interrupted and that have not started again. The value is the try that
    /// was running, `None` when the key was not running when interrupted.
    pub interrupted: BTreeMap<NodeKey, Option<RunningNode>>,
    /// Keys the run is held on, with why, until a resume or a new try of the key.
    pub held: BTreeMap<NodeKey, Failure>,
    /// The definition revision in use: `None` until a `DefinitionReloaded`, meaning revision 0.
    pub definition_rev: Option<u32>,
    /// How the attempt ended. A failed end is not final: retry step reruns the failed key in the
    /// same attempt, so a later `NodeStarted`, `DefinitionReloaded` or `person_only` `GateOpened`
    /// (a built-in's start gate standing for the rerun's start) clears it.
    pub ended: Option<(EndState, Option<Failure>)>,
    pub cancelled: bool,
    /// For each key restarted by a retry step (the first `NodeStarted`, or `person_only`
    /// `GateOpened` standing for one, after a failed `Ended` or after the `DefinitionReloaded` of
    /// a fresh retry), the number of failed finishes it had
    /// then. Automatic retries count only the failures after it, so a retry step gives the node
    /// its full `retries` again.
    pub retry_floors: BTreeMap<NodeKey, usize>,
    /// Events after the attempt closed (`Cancelled`, or `Ended` succeeded) that were not applied:
    /// a closed attempt never runs again (a restart is a new attempt with its own log), so they
    /// can only be damage; the count lets the caller flag them. A `NodeFinished` after the close
    /// is still applied (a try cancelled mid-run reports its cost) and not counted here.
    pub ignored_after_end: usize,
    /// Set by `ConsentAsked`, cleared by `ConsentAnswered`, and by a `Resumed` or new start that
    /// leaves no key held on it. Never a grant: no field of the run state says a run may go
    /// unsandboxed.
    pub consent_pending: Option<ConsentPending>,
    /// Every `ConsentAnswered` in log order.
    pub consent_history: Vec<ConsentAnswer>,
    /// The graph edits submitted for each key whose landing has not ended yet in the log, in
    /// order: `(project, change id)`. A `GraphEditsLanded` of the change or a later finish of the
    /// key removes it.
    pub graph_edits_submitted: BTreeMap<NodeKey, Vec<(String, String)>>,
    /// Every graph edit change submitted for each key since its last finish, landed or not, in
    /// order: `(project, change id)`. Only a finish of the key removes it, so a try rerun after a
    /// crash (a later `NodeStarted` with no finish between) still finds the changes its earlier
    /// fields landed and gives them back instead of applying their batches again.
    pub graph_edits_since_finish: BTreeMap<NodeKey, Vec<(String, String)>>,
    /// The graph edits that landed, by node name: what a later node reads as
    /// `nodes.<node>.graph_edits`.
    pub graph_edits: BTreeMap<String, LandedGraphEdits>,
    /// Every `GraphEditsStaged`, in log order.
    pub graph_edits_staged: Vec<StagedGraphEdits>,
    /// Set by `Ending`, cleared only by `Ended`: the run waits at its success end while its
    /// staged graph edits land. The inner value is the change they were made into, once made (a
    /// later `Ending` with an id replaces `None`, never the other way).
    pub ending: Option<Option<String>>,
    /// The change id of every `Ending` of the attempt, in log order, kept after `Ended`: a
    /// change that landed is never made again.
    pub ending_changes: Vec<String>,
    /// The note of the run's `Ended`, if it has one.
    pub end_note: Option<String>,
    /// The repositories each merge key merged in this attempt (`RepoMerged`), in log order with
    /// the new head of each; a repository is listed once, with its last head.
    pub repos_merged: BTreeMap<NodeKey, Vec<RepoMerge>>,
    /// The open environment waits, by key (`None` for a wait of the whole run). Set by
    /// `EnvWaitStarted`, updated by `EnvRechecked`, removed by `EnvWaitCleared`.
    pub env_waits: BTreeMap<WaitKey, EnvWait>,
    /// How many waits each key has started in the attempt: what tells a late recheck of an
    /// earlier wait from one of the wait open now.
    pub env_wait_count: BTreeMap<WaitKey, u32>,
    /// How many cleanups ran for each open wait (`EnvCleanupRan`, a cancelled one not counted);
    /// gone once the wait clears.
    pub env_cleanups: BTreeMap<WaitKey, u32>,
    /// Node keys whose wait cleared and that have not started since: the scheduler offers each
    /// to start again, whatever its last finish says.
    pub env_cleared: BTreeSet<NodeKey>,
    /// The indices in `finished` of the environment failures a cleared wait answered: they do
    /// not count against `retries`.
    pub env_waited_finishes: BTreeSet<usize>,
    /// The trees a start held for its start preflight left to make, once its refusal became a
    /// wait of the whole run (`StartDeferred`): what a reload rebuilds the hold from.
    pub deferred_start: Option<DeferredStart>,
    /// How many times each key resumed its agent session (`SessionResumed`).
    pub resumes: BTreeMap<NodeKey, u32>,
    /// The seconds the run waited on usage limits, summed over the usage waits that cleared
    /// (from each wait's `since` to the `at` of its clear).
    pub usage_wait_seconds: u64,
    /// The last usage limit each key's try stopped at (`UsageLimited`).
    pub usage_limits: BTreeMap<NodeKey, UsageLimitStop>,
    /// Where each key's tries were routed, in log order (`NodeRouted`).
    pub routed: BTreeMap<NodeKey, Vec<RoutedTry>>,
    /// What the tool-call policy did in each key's tries (`PolicyTally`).
    pub policy_tallies: BTreeMap<NodeKey, PolicyCounts>,
    /// The `ask_once` rules the last finished try of each key refused a call under for want of
    /// consent (its `PolicyTally`); none when that try recorded no tally.
    pub policy_asked: BTreeMap<NodeKey, Vec<String>>,
    /// The `ask_once` rules a person allowed for this run (`PolicyConsented`): the consent rows
    /// every later try's `policy.json` carries.
    pub policy_consents: BTreeSet<String>,
    /// The forward merges of a parent's commits into this worked-ahead child's tree, in log
    /// order (`ForwardMerged`).
    pub forward_merges: Vec<ForwardMerge>,
    /// The work-ahead notices given to the agent, as `(n, at)` in log order (`WorkAheadNotice`).
    pub work_ahead_notices: Vec<(u32, String)>,
    /// The questions held for a person, by key (`QuestionHeld`, removed by `QuestionAnswered`).
    pub questions: BTreeMap<NodeKey, Question>,
    /// The blocked steps, with the stop-list item each stopped on (`Blocked`, removed by
    /// `Unblocked`).
    pub blocked: BTreeMap<NodeKey, StopItem>,
    /// Keys a person let go past their stop: the same stop is not made of them again.
    pub unblocked: BTreeSet<NodeKey>,
    /// Every decision of the run, in log order (`DecisionRecorded`).
    pub decisions: Vec<RecordedDecision>,
    /// How many questions of each node an unattended run took the default of.
    pub question_decisions: BTreeMap<String, u32>,
    /// What the next try of each answered key is told, until it starts.
    pub replies: BTreeMap<NodeKey, Reply>,
    /// The phase of the success end's checks running now: set by `Verifying`, cleared by the
    /// phase's `Verified`, by `Ended` and by a new start of a node.
    pub verifying: Option<VerifyPhase>,
    /// Set by a passed `Verified { Pre }`: the checks before the advance never run again for
    /// this success end. Cleared only by a new start of a node (the run went on working).
    pub pre_passed: bool,
    /// Set by a passed `Verified { Post }`, cleared by `Verifying { Post }`, `Ended` and a new
    /// start: the run passed every check and only its `Ended` is missing.
    pub post_passed: bool,
    /// Set by `Advancing`, cleared by `Ended` and a new start: the advance of the run's todo
    /// (the inner value is its id) may have happened.
    pub advancing: Option<Option<String>>,
    /// The verification process running now under [`NodeKey::verify_pre`], never among
    /// `running`: no node of the run.
    pub verify_running: Option<RunningNode>,
    /// The last `Judged` of the success end, cleared by a new start of a node.
    pub judged: Option<Judgment>,
    /// The digest of `StartFingerprint`: what the attempt started from.
    pub start_fingerprint: Option<String>,
    /// The open prerequisite waits, by key (`PrereqWaitStarted`, removed by `PrereqWaitCleared`
    /// and by a new start of the key).
    pub prereq_waits: BTreeMap<NodeKey, PrereqWait>,
    /// How many prerequisites each key reported (its `PrereqWaitStarted` events), cleared waits
    /// included.
    pub prereq_reports: BTreeMap<NodeKey, u32>,
    /// The last `PrereqCannotArrive` of each open prerequisite wait: what the run log last said
    /// of why it cannot arrive. The writer's re-evaluation decides how the wait stands now; this
    /// is what it starts from after a restart, and what it does not append twice in a row.
    pub prereq_cannot_arrive: BTreeMap<NodeKey, CannotArrive>,
    /// The indices in `finished` of the finishes whose prerequisite report a wait answered.
    pub prereq_finishes: BTreeSet<usize>,
    /// What a test-mode run refused, in log order (`TestModeRefused`).
    pub test_mode_refusals: Vec<TestModeRefusal>,
    /// The keys placed elsewhere and not finished or returned, with their placement request
    /// (`FanPlaced`). Each is also in `running`, with try 1 and no process.
    pub placed: BTreeMap<NodeKey, String>,
    /// The spreading fan-out instances the log placed or kept (`FanPlaced`, `FanKept`): never
    /// offered for placement again.
    pub fans_handled: BTreeSet<NodeKey>,
    /// The width chosen for each auto fan-out instance (`FanWidthChosen`).
    pub fan_widths: BTreeMap<NodeKey, u32>,
    /// Every `FilesLanded`, in log order: what [`crate::branch_files::latest`] reads.
    pub files_landed: Vec<LandedFiles>,
    /// The tries of each key over the whole log, events after the close included: what
    /// [`RunState::next_try`] answers from.
    pub tries: Tries,
    /// The start gate of each key over the whole log, events after the close included: what
    /// [`RunState::start_gate_approved`] answers from.
    pub start_gates: BTreeMap<NodeKey, StartGateFold>,
    /// Whether the log has a start, a gate or a merge anywhere, events after the close included.
    pub begun: bool,
}

/// The tries of every key, folded from the whole log by the rules of [`next_try`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tries {
    by_key: BTreeMap<NodeKey, TryCount>,
}

/// The tries of one key: its `NodeStarted` events and its placements that did not come back
/// unfinished, and whether it is placed now (only a placed key comes back).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TryCount {
    pub tries: u32,
    pub placed: bool,
}

impl Tries {
    /// The number of the next try of `key`, as [`next_try`] gives it.
    pub fn next_try(&self, key: &NodeKey) -> u32 {
        self.by_key.get(key).map_or(0, |count| count.tries) + 1
    }

    fn fold(&mut self, event: &Event) {
        match event {
            Event::NodeStarted { key, .. } => {
                let count = self.by_key.entry(key.clone()).or_default();
                count.tries += 1;
                count.placed = false;
            }
            Event::FanPlaced { keys, .. } => {
                // A key named twice in one placement is one try, as `contains` counts it.
                for key in keys.iter().collect::<BTreeSet<_>>() {
                    let count = self.by_key.entry(key.clone()).or_default();
                    count.tries += 1;
                    count.placed = true;
                }
            }
            Event::FanReturned { key, .. } => {
                if let Some(count) = self.by_key.get_mut(key)
                    && count.placed
                {
                    count.tries = count.tries.saturating_sub(1);
                    count.placed = false;
                }
            }
            Event::NodeFinished { key, .. } => {
                if let Some(count) = self.by_key.get_mut(key) {
                    count.placed = false;
                }
            }
            Event::Interrupted { keys } => {
                for key in keys {
                    if let Some(count) = self.by_key.get_mut(key) {
                        count.placed = false;
                    }
                }
            }
            _ => {}
        }
    }
}

/// The start gate of one key, folded by the rules of [`start_gate_approved`]: the question of
/// the last `person_only` `GateOpened` not closed yet, and the last close since the last open or
/// start, as who closed it and the `person_only` question it closed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartGateFold {
    pub asked: Option<String>,
    pub closed: Option<(String, Option<String>)>,
}

impl StartGateFold {
    fn fold(gates: &mut BTreeMap<NodeKey, StartGateFold>, event: &Event) {
        match event {
            Event::GateOpened {
                key,
                question,
                person_only,
            } => {
                gates.insert(
                    key.clone(),
                    StartGateFold {
                        asked: person_only.then(|| question.clone()),
                        closed: None,
                    },
                );
            }
            Event::GateClosed { key, by, .. } => {
                let gate = gates.entry(key.clone()).or_default();
                gate.closed = Some((by.clone(), gate.asked.take()));
            }
            Event::NodeStarted { key, .. } => {
                gates.remove(key);
            }
            _ => {}
        }
    }
}

/// The files one try landed (`FilesLanded`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LandedFiles {
    pub key: NodeKey,
    pub try_number: u32,
    pub round: u32,
    pub files: Vec<crate::branch_files::FileEntry>,
}

/// One refusal of a test-mode run (`TestModeRefused`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestModeRefusal {
    pub key: NodeKey,
    pub what: String,
    pub detail: String,
}

/// One repository a merge key merged (`RepoMerged`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoMerge {
    pub repo: String,
    pub head: String,
}

/// The graph edits one try staged for the run's end (`GraphEditsStaged`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedGraphEdits {
    pub key: NodeKey,
    pub try_number: u32,
    pub created: BTreeMap<String, String>,
}

/// The graph edits of one node that landed: the project and commit of the last landing, and the
/// ids its creates got by ref, across every landing of the node.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct LandedGraphEdits {
    pub project: String,
    pub commit: String,
    pub created: BTreeMap<String, String>,
}

impl RunState {
    pub fn lifecycle(&self) -> Lifecycle {
        if self.cancelled {
            Lifecycle::Cancelled
        } else if let Some((state, _)) = &self.ended {
            Lifecycle::Ended(*state)
        } else if self.halted {
            Lifecycle::Halted
        } else if self.paused {
            Lifecycle::Paused
        } else if !self.running.is_empty() || !self.finished.is_empty() {
            Lifecycle::Running
        } else if self.queued {
            Lifecycle::Queued
        } else if self.created {
            Lifecycle::Created
        } else {
            Lifecycle::New
        }
    }

    /// Whether the attempt is closed for good: cancelled, or ended succeeded. A failed run is not
    /// over; it stays active until a retry or a cancel (Cancel on a Failed run closes it out).
    pub fn is_over(&self) -> bool {
        self.cancelled || matches!(self.ended, Some((EndState::Succeeded, _)))
    }

    /// The judge's halt the run is still halted on: its last `Judged` said `halt`, nothing
    /// resumed it since and no person passed it (`Verified { Pre, PassedByPerson }`, which a
    /// crash may leave before the `Resumed` that follows it).
    pub fn judge_halt(&self) -> Option<&Judgment> {
        self.judged.as_ref().filter(|judgment| {
            self.halted && !self.pre_passed && judgment.verdict == JudgeVerdict::Halt
        })
    }

    /// The last finished try of `key`.
    pub fn last_finish(&self, key: &NodeKey) -> Option<&FinishedNode> {
        self.finished
            .iter()
            .rev()
            .find(|finished| &finished.key == key)
    }

    /// What the run waits on a person or the environment for, first by precedence: a person
    /// first (an open gate, a check held with no verdict that is not an environment wait, an
    /// environment wait only a person can clear), then the environment. `None` when it waits on
    /// neither.
    pub fn attention(&self) -> Option<Attention> {
        if let Some((key, question)) = self.open_gates.iter().next() {
            let mut text = format!("Waiting on you: gate at {}", key.node);
            if !question.is_empty() {
                text.push_str(&format!(": {question}"));
            }
            return Some(Attention::WaitingOnYou(text));
        }
        if let Some(question) = self.questions.values().next() {
            return Some(Attention::WaitingOnYou(format!(
                "Waiting on you: question: {}",
                question.question
            )));
        }
        if let Some(stop) = self.blocked.values().next() {
            return Some(Attention::WaitingOnYou(format!(
                "Waiting on you: stop list, {}",
                stop.label()
            )));
        }
        if let Some((key, failure)) = self.held.iter().find(|(key, failure)| {
            failure.reason == FailureReason::CheckNoVerdict
                && !self.env_waits.contains_key(&Some((*key).clone()))
        }) {
            let mut text = format!("Waiting on you: {}, {}", failure.reason.label(), key.node);
            if !failure.detail.is_empty() {
                text.push_str(&format!(": {}", failure.detail));
            }
            return Some(Attention::WaitingOnYou(text));
        }
        if let Some((key, wait)) = self
            .env_waits
            .iter()
            .find(|(_, wait)| wait.action == WaitAction::Ask)
        {
            return Some(Attention::WaitingOnYou(wait.text(key.as_ref())));
        }
        if let Some(judgment) = self.judge_halt() {
            return Some(Attention::WaitingOnYou(judgment.halt_text()));
        }
        if let Some((key, wait)) = self.env_waits.iter().next() {
            return Some(Attention::WaitingOnEnvironment(wait.text(key.as_ref())));
        }
        self.prereq_waits
            .values()
            .next()
            .map(|wait| Attention::WaitingOnWork(wait.text()))
    }

    /// The prerequisite waits the log calls for and does not have yet: a key whose last try
    /// ended with a result carrying a prerequisite report that no wait answered, and that is
    /// neither running nor parked already. Empty for a run that ended or was cancelled. What the
    /// runtime appends while unattended runs are on, also after a crash between a finish and its
    /// wait.
    pub fn prereqs_due(&self) -> Vec<(NodeKey, PrereqReport)> {
        if self.cancelled || self.ended.is_some() {
            return Vec::new();
        }
        let mut last: BTreeMap<&NodeKey, usize> = BTreeMap::new();
        for (index, finished) in self.finished.iter().enumerate() {
            last.insert(&finished.key, index);
        }
        last.into_iter()
            .filter(|(key, index)| {
                !self.prereq_finishes.contains(index)
                    && !self.running.contains_key(*key)
                    && !self.interrupted.contains_key(*key)
                    && !self.prereq_waits.contains_key(*key)
                    && !self.env_cleared.contains(*key)
            })
            .filter_map(|(key, index)| {
                let report = PrereqReport::from_result(self.finished[index].result.as_ref()?)?;
                Some((key.clone(), report))
            })
            .collect()
    }

    /// The environment waits the log calls for and does not have yet, with the failure of each:
    /// a node key whose last try failed with an environment failure, and a check held with no
    /// verdict. Each key whose wait cleared, and every failure a cleared wait answered, is left
    /// out, as is everything of a run that ended or was cancelled. What the runtime appends once
    /// environment waits are on, also after a crash between a finish and its wait.
    pub fn env_waits_due(&self) -> Vec<(NodeKey, Failure)> {
        if self.cancelled || self.ended.is_some() {
            return Vec::new();
        }
        let mut last: BTreeMap<&NodeKey, usize> = BTreeMap::new();
        for (index, finished) in self.finished.iter().enumerate() {
            last.insert(&finished.key, index);
        }
        let waits = |key: &NodeKey| {
            self.env_waits.contains_key(&Some(key.clone())) || self.env_cleared.contains(key)
        };
        let mut due: Vec<(NodeKey, Failure)> = Vec::new();
        for (key, index) in last {
            let Some(failure) = &self.finished[index].failure else {
                continue;
            };
            if failure.class != FailureClass::Environment
                || self.env_waited_finishes.contains(&index)
                || self.running.contains_key(key)
                || self.interrupted.contains_key(key)
                || waits(key)
            {
                continue;
            }
            due.push((key.clone(), failure.clone()));
        }
        for (key, failure) in &self.held {
            if failure.reason == FailureReason::CheckNoVerdict
                && !waits(key)
                && !due.iter().any(|(due, _)| due == key)
            {
                due.push((key.clone(), failure.clone()));
            }
        }
        due
    }

    /// The agent session the next try of `key` resumes, with why: the key was answered (a
    /// question, a decision or a stop; [`RunState::replies`]) and its last try named its session,
    /// or its usage wait cleared and has not started since, and its last try stopped at the usage
    /// limit in a session it named. `None` otherwise, so a key a start gate held (it never ran)
    /// or whose resumed session was lost starts a new session.
    pub fn resume_due(&self, key: &NodeKey) -> Option<(String, ResumeWhy)> {
        if !self.env_cleared.contains(key) {
            return None;
        }
        let last = self.last_finish(key)?;
        // An answered question, a decision or an answered stop resumes the session it was in.
        if let Some(reply) = self.replies.get(key) {
            return Some((last.session_id.clone()?, reply.why));
        }
        if last.failure.as_ref()?.reason != FailureReason::UsageLimit {
            return None;
        }
        let session = self
            .usage_limits
            .get(key)
            .and_then(|stop| stop.session_id.clone())
            .or_else(|| last.session_id.clone())?;
        Some((session, ResumeWhy::UsageLimit))
    }

    /// The number of the next try of `key`, exactly as [`next_try`] gives it over the log this
    /// state was folded from.
    pub fn next_try(&self, key: &NodeKey) -> u32 {
        self.tries.next_try(key)
    }

    /// Whether the start gate of `key` asking exactly `question` is approved by `person` and not
    /// yet spent, exactly as [`start_gate_approved`] gives it over the log this state was folded
    /// from.
    pub fn start_gate_approved(&self, key: &NodeKey, question: &str, person: &str) -> bool {
        self.start_gates
            .get(key)
            .and_then(|gate| gate.closed.as_ref())
            .is_some_and(|(by, asked)| by == person && asked.as_deref() == Some(question))
    }

    /// Whether the log has started anything, a try or a gate, or merged a branch.
    pub fn has_begun(&self) -> bool {
        self.begun
    }
}

/// Seconds from `since` to `at`, both RFC 3339; 0 when either cannot be read or `at` is earlier.
pub fn seconds_between(since: &str, at: &str) -> u64 {
    let parse = |text: &str| chrono::DateTime::parse_from_rfc3339(text).ok();
    match (parse(since), parse(at)) {
        (Some(since), Some(at)) => u64::try_from((at - since).num_seconds()).unwrap_or(0),
        _ => 0,
    }
}

/// A failure with its key, computed when an old record has none.
fn with_key(failure: &Option<Failure>) -> Option<Failure> {
    failure.clone().map(|mut failure| {
        failure.ensure_key();
        failure
    })
}

/// Rebuilds the run state from its events. Pure: the same events always give the same state.
///
/// After a failed `Ended` every event still applies, and a `NodeStarted` (retry step), a
/// `person_only` `GateOpened` (a retry step of a built-in that asks before it starts) or a
/// `DefinitionReloaded` (retry step fresh) makes the run live again; a `Cancelled` closes it.
/// Once the attempt is over ([`RunState::is_over`]) only `NodeFinished` and `RepoMerged` still
/// apply, so a try's cost and a merge that happened are never lost; the lifecycle stays as it
/// closed, and every other event is counted in `ignored_after_end`.
pub fn replay(events: &[Event]) -> RunState {
    Replayer::from_events(events).into_state()
}

/// The fold of [`replay`] one event at a time: what a live run keeps instead of replaying its
/// whole log for every look at its state. Pushing a log's events gives exactly the state
/// [`replay`] gives for that log.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Replayer {
    state: RunState,
    /// Set when a failed end is reopened; the next start is the key the retry step reruns.
    retry_pending: bool,
}

impl Replayer {
    /// A fold of no events: the state is [`RunState::default`].
    pub fn new() -> Self {
        Self::default()
    }

    /// The fold of `events`, in order.
    pub fn from_events(events: &[Event]) -> Self {
        let mut replayer = Self::new();
        replayer.extend(events);
        replayer
    }

    /// Folds each of `events` in order, as [`Replayer::push`] does.
    pub fn extend<'a>(&mut self, events: impl IntoIterator<Item = &'a Event>) {
        for event in events {
            self.push(event);
        }
    }

    /// The state folded so far. Applies nothing.
    pub fn state(&self) -> &RunState {
        &self.state
    }

    pub fn into_state(self) -> RunState {
        self.state
    }

    /// Folds one more event.
    pub fn push(&mut self, event: &Event) {
        let state = &mut self.state;
        // The log queries scan the raw log, so they see every event, after the close too.
        state.tries.fold(event);
        StartGateFold::fold(&mut state.start_gates, event);
        if matches!(
            event,
            Event::NodeStarted { .. } | Event::GateOpened { .. } | Event::BranchMerged { .. }
        ) {
            state.begun = true;
        }
        if state.is_over() {
            // A finish touches only the running, finished and cost fields, never the lifecycle.
            // A repository merged by a try stopped by the cancel is merged all the same.
            match event {
                Event::NodeFinished { .. }
                | Event::RepoMerged { .. }
                | Event::FilesLanded { .. } => apply(state, event),
                _ => state.ignored_after_end += 1,
            }
            return;
        }
        // A built-in's start gate opened by a retry step stands for the start it holds back.
        // A start gate's wait on a retry step's key reopens a failed end as the start would have.
        // A verification process is no start of a node.
        if state.ended.is_some()
            && !matches!(event, Event::NodeStarted { key, .. } if key.is_verify())
            && matches!(
                event,
                Event::NodeStarted { .. }
                    | Event::DefinitionReloaded { .. }
                    | Event::GateOpened {
                        person_only: true,
                        ..
                    }
                    | Event::EnvWaitStarted { key: Some(_), .. }
            )
        {
            state.ended = None;
            self.retry_pending = true;
        }
        // The rerun key's floor is set at its start, or at the start gate or environment wait
        // that stands for it: the gate's approval must find the key with its retries given back,
        // not failed again.
        let rerun_key = match event {
            Event::NodeStarted { key, .. }
            | Event::GateOpened {
                key,
                person_only: true,
                ..
            }
            | Event::EnvWaitStarted { key: Some(key), .. }
                if self.retry_pending =>
            {
                Some(key)
            }
            _ => None,
        };
        if let Some(key) = rerun_key
            && !key.is_verify()
        {
            let failed = state
                .finished
                .iter()
                .filter(|finished| &finished.key == key && !finished.succeeded())
                .count();
            state.retry_floors.insert(key.clone(), failed);
            self.retry_pending = false;
        }
        apply(state, event);
    }
}

/// The number of the next try of `key`: one more than its tries so far, which are its
/// `NodeStarted` events and its placements (`FanPlaced`) that did not come back unfinished
/// (`FanReturned`).
pub fn next_try(events: &[Event], key: &NodeKey) -> u32 {
    let mut tries: u32 = 0;
    // Whether the key is placed now: only a placed key comes back.
    let mut placed = false;
    for event in events {
        match event {
            Event::NodeStarted { key: started, .. } if started == key => {
                tries += 1;
                placed = false;
            }
            Event::FanPlaced { keys, .. } if keys.contains(key) => {
                tries += 1;
                placed = true;
            }
            Event::FanReturned { key: returned, .. } if returned == key && placed => {
                tries = tries.saturating_sub(1);
                placed = false;
            }
            Event::NodeFinished { key: finished, .. } if finished == key => placed = false,
            Event::Interrupted { keys } if keys.contains(key) => placed = false,
            _ => {}
        }
    }
    tries + 1
}

/// Whether the start gate of `key` asking exactly `question` is approved and not yet spent: the
/// key's last `GateClosed` is `person`'s and closes a `person_only` `GateOpened` with that
/// question, and no `NodeStarted` of the key came after it. A changed question, a close by
/// anyone else or a start since all ask again.
pub fn start_gate_approved(events: &[Event], key: &NodeKey, question: &str, person: &str) -> bool {
    let mut asked: Option<&str> = None;
    let mut approved = false;
    for event in events {
        match event {
            Event::GateOpened {
                key: opened,
                question: text,
                person_only,
            } if opened == key => {
                asked = person_only.then_some(text.as_str());
                approved = false;
            }
            Event::GateClosed {
                key: closed, by, ..
            } if closed == key => {
                approved = by == person && asked == Some(question);
                asked = None;
            }
            Event::NodeStarted { key: started, .. } if started == key => {
                asked = None;
                approved = false;
            }
            _ => {}
        }
    }
    approved
}

fn bump_pass(state: &mut RunState, node: &str, pass: u32) {
    let entry = state.passes.entry(node.to_string()).or_insert(pass);
    *entry = (*entry).max(pass);
}

/// Drops from the pending ask every key no longer held on it (a resume or a new start moved it
/// on), and the ask itself once no key is left: an ask with nothing held is not pending, so a
/// later ask starts a new one and an answer finds nothing to answer.
fn prune_consent(state: &mut RunState) {
    let held = &state.held;
    if let Some(pending) = state.consent_pending.as_mut() {
        pending.keys.retain(|key| {
            held.get(key)
                .is_some_and(|failure| failure.reason == FailureReason::SandboxRequired)
        });
        if pending.keys.is_empty() {
            state.consent_pending = None;
        }
    }
}

/// `key` starts again once its question, decision or stop is answered: offered to start whatever
/// its last try says, and a failure that try ended with is not counted against `retries`.
fn rerun_from_answer(state: &mut RunState, key: &NodeKey) {
    if state.running.contains_key(key) {
        return;
    }
    if let Some(index) = state
        .finished
        .iter()
        .rposition(|finished| &finished.key == key)
        && !state.finished[index].succeeded()
    {
        state.env_waited_finishes.insert(index);
    }
    state.interrupted.remove(key);
    state.env_cleared.insert(key.clone());
}

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many events [`apply`] applied on this thread: what tells a test that reading the state
    /// folds nothing again.
    pub(crate) static APPLIED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Runs `check` and leaves the count of [`applied_events`] as it was: for a test-build assertion
/// that replays a log, so the replay does not count as an application of the engine's.
#[cfg(any(test, feature = "test-support"))]
pub fn without_counting<T>(check: impl FnOnce() -> T) -> T {
    let before = applied_events();
    let result = check();
    APPLIED.with(|applied| applied.set(before));
    result
}

/// How many events [`apply`] applied on this thread so far, for tests of other crates.
#[cfg(any(test, feature = "test-support"))]
pub fn applied_events() -> usize {
    APPLIED.with(std::cell::Cell::get)
}

fn apply(state: &mut RunState, event: &Event) {
    #[cfg(any(test, feature = "test-support"))]
    APPLIED.with(|applied| applied.set(applied.get() + 1));
    match event {
        Event::Created => state.created = true,
        Event::Queued => state.queued = true,
        Event::NodeStarted {
            key,
            try_number,
            pid,
            pid_start_time,
        } if key.is_verify() => {
            state.verify_running = Some(RunningNode {
                try_number: *try_number,
                pid: *pid,
                pid_start_time: *pid_start_time,
            });
        }
        Event::NodeFinished {
            key,
            try_number,
            cost_usd,
            ..
        } if key.is_verify() => {
            if state
                .verify_running
                .as_ref()
                .is_some_and(|running| running.try_number == *try_number)
            {
                state.verify_running = None;
            }
            state.cost_usd += cost_usd;
        }
        Event::NodeStarted {
            key,
            try_number,
            pid,
            pid_start_time,
        } => {
            // The run went on working: its success end, when it comes, is verified anew.
            state.verifying = None;
            state.pre_passed = false;
            state.post_passed = false;
            state.advancing = None;
            state.judged = None;
            state.interrupted.remove(key);
            state.held.remove(key);
            // A start spends the key's start gate: a cancelled one is recorded as a failed try.
            if state.person_only_gates.remove(key) {
                state.open_gates.remove(key);
            }
            state.env_cleared.remove(key);
            state.replies.remove(key);
            state.questions.remove(key);
            state.blocked.remove(key);
            state.prereq_waits.remove(key);
            state.prereq_cannot_arrive.remove(key);
            bump_pass(state, &key.node, key.pass);
            state.running.insert(
                key.clone(),
                RunningNode {
                    try_number: *try_number,
                    pid: *pid,
                    pid_start_time: *pid_start_time,
                },
            );
            prune_consent(state);
        }
        Event::NodeFinished {
            key,
            try_number,
            result,
            failure,
            cost_usd,
            turns,
            elapsed_ms,
            session_id,
            confinement_refusals: _,
            tokens,
            stop,
        } => {
            let had_start = match state.running.get(key) {
                Some(running) if running.try_number == *try_number => {
                    state.running.remove(key);
                    state.placed.remove(key);
                    true
                }
                _ => false,
            };
            // The try's landing ended with its finish (a refusal fails it).
            state.graph_edits_submitted.remove(key);
            state.graph_edits_since_finish.remove(key);
            // What an earlier try asked is no question of this one: its `PolicyTally`, if any,
            // follows and says what it asked.
            state.policy_asked.remove(key);
            state.cost_usd += cost_usd;
            state.finished.push(FinishedNode {
                key: key.clone(),
                try_number: *try_number,
                result: result.clone(),
                failure: with_key(failure),
                cost_usd: *cost_usd,
                turns: *turns,
                elapsed_ms: *elapsed_ms,
                session_id: session_id.clone(),
                tokens: *tokens,
                stop: *stop,
                had_start,
            });
        }
        Event::GateOpened {
            key,
            question,
            person_only,
        } => {
            state.open_gates.insert(key.clone(), question.clone());
            if *person_only {
                // It stands where the key's start would: a resume or a retry step that asked
                // instead of starting leaves the key waiting on the gate, not interrupted or held.
                state.interrupted.remove(key);
                state.held.remove(key);
                state.person_only_gates.insert(key.clone());
            } else {
                state.person_only_gates.remove(key);
            }
        }
        Event::GateClosed {
            key,
            by,
            edit,
            comment,
        } => {
            let person_only =
                state.open_gates.remove(key).is_some() && state.person_only_gates.remove(key);
            state.closed_gates.push(ClosedGate {
                key: key.clone(),
                by: by.clone(),
                edit: edit.clone(),
                comment: comment.clone(),
                person_only,
            });
        }
        Event::BranchMerged { join, branch, sha } => state.merged.push(MergedBranch {
            join: join.clone(),
            branch: branch.clone(),
            sha: sha.clone(),
        }),
        Event::RouteTaken { from, to, pass } => {
            bump_pass(state, to, *pass);
            state.routes.push(TakenRoute {
                from: from.clone(),
                to: to.clone(),
                pass: *pass,
            });
        }
        Event::Paused => state.paused = true,
        Event::Halted => state.halted = true,
        Event::CapReached {
            cap_usd,
            cost_usd,
            key,
        } => {
            state.halted = true;
            state.cap_reached = Some(CapReached {
                cap_usd: *cap_usd,
                cost_usd: *cost_usd,
                key: key.clone(),
            });
        }
        Event::Resumed => {
            state.paused = false;
            state.halted = false;
            state.cap_reached = None;
            state.held.clear();
            prune_consent(state);
        }
        Event::Held { key, failure } => {
            state
                .held
                .insert(key.clone(), with_key(&Some(failure.clone())).unwrap());
            prune_consent(state);
        }
        Event::Interrupted { keys } => {
            for key in keys {
                if key.is_verify() {
                    // A stopped verification process leaves nothing to resume: its phase
                    // re-runs from its start.
                    state.verify_running = None;
                    continue;
                }
                let running = state.running.remove(key);
                state.placed.remove(key);
                state.interrupted.insert(key.clone(), running);
            }
        }
        Event::DefinitionReloaded { rev } => state.definition_rev = Some(*rev),
        Event::Ended {
            state: end,
            failure,
            note,
        } => {
            state.ended = Some((*end, with_key(failure)));
            state.ending = None;
            state.end_note = note.clone();
            state.verifying = None;
            state.post_passed = false;
            state.advancing = None;
        }
        Event::Verifying { phase } => {
            state.verifying = Some(*phase);
            if *phase == VerifyPhase::Post {
                state.post_passed = false;
            }
        }
        Event::Verified { phase, outcome } => {
            if state.verifying == Some(*phase) {
                state.verifying = None;
            }
            if outcome.passed() {
                match phase {
                    VerifyPhase::Pre => state.pre_passed = true,
                    VerifyPhase::Post => state.post_passed = true,
                }
            }
        }
        Event::Judged { verdict, why } => {
            if *verdict == JudgeVerdict::Halt {
                state.halted = true;
            }
            state.judged = Some(Judgment {
                verdict: *verdict,
                why: why.clone(),
            });
        }
        Event::Advancing { todo_id } => state.advancing = Some(todo_id.clone()),
        Event::StartFingerprint { digest } => state.start_fingerprint = Some(digest.clone()),
        Event::TestModeRefused { key, what, detail } => {
            state.test_mode_refusals.push(TestModeRefusal {
                key: key.clone(),
                what: what.clone(),
                detail: detail.clone(),
            });
        }
        Event::FanPlaced { fan, request, keys } => {
            state.fans_handled.insert(fan.clone());
            for key in keys {
                bump_pass(state, &key.node, key.pass);
                state.running.insert(
                    key.clone(),
                    RunningNode {
                        try_number: 1,
                        pid: 0,
                        pid_start_time: 0,
                    },
                );
                state.placed.insert(key.clone(), request.clone());
            }
        }
        Event::FanKept { fan, .. } => {
            state.fans_handled.insert(fan.clone());
        }
        Event::FanWidthChosen { fan, width, over } => {
            state.fan_widths.insert(fan.clone(), *width);
            // The auto items are the fan's items under `over`, wherever the branches run.
            if let Some(over) = over
                && let Some(finished) = state
                    .finished
                    .iter_mut()
                    .rev()
                    .find(|finished| finished.key == *fan && finished.succeeded())
            {
                let items = serde_json::Value::Array(crate::scheduler::auto_fan_values(*width));
                match finished.result.as_mut() {
                    Some(serde_json::Value::Object(map)) => {
                        map.insert(over.clone(), items);
                    }
                    _ => {
                        finished.result = Some(serde_json::json!({ over.as_str(): items }));
                    }
                }
            }
        }
        // No finished try: the key's next start is its first, and no retry is spent.
        Event::FanReturned { key, .. } => {
            if state.placed.remove(key).is_some() {
                state.running.remove(key);
            }
        }
        Event::GraphEditsStaged {
            key,
            try_number,
            created,
        } => {
            // Staged ids are what later nodes name, as landed ones are.
            state
                .graph_edits
                .entry(key.node.clone())
                .or_default()
                .created
                .extend(created.iter().map(|(name, id)| (name.clone(), id.clone())));
            state.graph_edits_staged.push(StagedGraphEdits {
                key: key.clone(),
                try_number: *try_number,
                created: created.clone(),
            });
        }
        Event::Ending { change_id } => {
            match (&state.ending, change_id) {
                (Some(Some(_)), None) => {}
                _ => state.ending = Some(change_id.clone()),
            }
            if let Some(id) = change_id
                && !state.ending_changes.contains(id)
            {
                state.ending_changes.push(id.clone());
            }
        }
        Event::Cancelled => state.cancelled = true,
        // Informational: a run handed over while it waits at its end (`Ending`) keeps `ending`, so
        // the process that loads it parks it and lands its graph edits from where they were.
        Event::HandedOver { .. } => {}
        Event::FilesLanded {
            key,
            try_number,
            round,
            files,
        } => state.files_landed.push(LandedFiles {
            key: key.clone(),
            try_number: *try_number,
            round: *round,
            files: files.clone(),
        }),
        Event::RepoMerged { key, repo, head } => {
            let merged = state.repos_merged.entry(key.clone()).or_default();
            match merged.iter_mut().find(|merge| &merge.repo == repo) {
                Some(merge) => merge.head = head.clone(),
                None => merged.push(RepoMerge {
                    repo: repo.clone(),
                    head: head.clone(),
                }),
            }
        }
        Event::GraphEditsSubmitted {
            key,
            project,
            change_id,
        } => {
            let change = (project.clone(), change_id.clone());
            for submitted in [
                &mut state.graph_edits_submitted,
                &mut state.graph_edits_since_finish,
            ] {
                let submitted = submitted.entry(key.clone()).or_default();
                if !submitted.contains(&change) {
                    submitted.push(change.clone());
                }
            }
        }
        Event::GraphEditsLanded {
            key,
            project,
            change_id,
            commit,
            created,
        } => {
            if let Some(submitted) = state.graph_edits_submitted.get_mut(key) {
                submitted.retain(|(_, id)| id != change_id);
                if submitted.is_empty() {
                    state.graph_edits_submitted.remove(key);
                }
            }
            let landed = state.graph_edits.entry(key.node.clone()).or_default();
            landed.project = project.clone();
            landed.commit = commit.clone();
            landed
                .created
                .extend(created.iter().map(|(name, id)| (name.clone(), id.clone())));
        }
        Event::ChecksDrained { key } => {
            state.running.remove(key);
        }
        Event::ConsentAsked { key, reason } => {
            state.held.insert(
                key.clone(),
                Failure::new(
                    FailureReason::SandboxRequired,
                    Some(key.clone()),
                    reason.clone(),
                ),
            );
            let pending = state.consent_pending.get_or_insert_with(|| ConsentPending {
                reason: reason.clone(),
                keys: Vec::new(),
            });
            if !pending.keys.contains(key) {
                pending.keys.push(key.clone());
            }
        }
        Event::EnvWaitStarted { key, wait } => {
            let mut wait = wait.clone();
            wait.reading = None;
            state.env_waits.insert(key.clone(), wait);
            *state.env_wait_count.entry(key.clone()).or_insert(0) += 1;
            if let Some(key) = key {
                state.env_cleared.remove(key);
            }
        }
        Event::EnvRechecked { key, reading, .. } => {
            if let Some(wait) = state.env_waits.get_mut(key) {
                wait.reading = Some(reading.clone());
            }
        }
        // What a cleanup did shows in the log; the wait goes on until cleared. The tries are
        // counted, so a restarted writer knows how many ran.
        Event::EnvCleanupRan { key, outcome, .. } => {
            if outcome != CLEANUP_CANCELLED && state.env_waits.contains_key(key) {
                *state.env_cleanups.entry(key.clone()).or_insert(0) += 1;
            }
        }
        Event::StartDeferred { trees } => {
            state.deferred_start = Some(trees.clone());
        }
        Event::EnvWaitCleared { key, by: _, at } => {
            // A second clear of the same wait finds nothing and changes nothing.
            let removed = state.env_waits.remove(key);
            state.env_cleanups.remove(key);
            if let (Some(wait), Some(at)) = (&removed, at)
                && wait.reason == FailureReason::UsageLimit
            {
                state.usage_wait_seconds += seconds_between(&wait.since, at);
            }
            if removed.is_some()
                && let Some(key) = key
            {
                // Only the environment failure (or check with no verdict) the wait answered goes
                // uncounted: never a task failure before a start gate's wait, nor a finish the
                // key has started again since.
                if !state.running.contains_key(key)
                    && let Some(index) = state
                        .finished
                        .iter()
                        .rposition(|finished| &finished.key == key)
                    && state.finished[index]
                        .failure
                        .as_ref()
                        .is_some_and(|failure| {
                            failure.class == FailureClass::Environment
                                || failure.reason == FailureReason::CheckNoVerdict
                        })
                {
                    state.env_waited_finishes.insert(index);
                }
                if !state.running.contains_key(key) {
                    // A key a quit interrupted that waited reruns from the clear, with no
                    // second resume.
                    state.interrupted.remove(key);
                    state.env_cleared.insert(key.clone());
                }
            }
        }
        Event::UsageLimited {
            key,
            runner,
            resets_at,
            session_id,
        } => {
            state.usage_limits.insert(
                key.clone(),
                UsageLimitStop {
                    runner: runner.clone(),
                    resets_at: resets_at.clone(),
                    session_id: session_id.clone(),
                },
            );
        }
        Event::NodeRouted {
            key,
            route,
            commit,
            effort_dropped,
        } => {
            state
                .routed
                .entry(key.clone())
                .or_default()
                .push(RoutedTry {
                    route: route.clone(),
                    commit: commit.clone(),
                    effort_dropped: *effort_dropped,
                });
        }
        Event::PolicyTally {
            key,
            refused,
            counted,
            stopped,
            asked,
        } => {
            let counts = state.policy_tallies.entry(key.clone()).or_default();
            counts.refused += refused;
            counts.counted += counted;
            counts.stopped += stopped;
            counts.tries += 1;
            state.policy_asked.insert(key.clone(), asked.clone());
        }
        Event::PolicyConsented { rule, .. } => {
            state.policy_consents.insert(rule.clone());
        }
        // Informational: the probe is no try; its cost is the ledger's to show.
        Event::UsageProbe { .. } => {}
        Event::ForwardMerged {
            parent,
            commits,
            files,
            conflicts,
            delayed,
            merged_at,
            told_at,
        } => state.forward_merges.push(ForwardMerge {
            parent: parent.clone(),
            commits: *commits,
            files: files.clone(),
            conflicts: conflicts.clone(),
            delayed: delayed.clone(),
            merged_at: merged_at.clone(),
            told_at: told_at.clone(),
        }),
        Event::WorkAheadNotice { n, at } => state.work_ahead_notices.push((*n, at.clone())),
        Event::SessionResumed { key, n, .. } => {
            let resumes = state.resumes.entry(key.clone()).or_insert(0);
            *resumes = (*resumes).max(*n);
        }
        Event::SessionLost { key, why: _ } => {
            // The lost try is not counted against `retries`, and the key reruns from its start.
            if !state.running.contains_key(key)
                && let Some(index) = state
                    .finished
                    .iter()
                    .rposition(|finished| &finished.key == key)
            {
                state.env_waited_finishes.insert(index);
                state.interrupted.remove(key);
                state.env_cleared.insert(key.clone());
            }
        }
        Event::QuestionHeld { key, question } => {
            state.questions.insert(key.clone(), question.clone());
        }
        Event::PrereqWaitStarted { key, wait } => {
            *state.prereq_reports.entry(key.clone()).or_insert(0) += 1;
            if let Some(index) = state
                .finished
                .iter()
                .rposition(|finished| &finished.key == key)
            {
                state.prereq_finishes.insert(index);
            }
            state.env_cleared.remove(key);
            state.replies.remove(key);
            state.prereq_cannot_arrive.remove(key);
            state.prereq_waits.insert(key.clone(), wait.clone());
        }
        Event::PrereqCannotArrive { key, why } => {
            // Only of an open wait: a late one after a clear changes nothing.
            if state.prereq_waits.contains_key(key) {
                state.prereq_cannot_arrive.insert(key.clone(), why.clone());
            }
        }
        Event::PrereqWaitCleared { key, by, text } => {
            // A second clear finds no open wait and changes nothing.
            if let Some(wait) = state.prereq_waits.remove(key) {
                state.prereq_cannot_arrive.remove(key);
                let reply = match by {
                    PrereqCleared::Reached => Reply {
                        why: ResumeWhy::Prerequisite,
                        text: text.clone(),
                        answered: text.clone(),
                    },
                    PrereqCleared::Person { .. } => Reply {
                        why: ResumeWhy::Answer,
                        text: text.clone(),
                        answered: format!("{}\n{text}", wait.text()),
                    },
                };
                state.replies.insert(key.clone(), reply);
                rerun_from_answer(state, key);
            }
        }
        Event::QuestionAnswered { key, answer, by: _ } => {
            // A second answer finds nothing held and changes nothing.
            if let Some(question) = state.questions.remove(key) {
                state.replies.insert(
                    key.clone(),
                    Reply {
                        why: ResumeWhy::Answer,
                        text: format!("Answer: {answer}"),
                        answered: format!("{}\n{answer}", question.question),
                    },
                );
                rerun_from_answer(state, key);
            }
        }
        Event::DecisionRecorded {
            key,
            decision_id,
            decision,
            resumes,
        } => {
            state.decisions.push(RecordedDecision {
                key: key.clone(),
                id: decision_id.clone(),
                decision: decision.clone(),
            });
            if *resumes {
                *state
                    .question_decisions
                    .entry(key.node.clone())
                    .or_insert(0) += 1;
                state.replies.insert(
                    key.clone(),
                    Reply {
                        why: ResumeWhy::Decision,
                        text: decision_resume_text(&decision.default),
                        answered: format!("{}\n{}", decision.question, decision.default),
                    },
                );
                rerun_from_answer(state, key);
            }
        }
        Event::Blocked { key, stop } => {
            state.blocked.insert(key.clone(), stop.clone());
        }
        Event::Unblocked {
            key,
            by: _,
            answer,
            rerun,
        } => {
            let Some(stop) = state.blocked.remove(key) else {
                return;
            };
            state.unblocked.insert(key.clone());
            let failed = state
                .last_finish(key)
                .is_some_and(|finished| !finished.succeeded());
            if *rerun {
                state.replies.remove(key);
                rerun_from_answer(state, key);
            } else if let Some(answer) = answer {
                state.replies.insert(
                    key.clone(),
                    Reply {
                        why: ResumeWhy::Answer,
                        text: format!("Answer: {answer}"),
                        answered: format!("stop list, {}\n{answer}", stop.label()),
                    },
                );
                rerun_from_answer(state, key);
            } else if failed {
                rerun_from_answer(state, key);
            }
        }
        Event::ConsentAnswered { allowed, by, at } => {
            state.consent_history.push(ConsentAnswer {
                allowed: *allowed,
                by: by.clone(),
                at: at.clone(),
            });
            let Some(pending) = state.consent_pending.take() else {
                return;
            };
            for key in pending.keys {
                // Only keys still held on this ask: a key that a resume or a new start moved on
                // is not this answer's to release.
                let held_on_ask = state
                    .held
                    .get(&key)
                    .is_some_and(|failure| failure.reason == FailureReason::SandboxRequired);
                if !held_on_ask {
                    continue;
                }
                state.held.remove(&key);
                if !*allowed {
                    // Nothing ran: the refusal is recorded as a finish without a start, try 0.
                    state.finished.push(FinishedNode {
                        key: key.clone(),
                        try_number: 0,
                        result: None,
                        failure: Some(Failure::new(
                            FailureReason::SandboxRefused,
                            Some(key.clone()),
                            format!("nothing ran ({})", pending.reason),
                        )),
                        cost_usd: 0.0,
                        turns: None,
                        elapsed_ms: 0,
                        session_id: None,
                        tokens: None,
                        stop: StopOptions::default(),
                        had_start: false,
                    });
                }
            }
        }
    }
}

/// How far the landing of a run's staged graph edits at its success end has come.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Ending {
    /// No `Ending` yet, or the run ended.
    #[default]
    Idle,
    /// Waiting at the end while the graph edits land, no change made yet.
    Landing,
    /// Waiting at the end; the edits were made into this change.
    Made(String),
}

/// Whether the advance of the run's todo may have happened.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Advancing {
    #[default]
    Idle,
    /// The advance of the todo (its id, when it has one) may have happened.
    Advancing { todo_id: Option<String> },
}

/// The checks of a success end: which phase runs and which passed for good. A phase that
/// verifies after the post checks passed cannot be told apart from the end of the run, so
/// `VerifyingPost` holds no `post_passed`: starting the post checks clears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndPhase {
    Idle { pre_passed: bool, post_passed: bool },
    VerifyingPre { pre_passed: bool, post_passed: bool },
    VerifyingPost { pre_passed: bool },
}

impl Default for EndPhase {
    fn default() -> Self {
        Self::Idle {
            pre_passed: false,
            post_passed: false,
        }
    }
}

impl EndPhase {
    fn parts(&self) -> (Option<VerifyPhase>, bool, bool) {
        match *self {
            Self::Idle {
                pre_passed,
                post_passed,
            } => (None, pre_passed, post_passed),
            Self::VerifyingPre {
                pre_passed,
                post_passed,
            } => (Some(VerifyPhase::Pre), pre_passed, post_passed),
            Self::VerifyingPost { pre_passed } => (Some(VerifyPhase::Post), pre_passed, false),
        }
    }

    fn from_parts(verifying: Option<VerifyPhase>, pre_passed: bool, post_passed: bool) -> Self {
        match verifying {
            None => Self::Idle {
                pre_passed,
                post_passed,
            },
            Some(VerifyPhase::Pre) => Self::VerifyingPre {
                pre_passed,
                post_passed,
            },
            Some(VerifyPhase::Post) => {
                debug_assert!(!post_passed, "verifying the post checks with them passed");
                Self::VerifyingPost { pre_passed }
            }
        }
    }

    /// The phase running now.
    pub fn verifying(&self) -> Option<VerifyPhase> {
        self.parts().0
    }

    pub fn pre_passed(&self) -> bool {
        self.parts().1
    }

    pub fn post_passed(&self) -> bool {
        self.parts().2
    }
}

/// The state of a run's success end, one method per event that moves it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SuccessEnd {
    pub ending: Ending,
    /// The change id of every `Ending` of the attempt, kept after `Ended`.
    pub changes: Vec<String>,
    /// The note of the run's `Ended`, if it has one.
    pub note: Option<String>,
    pub checks: EndPhase,
    pub advancing: Advancing,
    pub judged: Option<Judgment>,
}

impl SuccessEnd {
    pub fn verifying(&self) -> Option<VerifyPhase> {
        self.checks.verifying()
    }

    pub fn pre_passed(&self) -> bool {
        self.checks.pre_passed()
    }

    pub fn post_passed(&self) -> bool {
        self.checks.post_passed()
    }

    /// The run went on working: its success end, when it comes, is verified anew.
    pub fn node_started(&mut self) {
        self.checks = EndPhase::default();
        self.advancing = Advancing::Idle;
        self.judged = None;
    }

    pub fn ended(&mut self, note: Option<String>) {
        let (_, pre_passed, _) = self.checks.parts();
        self.ending = Ending::Idle;
        self.note = note;
        self.checks = EndPhase::Idle {
            pre_passed,
            post_passed: false,
        };
        self.advancing = Advancing::Idle;
    }

    pub fn verifying_phase(&mut self, phase: VerifyPhase) {
        let (_, pre_passed, post_passed) = self.checks.parts();
        self.checks = match phase {
            VerifyPhase::Pre => EndPhase::VerifyingPre {
                pre_passed,
                post_passed,
            },
            VerifyPhase::Post => EndPhase::VerifyingPost { pre_passed },
        };
    }

    pub fn verified(&mut self, phase: VerifyPhase, passed: bool) {
        let (mut verifying, mut pre_passed, mut post_passed) = self.checks.parts();
        if verifying == Some(phase) {
            verifying = None;
        }
        if passed {
            match phase {
                VerifyPhase::Pre => pre_passed = true,
                VerifyPhase::Post => post_passed = true,
            }
        }
        self.checks = EndPhase::from_parts(verifying, pre_passed, post_passed);
    }

    /// Records the judgment; true when it halts the run.
    pub fn judged(&mut self, verdict: JudgeVerdict, why: &str) -> bool {
        self.judged = Some(Judgment {
            verdict,
            why: why.to_string(),
        });
        verdict == JudgeVerdict::Halt
    }

    pub fn advancing(&mut self, todo_id: Option<String>) {
        self.advancing = Advancing::Advancing { todo_id };
    }

    /// A change made is never replaced by an `Ending` without one.
    pub fn ending(&mut self, change_id: Option<String>) {
        match (&self.ending, &change_id) {
            (Ending::Made(_), None) => {}
            (_, Some(id)) => self.ending = Ending::Made(id.clone()),
            (_, None) => self.ending = Ending::Landing,
        }
        if let Some(id) = change_id
            && !self.changes.contains(&id)
        {
            self.changes.push(id);
        }
    }
}
