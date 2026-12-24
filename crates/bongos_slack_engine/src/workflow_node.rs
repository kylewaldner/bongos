//! The workflow steps `slack-read` and `slack-post`: the built-ins behind program nodes with
//! `use = "slack-read"` and `use = "slack-post"`, and their live status lines in the run view.
//!
//! Every request goes through the [`SlackService`], so its rate-limit wait, caches, post queue and
//! token rules apply. The runtime calls the built-ins with itself locked, so each hands the work to
//! a worker on the app's main thread and returns; what the start gate needs is kept in a snapshot
//! the worker refreshes whenever the service changes.
//!
//! - `slack-read` (`with`: `channel` as `#name`, `@user` or a conversation id, `count` from 1 to
//!   200, default 50, `thread` as a timestamp or a message link) reads up to `count` messages,
//!   100 per request, and answers `messages` (a JSON array of `{ts, time, author, author_id,
//!   text, thread_ts, link}`, oldest first), `quoted` (the messages quoted as data for a prompt),
//!   `count` and `has_older`. A failure of Slack fails the try as `service unavailable`, which is
//!   retried.
//! - `slack-post` (`with`: `channel`, `text`, `thread`) posts the text once and answers `link`,
//!   `channel` and `ts`. Any failure fails the try as `post not sent`, which is never retried.
//!   An attended run posts at once; an unattended run posts at once only to a conversation on
//!   its project's allowed list, and otherwise asks first with the exact text (a start gate). A
//!   run with no project is allowed nothing.
//! - After a crash or a quit interrupted a post, the next try always asks, saying a previous try
//!   may already have posted. A try that started but whose start was never recorded (a crash in
//!   between) is replayed with the same try number: the post's intent file in the attempt's
//!   directory says it may have been sent, and the replay fails as `post not sent`.
//! - `channel` and `text` are templates over the run's inputs, the results of finished nodes and
//!   the fan-out item, as an agent's prompt is.
//! - While Slack is off or not connected, a try fails at once with that message and nothing is
//!   sent.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bongos_slack_model::approval::{Decision, PostSummary, decide};
use bongos_slack_model::render::{self, UserNames};
use bongos_slack_model::types::{
    Conversation, ConversationId, ConversationKind, Cursor, Message, Ts,
};
use bongos_slack_model::{AllowedList, Destination, Origin, quote};
use bongos_workflow::runtime::{Finish, RunBinding};
use bongos_workflow::task_link::prompt_scope;
use bongos_workflow::{
    BuiltinNode, BuiltinNodes, BuiltinStart, NodeStatus, NodeStatusSource, NodeStatusSources, RunId,
};
use bongos_workflow_model::definition::{SLACK_POST_PROGRAM, SLACK_READ_PROGRAM};
use bongos_workflow_model::record::StartedBy;
use bongos_workflow_model::template::{Scope, render as render_template};
use bongos_workflow_model::validate::{SLACK_READ_DEFAULT_COUNT, SLACK_READ_MAX_COUNT};
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, AsyncApp, Entity, WeakEntity};
use serde_json::{Value, json};

use crate::allowed_list;
use crate::connection::{self, Connection};
use crate::message_link::MessageLink;
use crate::read_data::{ConversationEntry, conversation_entries, picker_entries};
use crate::service::{
    Answer, NOT_CONNECTED_MESSAGE, OFF_MESSAGE, PostCheck, RECONNECT_MESSAGE, Read, SlackError,
    SlackService, SlackState,
};

/// The most messages one history request asks for.
pub const READ_PAGE: usize = 100;
/// The most pages of a thread's replies one read goes through.
const MAX_REPLY_PAGES: usize = 20;
/// The most unknown authors looked up for one read.
const MAX_AUTHOR_LOOKUPS: usize = 50;

/// What the question of a post that a crash or a quit interrupted starts with.
pub fn previous_try_warning(channel: &str) -> String {
    format!("A previous try may already have posted this; check {channel} first.")
}

/// The project of a run, from its binding; `None` for a run with no project.
pub type ProjectOf = Arc<dyn Fn(Option<&RunBinding>) -> Option<String> + Send + Sync>;

/// The project of the run's task: the open project repository whose files hold the task's
/// directory.
pub fn task_project(cx: &mut App) -> ProjectOf {
    let repos = bongos_work_engine::project_repos::OpenProjectRepos::global(cx);
    Arc::new(move |binding: Option<&RunBinding>| {
        let binding = binding?;
        repos
            .list()
            .into_iter()
            .map(|loaded| loaded.repo().location().clone())
            .find(|location| binding.task_dir.starts_with(&location.files))
            .map(|location| location.id)
    })
}

/// The files a process with no window reads again before every try, since the window may
/// disconnect Slack or turn `slack.enabled` off while it runs: the Slack directory (with
/// `connection.toml`) and the user settings file.
#[derive(Clone, Debug)]
pub struct HostFiles {
    pub dir: PathBuf,
    pub settings_file: PathBuf,
}

impl HostFiles {
    /// Whether the settings file leaves `slack.enabled` on (it is on by default, so a missing or
    /// invalid file or key does too), and the connection `connection.toml` holds.
    fn read(&self) -> (bool, Option<Connection>) {
        let enabled = std::fs::read_to_string(&self.settings_file)
            .ok()
            .and_then(|text| ::settings::parse_json_with_comments::<Value>(&text).ok())
            .and_then(|content| content.get("slack")?.get("enabled")?.as_bool())
            .unwrap_or(true);
        (enabled, connection::read_connection(&self.dir))
    }

    /// The connection Slack would be asked with now, by the files alone, or why it cannot be.
    fn ready(&self) -> Result<Connection, SlackError> {
        let (enabled, found) = self.read();
        ready_of(enabled, found)
    }

    /// [`Self::ready`], first setting the app's `slack.enabled` and connection to the files', so
    /// a connect or an enable in the window is seen here, and a connection that changed drops the
    /// client and the caches of the earlier one.
    fn refresh(&self, cx: &mut App) -> Result<(), SlackError> {
        let (enabled, found) = self.read();
        let ready = ready_of(enabled, found.clone()).map(|_| ());
        SlackService::set_enabled_from_file(enabled, cx);
        connection::reload(found, cx);
        ready
    }

    /// [`Self::refresh`] before every send of a post, also after a rate-limit wait.
    fn post_check(&self) -> PostCheck {
        let host = self.clone();
        Rc::new(move |cx: &mut AsyncApp| cx.update(|cx| host.refresh(cx)))
    }
}

fn ready_of(enabled: bool, connection: Option<Connection>) -> Result<Connection, SlackError> {
    if !enabled {
        Err(SlackError::Off)
    } else {
        connection.ok_or(SlackError::NotConnected)
    }
}

/// [`HostFiles::refresh`] of a process with no window; the window's state is live already.
fn refresh(host: Option<&HostFiles>, cx: &mut AsyncApp) -> Result<(), String> {
    host.map_or(Ok(()), |host| {
        cx.update(|cx| host.refresh(cx))
            .map_err(|error| error.to_string())
    })
}

/// How a node's `channel` names its conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Channel {
    Id(ConversationId),
    /// `#name` or `@user`, as the picker names it.
    Named(String),
}

impl Channel {
    fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if let Ok(id) = ConversationId::parse(text) {
            return Ok(Self::Id(id));
        }
        if text.len() > 1 && (text.starts_with('#') || text.starts_with('@')) {
            return Ok(Self::Named(text.to_string()));
        }
        Err(format!(
            "`with.channel` must be #name, @user or a conversation id, not \"{text}\""
        ))
    }

    /// The conversation this names among `entries`, without asking Slack.
    fn known(&self, entries: &[ConversationEntry]) -> Option<ConversationId> {
        match self {
            Self::Id(id) => Some(id.clone()),
            Self::Named(name) => entries
                .iter()
                .find(|entry| entry.label.eq_ignore_ascii_case(name))
                .map(|entry| entry.id.clone()),
        }
    }

    /// How the channel is shown: as written, so a question asked about it never changes with
    /// what the service has seen since.
    fn label(&self) -> String {
        match self {
            Self::Named(name) => name.clone(),
            Self::Id(id) => id.to_string(),
        }
    }
}

/// A thread named by its timestamp or by a link to one of its messages.
fn parse_thread(text: &str) -> Result<Ts, String> {
    let text = text.trim();
    if let Ok(ts) = Ts::parse(text) {
        return Ok(ts);
    }
    MessageLink::parse(text)
        .map(|link| link.thread())
        .ok_or_else(|| {
            "`with.thread` must be a message timestamp (like 1730000000.000100) or a message link"
                .to_string()
        })
}

/// The values `channel` and `text` may name: the run's inputs, `nodes.<node>.<field>` of every
/// node's last successful result, and `item` in a fan-out branch.
pub fn template_scope(start: &BuiltinStart<'_>) -> Scope {
    let mut scope = start
        .binding
        .map(|binding| prompt_scope(&binding.inputs))
        .unwrap_or_default();
    for finished in &start.state.finished {
        let Some(fields) = finished
            .result
            .as_ref()
            .filter(|_| finished.succeeded())
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (field, value) in fields {
            scope.set(
                format!("nodes.{}.{field}", finished.key.node),
                value_text(value),
            );
        }
    }
    if let Some(item) = branch_item(start) {
        scope.set("item", item);
    }
    scope
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

fn last_result<'a>(state: &'a RunState, node: &str, branch: &[(String, u32)]) -> Option<&'a Value> {
    state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.key.node == node && finished.key.branch == branch)
        .find_map(|finished| finished.result.as_ref().filter(|_| finished.succeeded()))
}

/// The item of the innermost fan-out branch the key runs in.
fn branch_item(start: &BuiltinStart<'_>) -> Option<String> {
    let ((fan, index), outer) = start.key.branch.split_last()?;
    let result = last_result(start.state, fan, outer)?;
    let node = start.definition.node(fan)?;
    node.routes
        .iter()
        .filter_map(|route| route.fan_out.as_ref())
        .find_map(|fan_out| match result.get(&fan_out.over) {
            Some(Value::Array(items)) => items.get(*index as usize).map(value_text),
            _ => None,
        })
}

/// `with.<key>` of the node `start` runs, rendered over the run's state.
fn with_text(start: &BuiltinStart<'_>, scope: &Scope, key: &str) -> Result<Option<String>, String> {
    let node = start
        .definition
        .node(&start.key.node)
        .ok_or_else(|| format!("no node '{}' in the definition", start.key.node))?;
    let Some(value) = node.with.get(key) else {
        return Ok(None);
    };
    let text = value
        .as_str()
        .ok_or_else(|| format!("`with.{key}` must be text"))?;
    render_template(text, scope)
        .map(Some)
        .map_err(|error| format!("`with.{key}`: {error}"))
}

/// A read a `slack-read` try asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadJob {
    run: RunId,
    key: NodeKey,
    try_number: u32,
    channel: Channel,
    count: usize,
    thread: Option<Ts>,
}

impl ReadJob {
    fn read(start: &BuiltinStart<'_>) -> Result<Self, String> {
        let scope = template_scope(start);
        let channel = with_text(start, &scope, "channel")?
            .ok_or_else(|| "a slack-read node needs `with.channel`".to_string())?;
        let channel = Channel::parse(&channel)?;
        let thread = with_text(start, &scope, "thread")?
            .filter(|thread| !thread.trim().is_empty())
            .map(|thread| parse_thread(&thread))
            .transpose()?;
        let node = start.definition.node(&start.key.node);
        let count = match node.and_then(|node| node.with.get("count")) {
            None => SLACK_READ_DEFAULT_COUNT,
            Some(value) => value
                .as_integer()
                .filter(|count| (1..=SLACK_READ_MAX_COUNT).contains(count))
                .ok_or_else(|| {
                    format!("`with.count` must be a whole number from 1 to {SLACK_READ_MAX_COUNT}")
                })?,
        };
        Ok(Self {
            run: start.run.to_string(),
            key: start.key.clone(),
            try_number: start.try_number,
            channel,
            count: count as usize,
            thread,
        })
    }
}

/// A post a `slack-post` try asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PostJob {
    run: RunId,
    key: NodeKey,
    try_number: u32,
    channel: Channel,
    /// The text as written by the templates; it is escaped when sent.
    text: String,
    thread: Option<Ts>,
    origin: Origin,
    /// The file that says this try's post may have been sent, in the attempt's directory.
    intent: Option<PathBuf>,
}

impl PostJob {
    fn read(start: &BuiltinStart<'_>) -> Result<Self, String> {
        let scope = template_scope(start);
        let channel = with_text(start, &scope, "channel")?
            .ok_or_else(|| "a slack-post node needs `with.channel`".to_string())?;
        let channel = Channel::parse(&channel)?;
        let text = with_text(start, &scope, "text")?
            .ok_or_else(|| "a slack-post node needs `with.text`".to_string())?;
        if text.trim().is_empty() {
            return Err("the post's text is empty".to_string());
        }
        let thread = with_text(start, &scope, "thread")?
            .filter(|thread| !thread.trim().is_empty())
            .map(|thread| parse_thread(&thread))
            .transpose()?;
        // Only a run a person started and is attending posts as attended: a heal, a lane, a
        // landing check or any other start without a person there posts as unattended.
        let person_started = start.facts.started_by == Some(StartedBy::Person);
        let origin = if start.facts.unattended || !person_started {
            Origin::UnattendedRun
        } else {
            Origin::AttendedRun
        };
        let intent = start
            .binding
            .map(|binding| intent_path(&binding.attempt_dir, start.key, start.try_number));
        Ok(Self {
            run: start.run.to_string(),
            key: start.key.clone(),
            try_number: start.try_number,
            channel,
            text,
            thread,
            origin,
            intent,
        })
    }

    /// Where the post goes, as the question names it.
    fn destination_label(&self) -> String {
        let label = self.channel.label();
        match self.thread {
            Some(_) => format!("a thread in {label}"),
            None => label,
        }
    }
}

/// `slack-post-<key>-<try>.intent` in `attempt_dir`.
fn intent_path(attempt_dir: &Path, key: &NodeKey, try_number: u32) -> PathBuf {
    let key: String = key
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    attempt_dir.join(format!("slack-post-{key}-{try_number}.intent"))
}

/// What the start gate and the starts read without the app: whether Slack can be asked now, and
/// the conversations seen so far.
struct Facts {
    ready: Result<Connection, String>,
    conversations: Vec<ConversationEntry>,
}

impl Facts {
    fn of(service: &Entity<SlackService>, cx: &App) -> Self {
        let service = service.read(cx);
        let ready = if !SlackService::is_enabled(cx) {
            Err(OFF_MESSAGE.to_string())
        } else {
            match service.state(cx) {
                SlackState::NotConnected => Err(NOT_CONNECTED_MESSAGE.to_string()),
                SlackState::Reconnect(_) => Err(RECONNECT_MESSAGE.to_string()),
                SlackState::Connected(connection) => Ok(connection),
            }
        };
        let conversations = service
            .cached_conversations()
            .map(|list| picker_entries(list, &service.user_names()))
            .unwrap_or_default();
        Self {
            ready,
            conversations,
        }
    }
}

/// What the runtime and the worker share.
struct Shared {
    facts: Facts,
    /// The tries that ended and are not polled yet.
    finishes: Vec<Finish>,
    /// The try in flight of each key.
    current: BTreeMap<(RunId, NodeKey), u32>,
    /// The live line of each key in flight.
    lines: BTreeMap<(RunId, NodeKey), String>,
    /// Post keys a crash or a quit interrupted: their next try asks first, whatever the run.
    interrupted: BTreeSet<(RunId, NodeKey)>,
    /// The worker is reading the conversation list for a start gate.
    listing: bool,
    /// The last read of the conversation list failed; no new one is asked for until the
    /// connection changes (a failed read repeated every round would hammer Slack).
    list_failed: bool,
}

impl Shared {
    /// Reports `finish` unless its try was stopped or replaced.
    fn finish(&mut self, finish: Finish) {
        let slot = (finish.run.clone(), finish.key.clone());
        if self.current.get(&slot) == Some(&finish.try_number) {
            self.current.remove(&slot);
            self.lines.remove(&slot);
            self.finishes.push(finish);
        }
    }

    fn stop(&mut self, tries: &[(String, NodeKey)]) {
        for (run, key) in tries {
            self.finishes
                .retain(|finish| !(finish.run == *run && finish.key == *key));
            let slot = (run.clone(), key.clone());
            self.current.remove(&slot);
            self.lines.remove(&slot);
        }
    }
}

enum Job {
    Read(ReadJob),
    Post(PostJob),
    /// Reads the conversation list, so a start gate can tell which conversation a `#name` or
    /// `@user` is.
    List,
}

/// What both built-ins hold.
struct Core {
    shared: Arc<Mutex<Shared>>,
    jobs: mpsc::UnboundedSender<Job>,
    /// The Slack directory, holding `allowed.toml`.
    dir: PathBuf,
    project_of: ProjectOf,
    /// The files to read again before every try, in a process with no window.
    host: Option<HostFiles>,
}

impl Core {
    fn shared(&self) -> MutexGuard<'_, Shared> {
        lock(&self.shared)
    }

    /// The connection Slack would be asked with now, or why it cannot be: in a process with no
    /// window by the files alone, read now (its loaded state may predate a connect or an enable
    /// in the window, and the worker's refresh brings it up to date before Slack is asked), else
    /// by the app's state.
    fn ready(&self, shared: &Shared) -> Result<Connection, String> {
        match &self.host {
            Some(host) => host.ready().map_err(|error| error.to_string()),
            None => shared.facts.ready.clone(),
        }
    }

    /// Records the try as in flight with `line` and hands `job` to the worker.
    fn launch(&self, slot: (RunId, NodeKey), try_number: u32, line: String, job: Job) -> bool {
        {
            let mut shared = self.shared();
            shared.current.insert(slot.clone(), try_number);
            shared.lines.insert(slot.clone(), line);
        }
        if self.jobs.unbounded_send(job).is_err() {
            let mut shared = self.shared();
            shared.current.remove(&slot);
            shared.lines.remove(&slot);
            return false;
        }
        true
    }

    /// Asks the worker to read the conversation list, unless it is already reading it.
    fn request_list(&self, shared: &mut Shared) {
        if shared.listing || shared.list_failed {
            return;
        }
        shared.listing = self.jobs.unbounded_send(Job::List).is_ok();
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The [`BuiltinNode`] of `use = "slack-read"`.
pub struct SlackReadNode(Arc<Core>);

/// The [`BuiltinNode`] of `use = "slack-post"`.
pub struct SlackPostNode(Arc<Core>);

/// The two built-ins over one service, and the status source of both.
pub struct SlackNodes {
    pub read: Arc<SlackReadNode>,
    pub post: Arc<SlackPostNode>,
    pub status: Rc<SlackNodeStatus>,
}

impl SlackNodes {
    /// The built-ins over `service`, with their worker on the main thread; `dir` holds
    /// `allowed.toml` and `project_of` names a run's project. `host`, in a process with no window,
    /// names the files read again before every try. Nothing is registered.
    pub fn new(
        service: &Entity<SlackService>,
        dir: PathBuf,
        project_of: ProjectOf,
        host: Option<HostFiles>,
        cx: &mut App,
    ) -> Self {
        let shared = Arc::new(Mutex::new(Shared {
            facts: Facts::of(service, cx),
            finishes: Vec::new(),
            current: BTreeMap::new(),
            lines: BTreeMap::new(),
            interrupted: BTreeSet::new(),
            listing: false,
            list_failed: false,
        }));
        let watched = Arc::downgrade(&shared);
        cx.observe(service, move |service, cx| {
            if let Some(shared) = watched.upgrade() {
                let facts = Facts::of(&service, cx);
                {
                    let mut shared = lock(&shared);
                    if shared.facts.ready != facts.ready {
                        shared.list_failed = false;
                    }
                    shared.facts = facts;
                }
                // The wait line follows the service's rate-limit wait.
                if !lock(&shared).lines.is_empty() {
                    NodeStatusSources::changed(cx);
                }
            }
        })
        .detach();
        let (jobs, mut receiver) = mpsc::unbounded::<Job>();
        let (posts, mut post_receiver) = mpsc::unbounded::<PostJob>();
        let weak = service.downgrade();
        let reads = shared.clone();
        let read_host = host.clone();
        cx.spawn(async move |cx| {
            while let Some(job) = receiver.next().await {
                match job {
                    Job::Read(job) => {
                        let (service, shared) = (weak.clone(), reads.clone());
                        let host = read_host.clone();
                        cx.spawn(async move |cx| {
                            let outcome = match service.upgrade() {
                                Some(service) => run_read(&service, &job, host.as_ref(), cx).await,
                                None => Err(NOT_CONNECTED_MESSAGE.to_string()),
                            };
                            let outcome = outcome.map_err(|detail| {
                                Failure::new(
                                    FailureReason::ServiceUnavailable,
                                    Some(job.key.clone()),
                                    detail,
                                )
                            });
                            report(&shared, &job.run, &job.key, job.try_number, outcome, cx);
                        })
                        .detach();
                    }
                    Job::Post(job) => {
                        posts.unbounded_send(job).ok();
                    }
                    Job::List => {
                        let (service, shared) = (weak.clone(), reads.clone());
                        let host = read_host.clone();
                        cx.spawn(async move |cx| {
                            if let Some(service) = service.upgrade() {
                                let mut failed = true;
                                if refresh(host.as_ref(), cx).is_ok() {
                                    let entries =
                                        cx.update(|cx| conversation_entries(service.clone(), cx));
                                    match entries.await {
                                        Ok(_) => failed = false,
                                        Err(error) => log::warn!(
                                            "slack: could not read the conversations for a start gate: {error}"
                                        ),
                                    }
                                }
                                lock(&shared).list_failed = failed;
                                // The list is cached by the service, which does not notify for
                                // it: the gate's facts are taken again here.
                                cx.update(|cx| lock(&shared).facts = Facts::of(&service, cx));
                            }
                            lock(&shared).listing = false;
                        })
                        .detach();
                    }
                }
            }
        })
        .detach();
        // Posts run one at a time, in the order their tries started.
        let weak = service.downgrade();
        let posted = shared.clone();
        let post_host = host.clone();
        cx.spawn(async move |cx| {
            while let Some(job) = post_receiver.next().await {
                let outcome = match weak.upgrade() {
                    Some(service) => run_post(&service, &job, post_host.as_ref(), cx).await,
                    None => Err(NOT_CONNECTED_MESSAGE.to_string()),
                };
                let outcome = outcome.map_err(|detail| {
                    Failure::new(FailureReason::PostNotSent, Some(job.key.clone()), detail)
                });
                report(&posted, &job.run, &job.key, job.try_number, outcome, cx);
            }
        })
        .detach();
        let core = Arc::new(Core {
            shared: shared.clone(),
            jobs,
            dir,
            project_of,
            host,
        });
        Self {
            read: Arc::new(SlackReadNode(core.clone())),
            post: Arc::new(SlackPostNode(core)),
            status: Rc::new(SlackNodeStatus {
                shared,
                service: service.downgrade(),
            }),
        }
    }

    /// Registers both built-ins and their status source.
    pub fn register(self, cx: &mut App) {
        BuiltinNodes::register(SLACK_READ_PROGRAM, self.read, cx);
        BuiltinNodes::register(SLACK_POST_PROGRAM, self.post, cx);
        NodeStatusSources::register(SLACK_READ_PROGRAM, self.status.clone(), cx);
        NodeStatusSources::register(SLACK_POST_PROGRAM, self.status, cx);
    }
}

/// Registers `slack-read` and `slack-post` over `service`, with the installed Slack directory and
/// the project of each run's task. A process with no window passes `settings_file`, the user
/// settings file read again (with `connection.toml`) before every try.
pub fn register(service: &Entity<SlackService>, settings_file: Option<PathBuf>, cx: &mut App) {
    let dir = connection::installed_dir(cx);
    let project_of = task_project(cx);
    let host = settings_file.map(|settings_file| HostFiles {
        dir: dir.clone(),
        settings_file,
    });
    SlackNodes::new(service, dir, project_of, host, cx).register(cx);
}

fn report(
    shared: &Mutex<Shared>,
    run: &str,
    key: &NodeKey,
    try_number: u32,
    outcome: Result<Value, Failure>,
    cx: &mut AsyncApp,
) {
    let finish = Finish {
        outcome,
        ..Finish::ok(run, key.clone(), try_number, Value::Null)
    };
    lock(shared).finish(finish);
    cx.update(NodeStatusSources::changed);
}

impl BuiltinNode for SlackReadNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let failure =
            |reason, detail: String| Failure::new(reason, Some(start.key.clone()), detail);
        let job = ReadJob::read(&start)
            .map_err(|detail| failure(FailureReason::ProgramResultInvalid, detail))?;
        let line = {
            let shared = self.0.shared();
            if let Err(message) = self.0.ready(&shared) {
                return Err(failure(FailureReason::ServiceUnavailable, message));
            }
            format!("reading {}", job.channel.label())
        };
        let slot = (job.run.clone(), job.key.clone());
        if !self.0.launch(slot, job.try_number, line, Job::Read(job)) {
            return Err(failure(
                FailureReason::ServiceUnavailable,
                "the Slack worker is not running".to_string(),
            ));
        }
        Ok(())
    }

    fn poll(&self) -> Vec<Finish> {
        std::mem::take(&mut self.0.shared().finishes)
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.0.shared().stop(tries);
    }
}

/// What the start gate of a post says.
enum Ask {
    /// The post cannot be read, or Slack cannot be asked: nothing is asked, the start fails it.
    Nothing,
    /// A person must approve this exact text first.
    Question(String),
    /// A person must approve this exact text first because an earlier try was interrupted and
    /// may already have posted it.
    Retry(String),
    /// The post would ask, but the run's project has unattended approvals on and nobody can
    /// answer: no gate opens and the start fails with this detail.
    Refuse(String),
    /// It may go out at once.
    Send,
}

/// Whether a person attends the run `start` belongs to.
fn attended(start: &BuiltinStart<'_>) -> bool {
    PostJob::read(start).is_ok_and(|job| job.origin == Origin::AttendedRun)
}

impl SlackPostNode {
    /// What the start gate says. A post that would ask for any reason (a conversation not on the
    /// allowed list, or a try after an interruption) is refused instead when the run's project
    /// has unattended approvals on, unless a person is attending the run.
    fn ask(&self, start: &BuiltinStart<'_>) -> Ask {
        match self.ask_person(start) {
            Ask::Question(_) if start.unattended_approvals && !attended(start) => {
                let conversation = PostJob::read(start)
                    .map(|job| job.channel.label())
                    .unwrap_or_default();
                Ask::Refuse(format!(
                    "unattended approvals is on for this project and nobody can approve a post to {conversation}, which is not on the project's allowed list: allow it in the project's Slack settings, or turn unattended approvals off"
                ))
            }
            Ask::Retry(_) if start.unattended_approvals && !attended(start) => {
                let conversation = PostJob::read(start)
                    .map(|job| job.channel.label())
                    .unwrap_or_default();
                Ask::Refuse(format!(
                    "unattended approvals is on for this project and nobody can confirm that a previous try did not already post to {conversation}: check the conversation, then post by hand or turn unattended approvals off"
                ))
            }
            other => other,
        }
    }

    fn ask_person(&self, start: &BuiltinStart<'_>) -> Ask {
        let Ok(job) = PostJob::read(start) else {
            return Ask::Nothing;
        };
        let mut shared = self.0.shared();
        let Ok(connection) = self.0.ready(&shared) else {
            return Ask::Nothing;
        };
        let destination = job.destination_label();
        let question = PostSummary {
            destination: &destination,
            workspace: &connection.workspace,
            user: &connection.user,
            text: &job.text,
        }
        .text();
        let warning = previous_try_warning(&job.channel.label());
        // The record keeps the warning once its gate is open: a quit while it waits leaves no
        // interrupted key for the next start to recover, and the gate must still need a person.
        let warned = start
            .state
            .open_gates
            .get(start.key)
            .is_some_and(|open| open.starts_with(&warning));
        if warned
            || shared
                .interrupted
                .contains(&(job.run.clone(), job.key.clone()))
        {
            return Ask::Retry(format!("{warning}\n\n{question}"));
        }
        if job.origin == Origin::AttendedRun {
            return Ask::Send;
        }
        let allowed = (self.0.project_of)(start.binding)
            .map(|project| allowed_list::load_in(&self.0.dir, &project))
            .unwrap_or_else(AllowedList::default);
        let entries = &shared.facts.conversations;
        let known = job.channel.known(entries);
        if known.is_none() && entries.is_empty() && !allowed.is_empty() {
            // A process that has not read the conversation list yet (an engine host, or a window
            // whose pickers were never opened) cannot tell whether `#name` is allowed: the list is
            // read, and a later check of the gate sees it.
            self.0.request_list(&mut shared);
        }
        let send = known.is_some_and(|conversation| {
            let destination = Destination {
                conversation,
                thread: job.thread.clone(),
            };
            decide(job.origin, &destination, &allowed) == Decision::Send
        });
        if send {
            Ask::Send
        } else {
            Ask::Question(question)
        }
    }
}

impl BuiltinNode for SlackPostNode {
    fn start_gate(&self, start: &BuiltinStart<'_>) -> Option<String> {
        match self.ask(start) {
            Ask::Question(question) | Ask::Retry(question) => Some(question),
            Ask::Nothing | Ask::Refuse(_) | Ask::Send => None,
        }
    }

    /// A gate that asked about a conversation since allowed for the run's project no longer
    /// needs a person. One that asked after an interruption always does. A gate left open when
    /// unattended approvals turned on is lifted too, so the key fails at its start instead of
    /// waiting for a person nobody can ask.
    fn start_gate_lifted(&self, start: &BuiltinStart<'_>) -> bool {
        matches!(self.ask(start), Ask::Send | Ask::Refuse(_))
    }

    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let failure = |detail: String| {
            Failure::new(FailureReason::PostNotSent, Some(start.key.clone()), detail)
        };
        if start.unattended_approvals
            && let Ask::Refuse(detail) = self.ask(&start)
        {
            return Err(failure(detail));
        }
        let job = PostJob::read(&start).map_err(failure)?;
        let slot = (job.run.clone(), job.key.clone());
        let line = {
            let mut shared = self.0.shared();
            if let Err(message) = self.0.ready(&shared) {
                return Err(failure(message));
            }
            shared.interrupted.remove(&slot);
            format!("posting to {}", job.channel.label())
        };
        if !self.0.launch(slot, job.try_number, line, Job::Post(job)) {
            return Err(failure("the Slack worker is not running".to_string()));
        }
        Ok(())
    }

    fn poll(&self) -> Vec<Finish> {
        std::mem::take(&mut self.0.shared().finishes)
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.0.shared().stop(tries);
    }

    fn recover(&self, run: &str, keys: &[NodeKey]) {
        let mut shared = self.0.shared();
        for key in keys {
            shared.interrupted.insert((run.to_string(), key.clone()));
        }
    }
}

/// The conversation `channel` names: an id as it is (with its name when the list was read), a
/// name looked up in the conversation list.
async fn resolve(
    service: &Entity<SlackService>,
    channel: &Channel,
    cx: &mut AsyncApp,
) -> Result<Conversation, String> {
    let cached = |id: &ConversationId, cx: &mut AsyncApp| {
        service.read_with(cx, |service, _| {
            service
                .cached_conversations()
                .and_then(|list| list.iter().find(|conversation| conversation.id == *id))
                .cloned()
        })
    };
    let id = match channel {
        Channel::Id(id) => id.clone(),
        Channel::Named(name) => {
            let entries = cx
                .update(|cx| conversation_entries(service.clone(), cx))
                .await
                .map_err(|error| error.to_string())?;
            channel
                .known(&entries)
                .ok_or_else(|| format!("Slack has no conversation {name} this token can see"))?
        }
    };
    Ok(cached(&id, cx).unwrap_or_else(|| Conversation {
        kind: if id.as_str().starts_with('D') {
            ConversationKind::Dm
        } else {
            ConversationKind::Channel
        },
        id,
        name: String::new(),
        user: None,
    }))
}

/// Reads up to `job.count` messages, oldest first, and whether older ones exist.
async fn read_messages(
    service: &Entity<SlackService>,
    channel: &ConversationId,
    job: &ReadJob,
    cx: &mut AsyncApp,
) -> Result<(Vec<Message>, bool), SlackError> {
    // One five-minute budget for the whole step, from its start on the injected clock: Slack
    // may answer a page of 15 messages and one request a minute.
    let since = service.read_with(cx, |service, _| service.now());
    if let Some(thread) = &job.thread {
        let mut all: Vec<Message> = Vec::new();
        let mut cursor: Option<Cursor> = None;
        let mut more = false;
        for _ in 0..MAX_REPLY_PAGES {
            let read = Read::Replies {
                channel: channel.clone(),
                thread_ts: thread.clone(),
                cursor: cursor.take(),
            };
            let answer = service
                .update(cx, |service, cx| service.call_since(read, Some(since), cx))
                .await?;
            let Answer::Messages(page) = answer else {
                unreachable!("conversations.replies answers messages");
            };
            all.extend(page.items);
            more = page.next.is_some();
            match page.next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let older = more || all.len() > job.count;
        let keep = all.len().saturating_sub(job.count);
        return Ok((all.split_off(keep), older));
    }
    let mut newest_first: Vec<Message> = Vec::new();
    let mut latest: Option<Ts> = None;
    let older = loop {
        let wanted = job.count - newest_first.len();
        let page = service
            .update(cx, |service, cx| {
                service.history_since(
                    channel.clone(),
                    latest.clone(),
                    wanted.min(READ_PAGE),
                    Some(since),
                    cx,
                )
            })
            .await?;
        let got = page.items.len();
        newest_first.extend(page.items.into_iter().take(wanted));
        if newest_first.len() >= job.count {
            break page.next.is_some() || got > wanted;
        }
        if page.next.is_none() || got == 0 {
            break false;
        }
        latest = newest_first.last().map(|message| message.ts.clone());
    };
    newest_first.reverse();
    Ok((newest_first, older))
}

/// Looks up the authors of `messages` not seen yet.
async fn resolve_authors(service: &Entity<SlackService>, messages: &[Message], cx: &mut AsyncApp) {
    let known = service.read_with(cx, |service, _| service.user_names());
    let mut unknown = Vec::new();
    for user in messages.iter().filter_map(|message| message.user.clone()) {
        if known.get(&user.0).is_none() && !unknown.contains(&user) {
            unknown.push(user);
        }
    }
    unknown.truncate(MAX_AUTHOR_LOOKUPS);
    for user in unknown {
        // A name that cannot be read leaves the id as the author.
        service
            .update(cx, |service, cx| service.user(user, cx))
            .await
            .ok();
    }
}

fn author(message: &Message, users: &UserNames) -> String {
    match &message.user {
        Some(user) => users.get(&user.0).unwrap_or(&user.0).to_string(),
        None => "bot".to_string(),
    }
}

/// The fixed output of a read.
async fn run_read(
    service: &Entity<SlackService>,
    job: &ReadJob,
    host: Option<&HostFiles>,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    refresh(host, cx)?;
    let conversation = resolve(service, &job.channel, cx).await?;
    let (messages, older) = read_messages(service, &conversation.id, job, cx)
        .await
        .map_err(|error| error.to_string())?;
    resolve_authors(service, &messages, cx).await;
    let (users, zone, connection) = service.read_with(cx, |service, cx| {
        (
            service.user_names(),
            service.zone(),
            connection::current(cx),
        )
    });
    let (workspace, url) = connection
        .map(|connection| (connection.workspace, connection.workspace_url))
        .unwrap_or_default();
    let rows: Vec<Value> = messages
        .iter()
        .map(|message| {
            json!({
                "ts": message.ts.as_str(),
                "time": render::format_time(&message.ts, &*zone),
                "author": author(message, &users),
                "author_id": message.user.as_ref().map(|user| user.0.clone()),
                "text": render::text(&message.text, &users),
                "thread_ts": message.thread_ts.as_ref().map(Ts::as_str),
                "link": render::message_link(&url, &conversation.id, &message.ts, message.thread_ts.as_ref()),
            })
        })
        .collect();
    let quoted = quote::render(&conversation, &messages, &workspace, &users, &*zone);
    Ok(json!({
        "messages": Value::Array(rows),
        "quoted": quoted,
        "count": messages.len(),
        "has_older": if older { "yes" } else { "no" },
    }))
}

/// Posts once and answers the fixed output of a post.
async fn run_post(
    service: &Entity<SlackService>,
    job: &PostJob,
    host: Option<&HostFiles>,
    cx: &mut AsyncApp,
) -> Result<Value, String> {
    refresh(host, cx)?;
    if let Some(intent) = &job.intent {
        if intent.exists() {
            // This try started before, in a process that ended before it recorded the start.
            return Err(previous_try_warning(&job.channel.label()));
        }
        let written = intent
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(intent, job.text.as_bytes()));
        if let Err(error) = written {
            return Err(format!(
                "nothing was sent: could not record the post at {}: {error}",
                intent.display()
            ));
        }
    }
    let conversation = resolve(service, &job.channel, cx).await?;
    let destination = Destination {
        conversation: conversation.id,
        thread: job.thread.clone(),
    };
    let text = render::escape_for_post(&job.text);
    let origin = job.origin;
    // Resolving a name may have waited; the files are read again right before the post.
    if let Err(message) = refresh(host, cx) {
        if let Some(intent) = &job.intent {
            std::fs::remove_file(intent).ok();
        }
        return Err(message);
    }
    // The post may wait behind earlier posts or a rate limit: the files are read again before
    // every send, also the one that repeats a limited post.
    let post_check = host.map(HostFiles::post_check);
    let posted = service
        .update(cx, |service, cx| {
            service.post_checked(destination, text, origin, post_check, cx)
        })
        .await
        .map_err(|error| {
            if matches!(error, SlackError::Off | SlackError::NotConnected)
                && let Some(intent) = &job.intent
            {
                // Nothing was sent.
                std::fs::remove_file(intent).ok();
            }
            error.to_string()
        })?;
    let url = cx
        .update(|cx| connection::current(cx))
        .map(|connection| connection.workspace_url)
        .unwrap_or_default();
    Ok(json!({
        "link": render::message_link(&url, &posted.channel, &posted.ts, job.thread.as_ref()),
        "channel": posted.channel.as_str(),
        "ts": posted.ts.as_str(),
    }))
}

/// The run view's line for a running Slack node: what it reads or posts, or the rate-limit wait.
pub struct SlackNodeStatus {
    shared: Arc<Mutex<Shared>>,
    service: WeakEntity<SlackService>,
}

impl NodeStatusSource for SlackNodeStatus {
    fn status(&self, run_id: &str, key: &NodeKey, cx: &App) -> Option<NodeStatus> {
        let line = lock(&self.shared)
            .lines
            .get(&(run_id.to_string(), key.clone()))
            .cloned()?;
        let wait = self
            .service
            .upgrade()
            .and_then(|service| service.read(cx).wait_left())
            .filter(|left| !left.is_zero());
        let line = match wait {
            Some(left) => format!("Slack asked to wait {} s", left.as_secs_f64().ceil() as u64),
            None => line,
        };
        Some(NodeStatus { line, detail: None })
    }
}
