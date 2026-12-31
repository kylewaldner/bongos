//! `github dispatch --project <checkout> [--report]`: one dispatcher pass in the foreground. The
//! pass runs in the engine host of the checkout (`github dispatch` of the host command): this
//! process attaches to a live writer, or starts a host and stops it once the pass answered.
//! `github finish` runs the give-back of a hosted job the same way.

use serde_json::json;

use super::{
    Command, EXIT_DONE, Env, ExitClass, NoWriter, Outcome, ProjectRef, extension, run_command,
    start_failed,
};

/// How long a command waits for the host it started to exit.
const HOST_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Runs one pass for `project` with the arguments after `dispatch`.
pub(super) fn run(project: &ProjectRef, args: &[String], env: &dyn Env) -> Outcome {
    let mut report = false;
    for arg in args {
        match arg.as_str() {
            "--report" => report = true,
            other => {
                return Outcome::fail(
                    ExitClass::Usage,
                    format!("github dispatch: unknown argument {other}; try --report"),
                );
            }
        }
    }
    in_host(
        project,
        env,
        "bongos github dispatch",
        "dispatch",
        json!({ "report": report }),
    )
}

/// `github finish [--kind <kind>] [--class <end class>] [--until <unix seconds>]`: the give-back
/// of the job this workflow ran, the lane workflow's last step. It runs in the engine host of the
/// checkout, a live writer or one it starts (the job's own host has stopped by then): the lane's
/// work is pushed by git, then the claim the engine still holds is released with the note of
/// `--class` (`runner-lost` unless given). It exits non-zero when the claim could not be given
/// back; the claim then stays for the dispatcher's health pass or the slot's next job.
pub(super) fn finish(project: &ProjectRef, args: &[String], env: &dyn Env) -> Outcome {
    let mut payload = json!({ "caller": "finish", "outcome": "runner-lost" });
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let value = |name: &str, value: Option<&String>| {
            value.cloned().ok_or_else(|| {
                Outcome::fail(
                    ExitClass::Usage,
                    format!("github finish: {name} needs a value"),
                )
            })
        };
        match arg.as_str() {
            "--kind" => match value("--kind", args.next()) {
                Ok(kind) => payload["kind"] = json!(kind),
                Err(outcome) => return outcome,
            },
            "--class" => match value("--class", args.next()) {
                Ok(class) if bongos_hosted::finish::parse_class(&class).is_some() => {
                    payload["outcome"] = json!(class)
                }
                Ok(class) => {
                    return Outcome::fail(
                        ExitClass::Usage,
                        format!(
                            "github finish: {class} is not an end class; try job-time-limit, \
                             cancelled, runner-lost or usage-limit"
                        ),
                    );
                }
                Err(outcome) => return outcome,
            },
            "--until" => match value("--until", args.next()).and_then(|until| {
                until.parse::<u64>().map_err(|_| {
                    Outcome::fail(
                        ExitClass::Usage,
                        format!("github finish: --until {until} is not unix seconds"),
                    )
                })
            }) {
                Ok(until) => payload["until"] = json!(until),
                Err(outcome) => return outcome,
            },
            other => {
                return Outcome::fail(
                    ExitClass::Usage,
                    format!(
                        "github finish: unknown argument {other}; try --kind, --class or --until"
                    ),
                );
            }
        }
    }
    in_host(project, env, "bongos github finish", "give-back", payload)
}

/// `github cache-key --profile <profile>`: the engine host of the checkout (a live writer or one
/// this starts) answers what the keys come from ([`bongos_hosted::cache_words::answer_of`]); this
/// process then reads the warm repository's tree and writes the step's outputs with its own
/// environment ([`Env::var`], [`Env::forge`]), since a live host may have been started by another
/// step and hold neither this step's token nor its output file.
///
/// Exits 0 once the host answered, whatever the keys came to (a plan that does not load
/// included). A refusal (the checkout under local authority, taken before this, or the project
/// repository in a transaction), a host that did not start and a reply that is not JSON exit
/// non-zero with nothing written: the step cannot know what it would have written.
pub(super) fn cache_key(project: &ProjectRef, profile: &str, env: &dyn Env) -> Outcome {
    cache_word(
        project,
        "cache-key",
        profile,
        env,
        |forge, answer, env, log| {
            bongos_hosted::cache_words::run_answer(
                forge,
                answer,
                env,
                &bongos_hosted::cache_words::output_delimiter(),
                log,
            )
        },
    )
}

/// `github cache-budget --profile <profile>`: answered like [`cache_key`]; this process then
/// writes `save-<n>` for each keyed cache from the repository's cache usage, with the Actions
/// credential of its own environment. Exits 0 whatever the usage came to.
pub(super) fn cache_budget(project: &ProjectRef, profile: &str, env: &dyn Env) -> Outcome {
    cache_word(
        project,
        "cache-budget",
        profile,
        env,
        |forge, answer, env, log| {
            bongos_hosted::cache_words::run_budget_answer(forge, answer, env, log)
        },
    )
}

/// `github cache-prune --profile <profile>`: answered like [`cache_key`]; this process then
/// deletes the old entries of each keyed cache. Exits 0 whatever the provider answered.
pub(super) fn cache_prune(project: &ProjectRef, profile: &str, env: &dyn Env) -> Outcome {
    cache_word(
        project,
        "cache-prune",
        profile,
        env,
        |forge, answer, env, log| {
            bongos_hosted::cache_words::run_prune_answer(forge, answer, env, log)
        },
    )
}

/// `github cache-place --profile <profile> --index <n>`: answered like [`cache_key`]; this process
/// then makes the folders of the profile's `n`-th keyed cache with its own file system, inside the
/// runner's home and workspace only, and writes `placed=true` to the step's output file when every
/// path is ready. Exits 0 whatever it found.
pub(super) fn cache_place(
    project: &ProjectRef,
    profile: &str,
    index: usize,
    env: &dyn Env,
) -> Outcome {
    cache_word(
        project,
        "cache-place",
        profile,
        env,
        |_forge, answer, env, log| {
            bongos_hosted::cache_place::run_place_answer(
                answer,
                index,
                env,
                &bongos_hosted::cache_place::StdFs,
                log,
            )
        },
    )
}

/// `github cache-fit --profile <profile> --index <n>`: answered like [`cache_key`]; this process
/// then measures the profile's `n`-th keyed cache with its own file system, evicts the oldest
/// entries of the profile's caches to make room with the Actions credential of its own
/// environment, and writes `fit-<n>` to the step's output file. Exits 0 whatever it found.
pub(super) fn cache_fit(
    project: &ProjectRef,
    profile: &str,
    index: usize,
    env: &dyn Env,
) -> Outcome {
    cache_word(
        project,
        "cache-fit",
        profile,
        env,
        |forge, answer, env, log| {
            bongos_hosted::cache_words::run_fit_answer(
                forge,
                answer,
                index,
                env,
                &bongos_hosted::cache_place::StdFs,
                log,
            )
        },
    )
}

fn cache_word(
    project: &ProjectRef,
    verb: &'static str,
    profile: &str,
    env: &dyn Env,
    run: impl FnOnce(
        &dyn bongos_forge::Forge,
        &serde_json::Value,
        &dyn Fn(&str) -> Option<String>,
        &mut dyn FnMut(&str),
    ) -> i32,
) -> Outcome {
    let answered = in_host(
        project,
        env,
        &format!("bongos github {verb}"),
        verb,
        json!({ "profile": profile }),
    );
    if answered.code != EXIT_DONE {
        return answered;
    }
    let Ok(answer) = serde_json::from_str::<serde_json::Value>(answered.stdout.trim()) else {
        return Outcome::fail(
            ExitClass::Protocol,
            format!(
                "github {verb}: the engine host's answer is not JSON; use the same bongos version as the host"
            ),
        );
    };
    let forge = env.forge();
    let mut lines: Vec<String> = Vec::new();
    let code = run(
        forge.as_ref(),
        &answer,
        &|name| env.var(name),
        &mut |line| lines.push(line.to_string()),
    );
    let mut stdout = lines.join("\n");
    if !stdout.is_empty() {
        stdout.push('\n');
    }
    Outcome {
        code,
        stdout,
        stderr: answered.stderr,
    }
}

/// `github warm --profile <profile> --phase checkout|build`: the engine host of the checkout
/// answers what the warm job works from ([`bongos_hosted::warm_job::answer_of`]); this process
/// then runs the phase with its own environment ([`Env::var`]): it clones the warm repository
/// under its state directory with the token it holds and writes the step's outputs, or runs the
/// profile's `[warm]` command there. The host is asked for the profile alone, so no token or
/// output path reaches it.
///
/// Exits non-zero when the host refused or did not start, when its reply is not JSON, and when
/// the phase failed (a plan that does not load, a failed clone, a missing key file, a failed
/// command); a failed checkout writes no output.
pub(super) fn warm(
    project: &ProjectRef,
    profile: &str,
    phase: bongos_hosted::warm_job::Phase,
    env: &dyn Env,
) -> Outcome {
    let answered = in_host(
        project,
        env,
        "bongos github warm",
        "warm",
        json!({ "profile": profile }),
    );
    if answered.code != EXIT_DONE {
        return answered;
    }
    let Ok(answer) = serde_json::from_str::<serde_json::Value>(answered.stdout.trim()) else {
        return Outcome::fail(
            ExitClass::Protocol,
            "github warm: the engine host's answer is not JSON; use the same bongos version as the host",
        );
    };
    let headless = match std::env::current_exe() {
        Ok(headless) => headless,
        Err(error) => {
            return Outcome::fail(
                ExitClass::Refused,
                format!("github warm: finding this executable: {error}"),
            );
        }
    };
    let mut lines: Vec<String> = Vec::new();
    let code = bongos_hosted::warm_job::run_answer(
        phase,
        &answer,
        &|name| env.var(name),
        &env.state_dir(),
        &headless,
        &bongos_hosted::cache_words::output_delimiter(),
        &mut |line| lines.push(line.to_string()),
    );
    let mut text = lines.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    let (stdout, stderr) = if code == EXIT_DONE {
        (text, answered.stderr)
    } else {
        (String::new(), format!("{}{text}", answered.stderr))
    };
    Outcome {
        code,
        stdout,
        stderr,
    }
}

/// Sends the `github` command `verb` with `payload` to the engine host of `project`: a live writer
/// that is not a window serves it; otherwise this process starts a host (handed over from a window
/// writer) under `label` and stops it once the command answered.
pub(super) fn in_host(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
    verb: &'static str,
    payload: serde_json::Value,
) -> Outcome {
    in_host_steps(project, env, label, vec![(verb, payload)])
}

/// [`in_host`] with several `github` commands sent in order to one host; the first that fails
/// ends the sequence, and its outcome is the answer. Otherwise the last command's outcome is.
pub(super) fn in_host_steps(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
    steps: Vec<(&'static str, serde_json::Value)>,
) -> Outcome {
    let started = match attach_host(project, env, label) {
        Ok(started) => started,
        Err(outcome) => return outcome,
    };
    let mut outcome = Outcome {
        code: ExitClass::Done.code(),
        stdout: String::new(),
        stderr: String::new(),
    };
    for (verb, payload) in steps {
        let mut command = extension("github", verb, payload);
        if let Command::Extension { no_writer, .. } = &mut command {
            *no_writer = NoWriter::Refuse;
        }
        outcome = run_command(project, command, env);
        if outcome.code != EXIT_DONE {
            break;
        }
    }
    release_host(project, env, label, started, outcome)
}

/// Attaches to the live engine host of `project`, or starts one (a host takes a window's writer
/// over); whether this call started it. A host that did not start is the outcome.
pub(super) fn attach_host(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
) -> Result<bool, Outcome> {
    match env.writer(project) {
        Some(writer) if !writer.window => Ok(false),
        writer => {
            let hand_over = writer.is_some();
            match env.start_host(project, label, hand_over) {
                Ok(_) => Ok(true),
                Err(failure) => Err(start_failed(&failure, env)),
            }
        }
    }
}

/// Ends the use of the host [`attach_host`] answered `started` for: a host this command started is
/// gone before it returns, so a next command never reaches a host that is stopping. `outcome` is
/// the command's own, kept unless the host could not be stopped.
pub(super) fn release_host(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
    started: bool,
    outcome: Outcome,
) -> Outcome {
    if started {
        let stopped = run_command(project, Command::HostStop { now: false }, env);
        let gone = stopped.code == EXIT_DONE && env.wait_writer_gone(project, HOST_EXIT_WAIT);
        if !gone && outcome.code == EXIT_DONE {
            return Outcome {
                code: if stopped.code == EXIT_DONE {
                    ExitClass::Refused.code()
                } else {
                    stopped.code
                },
                stdout: outcome.stdout,
                stderr: format!(
                    "{}: the engine host could not be stopped: {}",
                    label.trim_start_matches("bongos "),
                    stopped.stderr
                ),
            };
        }
    }
    outcome
}
