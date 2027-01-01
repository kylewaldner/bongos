//! The modes this executable is started in by an agent, a hook or another bongos instead of by a
//! person: `--chat-report`, `--slack`, `--mcp-bridge`, `--engine-host` and `--watcher-host`. They
//! are told apart from the command line alone ([`classify`]) and run before any settings, logging,
//! database or UI work; a process that is none of them goes on to start as the app.
//!
//! The command line is read here as the app's own argument parser reads it for these flags (the
//! app still parses every flag, so it rejects a bad combination first and prints `--help`): the
//! three flags that take every word after them, the optional project id of `--engine-host`, and
//! the flags that need or exclude each other.

use std::path::PathBuf;
use std::process;

use bongos_confine::protected::ProtectedLocations;
use bongos_engine_protocol::exit::ExitClass;
use bongos_shell_env::StartEnv;

use crate::engine_host::{self, Mode};
use crate::watcher_host;

/// The re-entry mode a command line asks for, with its arguments.
#[derive(Debug, PartialEq, Eq)]
pub enum Reentry {
    /// `--chat-report <mode> ...`: the words after the flag.
    #[cfg(not(target_os = "windows"))]
    ChatReport(Vec<String>),
    /// `--slack <op> ...`: the words after the flag.
    #[cfg(not(target_os = "windows"))]
    Slack(Vec<String>),
    /// `--mcp-bridge`, with its `--user-data-dir` if given.
    #[cfg(not(target_os = "windows"))]
    McpBridge {
        user_data_dir: Option<String>,
    },
    EngineHost(EngineHostRequest),
    /// `--watcher-host <project id>`.
    WatcherHost(String),
    /// Flags that cannot be given together; the process exits 2 with this message.
    Usage(String),
}

/// What `--engine-host` was given.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct EngineHostRequest {
    /// The project id after the flag, if any.
    pub project_id: Option<String>,
    pub checkout: Option<PathBuf>,
    /// `--read`: the read mode's name, then its arguments.
    pub read: Option<Vec<String>>,
    pub probe: bool,
    pub user_data_dir: Option<String>,
}

#[derive(Default)]
struct Parsed {
    chat_report: Option<Vec<String>>,
    slack: Option<Vec<String>>,
    mcp_bridge: bool,
    user_data_dir: Option<String>,
    engine_host: Option<Option<String>>,
    checkout: Option<PathBuf>,
    watcher_host: Option<String>,
    probe: bool,
    read: Option<Vec<String>>,
    askpass: bool,
    askpass_socket: Option<String>,
    version: bool,
    printenv: bool,
    dump_all_actions: bool,
}

fn parse(argv: &[String]) -> Parsed {
    let mut parsed = Parsed::default();
    let mut index = 1;
    while index < argv.len() {
        let argument = argv[index].as_str();
        index += 1;
        if argument == "--" {
            break;
        }
        let (name, inline) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name, Some(value.to_string())),
            _ => (argument, None),
        };
        let value = |index: &mut usize| -> Option<String> {
            inline.clone().or_else(|| {
                let next = argv.get(*index).cloned();
                if next.is_some() {
                    *index += 1;
                }
                next
            })
        };
        match name {
            "--chat-report" | "--slack" | "--read" => {
                let mut words: Vec<String> = inline.into_iter().collect();
                words.extend(argv[index..].iter().cloned());
                index = argv.len();
                if words.is_empty() {
                    continue;
                }
                match name {
                    "--chat-report" => parsed.chat_report = Some(words),
                    "--slack" => parsed.slack = Some(words),
                    _ => parsed.read = Some(words),
                }
            }
            "--mcp-bridge" => parsed.mcp_bridge = true,
            "--user-data-dir" => parsed.user_data_dir = value(&mut index),
            "--engine-host" => {
                let project_id = inline.clone().or_else(|| {
                    let next = argv.get(index).filter(|next| !next.starts_with('-'))?;
                    index += 1;
                    Some(next.clone())
                });
                parsed.engine_host = Some(project_id);
            }
            "--checkout" => parsed.checkout = value(&mut index).map(PathBuf::from),
            "--watcher-host" => parsed.watcher_host = value(&mut index),
            "--probe" => parsed.probe = true,
            "--askpass" => {
                parsed.askpass = true;
                parsed.askpass_socket = value(&mut index);
            }
            "--diff" => index = (index + 2).min(argv.len()),
            "--version" => parsed.version = true,
            "--printenv" => parsed.printenv = true,
            "--dump-all-actions" => parsed.dump_all_actions = true,
            _ => {}
        }
    }
    parsed
}

/// The re-entry mode the command line `argv` (its first element is the program) asks for, or
/// `None` when the process is to start as the app. `--askpass`, `--version`, `--printenv` and
/// `--dump-all-actions` are the app's own early exits and keep the start for the app, as they do
/// before the engine host and the watcher host.
pub fn classify(argv: &[String]) -> Option<Reentry> {
    let parsed = parse(argv);
    if parsed.askpass {
        return None;
    }
    #[cfg(not(target_os = "windows"))]
    {
        if let Some(words) = parsed.chat_report {
            return Some(Reentry::ChatReport(words));
        }
        if let Some(words) = parsed.slack {
            return Some(Reentry::Slack(words));
        }
        if parsed.mcp_bridge {
            return Some(Reentry::McpBridge {
                user_data_dir: parsed.user_data_dir,
            });
        }
    }
    if parsed.version || parsed.printenv || parsed.dump_all_actions {
        return None;
    }
    match parsed.engine_host {
        Some(project_id) => {
            if parsed.watcher_host.is_some() {
                return Some(usage("--watcher-host", "--engine-host"));
            }
            if parsed.checkout.is_some() && parsed.probe {
                return Some(usage("--checkout", "--probe"));
            }
            if parsed.checkout.is_some() && parsed.read.is_some() {
                return Some(usage("--checkout", "--read"));
            }
            if parsed.read.is_some() && parsed.probe {
                return Some(usage("--read", "--probe"));
            }
            Some(Reentry::EngineHost(EngineHostRequest {
                project_id,
                checkout: parsed.checkout,
                read: parsed.read,
                probe: parsed.probe,
                user_data_dir: parsed.user_data_dir,
            }))
        }
        None => {
            let needs_engine_host = [
                ("--checkout", parsed.checkout.is_some()),
                ("--probe", parsed.probe),
                ("--read", parsed.read.is_some()),
            ]
            .into_iter()
            .find_map(|(flag, given)| given.then_some(flag));
            if let Some(flag) = needs_engine_host {
                return Some(Reentry::Usage(format!(
                    "the argument '{flag}' requires '--engine-host'"
                )));
            }
            parsed.watcher_host.map(Reentry::WatcherHost)
        }
    }
}

/// The socket of `--askpass <socket>` (or `--askpass=<socket>`), read from `argv` (its first
/// element is the program) as [`classify`] reads it. The app reads it with its own argument
/// parser; a program without one (`bongos-headless`) starts its askpass mode from this.
pub fn askpass_socket(argv: &[String]) -> Option<String> {
    parse(argv).askpass_socket
}

fn usage(flag: &str, other: &str) -> Reentry {
    Reentry::Usage(format!(
        "the argument '{flag}' cannot be used with '{other}'"
    ))
}

fn argv() -> Vec<String> {
    std::env::args_os()
        .map(|argument| argument.to_string_lossy().into_owned())
        .collect()
}

/// Runs the re-entry mode this process was started in and exits, except for `--watcher-host` (see
/// [`run_watcher_host_if_invoked`]); returns when the process is neither. Call right after the
/// app's argument parsing and its `--askpass` start, and before the app opens any settings,
/// logging, database or window. `start_env` is the environment the process was started with,
/// which the engine host's shell environment service starts from.
pub fn run_if_invoked(start_env: &StartEnv) {
    let Some(reentry) = classify(&argv()) else {
        return;
    };
    match reentry {
        #[cfg(not(target_os = "windows"))]
        Reentry::ChatReport(words) => {
            if let Some((mode, rest)) = words.split_first() {
                bongos_chat_model::channel::client::main(mode, rest);
            }
            process::exit(ExitClass::Done.code());
        }
        #[cfg(not(target_os = "windows"))]
        Reentry::Slack(words) => process::exit(slack_bridge(&words)),
        #[cfg(not(target_os = "windows"))]
        Reentry::McpBridge { user_data_dir } => {
            let data_dir_override =
                bongos_server_model::data_dir_override(user_data_dir.as_deref());
            let custom = data_dir_override.is_some();
            if let Some(dir) = &data_dir_override {
                paths::set_custom_data_dir(dir);
            }
            process::exit(bongos_mcp_model::bridge::main(
                paths::data_dir().clone(),
                custom,
            ));
        }
        Reentry::EngineHost(request) => run_engine_host(request, start_env.clone()),
        Reentry::WatcherHost(_) => {}
        Reentry::Usage(message) => usage_exit(&message),
    }
}

/// Runs the watcher host when this process was started as one and never returns; returns
/// otherwise. Call where the app has done its early exits (`--version` and the like). The
/// watcher scripts are kept from `protected`, the locations `bongos_approvals::init` registered.
pub fn run_watcher_host_if_invoked(protected: ProtectedLocations) {
    if let Some(Reentry::WatcherHost(project_id)) = classify(&argv()) {
        watcher_host::run(project_id, protected);
    }
}

fn usage_exit(message: &str) -> ! {
    eprintln!("error: {message}");
    process::exit(ExitClass::Usage.code())
}

/// The engine host never opens a window and is not the app's single instance.
fn run_engine_host(request: EngineHostRequest, start_env: StartEnv) -> ! {
    let program = paths::APP_NAME_LOWERCASE;
    // The data directory and the registries that live in it, as the app opens them before it
    // starts anything, so a headless host verifies windows' approvals and confines its jobs.
    let data_dir_override =
        bongos_server_model::data_dir_override(request.user_data_dir.as_deref());
    if let Some(dir) = &data_dir_override {
        paths::set_custom_data_dir(dir);
    }
    let custom_data_dir = data_dir_override.is_some();
    bongos_confine::init();
    let project_hooks = std::sync::Arc::new(bongos_project_repo::ProjectHooks::new());
    bongos_approvals::init(&project_hooks);

    let project_id = match (request.project_id, request.checkout) {
        (None, Some(checkout)) => {
            engine_host::run_checkout(program, checkout, custom_data_dir, project_hooks, start_env)
        }
        (Some(project_id), None) => project_id,
        (Some(_), Some(_)) => {
            eprintln!("{program} engine host: give a project id or --checkout, not both");
            process::exit(ExitClass::Usage.code());
        }
        (None, None) => {
            eprintln!("{program} engine host: --engine-host needs a project id or --checkout");
            process::exit(ExitClass::Usage.code());
        }
    };
    let mode = match request.read {
        Some(words) => Mode::Read(words),
        None if request.probe => Mode::Probe,
        None => Mode::Host,
    };
    engine_host::run(
        program,
        project_id,
        mode,
        custom_data_dir,
        project_hooks,
        start_env,
    )
}

/// `--slack <op> ...`: sends the operation to the bongos that runs this chat, prints the answer
/// and returns the exit status.
#[cfg(not(target_os = "windows"))]
fn slack_bridge(words: &[String]) -> i32 {
    use bongos_chat_model::channel::report::ReplyError;
    use bongos_chat_model::channel::request::{self, REPLY_WAIT, SendError};
    use bongos_slack_model::bridge;

    let (output, status) =
        bridge::run_client(words, &|path| std::fs::read_to_string(path), &|body| {
            request::send(
                &|name| std::env::var(name).ok(),
                bridge::KIND,
                body,
                REPLY_WAIT,
            )
            .map_err(|error| match error {
                SendError::NoChannel => {
                    "Not in a bongos chat: the chat channel is not in the environment".to_string()
                }
                SendError::Refused(ReplyError::UnknownRequest) => {
                    "Slack is off in this bongos (slack.enabled)".to_string()
                }
                error => format!("Could not reach bongos: {error}"),
            })
        });
    if status == 0 {
        println!("{output}");
    } else {
        eprintln!("{output}");
    }
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(argv: &[&str]) -> Vec<String> {
        argv.iter().map(|word| word.to_string()).collect()
    }

    fn engine_host(request: EngineHostRequest) -> Option<Reentry> {
        Some(Reentry::EngineHost(request))
    }

    #[test]
    fn test_classify_reaches_each_handler() {
        #[cfg(not(target_os = "windows"))]
        {
            assert_eq!(
                classify(&words(&["bongos", "--slack", "post", "x"])),
                Some(Reentry::Slack(words(&["post", "x"])))
            );
            assert_eq!(
                classify(&words(&["bongos", "--chat-report", "state", "--idle"])),
                Some(Reentry::ChatReport(words(&["state", "--idle"])))
            );
            assert_eq!(
                classify(&words(&["bongos", "--mcp-bridge", "--user-data-dir", "d"])),
                Some(Reentry::McpBridge {
                    user_data_dir: Some("d".to_string())
                })
            );
            assert_eq!(
                classify(&words(&["bongos", "--mcp-bridge"])),
                Some(Reentry::McpBridge {
                    user_data_dir: None
                })
            );
        }
        assert_eq!(
            classify(&words(&["bongos", "--engine-host", "p1"])),
            engine_host(EngineHostRequest {
                project_id: Some("p1".to_string()),
                ..Default::default()
            })
        );
        assert_eq!(
            classify(&words(&[
                "bongos",
                "--user-data-dir",
                "d",
                "--engine-host",
                "--checkout",
                "/repo"
            ])),
            engine_host(EngineHostRequest {
                checkout: Some(PathBuf::from("/repo")),
                user_data_dir: Some("d".to_string()),
                ..Default::default()
            })
        );
        assert_eq!(
            classify(&words(&["bongos", "--engine-host", "p1", "--probe"])),
            engine_host(EngineHostRequest {
                project_id: Some("p1".to_string()),
                probe: true,
                ..Default::default()
            })
        );
        assert_eq!(
            classify(&words(&[
                "bongos",
                "--engine-host",
                "p1",
                "--read",
                "status",
                "--json"
            ])),
            engine_host(EngineHostRequest {
                project_id: Some("p1".to_string()),
                read: Some(words(&["status", "--json"])),
                ..Default::default()
            })
        );
        assert_eq!(
            classify(&words(&["bongos", "--watcher-host", "p1"])),
            Some(Reentry::WatcherHost("p1".to_string()))
        );
    }

    #[test]
    fn test_classify_leaves_every_other_start_to_the_app() {
        for argv in [
            &["bongos"][..],
            &[][..],
            &["bongos", "/some/path"],
            &["bongos", "--version"],
            &["bongos", "--printenv"],
            &["bongos", "--askpass", "socket", "--engine-host", "p1"],
            &["bongos", "--engine-host", "p1", "--version"],
            &["bongos", "--user-data-dir", "d", "a.rs"],
        ] {
            assert_eq!(classify(&words(argv)), None, "{argv:?}");
        }
    }

    #[test]
    fn test_askpass_socket_reads_both_spellings() {
        for (argv, socket) in [
            (&["bongos", "--askpass", "/s/socket"][..], Some("/s/socket")),
            (&["bongos", "--askpass=/s/socket"], Some("/s/socket")),
            (&["bongos", "--askpass"], None),
            (&["bongos", "--engine-host", "p1"], None),
            (&["bongos", "--", "--askpass", "/s/socket"], None),
        ] {
            assert_eq!(askpass_socket(&words(argv)).as_deref(), socket, "{argv:?}");
        }
    }

    #[test]
    fn test_classify_rejects_flags_that_exclude_or_need_each_other() {
        for argv in [
            &["bongos", "--engine-host", "--checkout", "c", "--probe"][..],
            &["bongos", "--engine-host", "--checkout", "c", "--read", "m"],
            &["bongos", "--engine-host", "p", "--probe", "--read", "m"],
            &["bongos", "--engine-host", "p", "--watcher-host", "p"],
            &["bongos", "--probe"],
            &["bongos", "--checkout", "c"],
        ] {
            assert!(
                matches!(classify(&words(argv)), Some(Reentry::Usage(_))),
                "{argv:?}"
            );
        }
    }
}
