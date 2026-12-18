//! `github dispatch --project <checkout> [--report]`: one dispatcher pass in the foreground. The
//! pass runs in the engine host of the checkout (`github dispatch` of the host command): this
//! process attaches to a live writer, or starts a host and stops it once the pass answered.

use serde_json::json;

use super::{
    Command, EXIT_USAGE, Env, NoWriter, Outcome, ProjectRef, extension, run_command, start_failed,
};

/// How long a pass waits for the host it started to exit.
const HOST_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Runs one pass for `project` with the arguments after `dispatch`.
pub(super) fn run(project: &ProjectRef, args: &[String], env: &dyn Env) -> Outcome {
    let mut report = false;
    for arg in args {
        match arg.as_str() {
            "--report" => report = true,
            other => {
                return Outcome::fail(
                    EXIT_USAGE,
                    format!("github dispatch: unknown argument {other}; try --report"),
                );
            }
        }
    }
    in_host(project, "dispatch", json!({ "report": report }), env)
}

/// Sends the `github <verb>` host command with `payload` to the engine host of `project`: a live
/// writer that is not a window serves it; otherwise this process starts a host (handed over from
/// a window writer) and stops it once the command answered.
pub(super) fn in_host(
    project: &ProjectRef,
    verb: &'static str,
    payload: serde_json::Value,
    env: &dyn Env,
) -> Outcome {
    let started = match env.writer(project) {
        Some(writer) if !writer.window => false,
        writer => {
            let hand_over = writer.is_some();
            if let Err(failure) =
                env.start_host(project, &format!("bongos github {verb}"), hand_over)
            {
                return start_failed(&failure);
            }
            true
        }
    };
    let mut command = extension("github", verb, payload);
    if let Command::Extension { no_writer, .. } = &mut command {
        *no_writer = NoWriter::Refuse;
    }
    let outcome = run_command(project, command, env);
    if started {
        // The host this pass started is gone before it returns, so a next pass never reaches a
        // host that is stopping.
        let stopped = run_command(project, Command::HostStop { now: false }, env);
        let gone = stopped.code == 0 && env.wait_writer_gone(project, HOST_EXIT_WAIT);
        if !gone && outcome.code == 0 {
            return Outcome {
                code: if stopped.code == 0 { 1 } else { stopped.code },
                stdout: outcome.stdout,
                stderr: format!(
                    "github {verb}: the engine host could not be stopped: {}",
                    stopped.stderr
                ),
            };
        }
    }
    outcome
}
