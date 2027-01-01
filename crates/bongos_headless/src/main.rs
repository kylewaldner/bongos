//! `bongos-headless`: bongos without a display. It runs the engine's commands and nothing that
//! needs a window:
//!
//! - the lanes' words (`lanes`, `run`, `host` and the others in [`WORDS`]), one code path through
//!   `bongos_engine_cli`, which starts this same executable as the engine host when it needs one;
//! - `--engine-host <project id>` (with `--probe` or `--read <mode> ...`) and
//!   `--engine-host --checkout <path>`, the engine host itself;
//! - `project check [<checkout>] [--json] [--machine]`, the definitions check of a checkout, in a
//!   home and data directory of its own (see [`project_check`]); the other `project` words are
//!   the lanes';
//! - `project remove <project id or folder> [flags]`, the removal of a registered project (see
//!   [`project_remove`]);
//! - `--person-proof <plan document>`, the proof of a person the `github` words acquire;
//! - `--version`;
//! - `--git-credential <NAME> <operation>`, the git credential helper a hosted checkout
//!   configures, answered from the environment variable `NAME` (see
//!   `bongos_engine_cli::git_credential`). It runs before everything else.
//!
//! The re-entry modes an agent, a hook or another bongos starts this executable in run first, in
//! the app's order: a workflow's tool-call hook (`--policy-hook`), the Linux sandbox's network
//! bridge, `--askpass`, then the modes `bongos_engine_start::reentry` decides (`--chat-report`,
//! `--slack`, `--mcp-bridge`, `--engine-host`, `--watcher-host`). The workflow engine this
//! executable hosts starts it again in those modes. Anything else prints the usage and exits 2.

mod project_check;
mod project_remove;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::{self, ExitCode};

use bongos_engine_cli::lanes_cli::WORDS;
use bongos_engine_protocol::exit::ExitClass;
use bongos_engine_start::reentry::{self, EngineHostRequest, Reentry};
use bongos_shell_env::StartEnv;

const PROGRAM: &str = "bongos-headless";

/// Exit code for a command line this program does not take.
const USAGE_EXIT: u8 = 2;

/// What the engine host started from the command line does once it is up.
#[derive(Clone, Debug, PartialEq, Eq)]
enum HostMode {
    Host,
    Probe,
    Read(Vec<String>),
}

/// What one invocation does, decided from its arguments alone.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Action {
    /// Print the version line and exit 0.
    Version,
    /// Run the engine host of a project.
    EngineHost { project_id: String, mode: HostMode },
    /// Run the engine host of the project in a checkout.
    EngineHostCheckout(PathBuf),
    /// Run one of the lanes' words with these arguments (the word first).
    Words(Vec<String>),
    /// Print this text on stderr and exit 2.
    Usage(String),
}

/// An invocation's action and the `--user-data-dir` it gave, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Decision {
    user_data_dir: Option<String>,
    action: Action,
}

impl Decision {
    fn of(action: Action) -> Self {
        Self {
            user_data_dir: None,
            action,
        }
    }
}

/// Decides what an invocation does from its arguments (without the program name).
fn dispatch(args: &[String]) -> Decision {
    if let [only] = args
        && only == "--version"
    {
        return Decision::of(Action::Version);
    }
    let argv: Vec<String> = std::iter::once(PROGRAM.to_string())
        .chain(args.iter().cloned())
        .collect();
    match reentry::classify(&argv) {
        Some(Reentry::EngineHost(request)) => return engine_host(request),
        Some(Reentry::Usage(message)) => {
            return Decision::of(Action::Usage(usage(&format!("error: {message}"))));
        }
        _ => {}
    }
    match args.first() {
        Some(first) if WORDS.contains(&first.as_str()) => {
            Decision::of(Action::Words(args.to_vec()))
        }
        Some(first) => Decision::of(Action::Usage(usage(&format!(
            "{PROGRAM}: unknown command `{first}`"
        )))),
        None => Decision::of(Action::Usage(usage(&format!(
            "{PROGRAM}: no command given"
        )))),
    }
}

fn engine_host(request: EngineHostRequest) -> Decision {
    let action = match (request.project_id, request.checkout) {
        (None, Some(checkout)) => Action::EngineHostCheckout(checkout),
        (Some(project_id), None) => {
            let mode = match request.read {
                Some(words) => HostMode::Read(words),
                None if request.probe => HostMode::Probe,
                None => HostMode::Host,
            };
            Action::EngineHost { project_id, mode }
        }
        (Some(_), Some(_)) => Action::Usage(usage(&format!(
            "{PROGRAM} engine host: give a project id or --checkout, not both"
        ))),
        (None, None) => Action::Usage(usage(&format!(
            "{PROGRAM} engine host: --engine-host needs a project id or --checkout"
        ))),
    };
    Decision {
        user_data_dir: request.user_data_dir,
        action,
    }
}

/// The usage text after the line that says what was wrong; the words come from [`WORDS`].
fn usage(problem: &str) -> String {
    format!(
        "{problem}\n\
         usage: {PROGRAM} <word> [arguments...]\n\
         \x20      {PROGRAM} --engine-host <project id> [--probe | --read <mode> [arguments...]]\n\
         \x20      {PROGRAM} --engine-host --checkout <path>\n\
         \x20      {PROGRAM} project check [<checkout>] [--json] [--machine]\n\
         \x20      {PROGRAM} project remove <project id or folder> [--delete-repository] \
         [--delete-files] [--discard] [--yes]\n\
         \x20      {PROGRAM} --version\n\
         words: {}\n\
         `{PROGRAM} <word> --help` describes a word.\n",
        WORDS.join(", ")
    )
}

fn main() -> ExitCode {
    // Taken before anything below sets a variable, so the engine host's shell environment
    // service can tell the variables it was started with from the ones it changes.
    let start_env = StartEnv::capture();
    // A credential helper git starts answers from its environment and exits before anything
    // else runs or logs.
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    bongos_engine_cli::git_credential::run_if_invoked(PROGRAM, &args);
    bongos_engine_start::set_build_identity(
        option_env!("ZED_BUILD_ID"),
        option_env!("ZED_COMMIT_SHA"),
    );
    // The re-entry modes run and exit here, before anything opens the data directory, in the
    // app's order: the tool-call hook and the sandbox bridge take their arguments verbatim, so
    // they come before anything reads the command line.
    bongos_unattended_model::hook::run_if_invoked();
    bongos_workflow::work_ahead_hook::run_if_invoked();
    sandbox::run_sandbox_launcher_if_invoked();
    #[cfg(not(target_os = "windows"))]
    run_askpass_if_invoked();
    reentry::run_if_invoked(&start_env);
    run_person_proof_if_invoked(&args);
    // `project check` makes its own home and data directory, so it runs before anything below
    // reads either; the other `project` words are the lanes'.
    if let Some(code) = project_check::run_if_invoked(&args) {
        return code;
    }
    // `project remove` reads the machine's own record, so it also runs before the lanes' words;
    // `project hand-over` and the others still reach them.
    if let Some(code) = project_remove::run_if_invoked(&args) {
        return code;
    }

    let decision = dispatch(&args);

    // The data directory as the app chooses it: `--user-data-dir`, else `$BONGOS_DATA_DIR`.
    let data_dir_override =
        bongos_server_model::data_dir_override(decision.user_data_dir.as_deref());
    if let Some(dir) = &data_dir_override {
        paths::set_custom_data_dir(dir);
    }
    let custom_data_dir = data_dir_override.is_some();
    bongos_confine::init();
    let project_hooks = std::sync::Arc::new(bongos_project_repo::ProjectHooks::new());
    bongos_approvals::init(&project_hooks);
    reentry::run_watcher_host_if_invoked(project_hooks.protected_locations.clone());

    match decision.action {
        Action::Version => {
            println!("{}", bongos_version::version_line(PROGRAM));
            ExitCode::SUCCESS
        }
        Action::EngineHost { project_id, mode } => {
            let mode = match mode {
                HostMode::Host => bongos_engine_start::engine_host::Mode::Host,
                HostMode::Probe => bongos_engine_start::engine_host::Mode::Probe,
                HostMode::Read(words) => bongos_engine_start::engine_host::Mode::Read(words),
            };
            bongos_engine_start::engine_host::run(
                PROGRAM,
                project_id,
                mode,
                custom_data_dir,
                project_hooks,
                start_env,
            )
        }
        Action::EngineHostCheckout(checkout) => bongos_engine_start::engine_host::run_checkout(
            PROGRAM,
            checkout,
            custom_data_dir,
            project_hooks,
            start_env,
        ),
        Action::Words(words) => run_words(&words),
        Action::Usage(text) => {
            // A closed stderr is not worth a panic; the exit code still says what happened.
            std::io::stderr().write_all(text.as_bytes()).ok();
            ExitCode::from(USAGE_EXIT)
        }
    }
}

/// `--askpass <socket>`: the askpass script a git or ssh child of the engine runs starts this
/// executable so; it passes the prompt on to the socket, as the app does, and exits.
#[cfg(not(target_os = "windows"))]
fn run_askpass_if_invoked() {
    let argv: Vec<String> = std::env::args_os()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect();
    if let Some(socket) = reentry::askpass_socket(&argv) {
        askpass::main(&socket);
        process::exit(ExitClass::Done.code());
    }
}

/// Runs a lanes word; the engine hosts and read modes it starts are this executable.
#[cfg(unix)]
fn run_words(words: &[String]) -> ExitCode {
    let program = match std::env::current_exe() {
        Ok(program) => program,
        Err(error) => {
            eprintln!("{PROGRAM}: cannot find this executable: {error}");
            process::exit(ExitClass::Refused.code());
        }
    };
    let env = bongos_engine_cli::lanes_cli::RealEnv {
        program,
        bongos_version: bongos_engine_start::engine_host::process_version().to_string(),
    };
    let outcome = bongos_engine_cli::lanes_cli::execute(words, &env);
    std::io::stdout().write_all(outcome.stdout.as_bytes()).ok();
    std::io::stderr().write_all(outcome.stderr.as_bytes()).ok();
    process::exit(outcome.code)
}

#[cfg(not(unix))]
fn run_words(_words: &[String]) -> ExitCode {
    eprintln!("{PROGRAM}: the lanes' words need a Unix system");
    process::exit(ExitClass::Refused.code())
}

/// `--person-proof <plan document>`: the proof of a person the `github` words of a person's own
/// command acquire, in a headless app of kind person command (see
/// `bongos_engine_start::person_proof`). It runs before dispatch and exits.
fn run_person_proof_if_invoked(args: &[String]) {
    let Some(plan) = bongos_engine_start::person_proof::requested(args) else {
        return;
    };
    // The data directory as the app chooses it, for the approvals directory: `$BONGOS_DATA_DIR`.
    if let Some(dir) = bongos_server_model::data_dir_override(None) {
        paths::set_custom_data_dir(&dir);
    }
    bongos_engine_start::person_proof::run(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every spelling of a flag that starts a re-entry mode; none may appear in the usage.
    const REENTRY_FLAGS: [&str; 7] = [
        "--policy-hook",
        "--work-ahead-hook",
        "--askpass",
        "--chat-report",
        "--slack",
        "--mcp-bridge",
        "--watcher-host",
    ];

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    fn run(args: &[&str]) -> Decision {
        dispatch(&strings(args))
    }

    fn assert_usage(args: &[&str], problem: &str) {
        let decision = run(args);
        match &decision.action {
            Action::Usage(text) => {
                assert!(
                    text.starts_with(&format!("{problem}\n")),
                    "{args:?}: {text}"
                );
                assert_eq!(text, &usage(problem), "{args:?}");
            }
            other => panic!("{args:?} gave {other:?}"),
        }
    }

    #[test]
    fn dispatch_version() {
        assert_eq!(run(&["--version"]), Decision::of(Action::Version));
    }

    #[test]
    fn dispatch_no_arguments_prints_the_usage() {
        assert_usage(&[], "bongos-headless: no command given");
    }

    #[test]
    fn dispatch_each_word_takes_the_word_path() {
        assert_eq!(WORDS.len(), 14);
        assert!(WORDS.contains(&"records"));
        assert!(WORDS.contains(&"project"));
        assert!(WORDS.contains(&"checks"));
        for word in WORDS {
            let args = [word, "--project", "p1", "status"];
            assert_eq!(
                run(&args),
                Decision::of(Action::Words(strings(&args))),
                "{word}"
            );
            assert_eq!(run(&[word]), Decision::of(Action::Words(strings(&[word]))));
        }
    }

    #[test]
    fn dispatch_engine_host_variants() {
        let host = |project_id: &str, mode: HostMode| Action::EngineHost {
            project_id: project_id.to_string(),
            mode,
        };
        let table: [(&[&str], Option<&str>, Action); 6] = [
            (&["--engine-host", "p1"], None, host("p1", HostMode::Host)),
            (
                &["--engine-host", "p1", "--probe"],
                None,
                host("p1", HostMode::Probe),
            ),
            (
                &["--engine-host=p1", "--read", "status", "--json"],
                None,
                host("p1", HostMode::Read(strings(&["status", "--json"]))),
            ),
            (
                &["--user-data-dir", "d", "--engine-host", "p1", "--probe"],
                Some("d"),
                host("p1", HostMode::Probe),
            ),
            (
                &["--engine-host", "--checkout", "/repo"],
                None,
                Action::EngineHostCheckout(PathBuf::from("/repo")),
            ),
            (
                &["--engine-host", "--checkout", "/repo", "--user-data-dir=d"],
                Some("d"),
                Action::EngineHostCheckout(PathBuf::from("/repo")),
            ),
        ];
        for (args, user_data_dir, action) in table {
            assert_eq!(
                run(args),
                Decision {
                    user_data_dir: user_data_dir.map(str::to_string),
                    action,
                },
                "{args:?}"
            );
        }
    }

    #[test]
    fn dispatch_engine_host_needs_one_target() {
        assert_usage(
            &["--engine-host"],
            "bongos-headless engine host: --engine-host needs a project id or --checkout",
        );
        assert_usage(
            &["--engine-host", "p1", "--checkout", "/repo"],
            "bongos-headless engine host: give a project id or --checkout, not both",
        );
        assert_usage(
            &["--engine-host", "p1", "--probe", "--read", "status"],
            "error: the argument '--read' cannot be used with '--probe'",
        );
        assert_usage(
            &["--probe"],
            "error: the argument '--probe' requires '--engine-host'",
        );
    }

    #[test]
    fn dispatch_unknown_flags_and_words_print_the_usage() {
        assert_usage(
            &["--frobnicate"],
            "bongos-headless: unknown command `--frobnicate`",
        );
        assert_usage(
            &["frobnicate", "x"],
            "bongos-headless: unknown command `frobnicate`",
        );
        assert_usage(
            &["--version", "run"],
            "bongos-headless: unknown command `--version`",
        );
        assert_usage(
            &["--engine-host", "p1", "--version"],
            "bongos-headless: unknown command `--engine-host`",
        );
        assert_usage(&["Lanes"], "bongos-headless: unknown command `Lanes`");
    }

    /// The headless binary has no window for an agent to drive, so it never starts attachable:
    /// `--agent-attach` is an unknown command, alone or before another.
    #[test]
    fn dispatch_rejects_agent_attach() {
        assert_usage(
            &["--agent-attach"],
            "bongos-headless: unknown command `--agent-attach`",
        );
        assert_usage(
            &["--agent-attach", "run"],
            "bongos-headless: unknown command `--agent-attach`",
        );
    }

    /// The re-entry modes run before dispatch (see `main`): the tool-call hook and the sandbox
    /// bridge by their own crates, `--askpass` by its socket, the rest by `reentry::classify`.
    #[test]
    fn reentry_flags_are_taken_before_dispatch() {
        let argv = |args: &[&str]| -> Vec<String> {
            std::iter::once(PROGRAM)
                .chain(args.iter().copied())
                .map(str::to_string)
                .collect()
        };
        #[cfg(not(target_os = "windows"))]
        for args in [
            &["--chat-report", "state"][..],
            &["--slack", "post", "x"],
            &["--mcp-bridge"],
        ] {
            assert!(
                !matches!(
                    reentry::classify(&argv(args)),
                    None | Some(Reentry::EngineHost(_))
                ),
                "{args:?}"
            );
        }
        assert_eq!(
            reentry::classify(&argv(&["--watcher-host", "p1"])),
            Some(Reentry::WatcherHost("p1".to_string()))
        );
        for args in [&["--askpass", "/s/socket"][..], &["--askpass=/s/socket"]] {
            assert_eq!(
                reentry::askpass_socket(&argv(args)).as_deref(),
                Some("/s/socket"),
                "{args:?}"
            );
        }
        assert_eq!(bongos_unattended_model::hook::HOOK_FLAG, "--policy-hook");
        assert_eq!(
            bongos_workflow::work_ahead_hook::HOOK_FLAG,
            "--work-ahead-hook"
        );
    }

    #[test]
    fn usage_lists_every_word_and_no_reentry_flag() {
        let text = usage("problem");
        for word in WORDS {
            assert!(text.contains(word), "{word}: {text}");
        }
        for flag in REENTRY_FLAGS {
            assert!(!text.contains(flag), "{flag}: {text}");
        }
        assert!(!text.contains("not available"), "{text}");
    }
}
