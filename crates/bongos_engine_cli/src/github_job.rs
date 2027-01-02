//! `github job --project <checkout> --kind <kind>`: one hosted job in the foreground, driven by
//! `bongos_hosted::job` over the engine host of the checkout, reached as every other word reaches
//! it. The job's log (this process's standard output) holds the driver's lines and a scrubbed,
//! bounded tail of a failed step's text; what the host answers goes in full to
//! `hosted-job-<kind>.log` in the project's state folder, and the host's own
//! output to its log file, `engine-host-<12 hex>.log` in the logs directory (not the state
//! folder).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bongos_engine_protocol::wire::LanesVerb;
use bongos_hosted::finish::{Caller, JobOutcome, class_word};
use bongos_hosted::job::{
    Fired, HEALING_KEY, HostReplaceError, JobClock, JobHost, JobOptions, LanesStartError, run_job,
};
use bongos_hosted_model::github_request::{GithubRequest, GiveBackOrder};
use bongos_hosted_model::note::EndClass;
use bongos_project_repo_model::removal::refuse_unfinished_removal;
use serde_json::{Value, json};

use super::{
    Command, Env, NoWriter, Outcome, ProjectRef, github_extension, lane_verb, run_command,
    start_failed,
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

    fn epoch_secs(&self) -> Option<u64> {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|since| since.as_secs())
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
    fn github(&self, request: GithubRequest) -> Result<String, String> {
        let mut command = github_extension(request);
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
            .map_err(|failure| start_failed(&failure, self.env).stderr)
    }

    /// Masks the values of the token variables, as a last guard. The host process scrubs the
    /// plan-specific names (private repository names and URLs) in the verbs that hold the plan;
    /// this process holds no plan.
    fn scrub(&self, text: &str) -> String {
        let secrets = super::hosted_setup_cli::secret_values(&|name| self.env.var(name));
        bongos_hosted::scrub::Scrub::new(secrets, Vec::<String>::new(), None).text(text)
    }

    fn hosted_status(&mut self) -> Result<Value, String> {
        let text = self.github(GithubRequest::Status { json: true })?;
        Self::json(&text)
    }

    fn give_back(
        &mut self,
        kind: &str,
        caller: Caller,
        outcome: JobOutcome,
        pause_until: Option<u64>,
    ) -> Result<String, String> {
        self.github(give_back_request(kind, caller, outcome, pause_until))
    }

    fn mark_end(
        &mut self,
        kind: &str,
        class: EndClass,
        pause_until: Option<u64>,
    ) -> Result<String, String> {
        self.github(mark_end_request(kind, class, pause_until))
    }

    fn cancel_run(&mut self, run: &str, end: Option<EndClass>) -> Result<String, String> {
        self.run(Command::CancelRun {
            run: run.to_string(),
            end: end.map(|class| class_word(class).to_string()),
        })
    }

    fn run_live(&mut self, run: &str) -> Result<bool, String> {
        let text = self.github(GithubRequest::RunLive {
            run: run.to_string(),
        })?;
        Ok(Self::json(&text)?["live"].as_bool().unwrap_or(false))
    }

    fn progress(&mut self, kind: &str) -> Result<String, String> {
        self.github(GithubRequest::Progress {
            kind: kind.to_string(),
        })
    }

    fn evidence(&mut self, kind: &str) -> Result<String, String> {
        self.github(GithubRequest::EvidenceWrite {
            kind: kind.to_string(),
        })
    }

    fn healing(&mut self, kind: &str) -> Result<bool, String> {
        let text = self.github(GithubRequest::Healing {
            kind: kind.to_string(),
        })?;
        Ok(Self::json(&text)?[HEALING_KEY].as_bool().unwrap_or(false))
    }

    fn cancel_requested(&mut self) -> Result<bool, String> {
        let text = self.github(GithubRequest::CancelCheck)?;
        Ok(Self::json(&text)?["cancel"].as_bool().unwrap_or(false))
    }

    fn fire_firing(&mut self, firing: &str) -> Result<Fired, String> {
        let text = self.github(GithubRequest::Firing {
            firing: firing.to_string(),
        })?;
        let answer = Self::json(&text)?;
        if answer["claimed"].as_bool() != Some(true) {
            return Ok(Fired {
                text: format!(
                    "not fired: {}",
                    answer["why"].as_str().unwrap_or("not claimed")
                ),
                run: None,
            });
        }
        let trigger = answer["trigger"]
            .as_str()
            .ok_or_else(|| "the claimed firing names no trigger".to_string())?;
        let reply = self.run(Command::FireTrigger(json!({
            "name": trigger,
            "scheduled": false,
            "inputs": answer["inputs"].clone(),
        })))?;
        Ok(fired_of(&reply))
    }

    fn prepare(&mut self) -> Result<String, String> {
        self.github(GithubRequest::Prepare)
    }

    fn preflight(&mut self) -> Result<String, String> {
        self.github(GithubRequest::Preflight)
    }

    fn planned_pick(&mut self, kind: &str) -> Option<String> {
        // A host that cannot answer (or an older one) leaves the lane to take work as it did.
        let text = self
            .github(GithubRequest::PlannedPick {
                kind: kind.to_string(),
            })
            .ok()?;
        Self::json(&text).ok()?["pick"].as_str().map(str::to_string)
    }

    fn start_lanes(
        &mut self,
        kind: &str,
        job_deadline: Option<u64>,
    ) -> Result<String, LanesStartError> {
        self.run(Command::Start(json!({
            "until": null,
            "max_jobs": null,
            "within": null,
            "unattended": null,
            "only_kind": kind,
            "job_deadline": job_deadline,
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
        let text = self.run(lane_verb(LanesVerb::Status, None, true))?;
        Self::json(&text)
    }

    fn host_serving(&mut self) -> bool {
        self.env.writer(&self.project).is_some()
    }

    fn stop_lanes(&mut self) -> Result<String, String> {
        self.run(lane_verb(LanesVerb::Stop, None, false))
    }

    fn replace_host(&mut self) -> Result<String, HostReplaceError> {
        super::github_dispatch::replace_host(&self.project, self.env, "bongos github job")
            .map(|writer| format!("a fresh engine host (pid {}) serves", writer.pid))
            .map_err(|failure| HostReplaceError(start_failed(&failure, self.env).stderr))
    }

    fn stop_host(&mut self) -> Result<String, String> {
        self.run(Command::HostStop { now: false })
    }

    fn record(&mut self, step: &str, text: &str) {
        let line = format!("{} {step}: {}\n", self.env.now(), text.trim_end());
        let written = make_state_folder(&self.project.state).and_then(|()| {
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

/// What the writer's JSON reply to a trigger's hand firing says: its message as the text, and the
/// full id of the run it started when the firing was `claimed`. A reply that is not JSON is the
/// text itself, with no run.
fn fired_of(reply: &str) -> Fired {
    let Ok(answer) = serde_json::from_str::<Value>(reply.trim()) else {
        return Fired {
            text: reply.to_string(),
            run: None,
        };
    };
    let text = match answer["message"].as_str() {
        Some(message) => message.to_string(),
        None => reply.to_string(),
    };
    let run = (answer["outcome"].as_str() == Some("claimed"))
        .then(|| answer["run"].as_str())
        .flatten()
        .filter(|run| !run.is_empty())
        .map(str::to_string);
    Fired { text, run }
}

/// The give-back the job sends for `kind`: who gives back, how the job ended, and the pause it
/// names (`until`, `null` with none).
pub(super) fn give_back_request(
    kind: &str,
    caller: Caller,
    outcome: JobOutcome,
    pause_until: Option<u64>,
) -> GithubRequest {
    GithubRequest::GiveBack {
        kind: Some(kind.to_string()),
        caller: caller.word().to_string(),
        outcome: outcome_word(outcome).to_string(),
        until: Some(pause_until),
        order: GiveBackOrder::Job,
    }
}

/// The give-back that marks the end class of the job of `kind` before it ends, and the pause it
/// names (`until`, `null` with none).
pub(super) fn mark_end_request(
    kind: &str,
    class: EndClass,
    pause_until: Option<u64>,
) -> GithubRequest {
    GithubRequest::GiveBack {
        kind: Some(kind.to_string()),
        caller: "mark-end".to_string(),
        outcome: class_word(class).to_string(),
        until: Some(pause_until),
        order: GiveBackOrder::Job,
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

/// Makes the project's state folder for the detail file, unless a removal of the project is
/// unfinished: then the error holds a
/// [`bongos_project_repo_model::removal::RemovalInProgress`] and nothing is made.
fn make_state_folder(state: &Path) -> std::io::Result<()> {
    refuse_unfinished_removal(state).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(state)
}

/// A detail file that cannot be written loses its lines; the job goes on.
fn log_failure(path: &std::path::Path, error: &std::io::Error) {
    let mut err = std::io::stderr().lock();
    writeln!(err, "github job: cannot write {}: {error}", path.display()).ok();
}

#[cfg(test)]
mod tests {
    use bongos_project_repo_model::removal::{RemovalInProgress, tombstone_of};

    use super::{fired_of, make_state_folder};

    #[test]
    fn an_unfinished_removal_stops_the_job_from_making_the_state_folder() {
        let root = tempfile::tempdir().unwrap();
        let state = root.path().join("project").join("state");
        let tombstone = tombstone_of(&state);
        std::fs::create_dir_all(&tombstone).unwrap();
        let error = make_state_folder(&state).unwrap_err();
        let refusal = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<RemovalInProgress>())
            .expect("the error is the unfinished removal");
        assert_eq!(refusal.tombstone, tombstone);
        assert_eq!(
            error.to_string(),
            "A removal of this project is unfinished; run remove again to finish it."
        );
        assert!(!state.exists());

        std::fs::remove_dir(&tombstone).unwrap();
        make_state_folder(&state).unwrap();
        assert!(state.is_dir());
    }

    #[test]
    fn a_claimed_reply_names_its_run_and_any_other_names_none() {
        let claimed =
            r#"{"message":"nightly: firing, run 12","outcome":"claimed","run":"run-12-full"}"#;
        let fired = fired_of(claimed);
        assert_eq!(fired.text, "nightly: firing, run 12");
        assert_eq!(fired.run.as_deref(), Some("run-12-full"));
        for other in [
            r#"{"message":"nightly: that slot fired already","outcome":"duplicate"}"#,
            r#"{"message":"m","outcome":"skipped","why":"w","run":"run-1"}"#,
            r#"{"message":"m","outcome":"claimed"}"#,
            r#"{"message":"m","outcome":"claimed","run":""}"#,
        ] {
            assert_eq!(fired_of(other).run, None, "{other}");
        }
        let plain = fired_of("fired\n");
        assert_eq!((plain.text.as_str(), plain.run), ("fired\n", None));
    }
}
