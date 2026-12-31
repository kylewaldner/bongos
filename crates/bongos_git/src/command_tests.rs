use std::io;
use std::path::Path;

use bongos_redact::SecretValue;

use crate::env::{EnvPolicy, FLOOR, FLOOR_PREFIXES};
use crate::testing::{WORK_VARIABLE, hostile_child, in_hostile_child, passed};
use crate::{GitCommand, GitError, run_blocking};

/// A future that resolves long after any healthy run ends, so a stalled child fails the test
/// instead of hanging it. It decides nothing in a passing run.
fn hang_guard() -> impl std::future::Future<Output = ()> {
    let (sender, receiver) = futures::channel::oneshot::channel::<()>();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(120));
        sender.send(()).ok();
    });
    async move {
        receiver.await.ok();
    }
}

fn git_init(directory: &Path) {
    std::fs::create_dir_all(directory).unwrap();
    let mut command = GitCommand::new("git", &EnvPolicy::PLAIN);
    command
        .current_dir(directory)
        .args(["init", "-q", "-b", "main"]);
    command.run_blocking().unwrap();
}

#[cfg(unix)]
#[test]
fn a_git_child_sees_no_inherited_git_variable_and_sees_the_policy_sets() {
    if in_hostile_child() {
        // The child half: this process really inherited GIT_DIR and the numbered entry.
        assert!(std::env::var_os("GIT_DIR").is_some());
        assert!(std::env::var_os("GIT_CONFIG_KEY_0").is_some());
        let work = std::path::PathBuf::from(std::env::var_os(WORK_VARIABLE).unwrap());
        for policy in EnvPolicy::ALL {
            let mut git = GitCommand::new("git", policy);
            git.current_dir(&work)
                .args(["rev-parse", "--show-toplevel"]);
            let top = git
                .run_blocking()
                .map(|stdout| String::from_utf8_lossy(&stdout).trim().to_string());
            assert_eq!(
                Path::new(&top.unwrap()).canonicalize().unwrap(),
                work.canonicalize().unwrap(),
                "{}",
                policy.name()
            );
            let environment = crate::env_tests::child_environment(&GitCommand::new("env", policy));
            for (name, _) in &environment {
                assert!(
                    !FLOOR.contains(&name.as_str()),
                    "{}: {name} reached the child",
                    policy.name()
                );
                assert!(
                    !FLOOR_PREFIXES.iter().any(|prefix| name.starts_with(prefix)),
                    "{}: {name} reached the child",
                    policy.name()
                );
            }
            for (name, value) in policy.sets() {
                assert!(
                    environment.contains(&(name.to_string(), value.to_string())),
                    "{}: {name}={value} missing",
                    policy.name()
                );
            }
        }
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path().join("work");
    let decoy = dir.path().join("decoy");
    git_init(&work);
    git_init(&decoy);
    let output = hostile_child(
        "command_tests::a_git_child_sees_no_inherited_git_variable_and_sees_the_policy_sets",
        &decoy,
        &work,
    );
    assert!(
        passed(&output),
        "the child run failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(unix)]
#[test]
fn a_mebibyte_of_input_with_a_large_answer_does_not_stall() {
    let input = (0..1024 * 1024)
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    let mut command = GitCommand::new("cat", &EnvPolicy::PLAIN);
    command.stdin(input.clone());
    let output = run_blocking(command.output_until(hang_guard())).unwrap();
    assert!(output.status.success());
    assert!(output.stdout == input, "cat answered other bytes");
}

#[cfg(unix)]
#[test]
fn a_ready_timeout_kills_a_child_waiting_on_its_input() {
    let dir = tempfile::tempdir().unwrap();
    let fifo = dir.path().join("input");
    let mut mkfifo = GitCommand::new("mkfifo", &EnvPolicy::PLAIN);
    mkfifo.arg(&fifo);
    mkfifo.run_blocking().unwrap();
    // Nothing ever writes the fifo, so the child would wait on its stdin forever.
    let mut command = GitCommand::new("sh", &EnvPolicy::PLAIN);
    command.args(["-c", "exec <\"$0\"; read line"]).arg(&fifo);
    let error = run_blocking(command.output_until(futures::future::ready(()))).unwrap_err();
    // The error is returned only after the killed child's exit status was collected.
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    assert_eq!(error.to_string(), "timed out; the git process was stopped");
}

#[test]
fn git_error_texts_are_kept() {
    assert_eq!(
        GitError::GitMissing.to_string(),
        "git is not installed (needed for project repositories); install git and try again"
    );
    assert_eq!(
        GitError::missing_message(),
        GitError::GitMissing.to_string()
    );
    let spawn = GitError::Spawn {
        args: "status --short".to_string(),
        message: "No such file".to_string(),
    };
    assert_eq!(
        spawn.to_string(),
        "running git status --short: No such file"
    );
    let failed = GitError::Failed {
        args: "fetch origin".to_string(),
        stderr: "fatal: no remote".to_string(),
    };
    assert_eq!(
        failed.to_string(),
        "git fetch origin failed: fatal: no remote"
    );
    let refused = GitError::Refused {
        message: "refusing to run git".to_string(),
    };
    assert_eq!(refused.to_string(), "refusing to run git");
}

#[cfg(unix)]
#[test]
fn debug_names_a_secret_variable_but_never_its_value() {
    let mut command = GitCommand::new("env", &EnvPolicy::REVIEW_OBJECTS);
    command
        .args(["-u", "UNUSED"])
        .env("PLAIN_NAME", "plain-value")
        .secret_env("GH_TOKEN", SecretValue::new("ghp_hidden_value_1234"));
    let shown = format!("{command:?}");
    assert!(shown.contains("GH_TOKEN"), "{shown}");
    assert!(shown.contains("PLAIN_NAME"), "{shown}");
    assert!(shown.contains("REVIEW_OBJECTS"), "{shown}");
    assert!(shown.contains("\"-u\""), "{shown}");
    assert!(!shown.contains("ghp_hidden_value_1234"), "{shown}");
    assert!(!shown.contains("plain-value"), "{shown}");
    let environment = crate::env_tests::child_environment(&command);
    assert!(environment.contains(&("GH_TOKEN".to_string(), "ghp_hidden_value_1234".to_string())));
}

#[test]
fn a_missing_binary_is_an_io_error_from_output_and_spawn_from_run() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = GitCommand::new(dir.path().join("no-such-git"), &EnvPolicy::REPOSITORY);
    command.args(["status", "--short"]);
    assert_eq!(command.shown(), "status --short");
    let error = command.output_blocking().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    match command.run_blocking() {
        Err(GitError::Spawn { args, message }) => {
            assert_eq!(args, "status --short");
            assert_eq!(message, error.to_string());
        }
        other => panic!("expected a spawn error, got {other:?}"),
    }
    let text = run_blocking(async { command.text().await });
    assert!(matches!(text, Err(GitError::Spawn { .. })), "{text:?}");
}
