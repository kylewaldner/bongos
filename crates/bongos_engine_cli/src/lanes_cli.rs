//! The command line of the lanes: `bongos lanes ...`, `bongos run` and `bongos host ...`, and the
//! words of the features built on them: `bongos trigger`, `bongos queue`, `bongos pool`,
//! `bongos profile`, `bongos wait`, `bongos decision`, `bongos ledger`, `bongos github` and
//! `bongos checks`.
//!
//! Each command reaches the process that holds the project's state writer, whatever it is (a
//! window or an engine host process), over the project's socket. With no writer, `lanes start`,
//! `run`, `trigger fire`, `queue push`, `wait probe`, `wait answer`, `wait unblock`, `decision accept` and
//! `decision overturn` start an engine host; `status`, `dry-run`, `pick`,
//! `profile`, `trigger list`, `queue list` and `pool status` run the app binary once in its read
//! mode and start nothing; the other commands say no lanes are running (or, for `queue requeue`
//! and `queue close`, that nothing was changed). `trigger`, `queue`, `pool`, `wait` and
//! `decision` carry their subcommands to the writer as an extension command of the same name
//! (`HostCommands::register` in the writer serves it; `wait` and `decision` are refused there
//! while `unattended_runs.enabled` is off). The command line never names a person, so the writer
//! records its answers and decisions as from the command line. `profile` needs only `work.enabled` and
//! `project_repository.enabled`; `trigger`, `queue` and `pool` need `lanes.enabled` and
//! `pools.enabled`; every other word needs `lanes.enabled`. Everything that touches the machine
//! (settings, project list, `host.json`, the socket, the app binary) goes through [`Env`], so the
//! dispatch is tested with fakes and no display. This module links only serde and the wire
//! format of the project socket, never the app.
//!
//! Exit codes: 0 done; 1 refused (message on stderr); 2 usage or project not found; 3 the host
//! could not start (its log path is printed); 4 protocol or version mismatch; 5 the headless set up
//! words ([`hosted_setup_cli`]) are done but a step is pending.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROFILES_DIR, STATE_DIR};
use clap::{CommandFactory as _, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};

#[path = "checks_cli.rs"]
mod checks_cli;
#[path = "github_branch.rs"]
mod github_branch;
#[path = "github_dispatch.rs"]
mod github_dispatch;
#[path = "github_job.rs"]
mod github_job;
#[path = "hosted_setup_cli.rs"]
mod hosted_setup_cli;
#[path = "records_cli.rs"]
pub mod records_cli;

/// The first words that make `bongos` run this module instead of opening paths.
pub const WORDS: [&str; 14] = [
    "lanes", "run", "host", "trigger", "queue", "pool", "profile", "wait", "decision", "ledger",
    "github", "project", "checks", "records",
];

/// What the engine host answers a request with when the writer moves to another process.
pub const MOVING_REFUSAL: &str = "the writer is moving; retry";

/// The text of the refusal when `lanes.enabled` is off.
pub const LANES_OFF: &str = "lanes are off (lanes.enabled); open the project in a window";

/// The text of the refusal when `pools.enabled` is off.
pub const POOLS_OFF: &str = "pools are off (pools.enabled)";

/// The text of the refusal when `github_lanes.enabled` is off.
pub const GITHUB_OFF: &str = "GitHub-hosted lanes are off (github_lanes.enabled)";

/// `github_lanes.enabled` when the settings do not name it: the value of `default.json`.
pub const GITHUB_LANES_DEFAULT: bool = true;

/// `github_lanes.job_budget` when the settings do not name it: the value of `default.json`.
pub const JOB_BUDGET_DEFAULT: bool = true;

/// The text of the refusal when `work.enabled` is off.
pub const WORK_OFF: &str = "work is off (work.enabled)";

/// The text of the refusal when `project_repository.enabled` is off.
pub const PROJECT_REPOSITORY_OFF: &str =
    "project repositories are off (project_repository.enabled)";

/// The file in the state folder where a scheduled firing that found no project is recorded, one
/// JSON line each, for a person to see what a timer missed.
pub const MISSES_FILE: &str = "scheduled-misses.jsonl";

/// The schema a `status --json` document names.
pub const STATUS_SCHEMA: &str = "lanes-status 1";

/// The schema a `pool status --json` document names.
pub const POOLS_SCHEMA: &str = "pools-status 1";

/// The schema a `queue list --json` document names.
pub const QUEUE_ITEMS_SCHEMA: &str = "queue-items 1";

/// The schema a `trigger list --json` document names.
pub const TRIGGERS_SCHEMA: &str = "triggers 1";

pub const EXIT_DONE: i32 = 0;
pub const EXIT_REFUSED: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_HOST_START: i32 = 3;
pub const EXIT_PROTOCOL: i32 = 4;
/// The headless set up words are done but a step is pending (a pull request to merge, a verify
/// to answer).
pub const EXIT_PENDING: i32 = 5;

/// Whether `first` (the argument after the program name) is one of the words of this module.
pub fn is_lanes_word(first: Option<&str>) -> bool {
    first.is_some_and(|first| WORDS.contains(&first))
}

#[derive(Parser, Debug)]
#[command(name = "bongos", disable_version_flag = true)]
struct LanesCli {
    /// The project, by name, id or folder (default: the project whose folder holds the current
    /// directory, else the only project).
    #[arg(long, global = true, value_name = "name|id|path")]
    project: Option<String>,
    #[command(subcommand)]
    word: Word,
}

#[derive(Subcommand, Debug)]
enum Word {
    /// Control the lanes of a project.
    Lanes {
        #[command(subcommand)]
        verb: LanesWord,
    },
    /// Start a workflow run by hand.
    Run {
        workflow: String,
        /// The task, by id or path.
        #[arg(long)]
        task: String,
        /// Wait for room instead of refusing when the workflow is at its limit.
        #[arg(long)]
        queue: bool,
        #[arg(long, value_enum)]
        unattended: Option<OnOff>,
    },
    /// Control the engine host process of a project.
    Host {
        #[command(subcommand)]
        verb: HostWord,
    },
    /// Triggers.
    Trigger {
        #[command(subcommand)]
        verb: TriggerWord,
    },
    /// The queue of runs waiting for room.
    Queue {
        #[command(subcommand)]
        verb: QueueWord,
    },
    /// The pools of runs.
    Pool {
        #[command(subcommand)]
        verb: PoolWord,
    },
    /// Project profiles: install, uninstall and verify, read from the project without a running host.
    Profile {
        /// What the profile reads are told, as they are written.
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Waits on the environment of unattended runs.
    Wait {
        #[command(subcommand)]
        verb: WaitWord,
    },
    /// The decisions unattended runs took for a person.
    Decision {
        #[command(subcommand)]
        verb: DecisionWord,
    },
    /// The ledger of unattended runs: jobs, waits, decisions and throughput, read from the
    /// project without a running host.
    Ledger {
        /// `jobs [--since <time>] [--json]`, `waits`, `decisions` or `throughput`, as written.
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// GitHub-hosted lanes: what they need, their switches and caps, and their jobs.
    Github {
        #[command(subcommand)]
        verb: GithubWord,
    },
    /// The project itself: its authority, handed over without a window.
    Project {
        #[command(subcommand)]
        verb: ProjectWord,
    },
    /// Task checks: the flaky test registry.
    Checks {
        #[command(subcommand)]
        verb: checks_cli::ChecksWord,
    },
    /// Record logs: list the records of a log, read from the project's main.
    Records {
        #[command(subcommand)]
        verb: records_cli::RecordsWord,
    },
}

#[derive(Subcommand, Debug)]
enum ProjectWord {
    /// Hand the project's authority over to the other system (also written `hand over`), after a
    /// proof of a person.
    HandOver {
        /// The system the authority moves to; it must be the other than the project's now.
        #[arg(long, value_enum)]
        to: Option<System>,
        /// Do not ask before handing over; the proof of a person is still acquired.
        #[arg(long)]
        yes: bool,
        /// Print the plan and stop.
        #[arg(long)]
        dry_run: bool,
    },
}

/// A system that can hold a project's authority.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum System {
    Local,
    Github,
}

#[derive(Subcommand, Debug)]
enum GithubWord {
    /// What the hosted lanes need on GitHub and whether each is there.
    Requirements {
        #[arg(long)]
        json: bool,
    },
    /// The switches and caps of the hosted settings.
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Start a hosted job by dispatching its workflow.
    Dispatch {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run one hosted job of a lane kind in the foreground: start the engine host of the
    /// checkout, prepare it, run its lane until it is at rest, stop the host.
    Job {
        /// The hosted lane kind; the job runs its lane `<kind>-1`.
        #[arg(long)]
        kind: Option<String>,
        /// The firing a scheduled trigger's workflow run carries (the generated workflow passes
        /// it when its `FIRING` input is set); the dispatcher's record names it.
        #[arg(long)]
        firing: Option<String>,
    },
    /// Give back the hosted job's work and claim: push the lane's task branch, then release
    /// the claim the engine still holds (`--kind`, `--class <end class>`, `--until <unix>`).
    Finish {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Clone the repositories and set the credentials a hosted job needs.
    Prepare,
    /// Write the workflow files set up proposes for the private project repository `owner/name`
    /// of an example project whose workflows another repository hosts (no project is read) into
    /// a directory, one written path per line. Its caps follow `github_lanes.job_budget`.
    GenerateFiles {
        /// The project repository, `owner/name`.
        repository: String,
        /// The directory the files are written under.
        directory: String,
        /// The definitions commit written in each file's header; git's null id when not given.
        #[arg(long)]
        definitions_commit: Option<String>,
    },
    /// Verify a hosted runner and the workflow files on the host, and record the result for the
    /// window that asked (`--nonce <nonce>`).
    VerifyJob {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Write the keys of a profile's keyed caches (`--profile <profile>`) to the step's output
    /// file, read from the warm repository with its own token.
    CacheKey {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Write whether each keyed cache of a profile (`--profile <profile>`) saves, as `save-<n>`
    /// outputs of the step, from the repository's cache usage and quota.
    CacheBudget {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Delete the old entries of a profile's keyed caches (`--profile <profile>`), keeping each
    /// cache's newest versions and its current key; always exits 0.
    CachePrune {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Make the folders of one keyed cache of a profile (`--profile <profile> --index <n>`) ready
    /// for its restore, inside the runner's home and workspace only, and write `placed=true` to
    /// the step's output file when every path is ready.
    CachePlace {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Measure one keyed cache of a profile (`--profile <profile> --index <n>`) against its cap,
    /// evict the oldest entries of the profile's caches to make room, and write `fit-<n>` to the
    /// step's output file; always exits 0.
    CacheFit {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run one phase of a profile's warm job (`--profile <profile> --phase checkout|build`):
    /// clone the warm repository and write its caches' keys to the step's output file, or run
    /// the profile's `[warm]` command in that clone.
    Warm {
        #[arg(num_args = 0.., allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Run one branch of a fan-out spread over hosted jobs in the foreground: start the engine
    /// host of the checkout, prepare it, run the branch's node, push its branch and write its
    /// result, stop the host.
    Branch {
        /// The id of the fan request.
        #[arg(long)]
        request: Option<String>,
        /// The round of the request this job runs.
        #[arg(long)]
        round: Option<u32>,
        /// The index of the branch this job runs.
        #[arg(long)]
        index: Option<u32>,
    },
    /// Print the evidence record a hosted run pushed, read fresh from the remote.
    Evidence {
        /// The id of the run.
        run: String,
    },
    /// Release a task kept halted, so a lane takes it again: its record loses its kept state and
    /// its note, in one write that records who released it (a job, an agent or the command line)
    /// and why. A task a fix item or a lane holds is refused.
    Release {
        /// The task, by id.
        task: String,
        /// Why the task is released.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Clear the recorded pause of the hosted lanes, so the next pass dispatches again; the clear
    /// is recorded with who cleared it (a job, an agent or the command line) and why.
    ClearPause {
        /// Why the pause is cleared.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Set up the hosted workflows without a window (also written `set up`), after a proof of a
    /// person.
    SetUp {
        /// Do not ask before writing; the proof of a person is still acquired.
        #[arg(long)]
        yes: bool,
        /// Print what would be written and stop.
        #[arg(long)]
        dry_run: bool,
        /// Dispatch the verify and return without waiting for it.
        #[arg(long)]
        no_wait: bool,
    },
    /// Regenerate the hosted workflow files without a window, after a proof of a person.
    Regenerate {
        /// Do not ask before writing; the proof of a person is still acquired.
        #[arg(long)]
        yes: bool,
        /// Print what would be written and stop.
        #[arg(long)]
        dry_run: bool,
    },
    /// Turn a switch of the hosted settings on or off without a window, after a proof of a person.
    Switch {
        /// The switch.
        name: String,
        #[arg(value_enum)]
        value: OnOff,
        /// Do not ask before writing; the proof of a person is still acquired.
        #[arg(long)]
        yes: bool,
    },
}

impl GithubWord {
    /// The verb as typed, and the arguments after it as the read mode of the word takes them.
    fn mode_args(&self) -> Vec<String> {
        let (verb, rest): (&str, Vec<String>) =
            match self {
                GithubWord::Requirements { json } | GithubWord::Status { json } => {
                    let verb = if matches!(self, GithubWord::Requirements { .. }) {
                        "requirements"
                    } else {
                        "status"
                    };
                    (
                        verb,
                        json.then(|| "--json".to_string()).into_iter().collect(),
                    )
                }
                GithubWord::Dispatch { args } => ("dispatch", args.clone()),
                GithubWord::Job { kind, firing } => (
                    "job",
                    kind.iter()
                        .flat_map(|kind| ["--kind".to_string(), kind.clone()])
                        .chain(
                            firing
                                .iter()
                                .flat_map(|firing| ["--firing".to_string(), firing.clone()]),
                        )
                        .collect(),
                ),
                GithubWord::Finish { args } => ("finish", args.clone()),
                GithubWord::Prepare => ("prepare", Vec::new()),
                GithubWord::GenerateFiles {
                    repository,
                    directory,
                    definitions_commit,
                } => (
                    "generate-files",
                    [repository.clone(), directory.clone()]
                        .into_iter()
                        .chain(definitions_commit.iter().flat_map(|commit| {
                            ["--definitions-commit".to_string(), commit.clone()]
                        }))
                        .collect(),
                ),
                GithubWord::VerifyJob { args } => ("verify-job", args.clone()),
                GithubWord::CacheKey { args } => ("cache-key", args.clone()),
                GithubWord::Warm { args } => ("warm", args.clone()),
                GithubWord::CacheBudget { args } => ("cache-budget", args.clone()),
                GithubWord::CachePrune { args } => ("cache-prune", args.clone()),
                GithubWord::CachePlace { args } => ("cache-place", args.clone()),
                GithubWord::CacheFit { args } => ("cache-fit", args.clone()),
                GithubWord::Evidence { run } => ("evidence", vec![run.clone()]),
                GithubWord::Release { task, .. } => ("release", vec![task.clone()]),
                GithubWord::ClearPause { .. } => ("clear-pause", Vec::new()),
                // Taken by `hosted_setup_cli` before any read mode is named from this.
                GithubWord::SetUp { .. }
                | GithubWord::Regenerate { .. }
                | GithubWord::Switch { .. } => ("hosted-setup", Vec::new()),
                GithubWord::Branch {
                    request,
                    round,
                    index,
                } => (
                    "branch",
                    request
                        .iter()
                        .flat_map(|request| ["--request".to_string(), request.clone()])
                        .chain(
                            round
                                .iter()
                                .flat_map(|round| ["--round".to_string(), round.to_string()]),
                        )
                        .chain(
                            index
                                .iter()
                                .flat_map(|index| ["--index".to_string(), index.to_string()]),
                        )
                        .collect(),
                ),
            };
        std::iter::once("github".to_string())
            .chain(std::iter::once(verb.to_string()))
            .chain(rest)
            .collect()
    }
}

#[derive(Subcommand, Debug)]
enum DecisionWord {
    /// Agree with the default a run took.
    Accept {
        /// The decision, by id.
        id: String,
    },
    /// Say another option should have been taken: a rework change waits for a person to run
    /// project: approve.
    Overturn {
        /// The decision, by id.
        id: String,
        /// The option that should have been taken.
        option: String,
    },
}

#[derive(Subcommand, Debug)]
enum WaitWord {
    /// Recheck now what a run, a lane or a trigger waits on.
    #[command(group(clap::ArgGroup::new("target").required(true).args(["run", "lane", "trigger"])))]
    Probe {
        /// The run, by id.
        run: Option<String>,
        /// A lane waiting on the environment, like build-2.
        #[arg(long)]
        lane: Option<String>,
        /// A trigger that did not fire because of the environment.
        #[arg(long)]
        trigger: Option<String>,
    },
    /// Answer the question a run waits on you for; the run goes on with the answer.
    Answer {
        /// The run, by id.
        run: String,
        /// The step whose question to answer, like build#1; with none, the run's only one.
        #[arg(long)]
        key: Option<String>,
        /// The answer.
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Let a step blocked on the stop list go on, with an answer when one is given.
    Unblock {
        /// The run, by id.
        run: String,
        /// The blocked step, like build#1; with none, the run's only one.
        #[arg(long)]
        key: Option<String>,
        /// The answer the step resumes with.
        #[arg(num_args = 0..)]
        text: Vec<String>,
    },
    /// Say why an item waits: its chain to where it ends, and how to break a cycle.
    Explain {
        /// The item: its key (task:<id>, run:<id>, lane:<name>), its label, or its bare id.
        item: String,
        /// Print the structured answer as JSON instead of the text.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum TriggerWord {
    /// Fire a trigger by hand, or as its timer does with `--scheduled`.
    Fire {
        name: String,
        /// The firing comes from a timer: it fires the latest slot within the tolerance, and
        /// does nothing (but is recorded) outside every slot. A project that is not on this
        /// machine is recorded as a miss.
        #[arg(long)]
        scheduled: bool,
    },
    /// The declared triggers with their last firings.
    List {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum QueueWord {
    /// Push an item onto a queue.
    Push {
        queue: String,
        /// A field of the item; repeat it for each field.
        #[arg(long = "field", value_name = "name=value")]
        fields: Vec<String>,
        /// Whether the item's job runs unattended, in place of the queue's choice.
        #[arg(long, value_enum)]
        unattended: Option<OnOff>,
        /// An item or task this item comes before; repeat it for each.
        #[arg(long = "before", value_name = "ref")]
        before: Vec<String>,
        /// An item or task this item comes after; repeat it for each.
        #[arg(long = "after", value_name = "ref")]
        after: Vec<String>,
        /// Area tags the item touches, comma separated (`--areas a,b`): it waits on a started
        /// task group that has a leaf in one of them.
        #[arg(long = "areas", value_name = "tag", value_delimiter = ',')]
        areas: Vec<String>,
        /// Path globs the item touches, comma separated or repeated (`--paths 'crates/foo/**'`):
        /// it waits on a started task group that changed a file one matches. Local lanes do not
        /// check paths; a hosted pass checks them against the files a group's jobs pushed.
        #[arg(long = "paths", value_name = "glob", value_delimiter = ',')]
        paths: Vec<String>,
    },
    /// Add links to an item already in a queue: the item named, or with `--own` the item this
    /// run holds (`BONGOS_RUN_ID`).
    Link {
        /// The item, as `queue list` names it (like fixes#3), or its id.
        reference: Option<String>,
        /// Link the item the running job holds, named by `BONGOS_RUN_ID`.
        #[arg(long)]
        own: bool,
        /// An item or task the item comes before; repeat it for each.
        #[arg(long = "before", value_name = "ref")]
        before: Vec<String>,
        /// An item or task the item comes after; repeat it for each.
        #[arg(long = "after", value_name = "ref")]
        after: Vec<String>,
    },
    /// The items of a queue, or of every queue.
    List {
        queue: Option<String>,
        /// Only the items in this state.
        #[arg(long, value_parser = ["open", "claimed", "done", "exhausted", "closed"])]
        state: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Open an exhausted or closed item again.
    Requeue {
        /// The item, as `queue list` names it (like fixes#3), or its id.
        item: String,
    },
    /// Close an open or exhausted item.
    Close {
        item: String,
        #[arg(long)]
        reason: String,
    },
}

#[derive(Subcommand, Debug)]
enum PoolWord {
    /// The holds and waiters of the pools.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum LanesWord {
    Start {
        /// Stop once this task is done.
        #[arg(long)]
        until: Option<String>,
        /// Stop after this many jobs.
        #[arg(long)]
        max_jobs: Option<u32>,
        /// Work only within this task.
        #[arg(long)]
        within: Option<String>,
        #[arg(long, value_enum)]
        unattended: Option<OnOff>,
        /// Run only this lane kind (its lane `<kind>-1`); a hosted runner must name one.
        #[arg(long)]
        only_kind: Option<String>,
    },
    /// Stop one lane, or every lane, at its job boundary.
    Stop {
        lane: Option<String>,
    },
    Pause {
        lane: String,
    },
    Resume {
        lane: String,
    },
    Status {
        #[arg(long)]
        json: bool,
    },
    DryRun {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        lane: Option<String>,
    },
    Pick {
        #[arg(long)]
        lane: String,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
enum HostWord {
    Status,
    Stop {
        /// Halt running jobs now (they are interrupted) instead of at their job boundary.
        #[arg(long)]
        now: bool,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum OnOff {
    On,
    Off,
}

impl OnOff {
    fn text(self) -> &'static str {
        match self {
            OnOff::On => "on",
            OnOff::Off => "off",
        }
    }
}

/// A project on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    pub id: String,
    /// The folder's name.
    pub name: String,
    pub folder: PathBuf,
    /// The project's state folder, where `host.json` lives.
    pub state: PathBuf,
    /// The git checkout the project was named by (`--project <path>`), when it is not registered
    /// on this machine: its engine host starts with `--checkout <path>`.
    pub checkout: Option<PathBuf>,
}

/// A git checkout whose `main` holds a project's definitions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutInfo {
    /// The checkout's real path (the one its engine hashes into its cache directory).
    pub path: PathBuf,
    /// The project id its `main`'s `definitions/project.toml` names.
    pub id: String,
}

/// The process that holds a project's writer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WriterInfo {
    pub pid: u32,
    /// Whether it is a window (`false`: an engine host process).
    pub window: bool,
    /// The socket it serves; `None` when it serves none.
    pub socket: Option<PathBuf>,
}

/// Why a host did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartFailure {
    pub message: String,
    /// The host's log.
    pub log: PathBuf,
}

/// What a request to the writer ended in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RequestError {
    /// The writer refused, with its text.
    Refused(String),
    /// The protocol or the version differs, or the writer's answer cannot be read.
    Protocol(String),
    /// The writer cannot be reached.
    Unreachable(String),
}

/// A connection to the writer.
pub trait Session {
    /// Sends the command (a `HostCommand` as JSON) and returns the writer's answer.
    fn request(&self, command: Value) -> Result<Value, RequestError>;
}

/// What the app binary printed in its read mode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// A proof of a person a person's command acquired for a plan's statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonProof {
    /// The signed proof line the apply reads from its standard input.
    pub line: String,
    /// The line that says how the proof was acquired (`proof: ...`).
    pub mode: String,
}

/// Why a person's command has no proof of a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProofFailure {
    /// The proof's process answered with a refusal, with its text.
    Refused(String),
    /// The proof's process did not start, with why.
    NotStarted(String),
}

/// Everything the commands need from the machine.
pub trait Env {
    /// `lanes.enabled` of the user settings.
    fn lanes_enabled(&self) -> bool;
    /// `pools.enabled` of the user settings.
    fn pools_enabled(&self) -> bool;
    fn projects(&self) -> Result<Vec<ProjectRef>, String>;
    /// The state directory of this machine, which holds the caches of checkout engines.
    fn state_dir(&self) -> PathBuf;
    /// The checkout at `dir`, when it is a directory holding a git checkout whose `main` has
    /// `definitions/project.toml`.
    fn checkout(&self, dir: &Path) -> Option<CheckoutInfo> {
        let _ = dir;
        None
    }
    fn current_dir(&self) -> PathBuf;
    /// The live writer of the project, if any.
    fn writer(&self, project: &ProjectRef) -> Option<WriterInfo>;
    fn connect(&self, socket: &Path) -> Result<Box<dyn Session>, RequestError>;
    /// Starts an engine host. With `hand_over` a window holds the writer: the host takes it over,
    /// and this returns once the host holds it. Otherwise this returns once a writer is live.
    fn start_host(
        &self,
        project: &ProjectRef,
        reason: &str,
        hand_over: bool,
    ) -> Result<WriterInfo, StartFailure>;
    /// Runs the app binary once in its `--read` mode with `args` (`status`, `--json`, ...).
    fn read_mode(&self, project: &ProjectRef, args: &[String]) -> Result<ReadOutput, String>;
    /// `work.enabled` of the user settings.
    fn work_enabled(&self) -> bool;
    /// `project_repository.enabled` of the user settings.
    fn project_repository_enabled(&self) -> bool;
    /// `github_lanes.enabled` of the user settings; on unless the settings turn it off, as
    /// `default.json` has it.
    fn github_lanes_enabled(&self) -> bool {
        GITHUB_LANES_DEFAULT
    }
    /// Under a runner label, the user settings of the checkout `project`'s engine: the
    /// `[runner.settings]` of the profile on its `main` whose `[runner] labels` holds the label
    /// (see [`runner_settings_of`]). They stand in for the machine's settings file, as they do for
    /// the engine host. `None` elsewhere, or when no single profile lists the label.
    fn runner_settings(&self, project: &ProjectRef) -> Option<Value> {
        let _ = project;
        None
    }
    /// For a project named by its checkout (`--project <path>`): whether the `project.toml` on
    /// the checkout's `main` names the `github` authority. `None` for a registered project, or
    /// when the file cannot be read.
    fn checkout_under_github(&self, project: &ProjectRef) -> Option<bool> {
        let _ = project;
        None
    }
    /// The time now as RFC 3339 text; the one clock of the commands.
    fn now(&self) -> String;
    /// The id of the run this process belongs to (`BONGOS_RUN_ID`), when it runs inside one.
    fn run_id(&self) -> Option<String> {
        std::env::var("BONGOS_RUN_ID")
            .ok()
            .filter(|id| !id.trim().is_empty())
    }
    /// Appends `line` (one JSON document, no newline) to [`MISSES_FILE`] in the state folder.
    fn record_miss(&self, line: &str) -> Result<(), String>;
    /// Waits, for up to `limit`, until the project has no live writer: a host asked to stop is
    /// gone before the next command starts one. Whether it is gone.
    fn wait_writer_gone(&self, project: &ProjectRef, limit: std::time::Duration) -> bool {
        let _ = limit;
        self.writer(project).is_none()
    }
    /// `github_lanes.setup.headless` of the user settings; on unless the settings turn it off.
    fn github_setup_headless(&self) -> bool {
        hosted_setup_cli::HEADLESS_DEFAULT
    }
    /// `github_lanes.job_budget` of the user settings; on unless the settings turn it off, as
    /// `default.json` has it.
    fn github_job_budget(&self) -> bool {
        JOB_BUDGET_DEFAULT
    }
    /// Asks the person `question` and returns the line answered; `None` when nobody can answer.
    fn ask(&self, question: &str) -> Option<String> {
        let _ = question;
        None
    }
    /// [`Env::read_mode`] with `input` written to the mode's standard input.
    fn read_mode_input(
        &self,
        project: &ProjectRef,
        args: &[String],
        input: &str,
    ) -> Result<ReadOutput, String> {
        let _ = (project, args, input);
        Err("this program cannot hand a proof line to the read mode".to_string())
    }
    /// Acquires the proof of a person for the statement of `plan` (the document of a
    /// `hosted-setup` plan) in a person's command: this machine's keyring, or pairing at the
    /// terminal. Writes nothing.
    fn person_proof(
        &self,
        project: &ProjectRef,
        plan: &Value,
    ) -> Result<PersonProof, ProofFailure> {
        let _ = (project, plan);
        Err(ProofFailure::Refused(
            "Refused: no proof of a person (this program cannot acquire one).".to_string(),
        ))
    }
    /// Prints `text` on standard output now, before the command ends; whether it did. What it did
    /// not print stays in the command's [`Outcome`].
    fn show(&self, text: &str) -> bool {
        let _ = text;
        false
    }
    /// The value of the environment variable `name`.
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
    /// The provider this process calls itself (`github cache-key` reads a tree with it).
    fn forge(&self) -> std::sync::Arc<dyn bongos_forge::Forge> {
        std::sync::Arc::new(bongos_forge::GhForge::new())
    }
}

/// The payload of `github clear-pause` and `github release`: the actor this process is, by the
/// variables `var` looks up, and the reason when one is given.
fn acted_payload(reason: Option<&str>, var: &dyn Fn(&str) -> Option<String>) -> Value {
    let actor = bongos_hosted_model::acted::Actor::from_vars(var);
    let mut payload = json!({ "actor": actor });
    if let Some(reason) = reason {
        payload["reason"] = json!(reason);
    }
    payload
}

/// What a command printed and how it ended.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Outcome {
    fn done(text: impl Into<String>) -> Self {
        Self {
            code: EXIT_DONE,
            stdout: line(text.into()),
            stderr: String::new(),
        }
    }

    fn fail(code: i32, text: impl Into<String>) -> Self {
        Self {
            code,
            stdout: String::new(),
            stderr: line(text.into()),
        }
    }
}

fn line(mut text: String) -> String {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// `args` with a `--project` that follows the `profile` or `ledger` word moved in front of it:
/// the word passes its arguments on as they are written, which would otherwise swallow the
/// option.
fn hoist_project(args: &[String]) -> Vec<String> {
    // The word is the first argument that is not a leading `--project` and its value.
    let mut at = 0;
    while at < args.len() {
        match args[at].as_str() {
            "--project" => at += 2,
            arg if arg.starts_with("--project=") => at += 1,
            _ => break,
        }
    }
    let Some(word) = args
        .get(at)
        .filter(|word| matches!(word.as_str(), "profile" | "ledger"))
    else {
        return args.to_vec();
    };
    let mut front: Vec<String> = args[..at].to_vec();
    let mut rest = Vec::new();
    let mut tail = args[at + 1..].iter();
    while let Some(arg) = tail.next() {
        if arg == "--project" {
            front.push(arg.clone());
            if let Some(value) = tail.next() {
                front.push(value.clone());
            }
        } else if arg.starts_with("--project=") {
            front.push(arg.clone());
        } else {
            rest.push(arg.clone());
        }
    }
    front.push(word.clone());
    front.extend(rest);
    front
}

/// Runs the command `args` (the arguments after the program name) and says what it printed.
pub fn execute(args: &[String], env: &dyn Env) -> Outcome {
    let args =
        hosted_setup_cli::spell_hand_over(&hosted_setup_cli::spell_set_up(&hoist_project(args)));
    let parsed = match LanesCli::try_parse_from(
        std::iter::once("bongos".to_string()).chain(args.iter().cloned()),
    ) {
        Ok(parsed) => parsed,
        Err(error) => {
            let text = error.render().to_string();
            return if error.use_stderr() {
                Outcome::fail(EXIT_USAGE, text)
            } else {
                Outcome::done(text)
            };
        }
    };
    if let Err(text) = check_lanes(&parsed.word).and_then(|()| check_fields(&parsed.word, env)) {
        return Outcome::fail(EXIT_USAGE, text);
    }
    // Writes files and needs no project or host. Its plan is built under the machine's
    // `github_lanes.job_budget`, as set up builds it: it names no project, so no runner's
    // settings stand in for the machine's.
    if let Word::Github {
        verb:
            GithubWord::GenerateFiles {
                repository,
                directory,
                definitions_commit,
            },
    } = &parsed.word
    {
        return match bongos_hosted::generate_files::generate_files(
            repository,
            std::path::Path::new(directory),
            definitions_commit.as_deref(),
            env.github_job_budget(),
        ) {
            Ok(paths) => Outcome::done(
                paths
                    .iter()
                    .map(|path| format!("{}\n", path.display()))
                    .collect::<String>(),
            ),
            Err(text) => Outcome::fail(EXIT_USAGE, format!("github generate-files: {text}")),
        };
    }
    let project = select_project(parsed.project.as_deref(), env);
    let runner = project
        .as_ref()
        .ok()
        .and_then(|project| env.runner_settings(project));
    if let Some(text) =
        setting_off(&parsed.word, env, runner.as_ref()).or_else(|| match &parsed.word {
            Word::Github { verb } => hosted_setup_cli::setting_off(verb, env, runner.as_ref()),
            Word::Project { .. } => hosted_setup_cli::headless_off(env, runner.as_ref()),
            _ => None,
        })
    {
        return Outcome::fail(EXIT_REFUSED, text);
    }
    let project = match project {
        Ok(project) => project,
        Err(text) => {
            return match scheduled_firing(&parsed.word) {
                Some(trigger) => miss(parsed.project.as_deref(), trigger, &text, env),
                None => Outcome::fail(EXIT_USAGE, text),
            };
        }
    };
    // The process modes of the word start the checkout's engine host, which cannot run a project
    // under local authority that this machine has not added: they refuse first, as every verb does.
    if let Word::Github {
        verb:
            GithubWord::Job { .. }
            | GithubWord::Dispatch { .. }
            | GithubWord::VerifyJob { .. }
            | GithubWord::CacheKey { .. }
            | GithubWord::Warm { .. }
            | GithubWord::CacheBudget { .. }
            | GithubWord::CachePrune { .. }
            | GithubWord::CachePlace { .. }
            | GithubWord::CacheFit { .. }
            | GithubWord::Finish { .. }
            | GithubWord::Branch { .. }
            | GithubWord::Evidence { .. }
            | GithubWord::Release { .. }
            | GithubWord::ClearPause { .. }
            | GithubWord::SetUp { .. }
            | GithubWord::Regenerate { .. }
            | GithubWord::Switch { .. },
    } = &parsed.word
        && env.checkout_under_github(&project) == Some(false)
    {
        return Outcome::fail(EXIT_REFUSED, bongos_hosted::github_words::AUTHORITY_REFUSAL);
    }
    if let Word::Github { verb } = &parsed.word
        && let Some(outcome) = hosted_setup_cli::run(&project, verb, env)
    {
        return outcome;
    }
    if let Word::Project { verb } = &parsed.word {
        return hosted_setup_cli::hand_over(&project, verb, env);
    }
    if let Word::Github {
        verb: GithubWord::Job { kind, firing },
    } = &parsed.word
    {
        return match kind {
            Some(kind) => github_job::run(&project, kind, firing.as_deref(), env),
            None => Outcome::fail(EXIT_USAGE, "github job needs --kind <hosted lane kind>"),
        };
    }
    if let Word::Github {
        verb: GithubWord::Dispatch { args },
    } = &parsed.word
    {
        return github_dispatch::run(&project, args, env);
    }
    if let Word::Github {
        verb:
            GithubWord::Branch {
                request,
                round,
                index,
            },
    } = &parsed.word
    {
        return match (request, round, index) {
            (Some(request), Some(round), Some(index)) => {
                github_branch::run(&project, request, *round, *index, env)
            }
            _ => Outcome::fail(EXIT_USAGE, github_branch::USAGE),
        };
    }
    if let Word::Github {
        verb: GithubWord::Evidence { run },
    } = &parsed.word
    {
        return github_evidence(&project, run, env);
    }
    if let Word::Github {
        verb: GithubWord::Release { task, reason },
    } = &parsed.word
    {
        let mut payload = acted_payload(reason.as_deref(), &|name| env.var(name));
        payload["task"] = json!(task);
        return github_dispatch::in_host(
            &project,
            env,
            "bongos github release",
            "release",
            payload,
        );
    }
    if let Word::Github {
        verb: GithubWord::ClearPause { reason },
    } = &parsed.word
    {
        return github_dispatch::in_host(
            &project,
            env,
            "bongos github clear-pause",
            "clear-pause",
            acted_payload(reason.as_deref(), &|name| env.var(name)),
        );
    }
    if let Word::Github {
        verb: GithubWord::VerifyJob { args },
    } = &parsed.word
    {
        return match bongos_hosted::verify_job::parse_nonce(args) {
            Ok(nonce) => github_dispatch::in_host(
                &project,
                env,
                "bongos github verify-job",
                "verify-job",
                json!({ "nonce": nonce }),
            ),
            Err(text) => Outcome::fail(EXIT_USAGE, text),
        };
    }
    if let Word::Github {
        verb: GithubWord::CacheKey { args },
    } = &parsed.word
    {
        return match bongos_hosted::cache_words::parse_profile(args) {
            Ok(profile) => github_dispatch::cache_key(&project, &profile, env),
            Err(text) => Outcome::fail(EXIT_USAGE, text),
        };
    }
    if let Word::Github {
        verb: GithubWord::CacheBudget { args },
    } = &parsed.word
    {
        return match bongos_hosted::cache_words::parse_profile_of("cache-budget", args) {
            Ok(profile) => github_dispatch::cache_budget(&project, &profile, env),
            Err(text) => Outcome::fail(EXIT_USAGE, text),
        };
    }
    if let Word::Github {
        verb: GithubWord::CachePrune { args },
    } = &parsed.word
    {
        return match bongos_hosted::cache_words::parse_profile_of("cache-prune", args) {
            Ok(profile) => github_dispatch::cache_prune(&project, &profile, env),
            Err(text) => Outcome::fail(EXIT_USAGE, text),
        };
    }
    if let Word::Github {
        verb: GithubWord::CachePlace { args },
    } = &parsed.word
    {
        return match bongos_hosted::cache_place::parse_args(args) {
            Ok((profile, index)) => github_dispatch::cache_place(&project, &profile, index, env),
            Err(text) => Outcome::fail(EXIT_USAGE, text),
        };
    }
    if let Word::Github {
        verb: GithubWord::CacheFit { args },
    } = &parsed.word
    {
        return match bongos_hosted::cache_words::parse_profile_index_of("cache-fit", args) {
            Ok((profile, index)) => github_dispatch::cache_fit(&project, &profile, index, env),
            Err(text) => Outcome::fail(EXIT_USAGE, text),
        };
    }
    if let Word::Github {
        verb: GithubWord::Warm { args },
    } = &parsed.word
    {
        return match bongos_hosted::warm_job::parse_args(args) {
            Ok((profile, phase)) => github_dispatch::warm(&project, &profile, phase, env),
            Err(text) => Outcome::fail(EXIT_USAGE, text),
        };
    }
    if let Word::Github {
        verb: GithubWord::Finish { args },
    } = &parsed.word
    {
        return github_dispatch::finish(&project, args, env);
    }
    if let Word::Checks { verb } = &parsed.word {
        return run_command(&project, verb.command(Some(&project.id)), env);
    }
    let command = command_of(&parsed.word, env);
    run_command(&project, command, env)
}

/// `github evidence <run>`: prints the evidence record of a run as it is, or says none was pushed
/// and exits 1. A run id that names no record is refused before any host is asked.
fn github_evidence(project: &ProjectRef, run: &str, env: &dyn Env) -> Outcome {
    if let Err(text) = bongos_hosted::evidence::check_run_id(run) {
        return Outcome::fail(EXIT_USAGE, format!("github evidence: {text}"));
    }
    let answered = github_dispatch::in_host(
        project,
        env,
        "bongos github evidence",
        "evidence",
        json!({ "run": run }),
    );
    if answered.code != EXIT_DONE {
        return answered;
    }
    let Ok(answer) = serde_json::from_str::<Value>(answered.stdout.trim()) else {
        return Outcome::fail(
            EXIT_PROTOCOL,
            "github evidence: the host's answer is not JSON",
        );
    };
    match answer["record"].as_str() {
        Some(record) if answer["found"] == true => Outcome {
            code: EXIT_DONE,
            stdout: record.to_string(),
            stderr: String::new(),
        },
        _ => Outcome::fail(
            EXIT_REFUSED,
            format!("no evidence was pushed for run {run}"),
        ),
    }
}

/// The text naming the first setting the word needs that is off. `runner` is the settings of a
/// runner engine ([`Env::runner_settings`]): when given they are read instead of the machine's,
/// with the same defaults.
fn setting_off(word: &Word, env: &dyn Env, runner: Option<&Value>) -> Option<&'static str> {
    let on = |section: &str, default: bool, machine: &dyn Fn() -> bool| match runner {
        Some(settings) => settings[section]["enabled"].as_bool().unwrap_or(default),
        None => machine(),
    };
    if matches!(word, Word::Github { .. })
        && !on("github_lanes", GITHUB_LANES_DEFAULT, &|| {
            env.github_lanes_enabled()
        })
    {
        return Some(GITHUB_OFF);
    }
    // The writer says when `task_checks.flaky_registry` is off.
    if matches!(word, Word::Checks { .. }) {
        return None;
    }
    // Reading a record log needs no lane, pool or work setting.
    if matches!(word, Word::Records { .. }) {
        return None;
    }
    if matches!(word, Word::Profile { .. }) {
        return if !on("work", true, &|| env.work_enabled()) {
            Some(WORK_OFF)
        } else if !on("project_repository", true, &|| {
            env.project_repository_enabled()
        }) {
            Some(PROJECT_REPOSITORY_OFF)
        } else {
            None
        };
    }
    if !on("lanes", true, &|| env.lanes_enabled()) {
        return Some(LANES_OFF);
    }
    let needs_pools = matches!(
        word,
        Word::Trigger { .. } | Word::Queue { .. } | Word::Pool { .. }
    );
    (needs_pools && !on("pools", true, &|| env.pools_enabled())).then_some(POOLS_OFF)
}

/// Whether the text of a `project.toml` names the `github` authority (`[authority] system`);
/// `None` when it does not parse.
pub fn names_github_authority(project_toml: &str) -> Option<bool> {
    let table: toml::Table = toml::from_str(project_toml).ok()?;
    Some(
        table
            .get("authority")
            .and_then(|authority| authority.get("system"))
            .and_then(toml::Value::as_str)
            == Some("github"),
    )
}

/// The `[runner.settings]` of the one profile among `profiles` (folder name and text of each
/// `profile.toml` on `main`) whose `[runner] labels` holds `label`, as JSON user settings, as the
/// engine host selects it. `None` when no profile or several list the label (the engine host
/// refuses to start then, and says why). A profile that does not parse lists no label.
pub fn runner_settings_of(label: &str, profiles: &[(String, String)]) -> Option<Value> {
    let mut matching = profiles.iter().filter_map(|(name, text)| {
        let file = format!("{DEFINITIONS_DIR}/{PROFILES_DIR}/{name}/profile.toml");
        bongos_project_profile_model::parse_profile(&file, text)
            .ok()
            .filter(|profile| profile.runner.labels.iter().any(|known| known == label))
    });
    let profile = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    serde_json::to_value(&profile.runner.settings).ok()
}

/// The name of the trigger a timer fires, for a scheduled word.
fn scheduled_firing(word: &Word) -> Option<&str> {
    match word {
        Word::Trigger {
            verb:
                TriggerWord::Fire {
                    name,
                    scheduled: true,
                },
        } => Some(name),
        _ => None,
    }
}

/// A scheduled firing whose project is not on this machine: one line in [`MISSES_FILE`], exit 2.
fn miss(project: Option<&str>, trigger: &str, reason: &str, env: &dyn Env) -> Outcome {
    let line = json!({
        "at": env.now(),
        "project": project,
        "trigger": trigger,
        "reason": reason,
    });
    match env.record_miss(&line.to_string()) {
        Ok(()) => Outcome::fail(
            EXIT_USAGE,
            format!("{reason}\nthis firing was recorded in {MISSES_FILE}"),
        ),
        Err(error) => Outcome::fail(
            EXIT_USAGE,
            format!("{reason}\nthis firing could not be recorded in {MISSES_FILE}: {error}"),
        ),
    }
}

/// Appends one line to [`MISSES_FILE`] in `state`, creating the folder and the file.
pub fn append_miss(state: &Path, line: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    std::fs::create_dir_all(state)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(state.join(MISSES_FILE))?;
    // One write, so lines of two timers never mix.
    file.write_all(format!("{line}\n").as_bytes())
}

/// The lane names in the arguments must look like `build-2`.
fn check_lanes(word: &Word) -> Result<(), String> {
    let lanes: Vec<&String> = match word {
        Word::Lanes { verb } => match verb {
            LanesWord::Stop { lane } => lane.iter().collect(),
            LanesWord::Pause { lane }
            | LanesWord::Resume { lane }
            | LanesWord::Pick { lane, .. } => {
                vec![lane]
            }
            LanesWord::DryRun { lane, .. } => lane.iter().collect(),
            LanesWord::Start { .. } | LanesWord::Status { .. } => Vec::new(),
        },
        Word::Wait {
            verb: WaitWord::Probe { lane, .. },
        } => lane.iter().collect(),
        _ => Vec::new(),
    };
    for lane in lanes {
        let valid = lane.rsplit_once('-').is_some_and(|(kind, index)| {
            !kind.is_empty() && index.parse::<u32>().is_ok_and(|index| index >= 1)
        });
        if !valid {
            return Err(format!("{lane} is not a lane (like build-2)"));
        }
    }
    Ok(())
}

/// The `--field name=value` arguments of a push, as a map; a field with no name, no `=` or a name
/// given twice is a usage error.
fn parse_fields(fields: &[String]) -> Result<serde_json::Map<String, Value>, String> {
    let mut parsed = serde_json::Map::new();
    for field in fields {
        let Some((name, value)) = field.split_once('=') else {
            return Err(format!("--field {field}: write it name=value"));
        };
        if name.is_empty() {
            return Err(format!("--field {field}: the field has no name"));
        }
        if parsed.insert(name.to_string(), json!(value)).is_some() {
            return Err(format!("--field {name} is given twice"));
        }
    }
    Ok(parsed)
}

/// The item a `queue link` names: its reference, or the run's own item under `--own`. A usage
/// error when neither or both are given, when `--own` has no `BONGOS_RUN_ID`, or when no link is
/// asked for.
fn link_target(
    reference: &Option<String>,
    own: bool,
    before: &[String],
    after: &[String],
    env: &dyn Env,
) -> Result<Value, String> {
    let target = match (reference, own) {
        (Some(_), true) => return Err("name the item or give --own, not both".to_string()),
        (None, false) => return Err("name the item to link, or give --own".to_string()),
        (Some(reference), false) => json!({ "reference": reference }),
        (None, true) => match env.run_id() {
            Some(run) => json!({ "own": run }),
            None => {
                return Err(
                    "--own needs BONGOS_RUN_ID, which only a job started by a run has".to_string(),
                );
            }
        },
    };
    if before.is_empty() && after.is_empty() {
        return Err("give at least one --before or --after".to_string());
    }
    Ok(target)
}

fn check_fields(word: &Word, env: &dyn Env) -> Result<(), String> {
    match word {
        Word::Queue {
            verb: QueueWord::Push { fields, .. },
        } => parse_fields(fields).map(|_| ()),
        Word::Queue {
            verb:
                QueueWord::Link {
                    reference,
                    own,
                    before,
                    after,
                },
        } => link_target(reference, *own, before, after, env).map(|_| ()),
        _ => Ok(()),
    }
}

/// What a parsed command asks for.
#[derive(Debug)]
enum Command {
    Start(Value),
    Run(Value),
    LaneVerb {
        verb: &'static str,
        lane: Option<String>,
        json: bool,
        /// What a window or host is told.
        payload: Value,
    },
    HostStatus,
    HostStop {
        now: bool,
    },
    /// An extension command of the writer: `trigger`, `queue` or `pool`.
    Extension {
        namespace: &'static str,
        verb: &'static str,
        payload: Value,
        /// What to do when no process holds the writer.
        no_writer: NoWriter,
        /// The document the answer carries, for a command that lists.
        doc: Option<Doc>,
        /// Print the document as JSON instead of as text.
        json: bool,
    },
    /// A read mode of the app binary, whatever holds the writer.
    Read(Vec<String>),
    /// Cancels a workflow run in the live writer; with none, nothing is changed. `end` is the
    /// word of why the run ends (`job-time-limit`); `None` is a plain cancel.
    CancelRun {
        run: String,
        end: Option<String>,
    },
    /// Fires a trigger by hand in the live writer (the payload of `trigger fire`) and prints the
    /// writer's whole reply as JSON, so the caller reads the `outcome` and the claimed `run`. With
    /// no writer, nothing is fired.
    FireTrigger(Value),
}

/// What an extension command does with no process holding the writer.
#[derive(Debug, Clone)]
enum NoWriter {
    /// Start an engine host, which holds the writer, and send to it.
    StartHost,
    /// Run the app's read mode with these arguments, starting nothing.
    Read(Vec<String>),
    /// Change nothing and say so.
    Refuse,
}

/// The documents a listing command prints: which key of the answer holds it, the schema it names
/// and the read mode that prints it with no writer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doc {
    Pools,
    Queue,
    Triggers,
}

impl Doc {
    fn key(self) -> &'static str {
        match self {
            Doc::Pools => "status",
            Doc::Queue => "items",
            Doc::Triggers => "triggers",
        }
    }

    fn schema(self) -> &'static str {
        match self {
            Doc::Pools => POOLS_SCHEMA,
            Doc::Queue => QUEUE_ITEMS_SCHEMA,
            Doc::Triggers => TRIGGERS_SCHEMA,
        }
    }

    fn render(self, doc: &Value) -> String {
        match self {
            Doc::Pools => render_pools(doc),
            Doc::Queue => render_queue_items(doc),
            Doc::Triggers => render_triggers(doc),
        }
    }
}

fn command_of(word: &Word, env: &dyn Env) -> Command {
    match word {
        Word::Lanes { verb } => match verb {
            LanesWord::Start {
                until,
                max_jobs,
                within,
                unattended,
                only_kind,
            } => Command::Start(json!({
                "until": until,
                "max_jobs": max_jobs,
                "within": within,
                "unattended": unattended.map(OnOff::text),
                "only_kind": only_kind,
            })),
            LanesWord::Stop { lane } => lane_verb("stop", lane.clone(), false),
            LanesWord::Pause { lane } => lane_verb("pause", Some(lane.clone()), false),
            LanesWord::Resume { lane } => lane_verb("resume", Some(lane.clone()), false),
            LanesWord::Status { json } => lane_verb("status", None, *json),
            LanesWord::DryRun { json, lane } => lane_verb("dry-run", lane.clone(), *json),
            LanesWord::Pick { lane, json } => lane_verb("pick", Some(lane.clone()), *json),
        },
        Word::Run {
            workflow,
            task,
            queue,
            unattended,
        } => Command::Run(json!({
            "task_id": task,
            "workflow": workflow,
            "queue": queue,
            "unattended": unattended.map(OnOff::text),
        })),
        Word::Host { verb } => match verb {
            HostWord::Status => Command::HostStatus,
            HostWord::Stop { now } => Command::HostStop { now: *now },
        },
        // A run started this way is a hand-started run, never a lane run: nothing here names a
        // lane.
        Word::Trigger { verb } => match verb {
            TriggerWord::Fire { name, scheduled } => extension(
                "trigger",
                "fire",
                json!({ "name": name, "scheduled": scheduled }),
            ),
            TriggerWord::List { json } => {
                extension("trigger", "list", json!({})).listing(Doc::Triggers, *json, &[])
            }
        },
        Word::Queue { verb } => {
            match verb {
                QueueWord::Push {
                    queue,
                    fields,
                    unattended,
                    before,
                    after,
                    areas,
                    paths,
                } => extension(
                    "queue",
                    "push",
                    json!({
                        "queue": queue,
                        // Checked before this: a malformed field is a usage error.
                        "fields": parse_fields(fields).unwrap_or_default(),
                        "unattended": unattended.map(OnOff::text),
                        "before": before,
                        "after": after,
                        "areas": areas,
                        "paths": paths,
                    }),
                ),
                QueueWord::Link {
                    reference,
                    own,
                    before,
                    after,
                } => {
                    // Checked before this: a bad target is a usage error.
                    let mut payload = link_target(reference, *own, before, after, env)
                        .unwrap_or_else(|_| json!({}));
                    payload["before"] = json!(before);
                    payload["after"] = json!(after);
                    extension("queue", "link", payload).refusing()
                }
                QueueWord::List { queue, state, json } => {
                    let mut args = Vec::new();
                    if let Some(queue) = queue {
                        args.extend(["--queue".to_string(), queue.clone()]);
                    }
                    if let Some(state) = state {
                        args.extend(["--state".to_string(), state.clone()]);
                    }
                    extension("queue", "list", json!({ "queue": queue, "state": state }))
                        .listing_with(Doc::Queue, *json, args)
                }
                QueueWord::Requeue { item } => {
                    extension("queue", "requeue", json!({ "item": item })).refusing()
                }
                QueueWord::Close { item, reason } => {
                    extension("queue", "close", json!({ "item": item, "reason": reason }))
                        .refusing()
                }
            }
        }
        Word::Pool {
            verb: PoolWord::Status { json },
        } => extension("pool", "status", json!({})).listing(Doc::Pools, *json, &[]),
        Word::Profile { args } => Command::Read(
            std::iter::once("profile".to_string())
                .chain(args.clone())
                .collect(),
        ),
        Word::Ledger { args } => Command::Read(
            std::iter::once("ledger".to_string())
                .chain(args.clone())
                .collect(),
        ),
        // Taken by `hosted_setup_cli` before any command is made from this.
        Word::Project { .. } => Command::HostStatus,
        // `job`, `dispatch`, `verify-job`, `cache-key`, `warm`, `cache-budget`, `cache-prune`, `cache-place`, `cache-fit`, `finish` and `branch` are process modes of their own
        // (`github_job`, `github_dispatch`, `github_branch`), taken before this. The others answer through the
        // read mode, which asks the project's
        // authority first. `requirements`, `status` and `prepare` are the host commands of the
        // word: the writer serves them when there is one.
        Word::Github { verb } => {
            let args = verb.mode_args();
            match verb {
                GithubWord::Requirements { json } | GithubWord::Status { json } => {
                    let name = if matches!(verb, GithubWord::Requirements { .. }) {
                        "requirements"
                    } else {
                        "status"
                    };
                    let mut command = extension("github", name, json!({ "json": json }));
                    if let Command::Extension { no_writer, .. } = &mut command {
                        *no_writer = NoWriter::Read(args);
                    }
                    command
                }
                GithubWord::Prepare => {
                    let mut command = extension("github", "prepare", json!({}));
                    if let Command::Extension { no_writer, .. } = &mut command {
                        *no_writer = NoWriter::Read(args);
                    }
                    command
                }
                _ => Command::Read(args),
            }
        }
        Word::Wait {
            verb: WaitWord::Probe { run, lane, trigger },
        } => {
            // Exactly one is given: clap's group requires it.
            let target = match (run, lane, trigger) {
                (Some(run), _, _) => json!({ "run": run }),
                (_, Some(lane), _) => json!({ "lane": lane }),
                (_, _, trigger) => json!({ "trigger": trigger }),
            };
            // Named `wait probe` on the command line; the writer's verb is `probe_now`.
            let mut command = extension("wait", "probe", json!({ "target": target }));
            if let Command::Extension { payload, .. } = &mut command {
                payload["verb"] = json!("probe_now");
            }
            command
        }
        // The command line never names a person: the writer records these as from the command
        // line, and an overturn's change waits for `project: approve`.
        Word::Wait {
            verb: WaitWord::Answer { run, key, text },
        } => {
            let mut payload = json!({ "run": run, "text": text.join(" ") });
            if let Some(key) = key {
                payload["key"] = json!(key);
            }
            extension("wait", "answer", payload)
        }
        Word::Wait {
            verb: WaitWord::Unblock { run, key, text },
        } => {
            let mut payload = json!({ "run": run });
            if let Some(key) = key {
                payload["key"] = json!(key);
            }
            if !text.is_empty() {
                payload["text"] = json!(text.join(" "));
            }
            extension("wait", "unblock", payload)
        }
        Word::Wait {
            verb: WaitWord::Explain { item, json },
        } => {
            let mut command = extension("wait", "explain", json!({ "item": item }));
            if let Command::Extension { json: as_json, .. } = &mut command {
                *as_json = *json;
            }
            command
        }
        Word::Checks { verb } => verb.command(None),
        Word::Records { verb } => verb.command(),
        Word::Decision { verb } => match verb {
            DecisionWord::Accept { id } => extension("decision", "accept", json!({ "id": id })),
            DecisionWord::Overturn { id, option } => extension(
                "decision",
                "overturn",
                json!({ "id": id, "option": option }),
            ),
        },
    }
}

fn extension(namespace: &'static str, verb: &'static str, mut payload: Value) -> Command {
    payload["verb"] = json!(verb);
    Command::Extension {
        namespace,
        verb,
        payload,
        no_writer: NoWriter::StartHost,
        doc: None,
        json: false,
    }
}

impl Command {
    /// A listing: with no writer the read mode prints the document and nothing starts. The read
    /// mode is named like the namespace's document; `extra` are the arguments after its name.
    fn listing(self, doc: Doc, as_json: bool, extra: &[&str]) -> Command {
        self.listing_with(
            doc,
            as_json,
            extra.iter().map(ToString::to_string).collect(),
        )
    }

    fn listing_with(mut self, doc: Doc, as_json: bool, mut args: Vec<String>) -> Command {
        if let Command::Extension {
            no_writer,
            doc: shown,
            json,
            ..
        } = &mut self
        {
            let mode = match doc {
                Doc::Pools => "pools",
                Doc::Queue => "queues",
                Doc::Triggers => "triggers",
            };
            args.retain(|arg| arg != "--json");
            args.insert(0, mode.to_string());
            *no_writer = NoWriter::Read(args);
            *shown = Some(doc);
            *json = as_json;
        }
        self
    }

    /// A change that needs a writer: with none nothing is changed and no host starts.
    fn refusing(mut self) -> Command {
        if let Command::Extension { no_writer, .. } = &mut self {
            *no_writer = NoWriter::Refuse;
        }
        self
    }
}

fn lane_verb(verb: &'static str, lane: Option<String>, json: bool) -> Command {
    Command::LaneVerb {
        verb,
        payload: json!({ "lane": lane }),
        lane,
        json,
    }
}

/// Whether `named` matches a registered project by id, folder or name.
fn registered_match(named: &str, projects: &[ProjectRef], env: &dyn Env) -> bool {
    let as_path = env.current_dir().join(named);
    projects.iter().any(|project| {
        project.id == named
            || project.folder == as_path
            || project.folder == Path::new(named)
            || project.name == named
    })
}

/// The project of the checkout `info`: its state is the `state` folder of the checkout's cache
/// directory.
fn checkout_project(info: &CheckoutInfo, env: &dyn Env) -> ProjectRef {
    ProjectRef {
        id: info.id.clone(),
        name: info.path.file_name().map_or_else(
            || info.id.clone(),
            |name| name.to_string_lossy().into_owned(),
        ),
        folder: info.path.clone(),
        // The engine of a checkout keeps its state (and its `host.json`) in the cache's `state`
        // folder, as the cache's record of locations says.
        state: bongos_core::paths::checkout_cache_dir(&env.state_dir(), &info.path).join(STATE_DIR),
        checkout: Some(info.path.clone()),
    }
}

/// The project named by `--project`, else the one whose folder holds the current directory, else
/// the only one.
fn select_project(named: Option<&str>, env: &dyn Env) -> Result<ProjectRef, String> {
    let projects = env.projects()?;
    // A path that names a checkout selects it unless a registered project matches first; this
    // runs before the empty-machine refusal, so it works with nothing registered.
    if let Some(named) = named
        && !registered_match(named, &projects, env)
        && let Some(info) = env.checkout(&env.current_dir().join(named))
    {
        return Ok(checkout_project(&info, env));
    }
    if projects.is_empty() {
        return Err("no project is set up on this machine".to_string());
    }
    let list = |projects: &[ProjectRef]| {
        projects
            .iter()
            .map(|project| {
                format!(
                    "  {} ({}, {})",
                    project.name,
                    project.id,
                    project.folder.display()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Some(named) = named {
        let cwd = env.current_dir();
        let as_path = cwd.join(named);
        let matches: Vec<&ProjectRef> = projects
            .iter()
            .filter(|project| {
                project.id == named
                    || project.folder == as_path
                    || project.folder == Path::new(named)
            })
            .collect();
        let matches = if matches.is_empty() {
            projects
                .iter()
                .filter(|project| project.name == named)
                .collect()
        } else {
            matches
        };
        return match matches.as_slice() {
            [project] => Ok((*project).clone()),
            [] => Err(format!(
                "no project {named}; the projects are:\n{}",
                list(&projects)
            )),
            several => Err(format!(
                "{named} names several projects; use an id:\n{}",
                list(
                    &several
                        .iter()
                        .map(|project| (*project).clone())
                        .collect::<Vec<_>>()
                )
            )),
        };
    }
    let cwd = env.current_dir();
    let containing = projects
        .iter()
        .filter(|project| cwd.starts_with(&project.folder))
        .max_by_key(|project| project.folder.components().count());
    if let Some(project) = containing {
        return Ok(project.clone());
    }
    match projects.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(format!(
            "the current directory is in no project; pass --project, one of:\n{}",
            list(&projects)
        )),
    }
}

/// What a read word with no live writer says for a checkout project.
const NO_CHECKOUT_ENGINE: &str =
    "no engine runs for this checkout; start one with `lanes start --project <path>`";

/// Whether `command` with no writer would run the app's read mode.
fn reads_without_writer(command: &Command) -> bool {
    match command {
        Command::Read(_) => true,
        Command::Extension {
            no_writer: NoWriter::Read(_),
            ..
        } => true,
        Command::LaneVerb { verb, .. } => matches!(*verb, "status" | "dry-run" | "pick"),
        _ => false,
    }
}

fn run_command(project: &ProjectRef, command: Command, env: &dyn Env) -> Outcome {
    let writer = env.writer(project);
    // A checkout has no state of its own to read: with no engine running there is nothing to show.
    if writer.is_none() && project.checkout.is_some() && reads_without_writer(&command) {
        return Outcome::fail(EXIT_REFUSED, NO_CHECKOUT_ENGINE);
    }
    match command {
        Command::Start(payload) => {
            let attach = match &writer {
                // A window holds the writer: a host takes it over.
                Some(writer) if writer.window => {
                    env.start_host(project, "bongos lanes start", true)
                }
                Some(writer) => Ok(writer.clone()),
                None => env.start_host(project, "bongos lanes start", false),
            };
            let writer = match attach {
                Ok(writer) => writer,
                Err(failure) => return start_failed(&failure, env),
            };
            send(
                env,
                &writer,
                host_command("lanes", "start", payload),
                |reply| message_of(&reply),
            )
        }
        Command::Run(payload) => {
            let writer = match writer {
                Some(writer) => writer,
                None => match env.start_host(project, "bongos run", false) {
                    Ok(writer) => writer,
                    Err(failure) => return start_failed(&failure, env),
                },
            };
            send(
                env,
                &writer,
                host_command("workflow", "start", payload),
                |reply| message_of(&reply),
            )
        }
        Command::Extension {
            namespace,
            verb,
            payload,
            no_writer,
            doc,
            json: as_json,
        } => {
            // A live writer, a window or a host, gets the command; with none the command starts
            // a host, reads the project's store, or changes nothing, as `no_writer` says.
            let writer = match (writer, no_writer) {
                (Some(writer), _) => writer,
                (None, NoWriter::StartHost) => {
                    match env.start_host(project, &format!("bongos {namespace} {verb}"), false) {
                        Ok(writer) => writer,
                        Err(failure) => return start_failed(&failure, env),
                    }
                }
                (None, NoWriter::Read(args)) => {
                    return read_document(env, project, &args, doc, as_json);
                }
                (None, NoWriter::Refuse) => {
                    return Outcome::fail(
                        EXIT_REFUSED,
                        format!(
                            "no process holds the writer of {}, so nothing was changed (start one with bongos lanes start)",
                            project.name
                        ),
                    );
                }
            };
            // A reply that names an `exit` (a report that found something failing) ends with it.
            let exit = std::cell::Cell::new(EXIT_DONE);
            let mut outcome = send(
                env,
                &writer,
                json!({ "extension": { "namespace": namespace, "payload": payload } }),
                |reply| {
                    if let Some(code) = reply.get("exit").and_then(Value::as_i64) {
                        exit.set(code as i32);
                    }
                    match doc {
                    Some(doc) => render_document(doc, reply.get(doc.key()), as_json),
                    // `wait explain --json` prints the structured answer the writer sends.
                    None if as_json => match reply.get("explain") {
                        Some(explain) => {
                            serde_json::to_string_pretty(explain).map_err(|error| error.to_string())
                        }
                        None => Err("the engine host sent no explanation; use the same bongos version as the host".to_string()),
                    },
                    None => message_of(&reply),
                }
                },
            );
            if outcome.code == EXIT_DONE {
                outcome.code = exit.get();
            }
            outcome
        }
        Command::Read(args) => read_outcome(env, project, &args),
        Command::CancelRun { run, end } => match writer {
            Some(writer) => send(
                env,
                &writer,
                host_command(
                    "workflow",
                    "cancel",
                    match end {
                        Some(end) => json!({ "run": run, "end": end }),
                        None => json!({ "run": run }),
                    },
                ),
                |reply| message_of(&reply),
            ),
            None => Outcome::fail(
                EXIT_REFUSED,
                format!(
                    "no process holds the writer of {}, so no run was cancelled",
                    project.name
                ),
            ),
        },
        Command::FireTrigger(mut payload) => match writer {
            Some(writer) => {
                payload["verb"] = json!("fire");
                send(
                    env,
                    &writer,
                    json!({ "extension": { "namespace": "trigger", "payload": payload } }),
                    |reply| Ok(reply.to_string()),
                )
            }
            None => Outcome::fail(
                EXIT_REFUSED,
                format!(
                    "no process holds the writer of {}, so no trigger was fired",
                    project.name
                ),
            ),
        },
        Command::LaneVerb {
            verb,
            lane,
            json,
            payload,
        } => match writer {
            Some(writer) => {
                let render_json = json;
                let shown_verb = verb;
                send(
                    env,
                    &writer,
                    host_command("lanes", verb, payload),
                    move |reply| render_lane_reply(shown_verb, reply, render_json),
                )
            }
            None if matches!(verb, "status" | "dry-run" | "pick") => {
                let mut args = vec![verb.to_string()];
                if json {
                    args.push("--json".to_string());
                }
                if let Some(lane) = lane {
                    args.push("--lane".to_string());
                    args.push(lane);
                }
                read_outcome(env, project, &args)
            }
            None => Outcome::done("no lanes are running"),
        },
        Command::HostStatus => match writer {
            Some(writer) => send(env, &writer, json!({ "host": "status" }), |reply| {
                render_object(&reply)
            }),
            None => Outcome::done(format!("no engine host runs for {}", project.name)),
        },
        Command::HostStop { now } => match writer {
            Some(writer) => send(
                env,
                &writer,
                json!({ "host": { "stop": { "at_job_boundary": !now } } }),
                |reply| message_of(&reply),
            ),
            None => Outcome::done("no engine host is running"),
        },
    }
}

/// Runs the app's read mode with `args` and passes its exit code and output on.
fn read_outcome(env: &dyn Env, project: &ProjectRef, args: &[String]) -> Outcome {
    match env.read_mode(project, args) {
        Ok(output) => Outcome {
            code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
        },
        Err(text) => Outcome::fail(EXIT_REFUSED, text),
    }
}

/// The end of the message of a state written by a newer bongos, as the engine host leaves it as the
/// last line of its log when it exits.
const NEWER_RELEASE_HINT: &str = "install a newer release";

/// The refusal a host left as its last log line when its project's state was written by a newer
/// bongos: no start can change that, so the command line says it on its own.
fn newer_schema_refusal(log: &Path) -> Option<String> {
    let text = std::fs::read_to_string(log).ok()?;
    let last = text.lines().rev().find(|line| !line.trim().is_empty())?;
    let message = last
        .split_once(" engine host: ")
        .filter(|(program, _)| !program.is_empty() && !program.contains(char::is_whitespace))
        .map_or(last, |(_, message)| message);
    (message.starts_with("the project's state was written by a newer bongos")
        && message.ends_with(NEWER_RELEASE_HINT))
    .then(|| message.to_string())
}

/// How many of the last lines of a host's log a failed start shows.
const LOG_TAIL_LINES: usize = 20;

/// The most bytes of a host's log a failed start shows.
const LOG_TAIL_BYTES: usize = 4096;

/// The last lines of `log`, at most [`LOG_TAIL_LINES`] and [`LOG_TAIL_BYTES`], cut on a char
/// boundary, with the secrets of `env` scrubbed; empty when the log cannot be read or is blank.
fn log_tail(log: &Path, env: &dyn Env) -> String {
    let Ok(bytes) = std::fs::read(log) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let secrets = hosted_setup_cli::secret_values(&|name| env.var(name));
    let scrub = bongos_hosted::scrub::Scrub::new(secrets, Vec::<String>::new(), None);
    // Scrub before cutting, so a secret the byte cut would split is masked whole.
    let tail = scrub.text(&lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n"));
    let mut start = tail.len().saturating_sub(LOG_TAIL_BYTES);
    while !tail.is_char_boundary(start) {
        start += 1;
    }
    tail[start..].trim().to_string()
}

fn start_failed(failure: &StartFailure, env: &dyn Env) -> Outcome {
    if let Some(message) = newer_schema_refusal(&failure.log) {
        return Outcome::fail(EXIT_REFUSED, message);
    }
    let mut text = format!("{}; see {}", failure.message, failure.log.display());
    let tail = log_tail(&failure.log, env);
    if !tail.is_empty() {
        text.push('\n');
        text.push_str(&tail);
    }
    Outcome::fail(EXIT_HOST_START, text)
}

/// `{ "<kind>": { "verb": ..., "payload": ... } }` as the wire's `HostCommand`.
fn host_command(kind: &str, verb: &str, payload: Value) -> Value {
    json!({ kind: { "verb": verb, "payload": payload } })
}

/// How long a request waits for the writer's answer.
#[cfg_attr(not(unix), allow(dead_code))]
const ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a hosted job's `github give-back` or `github prepare` waits for its answer: each
/// pushes with git and writes the remote's shared state, and a write there waits for a slot of
/// the write budget (a sliding minute) behind the job's own queued writes, its ledger appends
/// among them, which takes minutes rather than [`ANSWER_TIMEOUT`]. A job's deadline leaves its
/// give-back 20 minutes.
#[cfg_attr(not(unix), allow(dead_code))]
const SLOW_ANSWER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// The answer timeout of `command` (a `HostCommand` as JSON).
#[cfg_attr(not(unix), allow(dead_code))]
fn answer_timeout(command: &Value) -> std::time::Duration {
    let extension = &command["extension"];
    // A hand over plans and runs against the remote's state.
    if extension["namespace"] == "authority-handoff" {
        return SLOW_ANSWER_TIMEOUT;
    }
    if extension["namespace"] != "github" {
        return ANSWER_TIMEOUT;
    }
    match extension["payload"]["verb"].as_str() {
        // A branch job runs for as long as the provider lets a job run; a verify job runs the
        // profile's install steps and a preflight checks the same work, inside the one request.
        Some("branch" | "verify-job" | "preflight") => github_branch::ANSWER_TIMEOUT,
        Some(
            "give-back" | "prepare" | "dispatch" | "warm" | "cache-key" | "cache-budget"
            | "cache-prune" | "cache-place" | "cache-fit" | "evidence-write" | "firing" | "release"
            | "clear-pause",
        ) => SLOW_ANSWER_TIMEOUT,
        _ => ANSWER_TIMEOUT,
    }
}

/// Sends `command` to `writer` and renders the answer with `render`.
fn send(
    env: &dyn Env,
    writer: &WriterInfo,
    command: Value,
    render: impl FnOnce(Value) -> Result<String, String>,
) -> Outcome {
    let Some(socket) = &writer.socket else {
        return Outcome::fail(
            EXIT_REFUSED,
            format!(
                "the process that holds this project (pid {}) serves no socket; start lanes in it from its window",
                writer.pid
            ),
        );
    };
    let session = match env.connect(socket) {
        Ok(session) => session,
        Err(error) => return request_failed(error),
    };
    match session.request(command) {
        Ok(reply) => match render(reply) {
            Ok(text) => Outcome::done(text),
            Err(text) => Outcome::fail(EXIT_PROTOCOL, text),
        },
        Err(error) => request_failed(error),
    }
}

fn request_failed(error: RequestError) -> Outcome {
    match error {
        RequestError::Refused(text) | RequestError::Unreachable(text) => {
            Outcome::fail(EXIT_REFUSED, text)
        }
        RequestError::Protocol(text) => Outcome::fail(EXIT_PROTOCOL, text),
    }
}

fn message_of(reply: &Value) -> Result<String, String> {
    Ok(match reply {
        Value::String(text) => text.clone(),
        Value::Object(map) => match map.get("message").and_then(Value::as_str) {
            Some(text) => text.to_string(),
            None => render_object(reply)?,
        },
        Value::Null => "done".to_string(),
        other => other.to_string(),
    })
}

fn render_object(reply: &Value) -> Result<String, String> {
    match reply {
        Value::Object(map) => Ok(map
            .iter()
            .map(|(key, value)| match value {
                Value::String(text) => format!("{key}: {text}"),
                other => format!("{key}: {other}"),
            })
            .collect::<Vec<_>>()
            .join("\n")),
        other => Ok(other.to_string()),
    }
}

fn render_lane_reply(verb: &str, reply: Value, as_json: bool) -> Result<String, String> {
    if verb == "status" {
        let doc = reply
            .get("status")
            .cloned()
            .ok_or_else(|| "the engine host sent no lanes status".to_string())?;
        if doc.get("schema").and_then(Value::as_str) != Some(STATUS_SCHEMA) {
            return Err(format!(
                "the engine host's lanes status is not {STATUS_SCHEMA}; use the same bongos version as the host"
            ));
        }
        return Ok(if as_json {
            serde_json::to_string_pretty(&doc).map_err(|error| error.to_string())?
        } else {
            render_status(&doc)
        });
    }
    if as_json {
        // The picker's document, as the read mode prints it with no writer.
        let doc = match verb {
            "dry-run" | "pick" => reply.get("pick").unwrap_or(&reply),
            _ => &reply,
        };
        return serde_json::to_string_pretty(doc).map_err(|error| error.to_string());
    }
    message_of(&reply)
}

/// The plain-text status of a `lanes-status 1` document.
pub fn render_status(doc: &Value) -> String {
    let mut out = String::new();
    let header = &doc["header"];
    let count = |key: &str| header[key].as_u64().unwrap_or(0);
    writeln!(
        out,
        "lanes: {} (dispatcher {}): {} running, {} idle, {} waiting, {} paused, {} stopped, {} halted",
        count("lanes"),
        header["dispatcher"].as_str().unwrap_or("unknown"),
        count("running"),
        count("idle"),
        count("waiting"),
        count("paused"),
        count("stopped"),
        count("halted"),
    )
    .ok();
    if let Some(split) = doc.get("master_split") {
        let _ = split;
        writeln!(
            out,
            "master is split: every landing waits until a person runs project: resolve split"
        )
        .ok();
    }
    for lane in doc["lanes"].as_array().into_iter().flatten() {
        let text = |key: &str| lane[key].as_str();
        let mut row = format!(
            "{}  {}",
            text("id").unwrap_or("?"),
            text("state").unwrap_or("?")
        );
        if let Some(task) = text("task") {
            write!(row, "  {task}").ok();
            if let Some(goal) = text("goal") {
                write!(row, " ({goal})").ok();
            }
        }
        if let Some(run) = text("run") {
            write!(row, "  run {run}").ok();
            if let Some(workflow) = text("workflow") {
                write!(row, " of {workflow}").ok();
            }
            if let Some(lifecycle) = text("run_lifecycle") {
                write!(row, " ({lifecycle})").ok();
            }
        }
        if let Some(reason) = text("reason") {
            write!(row, "  {reason}").ok();
        }
        write!(
            row,
            "  {} jobs done",
            lane["jobs_done"].as_u64().unwrap_or(0)
        )
        .ok();
        writeln!(out, "{row}").ok();
    }
    for wait in doc["fix_waits"].as_array().into_iter().flatten() {
        if let Some(wait) = wait.as_str() {
            writeln!(out, "fix {wait}").ok();
        }
    }
    out.trim_end().to_string()
}

/// The text or JSON of the document `found` of the answer of a listing command; a document that
/// is missing or names another schema comes from a host of another version.
fn render_document(doc: Doc, found: Option<&Value>, as_json: bool) -> Result<String, String> {
    let schema = doc.schema();
    let document = found.ok_or_else(|| {
        format!(
            "the engine host sent no {schema} document; use the same bongos version as the host"
        )
    })?;
    if document.get("schema").and_then(Value::as_str) != Some(schema) {
        return Err(format!(
            "the engine host's document is not {schema}; use the same bongos version as the host"
        ));
    }
    if as_json {
        serde_json::to_string_pretty(document).map_err(|error| error.to_string())
    } else {
        Ok(doc.render(document))
    }
}

/// Runs the read mode `args` (its name first) that prints a listing's document with no writer.
fn read_document(
    env: &dyn Env,
    project: &ProjectRef,
    args: &[String],
    doc: Option<Doc>,
    as_json: bool,
) -> Outcome {
    let output = match env.read_mode(project, args) {
        Ok(output) => output,
        Err(text) => return Outcome::fail(EXIT_REFUSED, text),
    };
    let Some(doc) = doc.filter(|_| output.code == EXIT_DONE) else {
        return Outcome {
            code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
        };
    };
    let parsed: Result<Value, _> = serde_json::from_str(&output.stdout);
    let rendered = match parsed {
        Ok(document) => render_document(doc, Some(&document), as_json),
        Err(error) => Err(format!("reading the read mode's document: {error}")),
    };
    match rendered {
        Ok(text) => Outcome {
            code: EXIT_DONE,
            stdout: line(text),
            stderr: output.stderr,
        },
        Err(text) => Outcome::fail(EXIT_PROTOCOL, text),
    }
}

fn text_of<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// The plain text of a `pools-status 1` document.
pub fn render_pools(doc: &Value) -> String {
    let mut out = String::new();
    let pools = doc["pools"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if pools.is_empty() {
        return "no pools".to_string();
    }
    for pool in pools {
        let holds = pool["holds"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let waiters = pool["waiters"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        writeln!(
            out,
            "{} ({}, {}, size {}): {} held, {} waiting",
            text_of(pool, "name").unwrap_or("?"),
            text_of(pool, "scope").unwrap_or("?"),
            text_of(pool, "kind").unwrap_or("?"),
            pool["size"].as_u64().unwrap_or(0),
            holds.len(),
            waiters.len(),
        )
        .ok();
        for hold in holds {
            writeln!(
                out,
                "  held {}  {}",
                text_of(hold, "id").unwrap_or("?"),
                text_of(hold, "holder").unwrap_or("?"),
            )
            .ok();
        }
        for waiter in waiters {
            writeln!(
                out,
                "  waiting {}  {}",
                waiter["position"].as_u64().unwrap_or(0),
                text_of(waiter, "holder").unwrap_or("?"),
            )
            .ok();
        }
    }
    out.trim_end().to_string()
}

/// The plain text of a `queue-items 1` document.
pub fn render_queue_items(doc: &Value) -> String {
    let mut out = String::new();
    let items = doc["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if items.is_empty() {
        return "no items".to_string();
    }
    for item in items {
        let fields: Vec<String> = item["fields"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, value)| format!("{name}={}", value.as_str().unwrap_or_default()))
            .collect();
        let mut row = format!(
            "{}  {}  attempts {}",
            text_of(item, "ref").unwrap_or("?"),
            text_of(item, "state").unwrap_or("?"),
            item["attempts"].as_u64().unwrap_or(0),
        );
        if let Some(run) = item["claim"].get("run").and_then(Value::as_str) {
            write!(row, "  run {run}").ok();
        }
        if !fields.is_empty() {
            write!(row, "  {}", fields.join(" ")).ok();
        }
        if let Some(why) = item["ended"].get("why").and_then(Value::as_str) {
            write!(row, "  ({why})").ok();
        }
        // What the links make the item wait on or hold back, when the writer says.
        if let Some(reasons) = text_of(item, "text") {
            write!(row, "  {reasons}").ok();
        }
        writeln!(out, "{row}").ok();
    }
    out.trim_end().to_string()
}

/// The plain text of a `triggers 1` document.
pub fn render_triggers(doc: &Value) -> String {
    let mut out = String::new();
    let triggers = doc["triggers"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if triggers.is_empty() {
        return "no triggers".to_string();
    }
    for trigger in triggers {
        let mut row = format!(
            "{}  {}",
            text_of(trigger, "name").unwrap_or("?"),
            text_of(&trigger["on"], "kind").unwrap_or("?"),
        );
        if let Some(next) = text_of(trigger, "next_slot") {
            write!(row, "  next {next}").ok();
        }
        if trigger["firing"].as_bool() == Some(true) {
            write!(row, "  firing now").ok();
        }
        match text_of(trigger, "last_result") {
            Some(result) => {
                write!(row, "  last: {result}").ok();
                if let Some(fired) = text_of(trigger, "last_fired") {
                    write!(row, " at {fired}").ok();
                }
            }
            None => {
                write!(row, "  never fired").ok();
            }
        }
        writeln!(out, "{row}").ok();
    }
    out.trim_end().to_string()
}

/// The usage text of the lanes words, for `bongos --help`.
pub fn usage() -> String {
    LanesCli::command().render_help().to_string()
}

#[cfg(unix)]
pub use real::RealEnv;

#[cfg(unix)]
pub(crate) mod real {
    use std::io::{BufRead as _, BufReader, Write as _};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;
    use std::time::{Duration, Instant};

    use serde::Deserialize;
    use serde_json::{Value, json};

    use bongos_hosted_model::generate::RUNNER_LABEL_ENV;
    use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROFILES_DIR};

    use crate::host_record::{HostInfo, HostMode};

    use super::{
        ANSWER_TIMEOUT, CheckoutInfo, Env, GITHUB_LANES_DEFAULT, MOVING_REFUSAL, PersonProof,
        ProjectRef, ProofFailure, ReadOutput, RequestError, Session, StartFailure, WriterInfo,
        answer_timeout,
    };

    pub(crate) const DEFAULT_START_TIMEOUT: Duration = Duration::from_secs(15);
    /// How long a host started from a checkout may probe the checkout's remote before naming
    /// itself: `REMOTE_PROBE_TIMEOUT` in `bongos_engine_host::checkout` (kept equal by hand, as
    /// this crate does not depend on the host).
    pub(crate) const CHECKOUT_PROBE_LIMIT: Duration = Duration::from_secs(30);
    /// How long a host started from a checkout may wait for the checkout to be ready before
    /// naming itself: `READINESS_TIMEOUT` in `bongos_engine_host::checkout` (kept equal by hand).
    pub(crate) const CHECKOUT_READINESS_LIMIT: Duration = Duration::from_secs(120);
    /// How long the host may take to open the project once the checkout is ready:
    /// `OPEN_TIMEOUT` in `bongos_engine_start::engine_host`. It must be kept equal to that by
    /// hand, as this crate does not depend on it.
    pub(crate) const CHECKOUT_OPEN_LIMIT: Duration = Duration::from_secs(120);
    /// What a checkout start waits beyond the host's own limits, for its process start, git
    /// time and the rest of its start.
    const CHECKOUT_START_MARGIN: Duration = Duration::from_secs(60);

    /// How long a start waits for the host to become the live writer: the setting (or
    /// [`DEFAULT_START_TIMEOUT`], the handover wait); for a host started from a checkout, that
    /// wait plus what the host may take before naming itself: its probe, readiness and project
    /// open limits, and a margin.
    pub(crate) fn host_start_wait(setting: Option<Duration>, checkout: bool) -> Duration {
        let wait = setting.unwrap_or(DEFAULT_START_TIMEOUT);
        if checkout {
            wait + CHECKOUT_PROBE_LIMIT
                + CHECKOUT_OPEN_LIMIT
                + CHECKOUT_READINESS_LIMIT
                + CHECKOUT_START_MARGIN
        } else {
            wait
        }
    }
    const POLL: Duration = Duration::from_millis(25);
    const MOVING_RETRY: Duration = Duration::from_millis(50);
    /// How long a caller waits for the writer that refused a started host to announce itself.
    const EXITED_GRACE: Duration = Duration::from_secs(2);

    /// The machine this process runs on.
    pub struct RealEnv {
        /// The app binary that runs engine hosts and the read mode.
        pub program: PathBuf,
        /// The version the project socket's server must run.
        pub bongos_version: String,
    }

    #[derive(Deserialize)]
    struct Record {
        #[serde(default, rename = "project")]
        projects: Vec<Location>,
    }

    #[derive(Deserialize)]
    struct Location {
        id: String,
        folder: PathBuf,
        state: PathBuf,
    }

    /// The record of project locations in the state directory.
    const LOCATIONS_FILE: &str = "project-repositories.toml";

    /// The projects of the record at `path`; none when it does not exist.
    fn recorded_projects(path: &Path) -> Result<Vec<ProjectRef>, String> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(format!("reading {}: {error}", path.display())),
        };
        let record: Record = toml::from_str(&text)
            .map_err(|error| format!("reading {}: {error}", path.display()))?;
        Ok(record
            .projects
            .into_iter()
            .map(|location| ProjectRef {
                name: location.folder.file_name().map_or_else(
                    || location.id.clone(),
                    |name| name.to_string_lossy().into_owned(),
                ),
                id: location.id,
                folder: location.folder,
                state: location.state,
                checkout: None,
            })
            .collect())
    }

    /// The projects of this machine under `state_dir`: those of its record of locations, then
    /// those of the engines started from a checkout (`engine-checkouts/<hex>/`, each with its
    /// checkout), whose state lives in their cache, so a command reaches a checkout engine's writer
    /// as any other. A project the
    /// machine's record already lists keeps that record's entry; an unreadable checkout record is
    /// skipped.
    pub(crate) fn machine_projects(state_dir: &Path) -> Result<Vec<ProjectRef>, String> {
        let mut projects = recorded_projects(&state_dir.join(LOCATIONS_FILE))?;
        let mut caches =
            match std::fs::read_dir(state_dir.join(bongos_core::paths::CHECKOUT_CACHES_DIR)) {
                Ok(entries) => entries
                    .filter_map(|entry| Some(entry.ok()?.path()))
                    .collect::<Vec<_>>(),
                Err(_) => Vec::new(),
            };
        caches.sort();
        for cache in caches {
            let Ok(found) = recorded_projects(&cache.join(LOCATIONS_FILE)) else {
                continue;
            };
            for mut project in found {
                if !projects.iter().any(|known| known.id == project.id) {
                    // An engine started from a checkout: a later command names that checkout,
                    // and reads its runner settings and starts its host from it as the first did.
                    project.checkout = Some(project.folder.clone());
                    projects.push(project);
                }
            }
        }
        Ok(projects)
    }

    /// The user's settings file; a key it does not set is on, as in the default settings, where
    /// `lanes`, `work` and `project_repository` are enabled.
    fn user_settings() -> Value {
        std::fs::read_to_string(paths::settings_file())
            .ok()
            .and_then(|text| serde_json_lenient::from_str::<Value>(&text).ok())
            .unwrap_or(Value::Null)
    }

    /// The user's `lanes.host.start_timeout_seconds`, when set and positive.
    fn start_timeout_setting() -> Option<Duration> {
        user_settings()["lanes"]["host"]["start_timeout_seconds"]
            .as_f64()
            .filter(|seconds| *seconds > 0.0)
            .map(Duration::from_secs_f64)
    }

    fn start_timeout() -> Duration {
        start_timeout_setting().unwrap_or(DEFAULT_START_TIMEOUT)
    }

    fn host_file(project: &ProjectRef) -> Option<(HostInfo, bool)> {
        let bytes = std::fs::read(project.state.join("host.json")).ok()?;
        let file: HostInfo = serde_json::from_slice(&bytes).ok()?;
        let live = file.is_live();
        Some((file, live))
    }

    fn writer_of(file: &HostInfo) -> WriterInfo {
        WriterInfo {
            pid: file.pid,
            window: file.mode == HostMode::Window,
            socket: file.socket.clone(),
        }
    }

    impl Env for RealEnv {
        fn lanes_enabled(&self) -> bool {
            user_settings()["lanes"]["enabled"]
                .as_bool()
                .unwrap_or(true)
        }

        fn pools_enabled(&self) -> bool {
            user_settings()["pools"]["enabled"]
                .as_bool()
                .unwrap_or(true)
        }

        fn work_enabled(&self) -> bool {
            user_settings()["work"]["enabled"].as_bool().unwrap_or(true)
        }

        fn github_lanes_enabled(&self) -> bool {
            user_settings()["github_lanes"]["enabled"]
                .as_bool()
                .unwrap_or(GITHUB_LANES_DEFAULT)
        }

        fn project_repository_enabled(&self) -> bool {
            user_settings()["project_repository"]["enabled"]
                .as_bool()
                .unwrap_or(true)
        }

        fn runner_settings(&self, project: &ProjectRef) -> Option<Value> {
            let label = std::env::var(RUNNER_LABEL_ENV)
                .ok()
                .filter(|label| !label.trim().is_empty())?;
            let checkout = project.checkout.as_deref()?;
            super::runner_settings_of(&label, &main_profile_files(checkout))
        }

        // One short `git show` before the word's process starts, as `main_profile_files` reads.
        fn checkout_under_github(&self, project: &ProjectRef) -> Option<bool> {
            let checkout = project.checkout.as_deref()?;
            let output = bongos_git::GitCommand::new("git", &bongos_git::EnvPolicy::PLAIN)
                .current_dir(checkout)
                .args(["show", &format!("main:{DEFINITIONS_DIR}/project.toml")])
                .output_blocking()
                .ok()
                .filter(|output| output.status.success())?;
            super::names_github_authority(&String::from_utf8_lossy(&output.stdout))
        }

        fn now(&self) -> String {
            chrono::Utc::now().to_rfc3339()
        }

        fn record_miss(&self, line: &str) -> Result<(), String> {
            let state = paths::state_dir();
            super::append_miss(state, line)
                .map_err(|error| format!("writing {}: {error}", state.display()))
        }

        fn projects(&self) -> Result<Vec<ProjectRef>, String> {
            machine_projects(paths::state_dir())
        }

        fn wait_writer_gone(&self, project: &ProjectRef, limit: std::time::Duration) -> bool {
            let deadline = std::time::Instant::now() + limit;
            loop {
                if self.writer(project).is_none() {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }

        fn state_dir(&self) -> PathBuf {
            paths::state_dir().to_path_buf()
        }

        fn checkout(&self, dir: &Path) -> Option<CheckoutInfo> {
            checkout_info(dir)
        }

        fn current_dir(&self) -> PathBuf {
            std::env::current_dir().unwrap_or_default()
        }

        fn writer(&self, project: &ProjectRef) -> Option<WriterInfo> {
            live_writer(project)
        }

        fn connect(&self, socket: &Path) -> Result<Box<dyn Session>, RequestError> {
            Ok(Box::new(SocketSession::connect(
                socket,
                &self.bongos_version,
                start_timeout(),
            )?))
        }

        fn start_host(
            &self,
            project: &ProjectRef,
            reason: &str,
            hand_over: bool,
        ) -> Result<WriterInfo, StartFailure> {
            let log = paths::logs_dir().join(format!(
                "engine-host-{}.log",
                bongos_core::paths::project_hex(&project.id)
            ));
            start_host_process(
                &self.program,
                project,
                reason,
                hand_over,
                &log,
                host_start_wait(start_timeout_setting(), project.checkout.is_some()),
                EXITED_GRACE,
            )
        }

        // The command line has nothing else to do while the read mode runs, so it blocks.
        #[allow(clippy::disallowed_methods)]
        fn read_mode(&self, project: &ProjectRef, args: &[String]) -> Result<ReadOutput, String> {
            let output = std::process::Command::new(&self.program)
                .arg("--engine-host")
                .arg(&project.id)
                .arg("--read")
                .args(args)
                .stdin(Stdio::null())
                .output()
                .map_err(|error| format!("running {}: {error}", self.program.display()))?;
            Ok(ReadOutput {
                code: output.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }

        fn github_setup_headless(&self) -> bool {
            user_settings()["github_lanes"]["setup"]["headless"]
                .as_bool()
                .unwrap_or(super::hosted_setup_cli::HEADLESS_DEFAULT)
        }

        fn github_job_budget(&self) -> bool {
            user_settings()["github_lanes"]["job_budget"]
                .as_bool()
                .unwrap_or(super::JOB_BUDGET_DEFAULT)
        }

        fn show(&self, text: &str) -> bool {
            let mut stdout = std::io::stdout().lock();
            stdout
                .write_all(text.as_bytes())
                .and_then(|()| stdout.flush())
                .is_ok()
        }

        fn ask(&self, question: &str) -> Option<String> {
            eprint!("{question}");
            std::io::stderr().flush().ok();
            let mut answer = String::new();
            match std::io::stdin().read_line(&mut answer) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(answer),
            }
        }

        // As `read_mode`, with the proof line on the mode's standard input, never an argument.
        #[allow(clippy::disallowed_methods)]
        fn read_mode_input(
            &self,
            project: &ProjectRef,
            args: &[String],
            input: &str,
        ) -> Result<ReadOutput, String> {
            let running =
                |error: std::io::Error| format!("running {}: {error}", self.program.display());
            let mut child = std::process::Command::new(&self.program)
                .arg("--engine-host")
                .arg(&project.id)
                .arg("--read")
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(running)?;
            // Dropped once written, so the mode reads the line and then the end of its input.
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(input.as_bytes()).map_err(running)?;
            }
            let output = child.wait_with_output().map_err(running)?;
            Ok(ReadOutput {
                code: output.status.code().unwrap_or(1),
                stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
                stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            })
        }

        // The person's terminal stays the child's standard input and error: pairing reads and
        // prints there. Its standard output is the answer.
        #[allow(clippy::disallowed_methods)]
        fn person_proof(
            &self,
            _project: &ProjectRef,
            plan: &Value,
        ) -> Result<PersonProof, ProofFailure> {
            let output = std::process::Command::new(&self.program)
                .arg("--person-proof")
                .arg(plan.to_string())
                .stdin(Stdio::inherit())
                .stderr(Stdio::inherit())
                .stdout(Stdio::piped())
                .output()
                .map_err(|error| {
                    ProofFailure::NotStarted(format!("running {}: {error}", self.program.display()))
                })?;
            let answer: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
                ProofFailure::Refused(
                    "Refused: no proof of a person (the proof's process gave no answer)."
                        .to_string(),
                )
            })?;
            match (answer["line"].as_str(), answer["mode"].as_str()) {
                (Some(line), Some(mode)) if output.status.success() => Ok(PersonProof {
                    line: line.to_string(),
                    mode: mode.to_string(),
                }),
                _ => Err(ProofFailure::Refused(
                    answer["refused"]
                        .as_str()
                        .unwrap_or("Refused: no proof of a person.")
                        .to_string(),
                )),
            }
        }
    }

    /// The live writer of `project`, from its `host.json`.
    pub(crate) fn live_writer(project: &ProjectRef) -> Option<WriterInfo> {
        let (file, live) = host_file(project)?;
        live.then(|| writer_of(&file))
    }

    /// The arguments that start the engine host of `project`: by id for a registered project, by
    /// checkout path for a project named by one.
    pub(crate) fn engine_host_args(project: &ProjectRef) -> Vec<std::ffi::OsString> {
        let mut args = vec!["--engine-host".into()];
        match &project.checkout {
            Some(checkout) => {
                args.push("--checkout".into());
                args.push(checkout.into());
            }
            None => args.push((&project.id).into()),
        }
        args
    }

    /// The folder name and text of each `profile.toml` of `definitions/profiles` on the `main` of
    /// `checkout`, read with git; none when git cannot list the folder.
    fn main_profile_files(checkout: &Path) -> Vec<(String, String)> {
        let git = |args: &[&str]| {
            bongos_git::GitCommand::new("git", &bongos_git::EnvPolicy::PLAIN)
                .current_dir(checkout)
                .args(args)
                .output_blocking()
                .ok()
                .filter(|output| output.status.success())
                .map(|output| String::from_utf8_lossy(&output.stdout).into_owned())
        };
        let tree = format!("main:{DEFINITIONS_DIR}/{PROFILES_DIR}");
        let Some(listing) = git(&["ls-tree", "-r", "--name-only", &tree]) else {
            return Vec::new();
        };
        listing
            .lines()
            .filter_map(|line| {
                let (folder, file) = line.trim().split_once('/')?;
                if file != "profile.toml" {
                    return None;
                }
                let text = git(&["show", &format!("{tree}/{folder}/{file}")])?;
                Some((folder.to_string(), text))
            })
            .collect()
    }

    /// The checkout at `dir`: its real path and the project id in `definitions/project.toml` on
    /// its `main`, read with git. `None` when `dir` is no directory, git cannot read the file, or
    /// the file names no id.
    pub(crate) fn checkout_info(dir: &Path) -> Option<CheckoutInfo> {
        let path = std::fs::canonicalize(dir).ok()?;
        if !path.is_dir() {
            return None;
        }
        let output = bongos_git::GitCommand::new("git", &bongos_git::EnvPolicy::PLAIN)
            .current_dir(&path)
            .args(["show", "main:definitions/project.toml"])
            .output_blocking()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let table: toml::Table = String::from_utf8_lossy(&output.stdout).parse().ok()?;
        match table.get("id") {
            Some(toml::Value::String(id)) if !id.trim().is_empty() => Some(CheckoutInfo {
                path,
                id: id.trim().to_string(),
            }),
            _ => None,
        }
    }

    /// Starts the engine host of `project` with `program` and returns once a writer is live.
    /// Its output goes to `log`. A host that the lock refuses (another holds the writer) exits;
    /// the caller attaches to the writer that holds it, which may not have announced itself yet
    /// when the refused host exits, so that one is waited for up to `exited_grace`
    /// ([`EXITED_GRACE`] in the app).
    pub(crate) fn start_host_process(
        program: &Path,
        project: &ProjectRef,
        reason: &str,
        hand_over: bool,
        log: &Path,
        timeout: Duration,
        exited_grace: Duration,
    ) -> Result<WriterInfo, StartFailure> {
        let failure = |message: String| StartFailure {
            message,
            log: log.to_path_buf(),
        };
        if !hand_over {
            if let Some(writer) = live_writer(project) {
                return Ok(writer);
            }
        }
        if let Some(directory) = log.parent() {
            std::fs::create_dir_all(directory).map_err(|error| failure(error.to_string()))?;
        }
        let output = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log)
            .map_err(|error| failure(format!("opening the host log: {error}")))?;
        writeln!(&output, "starting the engine host: {reason}").ok();
        let errors = output
            .try_clone()
            .map_err(|error| failure(error.to_string()))?;
        let mut command = std::process::Command::new(program);
        command.args(engine_host_args(project));
        let mut child = util::process::Child::spawn(
            command,
            Stdio::null(),
            Stdio::from(output),
            Stdio::from(errors),
        )
        .map_err(|error| failure(format!("starting the engine host: {error}")))?;
        let deadline = Instant::now() + timeout;
        loop {
            if let Some((file, true)) = host_file(project) {
                let done = file.moving.is_none() && (!hand_over || file.mode == HostMode::Host);
                if done {
                    return Ok(writer_of(&file));
                }
            }
            if let Ok(Some(status)) = child.try_status() {
                let grace = Instant::now() + exited_grace;
                loop {
                    if let Some((file, true)) = host_file(project)
                        && file.moving.is_none()
                    {
                        return Ok(writer_of(&file));
                    }
                    if Instant::now() >= grace {
                        return Err(failure(format!("the engine host exited ({status})")));
                    }
                    std::thread::sleep(POLL);
                }
            }
            if Instant::now() >= deadline {
                // The host may have named itself since the last check.
                if let Some((file, true)) = host_file(project)
                    && file.moving.is_none()
                    && (!hand_over || file.mode == HostMode::Host)
                {
                    return Ok(writer_of(&file));
                }
                // A host left running would contend with the next start for the writer.
                stop_host(&mut child);
                return Err(failure(format!(
                    "the engine host did not start within {}s{}",
                    timeout.as_secs_f64(),
                    if project.checkout.is_some() {
                        " (a start from a checkout)"
                    } else {
                        ""
                    }
                )));
            }
            std::thread::sleep(POLL);
        }
    }

    /// How long a start that gave up on its host waits for that host to exit once killed.
    const KILL_REAP_BOUND: Duration = Duration::from_secs(5);

    /// Kills the host `child` (its whole process group) and reaps it, waiting up to
    /// [`KILL_REAP_BOUND`] for it to exit.
    fn stop_host(child: &mut util::process::Child) {
        if child.kill().is_err() {
            return;
        }
        let bound = Instant::now() + KILL_REAP_BOUND;
        while !matches!(child.try_status(), Ok(Some(_)) | Err(_)) && Instant::now() < bound {
            std::thread::sleep(POLL);
        }
    }

    /// A connection to the project's socket.
    pub struct SocketSession {
        socket: PathBuf,
        version: String,
        moving_timeout: Duration,
        /// The wait for every answer in place of [`answer_timeout`]'s; tests set it.
        answer_override: Option<Duration>,
        stream: std::sync::Mutex<(BufReader<UnixStream>, UnixStream)>,
    }

    fn open(
        socket: &Path,
        version: &str,
    ) -> Result<(BufReader<UnixStream>, UnixStream), RequestError> {
        let stream = UnixStream::connect(socket).map_err(|error| {
            RequestError::Unreachable(format!("connecting to {}: {error}", socket.display()))
        })?;
        stream.set_read_timeout(Some(ANSWER_TIMEOUT)).ok();
        let mut writer = stream
            .try_clone()
            .map_err(|error| RequestError::Unreachable(error.to_string()))?;
        let hello = json!({
            "message": "hello",
            "protocol": bongos_version::ENGINE_HOST_PROTOCOL,
            "bongos_version": version,
            "client": "cli",
        });
        writeln!(writer, "{hello}")
            .map_err(|error| RequestError::Unreachable(error.to_string()))?;
        let mut reader = BufReader::new(stream);
        let mut text = String::new();
        reader.read_line(&mut text).map_err(|error| {
            RequestError::Unreachable(format!("the engine host did not answer: {error}"))
        })?;
        let answer: Value = serde_json::from_str(&text).map_err(|error| {
            RequestError::Protocol(format!("reading the engine host's answer: {error}"))
        })?;
        match answer["message"].as_str() {
            Some("welcome") => Ok((reader, writer)),
            Some("refused") => Err(RequestError::Protocol(
                answer["text"]
                    .as_str()
                    .unwrap_or("the engine host refused")
                    .to_string(),
            )),
            _ => Err(RequestError::Protocol(format!(
                "the engine host answered {answer} to hello"
            ))),
        }
    }

    /// Why one ask of the writer failed.
    enum Asked {
        /// The request did not reach the host or its connection closed: asking again is safe.
        Retry(RequestError),
        /// The request may have reached the host, or the answer cannot be read: it is not sent again.
        Final(RequestError),
    }

    impl SocketSession {
        pub fn connect(
            socket: &Path,
            version: &str,
            moving_timeout: Duration,
        ) -> Result<Self, RequestError> {
            Ok(Self {
                socket: socket.to_path_buf(),
                version: version.to_string(),
                moving_timeout,
                answer_override: None,
                stream: std::sync::Mutex::new(open(socket, version)?),
            })
        }

        /// Waits `timeout` for every answer, whatever the command.
        #[cfg(test)]
        pub(crate) fn with_answer_timeout(mut self, timeout: Duration) -> Self {
            self.answer_override = Some(timeout);
            self
        }

        fn ask(&self, id: u64, command: &Value) -> Result<Result<Value, String>, Asked> {
            let mut guard = self
                .stream
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let (reader, writer) = &mut *guard;
            let wait = self
                .answer_override
                .unwrap_or_else(|| answer_timeout(command));
            reader.get_ref().set_read_timeout(Some(wait)).ok();
            let request = json!({ "message": "request", "id": id, "command": command });
            writeln!(writer, "{request}")
                .map_err(|error| Asked::Retry(RequestError::Unreachable(error.to_string())))?;
            loop {
                let mut text = String::new();
                let read = reader.read_line(&mut text).map_err(|error| {
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) {
                        // The request is written: the host may still be running it, and sending
                        // it again would run the work twice.
                        let extension = &command["extension"];
                        let name = match (
                            extension["namespace"].as_str(),
                            extension["payload"]["verb"].as_str(),
                        ) {
                            (Some(namespace), Some(verb)) => format!("{namespace} {verb}"),
                            (Some(namespace), None) => namespace.to_string(),
                            _ => command
                                .as_object()
                                .and_then(|object| object.keys().next().cloned())
                                .unwrap_or_else(|| "request".to_string()),
                        };
                        Asked::Final(RequestError::Unreachable(format!(
                            "the engine host did not answer {name} within {} s (the request may still be running)",
                            wait.as_secs()
                        )))
                    } else {
                        Asked::Retry(RequestError::Unreachable(format!(
                            "the engine host did not answer: {error}"
                        )))
                    }
                })?;
                if read == 0 {
                    return Err(Asked::Retry(RequestError::Unreachable(
                        "the engine host closed the connection".to_string(),
                    )));
                }
                let message: Value = serde_json::from_str(&text).map_err(|error| {
                    Asked::Final(RequestError::Protocol(format!(
                        "reading the engine host's answer: {error}"
                    )))
                })?;
                if message["message"] != "reply" || message["id"] != id {
                    continue;
                }
                let result = &message["result"];
                return Ok(if let Some(value) = result.get("ok") {
                    Ok(value.clone())
                } else if let Some(text) = result.get("refused").and_then(Value::as_str) {
                    Err(text.to_string())
                } else {
                    return Err(Asked::Final(RequestError::Protocol(format!(
                        "unreadable reply {message}"
                    ))));
                });
            }
        }
    }

    impl Session for SocketSession {
        fn request(&self, command: Value) -> Result<Value, RequestError> {
            let deadline = Instant::now() + self.moving_timeout;
            let mut id = 1;
            loop {
                match self.ask(id, &command) {
                    Ok(Ok(value)) => return Ok(value),
                    Ok(Err(text)) if text == MOVING_REFUSAL && Instant::now() < deadline => {}
                    Ok(Err(text)) => return Err(RequestError::Refused(text)),
                    Err(Asked::Final(error)) => return Err(error),
                    Err(Asked::Retry(error)) => {
                        if Instant::now() >= deadline {
                            return Err(error);
                        }
                    }
                }
                std::thread::sleep(MOVING_RETRY);
                // The old writer stops serving and the next binds the same path.
                if let Ok(next) = open(&self.socket, &self.version) {
                    *self
                        .stream
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
                }
                id += 1;
            }
        }
    }
}

#[cfg(test)]
#[path = "lanes_cli_tests.rs"]
mod tests;
