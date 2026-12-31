//! CLI health (design D19): is each agent CLI installed, and is it logged in?
//!
//! [`ChatHealth`] finds the program (`chats.agents.<agent>.command`, on `PATH` unless it is a path),
//! runs `--version`, `--help` and the adapter's offline login probe on the background executor,
//! each under a timeout, and keeps one [`Health`] per agent. The capabilities read from `--help`
//! are cached per CLI version, so an unchanged CLI costs one `--version` call per refresh. When a
//! [`Health`] changes the store emits [`ChatHealthEvent::HealthChanged`].
//!
//! Nothing probes while `chats.enabled` is false, and a missing or broken CLI breaks nothing else:
//! every state is only information, and only `NotFound` and `LoggedOut` keep an agent out of the
//! `chat: new` pickers. Probe output is never stored or logged: the login parsers keep one boolean,
//! and the version is the only text of a CLI that reaches a [`Health`].

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use bongos_chat_model::{Agent, Capabilities, ClaudeAdapter, Login};
use bongos_shell_env::{EnvStatus, ShellEnvEvent, ShellEnvironment};
use futures::future::{Either, select};
use gpui::{App, AppContext as _, BackgroundExecutor, Entity, EventEmitter, Global, Task};
use settings::{Settings as _, SettingsStore};
use util::command::{Stdio, new_command};

use crate::ChatsSettings;

/// How long one probe may run before the CLI counts as not answering.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The shortest time between two probe rounds asked for with [`ChatHealth::refresh`].
pub const MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// How many times a `--help` that timed out or said nothing is run; try `n` may take `n` times
/// the probe timeout.
const HELP_TRIES: u32 = 3;

/// The agents, in the order the panel lists them.
const AGENTS: [Agent; 1] = [Agent::Claude];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HealthState {
    /// The CLI answered `--version`. `login_checked` is false when the CLI has no offline login
    /// probe (or it did not answer): the chat may still work.
    Ready {
        version: String,
        login_checked: bool,
    },
    /// The program is not on `PATH` (or the configured path is not a program).
    NotFound,
    /// The CLI is there and says nobody is logged in.
    LoggedOut,
    /// Not probed yet, or the CLI did not answer `--version` in time.
    Unchecked,
    /// The shell environment is still being captured, so no CLI is probed yet: a `PATH` that is
    /// not complete would report a CLI as not found.
    Waiting,
}

/// What is known about one agent CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Health {
    pub agent: Agent,
    pub state: HealthState,
    /// What the user can do about it, or a note for `Ready`; empty when there is nothing to say.
    pub fix: String,
    /// The CLI's flags and subcommands, once its `--help` was read.
    pub caps: Option<Capabilities>,
    /// What a chat launch may rely on. For Claude it is built from the `--version` alone by the
    /// adapter's version table (empty when the version cannot be read, so every fallback applies),
    /// never from `--help`. `None` until the CLI answered
    /// (and for a program that was not found). Chat launch decisions read this, not `caps`.
    pub chat_caps: Option<Capabilities>,
}

impl Health {
    /// Whether `chat: new` may offer this agent. A CLI that is not known to be broken is offered:
    /// health never gets in the way of a chat that would work.
    pub fn is_offered(&self) -> bool {
        !matches!(self.state, HealthState::NotFound | HealthState::LoggedOut)
        // Waiting is not a verdict.
    }

    fn waiting(agent: Agent) -> Self {
        Self {
            state: HealthState::Waiting,
            ..Self::unchecked(agent, FIX_WAITING.to_string())
        }
    }

    fn unchecked(agent: Agent, fix: String) -> Self {
        Self {
            agent,
            state: HealthState::Unchecked,
            fix,
            caps: None,
            chat_caps: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatHealthEvent {
    /// The [`Health`] of at least one agent changed.
    HealthChanged,
}

/// Counters of what the store did, for tests and logs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HealthStats {
    /// Probe rounds started.
    pub rounds: usize,
    /// Times `--help` was read (a round for an unchanged version reads none).
    pub help_reads: usize,
}

/// The user-facing name of an agent's CLI.
#[doc(hidden)]
pub fn agent_title(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "Claude Code",
    }
}

/// The fix of an agent while the shell environment is captured.
pub const FIX_WAITING: &str = "Checking your shell environment...";

/// The fix for a program that was not found.
pub fn fix_not_found(agent: Agent, command: &str) -> String {
    fix_not_found_in(agent, command, None)
}

/// As [`fix_not_found`], with what is known about the shell environment: when inheriting is off or
/// failed, the sentence says so, since the `PATH` may be the reason.
pub fn fix_not_found_in(agent: Agent, command: &str, shell: Option<&EnvStatus>) -> String {
    let mut fix = fix_not_found_plain(agent, command);
    match shell {
        Some(EnvStatus::Off) => fix.push_str(
            " Shell environment inheritance is off; see the `shell_environment.inherit` setting.",
        ),
        Some(EnvStatus::Failed(_)) => fix.push_str(
            " Shell environment inheritance failed; see the `shell_environment.inherit` setting or run `shell environment: show`.",
        ),
        _ => {}
    }
    fix
}

fn fix_not_found_plain(agent: Agent, command: &str) -> String {
    let setting = format!("chats.agents.{}.command", agent.as_str());
    if is_path(command) {
        format!("{command} was not found; fix {setting}")
    } else {
        format!(
            "{command} was not found on PATH; install {} or set {setting}",
            agent_title(agent)
        )
    }
}

/// The fix for a CLI that is not logged in.
pub fn fix_logged_out(agent: Agent, command: &str) -> String {
    match agent {
        Agent::Claude => format!("Run `{command}` in a terminal and log in"),
    }
}

/// The note of a CLI whose login could not be checked.
pub fn fix_login_unchecked(agent: Agent) -> String {
    format!("{} login not checked", agent_title(agent))
}

/// The fix of an agent that was never probed.
pub fn fix_not_probed(agent: Agent) -> String {
    format!("{} not checked yet", agent_title(agent))
}

fn fix_no_answer(agent: Agent, command: &str) -> String {
    format!(
        "{command} did not answer `--version`; {} is not checked and chats may still work",
        agent_title(agent)
    )
}

fn fix_no_help(agent: Agent, command: &str) -> String {
    format!(
        "{command} did not answer `--help`, so its flags were not read; {} is not \
         checked and chats may still work",
        agent_title(agent)
    )
}

fn is_path(command: &str) -> bool {
    command.contains('/') || command.contains(std::path::MAIN_SEPARATOR)
}

/// The program `command` names: a path as written (after `~`), else the first match on the `PATH`
/// of `env` (the terminal environment), else on this process's `PATH`.
pub fn find_program(command: &str, env: &BTreeMap<String, String>) -> Option<PathBuf> {
    let command = command.trim();
    if command.is_empty() {
        return None;
    }
    let command = bongos_core::paths::expand_home(command, util::paths::home_dir());
    let path = env
        .get("PATH")
        .map(OsString::from)
        .or_else(|| std::env::var_os("PATH"));
    let cwd = std::env::current_dir().unwrap_or_default();
    which::which_in(command, path, cwd).ok()
}

/// How one probe ended.
#[derive(Debug)]
#[doc(hidden)]
pub enum Probe {
    Done {
        status: i32,
        /// Standard output, or standard error when that is empty.
        text: String,
    },
    TimedOut,
    /// The program is gone or cannot run.
    NotFound,
    Failed,
}

/// Runs `program args` with `env` added to the environment and no stdin, and kills it when it
/// does not finish within `timeout`.
#[doc(hidden)]
pub async fn run_probe(
    program: &std::path::Path,
    args: &[String],
    env: &BTreeMap<String, String>,
    executor: &BackgroundExecutor,
    timeout: Duration,
) -> Probe {
    let mut command = new_command(program);
    command
        .args(args)
        .envs(env)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let run = Box::pin(async move {
        match command.output().await {
            Ok(output) => {
                let text = if output.stdout.iter().any(|byte| !byte.is_ascii_whitespace()) {
                    output.stdout
                } else {
                    output.stderr
                };
                Probe::Done {
                    status: output.status.code().unwrap_or(-1),
                    text: String::from_utf8_lossy(&text).into_owned(),
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Probe::NotFound,
            Err(_) => Probe::Failed,
        }
    });
    match select(run, Box::pin(executor.timer(timeout))).await {
        Either::Left((probe, _)) => probe,
        // Dropping `run` drops the child, which `kill_on_drop` kills.
        Either::Right(_) => Probe::TimedOut,
    }
}

/// How often [`wait_for_probe`] looks again.
const SETTLE_POLL: Duration = Duration::from_millis(50);

/// Refreshes the health, then resolves once it is settled (see [`ChatHealth::is_settled`]): a launch
/// that needs the capabilities of a CLI waits for this instead of refusing as "not checked yet".
/// Gives up after the longest the shell capture and the probes may take.
pub fn wait_for_probe(health: &Entity<ChatHealth>, cx: &mut App) -> Task<()> {
    health.update(cx, |health, cx| health.refresh(cx));
    wait_until_settled(health, PROBE_TIMEOUT, cx)
}

/// Resolves once the health is settled, or after the shell capture and the longest round of
/// probes with `probe_timeout`: `--version`, every `--help` try, then the login. Starts no round.
pub fn wait_until_settled(
    health: &Entity<ChatHealth>,
    probe_timeout: Duration,
    cx: &mut App,
) -> Task<()> {
    if health.read(cx).is_settled() {
        return Task::ready(());
    }
    let health = health.clone();
    cx.spawn(async move |cx| {
        let deadline = Instant::now()
            + bongos_shell_env::CAPTURE_TIMEOUT
            + probe_timeout * (2 + HELP_TRIES * (HELP_TRIES + 1) / 2)
            + Duration::from_secs(1);
        while !health.read_with(cx, |health, _| health.is_settled()) && Instant::now() < deadline {
            cx.background_executor().timer(SETTLE_POLL).await;
        }
    })
}

/// The key of the capability cache: one entry per agent, program and version.
type CacheKey = (Agent, String, String);

struct Probed {
    health: Health,
    /// The capabilities newly read, to cache under the key.
    learned: Option<(CacheKey, Capabilities)>,
    help_reads: usize,
}

impl Probed {
    fn plain(health: Health) -> Self {
        Self {
            health,
            learned: None,
            help_reads: 0,
        }
    }
}

/// Probes one agent: program lookup, `--version`, `--help` (unless `cache` knows this version),
/// then the adapter's login probe.
async fn probe_agent(
    agent: Agent,
    command: String,
    env: BTreeMap<String, String>,
    shell: Option<EnvStatus>,
    cache: HashMap<CacheKey, Capabilities>,
    executor: BackgroundExecutor,
    timeout: Duration,
) -> Probed {
    let not_found = || {
        Probed::plain(Health {
            agent,
            state: HealthState::NotFound,
            fix: fix_not_found_in(agent, &command, shell.as_ref()),
            caps: None,
            chat_caps: None,
        })
    };
    let Some(program) = find_program(&command, &env) else {
        return not_found();
    };

    let version = match run_probe(&program, &["--version".into()], &env, &executor, timeout).await {
        Probe::Done { status: 0, text } if !text.trim().is_empty() => {
            text.lines().next().unwrap_or("").trim().to_string()
        }
        Probe::NotFound => return not_found(),
        _ => {
            let mut health = Health::unchecked(agent, fix_no_answer(agent, &command));
            // An unreadable version is an empty set for Claude: every fallback applies, quietly.
            if agent == Agent::Claude {
                health.chat_caps = Some(ClaudeAdapter::new(&command).capabilities(None));
            }
            return Probed::plain(health);
        }
    };

    let key = (agent, command.clone(), version.clone());
    let mut help_reads = 0;
    let mut learned = None;
    let caps = match cache.get(&key) {
        Some(caps) => caps.clone(),
        None => {
            help_reads = 1;
            // A first `--help` can be slow or say nothing (a cold start): it is run again, each
            // try with a longer limit.
            let mut help = String::new();
            for try_number in 1..=HELP_TRIES {
                let limit = timeout * try_number;
                match run_probe(&program, &["--help".into()], &env, &executor, limit).await {
                    Probe::Done { text, .. } if !text.trim().is_empty() => {
                        help = text;
                        break;
                    }
                    Probe::TimedOut | Probe::Done { .. } => {}
                    Probe::NotFound | Probe::Failed => break,
                }
            }
            // An unread help is no answer about flags: it is neither cached nor read as an empty
            // flag list, so a launch says the flags are unknown rather than missing.
            if help.trim().is_empty() {
                let mut health = Health::unchecked(agent, fix_no_help(agent, &command));
                health.chat_caps = Some(ClaudeAdapter::new(&command).capabilities(Some(&version)));
                return Probed {
                    help_reads,
                    ..Probed::plain(health)
                };
            }
            let caps = ClaudeAdapter::new(&command).capabilities_from_help(&version, &help);
            learned = Some((key, caps.clone()));
            caps
        }
    };
    // Claude's chat capabilities come from the version alone.
    let chat_caps = match agent {
        Agent::Claude => Some(ClaudeAdapter::new(&command).capabilities(Some(&version))),
    };
    let shown_version = if caps.version().is_empty() {
        version
    } else {
        caps.version().to_string()
    };

    let adapter = ClaudeAdapter::new(&command);
    let login_args = adapter.login_probe(&caps);
    let login = match login_args {
        Some(args) => match run_probe(&program, &args, &env, &executor, timeout).await {
            Probe::Done { status, text } => Some(adapter.parse_login(&text, status)),
            _ => None,
        },
        None => None,
    };

    let (state, fix) = match login {
        Some(Login::LoggedOut) => (HealthState::LoggedOut, fix_logged_out(agent, &command)),
        Some(Login::LoggedIn) => (
            HealthState::Ready {
                version: shown_version,
                login_checked: true,
            },
            String::new(),
        ),
        None => (
            HealthState::Ready {
                version: shown_version,
                login_checked: false,
            },
            fix_login_unchecked(agent),
        ),
    };
    Probed {
        health: Health {
            agent,
            state,
            fix,
            caps: Some(caps),
            chat_caps,
        },
        learned,
        help_reads,
    }
}

/// The global health of the agent CLIs. Probes nothing while `chats.enabled` is false.
pub struct ChatHealth {
    /// Added to the environment of every probe, and the source of the `PATH` to search. Empty means
    /// this process's own.
    env: BTreeMap<String, String>,
    timeout: Duration,
    enabled: bool,
    health: Vec<Health>,
    /// The commands the current `health` was probed with.
    probed_commands: Vec<String>,
    cache: HashMap<CacheKey, Capabilities>,
    last_round: Option<Instant>,
    probing: Option<Task<()>>,
    stats: HealthStats,
    /// The status of the shell environment, when a service runs.
    shell: Option<EnvStatus>,
    _settings: gpui::Subscription,
    _shell: Option<gpui::Subscription>,
}

impl EventEmitter<ChatHealthEvent> for ChatHealth {}

struct GlobalChatHealth(Entity<ChatHealth>);

impl Global for GlobalChatHealth {}

impl ChatHealth {
    pub fn new(env: BTreeMap<String, String>, cx: &mut gpui::Context<Self>) -> Self {
        Self::with_timeout(env, PROBE_TIMEOUT, cx)
    }

    /// As [`ChatHealth::new`], with another probe timeout from the first round on (tests use a
    /// short one).
    pub fn with_timeout(
        env: BTreeMap<String, String>,
        timeout: Duration,
        cx: &mut gpui::Context<Self>,
    ) -> Self {
        let settings = cx.observe_global::<SettingsStore>(|this, cx| this.sync(cx));
        let shell_environment = ShellEnvironment::global(cx);
        let shell = shell_environment
            .as_ref()
            .map(|environment| environment.read(cx).state().status.clone());
        let shell_subscription = shell_environment.map(|environment| {
            cx.subscribe(&environment, |this, environment, event, cx| {
                let ShellEnvEvent::Changed { .. } = event;
                let state = environment.read(cx).state().clone();
                this.shell = Some(state.status);
                let vars: BTreeMap<String, String> = state
                    .vars
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .collect();
                this.set_env(vars, cx);
                this.refresh_now(cx);
            })
        });
        let waiting = shell == Some(EnvStatus::Waiting);
        let mut this = Self {
            env,
            timeout,
            enabled: false,
            health: AGENTS
                .iter()
                .map(|agent| {
                    if waiting {
                        Health::waiting(*agent)
                    } else {
                        Health::unchecked(*agent, fix_not_probed(*agent))
                    }
                })
                .collect(),
            probed_commands: Vec::new(),
            cache: HashMap::new(),
            last_round: None,
            probing: None,
            stats: HealthStats::default(),
            shell,
            _settings: settings,
            _shell: shell_subscription,
        };
        this.sync(cx);
        this
    }

    /// The global store, once `bongos_chat::init` has run.
    pub fn global(cx: &App) -> Option<Entity<ChatHealth>> {
        cx.try_global::<GlobalChatHealth>()
            .map(|global| global.0.clone())
    }

    #[doc(hidden)]
    pub fn set_global(health: Entity<ChatHealth>, cx: &mut App) {
        cx.set_global(GlobalChatHealth(health));
    }

    /// Replaces the environment of the probes and probes again, as the terminal environment
    /// changed.
    pub fn set_env(&mut self, env: BTreeMap<String, String>, cx: &mut gpui::Context<Self>) {
        if self.env != env {
            self.env = env;
            self.refresh_now(cx);
        }
    }

    /// The terminal environment the probes add to theirs; a launch adds it too, so the CLI runs
    /// with the `PATH` it was found on.
    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    /// Whether a probe round is running.
    pub fn is_probing(&self) -> bool {
        self.probing.is_some()
    }

    /// Whether the health says what it will say: chats are off, or no probe round is running and
    /// the shell environment is not being captured. Before then a CLI has no capabilities yet.
    pub fn is_settled(&self) -> bool {
        !self.enabled || (self.probing.is_none() && self.shell != Some(EnvStatus::Waiting))
    }

    pub fn stats(&self) -> HealthStats {
        self.stats
    }

    /// What is known about `agent`.
    pub fn health(&self, agent: Agent) -> &Health {
        self.health
            .iter()
            .find(|health| health.agent == agent)
            .expect("one health per agent")
    }

    /// The health of every agent, in listing order.
    pub fn all(&self) -> &[Health] {
        &self.health
    }

    /// The agents `chat: new` may offer.
    pub fn offered(&self) -> impl Iterator<Item = &Health> {
        self.health.iter().filter(|health| health.is_offered())
    }

    /// Probes again, unless a round is running or the last one started less than
    /// [`MIN_REFRESH_INTERVAL`] ago. Call when the panel opens and before `chat: new`. Does nothing
    /// while chats are off.
    pub fn refresh(&mut self, cx: &mut gpui::Context<Self>) {
        let recent = self
            .last_round
            .is_some_and(|started| started.elapsed() < MIN_REFRESH_INTERVAL);
        if self.probing.is_some() || recent {
            return;
        }
        self.refresh_now(cx);
    }

    /// Probes again now, replacing a round that is running. Does nothing while chats are off.
    pub fn refresh_now(&mut self, cx: &mut gpui::Context<Self>) {
        self.refresh_now_with_timeout(self.timeout, cx);
    }

    /// As [`ChatHealth::refresh_now`], with `timeout` for each probe of this round only (a caller
    /// that retries a CLI which did not answer gives each try a longer limit). The spacing of
    /// [`ChatHealth::refresh`] is not consulted, and the store's own timeout is unchanged.
    pub fn refresh_now_with_timeout(&mut self, timeout: Duration, cx: &mut gpui::Context<Self>) {
        if !self.enabled {
            // Nothing probes; a wait that ended is not shown any more.
            self.show_all(cx, |agent, health| {
                if health.state == HealthState::Waiting {
                    Some(Health::unchecked(agent, fix_not_probed(agent)))
                } else {
                    None
                }
            });
            return;
        }
        if self.shell == Some(EnvStatus::Waiting) {
            // Probing now would search an incomplete `PATH` and say "not found".
            self.probing = None;
            self.probed_commands.clear();
            self.show_all(cx, |agent, _| Some(Health::waiting(agent)));
            return;
        }
        let commands = Self::commands(cx);
        self.probed_commands = commands
            .iter()
            .map(|(_, command)| command.clone())
            .collect();
        self.last_round = Some(Instant::now());
        self.stats.rounds += 1;
        let env = self.env.clone();
        let shell = self.shell.clone();
        let cache = self.cache.clone();
        let executor = cx.background_executor().clone();
        self.probing = Some(cx.spawn(async move |this, cx| {
            let probes = commands.into_iter().map(|(agent, command)| {
                probe_agent(
                    agent,
                    command,
                    env.clone(),
                    shell.clone(),
                    cache.clone(),
                    executor.clone(),
                    timeout,
                )
            });
            let results = cx.background_spawn(futures::future::join_all(probes)).await;
            this.update(cx, |this, cx| this.apply(results, cx)).ok();
        }));
    }

    /// Replaces the health of every agent for which `replace` gives one; emits when one changed.
    fn show_all(
        &mut self,
        cx: &mut gpui::Context<Self>,
        replace: impl Fn(Agent, &Health) -> Option<Health>,
    ) {
        let mut changed = false;
        for agent in AGENTS {
            if let Some(health) = replace(agent, self.health(agent)) {
                changed |= self.set_health(health);
            }
        }
        if changed {
            cx.emit(ChatHealthEvent::HealthChanged);
            cx.notify();
        }
    }

    fn commands(cx: &App) -> Vec<(Agent, String)> {
        let settings = ChatsSettings::get_global(cx);
        vec![(Agent::Claude, settings.claude.command.clone())]
    }

    fn apply(&mut self, results: Vec<Probed>, cx: &mut gpui::Context<Self>) {
        self.probing = None;
        let mut changed = false;
        for probed in results {
            self.stats.help_reads += probed.help_reads;
            if let Some((key, caps)) = probed.learned {
                self.cache.insert(key, caps);
            }
            changed |= self.set_health(probed.health);
        }
        if changed {
            cx.emit(ChatHealthEvent::HealthChanged);
            cx.notify();
        }
    }

    /// Stores `health`; whether it differs from what was there.
    fn set_health(&mut self, health: Health) -> bool {
        let slot = self
            .health
            .iter_mut()
            .find(|slot| slot.agent == health.agent)
            .expect("one health per agent");
        if *slot == health {
            return false;
        }
        log::info!(
            "chats: {} health is {:?}",
            health.agent.as_str(),
            health.state
        );
        *slot = health;
        true
    }

    /// Follows `chats.enabled` and the configured commands.
    fn sync(&mut self, cx: &mut gpui::Context<Self>) {
        let enabled = ChatsSettings::get_global(cx).enabled;
        if !enabled {
            if self.enabled {
                self.enabled = false;
                self.probing = None;
                self.last_round = None;
                self.probed_commands.clear();
                let mut changed = false;
                for agent in AGENTS {
                    changed |= self.set_health(Health::unchecked(agent, fix_not_probed(agent)));
                }
                if changed {
                    cx.emit(ChatHealthEvent::HealthChanged);
                    cx.notify();
                }
            }
            return;
        }
        let commands: Vec<String> = Self::commands(cx)
            .into_iter()
            .map(|(_, command)| command)
            .collect();
        if !self.enabled {
            self.enabled = true;
            self.refresh_now(cx);
        } else if commands != self.probed_commands {
            self.refresh_now(cx);
        }
    }
}
