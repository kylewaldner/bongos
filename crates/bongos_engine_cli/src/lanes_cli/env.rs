//! What the commands need from the machine and from the writer of a project, as two traits
//! that [`Env`] joins, and the types the traits speak in.

use super::*;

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

/// What a command printed and how it ended.
pub type Outcome = CommandOutput;

/// What the commands need from the machine: its settings, projects, clock and terminal.
pub trait Machine {
    /// `lanes.enabled` of the user settings.
    fn lanes_enabled(&self) -> bool;
    /// `pools.enabled` of the user settings.
    fn pools_enabled(&self) -> bool;
    fn projects(&self) -> Result<Vec<ProjectRef>, String>;
    /// The state directory of this machine, which holds the caches of checkout engines.
    fn state_dir(&self) -> PathBuf;
    /// The checkout at `dir`, when it is a directory holding a git checkout whose `main` has
    /// `definitions/project.toml`.
    fn checkout(&self, dir: &Path) -> Option<CheckoutInfo>;
    fn current_dir(&self) -> PathBuf;
    /// `work.enabled` of the user settings.
    fn work_enabled(&self) -> bool;
    /// `project_repository.enabled` of the user settings.
    fn project_repository_enabled(&self) -> bool;
    /// `github_lanes.enabled` of the user settings; on unless the settings turn it off, as
    /// `default.json` has it.
    fn github_lanes_enabled(&self) -> bool;
    /// Under a runner label, the user settings of the checkout `project`'s engine: the
    /// `[runner.settings]` of the profile on its `main` whose `[runner] labels` holds the label
    /// (see [`runner_settings_of`]). They stand in for the machine's settings file, as they do for
    /// the engine host. `None` elsewhere, or when no single profile lists the label.
    fn runner_settings(&self, project: &ProjectRef) -> Option<Value>;
    /// For a project named by its checkout (`--project <path>`): whether the `project.toml` on
    /// the checkout's `main` names the `github` authority. `None` for a registered project, or
    /// when the file cannot be read.
    fn checkout_under_github(&self, project: &ProjectRef) -> Option<bool>;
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
    /// `github_lanes.setup.headless` of the user settings; on unless the settings turn it off.
    fn github_setup_headless(&self) -> bool;
    /// `github_lanes.job_budget` of the user settings; on unless the settings turn it off, as
    /// `default.json` has it.
    fn github_job_budget(&self) -> bool;
    /// Asks the person `question` and returns the line answered; `None` when nobody can answer.
    fn ask(&self, question: &str) -> Option<String>;
    /// Prints `text` on standard output now, before the command ends; whether it did. What it did
    /// not print stays in the command's [`Outcome`].
    fn show(&self, text: &str) -> bool;
    /// The value of the environment variable `name`.
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
    /// The provider this process calls itself (`github cache-key` reads a tree with it).
    fn forge(&self) -> std::sync::Arc<dyn bongos_forge::Forge> {
        std::sync::Arc::new(bongos_forge::GhForge::new())
    }
}

/// What the commands need to reach the writer of a project: find it, connect to it, start an
/// engine host and run the app binary in its read mode.
pub trait Writer {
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
    /// Waits, for up to `limit`, until the project has no live writer: a host asked to stop is
    /// gone before the next command starts one. Whether it is gone.
    fn wait_writer_gone(&self, project: &ProjectRef, limit: std::time::Duration) -> bool {
        let _ = limit;
        self.writer(project).is_none()
    }
    /// Whether the engine host `writer` answers a cheap status request within `limit`; a host
    /// that accepts connections but answers nothing (wedged) does not. A refusal is an answer.
    fn writer_answers(&self, writer: &WriterInfo, limit: std::time::Duration) -> bool {
        let _ = (writer, limit);
        true
    }
    /// Kills the process that holds the writer of the project, when a host asked to stop will not
    /// go. Nothing when no process holds it.
    fn kill_writer(&self, project: &ProjectRef) {
        let _ = project;
    }
    /// [`Writer::read_mode`] with `input` written to the mode's standard input.
    fn read_mode_input(
        &self,
        project: &ProjectRef,
        args: &[String],
        input: &str,
    ) -> Result<ReadOutput, String>;
    /// Acquires the proof of a person for the statement of `plan` (the document of a
    /// `hosted-setup` plan) in a person's command: this machine's keyring, or pairing at the
    /// terminal. Writes nothing.
    fn person_proof(&self, project: &ProjectRef, plan: &Value)
    -> Result<PersonProof, ProofFailure>;
}

/// Everything the commands need: a [`Machine`] and a [`Writer`].
pub trait Env: Machine + Writer {}

impl<T: Machine + Writer + ?Sized> Env for T {}
