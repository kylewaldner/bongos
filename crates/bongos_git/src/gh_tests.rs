use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bongos_redact::SecretValue;

use super::{
    Credentials, GhClass, GhClasses, GhCommand, GhPolicy, GhRunError, PHRASES, TOKEN_VARIABLES,
    classify,
};
use crate::{EnvPolicy, GitCommand, run_blocking};

use GhClass::{
    AssignRefused, Forbidden, LoggedOut, Missing, NotFound, Offline, RateLimited, ServerError,
};

/// A future that resolves long after any healthy run ends, so a stalled child fails the test
/// instead of hanging it. It decides nothing in a passing run.
fn hang_guard() -> impl std::future::Future<Output = ()> {
    let (sender, receiver) = futures::channel::oneshot::channel::<()>();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(120));
        sender.send(()).ok();
    });
    async move {
        receiver.await.ok();
    }
}

/// The generous timeout of a blocking run that must end by itself.
const HANG_GUARD: Duration = Duration::from_secs(120);

/// Writes an executable shell script named `name` in `directory`, standing in for `gh`.
#[cfg(unix)]
fn fake_gh(directory: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let path = directory.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// The `NAME=value` lines `env` wrote to `path`.
fn environment_in(path: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

/// A stand-in `gh` that writes its environment to the file `$OUT` names, with the four token
/// variables a parent would have set.
#[cfg(unix)]
fn env_recorder(
    directory: &Path,
    policy: &'static GhPolicy,
    credentials: Credentials,
) -> (GhCommand, PathBuf) {
    let script = fake_gh(directory, "gh", "env > \"$OUT\"");
    let out = directory.join("env.txt");
    let mut command = GhCommand::new(&script, policy, credentials);
    command.env("OUT", &out);
    for name in TOKEN_VARIABLES {
        command.env(name, format!("parent-{name}"));
    }
    (command, out)
}

fn classes(classes: &[GhClass]) -> GhClasses {
    classes.iter().copied().collect()
}

#[test]
fn every_phrase_of_the_one_table_gives_its_classes() {
    let rows: &[(&str, &[GhClass])] = &[
        ("exec: \"gh\": executable file not found", &[NotFound]),
        ("sh: gh: command not found", &[NotFound]),
        ("open x: No such file or directory", &[]),
        ("API rate limit exceeded for user", &[RateLimited]),
        ("You have exceeded a secondary rate limit", &[RateLimited]),
        ("rate limit exceeded", &[RateLimited]),
        ("HTTP 429: Too Many Requests", &[RateLimited]),
        ("triggered an abuse detection mechanism", &[RateLimited]),
        (
            "To get started with GitHub CLI, please run: gh auth login",
            &[LoggedOut],
        ),
        ("You are not logged in to any GitHub hosts", &[LoggedOut]),
        ("Authentication required", &[LoggedOut]),
        ("Bad credentials", &[LoggedOut]),
        ("HTTP 401", &[LoggedOut]),
        ("HTTP 403: Must have admin rights", &[Forbidden]),
        ("Resource not accessible by integration", &[Forbidden]),
        ("could not assign user: 'someone'", &[AssignRefused]),
        ("HTTP 404", &[NotFound]),
        ("Not Found", &[NotFound]),
        (
            "GraphQL: Could not resolve to a Repository with the name 'o/r'.",
            &[NotFound],
        ),
        ("could not resolve host: api.github.com", &[Offline]),
        ("dial tcp 140.82.112.6:443: connect", &[Offline]),
        ("context deadline: timeout", &[Offline]),
        ("operation timed out", &[Offline]),
        ("connect: connection refused", &[Offline]),
        ("connect: network is unreachable", &[Offline]),
        ("connect: no route to host", &[Offline]),
        ("net/http: TLS handshake failed", &[Offline]),
        ("read: connection reset by peer", &[Offline]),
        ("Temporary failure in name resolution", &[Offline]),
        ("error connecting to api.github.com", &[Offline]),
        ("lookup api.github.com: no such host", &[Offline]),
        ("read tcp: i/o timeout", &[Offline]),
        ("HTTP 500: Internal Server Error", &[ServerError]),
        ("HTTP 502: Bad Gateway", &[ServerError]),
        ("HTTP 503: Service Unavailable", &[ServerError]),
        ("HTTP 504: Gateway Time-out", &[ServerError]),
        ("upstream answered: bad gateway", &[ServerError]),
        ("the service unavailable page", &[ServerError]),
        ("gateway time-out from the proxy", &[ServerError]),
        ("You are not logged in; HTTP 404", &[LoggedOut, NotFound]),
        ("lookup x: no such host (Not Found)", &[NotFound, Offline]),
        (
            "could not assign user: 'someone' not found",
            &[AssignRefused, NotFound],
        ),
        (
            "API rate limit exceeded (HTTP 403)",
            &[RateLimited, Forbidden],
        ),
        ("something else went wrong", &[]),
    ];
    for (_, phrase) in PHRASES {
        assert!(
            rows.iter()
                .any(|(text, _)| text.to_lowercase().contains(phrase)),
            "no row holds the phrase {phrase:?}"
        );
    }
    for (text, expected) in rows {
        let failure = classify(Some(1), text);
        assert_eq!(failure.classes, classes(expected), "{text:?}");
        assert_eq!(failure.exit, Some(1));
        assert_eq!(failure.stderr, *text);
        for class in GhClass::ALL {
            assert_eq!(failure.has(class), expected.contains(&class), "{text:?}");
        }
    }
}

#[test]
fn a_server_error_is_not_offline() {
    for text in [
        "gh: Server Error (HTTP 500)",
        "HTTP 502: Bad Gateway (https://api.github.com/graphql)",
        "HTTP 503: Service Unavailable",
    ] {
        let failure = classify(Some(1), text);
        assert!(failure.has(ServerError), "{text:?}");
        assert!(!failure.has(Offline), "{text:?}");
    }
}

#[test]
fn exit_127_is_missing_only_with_no_text_or_a_not_found_text() {
    let rows: &[(Option<i32>, &str, &[GhClass])] = &[
        (Some(127), "", &[Missing]),
        (Some(127), "  \n", &[Missing]),
        (Some(127), "sh: gh: command not found", &[Missing, NotFound]),
        (
            Some(127),
            "exec: \"gh\": executable file not found in $PATH",
            &[Missing, NotFound],
        ),
        (Some(127), "/bin/gh: No such file or directory", &[Missing]),
        (Some(127), "something else", &[]),
        (Some(1), "", &[]),
        (Some(1), "No such file or directory", &[]),
        (None, "", &[]),
        (None, "command not found", &[NotFound]),
    ];
    for (exit, text, expected) in rows {
        let failure = classify(*exit, text);
        assert_eq!(failure.classes, classes(expected), "{exit:?} {text:?}");
        assert_eq!(failure.exit, *exit);
    }
}

#[test]
fn a_rate_limit_carries_its_absolute_reset_time() {
    let rows: &[(&str, Option<u64>)] = &[
        (
            "gh: API rate limit exceeded for user (HTTP 403)\nx-ratelimit-reset: 1766000000\n",
            Some(1766000000),
        ),
        (
            "secondary rate limit; reset at 1766000123",
            Some(1766000123),
        ),
        ("Rate limit exceeded, Resets At  42", Some(42)),
        ("You have exceeded a secondary rate limit", None),
        ("API rate limit exceeded; try again in 60 seconds", None),
        ("API rate limit exceeded; x-ratelimit-reset: soon", None),
        // A reset time outside a rate limit is not read.
        ("HTTP 404\nx-ratelimit-reset: 1766000000", None),
    ];
    for (text, expected) in rows {
        assert_eq!(classify(Some(1), text).resets_at(), *expected, "{text:?}");
    }
}

#[cfg(unix)]
#[test]
fn cli_login_leaves_a_parent_token_alone() {
    let dir = tempfile::tempdir().unwrap();
    let (command, out) = env_recorder(dir.path(), &GhPolicy::PLAIN, Credentials::CliLogin);
    run_blocking(command.run(hang_guard())).unwrap();
    let environment = environment_in(&out);
    for name in TOKEN_VARIABLES {
        assert_eq!(
            environment.get(name),
            Some(&format!("parent-{name}")),
            "{name}"
        );
    }
    assert_eq!(format!("{:?}", Credentials::CliLogin), "CliLogin");
}

#[cfg(unix)]
#[test]
fn a_token_strips_the_four_variables_and_sets_one() {
    let dir = tempfile::tempdir().unwrap();
    let token = "child-token-value";
    let credentials = Credentials::Token(SecretValue::new(token));
    assert_eq!(format!("{credentials:?}"), "Token");
    let (command, out) = env_recorder(dir.path(), &GhPolicy::FORGE, credentials);
    assert!(!format!("{command:?}").contains(token));
    command.run_sync(HANG_GUARD).unwrap();
    let environment = environment_in(&out);
    assert_eq!(environment.get("GH_TOKEN").map(String::as_str), Some(token));
    for name in &TOKEN_VARIABLES[1..] {
        assert!(!environment.contains_key(*name), "{name} reached the child");
    }
    for (name, value) in GhPolicy::FORGE.sets() {
        assert_eq!(environment.get(*name).map(String::as_str), Some(*value));
    }
}

#[cfg(unix)]
#[test]
fn no_token_strips_the_four_variables() {
    let dir = tempfile::tempdir().unwrap();
    let (command, out) = env_recorder(dir.path(), &GhPolicy::PLAIN, Credentials::NoToken);
    assert_eq!(format!("{:?}", Credentials::NoToken), "NoToken");
    run_blocking(command.run(hang_guard())).unwrap();
    let environment = environment_in(&out);
    for name in TOKEN_VARIABLES {
        assert!(!environment.contains_key(name), "{name} reached the child");
    }
}

#[cfg(unix)]
#[test]
fn review_pins_the_host_after_a_leading_api_and_drops_gh_host() {
    let dir = tempfile::tempdir().unwrap();
    let script = fake_gh(
        dir.path(),
        "gh",
        "env > \"$OUT\"\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done > \"$OUT.args\"",
    );
    let out = dir.path().join("env.txt");
    let args_out = dir.path().join("env.txt.args");
    let run = |policy: &'static GhPolicy, args: &[&str]| {
        let mut command = GhCommand::new(&script, policy, Credentials::CliLogin);
        command
            .env("OUT", &out)
            .env("GH_HOST", "elsewhere.example")
            .args(args);
        command.run_sync(HANG_GUARD).unwrap();
        let args = std::fs::read_to_string(&args_out).unwrap();
        (
            args.lines().map(str::to_string).collect::<Vec<_>>(),
            environment_in(&out),
        )
    };

    let (args, environment) = run(&GhPolicy::REVIEW, &["api", "repos/o/r"]);
    assert_eq!(args, ["api", "--hostname", "github.com", "repos/o/r"]);
    assert!(!environment.contains_key("GH_HOST"));

    let (args, environment) = run(&GhPolicy::REVIEW, &["pr", "view", "api"]);
    assert_eq!(args, ["pr", "view", "api"]);
    assert!(!environment.contains_key("GH_HOST"));

    let (args, environment) = run(&GhPolicy::PLAIN, &["api", "repos/o/r"]);
    assert_eq!(args, ["api", "repos/o/r"]);
    assert_eq!(
        environment.get("GH_HOST").map(String::as_str),
        Some("elsewhere.example")
    );
}

#[cfg(unix)]
#[test]
fn a_token_in_stderr_stdout_and_a_spawn_error_reads_redacted() {
    let dir = tempfile::tempdir().unwrap();
    let token = "tok-SEKRIT-value";
    let credentials = || Credentials::Token(SecretValue::new(token));

    let failing = fake_gh(
        dir.path(),
        "gh-fails",
        "echo \"bad credentials for $GH_TOKEN\" >&2\nexit 4",
    );
    let command = GhCommand::new(&failing, &GhPolicy::FORGE, credentials());
    let Err(GhRunError::Failed(failure)) = command.run_sync(HANG_GUARD) else {
        panic!("the run did not fail");
    };
    assert_eq!(failure.exit, Some(4));
    assert!(failure.has(LoggedOut));
    assert_eq!(failure.stderr.trim(), "bad credentials for <redacted>");
    assert!(!GhRunError::Failed(failure).to_string().contains(token));

    let echoing = fake_gh(dir.path(), "gh-echoes", "echo \"$GH_TOKEN\"");
    let command = GhCommand::new(&echoing, &GhPolicy::FORGE, credentials());
    assert_eq!(
        run_blocking(command.run(hang_guard())).unwrap().trim(),
        "<redacted>"
    );

    let missing = dir.path().join(token).join("gh");
    let command = GhCommand::new(&missing, &GhPolicy::FORGE, credentials());
    let errors = [
        run_blocking(command.run(hang_guard())).unwrap_err(),
        command.run_sync(HANG_GUARD).unwrap_err(),
    ];
    for error in errors {
        let GhRunError::Spawn(spawn) = &error else {
            panic!("not a spawn error: {error:?}");
        };
        assert_eq!(spawn.kind(), std::io::ErrorKind::NotFound);
        let text = error.to_string();
        assert!(text.contains("<redacted>"), "{text}");
        assert!(!text.contains(token), "{text}");
    }
}

/// The pids of this process's children, reaped or not, whose command name is `name`.
#[cfg(target_os = "linux")]
fn children_named(name: &str) -> Vec<u32> {
    let me = std::process::id();
    std::fs::read_dir("/proc")
        .unwrap()
        .filter_map(|entry| {
            let pid: u32 = entry.ok()?.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            let (head, tail) = stat.rsplit_once(')')?;
            let (_, comm) = head.split_once('(')?;
            let parent: u32 = tail.split_whitespace().nth(1)?.parse().ok()?;
            (parent == me && comm == name).then_some(pid)
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn a_zero_timeout_over_a_child_waiting_on_a_fifo_times_out_and_reaps_it() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("fifo");
    let mut mkfifo = GitCommand::new("mkfifo", &EnvPolicy::PLAIN);
    mkfifo.arg(&fifo);
    mkfifo.run_blocking().unwrap();
    let pid_file = dir.path().join("pid");
    // Nothing ever writes the fifo, so the child would wait on it forever.
    let name = "gh-fifo-wait";
    let script = fake_gh(
        dir.path(),
        name,
        "echo $$ > \"$PID_FILE\"\nread line < \"$FIFO\"",
    );
    let mut command = GhCommand::new(&script, &GhPolicy::FORGE, Credentials::NoToken);
    command.env("PID_FILE", &pid_file).env("FIFO", &fifo);
    let error = command.run_sync(Duration::ZERO).unwrap_err();
    assert!(matches!(error, GhRunError::TimedOut), "{error:?}");
    assert_eq!(error.to_string(), "timed out; the gh process was stopped");
    // The error is returned only after the killed child was waited on, so no child of this
    // process, running or a zombie, is left.
    assert_eq!(children_named(name), Vec::<u32>::new());
    if let Some(pid) = std::fs::read_to_string(&pid_file)
        .ok()
        .and_then(|text| text.trim().parse::<u32>().ok())
    {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, tail)| tail.split_whitespace().nth(1)?.parse::<u32>().ok());
        assert_ne!(parent, Some(std::process::id()), "the child {pid} is left");
    }
}
