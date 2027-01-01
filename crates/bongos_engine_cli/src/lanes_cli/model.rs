//! The clap model of the lanes command line (its words, verbs and options) and the rewrites of
//! the arguments that run before clap reads them ([`normalize_args`]).

use bongos_hosted_model::github_request::GithubVerb;
use clap::{Parser, Subcommand, ValueEnum};

use super::{checks_cli, hosted_setup_cli, records_cli};

/// `args` as the clap model reads them: the spellings clap cannot take itself, rewritten.
///
/// - [`hoist_project`]: clap cannot let a trailing `allow_hyphen_values` list (the `profile` and
///   `ledger` words) give a `--project` back, so the option is moved in front of the word.
/// - `spell_set_up` and `spell_hand_over`: clap cannot alias a two-word spelling (`github set up`,
///   `project hand over`) to its one-word verb without changing the usage text, so the words are
///   joined before clap reads them.
pub(super) fn normalize_args(args: &[String]) -> Vec<String> {
    hosted_setup_cli::spell_hand_over(&hosted_setup_cli::spell_set_up(&hoist_project(args)))
}

#[derive(Parser, Debug)]
#[command(name = "bongos", disable_version_flag = true)]
pub(super) struct LanesCli {
    /// The project, by name, id or folder (default: the project whose folder holds the current
    /// directory, else the only project).
    #[arg(long, global = true, value_name = "name|id|path")]
    pub(super) project: Option<String>,
    #[command(subcommand)]
    pub(super) word: Word,
}

#[derive(Subcommand, Debug)]
pub(super) enum Word {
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
pub(super) enum ProjectWord {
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
pub(super) enum System {
    Local,
    Github,
}

#[derive(Subcommand, Debug)]
pub(super) enum GithubWord {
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
    pub(super) fn mode_args(&self) -> Vec<String> {
        let (verb, rest): (&str, Vec<String>) = match self {
            GithubWord::Requirements { json } | GithubWord::Status { json } => {
                let verb = if matches!(self, GithubWord::Requirements { .. }) {
                    GithubVerb::Requirements
                } else {
                    GithubVerb::Status
                };
                (
                    verb.as_str(),
                    json.then(|| "--json".to_string()).into_iter().collect(),
                )
            }
            GithubWord::Dispatch { args } => (GithubVerb::Dispatch.as_str(), args.clone()),
            GithubWord::Job { kind, firing } => (
                GithubVerb::Job.as_str(),
                kind.iter()
                    .flat_map(|kind| ["--kind".to_string(), kind.clone()])
                    .chain(
                        firing
                            .iter()
                            .flat_map(|firing| ["--firing".to_string(), firing.clone()]),
                    )
                    .collect(),
            ),
            GithubWord::Finish { args } => (GithubVerb::Finish.as_str(), args.clone()),
            GithubWord::Prepare => (GithubVerb::Prepare.as_str(), Vec::new()),
            GithubWord::GenerateFiles {
                repository,
                directory,
                definitions_commit,
            } => {
                (
                    "generate-files",
                    [repository.clone(), directory.clone()]
                        .into_iter()
                        .chain(definitions_commit.iter().flat_map(|commit| {
                            ["--definitions-commit".to_string(), commit.clone()]
                        }))
                        .collect(),
                )
            }
            GithubWord::VerifyJob { args } => (GithubVerb::VerifyJob.as_str(), args.clone()),
            GithubWord::CacheKey { args } => (GithubVerb::CacheKey.as_str(), args.clone()),
            GithubWord::Warm { args } => (GithubVerb::Warm.as_str(), args.clone()),
            GithubWord::CacheBudget { args } => (GithubVerb::CacheBudget.as_str(), args.clone()),
            GithubWord::CachePrune { args } => (GithubVerb::CachePrune.as_str(), args.clone()),
            GithubWord::CachePlace { args } => (GithubVerb::CachePlace.as_str(), args.clone()),
            GithubWord::CacheFit { args } => (GithubVerb::CacheFit.as_str(), args.clone()),
            GithubWord::Evidence { run } => (GithubVerb::Evidence.as_str(), vec![run.clone()]),
            GithubWord::Release { task, .. } => (GithubVerb::Release.as_str(), vec![task.clone()]),
            GithubWord::ClearPause { .. } => (GithubVerb::ClearPause.as_str(), Vec::new()),
            // Taken by `hosted_setup_cli` before any read mode is named from this.
            GithubWord::SetUp { .. }
            | GithubWord::Regenerate { .. }
            | GithubWord::Switch { .. } => ("hosted-setup", Vec::new()),
            GithubWord::Branch {
                request,
                round,
                index,
            } => (
                GithubVerb::Branch.as_str(),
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
pub(super) enum DecisionWord {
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
pub(super) enum WaitWord {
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
pub(super) enum TriggerWord {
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
pub(super) enum QueueWord {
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
pub(super) enum PoolWord {
    /// The holds and waiters of the pools.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(super) enum LanesWord {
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
pub(super) enum HostWord {
    Status,
    Stop {
        /// Halt running jobs now (they are interrupted) instead of at their job boundary.
        #[arg(long)]
        now: bool,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum OnOff {
    On,
    Off,
}

impl OnOff {
    pub(super) fn text(self) -> &'static str {
        match self {
            OnOff::On => "on",
            OnOff::Off => "off",
        }
    }
}

/// `args` with a `--project` that follows the `profile` or `ledger` word moved in front of it:
/// the word passes its arguments on as they are written, which would otherwise swallow the
/// option.
///
/// clap cannot do this itself: a trailing list that takes hyphen values swallows every option
/// after it, so a `--project` written after the word would never reach [`LanesCli`].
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
