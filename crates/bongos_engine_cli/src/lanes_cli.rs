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
use clap::{CommandFactory as _, Parser};
use serde_json::{Value, json};

pub use bongos_engine_protocol::command::CliCommand;
#[cfg(test)]
use bongos_engine_protocol::command::CliWorkflowVerb;
use bongos_engine_protocol::wire::LanesVerb;
#[cfg(test)]
use bongos_engine_protocol::wire::{ANSWER_TIMEOUT, HostCtl, SLOW_ANSWER_TIMEOUT};
use bongos_hosted_model::github_request::GithubRequest;

#[path = "checks_cli.rs"]
mod checks_cli;
#[path = "lanes_cli/github.rs"]
mod github;
#[path = "github_branch.rs"]
mod github_branch;
#[path = "github_dispatch.rs"]
mod github_dispatch;
#[path = "github_job.rs"]
mod github_job;
#[path = "hosted_setup_cli.rs"]
mod hosted_setup_cli;
#[path = "lanes_cli/model.rs"]
mod model;
#[path = "records_cli.rs"]
pub mod records_cli;
use model::*;
#[path = "lanes_cli/command.rs"]
mod command;
use command::*;
#[path = "lanes_cli/send.rs"]
mod send;
use send::*;
#[path = "lanes_cli/render.rs"]
mod render;
pub use render::{render_pools, render_queue_items, render_triggers};

/// The first words that make `bongos` run this module instead of opening paths.
pub const WORDS: [&str; 14] = [
    "lanes", "run", "host", "trigger", "queue", "pool", "profile", "wait", "decision", "ledger",
    "github", "project", "checks", "records",
];

/// What the engine host answers a request with when the writer moves to another process.
pub use bongos_engine_protocol::wire::MOVING_REFUSAL;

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

use bongos_engine_protocol::exit::{CommandOutput, ExitClass};

pub const EXIT_DONE: i32 = ExitClass::Done as i32;
pub const EXIT_REFUSED: i32 = ExitClass::Refused as i32;
pub const EXIT_USAGE: i32 = ExitClass::Usage as i32;
pub const EXIT_HOST_START: i32 = ExitClass::HostStart as i32;
pub const EXIT_PROTOCOL: i32 = ExitClass::Protocol as i32;
/// The headless set up words are done but a step is pending (a pull request to merge, a verify
/// to answer).
pub const EXIT_PENDING: i32 = ExitClass::Pending as i32;

/// Whether `first` (the argument after the program name) is one of the words of this module.
pub fn is_lanes_word(first: Option<&str>) -> bool {
    first.is_some_and(|first| WORDS.contains(&first))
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

pub use bongos_engine_protocol::wire::RequestError;

/// A connection to the writer.
pub trait Session {
    /// Sends `command` and returns the writer's answer, waiting `timeout` for it.
    fn request(
        &self,
        command: &CliCommand,
        timeout: std::time::Duration,
    ) -> Result<Value, RequestError>;
}

/// What the app binary printed in its read mode.
pub type ReadOutput = CommandOutput;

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

/// What a command printed and how it ended.
pub type Outcome = CommandOutput;

fn line(mut text: String) -> String {
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// Runs the command `args` (the arguments after the program name) and says what it printed.
pub fn execute(args: &[String], env: &dyn Env) -> Outcome {
    let args = normalize_args(args);
    let parsed = match LanesCli::try_parse_from(
        std::iter::once("bongos".to_string()).chain(args.iter().cloned()),
    ) {
        Ok(parsed) => parsed,
        Err(error) => {
            let text = error.render().to_string();
            return if error.use_stderr() {
                Outcome::fail(ExitClass::Usage, text)
            } else {
                Outcome::done(text)
            };
        }
    };
    if let Err(text) = check_lanes(&parsed.word).and_then(|()| check_fields(&parsed.word, env)) {
        return Outcome::fail(ExitClass::Usage, text);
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
            Err(text) => Outcome::fail(ExitClass::Usage, format!("github generate-files: {text}")),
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
        return Outcome::fail(ExitClass::Refused, text);
    }
    let project = match project {
        Ok(project) => project,
        Err(text) => {
            return match scheduled_firing(&parsed.word) {
                Some(trigger) => miss(parsed.project.as_deref(), trigger, &text, env),
                None => Outcome::fail(ExitClass::Usage, text),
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
        return Outcome::fail(
            ExitClass::Refused,
            bongos_hosted::github_words::AUTHORITY_REFUSAL,
        );
    }
    if let Word::Github { verb } = &parsed.word
        && let Some(outcome) = hosted_setup_cli::run(&project, verb, env)
    {
        return outcome;
    }
    if let Word::Project { verb } = &parsed.word {
        return hosted_setup_cli::hand_over(&project, verb, env);
    }
    // The process modes of the word, their arguments read once into the requests they send.
    if let Word::Github { verb } = &parsed.word
        && let Some(call) = github::GithubCall::of(verb, env)
    {
        return match call {
            Ok(call) => call.run(&project, env),
            Err(text) => Outcome::fail(ExitClass::Usage, text),
        };
    }
    if let Word::Checks { verb } = &parsed.word {
        return run_command(&project, verb.command(Some(&project.id)), env);
    }
    let command = command_of(&parsed.word, env);
    run_command(&project, command, env)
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
            ExitClass::Usage,
            format!("{reason}\nthis firing was recorded in {MISSES_FILE}"),
        ),
        Err(error) => Outcome::fail(
            ExitClass::Usage,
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

/// The `github` host command `request`, its payload the request's own and its answer waited for
/// as long as the request says ([`GithubRequest::answer_timeout`]).
fn github_extension(request: GithubRequest) -> Command {
    Command::Extension {
        namespace: "github",
        verb: request.verb().as_str(),
        payload: request.payload(),
        github: Some(request),
        no_writer: NoWriter::StartHost,
        doc: None,
        json: false,
    }
}

fn lane_verb(verb: LanesVerb, lane: Option<String>, json: bool) -> Command {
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

/// Whether a lanes verb with no writer runs the app's read mode.
fn reads_lane_verb(verb: LanesVerb) -> bool {
    matches!(
        verb,
        LanesVerb::Status | LanesVerb::DryRun | LanesVerb::Pick
    )
}

/// The word a lanes verb goes by on the command line.
fn lane_verb_name(verb: LanesVerb) -> &'static str {
    match verb {
        LanesVerb::Start => "start",
        LanesVerb::Stop => "stop",
        LanesVerb::Pause => "pause",
        LanesVerb::Resume => "resume",
        LanesVerb::Adopt => "adopt",
        LanesVerb::DryRun => "dry-run",
        LanesVerb::Pick => "pick",
        LanesVerb::Status => "status",
        LanesVerb::AcceptGraph => "accept-graph",
        LanesVerb::ResolveParentChange => "resolve-parent-change",
    }
}

/// Whether `command` with no writer would run the app's read mode.
fn reads_without_writer(command: &Command) -> bool {
    match command {
        Command::Read(_) => true,
        Command::Extension {
            no_writer: NoWriter::Read(_),
            ..
        } => true,
        Command::LaneVerb { verb, .. } => reads_lane_verb(*verb),
        _ => false,
    }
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

/// The usage text of the lanes words, for `bongos --help`.
pub fn usage() -> String {
    LanesCli::command().render_help().to_string()
}

#[cfg(unix)]
pub use real::RealEnv;

#[cfg(unix)]
pub(crate) mod real;

#[cfg(test)]
#[path = "lanes_cli_tests.rs"]
mod tests;
