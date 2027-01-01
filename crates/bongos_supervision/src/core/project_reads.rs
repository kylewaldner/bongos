//! The reads heal and roll both make of a project: master and its landings from the repository,
//! the lanes from the state writer, and the `Verifying` markers and hand-started runs from the
//! workflow engine. The coordinators' adapters and the ports call them, so both answer alike.

use bongos_core::jsonl;
use bongos_lanes::{DispatcherRecord, LanesStatus};
use bongos_lanes_model::{LaneId, LaneState};
use bongos_project_repo::{HistoryKind, ProjectRepo, StateWriter};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, WORKFLOW_FILE, WORKFLOWS_DIR};
use bongos_supervision_model::FileSet;
use bongos_supervision_model::compat::DECLARATION_FILE;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_workflow::WorkflowEngine;
use bongos_workflow::runtime::EVENTS_FILE;
use bongos_workflow_model::record::StartedBy;

use crate::core::ports::{Landing, LandingDetails};
use crate::core::roll_error::RollError;

fn git(repo: &ProjectRepo, args: &[&str]) -> Result<String, RollError> {
    let repository = &repo.location().repository;
    bongos_git::run_blocking(repo.git().run(repository, args)).map_err(RollError::Git)
}

/// The definitions-relative contents of `paths` and every workflow definition at `rev`.
fn tree(repo: &ProjectRepo, rev: &str, paths: &[String]) -> FileSet {
    let mut tree = FileSet::default();
    let folder = format!("{DEFINITIONS_DIR}/{WORKFLOWS_DIR}");
    let definitions: Vec<String> = git(repo, &["ls-tree", "-r", "--name-only", rev, &folder])
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.strip_prefix(&format!("{DEFINITIONS_DIR}/")))
        .filter(|path| path.split('/').count() == 3 && path.ends_with(WORKFLOW_FILE))
        .map(str::to_string)
        .collect();
    for path in paths
        .iter()
        .chain(&definitions)
        .map(String::as_str)
        .chain([DECLARATION_FILE])
    {
        let object = format!("{rev}:{DEFINITIONS_DIR}/{path}");
        if let Ok(text) = git(repo, &["show", &object]) {
            tree.insert(path, text);
        }
    }
    tree
}

/// The verified commit of `repo`; `None` before there is one.
pub(crate) fn master(repo: &ProjectRepo) -> Option<String> {
    repo.verified_commit().ok().flatten().map(|commit| commit.0)
}

/// Every commit landed on master of `repo`, oldest first.
pub(crate) fn landings(repo: &ProjectRepo) -> Result<Vec<Landing>, RollError> {
    let history = repo.history().map_err(RollError::History)?;
    Ok(history
        .into_iter()
        .rev()
        .enumerate()
        .map(|(index, row)| {
            let (change_id, subject) = match row.kind {
                HistoryKind::Landing { change_id, subject } => (change_id, subject),
                HistoryKind::SplitResolution { outside } => (
                    String::new(),
                    format!("resolution of a split master (outside commit {outside})"),
                ),
            };
            Landing {
                seq: index as u64 + 1,
                commit: row.commit,
                change_id,
                subject,
            }
        })
        .collect())
}

/// What the classification reads of `landing` in `repo`.
pub(crate) fn details(repo: &ProjectRepo, landing: &Landing) -> Result<LandingDetails, RollError> {
    let commit = landing.commit.as_str();
    let log = git(repo, &["log", "-1", "--format=%ct%n%B", commit])?;
    let (time, message) = log.split_once('\n').unwrap_or((log.as_str(), ""));
    let landed_at = time.trim().parse::<Timestamp>().unwrap_or(0) * 1000;
    let parent = format!("{commit}^");
    let names = git(
        repo,
        &["diff", "--name-only", "--no-renames", &parent, commit],
    )
    .or_else(|_| git(repo, &["show", "--pretty=format:", "--name-only", commit]))?;
    let prefix = format!("{DEFINITIONS_DIR}/");
    let files: Vec<String> = names
        .lines()
        .filter_map(|line| line.trim().strip_prefix(&prefix))
        .map(str::to_string)
        .collect();
    Ok(LandingDetails {
        message: message.to_string(),
        before: tree(repo, &parent, &files),
        after: tree(repo, commit, &files),
        files,
        landed_at,
    })
}

/// How many lanes `writer` records.
pub(crate) fn lane_count(writer: &StateWriter) -> Result<usize, RollError> {
    writer
        .read(bongos_lanes::read_state)
        .map(|state| state.lanes.len())
        .map_err(RollError::LaneCount)
}

/// The commit the dispatcher reads the lane table at; `None` with no dispatcher record.
pub(crate) fn table_commit(writer: &StateWriter) -> Option<String> {
    writer
        .transact(bongos_lanes::dispatcher_record)
        .ok()
        .flatten()
        .and_then(|record| record.table_commit)
}

/// Whether `lane` holds a job.
pub(crate) fn has_job(writer: &StateWriter, lane: &str) -> bool {
    let Some(id) = LaneId::parse(lane) else {
        return false;
    };
    writer
        .read(bongos_lanes::read_state)
        .ok()
        .and_then(|state| state.lanes.get(&id).map(|record| record.job.is_some()))
        .unwrap_or(false)
}

/// The dispatcher record; `None` when no dispatcher was ever started.
pub(crate) fn dispatcher(writer: &StateWriter) -> Result<Option<DispatcherRecord>, RollError> {
    writer
        .transact(bongos_lanes::dispatcher_record)
        .map_err(RollError::LaneCount)
}

/// Whether every lane of `status` is stopped, halted or paused.
pub(crate) fn at_rest(status: &LanesStatus) -> bool {
    status.lanes.iter().all(|lane| {
        matches!(
            lane.state,
            LaneState::Stopped | LaneState::Halted | LaneState::Paused
        )
    })
}

/// Whether every lane `writer` records is stopped, halted or paused.
pub(crate) fn lanes_at_rest(writer: &StateWriter) -> Result<bool, RollError> {
    writer
        .read(bongos_lanes::status_from_read)
        .map(|status| at_rest(&status))
        .map_err(RollError::LaneCount)
}

/// Whether the success-end checks ran for `run`: its current attempt's log has a `Verifying`
/// event.
pub(crate) fn verification_ran(engine: Option<&WorkflowEngine>, run: &str) -> bool {
    let Some(dir) = engine.and_then(|engine| engine.lifecycle().current_attempt_dir(run)) else {
        return false;
    };
    let Ok(text) = std::fs::read_to_string(dir.join(EVENTS_FILE)) else {
        return false;
    };
    log_has_verifying(&text)
}

/// Whether the run log `text` (one JSON event per line) has a `Verifying` event.
/// A line that is not JSON is skipped; a last line without its newline still counts when it
/// parses.
pub(crate) fn log_has_verifying(text: &str) -> bool {
    let options = jsonl::ReadOptions {
        invalid: jsonl::Invalid::Skip,
        torn_last: jsonl::TornLast::Skip,
    };
    jsonl::read_from::<serde_json::Value>(text.as_bytes(), 0, options).is_ok_and(|read| {
        read.items
            .iter()
            .any(|event| event.get("event").and_then(|name| name.as_str()) == Some("Verifying"))
    })
}

/// The live runs of `project` no lane, landing check or healer started, and not the lanes'
/// dispatcher run that `writer` records.
pub(crate) fn live_hand_started(
    engine: Option<&WorkflowEngine>,
    writer: &StateWriter,
    project: &str,
) -> Vec<String> {
    let Some(engine) = engine else {
        return Vec::new();
    };
    let dispatcher = writer
        .transact(bongos_lanes::dispatcher_record)
        .ok()
        .flatten()
        .map(|record| record.run_id);
    let lifecycle = engine.lifecycle();
    lifecycle
        .active_runs()
        .into_iter()
        .filter(|run| engine.run_project_id(run).as_deref() == Some(project))
        .filter(|run| Some(run) != dispatcher.as_ref())
        .filter(|run| {
            lifecycle.record(run).is_some_and(|record| {
                record.lane.is_none()
                    && !matches!(
                        record.started_by,
                        StartedBy::Lane | StartedBy::Landing | StartedBy::Healer
                    )
            })
        })
        .collect()
}
