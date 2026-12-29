//! One chat launch up to the terminal (design D10 and D11): what a launch is asked
//! ([`LaunchRequest`]), why it can be refused ([`LaunchError`]), the rendering of the chat's
//! runtime directory and the command line, the writer of that directory (`0700` directories,
//! `0600` files, regenerated on every launch, never copied), and the `SpawnInTerminal` that runs
//! the CLI.
//!
//! Everything the files and the environment hold comes from the renderer of
//! `bongos_chat_model`, whose only source of artifact paths is the request's `SessionContext`
//! (the task's shared artifacts). Nothing here lists a task directory.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use bongos_chat_model::{
    Agent, AgentRefusal, Capabilities, ChannelPlan, ChatRecord, ClaudeAdapter, Fallback,
    GeneratedFiles, HandoffParent, LaunchKind, LaunchPlan, LaunchSpec, RETIRED_CHAT_MESSAGE,
    RenderInput, ResolvedType, TaskFacts, context_digest, render_context, render_env,
    render_settings_allowing, render_system,
};
use bongos_work_model::{SessionContext, SharedArtifact};
use gpui::{App, Global};
use task::{HideStrategy, RevealStrategy, SpawnInTerminal, TaskId};

use crate::{AgentCommand, ChatWriteError};

/// The file the hook prints and the env names: the scope pointer and the shared artifacts.
pub const CONTEXT_FILE: &str = "context.md";
/// Claude's appended system prompt.
pub const SYSTEM_FILE: &str = "system.md";
/// Claude's `--settings` file: the `SessionStart` hook and the bell.
pub const CLAUDE_SETTINGS_FILE: &str = "claude-settings.json";
/// Claude's plugin directory, holding the type's skills.
pub const PLUGIN_DIR: &str = "plugin";
/// The name of the plugin bongos gives Claude.
const PLUGIN_NAME: &str = "bongos";

/// Everything one launch needs. The caller builds it from the record, the Work snapshot and the
/// resolved session type; the runtime reads nothing else from a task.
#[derive(Clone, Debug)]
pub struct LaunchRequest {
    /// The chat. Its `cwd` is where the CLI runs.
    pub record: ChatRecord,
    /// The record file, which must exist: a launch writes it before the CLI starts.
    pub record_path: PathBuf,
    /// The task or project directory the record lives in.
    pub scope_dir: PathBuf,
    pub task_id: Option<String>,
    pub kind: LaunchKind,
    /// What the task shares with chats, read at launch time (`session_context`).
    pub context: SessionContext,
    pub facts: TaskFacts,
    pub resolved: ResolvedType,
    /// Set for a handoff fork.
    pub handoff: Option<HandoffParent>,
    /// The CLI's capabilities; `None` takes them from the global `ChatHealth`.
    pub caps: Option<Capabilities>,
    /// Fallbacks already known to be needed (see `LaunchPlan::force`).
    pub force: Vec<Fallback>,
    /// A section the context extension (see [`add_context_extension`]) adds at the end of the
    /// context; `None` without an extension.
    pub extra_context: Option<String>,
}

/// Adds a section to the end of the context of a chat, after the shared artifacts. It never sees
/// the artifacts: hidden ones stay out of the context whatever an extension writes.
pub trait ContextExtension {
    /// The section for a `chat_type` chat, or `None` for no section. `task_id` is the top task for
    /// a project chat; it is `None` only when the index has no task.
    fn section(&self, chat_type: &str, task_id: Option<&str>, cx: &App) -> Option<String>;
}

/// The name [`set_context_extension`] installs its extension under.
const TASK_BUILDER_EXTENSION: &str = "task-builder";

#[derive(Default)]
struct GlobalContextExtensions(Vec<(String, Rc<dyn ContextExtension>)>);

impl Global for GlobalContextExtensions {}

/// Adds the context extension `name`. An earlier one of the same name is replaced where it stood;
/// otherwise the extension goes last, and sections are written in registration order.
pub fn add_context_extension(name: &str, ext: impl ContextExtension + 'static, cx: &mut App) {
    let extensions = cx.default_global::<GlobalContextExtensions>();
    let ext: Rc<dyn ContextExtension> = Rc::new(ext);
    match extensions
        .0
        .iter_mut()
        .find(|(existing, _)| existing == name)
    {
        Some(slot) => slot.1 = ext,
        None => extensions.0.push((name.to_string(), ext)),
    }
}

/// Installs the task builder's context extension. Replaces an earlier one.
pub fn set_context_extension(ext: impl ContextExtension + 'static, cx: &mut App) {
    add_context_extension(TASK_BUILDER_EXTENSION, ext, cx);
}

/// The installed extensions' sections for a launch, one per line break in registration order;
/// `None` when there is none.
#[doc(hidden)]
pub fn extension_section(chat_type: &str, task_id: Option<&str>, cx: &App) -> Option<String> {
    let extensions: Vec<_> = cx
        .try_global::<GlobalContextExtensions>()?
        .0
        .iter()
        .map(|(_, ext)| ext.clone())
        .collect();
    let sections: Vec<String> = extensions
        .iter()
        .filter_map(|ext| ext.section(chat_type, task_id, cx))
        .collect();
    (!sections.is_empty()).then(|| sections.join("\n"))
}

/// The permission rule that lets a Claude chat use every tool of the `bongos` MCP server.
const MCP_ALLOW: &str = "mcp__bongos__*";

/// What a launch tells the [`ChatLaunchExtras`] seam about the chat it is about to start.
#[derive(Clone, Debug)]
pub struct ChatLaunchInfo {
    pub chat_id: String,
    pub agent: Agent,
    /// The chat type (`implement`, ...).
    pub chat_type: String,
    /// The chat's launch directory, `<runtime>/<chat id>`: where its generated files (and the
    /// seam's `files`) are written. It does not exist yet when the seam is called.
    pub launch_dir: PathBuf,
    /// Where the CLI runs.
    pub cwd: PathBuf,
    /// The task or project directory the chat's record lives in.
    pub scope_dir: PathBuf,
    /// The task the chat is on; `None` for a chat on no task.
    pub task_id: Option<String>,
    /// The project directory, when the chat's task has one.
    pub project_dir: Option<PathBuf>,
}

/// What the [`ChatLaunchExtras`] seam adds to one Claude launch.
#[derive(Default)]
pub struct LaunchExtras {
    /// Appended to the CLI's arguments.
    pub args: Vec<String>,
    /// Added to the CLI's environment, over the launch's own variables.
    pub env: Vec<(String, String)>,
    /// Files written (mode `0600`) in the launch directory beside the settings file: a plain file
    /// name and its text. A name that is not one plain path component, or that is one of the
    /// launch's own files, makes the launch go without the extras.
    pub files: Vec<(String, String)>,
    /// Kept for as long as the chat's process runs and dropped when it exits (or the launch fails).
    pub guard: Option<Box<dyn Any>>,
}

impl LaunchExtras {
    /// Why the launch cannot take these extras, if it cannot.
    fn check(&self) -> Result<(), String> {
        let reserved = [CONTEXT_FILE, SYSTEM_FILE, CLAUDE_SETTINGS_FILE, PLUGIN_DIR];
        let mut seen = Vec::new();
        for (name, _) in &self.files {
            if !valid_id(name) || reserved.contains(&name.as_str()) || seen.contains(&name) {
                return Err(format!("`{name}` is not a usable file name"));
            }
            seen.push(name);
        }
        Ok(())
    }
}

/// The seam through which a Claude chat's launch is given more, such as an MCP server (design D9).
/// Optional: with none installed ([`set_launch_extras`]) a launch is what it always was.
pub trait ChatLaunchExtras {
    /// What to add to the launch of `chat`, or why there is nothing to add (the launch then goes
    /// without). Called for Claude chats only, and only when the CLI lists `--mcp-config`.
    fn prepare(&self, chat: &ChatLaunchInfo, cx: &mut App) -> Result<LaunchExtras, String>;
}

struct GlobalLaunchExtras(Rc<dyn ChatLaunchExtras>);

impl Global for GlobalLaunchExtras {}

/// Installs the launch seam. Replaces an earlier one.
pub fn set_launch_extras(extras: impl ChatLaunchExtras + 'static, cx: &mut App) {
    cx.set_global(GlobalLaunchExtras(Rc::new(extras)));
}

/// Removes the launch seam: launches go as they always did.
pub fn clear_launch_extras(cx: &mut App) {
    if cx.has_global::<GlobalLaunchExtras>() {
        cx.remove_global::<GlobalLaunchExtras>();
    }
}

/// Whether a launch seam is installed.
pub fn has_launch_extras(cx: &App) -> bool {
    cx.has_global::<GlobalLaunchExtras>()
}

/// What the seam adds to a launch of `info`, or `None` when no seam is installed, the CLI takes no
/// `--mcp-config` (logged), or the seam says no (logged).
#[doc(hidden)]
pub fn launch_extras(
    info: &ChatLaunchInfo,
    caps: &Capabilities,
    cx: &mut App,
) -> Option<LaunchExtras> {
    if info.agent != Agent::Claude {
        return None;
    }
    let seam = cx.try_global::<GlobalLaunchExtras>()?.0.clone();
    if !caps.has_flag("--mcp-config") {
        log::warn!(
            "chats: {} starts without the MCP server: this claude lacks --mcp-config",
            info.chat_id
        );
        return None;
    }
    let extras = seam
        .prepare(info, cx)
        .and_then(|extras| extras.check().map(|()| extras));
    match extras {
        Ok(extras) => Some(extras),
        Err(reason) => {
            log::warn!(
                "chats: {} starts without the extras of the launch seam: {reason}",
                info.chat_id
            );
            None
        }
    }
}

/// Why a launch did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    /// `chats.enabled` is false.
    Off,
    /// No open project is local.
    NoLocalProject,
    /// The chat is already running (or starting).
    AlreadyRunning,
    /// The chat's project is being removed.
    ProjectBeingRemoved,
    /// The record names an agent this version does not know.
    UnknownAgent(String),
    /// The record's agent is one bongos no longer supports; its transcript stays readable.
    Retired,
    /// The chat id cannot name a directory.
    InvalidId(String),
    /// The CLI was not found; the text says what to do.
    NotFound(String),
    /// The CLI's capabilities are not known yet; the text says what to do.
    NotProbed(String),
    /// Rendering or writing the runtime directory failed.
    Files(String),
    /// Writing the record failed.
    Record(ChatWriteError),
    /// The terminal did not start.
    Spawn(String),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::Off => write!(f, "Chats are off (chats.enabled)"),
            LaunchError::NoLocalProject => {
                write!(f, "Chats run locally; open a local project first")
            }
            LaunchError::AlreadyRunning => write!(f, "This chat is already running"),
            LaunchError::ProjectBeingRemoved => {
                write!(f, "This project is being removed; try again in a moment")
            }
            LaunchError::UnknownAgent(agent) => write!(f, "Unknown agent `{agent}`"),
            LaunchError::Retired => f.write_str(RETIRED_CHAT_MESSAGE),
            LaunchError::InvalidId(id) => write!(f, "`{id}` is not a usable chat id"),
            LaunchError::NotFound(fix) | LaunchError::NotProbed(fix) => write!(f, "{fix}"),
            LaunchError::Files(reason) => {
                write!(f, "Could not write the chat's launch files: {reason}")
            }
            LaunchError::Record(error) => write!(f, "{error}"),
            LaunchError::Spawn(reason) => write!(f, "Could not start the chat: {reason}"),
        }
    }
}

impl std::error::Error for LaunchError {}

impl From<AgentRefusal> for LaunchError {
    fn from(refusal: AgentRefusal) -> Self {
        match refusal {
            AgentRefusal::Retired => LaunchError::Retired,
            AgentRefusal::Unknown(name) => LaunchError::UnknownAgent(name),
        }
    }
}

/// A launch rendered in memory: the files to write and the command line to run.
#[doc(hidden)]
pub struct Prepared {
    pub agent: Agent,
    /// The request's record with the session id the launch gives it.
    pub record: ChatRecord,
    /// `<runtime>/<chat id>`.
    pub dir: PathBuf,
    /// Paths relative to `dir`, with their text.
    pub files: Vec<(PathBuf, String)>,
    pub spec: LaunchSpec,
    /// The shared artifacts the chat is given; kept in memory, never written.
    pub given: Vec<SharedArtifact>,
    pub digest: String,
    /// The skills the session type lists that were not found; the row says so.
    pub missing_skills: Vec<String>,
    /// The retired Codex files the session type directory holds; never read, the row says so.
    pub retired_files: Vec<String>,
}

/// Whether `id` is one plain path component.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['/', '\\', '\0'])
}

/// Renders the launch of `request` under `runtime_root` (the chats runtime directory) for an agent
/// run as `command` with `caps`. `home` is where `~/.bongos` is.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn prepare(
    request: &LaunchRequest,
    runtime_root: &Path,
    home: &Path,
    command: &AgentCommand,
    caps: &Capabilities,
) -> Result<Prepared, LaunchError> {
    prepare_with_channel(request, runtime_root, home, command, caps, None, None)
}

/// [`prepare`] with the chat channel `channel`: its hooks go into the settings file and the
/// adapter puts its socket, chat id and token in the environment. `None`, or a CLI that cannot take
/// the settings file, gives today's launch.
#[doc(hidden)]
pub fn prepare_with_channel(
    request: &LaunchRequest,
    runtime_root: &Path,
    home: &Path,
    command: &AgentCommand,
    caps: &Capabilities,
    channel: Option<ChannelPlan>,
    extras: Option<&LaunchExtras>,
) -> Result<Prepared, LaunchError> {
    let agent = request.record.launch_agent()?;
    if !valid_id(&request.record.id) {
        return Err(LaunchError::InvalidId(request.record.id.clone()));
    }
    // Only a Claude launch takes the seam's extras.
    let extras = extras.filter(|_| agent == Agent::Claude);
    let adapter = ClaudeAdapter::new(&command.command);
    let shape = adapter.shape(caps);

    let mut record = request.record.clone();
    // Claude takes the id of a new session on the command line, so it is chosen here and known
    // before the CLI starts: for a new chat and for a fork, which is a conversation of its own
    // (the source's id is in the launch kind). A resume keeps the id it resumes, and one with no
    // stored id never makes up another.
    if agent == Agent::Claude && request.kind != LaunchKind::Resume && record.session_id.is_none() {
        record.session_id = Some(uuid::Uuid::new_v4().to_string());
    }

    let dir = runtime_root.join(&record.id);
    let context_path = dir.join(CONTEXT_FILE);
    let bongos_root = home.join(".bongos");
    let skills_as_plugin =
        agent == Agent::Claude && shape.skills_as_plugin && !request.resolved.skills.is_empty();
    let input = RenderInput {
        context: &request.context,
        facts: &request.facts,
        record: &record,
        resolved: &request.resolved,
        scope_dir: &request.scope_dir,
        task_id: request.task_id.as_deref(),
        record_path: &request.record_path,
        context_path: &context_path,
        bongos_root: Some(&bongos_root),
        skills_as_plugin,
        handoff: request.handoff.as_ref(),
        extra_context: request.extra_context.as_deref(),
    };

    let context_text = render_context(&input);
    let mut files = vec![(PathBuf::from(CONTEXT_FILE), context_text.clone())];
    let mut settings_path = None;
    let mut plugin_dir = None;
    let (system_name, system_text) = match agent {
        Agent::Claude => {
            let mut text = render_system(&input);
            if shape.context_in_system {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&context_text);
            } else {
                let allow: &[&str] = if extras.is_some() { &[MCP_ALLOW] } else { &[] };
                let settings = render_settings_allowing(&context_path, channel.as_ref(), allow)
                    .map_err(|error| LaunchError::Files(error.to_string()))?;
                files.push((PathBuf::from(CLAUDE_SETTINGS_FILE), settings));
                settings_path = Some(dir.join(CLAUDE_SETTINGS_FILE));
            }
            if skills_as_plugin {
                files.extend(plugin_files(&request.resolved));
                plugin_dir = Some(dir.join(PLUGIN_DIR));
            }
            (SYSTEM_FILE, text)
        }
    };
    files.push((PathBuf::from(system_name), system_text.clone()));
    if let Some(extras) = extras {
        for (name, text) in &extras.files {
            files.push((PathBuf::from(name), text.clone()));
        }
    }

    let env = render_env(&input);
    let mut extra_args = command.extra_args.clone();
    extra_args.extend(request.resolved.overrides.extra_args.iter().cloned());
    let plan = LaunchPlan {
        kind: request.kind.clone(),
        chat: record.clone(),
        files: GeneratedFiles {
            system_path: dir.join(system_name),
            system_text,
            settings_path,
            plugin_dir,
            has_skills: !request.resolved.skills.is_empty(),
        },
        model: record
            .model
            .clone()
            .or_else(|| request.resolved.overrides.model.clone()),
        extra_args,
        env,
        force: request.force.clone(),
        // Only a Claude launch writes the settings file that carries the hooks (D7).
        channel: channel.filter(|_| agent == Agent::Claude),
    };
    let mut spec = adapter.launch(&plan, caps);
    if let Some(extras) = extras {
        spec.args.extend(extras.args.iter().cloned());
        spec.env.extend(extras.env.iter().cloned());
    }
    let given = request.context.artifacts.clone();
    let digest = context_digest(&given);
    if !request.resolved.retired_files.is_empty() {
        log::warn!(
            "chats: {} type {} holds retired files that are ignored: {}",
            record.id,
            record.chat_type,
            request.resolved.retired_files.join(", ")
        );
    }
    Ok(Prepared {
        agent,
        record,
        dir,
        files,
        spec,
        given,
        digest,
        missing_skills: request.resolved.missing_skills.clone(),
        retired_files: request.resolved.retired_files.clone(),
    })
}

/// The plugin Claude loads with `--plugin-dir`: a manifest and one `SKILL.md` per skill.
fn plugin_files(resolved: &ResolvedType) -> Vec<(PathBuf, String)> {
    let plugin = PathBuf::from(PLUGIN_DIR);
    let manifest = format!(
        "{{\n  \"name\": \"{PLUGIN_NAME}\",\n  \"version\": \"1.0.0\",\n  \"description\": \
         \"The skills bongos gives this chat\"\n}}\n"
    );
    let mut files = vec![(plugin.join(".claude-plugin").join("plugin.json"), manifest)];
    for skill in &resolved.skills {
        files.push((
            plugin.join("skills").join(&skill.name).join("SKILL.md"),
            skill.text.clone(),
        ));
    }
    files
}

/// Writes `files` into `dir`, a directory under `runtime_root`, replacing whatever an earlier
/// launch left there. `runtime_root`, `dir` and every directory below it are `0700`; the files
/// are `0600`.
#[doc(hidden)]
pub fn write_runtime_dir(
    runtime_root: &Path,
    dir: &Path,
    files: &[(PathBuf, String)],
) -> io::Result<()> {
    ensure_private_root(runtime_root)?;
    match fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    create_private_dir(dir)?;
    for (relative, text) in files {
        let path = dir.join(relative);
        if let Some(parent) = path.parent() {
            create_private_dir(parent)?;
        }
        let mut file = new_private_file(&path)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    }
    Ok(())
}

/// Makes sure `root` is a real directory of ours that only we can use: created `0700` (so there is
/// no moment it is wider), then checked with `symlink_metadata`, which refuses a symbolic link, a
/// directory of another user and a mode that is not `0700`. Missing parents are created normally.
#[cfg(unix)]
fn ensure_private_root(root: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _};
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::DirBuilder::new().mode(DIR_MODE).create(root) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    let metadata = fs::symlink_metadata(root)?;
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} {why}", root.display()),
        ))
    };
    if !metadata.file_type().is_dir() {
        return refuse("is not a real directory");
    }
    if metadata.uid() != nix::unistd::geteuid().as_raw() {
        return refuse("belongs to another user");
    }
    if metadata.mode() & 0o777 != DIR_MODE {
        return refuse("must have mode 0700");
    }
    Ok(())
}

#[cfg(not(unix))]
fn ensure_private_root(root: &Path) -> io::Result<()> {
    fs::create_dir_all(root)
}

const DIR_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

#[cfg(unix)]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt as _;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(dir)?;
    set_private(dir, DIR_MODE)
}

#[cfg(not(unix))]
fn create_private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)
}

#[cfg(unix)]
fn new_private_file(path: &Path) -> io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt as _;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
}

#[cfg(not(unix))]
fn new_private_file(path: &Path) -> io::Result<fs::File> {
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

/// Sets the mode exactly, whatever the umask made of it.
#[cfg(unix)]
fn set_private(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
fn set_private(_path: &Path, _mode: u32) -> io::Result<()> {
    Ok(())
}

/// The terminal task that runs `program` (the CLI found on the terminal environment's `PATH`) as
/// `spec` says. `base_env` is the terminal environment; the launch's own variables win over it.
#[doc(hidden)]
pub fn spawn_in_terminal(
    chat_id: &str,
    label: String,
    program: &Path,
    spec: &LaunchSpec,
    base_env: &BTreeMap<String, String>,
) -> SpawnInTerminal {
    let mut spawn = SpawnInTerminal {
        id: TaskId(format!("bongos-chat-{chat_id}")),
        full_label: label.clone(),
        command_label: label.clone(),
        label,
        command: Some(program.to_string_lossy().into_owned()),
        args: spec.args.clone(),
        cwd: Some(spec.cwd.clone()),
        use_new_terminal: true,
        allow_concurrent_runs: true,
        reveal: RevealStrategy::Never,
        hide: HideStrategy::Never,
        show_summary: false,
        show_command: false,
        show_rerun: false,
        ..SpawnInTerminal::default()
    };
    spawn.env.extend(
        base_env
            .iter()
            .chain(&spec.env)
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    spawn
}
