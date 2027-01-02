//! `github dispatch --project <checkout> [--report]`: one dispatcher pass in the foreground. The
//! pass runs in the engine host of the checkout (`github dispatch` of the host command): this
//! process attaches to a live writer, or starts a host and stops it once the pass answered.
//! `github finish` runs the give-back of a hosted job the same way.

use bongos_hosted_model::github_request::GithubRequest;

use super::{
    Command, EXIT_DONE, Env, ExitClass, NoWriter, Outcome, ProjectRef, github_extension,
    run_command, start_failed,
};

/// How long a command waits for the host it started to exit.
const HOST_EXIT_WAIT: std::time::Duration = std::time::Duration::from_secs(600);

/// How long a host asked to stop at once may take before it is killed.
const HOST_FORCE_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

/// How long a live engine host may take to answer a status probe before a command takes it for
/// wedged and replaces it instead of attaching to it.
const HOST_PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(30);

/// `github finish [--kind <kind>] [--class <end class>] [--until <unix seconds>]`: the give-back
/// of the job this workflow ran, the lane workflow's last step, as `request` (its arguments read
/// by [`super::github::GithubCall`]). It runs in the engine host of the checkout, a live writer or
/// one it starts (the job's own host has stopped by then): the lane's work is pushed by git, then
/// the claim the engine still holds is released with the note of `--class` (`runner-lost` unless
/// given). It exits non-zero when the claim could not be given back; the claim then stays for the
/// dispatcher's health pass or the slot's next job.
pub(super) fn finish(project: &ProjectRef, request: GithubRequest, env: &dyn Env) -> Outcome {
    in_host_with(
        project,
        env,
        "bongos github finish",
        vec![request],
        attach_host_probing,
    )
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
pub(super) fn cache_key(project: &ProjectRef, request: GithubRequest, env: &dyn Env) -> Outcome {
    cache_word(project, request, env, |forge, answer, env, log| {
        bongos_hosted::cache_words::run_answer(
            forge,
            answer,
            env,
            &bongos_hosted::cache_words::output_delimiter(),
            log,
        )
    })
}

/// `github cache-budget --profile <profile>`: answered like [`cache_key`]; this process then
/// writes `save-<n>` for each keyed cache from the repository's cache usage, with the Actions
/// credential of its own environment. Exits 0 whatever the usage came to.
pub(super) fn cache_budget(project: &ProjectRef, request: GithubRequest, env: &dyn Env) -> Outcome {
    cache_word(project, request, env, |forge, answer, env, log| {
        bongos_hosted::cache_words::run_budget_answer(forge, answer, env, log)
    })
}

/// `github cache-prune --profile <profile>`: answered like [`cache_key`]; this process then
/// deletes the old entries of each keyed cache. Exits 0 whatever the provider answered.
pub(super) fn cache_prune(project: &ProjectRef, request: GithubRequest, env: &dyn Env) -> Outcome {
    cache_word(project, request, env, |forge, answer, env, log| {
        bongos_hosted::cache_words::run_prune_answer(forge, answer, env, log)
    })
}

/// `github cache-place --profile <profile> --index <n>`: answered like [`cache_key`]; this process
/// then makes the folders of the profile's `n`-th keyed cache with its own file system, inside the
/// runner's home and workspace only, and writes `placed=true` to the step's output file when every
/// path is ready. Exits 0 whatever it found.
pub(super) fn cache_place(
    project: &ProjectRef,
    request: GithubRequest,
    index: usize,
    env: &dyn Env,
) -> Outcome {
    cache_word(project, request, env, |_forge, answer, env, log| {
        bongos_hosted::cache_place::run_place_answer(
            answer,
            index,
            env,
            &bongos_hosted::cache_place::StdFs,
            log,
        )
    })
}

/// `github cache-fit --profile <profile> --index <n>`: answered like [`cache_key`]; this process
/// then measures the profile's `n`-th keyed cache with its own file system, evicts the oldest
/// entries of the profile's caches to make room with the Actions credential of its own
/// environment, and writes `fit-<n>` to the step's output file. Exits 0 whatever it found.
pub(super) fn cache_fit(
    project: &ProjectRef,
    request: GithubRequest,
    index: usize,
    env: &dyn Env,
) -> Outcome {
    cache_word(project, request, env, |forge, answer, env, log| {
        bongos_hosted::cache_words::run_fit_answer(
            forge,
            answer,
            index,
            env,
            &bongos_hosted::cache_place::StdFs,
            log,
        )
    })
}

/// Asks the host `request` (a `cache-*` request naming the profile alone) and runs `run` on its
/// answer in this process.
fn cache_word(
    project: &ProjectRef,
    request: GithubRequest,
    env: &dyn Env,
    run: impl FnOnce(
        &dyn bongos_forge::Forge,
        &serde_json::Value,
        &dyn Fn(&str) -> Option<String>,
        &mut dyn FnMut(&str),
    ) -> i32,
) -> Outcome {
    let verb = request.verb().as_str();
    let answered = in_host(project, env, &format!("bongos github {verb}"), request);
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
    request: GithubRequest,
    phase: bongos_hosted::warm_job::Phase,
    env: &dyn Env,
) -> Outcome {
    let answered = in_host(project, env, "bongos github warm", request);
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

/// Sends the `github` command `request` to the engine host of `project`: a live writer that is
/// not a window serves it; otherwise this process starts a host (handed over from a window
/// writer) under `label` and stops it once the command answered.
pub(super) fn in_host(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
    request: GithubRequest,
) -> Outcome {
    in_host_steps(project, env, label, vec![request])
}

/// [`in_host`] with several `github` commands sent in order to one host; the first that fails
/// ends the sequence, and its outcome is the answer. Otherwise the last command's outcome is.
pub(super) fn in_host_steps(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
    steps: Vec<GithubRequest>,
) -> Outcome {
    in_host_with(project, env, label, steps, attach_host)
}

/// [`in_host_steps`] with the way the host is attached to given.
fn in_host_with(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
    steps: Vec<GithubRequest>,
    attach: fn(&ProjectRef, &dyn Env, &str) -> Result<bool, Outcome>,
) -> Outcome {
    let started = match attach(project, env, label) {
        Ok(started) => started,
        Err(outcome) => return outcome,
    };
    let mut outcome = Outcome {
        code: ExitClass::Done.code(),
        stdout: String::new(),
        stderr: String::new(),
    };
    for request in steps {
        let mut command = github_extension(request);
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
    let hand_over = match env.writer(project) {
        Some(writer) if !writer.window => return Ok(false),
        writer => writer.is_some(),
    };
    match env.start_host(project, label, hand_over) {
        Ok(_) => Ok(true),
        Err(failure) => Err(start_failed(&failure, env)),
    }
}

/// [`attach_host`] that probes a live writer first: a host that accepts connections but answers
/// nothing (wedged) is replaced, not attached to, and this call then stops the fresh one.
fn attach_host_probing(project: &ProjectRef, env: &dyn Env, label: &str) -> Result<bool, Outcome> {
    match env.writer(project) {
        Some(writer) if !writer.window => {
            if env.writer_answers(&writer, HOST_PROBE_WAIT) {
                return Ok(false);
            }
            match replace_host(project, env, label) {
                Ok(_) => Ok(true),
                Err(failure) => Err(start_failed(&failure, env)),
            }
        }
        _ => attach_host(project, env, label),
    }
}

/// Force-stops the engine host of `project` (stopped at once and, failing that, killed) and
/// starts a fresh one under `label`: a wedged host's give-back and stop go to a host that answers.
pub(super) fn replace_host(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
) -> Result<super::WriterInfo, super::StartFailure> {
    let forced = run_command(project, Command::HostStop { now: true }, env);
    if !(forced.code == EXIT_DONE && env.wait_writer_gone(project, HOST_FORCE_WAIT)) {
        env.kill_writer(project);
        env.wait_writer_gone(project, HOST_FORCE_WAIT);
    }
    env.start_host(project, label, false)
}

/// Ends the use of the host [`attach_host`] answered `started` for: a host this command started is
/// gone before it returns, so a next command never reaches a host that is stopping. `outcome` is
/// the command's own, always kept: a host that outlasts the drain is stopped at once and, failing
/// that, killed, and a command that succeeded only gains a warning on its standard error.
pub(super) fn release_host(
    project: &ProjectRef,
    env: &dyn Env,
    label: &str,
    started: bool,
    mut outcome: Outcome,
) -> Outcome {
    if !started {
        return outcome;
    }
    let stopped = run_command(project, Command::HostStop { now: false }, env);
    if stopped.code == EXIT_DONE && env.wait_writer_gone(project, HOST_EXIT_WAIT) {
        return outcome;
    }
    let forced = run_command(project, Command::HostStop { now: true }, env);
    let mut how = "stopped at once";
    if !(forced.code == EXIT_DONE && env.wait_writer_gone(project, HOST_FORCE_WAIT)) {
        env.kill_writer(project);
        how = "killed";
    }
    if outcome.code == EXIT_DONE {
        let warning = format!(
            "{}: warning: the engine host did not stop after its runs drained, so it was {how}",
            label.trim_start_matches("bongos "),
        );
        if !outcome.stderr.is_empty() && !outcome.stderr.ends_with('\n') {
            outcome.stderr.push('\n');
        }
        outcome.stderr.push_str(&warning);
        outcome.stderr.push('\n');
    }
    outcome
}
