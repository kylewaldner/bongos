//! `github job --project <checkout> --kind <kind>`: one hosted job in the foreground, driven by
//! `bongos_hosted::job` over the engine host of the checkout, reached as every other word reaches
//! it. The job's log (this process's standard output) holds the driver's lines only; what the
//! host answers goes to `hosted-job-<kind>.log` in the project's state folder, and the host's own
//! output to its log file, `engine-host-<12 hex>.log` in the logs directory (not the state
//! folder).

use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use bongos_hosted::finish::{Caller, JobOutcome, class_word};
use bongos_hosted::job::{HEALING_KEY, JobClock, JobHost, JobOptions, LanesStartError, run_job};
use bongos_hosted_model::note::EndClass;
use serde_json::{Value, json};

use super::{
    Command, Env, NoWriter, Outcome, ProjectRef, extension, lane_verb, run_command, start_failed,
};

/// What the host answers a start with while a restore holds work back.
const HELD_BY_RESTORE: &str = "is being restored";

/// The time between two reads of the lanes' status.
const POLL: Duration = Duration::from_secs(2);

/// Runs the job of `kind` for `project`; the driver's lines go to standard output as they come.
pub(super) fn run(
    project: &ProjectRef,
    kind: &str,
    firing: Option<&str>,
    env: &dyn Env,
) -> Outcome {
    let mut host = CliJobHost {
        project: project.clone(),
        env,
        detail: project.state.join(format!("hosted-job-{kind}.log")),
    };
    let clock = RealClock {
        start: Instant::now(),
    };
    let options = JobOptions {
        kind: kind.to_string(),
        poll: POLL,
        firing: firing.map(str::to_string),
    };
    let code = run_job(&mut host, &clock, &options, &mut |line| {
        let mut out = std::io::stdout().lock();
        writeln!(out, "{line}").ok();
        out.flush().ok();
    });
    Outcome {
        code,
        stdout: String::new(),
        stderr: String::new(),
    }
}

struct RealClock {
    start: Instant,
}

impl JobClock for RealClock {
    fn now(&self) -> Duration {
        self.start.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

struct CliJobHost<'a> {
    project: ProjectRef,
    env: &'a dyn Env,
    /// The file the host's answers are kept in.
    detail: PathBuf,
}

impl CliJobHost<'_> {
    fn run(&self, command: Command) -> Result<String, String> {
        let outcome = run_command(&self.project, command, self.env);
        if outcome.code == 0 {
            Ok(outcome.stdout)
        } else {
            Err(format!(
                "exit {}: {}{}",
                outcome.code, outcome.stderr, outcome.stdout
            ))
        }
    }

    /// A `github` command only a live writer serves.
    fn github(&self, verb: &'static str, payload: Value) -> Result<String, String> {
        let mut command = extension("github", verb, payload);
        if let Command::Extension { no_writer, .. } = &mut command {
            *no_writer = NoWriter::Refuse;
        }
        self.run(command)
    }

    fn json(text: &str) -> Result<Value, String> {
        serde_json::from_str(text.trim()).map_err(|error| format!("{error}: {text}"))
    }
}

impl JobHost for CliJobHost<'_> {
    fn start(&mut self) -> Result<(), String> {
        let writer = match self.env.writer(&self.project) {
            Some(writer) if !writer.window => return Ok(()),
            Some(_) => self
                .env
                .start_host(&self.project, "bongos github job", true),
            None => self
                .env
                .start_host(&self.project, "bongos github job", false),
        };
        writer
            .map(|_| ())
            .map_err(|failure| start_failed(&failure).stderr)
    }

    fn hosted_status(&mut self) -> Result<Value, String> {
        let text = self.github("status", json!({ "json": true }))?;
        Self::json(&text)
    }

    fn give_back(
        &mut self,
        kind: &str,
        caller: Caller,
        outcome: JobOutcome,
        pause_until: Option<u64>,
    ) -> Result<String, String> {
        self.github(
            "give-back",
            json!({
                "kind": kind,
                "caller": caller.word(),
                "outcome": outcome_word(outcome),
                "until": pause_until,
            }),
        )
    }

    fn mark_end(&mut self, kind: &str, class: EndClass) -> Result<String, String> {
        self.github(
            "give-back",
            json!({ "kind": kind, "caller": "mark-end", "outcome": class_word(class) }),
        )
    }

    fn cancel_run(&mut self, run: &str) -> Result<String, String> {
        self.run(Command::CancelRun(run.to_string()))
    }

    fn progress(&mut self, kind: &str) -> Result<String, String> {
        self.github("progress", json!({ "kind": kind }))
    }

    fn evidence(&mut self, kind: &str) -> Result<String, String> {
        self.github("evidence-write", json!({ "kind": kind }))
    }

    fn healing(&mut self, kind: &str) -> Result<bool, String> {
        let text = self.github("healing", json!({ "kind": kind }))?;
        Ok(Self::json(&text)?[HEALING_KEY].as_bool().unwrap_or(false))
    }

    fn cancel_requested(&mut self) -> Result<bool, String> {
        let text = self.github("cancel-check", json!({}))?;
        Ok(Self::json(&text)?["cancel"].as_bool().unwrap_or(false))
    }

    fn fire_firing(&mut self, firing: &str) -> Result<String, String> {
        let text = self.github("firing", json!({ "firing": firing }))?;
        let answer = Self::json(&text)?;
        if answer["claimed"].as_bool() != Some(true) {
            return Ok(format!(
                "not fired: {}",
                answer["why"].as_str().unwrap_or("not claimed")
            ));
        }
        let trigger = answer["trigger"]
            .as_str()
            .ok_or_else(|| "the claimed firing names no trigger".to_string())?;
        self.run(extension(
            "trigger",
            "fire",
            json!({
                "name": trigger,
                "scheduled": false,
                "inputs": answer["inputs"].clone(),
            }),
        ))
    }

    fn prepare(&mut self) -> Result<String, String> {
        self.github("prepare", json!({}))
    }

    fn preflight(&mut self) -> Result<String, String> {
        self.github("preflight", json!({}))
    }

    fn planned_pick(&mut self, kind: &str) -> Option<String> {
        // A host that cannot answer (or an older one) leaves the lane to take work as it did.
        let text = self.github("planned-pick", json!({ "kind": kind })).ok()?;
        Self::json(&text).ok()?["pick"].as_str().map(str::to_string)
    }

    fn start_lanes(&mut self, kind: &str) -> Result<String, LanesStartError> {
        self.run(Command::Start(json!({
            "until": null,
            "max_jobs": null,
            "within": null,
            "unattended": null,
            "only_kind": kind,
        })))
        .map_err(|text| {
            // A restore at the host's start holds work back until it is over.
            if text.contains(HELD_BY_RESTORE) {
                LanesStartError::NotYet(text)
            } else {
                LanesStartError::Failed(text)
            }
        })
    }

    fn lanes_status(&mut self) -> Result<Value, String> {
        let text = self.run(lane_verb("status", None, true))?;
        Self::json(&text)
    }

    fn stop_lanes(&mut self) -> Result<String, String> {
        self.run(lane_verb("stop", None, false))
    }

    fn stop_host(&mut self) -> Result<String, String> {
        self.run(Command::HostStop { now: false })
    }

    fn record(&mut self, step: &str, text: &str) {
        let line = format!("{} {step}: {}\n", self.env.now(), text.trim_end());
        let written = std::fs::create_dir_all(&self.project.state).and_then(|()| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.detail)
                .and_then(|mut file| file.write_all(line.as_bytes()))
        });
        if let Err(error) = written {
            log_failure(&self.detail, &error);
        }
    }
}

/// The word of a job's outcome in the `give-back` payload.
pub(super) fn outcome_word(outcome: JobOutcome) -> &'static str {
    match outcome {
        JobOutcome::AtRest => "at-rest",
        JobOutcome::Halted => "halted",
        JobOutcome::Deferred => "deferred",
        JobOutcome::Ended(class) => class_word(class),
    }
}

/// A detail file that cannot be written loses its lines; the job goes on.
fn log_failure(path: &std::path::Path, error: &std::io::Error) {
    let mut err = std::io::stderr().lock();
    writeln!(err, "github job: cannot write {}: {error}", path.display()).ok();
}
