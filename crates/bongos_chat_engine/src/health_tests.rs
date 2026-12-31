//! `ChatHealth` against the fake CLIs in `bongos_chat/test-fixtures/`, which are real programs: the probes run
//! as real processes, so these tests allow parking, as the store tests do.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bongos_chat_model::{Agent, Capabilities, ClaudeAdapter};
use bongos_shell_env::{EnvStatus, ShellEnvState, ShellEnvironment};
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
use settings::{ChatAgentContent, Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::health::{FIX_WAITING, Probe, fix_not_found_in, run_probe};
use crate::{
    ChatHealth, ChatHealthEvent, ChatsSettings, Health, HealthState, find_program, fix_logged_out,
    fix_not_found,
};

/// A short timeout for the tests that expect a probe to hang.
const SHORT_TIMEOUT: Duration = Duration::from_millis(400);

/// A probe timeout that only a real hang reaches, for the tests whose probes must finish.
const GENEROUS_TIMEOUT: Duration = Duration::from_secs(30);

/// The fake CLIs live with the chat tests that run them in a terminal, in `bongos_chat`.
fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../bongos_chat/test-fixtures")
        .join(name)
}

fn command_of(path: &Path) -> String {
    path.to_str().unwrap().to_string()
}

fn env_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn set_settings(cx: &mut TestAppContext, enabled: bool, claude: &str) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let chats = content.chats.get_or_insert_default();
                chats.enabled = Some(enabled);
                let agents = chats.agents.get_or_insert_default();
                agents.claude = Some(ChatAgentContent {
                    command: Some(claude.to_string()),
                    extra_args: None,
                });
            });
        });
    });
}

struct Setup {
    health: Entity<ChatHealth>,
    /// The `HealthChanged` events seen.
    events: Arc<Mutex<usize>>,
    _subscription: gpui::Subscription,
}

fn setup(
    cx: &mut TestAppContext,
    enabled: bool,
    claude: &str,
    env: BTreeMap<String, String>,
) -> Setup {
    setup_with_timeout(cx, enabled, claude, env, SHORT_TIMEOUT)
}

fn setup_with_timeout(
    cx: &mut TestAppContext,
    enabled: bool,
    claude: &str,
    env: BTreeMap<String, String>,
    timeout: Duration,
) -> Setup {
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        ChatsSettings::register(cx);
    });
    set_settings(cx, enabled, claude);
    let health = cx.new(|cx| ChatHealth::with_timeout(env, timeout, cx));
    let events = Arc::new(Mutex::new(0));
    let subscription = cx.update(|cx| {
        let events = events.clone();
        cx.subscribe(&health, move |_, event: &ChatHealthEvent, _| {
            assert_eq!(*event, ChatHealthEvent::HealthChanged);
            *events.lock().unwrap() += 1;
        })
    });
    Setup {
        health,
        events,
        _subscription: subscription,
    }
}

/// Lets real time pass (the fakes are real processes) and runs what that woke. The test clock is
/// not used for waiting: it only moves when a test moves it.
fn pump(cx: &mut TestAppContext, millis: u64) {
    std::thread::sleep(Duration::from_millis(millis));
    cx.run_until_parked();
}

/// Waits until `rounds` probe rounds were started and none is running. The bound is a hang guard
/// only.
async fn wait_round(cx: &mut TestAppContext, health: &Entity<ChatHealth>, rounds: usize) {
    for _ in 0..3000 {
        let done = health.read_with(cx, |health, _| {
            health.stats().rounds >= rounds && !health.is_probing()
        });
        if done {
            return;
        }
        pump(cx, 20);
    }
    panic!("timed out waiting for probe round {rounds}");
}

fn health_of(cx: &mut TestAppContext, health: &Entity<ChatHealth>, agent: Agent) -> Health {
    health.read_with(cx, |health, _| health.health(agent).clone())
}

fn calls(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn fakes() -> String {
    command_of(&fixture("fake-claude"))
}

#[gpui::test]
async fn test_both_clis_ready(cx: &mut TestAppContext) {
    let claude = fakes();
    let setup = setup(cx, true, &claude, BTreeMap::new());
    wait_round(cx, &setup.health, 1).await;

    let claude = health_of(cx, &setup.health, Agent::Claude);
    assert_eq!(
        claude.state,
        HealthState::Ready {
            version: "2.1.319".to_string(),
            login_checked: true
        }
    );
    assert_eq!(claude.fix, "");
    assert!(claude.is_offered());
    let caps = claude.caps.expect("capabilities read from the fake help");
    assert!(caps.has_flag("--session-id"));
    assert!(caps.has_subcommand("auth"));
    // Chat capabilities come from the version alone, not from the help.
    let chat_caps = claude
        .chat_caps
        .expect("chat capabilities from the version");
    assert_eq!(
        chat_caps,
        ClaudeAdapter::new("claude").capabilities(Some("2.1.319 (Claude Code)"))
    );
    assert!(chat_caps.has("auth") && chat_caps.has_flag("--session-id"));
    assert!(!chat_caps.has_subcommand("auth"));
    assert_eq!(*setup.events.lock().unwrap(), 1);
}

#[gpui::test]
async fn test_program_not_found(cx: &mut TestAppContext) {
    let setup = setup(cx, true, "bongos-no-such-cli-claude", BTreeMap::new());
    wait_round(cx, &setup.health, 1).await;

    let claude = health_of(cx, &setup.health, Agent::Claude);
    assert_eq!(claude.state, HealthState::NotFound);
    assert_eq!(
        claude.fix,
        "bongos-no-such-cli-claude was not found on PATH; install Claude Code or set \
         chats.agents.claude.command"
    );
    assert!(!claude.is_offered());
    assert!(claude.caps.is_none());
    assert!(claude.chat_caps.is_none());
    setup.health.read_with(cx, |health, _| {
        assert_eq!(health.offered().count(), 0);
    });
}

#[gpui::test]
async fn test_logged_out(cx: &mut TestAppContext) {
    let claude = fakes();
    let setup = setup(cx, true, &claude, env_of(&[("FAKE_CLI_LOGGED_OUT", "1")]));
    wait_round(cx, &setup.health, 1).await;

    let claude_health = health_of(cx, &setup.health, Agent::Claude);
    assert_eq!(claude_health.state, HealthState::LoggedOut);
    assert_eq!(claude_health.fix, fix_logged_out(Agent::Claude, &claude));
    assert!(!claude_health.is_offered());
    assert!(claude_health.caps.is_some());
    assert!(
        claude_health
            .chat_caps
            .expect("logged out still has chat caps")
            .has("auth")
    );
}

#[gpui::test]
async fn test_unchecked_before_a_probe_and_without_a_login_probe(cx: &mut TestAppContext) {
    let claude = fakes();
    // Never probed: chats are off.
    let off = setup(cx, false, &claude, BTreeMap::new());
    let before = health_of(cx, &off.health, Agent::Claude);
    assert_eq!(before.state, HealthState::Unchecked);
    assert_eq!(before.fix, "Claude Code not checked yet");
    assert!(before.is_offered());
    drop(off);

    // The CLI has no offline login probe: ready, with a note.
    let on = setup(cx, true, &claude, env_of(&[("FAKE_CLI_NO_AUTH", "1")]));
    wait_round(cx, &on.health, 1).await;
    let claude_health = health_of(cx, &on.health, Agent::Claude);
    assert_eq!(
        claude_health.state,
        HealthState::Ready {
            version: "2.1.319".to_string(),
            login_checked: false
        }
    );
    assert_eq!(claude_health.fix, "Claude Code login not checked");
    assert!(claude_health.is_offered());
}

#[gpui::test]
async fn test_hanging_version_probe_is_unchecked(cx: &mut TestAppContext) {
    let claude = fakes();
    let setup = setup(cx, true, &claude, env_of(&[("FAKE_CLI_HANG", "all")]));
    // Both `--version` calls are running and their timers are set: move the clock past them.
    cx.run_until_parked();
    cx.executor().advance_clock(SHORT_TIMEOUT * 2);
    wait_round(cx, &setup.health, 1).await;

    let claude_health = health_of(cx, &setup.health, Agent::Claude);
    assert_eq!(claude_health.state, HealthState::Unchecked);
    assert!(claude_health.fix.contains("did not answer"));
    assert!(claude_health.is_offered());
    assert!(claude_health.caps.is_none());
    // An unreadable version is an empty set (every fallback applies), not an error.
    assert_eq!(claude_health.chat_caps, Some(Capabilities::default()));
}

#[gpui::test]
async fn test_a_hanging_probe_times_out_and_is_killed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let program = fixture("fake-claude");
    let env = env_of(&[("FAKE_CLI_HANG", "all")]);
    let executor = cx.executor();
    let hung = cx.background_spawn({
        let executor = executor.clone();
        async move {
            run_probe(
                &program,
                &["--version".to_string()],
                &env,
                &executor,
                SHORT_TIMEOUT,
            )
            .await
        }
    });
    cx.run_until_parked();
    executor.advance_clock(SHORT_TIMEOUT * 2);
    let started = Instant::now();
    let hung = hung.await;
    assert!(matches!(hung, Probe::TimedOut), "{hung:?}");
    // Well before the fake's 30 s sleep ends.
    assert!(started.elapsed() < Duration::from_secs(10));

    // The same program answers when it does not hang.
    let answered = run_probe(
        &fixture("fake-claude"),
        &["--version".to_string()],
        &BTreeMap::new(),
        &executor,
        Duration::from_secs(20),
    )
    .await;
    assert!(
        matches!(&answered, Probe::Done { status: 0, text } if text.contains("2.1.319")),
        "{answered:?}"
    );
}

#[gpui::test]
async fn test_nothing_probes_while_disabled(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("calls.log");
    let claude = fakes();
    let env = env_of(&[("FAKE_CLI_LOG", log.to_str().unwrap())]);
    let setup = setup(cx, false, &claude, env.clone());

    setup.health.update(cx, |health, cx| {
        health.refresh(cx);
        health.refresh_now(cx);
        health.set_env(
            env_of(&[("FAKE_CLI_LOG", log.to_str().unwrap()), ("X", "1")]),
            cx,
        );
    });
    pump(cx, 500);
    setup.health.read_with(cx, |health, _| {
        assert_eq!(health.stats().rounds, 0);
        assert!(!health.is_probing());
    });
    assert!(!log.exists(), "a CLI was run while chats were off");
    assert_eq!(*setup.events.lock().unwrap(), 0);

    // Turning chats on probes; turning them off again resets the health and probes no more.
    set_settings(cx, true, &claude);
    wait_round(cx, &setup.health, 1).await;
    assert!(!calls(&log).is_empty());
    assert!(matches!(
        health_of(cx, &setup.health, Agent::Claude).state,
        HealthState::Ready { .. }
    ));

    set_settings(cx, false, &claude);
    let seen = calls(&log).len();
    assert_eq!(
        health_of(cx, &setup.health, Agent::Claude).state,
        HealthState::Unchecked
    );
    setup.health.update(cx, |health, cx| health.refresh_now(cx));
    pump(cx, 500);
    assert_eq!(calls(&log).len(), seen);
    setup.health.read_with(cx, |health, _| {
        assert_eq!(health.stats().rounds, 1);
    });
}

#[gpui::test]
async fn test_capabilities_are_cached_per_version(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("calls.log");
    let claude = fakes();
    let base = [("FAKE_CLI_LOG", log.to_str().unwrap())];
    let setup = setup(cx, true, &claude, env_of(&base));
    wait_round(cx, &setup.health, 1).await;
    let help_calls = |log: &Path, program: &str| {
        calls(log)
            .iter()
            .filter(|call| call.as_str() == format!("{program} --help"))
            .count()
    };
    assert_eq!(help_calls(&log, "claude"), 1);
    assert_eq!(*setup.events.lock().unwrap(), 1);

    // Asked again within a minute: nothing runs.
    setup.health.update(cx, |health, cx| health.refresh(cx));
    pump(cx, 200);
    setup.health.read_with(cx, |health, _| {
        assert_eq!(health.stats().rounds, 1);
    });

    // Forced, same version: `--version` runs again, `--help` does not, and nothing changed.
    setup.health.update(cx, |health, cx| health.refresh_now(cx));
    wait_round(cx, &setup.health, 2).await;
    assert_eq!(help_calls(&log, "claude"), 1);
    assert_eq!(
        calls(&log)
            .iter()
            .filter(|call| call.as_str() == "claude --version")
            .count(),
        2
    );
    assert_eq!(*setup.events.lock().unwrap(), 1);

    // An updated CLI reports a new version: its help is read again and the health changes.
    let mut updated = env_of(&base);
    updated.insert("FAKE_CLI_VERSION".to_string(), "2.2.0".to_string());
    setup
        .health
        .update(cx, |health, cx| health.set_env(updated, cx));
    wait_round(cx, &setup.health, 3).await;
    assert_eq!(help_calls(&log, "claude"), 2);
    assert_eq!(
        health_of(cx, &setup.health, Agent::Claude).state,
        HealthState::Ready {
            version: "2.2.0".to_string(),
            login_checked: true
        }
    );
    assert_eq!(*setup.events.lock().unwrap(), 2);
}

#[gpui::test]
async fn test_changing_a_command_probes_again(cx: &mut TestAppContext) {
    let claude = fakes();
    let setup = setup(cx, true, "bongos-no-such-cli-claude", BTreeMap::new());
    wait_round(cx, &setup.health, 1).await;
    assert_eq!(
        health_of(cx, &setup.health, Agent::Claude).state,
        HealthState::NotFound
    );

    set_settings(cx, true, &claude);
    wait_round(cx, &setup.health, 2).await;
    assert!(matches!(
        health_of(cx, &setup.health, Agent::Claude).state,
        HealthState::Ready { .. }
    ));
}

#[test]
fn test_find_program_uses_the_given_path() {
    let dir = fixture("");
    let env = env_of(&[("PATH", dir.to_str().unwrap())]);
    assert_eq!(
        find_program("fake-claude", &env),
        Some(dir.join("fake-claude"))
    );
    assert_eq!(find_program("fake-nothing", &env), None);
    assert_eq!(
        find_program(fixture("fake-claude").to_str().unwrap(), &BTreeMap::new()),
        Some(fixture("fake-claude"))
    );
    assert_eq!(find_program("  ", &env), None);
    // A file that is not executable is not a program.
    assert_eq!(
        find_program("fake-claude", &env_of(&[("PATH", "/nonexistent")])),
        None
    );
}

#[test]
fn test_fix_texts() {
    assert_eq!(
        fix_not_found(Agent::Claude, "claude"),
        "claude was not found on PATH; install Claude Code or set chats.agents.claude.command"
    );
    assert_eq!(
        fix_logged_out(Agent::Claude, "claude"),
        "Run `claude` in a terminal and log in"
    );
}

#[gpui::test]
async fn test_old_claude_version_gives_fallbacks_from_the_version_not_the_help(
    cx: &mut TestAppContext,
) {
    let claude = fakes();
    let setup = setup(cx, true, &claude, env_of(&[("FAKE_CLI_VERSION", "2.0.0")]));
    wait_round(cx, &setup.health, 1).await;
    let health = health_of(cx, &setup.health, Agent::Claude);
    let adapter = ClaudeAdapter::new("claude");

    // The help (what the workflow runner reads) still lists the flags...
    let help_caps = health.caps.expect("help-derived caps");
    assert!(adapter.shape(&help_caps).native_fork);
    assert!(adapter.shape(&help_caps).skills_as_plugin);
    // ...but a chat launch reads `chat_caps`, which an old version leaves without them.
    let chat_caps = health.chat_caps.expect("chat caps");
    let shape = adapter.shape(&chat_caps);
    assert!(!shape.native_fork);
    assert!(!shape.skills_as_plugin);
    assert!(shape.context_in_system);
    assert!(!chat_caps.has_flag("--session-id"));
    assert!(!health.fix.contains("error"));
}

#[gpui::test]
async fn test_unreadable_version_gives_every_fallback_quietly(cx: &mut TestAppContext) {
    let claude = fakes();
    let setup = setup(
        cx,
        true,
        &claude,
        env_of(&[("FAKE_CLI_VERSION", "not-a-version")]),
    );
    wait_round(cx, &setup.health, 1).await;
    let health = health_of(cx, &setup.health, Agent::Claude);
    assert!(matches!(health.state, HealthState::Ready { .. }));
    assert!(health.is_offered());
    assert_eq!(health.chat_caps, Some(Capabilities::default()));
    let shape = ClaudeAdapter::new("claude").shape(health.chat_caps.as_ref().unwrap());
    assert!(!shape.native_fork && !shape.skills_as_plugin && shape.context_in_system);
}

fn shell_state(status: EnvStatus, path: Option<&str>) -> ShellEnvState {
    ShellEnvState {
        generation: 1,
        status,
        shell: None,
        path: Vec::new(),
        vars: Arc::new(
            path.map(|path| ("PATH".to_string(), path.to_string()))
                .into_iter()
                .collect(),
        ),
    }
}

fn install_shell_env(cx: &mut TestAppContext, state: ShellEnvState) -> Entity<ShellEnvironment> {
    cx.update(|cx| ShellEnvironment::for_test(state, cx))
}

const MISSING: &str = "bongos-no-such-cli-for-health-test";

/// The not-found fix of `MISSING` once the shell environment settled with `status`.
async fn not_found_fix_with(cx: &mut TestAppContext, status: EnvStatus) -> String {
    install_shell_env(cx, shell_state(status, Some("/nonexistent")));
    let setup = setup_with_timeout(cx, true, MISSING, BTreeMap::new(), GENEROUS_TIMEOUT);
    wait_round(cx, &setup.health, 1).await;
    let health = health_of(cx, &setup.health, Agent::Claude);
    assert_eq!(health.state, HealthState::NotFound);
    health.fix
}

#[gpui::test]
async fn test_waiting_probes_nothing(cx: &mut TestAppContext) {
    install_shell_env(cx, shell_state(EnvStatus::Waiting, None));
    let claude = fakes();
    let setup = setup(cx, true, &claude, BTreeMap::new());
    // A round is counted on the main thread the moment it would start, so once the effects ran
    // there is nothing to wait for.
    cx.run_until_parked();
    let (rounds, probing) = setup
        .health
        .read_with(cx, |health, _| (health.stats().rounds, health.is_probing()));
    assert_eq!((rounds, probing), (0, false));
    let health = health_of(cx, &setup.health, Agent::Claude);
    assert_eq!(health.state, HealthState::Waiting);
    assert_eq!(health.fix, "Checking your shell environment...");
    assert_eq!(health.fix, FIX_WAITING);
}

#[gpui::test]
async fn test_ready_after_waiting_uses_the_new_path(cx: &mut TestAppContext) {
    let environment = install_shell_env(cx, shell_state(EnvStatus::Waiting, None));
    let setup = setup_with_timeout(cx, true, "fake-claude", BTreeMap::new(), GENEROUS_TIMEOUT);
    cx.run_until_parked();
    assert_eq!(setup.health.read_with(cx, |h, _| h.stats().rounds), 0);

    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../bongos_chat/test-fixtures");
    let ready = shell_state(EnvStatus::Ready, Some(fixtures.to_str().unwrap()));
    environment.update(cx, |environment, cx| environment.set_state(ready, cx));
    wait_round(cx, &setup.health, 1).await;
    let claude = health_of(cx, &setup.health, Agent::Claude);
    assert!(
        matches!(claude.state, HealthState::Ready { .. }),
        "{:?}",
        claude.state
    );
}

#[gpui::test]
async fn test_off_adds_a_sentence_to_not_found(cx: &mut TestAppContext) {
    let fix = not_found_fix_with(cx, EnvStatus::Off).await;
    assert!(fix.ends_with(
        " Shell environment inheritance is off; see the `shell_environment.inherit` setting."
    ));
    assert_eq!(
        fix,
        fix_not_found_in(Agent::Claude, MISSING, Some(&EnvStatus::Off))
    );
}

#[gpui::test]
async fn test_failed_adds_a_sentence_to_not_found(cx: &mut TestAppContext) {
    let fix = not_found_fix_with(
        cx,
        EnvStatus::Failed(util::shell_env::CaptureFailure::NoShell),
    )
    .await;
    assert!(fix.ends_with(
        " Shell environment inheritance failed; see the `shell_environment.inherit` setting or run `shell environment: show`."
    ));
}

#[gpui::test]
async fn test_ready_adds_no_sentence_to_not_found(cx: &mut TestAppContext) {
    let fix = not_found_fix_with(cx, EnvStatus::Ready).await;
    assert_eq!(fix, fix_not_found(Agent::Claude, MISSING));
}

#[gpui::test]
async fn test_waiting_is_offered(cx: &mut TestAppContext) {
    install_shell_env(cx, shell_state(EnvStatus::Waiting, None));
    let claude = fakes();
    let setup = setup(cx, true, &claude, BTreeMap::new());
    let offered = setup.health.read_with(cx, |health, _| {
        (
            health.offered().count(),
            health.all().iter().all(Health::is_offered),
        )
    });
    assert_eq!(offered, (1, true));
}

#[gpui::test]
async fn test_a_fresh_store_has_only_claude(cx: &mut TestAppContext) {
    let setup = setup(cx, false, "claude", BTreeMap::new());
    setup.health.read_with(cx, |health, _| {
        let agents: Vec<Agent> = health.all().iter().map(|health| health.agent).collect();
        assert_eq!(agents, vec![Agent::Claude]);
    });
}

/// The help of a fake whose `--help` lists `--print` and a few other flags.
const HELP_WITH_PRINT: &str = "Usage: claude [options] [command] [prompt]

Options:
  -p, --print                       Print response and exit
  --output-format <format>          Output format
  --session-id <uuid>               Use a specific session ID

Commands:
  auth                              Manage authentication
";

/// Writes a fake `claude` into `dir` that answers `--version` and `auth status`, and runs
/// `help` (shell code) for `--help`.
fn fake_with_help(dir: &Path, help: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let script = dir.join("claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             case \"${{1:-}}\" in\n\
             --version) echo '2.1.319 (Claude Code)' ;;\n\
             --help)\n{help}\n;;\n\
             auth) echo '{{\"loggedIn\": true}}' ;;\n\
             esac\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

/// Pumps until `ready` holds. The bound is a hang guard only.
fn pump_until(cx: &mut TestAppContext, what: &str, mut ready: impl FnMut() -> bool) {
    for _ in 0..3000 {
        if ready() {
            return;
        }
        pump(cx, 20);
    }
    panic!("timed out waiting for {what}");
}

#[gpui::test]
async fn test_a_slow_first_help_is_read_again(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let marker = temp.path().join("help-started");
    // The first `--help` hangs (until the probe timeout kills it); later ones answer.
    let script = fake_with_help(
        temp.path(),
        &format!(
            "if [ ! -e '{m}' ]; then : > '{m}'; exec sleep 5; fi\ncat <<'HELP'\n{HELP_WITH_PRINT}HELP",
            m = marker.display()
        ),
    );
    let setup = setup(cx, true, &command_of(&script), BTreeMap::new());
    // The first `--help` is running and its timer is set: move the clock past that limit only.
    pump_until(cx, "the first --help", || marker.exists());
    cx.run_until_parked();
    cx.executor()
        .advance_clock(SHORT_TIMEOUT + SHORT_TIMEOUT / 2);
    wait_round(cx, &setup.health, 1).await;

    let claude = health_of(cx, &setup.health, Agent::Claude);
    let caps = claude.caps.expect("capabilities read from a later --help");
    assert!(caps.has_flag("--print"), "{caps:?}");
    assert!(caps.has_flag("--session-id"), "{caps:?}");
    assert_eq!(
        claude.state,
        HealthState::Ready {
            version: "2.1.319".to_string(),
            login_checked: true
        }
    );
}

#[gpui::test]
async fn test_a_help_without_print_is_still_read_as_lacking_it(cx: &mut TestAppContext) {
    let setup = setup_with_timeout(cx, true, &fakes(), BTreeMap::new(), GENEROUS_TIMEOUT);
    wait_round(cx, &setup.health, 1).await;

    let claude = health_of(cx, &setup.health, Agent::Claude);
    assert!(
        matches!(claude.state, HealthState::Ready { .. }),
        "{claude:?}"
    );
    let caps = claude.caps.expect("capabilities read from the fake help");
    assert!(caps.has_flag("--session-id"));
    assert!(!caps.has_flag("--print"));
}

#[gpui::test]
async fn test_a_help_that_never_answers_leaves_the_flags_unread(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let log = temp.path().join("help-calls.log");
    // Every `--help` exits saying nothing.
    let script = fake_with_help(temp.path(), &format!("echo help >> '{}'", log.display()));
    let setup = setup_with_timeout(
        cx,
        true,
        &command_of(&script),
        BTreeMap::new(),
        GENEROUS_TIMEOUT,
    );
    wait_round(cx, &setup.health, 1).await;

    assert_eq!(calls(&log).len(), 3, "every --help try ran");
    let claude_health = health_of(cx, &setup.health, Agent::Claude);
    assert_eq!(claude_health.state, HealthState::Unchecked);
    assert!(claude_health.caps.is_none(), "{claude_health:?}");
    assert!(
        claude_health.fix.contains("did not answer `--help`"),
        "{}",
        claude_health.fix
    );
    assert!(claude_health.is_offered());
    assert!(claude_health.chat_caps.is_some());
    // An unread help is not cached: the next round reads it again.
    setup.health.update(cx, |health, cx| health.refresh_now(cx));
    wait_round(cx, &setup.health, 2).await;
    assert_eq!(calls(&log).len(), 6);
}
