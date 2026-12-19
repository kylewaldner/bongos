//! `github: cancel run`: the window half. It writes the record `hosted/cancel-<run id>` (the
//! name is `bongos_hosted::progress::cancel_name`; the job reads it every few seconds and stops
//! itself). A second cancel of the same run finds the record and writes nothing. After two
//! progress intervals with the lane ref still holding the task the job did not stop by itself, and
//! the command offers the forge's `run_cancel`.

use bongos_forge::{CallOptions, Forge, RepoRef};
use bongos_hosted::progress::cancel_name;
use bongos_project_repo::{ProjectRepo, RecordWrite, SharedWrites};
use bongos_project_repo_model::authority::RecordKey;

/// The title of the report buffer.
pub const CANCEL_TITLE: &str = "GitHub cancel run";

/// How many progress intervals the job gets to stop before `run_cancel` is offered.
pub const INTERVALS_BEFORE_OFFER: u64 = 2;

/// Where cancel records are kept and written; a record is created only when absent.
pub trait CancelStore {
    /// The body of the record `hosted/<name>`, `None` when there is none.
    fn read(&self, name: &str) -> Result<Option<String>, String>;
    /// Creates the record `hosted/<name>`; `Ok(false)` when it exists already.
    fn create(&self, name: &str, body: &str) -> Result<bool, String>;
}

/// What a cancel did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CancelOutcome {
    /// The record was written.
    Requested,
    /// A record of the run was there already, written at `at` (unix seconds) when it says so;
    /// nothing was written.
    AlreadyRequested { at: Option<u64> },
}

/// The body of the record, written at `now` (unix seconds) by a person.
pub fn cancel_body(now: u64) -> String {
    format!("reason = \"person\"\nat = {now}\n")
}

/// The time a cancel record was written, from its body.
pub fn requested_at(body: &str) -> Option<u64> {
    let table: toml::Table = body.parse().ok()?;
    u64::try_from(table.get("at")?.as_integer()?).ok()
}

/// Requests the cancel of `run_id`: one record, never a second.
pub fn request_cancel(
    store: &dyn CancelStore,
    run_id: &str,
    now: u64,
) -> Result<CancelOutcome, String> {
    let name = cancel_name(run_id);
    if let Some(body) = store.read(&name)? {
        return Ok(CancelOutcome::AlreadyRequested {
            at: requested_at(&body),
        });
    }
    if store.create(&name, &cancel_body(now))? {
        return Ok(CancelOutcome::Requested);
    }
    // Another writer was first; the record is theirs.
    let at = store.read(&name)?.and_then(|body| requested_at(&body));
    Ok(CancelOutcome::AlreadyRequested { at })
}

/// The whole progress intervals between `requested_at` and `now`, both unix seconds.
pub fn intervals_elapsed(requested_at: u64, now: u64, progress_seconds: u32) -> u64 {
    now.saturating_sub(requested_at) / u64::from(progress_seconds.max(1))
}

/// Whether to offer `run_cancel`: the cancel was asked for at least
/// [`INTERVALS_BEFORE_OFFER`] progress intervals ago and the lane ref still holds the task.
pub fn offer_run_cancel(intervals_elapsed: u64, lane_holds_task: bool) -> bool {
    intervals_elapsed >= INTERVALS_BEFORE_OFFER && lane_holds_task
}

/// The lines the report shows for an outcome.
pub fn outcome_lines(run_id: &str, outcome: &CancelOutcome, offered: bool) -> Vec<String> {
    let mut lines = match outcome {
        CancelOutcome::Requested => vec![format!(
            "cancel requested for run {run_id}: the job stops itself at its next read"
        )],
        CancelOutcome::AlreadyRequested { .. } => vec![format!(
            "run {run_id} was asked to cancel already; nothing was written"
        )],
    };
    if offered {
        lines.push(format!(
            "the job still holds its task after {INTERVALS_BEFORE_OFFER} progress intervals; \
             cancelling it through GitHub is offered"
        ));
    }
    lines
}

/// Cancels the run through the forge: the offer, once the person accepted it.
pub fn cancel_through_forge(
    forge: &dyn Forge,
    call: &CallOptions,
    repo: &RepoRef,
    run_id: u64,
) -> String {
    match forge.run_cancel(call, repo, run_id) {
        Ok(()) => format!("run {run_id} cancelled on {repo}"),
        Err(error) => format!("FAILED, cancelling run {run_id} on {repo}: {error}"),
    }
}

/// The store over the project's shared state. Blocks.
pub struct RepoCancelStore<'a> {
    pub repo: &'a ProjectRepo,
}

impl CancelStore for RepoCancelStore<'_> {
    fn read(&self, name: &str) -> Result<Option<String>, String> {
        let key = RecordKey::Hosted(name.to_string());
        let fresh = smol::block_on(self.repo.read_fresh(std::slice::from_ref(&key)))
            .map_err(|error| format!("{error:#}"))?;
        Ok(fresh.get(&key).map(|record| record.body.clone()))
    }

    fn create(&self, name: &str, body: &str) -> Result<bool, String> {
        let Some(system) = self.repo.opened_authority() else {
            return Err("the project's authority is not open".to_string());
        };
        let SharedWrites::Remote(state) = system.shared() else {
            return Err("this project keeps no shared state on a remote".to_string());
        };
        let write = RecordWrite {
            key: RecordKey::Hosted(name.to_string()),
            expected: None,
            body: Some(body.to_string()),
        };
        match smol::block_on(state.swap(vec![write])) {
            Ok(_) => Ok(true),
            Err(bongos_project_repo::StateError::Contention { .. }) => Ok(false),
            Err(error) => Err(error.to_string()),
        }
    }
}

/// Whether a lane record body holds a task.
pub fn lane_body_holds_task(body: &str) -> bool {
    body.parse::<toml::Table>()
        .ok()
        .is_some_and(|table| table.get("task").and_then(|value| value.as_str()).is_some())
}

/// The run a cancel is for and what the offer needs.
pub struct CancelTarget {
    pub run_id: u64,
    pub host: RepoRef,
    pub call: CallOptions,
    pub progress_seconds: u32,
    pub lane_holds_task: bool,
}

/// Finds the newest live run of a lane workflow and whether a lane ref holds a task. Blocks; use
/// it off the main thread. `Err` is the text to show.
pub fn read_target(repo: &ProjectRepo) -> Result<CancelTarget, String> {
    use bongos_forge::GhForge;
    use bongos_hosted::dispatch::lane_key;
    use bongos_hosted_model::generate::lane_file;
    use bongos_lanes::github_host::actions_call;

    let proposal = crate::set_up::proposal_for(repo)?;
    let forge = GhForge::new();
    let call = actions_call();
    let mut found = None;
    for kind in &proposal.plan.kinds {
        let file = lane_file(&kind.name);
        let name = file.rsplit('/').next().unwrap_or(&file).to_string();
        let runs = forge
            .runs_list(&call, &proposal.host, &name, 5)
            .map_err(|error| format!("listing the runs of {name}: {error}\n"))?;
        if let Some(run) = runs.into_iter().find(|run| run.status != "completed") {
            found = Some((run.id, kind.name.clone(), kind.cap));
            break;
        }
    }
    let Some((run_id, kind, cap)) = found else {
        return Err("no hosted lane run is live; nothing to cancel\n".to_string());
    };
    let keys: Vec<RecordKey> = (1..=cap.max(1))
        .filter_map(|slot| lane_key(&kind, slot))
        .collect();
    let fresh = smol::block_on(repo.read_fresh(&keys))
        .map_err(|error| format!("reading the lane refs: {error:#}\n"))?;
    let lane_holds_task = fresh
        .records
        .values()
        .any(|record| lane_body_holds_task(&record.body));
    Ok(CancelTarget {
        run_id,
        host: proposal.host.clone(),
        call,
        progress_seconds: proposal.plan.timing.progress_seconds,
        lane_holds_task,
    })
}
