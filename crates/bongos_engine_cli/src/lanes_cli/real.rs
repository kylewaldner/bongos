use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::Value;

use bongos_hosted_model::generate::RUNNER_LABEL_ENV;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROFILES_DIR};

use bongos_engine_protocol::client::BlockingClient;
use bongos_engine_protocol::command::CliCommand;
use bongos_engine_protocol::host_file::read_host_info;
use bongos_engine_protocol::locations::{LOCATIONS_FILE, read_entries};

use crate::host_record::{HostInfo, HostMode};

use super::{
    CheckoutInfo, GITHUB_LANES_DEFAULT, Machine, PersonProof, ProjectRef, ProofFailure, ReadOutput,
    RequestError, Session, StartFailure, Writer, WriterInfo,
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
/// How long a caller waits for the writer that refused a started host to announce itself.
const EXITED_GRACE: Duration = Duration::from_secs(2);

/// The machine this process runs on.
pub struct RealEnv {
    /// The app binary that runs engine hosts and the read mode.
    pub program: PathBuf,
    /// The version the project socket's server must run.
    pub bongos_version: String,
}

/// The projects of the record at `path`; none when it does not exist.
fn recorded_projects(path: &Path) -> Result<Vec<ProjectRef>, String> {
    Ok(read_entries(path)?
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

/// The user's settings file, read once per process; a key it does not set is on, as in the
/// default settings, where `lanes`, `work` and `project_repository` are enabled. The command
/// line writes no settings file, so what one read found holds for the life of the process. A
/// file that is missing, unreadable or malformed gives `Value::Null` (every switch on) for that
/// call only: a failure is never cached, so the next call reads the file again.
fn user_settings() -> Value {
    static SETTINGS: OnceLock<Value> = OnceLock::new();
    cached_settings(&SETTINGS, || {
        let text = std::fs::read_to_string(paths::settings_file()).ok()?;
        serde_json_lenient::from_str::<Value>(&text).ok()
    })
}

/// The value in `cell` when a read set it; otherwise the result of `read`, kept in `cell` only
/// when it is `Some` (a read and parse that both succeeded). `None` gives `Value::Null` and
/// leaves `cell` empty. Two first reads that race both parse, and the first to set the cell
/// wins, so every caller sees one value.
pub(crate) fn cached_settings(cell: &OnceLock<Value>, read: impl Fn() -> Option<Value>) -> Value {
    if let Some(settings) = cell.get() {
        return settings.clone();
    }
    match read() {
        Some(parsed) => cell.get_or_init(|| parsed).clone(),
        None => Value::Null,
    }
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
    let file = read_host_info(&project.state)?;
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

impl Machine for RealEnv {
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

    fn state_dir(&self) -> PathBuf {
        paths::state_dir().to_path_buf()
    }

    fn checkout(&self, dir: &Path) -> Option<CheckoutInfo> {
        checkout_info(dir)
    }

    fn current_dir(&self) -> PathBuf {
        std::env::current_dir().unwrap_or_default()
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
}

impl Writer for RealEnv {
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

    fn writer_answers(&self, writer: &WriterInfo, limit: Duration) -> bool {
        let Some(socket) = &writer.socket else {
            return true;
        };
        let answered = self.connect(socket).and_then(|session| {
            session.request(
                &CliCommand::Host(bongos_engine_protocol::wire::HostCtl::Status),
                limit,
            )
        });
        !matches!(answered, Err(RequestError::Unreachable(_)))
    }

    #[allow(clippy::disallowed_methods)]
    fn kill_writer(&self, project: &ProjectRef) {
        if let Some(writer) = self.writer(project) {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", &writer.pid.to_string()])
                .status();
        }
    }

    fn writer(&self, project: &ProjectRef) -> Option<WriterInfo> {
        live_writer(project)
    }

    fn connect(&self, socket: &Path) -> Result<Box<dyn Session>, RequestError> {
        Ok(Box::new(BlockingClient::connect(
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
                "Refused: no proof of a person (the proof's process gave no answer).".to_string(),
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

impl Session for BlockingClient {
    fn request(&self, command: &CliCommand, timeout: Duration) -> Result<Value, RequestError> {
        BlockingClient::request(self, command, timeout)
    }
}
