//! The run of the publish-diagram skill: a Claude chat of the `publish` type is given a request
//! file and writes a result file, which is read back within `diagram.publish_timeout_secs`.
//!
//! [`ChatSkillRunner`] refuses, in this order and before it writes or starts anything: Claude is not
//! usable ([`RunError::ClaudeOnly`]), the same diagram is already publishing
//! ([`RunError::AlreadyRunning`]), the skill it would use is older than [`MIN_SKILL_VERSION`] or has
//! no version ([`RunError::SkillTooOld`]). The shipped types and the shipped skill are seeded first;
//! neither ever replaces a file that is there. Then it writes `request.json` in the job directory
//! (the only file it writes; it also deletes a result file left by an earlier run), starts the chat, sends the request line and polls the result file
//! every [`POLL_INTERVAL`] until two checks in a row read the same bytes. The chat stays open after
//! the run. Only the file's bytes are returned; nothing is ever read from the chat's prose.

use std::collections::HashSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use bongos_chat::model::{Agent, PUBLISH_TYPE, SKILLS_DIR, find_skill, seed};
use bongos_chat::{ChatHealth, ChatRuntime, SendOptions};
use bongos_diagram_share::result::{
    MIN_SKILL_VERSION, PublishRequest, SKILL_MD, request_line, skill_version,
};
use gpui::{App, AppContext as _, Task, WeakEntity};
use settings::Settings as _;
use workspace::Workspace;

use crate::DiagramSettings;

/// The skill the `publish` chat runs.
pub const SKILL_NAME: &str = "publish-diagram";

/// The file the runner writes in the job directory.
pub const REQUEST_FILE: &str = "request.json";

/// How often the result file is checked.
pub const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// The timeout when `diagram.publish_timeout_secs` cannot be read.
pub const DEFAULT_TIMEOUT_SECS: u32 = 600;

/// Why a run gave no result bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunError {
    /// Claude is not usable; publishing needs it.
    ClaudeOnly,
    /// The diagram `title` is publishing already.
    AlreadyRunning { title: String },
    /// The skill file at `path` is version `version` (0 when it has none), below `min`.
    SkillTooOld {
        path: PathBuf,
        version: u32,
        min: u32,
    },
    /// The chat could not start. Transient: nothing was recorded.
    Start(String),
    /// The request line could not be sent. Transient: nothing was recorded.
    Send(String),
    /// No result file was stable within the timeout.
    Timeout { secs: u32 },
    /// Seeding the skill or writing the request failed.
    Io(String),
}

impl RunError {
    /// Whether trying again may work without changing anything.
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Start(_) | Self::Send(_) | Self::Timeout { .. })
    }
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ClaudeOnly => write!(
                f,
                "Publishing is Claude-only: set up Claude (chats.agents.claude.command). \
                 `diagram: export` still writes HTML."
            ),
            Self::AlreadyRunning { title } => write!(f, "Already publishing {title}"),
            Self::SkillTooOld { path, version, min } => {
                let dir = path.parent().unwrap_or(path);
                write!(
                    f,
                    "The publish-diagram skill at {} is version {version}; bongos needs {min}. \
                     Remove {} to restore the shipped skill.",
                    path.display(),
                    dir.display()
                )
            }
            Self::Start(reason) => write!(f, "Could not start the publish chat: {reason}"),
            Self::Send(reason) => write!(f, "Could not send to the publish chat: {reason}"),
            Self::Timeout { secs } => {
                write!(f, "The publish chat wrote no result within {secs} seconds")
            }
            Self::Io(reason) => write!(f, "Could not prepare the publish: {reason}"),
        }
    }
}

impl std::error::Error for RunError {}

/// One run: the request, where its files go, and the diagram it publishes.
#[derive(Clone, Debug, PartialEq)]
pub struct SkillJob {
    pub request: PublishRequest,
    /// Where `request.json` is written. Created when missing; never removed by the runner.
    pub job_dir: PathBuf,
    /// The task the chat is started on.
    pub task_id: String,
    /// The diagram: its task directory and slug key the run guard.
    pub task_dir: PathBuf,
    pub slug: String,
    /// The diagram's title, for messages.
    pub title: String,
}

/// Runs the skill for a job; resolves to the raw bytes of the result file.
pub trait SkillRunner {
    fn run(&self, job: SkillJob, cx: &mut App) -> Task<Result<Vec<u8>, RunError>>;

    /// Whether a run could start Claude now; a publish asks before anything else is done.
    fn claude_ready(&self, _cx: &App) -> bool {
        true
    }

    /// Whether the skill a run would use is new enough ([`RunError::SkillTooOld`] when it is
    /// not), read without writing anything; a publish asks before anything else is done.
    fn check_skill(&self, _cx: &App) -> Result<(), RunError> {
        Ok(())
    }
}

/// Where skills are looked up: the types root, then `<claude_home>/skills`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillRoots {
    pub types_root: PathBuf,
    pub claude_home: PathBuf,
}

/// What the runner needs from chats; the app's own ([`AppChatPort`]) or a test's.
pub trait ChatPort {
    /// Whether a Claude chat may start (Claude is not known to be missing or logged out).
    fn claude_healthy(&self, cx: &App) -> bool;
    /// Where the types and skills are; `None` while chats are not running.
    fn roots(&self, cx: &App) -> Option<SkillRoots>;
    /// Starts a Claude chat of the `publish` type on `task_id`; resolves to its id.
    fn start(&self, task_id: &str, cx: &mut App) -> Task<Result<String, String>>;
    /// Sends `text` to the chat and submits it.
    fn send(&self, chat_id: &str, text: String, cx: &mut App) -> Task<Result<(), String>>;
}

/// The app's chats, started in `workspace`.
pub struct AppChatPort {
    pub workspace: WeakEntity<Workspace>,
}

impl ChatPort for AppChatPort {
    fn claude_healthy(&self, cx: &App) -> bool {
        ChatHealth::global(cx)
            .is_some_and(|health| health.read(cx).health(Agent::Claude).is_offered())
    }

    fn roots(&self, cx: &App) -> Option<SkillRoots> {
        let runtime = ChatRuntime::global(cx)?;
        let runtime = runtime.read(cx);
        Some(SkillRoots {
            types_root: runtime.store().read(cx).types_root(cx),
            claude_home: runtime.home().join(".claude"),
        })
    }

    fn start(&self, task_id: &str, cx: &mut App) -> Task<Result<String, String>> {
        let Some(workspace) = self.workspace.upgrade() else {
            return Task::ready(Err("the workspace is closed".to_string()));
        };
        workspace.update(cx, |workspace, cx| {
            bongos_chat::start_chat_for_handoff(task_id, Agent::Claude, PUBLISH_TYPE, workspace, cx)
        })
    }

    fn send(&self, chat_id: &str, text: String, cx: &mut App) -> Task<Result<(), String>> {
        let sent = bongos_chat::send(chat_id, text, SendOptions { submit: true }, cx);
        cx.background_spawn(async move { sent.await.map(drop).map_err(|error| error.to_string()) })
    }
}

type Places = LazyLock<Mutex<HashSet<(PathBuf, String)>>>;

/// The diagrams whose skill is running, keyed by task directory and slug.
static RUNNING: Places = LazyLock::new(|| Mutex::new(HashSet::new()));

/// The diagrams going through a publish, from its first check to its record, keyed the same way.
/// Apart from [`RUNNING`], so the publish holds its place while its own skill run takes one.
static PUBLISHING: Places = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Holds one diagram's place in [`RUNNING`] (or [`PUBLISHING`]) until dropped, whatever way the run
/// ends.
pub(crate) struct RunGuard {
    key: (PathBuf, String),
    places: &'static Places,
}

impl RunGuard {
    /// Takes the place of the diagram `slug` of `task_dir`; `None` while another run holds it.
    pub(crate) fn acquire(task_dir: &Path, slug: &str) -> Option<Self> {
        Self::acquire_in(&RUNNING, task_dir, slug)
    }

    /// Takes the place of a whole publish of the diagram `slug` of `task_dir`; `None` while another
    /// publish of it holds it.
    pub(crate) fn acquire_publish(task_dir: &Path, slug: &str) -> Option<Self> {
        Self::acquire_in(&PUBLISHING, task_dir, slug)
    }

    fn acquire_in(places: &'static Places, task_dir: &Path, slug: &str) -> Option<Self> {
        let key = (task_dir.to_path_buf(), slug.to_string());
        let inserted = places
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(key.clone());
        // The lock is released before a guard exists, so no guard is ever dropped under it.
        inserted.then(|| Self { key, places })
    }

    /// Whether a run of the diagram `slug` of `task_dir` holds its place.
    #[cfg(test)]
    pub(crate) fn is_held(task_dir: &Path, slug: &str) -> bool {
        let running = RUNNING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        running.contains(&(task_dir.to_path_buf(), slug.to_string()))
    }
}

impl Drop for RunGuard {
    fn drop(&mut self) {
        let mut running = self
            .places
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        running.remove(&self.key);
    }
}

/// The runner that drives a Claude chat through `port`.
pub struct ChatSkillRunner {
    port: Rc<dyn ChatPort>,
}

impl ChatSkillRunner {
    pub fn new(port: Rc<dyn ChatPort>) -> Self {
        Self { port }
    }

    /// The runner of the app's chats, started in `workspace`.
    pub fn app(workspace: WeakEntity<Workspace>) -> Self {
        Self::new(Rc::new(AppChatPort { workspace }))
    }
}

impl SkillRunner for ChatSkillRunner {
    fn run(&self, job: SkillJob, cx: &mut App) -> Task<Result<Vec<u8>, RunError>> {
        let roots = self.port.roots(cx).filter(|_| self.port.claude_healthy(cx));
        let Some(roots) = roots else {
            return Task::ready(Err(RunError::ClaudeOnly));
        };
        let Some(guard) = RunGuard::acquire(&job.task_dir, &job.slug) else {
            return Task::ready(Err(RunError::AlreadyRunning { title: job.title }));
        };
        let secs = DiagramSettings::try_get(cx)
            .map(|settings| settings.publish_timeout_secs)
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .max(1);
        let port = self.port.clone();
        cx.spawn(async move |cx| {
            let _guard = guard;
            let SkillJob {
                request,
                job_dir,
                task_id,
                ..
            } = job;
            let result_path = PathBuf::from(&request.result);
            let request_path = cx
                .background_spawn(async move { prepare(&roots, &job_dir, &request) })
                .await?;

            let chat_id = cx
                .update(|cx| port.start(&task_id, cx))
                .await
                .map_err(RunError::Start)?;
            cx.update(|cx| port.send(&chat_id, request_line(&request_path), cx))
                .await
                .map_err(RunError::Send)?;

            let polls = u64::from(secs) * 1000 / POLL_INTERVAL.as_millis() as u64;
            let mut last: Option<Vec<u8>> = None;
            for poll in 0..=polls {
                if poll > 0 {
                    cx.background_executor().timer(POLL_INTERVAL).await;
                }
                let path = result_path.clone();
                let now = cx.background_spawn(async move { read_result(&path) }).await;
                if now.is_some() && now == last {
                    return Ok(now.unwrap_or_default());
                }
                last = now;
            }
            Err(RunError::Timeout { secs })
        })
    }

    fn claude_ready(&self, cx: &App) -> bool {
        self.port.claude_healthy(cx) && self.port.roots(cx).is_some()
    }

    fn check_skill(&self, cx: &App) -> Result<(), RunError> {
        let Some(roots) = self.port.roots(cx) else {
            return Err(RunError::ClaudeOnly);
        };
        // No skill yet: the run installs the shipped one, which is new enough.
        match find_skill(SKILL_NAME, &roots.types_root, &roots.claude_home) {
            Some(skill) => check_version(&skill.dir, &skill.text),
            None => Ok(()),
        }
    }
}

/// [`RunError::SkillTooOld`] when the skill in `dir` with the text `text` is older than
/// [`MIN_SKILL_VERSION`] or has no version.
fn check_version(dir: &Path, text: &str) -> Result<(), RunError> {
    let version = skill_version(text).unwrap_or(0);
    if version < MIN_SKILL_VERSION {
        return Err(RunError::SkillTooOld {
            path: dir.join("SKILL.md"),
            version,
            min: MIN_SKILL_VERSION,
        });
    }
    Ok(())
}

/// Seeds the types and the skill, checks the skill's version, and writes the request. Returns the
/// path of the request file.
fn prepare(
    roots: &SkillRoots,
    job_dir: &Path,
    request: &PublishRequest,
) -> Result<PathBuf, RunError> {
    seed(&roots.types_root).map_err(|error| RunError::Io(error.to_string()))?;
    install_skill(&roots.types_root)?;
    let skill = find_skill(SKILL_NAME, &roots.types_root, &roots.claude_home)
        .ok_or_else(|| RunError::Io(format!("the {SKILL_NAME} skill could not be read")))?;
    check_version(&skill.dir, &skill.text)?;
    let io = |path: &Path, error: io::Error| RunError::Io(format!("{}: {error}", path.display()));
    fs::create_dir_all(job_dir).map_err(|error| io(job_dir, error))?;
    // A result left by an earlier run must not be read as this run's answer.
    debug_assert!(Path::new(&request.result).is_absolute());
    match fs::remove_file(&request.result) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(Path::new(&request.result), error)),
    }
    let path = job_dir.join(REQUEST_FILE);
    let json =
        serde_json::to_vec_pretty(request).map_err(|error| RunError::Io(error.to_string()))?;
    fs::write(&path, json).map_err(|error| io(&path, error))?;
    Ok(path)
}

/// Writes the shipped skill to `<types_root>/skills/publish-diagram/SKILL.md` unless a file is
/// there; whatever is there stays.
pub fn install_skill(types_root: &Path) -> Result<(), RunError> {
    let dir = types_root.join(SKILLS_DIR).join(SKILL_NAME);
    let io = |path: &Path, error: io::Error| RunError::Io(format!("{}: {error}", path.display()));
    fs::create_dir_all(&dir).map_err(|error| io(&dir, error))?;
    let path = dir.join("SKILL.md");
    let mut file = match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => return Ok(()),
        Err(error) => return Err(io(&path, error)),
    };
    file.write_all(SKILL_MD.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| io(&path, error))
}

/// The bytes of the result file; `None` while it is missing, empty or unreadable.
fn read_result(path: &Path) -> Option<Vec<u8>> {
    fs::read(path).ok().filter(|bytes| !bytes.is_empty())
}

/// A runner that answers from a queue, for the flows' tests.
#[cfg(test)]
pub(crate) mod fake {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;

    use futures::channel::oneshot;
    use gpui::{App, Task};

    use super::{RunError, SkillJob, SkillRunner};

    #[derive(Default)]
    pub(crate) struct FakeSkillRunner {
        /// Every job run, in order.
        pub jobs: RefCell<Vec<SkillJob>>,
        /// The answers, in order; once empty every run times out.
        pub answers: RefCell<VecDeque<Result<Vec<u8>, RunError>>>,
        /// When set, the next run answers only once this is sent (a dropped sender times out).
        pub gate: RefCell<Option<oneshot::Receiver<Result<Vec<u8>, RunError>>>>,
        /// Claude counts as not usable.
        pub claude_missing: Cell<bool>,
        /// The skill counts as too old.
        pub skill_too_old: Cell<bool>,
    }

    fn timeout() -> RunError {
        RunError::Timeout {
            secs: super::DEFAULT_TIMEOUT_SECS,
        }
    }

    impl SkillRunner for FakeSkillRunner {
        fn run(&self, job: SkillJob, cx: &mut App) -> Task<Result<Vec<u8>, RunError>> {
            self.jobs.borrow_mut().push(job);
            if let Some(gate) = self.gate.borrow_mut().take() {
                return cx
                    .foreground_executor()
                    .spawn(async move { gate.await.unwrap_or_else(|_| Err(timeout())) });
            }
            let answer = self
                .answers
                .borrow_mut()
                .pop_front()
                .unwrap_or_else(|| Err(timeout()));
            Task::ready(answer)
        }

        fn claude_ready(&self, _cx: &App) -> bool {
            !self.claude_missing.get()
        }

        fn check_skill(&self, _cx: &App) -> Result<(), RunError> {
            if self.skill_too_old.get() {
                return Err(RunError::SkillTooOld {
                    path: "/skills/publish-diagram/SKILL.md".into(),
                    version: 0,
                    min: bongos_diagram_share::result::MIN_SKILL_VERSION,
                });
            }
            Ok(())
        }
    }
}

#[cfg(test)]
#[path = "skill_run_tests.rs"]
mod tests;
