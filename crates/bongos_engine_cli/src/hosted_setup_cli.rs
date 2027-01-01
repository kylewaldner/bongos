//! The headless words of `github: set up`, `github: regenerate workflows` and `github: switch`:
//! `github set-up [--yes] [--dry-run] [--no-wait]` (also written `github set up`),
//! `github regenerate [--yes] [--dry-run]` and `github switch <name> on|off [--yes]`.
//!
//! They run only while `github_lanes.setup.headless` is on, and never inside a job. Each runs the
//! app's read mode `hosted-setup` twice. Its `plan` writes nothing and answers the listing, the
//! failing requirements, the steps still pending and the statement to sign; the word prints the
//! listing and the requirements. `--dry-run` stops there. Otherwise the person is asked `[y/N]`
//! (`--yes` skips only the question), then the proof of a person is always acquired for the
//! statement ([`Env::person_proof`]: this machine's keyring, or pairing at the terminal) and its
//! mode line printed before anything is written. The `apply` reads the signed line from its
//! standard input, checks it again against the project, writes, and answers the report, which is
//! printed. A command that dies after the proof writes nothing more: the apply's own check
//! refuses a line for a plan that changed, and a rerun signs a new one.
//!
//! `project hand-over [--to local|github] [--dry-run] [--yes]` (also written `project hand over`)
//! is the same flow against the engine host's `authority-handoff` commands ([`hand_over`]).
//!
//! Every line printed is scrubbed of the values of the token variables, on top of the read
//! mode's own scrub. Exit codes: 0 done and every checkable requirement passes; 1 refused, a step
//! failed or a checkable requirement fails (the report printed first); 2 usage or project not
//! found; 3 the read mode or the proof's process did not start (nothing written); 4
//! ([`EXIT_PROTOCOL`]) the read mode's plan is not JSON (a different bongos version) or the host's
//! hand-over answer is not as expected; 5 ([`super::EXIT_PENDING`]) nothing failed but a step is
//! pending (a pull request to merge, a verify to answer).

use bongos_approvals_model::{inside_job_text, job_run};
use bongos_engine_protocol::command::CliCommand;
use bongos_engine_protocol::wire::SLOW_ANSWER_TIMEOUT;
use bongos_hosted::scrub::Scrub;
use bongos_hosted_model::tokens::{EnvVar, TokenSource};
use serde_json::Value;

use super::github_dispatch::{attach_host, release_host};
use super::{
    EXIT_DONE, EXIT_HOST_START, EXIT_PROTOCOL, EXIT_REFUSED, EXIT_USAGE, Env, GithubWord, OnOff,
    Outcome, ProjectRef, ProjectWord, ProofFailure, ReadOutput, RequestError, Session, System,
    line,
};

/// The refusal while `github_lanes.setup.headless` is off.
pub const HEADLESS_OFF: &str = "headless set up is off (github_lanes.setup.headless)";

/// `github_lanes.setup.headless` when the settings do not name it: the value of `default.json`.
pub const HEADLESS_DEFAULT: bool = true;

/// What a declined question prints.
pub const DECLINED: &str = "nothing was written";

/// The read mode's name.
const MODE: &str = "hosted-setup";

/// The variables whose values are never printed.
pub(super) fn secret_variables() -> Vec<EnvVar> {
    TokenSource::ambient().all_secret_vars()
}

/// The set, non-empty values `lookup` gives for [`secret_variables`], in their order.
pub(super) fn secret_values(lookup: &dyn Fn(&str) -> Option<String>) -> Vec<String> {
    secret_variables()
        .iter()
        .filter_map(|var| lookup(var.as_str()))
        .filter(|value| !value.is_empty())
        .collect()
}

/// `args` with `words` (a word and the two that follow it, as `github set up`) written as the word
/// and `joined` (`github set-up`), so the words parse as the one verb.
fn spell(args: &[String], words: [&str; 3], joined: &str) -> Vec<String> {
    let mut at = 0;
    while at < args.len() {
        match args[at].as_str() {
            "--project" => at += 2,
            arg if arg.starts_with("--project=") => at += 1,
            _ => break,
        }
    }
    let spelled = words
        .iter()
        .enumerate()
        .all(|(offset, word)| args.get(at + offset).is_some_and(|arg| arg == word));
    if !spelled {
        return args.to_vec();
    }
    let mut out = args[..=at].to_vec();
    out.push(joined.to_string());
    out.extend(args[at + 3..].iter().cloned());
    out
}

/// `args` with `github set up` written `github set-up`, so the two words parse as the one verb.
pub(super) fn spell_set_up(args: &[String]) -> Vec<String> {
    spell(args, ["github", "set", "up"], "set-up")
}

/// `args` with `project hand over` written `project hand-over`.
pub(super) fn spell_hand_over(args: &[String]) -> Vec<String> {
    spell(args, ["project", "hand", "over"], "hand-over")
}

/// What one of the words asks.
struct Request<'a> {
    /// The verb of the read mode and of the messages: `set-up`, `regenerate` or `switch`.
    verb: &'static str,
    /// For a switch, its key and value.
    switch: Option<(&'a str, OnOff)>,
    yes: bool,
    dry_run: bool,
    no_wait: bool,
}

impl Request<'_> {
    fn of(verb: &GithubWord) -> Option<Request<'_>> {
        Some(match verb {
            GithubWord::SetUp {
                yes,
                dry_run,
                no_wait,
            } => Request {
                verb: "set-up",
                switch: None,
                yes: *yes,
                dry_run: *dry_run,
                no_wait: *no_wait,
            },
            GithubWord::Regenerate { yes, dry_run } => Request {
                verb: "regenerate",
                switch: None,
                yes: *yes,
                dry_run: *dry_run,
                no_wait: false,
            },
            GithubWord::Switch { name, value, yes } => Request {
                verb: "switch",
                switch: Some((name.as_str(), *value)),
                yes: *yes,
                dry_run: false,
                no_wait: false,
            },
            _ => return None,
        })
    }

    /// The read mode's arguments for `call` (`plan` or `apply`).
    fn mode_args(&self, call: &str) -> Vec<String> {
        let mut args = vec![MODE.to_string(), self.verb.to_string(), call.to_string()];
        if let Some((key, value)) = self.switch {
            args.push(key.to_string());
            args.push(value.text().to_string());
        }
        if call == "apply" && self.no_wait {
            args.push("--no-wait".to_string());
        }
        args
    }
}

/// Whether `verb` is one of the headless words.
pub(super) fn is_headless_word(verb: &GithubWord) -> bool {
    Request::of(verb).is_some()
}

/// The refusal of a headless word while `github_lanes.setup.headless` is off; `runner` is the
/// settings of a runner engine, read instead of the machine's.
pub(super) fn setting_off(
    verb: &GithubWord,
    env: &dyn Env,
    runner: Option<&Value>,
) -> Option<&'static str> {
    if !is_headless_word(verb) {
        return None;
    }
    headless_off(env, runner)
}

/// The refusal while `github_lanes.setup.headless` is off, read from `runner` when given.
pub(super) fn headless_off(env: &dyn Env, runner: Option<&Value>) -> Option<&'static str> {
    let on = match runner {
        Some(settings) => settings["github_lanes"]["setup"]["headless"]
            .as_bool()
            .unwrap_or(HEADLESS_DEFAULT),
        None => env.github_setup_headless(),
    };
    (!on).then_some(HEADLESS_OFF)
}

/// What is printed so far, and how it ends.
struct Printed {
    scrub: Scrub,
    stdout: String,
}

impl Printed {
    fn say(&mut self, text: &str) {
        for text in text.lines() {
            self.stdout.push_str(&self.scrub.text(text));
            self.stdout.push('\n');
        }
    }

    /// Shows what is printed so far now, when the machine can ([`Env::show`]): the listing before
    /// the question, the mode line before anything is written.
    fn flush(&mut self, env: &dyn Env) {
        if !self.stdout.is_empty() && env.show(&self.stdout) {
            self.stdout.clear();
        }
    }

    fn end(self, code: i32, stderr: &str) -> Outcome {
        Outcome {
            code,
            stdout: self.stdout,
            stderr: line(self.scrub.text(stderr)),
        }
    }
}

/// The listing of a plan document as lines: the files or the switch, the steps still pending, the
/// failing requirements and the last verify.
fn listing_lines(plan: &Value) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    match plan["key"].as_str() {
        Some(key) => {
            let value = plan["value"].as_str().unwrap_or("?");
            let current = plan["current"].as_str().unwrap_or("?");
            lines.push(if plan["would_change"] == true {
                format!("switch {key}: {current} -> {value}")
            } else {
                format!("switch {key}: already {value}")
            });
        }
        None => lines.extend(
            plan["listing"]["lines"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string),
        ),
    }
    for step in plan["pending_steps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        lines.push(format!("to do: {step}"));
    }
    for requirement in plan["failing_requirements"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let name = requirement["name"].as_str().unwrap_or("?");
        let place = requirement["where"].as_str().unwrap_or("?");
        lines.push(match requirement["presence"]["state"].as_str() {
            Some("unknown") => format!(
                "requirement not known: {name} ({place}): {}",
                requirement["presence"]["reason"].as_str().unwrap_or("")
            ),
            _ => format!("requirement missing: {name} ({place})"),
        });
    }
    if let Some(verify) = plan["verify"].as_str() {
        lines.push(verify.to_string());
    }
    lines
}

/// Runs a read mode the word needs; a mode that did not start writes nothing and exits 3.
fn ran(
    result: Result<ReadOutput, String>,
    verb: &str,
    printed: Printed,
) -> Result<(ReadOutput, Printed), Outcome> {
    match result {
        Ok(output) => Ok((output, printed)),
        Err(text) => Err(printed.end(
            EXIT_HOST_START,
            &format!("github {verb}: the read mode did not start, so nothing was written: {text}"),
        )),
    }
}

/// Runs the word `verb` for `project`; `None` when `verb` is not a headless word.
pub(super) fn run(project: &ProjectRef, verb: &GithubWord, env: &dyn Env) -> Option<Outcome> {
    let request = Request::of(verb)?;
    let secrets = secret_values(&|name| env.var(name));
    let printed = Printed {
        scrub: Scrub::new(secrets, Vec::<String>::new(), None),
        stdout: String::new(),
    };
    Some(match flow(project, &request, env, printed) {
        Ok(outcome) | Err(outcome) => outcome,
    })
}

fn flow(
    project: &ProjectRef,
    request: &Request<'_>,
    env: &dyn Env,
    printed: Printed,
) -> Result<Outcome, Outcome> {
    let verb = request.verb;
    // A job is never the person: refused before the plan, the listing or the question, even for
    // `--dry-run`. The proof's own process checks again.
    if let Some(run) = job_run(&|name| env.var(name)) {
        return Err(printed.end(EXIT_REFUSED, &inside_job_text(&run)));
    }
    let (planned, mut printed) = ran(
        env.read_mode(project, &request.mode_args("plan")),
        verb,
        printed,
    )?;
    if planned.code != EXIT_DONE {
        printed.say(&planned.stdout);
        return Err(printed.end(planned.code, &planned.stderr));
    }
    let Ok(plan) = serde_json::from_str::<Value>(planned.stdout.trim()) else {
        return Err(printed.end(
            EXIT_PROTOCOL,
            &format!(
                "github {verb}: the plan is not JSON; use the same bongos version as the read mode"
            ),
        ));
    };
    for text in listing_lines(&plan) {
        printed.say(&text);
    }
    if request.dry_run {
        return Ok(printed.end(EXIT_DONE, ""));
    }
    if !request.yes {
        printed.flush(env);
        let answer = env.ask("Write this change? [y/N] ").unwrap_or_default();
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            return Err(printed.end(EXIT_REFUSED, DECLINED));
        }
    }
    // `--yes` skips only the question: the proof is always acquired.
    let proof = match env.person_proof(project, &plan) {
        Ok(proof) => proof,
        Err(ProofFailure::Refused(refusal)) => return Err(printed.end(EXIT_REFUSED, &refusal)),
        Err(ProofFailure::NotStarted(text)) => {
            return Err(printed.end(
                EXIT_HOST_START,
                &format!(
                    "github {verb}: the proof's process did not start, so nothing was written: {text}"
                ),
            ));
        }
    };
    printed.say(&proof.mode);
    printed.flush(env);
    let (applied, mut printed) = ran(
        env.read_mode_input(
            project,
            &request.mode_args("apply"),
            &format!("{}\n", proof.line),
        ),
        verb,
        printed,
    )?;
    // The apply prints the mode line again, as it verified it; it is shown once.
    let report = applied
        .stdout
        .lines()
        .skip_while(|text| *text == proof.mode)
        .collect::<Vec<_>>()
        .join("\n");
    printed.say(&report);
    // The read mode's codes are the word's: 0, 1, 2 and pending, which is
    // [`EXIT_PENDING`](super::EXIT_PENDING).
    Ok(printed.end(applied.code, &applied.stderr))
}

/// The label of the host this word starts when none runs.
const HAND_OVER_LABEL: &str = "bongos project hand-over";

/// The namespace of the engine host's handoff commands.
const HANDOFF_NAMESPACE: &str = "authority-handoff";

/// What the host says before it names the system a project is under when it refuses a handoff the
/// project's authority does not allow.
const AUTHORITY_IS: &str = "this project's authority is `";

/// What `project hand-over` prints when the connection went after the line was sent.
const RESULT_UNKNOWN: &str = "project hand-over: the connection to the engine host was lost after \
     the hand over was sent, so the result is unknown; run `bongos project hand-over --dry-run` \
     to see the state";

/// The system a host refusal says the project is under.
fn current_authority(refusal: &str) -> Option<&str> {
    let (_, rest) = refusal.split_once(AUTHORITY_IS)?;
    rest.split_once('`').map(|(system, _)| system)
}

/// A command of the handoff namespace.
fn handoff_command(payload: Value) -> CliCommand {
    CliCommand::extension(HANDOFF_NAMESPACE, payload)
}

/// The exit code of a request that did not end in an answer.
fn request_code(error: &RequestError) -> (i32, &str) {
    match error {
        RequestError::Refused(text) | RequestError::Unreachable(text) => (EXIT_REFUSED, text),
        RequestError::Protocol(text) => (EXIT_PROTOCOL, text),
    }
}

/// `project hand-over [--to local|github] [--dry-run] [--yes]`: asks the engine host of the
/// project (started when none runs, stopped again when this started it) for the plan of the
/// handoff of the authority and its statement, on one connection; prints the plan. `--dry-run`
/// stops there. Otherwise the person is asked `[y/N]` (`--yes` skips only the question), the proof
/// of a person is acquired for the statement ([`Env::person_proof`]) and its mode line printed, and
/// the line is sent to the host on the same connection, which checks it and hands over. Exit codes:
/// 0 handed over or planned; 1 refused, declined, no proof or the result unknown; 2 `--to` names
/// the system the project is under; 3 the host did not start; 4 the host's answer is not as
/// expected.
pub(super) fn hand_over(project: &ProjectRef, verb: &ProjectWord, env: &dyn Env) -> Outcome {
    let ProjectWord::HandOver { to, yes, dry_run } = verb;
    let secrets = secret_values(&|name| env.var(name));
    let printed = Printed {
        scrub: Scrub::new(secrets, Vec::<String>::new(), None),
        stdout: String::new(),
    };
    // A job is never the person: refused before the host is asked, even for `--dry-run`.
    if let Some(run) = job_run(&|name| env.var(name)) {
        return printed.end(EXIT_REFUSED, &inside_job_text(&run));
    }
    let started = match attach_host(project, env, HAND_OVER_LABEL) {
        Ok(started) => started,
        Err(outcome) => return outcome,
    };
    let outcome = match hand_over_in_host(project, *to, *yes, *dry_run, env, printed) {
        Ok(outcome) | Err(outcome) => outcome,
    };
    release_host(project, env, HAND_OVER_LABEL, started, outcome)
}

/// The system named by `to`.
fn system_name(system: System) -> &'static str {
    match system {
        System::Local => "local",
        System::Github => "github",
    }
}

/// Asks for the statement of the handoff to `to`, or to the system the project is not under when
/// `to` is `None`. Answers the host's reply and the direction word it was for. A refusal that says
/// the project is under the system named is the `Err` of its system and text.
fn ask_statement(
    session: &dyn Session,
    to: Option<System>,
    dry_run: bool,
) -> Result<(Value, &'static str), Result<(String, String), RequestError>> {
    let words: &[&str] = match to {
        Some(System::Local) => &["to-local"],
        Some(System::Github) => &["to-github"],
        None => &["to-github", "to-local"],
    };
    let mut wrong = None;
    for word in words {
        let command = handoff_command(
            serde_json::json!({ "verb": "statement", "direction": word, "dry_run": dry_run }),
        );
        match session.request(&command, SLOW_ANSWER_TIMEOUT) {
            Ok(reply) => return Ok((reply, word)),
            Err(RequestError::Refused(text)) => match current_authority(&text) {
                Some(system) => wrong = Some((system.to_string(), text)),
                None => return Err(Err(RequestError::Refused(text))),
            },
            Err(other) => return Err(Err(other)),
        }
    }
    Err(Ok(wrong.unwrap_or_default()))
}

fn hand_over_in_host(
    project: &ProjectRef,
    to: Option<System>,
    yes: bool,
    dry_run: bool,
    env: &dyn Env,
    printed: Printed,
) -> Result<Outcome, Outcome> {
    let Some(socket) = env.writer(project).and_then(|writer| writer.socket) else {
        return Err(printed.end(
            EXIT_REFUSED,
            &format!(
                "project hand-over: no process serves {} on a socket, so nothing was changed",
                project.name
            ),
        ));
    };
    // One connection: the host keeps the statement for the connection that asked for it.
    let session = match env.connect(&socket) {
        Ok(session) => session,
        Err(error) => {
            let (code, text) = request_code(&error);
            return Err(printed.end(code, text));
        }
    };
    let (reply, word) = match ask_statement(&*session, to, dry_run) {
        Ok(asked) => asked,
        Err(Ok((system, text))) => {
            return Err(match to {
                Some(to) if system == system_name(to) => printed.end(
                    EXIT_USAGE,
                    &format!(
                        "project hand-over: the project is under the {system} authority already; \
                         --to names the other system"
                    ),
                ),
                _ => printed.end(EXIT_REFUSED, &text),
            });
        }
        Err(Err(error)) => {
            let (code, text) = request_code(&error);
            return Err(printed.end(code, text));
        }
    };
    let mut printed = printed;
    let Some(plan) = reply["plan"].as_str() else {
        return Err(printed.end(
            EXIT_PROTOCOL,
            "project hand-over: the host's answer has no plan; use the same bongos version as the host",
        ));
    };
    printed.say(plan);
    if dry_run {
        return Ok(printed.end(EXIT_DONE, ""));
    }
    let target = word.trim_start_matches("to-");
    if !yes {
        printed.flush(env);
        let answer = env
            .ask(&format!("Hand the authority over to {target}? [y/N] "))
            .unwrap_or_default();
        if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
            return Err(printed.end(EXIT_REFUSED, DECLINED));
        }
    }
    // `--yes` skips only the question: the proof is always acquired, for the host's statement.
    let proof = match env.person_proof(project, &reply) {
        Ok(proof) => proof,
        Err(ProofFailure::Refused(refusal)) => return Err(printed.end(EXIT_REFUSED, &refusal)),
        Err(ProofFailure::NotStarted(text)) => {
            return Err(printed.end(
                EXIT_HOST_START,
                &format!(
                    "project hand-over: the proof's process did not start, so nothing was changed: {text}"
                ),
            ));
        }
    };
    printed.say(&proof.mode);
    printed.flush(env);
    let answered = session.request(
        &handoff_command(serde_json::json!({ "verb": "run", "line": proof.line })),
        SLOW_ANSWER_TIMEOUT,
    );
    let done = match answered {
        Ok(done) => done,
        Err(RequestError::Refused(text)) => return Err(printed.end(EXIT_REFUSED, &text)),
        Err(RequestError::Protocol(text)) => return Err(printed.end(EXIT_PROTOCOL, &text)),
        Err(RequestError::Unreachable(_)) => {
            return Err(printed.end(EXIT_REFUSED, RESULT_UNKNOWN));
        }
    };
    if done["handed_over"] != true {
        return Err(printed.end(
            EXIT_PROTOCOL,
            "project hand-over: the host's answer does not say it handed over; run `bongos project hand-over --dry-run` to see the state",
        ));
    }
    let direction = done["direction"].as_str().unwrap_or(word);
    let handoff = done["handoff"]
        .as_u64()
        .map_or_else(|| "?".to_string(), |handoff| handoff.to_string());
    let mut handed = format!(
        "handed over to {}: handoff {handoff}, remote {}",
        direction.trim_start_matches("to-"),
        done["remote"].as_str().unwrap_or("?")
    );
    if let Some(commit) = done["landed"].as_str() {
        handed.push_str(&format!(", landed as {commit}"));
    }
    printed.say(&handed);
    Ok(printed.end(EXIT_DONE, ""))
}

#[cfg(test)]
#[path = "hosted_setup_cli_tests.rs"]
mod tests;
