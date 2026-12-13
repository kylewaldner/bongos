//! [`ClaudeSession`]: diagram suggestions from one long-lived Claude Code process.
//!
//! Turns are serial: one is in flight and at most one waits per view (a newer request from the
//! same view replaces the waiting one, whose task fails). A request whose task is dropped before
//! its turn is sent is never sent; one dropped while its turn is in flight runs to its `result`
//! event (stream-json has no reliable way to stop a turn), and its reply is discarded but counted
//! toward the call cap and the spend. The process is started when a diagram tab opens (or on the
//! first request, when none is open or the first start failed), replaced when idle after
//! `turns_per_process` turns (the conversation, and so each turn's cost, grows), kept while any
//! diagram tab is open, shut down ten minutes after the last one closes (or after ten minutes
//! without a request when none was ever open), and killed when the session is dropped or bongos
//! quits. A process that dies (or answers nothing within [`TURN_TIMEOUT`]) fails its turn; the
//! next request starts another after a backoff of 1, 4 and 16 seconds, and after three failed
//! restarts in a row the session stops and says so in the status.
//!
//! The CLI's `total_cost_usd` is the running total of the process (the CLI documents it as
//! "cumulative across turns in streaming-input sessions"), so a turn costs the difference from
//! the previous turn's total, and the total starts again at zero with each new process.
//!
//! Without the `claude` program or its login nothing is started: the status gets one note and
//! every request fails at once. Every turn sent is appended to the request log first, so a reader
//! can check what left the machine.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use anyhow::{Result, anyhow};
use bongos_chat::model::Agent;
use bongos_chat::{ChatHealth, ChatsSettings, HealthState, find_program};
use bongos_diagram::DiagramSuggestionSettings;
use bongos_diagram::suggest::{Suggester, update_suggest_status};
use bongos_suggest_model::accept::CallBudget;
use bongos_suggest_model::prompt::{SYSTEM_PROMPT, parse_reply};
use bongos_suggest_model::types::{SuggestReply, SuggestRequest};
use futures::channel::{mpsc, oneshot};
use futures::future::LocalBoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AsyncApp, BackgroundExecutor, Subscription, Task};
use serde_json::json;
use settings::Settings as _;

use crate::process::{
    ClaudeProcess, LaunchSpec, ProcessHost, SmolProcessHost, TurnResult, claude_args,
    parse_result_line, turn_id, user_turn_line,
};

/// How long the process may sit idle with no diagram open before it is shut down.
pub const IDLE_SHUTDOWN: Duration = Duration::from_secs(10 * 60);
/// The waits before the first, second and third restart after a failure; after the third
/// restart fails too the session stops.
pub const BACKOFF: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(4),
    Duration::from_secs(16),
];
/// How long a turn may go without its `result` before the process is taken as dead.
pub const TURN_TIMEOUT: Duration = Duration::from_secs(120);
/// The request log's file name, in the bongos log directory.
pub const REQUEST_LOG_FILE: &str = "suggest-requests.log";
/// The turns the request log keeps.
pub const REQUEST_LOG_TURNS: usize = 200;

/// Sleeps; faked in tests.
pub trait SessionTimer: 'static {
    /// A future that ends after `duration`.
    fn sleep(&self, duration: Duration) -> LocalBoxFuture<'static, ()>;
}

/// The real timer, on the app's executor.
pub struct ExecutorTimer(pub BackgroundExecutor);

impl SessionTimer for ExecutorTimer {
    fn sleep(&self, duration: Duration) -> LocalBoxFuture<'static, ()> {
        self.0.timer(duration).boxed_local()
    }
}

/// The program to start and the environment it was found in.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaudeProgram {
    /// The resolved program.
    pub program: PathBuf,
    /// Variables to add when starting it.
    pub env: BTreeMap<String, String>,
}

/// Decides, per request, whether Claude can be used: the program to start, or the note that says
/// why not.
pub type Gate = Rc<dyn Fn(&App) -> std::result::Result<ClaudeProgram, String>>;

/// Whether suggestions can use Claude, from the program `find_program` found for `command` and
/// the Claude health `ChatHealth` holds (`None` before it is set up). A program that is missing,
/// or a CLI that says nobody is logged in, gives the note to show.
pub fn gate_from(
    program: Option<PathBuf>,
    state: Option<&HealthState>,
    command: &str,
) -> std::result::Result<PathBuf, String> {
    let not_found = || {
        format!("Diagram suggestions need Claude Code: `{command}` was not found (agents.claude)")
    };
    match state {
        Some(HealthState::NotFound) => Err(not_found()),
        Some(HealthState::LoggedOut) => Err(format!(
            "Diagram suggestions need a Claude Code login: run `{command}` and log in"
        )),
        _ => program.ok_or_else(not_found),
    }
}

/// The real gate: `agents.claude` resolved by `find_program` on the terminal environment, and the
/// login state from `ChatHealth`.
pub fn claude_gate(cx: &App) -> std::result::Result<ClaudeProgram, String> {
    let command = ChatsSettings::get_global(cx).claude.command.clone();
    let health = ChatHealth::global(cx);
    let env = health
        .as_ref()
        .map(|health| health.read(cx).env().clone())
        .unwrap_or_default();
    let state = health
        .as_ref()
        .map(|health| health.read(cx).health(Agent::Claude).state.clone());
    let program = gate_from(find_program(&command, &env), state.as_ref(), &command)?;
    Ok(ClaudeProgram { program, env })
}

/// What a session is set up with.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionConfig {
    /// The model when a request names none.
    pub model: String,
    /// Turns after which the process is replaced, once idle.
    pub turns_per_process: u32,
    /// The most calls for the life of the session.
    pub call_cap: u32,
    /// How long the process may be idle before it is shut down.
    pub idle_shutdown: Duration,
    /// Where every sent turn is logged; `None` logs nothing.
    pub request_log: Option<PathBuf>,
    /// The process's working directory.
    pub cwd: Option<PathBuf>,
}

impl SessionConfig {
    /// The configuration from the `diagram.suggestions` settings, logging to the bongos log
    /// directory and running there.
    pub fn from_settings(settings: &DiagramSuggestionSettings) -> Self {
        Self {
            model: settings.model.clone(),
            turns_per_process: settings.turns_per_process.max(1),
            call_cap: settings.call_cap,
            idle_shutdown: IDLE_SHUTDOWN,
            request_log: Some(paths::logs_dir().join(REQUEST_LOG_FILE)),
            cwd: Some(paths::logs_dir().clone()),
        }
    }
}

/// A request waiting for its turn.
struct Job {
    view: Option<u64>,
    prompt: String,
    model: String,
    reply: oneshot::Sender<Result<SuggestReply>>,
}

/// What the session and its driver share. Never borrowed across an `await`.
struct Shared {
    config: SessionConfig,
    queue: Vec<Job>,
    budget: CallBudget,
    launch: Option<ClaudeProgram>,
    refusal: Option<String>,
    stopped: Option<String>,
    status_notes: u32,
    discarded: u32,
    next_turn: u64,
    /// Diagram tabs open now.
    open_diagrams: u32,
    /// A process should be started while idle, before any request.
    warm: bool,
}

impl Shared {
    /// The oldest waiting request whose caller still wants it; requests dropped while waiting
    /// are let go unsent and uncounted.
    fn next_job(&mut self) -> Option<Job> {
        while !self.queue.is_empty() {
            let job = self.queue.remove(0);
            if !job.reply.is_canceled() {
                return Some(job);
            }
        }
        None
    }
}

/// Diagram suggestions from one long-lived Claude Code process; see the module docs.
pub struct ClaudeSession {
    shared: Rc<RefCell<Shared>>,
    wake: mpsc::UnboundedSender<()>,
    gate: Gate,
    driver: Rc<RefCell<Option<Task<()>>>>,
    _quit: Subscription,
}

impl ClaudeSession {
    /// A session over the real `claude` program, configured from `settings`.
    pub fn claude(settings: &DiagramSuggestionSettings, cx: &mut App) -> Self {
        let timer = Rc::new(ExecutorTimer(cx.background_executor().clone()));
        Self::new(
            SessionConfig::from_settings(settings),
            Rc::new(SmolProcessHost),
            timer,
            Rc::new(claude_gate),
            cx,
        )
    }

    /// A session starting processes through `host`. Nothing is started until a diagram opens or
    /// the first request comes.
    pub fn new(
        config: SessionConfig,
        host: Rc<dyn ProcessHost>,
        timer: Rc<dyn SessionTimer>,
        gate: Gate,
        cx: &mut App,
    ) -> Self {
        let shared = Rc::new(RefCell::new(Shared {
            budget: CallBudget::new(config.call_cap),
            config,
            queue: Vec::new(),
            launch: None,
            refusal: None,
            stopped: None,
            status_notes: 0,
            discarded: 0,
            next_turn: 1,
            open_diagrams: 0,
            warm: false,
        }));
        let (wake, woken) = mpsc::unbounded();
        let task = cx.spawn({
            let shared = shared.clone();
            async move |cx| drive(shared, woken, host, timer, cx.clone()).await
        });
        let driver = Rc::new(RefCell::new(Some(task)));
        // Dropping the driver drops the process, which kills it.
        let _quit = cx.on_app_quit({
            let driver = driver.clone();
            move |_| {
                let task = driver.borrow_mut().take();
                drop(task);
                async {}
            }
        });
        Self {
            shared,
            wake,
            gate,
            driver,
            _quit,
        }
    }

    /// The calls made and the money spent so far.
    pub fn budget(&self) -> CallBudget {
        self.shared.borrow().budget.clone()
    }

    /// Replies that arrived for requests already dropped.
    pub fn discarded(&self) -> u32 {
        self.shared.borrow().discarded
    }

    /// How many times the session put a note in the status.
    pub fn status_notes(&self) -> u32 {
        self.shared.borrow().status_notes
    }

    /// Diagram tabs open now.
    pub fn open_diagrams(&self) -> u32 {
        self.shared.borrow().open_diagrams
    }

    /// Asks the gate whether Claude can be used, keeping the program to start and putting one
    /// note in the status when it cannot.
    fn check_gate(&self, cx: &mut App) -> Result<()> {
        let gate = (self.gate)(cx);
        let mut shared = self.shared.borrow_mut();
        match gate {
            Err(note) => {
                if shared.refusal.as_ref() != Some(&note) {
                    log::info!("diagram suggestions: {note}");
                    shared.refusal = Some(note.clone());
                    shared.status_notes += 1;
                    let status_note = note.clone();
                    update_suggest_status(cx, move |status| {
                        status.login_missing = true;
                        status.note = Some(status_note);
                    });
                }
                Err(anyhow!(note))
            }
            Ok(program) => {
                if shared.refusal.take().is_some() {
                    let stopped = shared.stopped.clone();
                    update_suggest_status(cx, move |status| {
                        status.login_missing = false;
                        status.note = stopped;
                    });
                }
                shared.launch = Some(program);
                Ok(())
            }
        }
    }

    /// Queues `req`, or says at once why it cannot be served.
    fn admit(
        &self,
        req: SuggestRequest,
        cx: &mut App,
    ) -> Result<oneshot::Receiver<Result<SuggestReply>>> {
        self.check_gate(cx)?;
        let mut shared = self.shared.borrow_mut();
        if let Some(note) = &shared.stopped {
            return Err(anyhow!(note.clone()));
        }
        if shared.budget.cap_reached() {
            return Err(anyhow!(
                "diagram suggestions reached their call cap of {} (diagram.suggestions.call_cap)",
                shared.budget.cap()
            ));
        }
        let (reply, receiver) = oneshot::channel();
        let model = req.model.unwrap_or_else(|| shared.config.model.clone());
        // The waiting request of the same view is dropped, which fails its task.
        shared.queue.retain(|job| job.view != req.view);
        shared.queue.push(Job {
            view: req.view,
            prompt: req.prompt,
            model,
            reply,
        });
        drop(shared);
        self.wake.unbounded_send(()).ok();
        Ok(receiver)
    }
}

impl Drop for ClaudeSession {
    fn drop(&mut self) {
        // Drops the process, which kills it.
        self.driver.borrow_mut().take();
    }
}

impl Suggester for ClaudeSession {
    fn suggest(&self, req: SuggestRequest, cx: &mut App) -> Task<Result<SuggestReply>> {
        match self.admit(req, cx) {
            Err(error) => Task::ready(Err(error)),
            Ok(receiver) => cx.foreground_executor().spawn(async move {
                receiver.await.unwrap_or_else(|_| {
                    Err(anyhow!(
                        "the suggestion request was replaced by a newer one or the session ended"
                    ))
                })
            }),
        }
    }

    fn diagram_opened(&self, cx: &mut App) {
        let usable = self.check_gate(cx).is_ok();
        let mut shared = self.shared.borrow_mut();
        shared.open_diagrams += 1;
        if usable && shared.stopped.is_none() && !shared.budget.cap_reached() {
            shared.warm = true;
        }
        drop(shared);
        self.wake.unbounded_send(()).ok();
    }

    fn diagram_closed(&self) {
        let mut shared = self.shared.borrow_mut();
        shared.open_diagrams = shared.open_diagrams.saturating_sub(1);
        if shared.open_diagrams == 0 {
            shared.warm = false;
        }
        drop(shared);
        self.wake.unbounded_send(()).ok();
    }
}

/// The process in use.
struct Live {
    io: Box<dyn ClaudeProcess>,
    model: String,
    turns: u32,
    /// The last `total_cost_usd` the process reported.
    last_total: f64,
}

enum Idle {
    Woken,
    Closed,
    TimedOut,
    Died,
}

/// Runs the turns, one at a time, until the session is dropped.
async fn drive(
    shared: Rc<RefCell<Shared>>,
    mut woken: mpsc::UnboundedReceiver<()>,
    host: Rc<dyn ProcessHost>,
    timer: Rc<dyn SessionTimer>,
    cx: AsyncApp,
) {
    let mut live: Option<Live> = None;
    let mut failures: usize = 0;
    loop {
        let next = shared.borrow_mut().next_job();
        let Some(job) = next else {
            publish(&shared, false, &cx);
            let (turns_per_process, idle_shutdown, open_diagrams) = {
                let shared = shared.borrow();
                (
                    shared.config.turns_per_process,
                    shared.config.idle_shutdown,
                    shared.open_diagrams,
                )
            };
            if live
                .as_ref()
                .is_some_and(|live| live.turns >= turns_per_process)
            {
                // Replaced while idle with a fresh conversation, at once while a diagram is open.
                live = None;
                if open_diagrams > 0 {
                    shared.borrow_mut().warm = true;
                }
            }
            let warm = std::mem::take(&mut shared.borrow_mut().warm);
            if live.is_none() && warm && failures == 0 && refusal(&shared).is_none() {
                // A diagram opened: the process starts now so the first turn does not wait.
                let model = shared.borrow().config.model.clone();
                match start(&shared, host.as_ref(), &model) {
                    Ok(io) => {
                        live = Some(Live {
                            io,
                            model,
                            turns: 0,
                            last_total: 0.0,
                        });
                    }
                    Err(error) => {
                        log::warn!("diagram suggestions: {error:#}");
                        failures += 1;
                        stop_if_exhausted(&shared, failures, &cx);
                    }
                }
                continue;
            }
            let idle = match live.as_mut() {
                None => match woken.next().await {
                    Some(()) => Idle::Woken,
                    None => Idle::Closed,
                },
                // The idle shutdown counts from the last diagram closing.
                Some(process) if open_diagrams > 0 => {
                    wait_idle(
                        process,
                        &mut woken,
                        futures::future::pending().boxed_local(),
                    )
                    .await
                }
                Some(process) => wait_idle(process, &mut woken, timer.sleep(idle_shutdown)).await,
            };
            match idle {
                Idle::Woken => {}
                Idle::Closed => return,
                Idle::TimedOut => live = None,
                Idle::Died => {
                    live = None;
                    failures += 1;
                    stop_if_exhausted(&shared, failures, &cx);
                }
            }
            continue;
        };

        if let Some(error) = refusal(&shared) {
            job.reply.send(Err(error)).ok();
            continue;
        }
        if live.as_ref().is_some_and(|live| live.model != job.model) {
            live = None;
        }
        if live.is_none() {
            if failures > 0 {
                publish(&shared, true, &cx);
                timer.sleep(BACKOFF[failures - 1]).await;
                if job.reply.is_canceled() {
                    continue;
                }
            }
            match start(&shared, host.as_ref(), &job.model) {
                Ok(io) => {
                    live = Some(Live {
                        io,
                        model: job.model.clone(),
                        turns: 0,
                        last_total: 0.0,
                    });
                }
                Err(error) => {
                    log::warn!("diagram suggestions: {error:#}");
                    failures += 1;
                    stop_if_exhausted(&shared, failures, &cx);
                    job.reply.send(Err(error)).ok();
                    continue;
                }
            }
        }
        let Some(process) = live.as_mut() else {
            continue;
        };

        let (id, log_path) = {
            let mut shared = shared.borrow_mut();
            let id = turn_id(shared.next_turn);
            shared.next_turn += 1;
            (id, shared.config.request_log.clone())
        };
        if let Some(path) = log_path {
            let entry = json!({ "turn": id, "model": job.model, "prompt": job.prompt }).to_string();
            let written = cx
                .background_executor()
                .spawn(async move { append_request_log(&path, &entry, REQUEST_LOG_TURNS) })
                .await;
            if let Err(error) = written {
                log::warn!("diagram suggestions: could not write the request log: {error}");
            }
        }
        publish(&shared, true, &cx);
        if let Err(error) = process.io.send_line(user_turn_line(&id, &job.prompt)).await {
            live = None;
            failures += 1;
            stop_if_exhausted(&shared, failures, &cx);
            job.reply
                .send(Err(error.context("could not write to the Claude process")))
                .ok();
            continue;
        }

        match read_result(process, &id, timer.sleep(TURN_TIMEOUT)).await {
            None => {
                live = None;
                failures += 1;
                // The turn may have been billed; it counts toward the cap with no known cost.
                shared.borrow_mut().budget.record_call(0.0);
                stop_if_exhausted(&shared, failures, &cx);
                job.reply
                    .send(Err(anyhow!("the Claude process ended before answering")))
                    .ok();
            }
            Some(result) => {
                failures = 0;
                process.turns += 1;
                let cost = turn_cost(&mut process.last_total, result.total_cost_usd);
                let reply = match (result.is_error, result.text) {
                    (true, text) => Err(anyhow!(
                        "Claude reported an error: {}",
                        text.unwrap_or_default()
                    )),
                    (false, text) => parse_reply(&text.unwrap_or_default()),
                };
                let mut shared = shared.borrow_mut();
                shared.budget.record_call(cost);
                if job.reply.is_canceled() {
                    shared.discarded += 1;
                } else {
                    job.reply.send(reply).ok();
                }
            }
        }
    }
}

/// Why a request cannot be served now: the session stopped, or the cap is reached.
fn refusal(shared: &Rc<RefCell<Shared>>) -> Option<anyhow::Error> {
    let shared = shared.borrow();
    if let Some(note) = &shared.stopped {
        return Some(anyhow!(note.clone()));
    }
    shared.budget.cap_reached().then(|| {
        anyhow!(
            "diagram suggestions reached their call cap of {}",
            shared.budget.cap()
        )
    })
}

/// Starts a process for `model`.
fn start(
    shared: &Rc<RefCell<Shared>>,
    host: &dyn ProcessHost,
    model: &str,
) -> Result<Box<dyn ClaudeProcess>> {
    let (program, cwd) = {
        let shared = shared.borrow();
        (shared.launch.clone(), shared.config.cwd.clone())
    };
    let program = program.ok_or_else(|| anyhow!("no Claude program to start"))?;
    if let Some(cwd) = &cwd {
        std::fs::create_dir_all(cwd).ok();
    }
    host.spawn(&LaunchSpec {
        program: program.program,
        args: claude_args(model, SYSTEM_PROMPT),
        env: program.env,
        cwd,
    })
}

/// The cost of a turn from the process's running total, which moves `last_total` on. A total
/// lower than the last one (a reset or a zeroed error result) costs nothing.
fn turn_cost(last_total: &mut f64, total_cost_usd: Option<f64>) -> f64 {
    let Some(total) = total_cost_usd.filter(|total| total.is_finite()) else {
        return 0.0;
    };
    let cost = (total - *last_total).max(0.0);
    *last_total = last_total.max(total);
    cost
}

/// Waits while idle for a request, the idle timeout, or the process's end. Stray output is
/// skipped.
async fn wait_idle(
    process: &mut Live,
    woken: &mut mpsc::UnboundedReceiver<()>,
    sleep: LocalBoxFuture<'static, ()>,
) -> Idle {
    let mut sleep = sleep.fuse();
    loop {
        let mut line = process.io.next_line().fuse();
        futures::select_biased! {
            wake = woken.next() => {
                return match wake {
                    Some(()) => Idle::Woken,
                    None => Idle::Closed,
                };
            }
            () = sleep => return Idle::TimedOut,
            line = line => {
                if line.is_none() {
                    return Idle::Died;
                }
            }
        }
    }
}

/// Reads until the `result` that answers `turn`; `None` when the process ends first or the turn
/// times out. Lines that are not JSON, other events and results for other turns are skipped.
async fn read_result(
    process: &mut Live,
    turn: &str,
    deadline: LocalBoxFuture<'static, ()>,
) -> Option<TurnResult> {
    let mut deadline = deadline.fuse();
    loop {
        let mut line = process.io.next_line().fuse();
        futures::select_biased! {
            line = line => {
                let line = line?;
                match parse_result_line(&line) {
                    Some(result) if result.answers(turn) => return Some(result),
                    Some(result) => {
                        log::debug!(
                            "diagram suggestions: skipped a result for {:?}",
                            result.turn_ids
                        );
                    }
                    None => {}
                }
            }
            () = deadline => {
                log::warn!("diagram suggestions: turn {turn} got no answer in time");
                return None;
            }
        }
    }
}

/// Stops the session after the third failed restart in a row: every waiting request fails and
/// the status says why.
fn stop_if_exhausted(shared: &Rc<RefCell<Shared>>, failures: usize, cx: &AsyncApp) {
    if failures <= BACKOFF.len() {
        return;
    }
    let note =
        "Diagram suggestions stopped: the Claude process failed four times in a row".to_string();
    let waiting = {
        let mut shared = shared.borrow_mut();
        if shared.stopped.is_some() {
            return;
        }
        log::warn!("{note}");
        shared.stopped = Some(note.clone());
        shared.status_notes += 1;
        std::mem::take(&mut shared.queue)
    };
    for job in waiting {
        job.reply.send(Err(anyhow!(note.clone()))).ok();
    }
    cx.update(|cx| update_suggest_status(cx, |status| status.note = Some(note)));
}

/// Copies the budget and whether a turn is in flight into the status.
fn publish(shared: &Rc<RefCell<Shared>>, fetching: bool, cx: &AsyncApp) {
    let budget = shared.borrow().budget.clone();
    cx.update(|cx| {
        update_suggest_status(cx, |status| {
            budget.fill_status(status);
            status.fetching = fetching;
        })
    });
}

/// Appends one line to the request log, keeping the last `keep` lines. Below the limit the line
/// is appended; at it, the kept lines and the new one are written to a temporary file that then
/// replaces the log, so a crash leaves either the old log or the new one.
pub fn append_request_log(path: &Path, entry: &str, keep: usize) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let existing = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error),
    };
    let lines: Vec<&str> = existing.lines().collect();
    if lines.len() < keep {
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        // A line cut short by a crash is closed before the new one.
        let separator = if existing.is_empty() || existing.ends_with('\n') {
            ""
        } else {
            "\n"
        };
        return file.write_all(format!("{separator}{entry}\n").as_bytes());
    }
    let skip = lines.len() + 1 - keep.max(1);
    let mut text = String::new();
    for line in lines.iter().skip(skip) {
        text.push_str(line);
        text.push('\n');
    }
    text.push_str(entry);
    text.push('\n');
    let temporary = request_log_temporary(path);
    std::fs::write(&temporary, text)?;
    std::fs::rename(&temporary, path)
}

/// The temporary file the request log is rewritten through.
pub fn request_log_temporary(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

#[cfg(test)]
#[path = "session_tests.rs"]
mod tests;
