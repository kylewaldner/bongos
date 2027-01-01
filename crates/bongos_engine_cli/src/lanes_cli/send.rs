use super::*;

use bongos_engine_protocol::command::CliWorkflowVerb;
use bongos_engine_protocol::wire::{ANSWER_TIMEOUT, HostCtl, SLOW_ANSWER_TIMEOUT};

use super::render::{read_document, render_document, render_lane_reply};

pub(super) fn run_command(project: &ProjectRef, command: Command, env: &dyn Env) -> Outcome {
    let writer = env.writer(project);
    // A checkout has no state of its own to read: with no engine running there is nothing to show.
    if writer.is_none() && project.checkout.is_some() && reads_without_writer(&command) {
        return Outcome::fail(ExitClass::Refused, NO_CHECKOUT_ENGINE);
    }
    match command {
        Command::Start(payload) => {
            let attach = match &writer {
                // A window holds the writer: a host takes it over.
                Some(writer) if writer.window => {
                    env.start_host(project, "bongos lanes start", true)
                }
                Some(writer) => Ok(writer.clone()),
                None => env.start_host(project, "bongos lanes start", false),
            };
            let writer = match attach {
                Ok(writer) => writer,
                Err(failure) => return start_failed(&failure, env),
            };
            send(
                env,
                &writer,
                CliCommand::Lanes {
                    verb: LanesVerb::Start,
                    payload,
                },
                |reply| message_of(&reply),
            )
        }
        Command::Run(payload) => {
            let writer = match writer {
                Some(writer) => writer,
                None => match env.start_host(project, "bongos run", false) {
                    Ok(writer) => writer,
                    Err(failure) => return start_failed(&failure, env),
                },
            };
            send(
                env,
                &writer,
                CliCommand::Workflow {
                    verb: CliWorkflowVerb::Start,
                    payload,
                },
                |reply| message_of(&reply),
            )
        }
        Command::Extension {
            namespace,
            verb,
            payload,
            github,
            no_writer,
            doc,
            json: as_json,
        } => {
            // A live writer, a window or a host, gets the command; with none the command starts
            // a host, reads the project's store, or changes nothing, as `no_writer` says.
            let writer = match (writer, no_writer) {
                (Some(writer), _) => writer,
                (None, NoWriter::StartHost) => {
                    match env.start_host(project, &format!("bongos {namespace} {verb}"), false) {
                        Ok(writer) => writer,
                        Err(failure) => return start_failed(&failure, env),
                    }
                }
                (None, NoWriter::Read(args)) => {
                    return read_document(env, project, &args, doc, as_json);
                }
                (None, NoWriter::Refuse) => {
                    return Outcome::fail(
                        ExitClass::Refused,
                        format!(
                            "no process holds the writer of {}, so nothing was changed (start one with bongos lanes start)",
                            project.name
                        ),
                    );
                }
            };
            // A reply that names an `exit` (a report that found something failing) ends with it.
            let exit = std::cell::Cell::new(EXIT_DONE);
            let command = CliCommand::extension(namespace, payload);
            let timeout = github
                .as_ref()
                .map_or_else(|| answer_timeout(&command), GithubRequest::answer_timeout);
            let mut outcome = send_within(env, &writer, command, timeout, |reply| {
                if let Some(code) = reply.get("exit").and_then(Value::as_i64) {
                    exit.set(code as i32);
                }
                match doc {
                    Some(doc) => render_document(doc, reply.get(doc.key()), as_json),
                    // `wait explain --json` prints the structured answer the writer sends.
                    None if as_json => match reply.get("explain") {
                        Some(explain) => {
                            serde_json::to_string_pretty(explain).map_err(|error| error.to_string())
                        }
                        None => Err("the engine host sent no explanation; use the same bongos version as the host".to_string()),
                    },
                    None => message_of(&reply),
                }
            });
            if outcome.code == EXIT_DONE {
                outcome.code = exit.get();
            }
            outcome
        }
        Command::Read(args) => read_outcome(env, project, &args),
        Command::CancelRun { run, end } => match writer {
            Some(writer) => send(
                env,
                &writer,
                CliCommand::Workflow {
                    verb: CliWorkflowVerb::Cancel,
                    payload: match end {
                        Some(end) => json!({ "run": run, "end": end }),
                        None => json!({ "run": run }),
                    },
                },
                |reply| message_of(&reply),
            ),
            None => Outcome::fail(
                ExitClass::Refused,
                format!(
                    "no process holds the writer of {}, so no run was cancelled",
                    project.name
                ),
            ),
        },
        Command::FireTrigger(mut payload) => match writer {
            Some(writer) => {
                payload["verb"] = json!("fire");
                send(
                    env,
                    &writer,
                    CliCommand::extension("trigger", payload),
                    |reply| Ok(reply.to_string()),
                )
            }
            None => Outcome::fail(
                ExitClass::Refused,
                format!(
                    "no process holds the writer of {}, so no trigger was fired",
                    project.name
                ),
            ),
        },
        Command::LaneVerb {
            verb,
            lane,
            json,
            payload,
        } => match writer {
            Some(writer) => {
                let render_json = json;
                let shown_verb = verb;
                send(
                    env,
                    &writer,
                    CliCommand::Lanes { verb, payload },
                    move |reply| render_lane_reply(lane_verb_name(shown_verb), reply, render_json),
                )
            }
            None if reads_lane_verb(verb) => {
                let mut args = vec![lane_verb_name(verb).to_string()];
                if json {
                    args.push("--json".to_string());
                }
                if let Some(lane) = lane {
                    args.push("--lane".to_string());
                    args.push(lane);
                }
                read_outcome(env, project, &args)
            }
            None => Outcome::done("no lanes are running"),
        },
        Command::HostStatus => match writer {
            Some(writer) => send(env, &writer, CliCommand::Host(HostCtl::Status), |reply| {
                render_object(&reply)
            }),
            None => Outcome::done(format!("no engine host runs for {}", project.name)),
        },
        Command::HostStop { now } => match writer {
            Some(writer) => send(
                env,
                &writer,
                CliCommand::Host(HostCtl::Stop {
                    at_job_boundary: !now,
                }),
                |reply| message_of(&reply),
            ),
            None => Outcome::done("no engine host is running"),
        },
    }
}

/// Runs the app's read mode with `args` and passes its exit code and output on.
pub(super) fn read_outcome(env: &dyn Env, project: &ProjectRef, args: &[String]) -> Outcome {
    match env.read_mode(project, args) {
        Ok(output) => Outcome {
            code: output.code,
            stdout: output.stdout,
            stderr: output.stderr,
        },
        Err(text) => Outcome::fail(ExitClass::Refused, text),
    }
}

/// The end of the message of a state written by a newer bongos, as the engine host leaves it as the
/// last line of its log when it exits.
pub(super) const NEWER_RELEASE_HINT: &str = "install a newer release";

/// The refusal a host left as its last log line when its project's state was written by a newer
/// bongos: no start can change that, so the command line says it on its own.
pub(super) fn newer_schema_refusal(log: &Path) -> Option<String> {
    let text = std::fs::read_to_string(log).ok()?;
    let last = text.lines().rev().find(|line| !line.trim().is_empty())?;
    let message = last
        .split_once(" engine host: ")
        .filter(|(program, _)| !program.is_empty() && !program.contains(char::is_whitespace))
        .map_or(last, |(_, message)| message);
    (message.starts_with("the project's state was written by a newer bongos")
        && message.ends_with(NEWER_RELEASE_HINT))
    .then(|| message.to_string())
}

/// How many of the last lines of a host's log a failed start shows.
pub(super) const LOG_TAIL_LINES: usize = 20;

/// The most bytes of a host's log a failed start shows.
pub(super) const LOG_TAIL_BYTES: usize = 4096;

/// The last lines of `log`, at most [`LOG_TAIL_LINES`] and [`LOG_TAIL_BYTES`], cut on a char
/// boundary, with the secrets of `env` scrubbed; empty when the log cannot be read or is blank.
pub(super) fn log_tail(log: &Path, env: &dyn Env) -> String {
    let Ok(bytes) = std::fs::read(log) else {
        return String::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let secrets = hosted_setup_cli::secret_values(&|name| env.var(name));
    let scrub = bongos_hosted::scrub::Scrub::new(secrets, Vec::<String>::new(), None);
    // Scrub before cutting, so a secret the byte cut would split is masked whole.
    let tail = scrub.text(&lines[lines.len().saturating_sub(LOG_TAIL_LINES)..].join("\n"));
    let mut start = tail.len().saturating_sub(LOG_TAIL_BYTES);
    while !tail.is_char_boundary(start) {
        start += 1;
    }
    tail[start..].trim().to_string()
}

pub(super) fn start_failed(failure: &StartFailure, env: &dyn Env) -> Outcome {
    if let Some(message) = newer_schema_refusal(&failure.log) {
        return Outcome::fail(ExitClass::Refused, message);
    }
    let mut text = format!("{}; see {}", failure.message, failure.log.display());
    let tail = log_tail(&failure.log, env);
    if !tail.is_empty() {
        text.push('\n');
        text.push_str(&tail);
    }
    Outcome::fail(ExitClass::HostStart, text)
}

/// How long the writer's answer to `command` is waited for.
pub(super) fn answer_timeout(command: &CliCommand) -> std::time::Duration {
    // A `github` command waits as long as its request says (`Command::Extension`'s `github`).
    let CliCommand::Extension { namespace, .. } = command else {
        return ANSWER_TIMEOUT;
    };
    match namespace.as_str() {
        // A hand over plans and runs against the remote's state.
        "authority-handoff" => SLOW_ANSWER_TIMEOUT,
        _ => ANSWER_TIMEOUT,
    }
}

/// Sends `command` to `writer` and renders the answer with `render`.
pub(super) fn send(
    env: &dyn Env,
    writer: &WriterInfo,
    command: CliCommand,
    render: impl FnOnce(Value) -> Result<String, String>,
) -> Outcome {
    let timeout = answer_timeout(&command);
    send_within(env, writer, command, timeout, render)
}

/// [`send`], waiting `timeout` for the answer.
pub(super) fn send_within(
    env: &dyn Env,
    writer: &WriterInfo,
    command: CliCommand,
    timeout: std::time::Duration,
    render: impl FnOnce(Value) -> Result<String, String>,
) -> Outcome {
    let Some(socket) = &writer.socket else {
        return Outcome::fail(
            ExitClass::Refused,
            format!(
                "the process that holds this project (pid {}) serves no socket; start lanes in it from its window",
                writer.pid
            ),
        );
    };
    let session = match env.connect(socket) {
        Ok(session) => session,
        Err(error) => return request_failed(error),
    };
    match session.request(&command, timeout) {
        Ok(reply) => match render(reply) {
            Ok(text) => Outcome::done(text),
            Err(text) => Outcome::fail(ExitClass::Protocol, text),
        },
        Err(error) => request_failed(error),
    }
}

pub(super) fn request_failed(error: RequestError) -> Outcome {
    match error {
        RequestError::Refused(text) | RequestError::Unreachable(text) => {
            Outcome::fail(ExitClass::Refused, text)
        }
        RequestError::Protocol(text) => Outcome::fail(ExitClass::Protocol, text),
    }
}

pub(super) fn message_of(reply: &Value) -> Result<String, String> {
    Ok(match reply {
        Value::String(text) => text.clone(),
        Value::Object(map) => match map.get("message").and_then(Value::as_str) {
            Some(text) => text.to_string(),
            None => render_object(reply)?,
        },
        Value::Null => "done".to_string(),
        other => other.to_string(),
    })
}

pub(super) fn render_object(reply: &Value) -> Result<String, String> {
    match reply {
        Value::Object(map) => Ok(map
            .iter()
            .map(|(key, value)| match value {
                Value::String(text) => format!("{key}: {text}"),
                other => format!("{key}: {other}"),
            })
            .collect::<Vec<_>>()
            .join("\n")),
        other => Ok(other.to_string()),
    }
}
