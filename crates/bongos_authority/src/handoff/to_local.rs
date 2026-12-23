//! The handoff of a project's authority from `github` back to this machine (`local`).
//!
//! [`plan_to_local`] says what will happen; it reads the remote state but changes nothing.
//! [`hand_over_to_local`] does it, in this order:
//!
//! 1. refuses while the project is not under the `github` authority (opened here, landing on
//!    the remote main under the shared lock), while any lane of this machine runs a job
//!    ([`super::ActivityProbe`]), or while any fetched lane record of another engine holds a
//!    task or a job; each refusal names the lane and where it runs;
//! 2. holds new work in every activity source and takes the `handoff` lock on the remote (at
//!    the target handoff, as the handoff to github does): a leftover lock of this engine is taken
//!    again, another engine's is refused naming it and its age;
//! 3. plans again under the hold and the lock (so a hosted lane that started a job meanwhile is
//!    caught), fetches every record of the remote state at handoff N and imports it into
//!    `state.db` in one transaction through the project's state exporters: the queues replace
//!    this machine's ([`KindRoute`]'s layout); the triggers this machine lacks are added to its
//!    triggers state, which is neither replaced nor cleared, so it keeps its own record of each
//!    trigger it has (its `last_slot` and a firing in flight are newer than the snapshot the
//!    handoff to github left on the remote) and its pending conditions; and each task claim is
//!    adopted by this machine's lanes (a stopped owner record of the same lane, unless this
//!    machine's lanes state already has one). What has no place here is listed in the plan
//!    ([`LocalHandoffPlan::not_imported`]);
//! 4. checks the lane records once more, then lands the definitions change `[authority] system =
//!    "local", handoff = N+1` through the remote landing path (the shared `landing` lock, which
//!    a landing of another engine holding it delays up to the queue limit), from a working copy
//!    whose own commit carries `Bongos-Handoff: N+1`. The landing checks the lane records a last
//!    time under the `landing` lock, right before its push (a landing gate,
//!    [`crate::landing::gate_landings`]), so a hosted lane that took a task while the landing
//!    waited for the lock refuses it. Then it records the handoff ref `state/v1/handoff/<N+1>`
//!    at the landed commit, writes the meta record closed at N+1 (`closed = N+1`), so any engine
//!    still writing at handoff N is refused (`StateError::HandedOver`), and reopens this machine
//!    under the local authority;
//! 5. releases the lock and the hold on every path, an error included.
//!
//! Until the definitions change lands, github stays in force: a failure or a crash before it
//! (an unreachable remote, a held `landing` lock, a lane that took a task) leaves the definitions
//! naming github at N, no handoff ref and no close, and a rerun redoes every step, the import
//! included. A failure after the import takes the adopted owner records back out of the lanes
//! state, and a rerun replaces (or, with no claim left, removes) the ones a crash left behind,
//! so none outlives the claim it stood for. A landing that reports a failure though its push
//! reached the remote main is found there and confirmed, the adoption kept: once the handoff
//! ref is recorded, this machine adopts the remote main, so its main and definitions hold the
//! change before the close and the reopen; when they cannot, the handoff stops unclosed, and a
//! rerun (whose definitions still name github) finds the change on the remote main and resumes.
//! The change names the engine that made it, and only that engine resumes it (it alone holds the
//! imported state and the adopted claims); another engine is refused naming it.
//! Once the change landed, the engines that adopt the remote main read handoff N+1 in the
//! definitions and stop writing ("this project was handed over (handoff N+1); this machine now
//! follows it"); a rerun finds the landed change in the history of main (whatever landed after
//! it) while the remote state is not closed yet, and resumes: it records the handoff ref and
//! writes the close marker.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_project_repo::{LandingRoute, MAIN_BRANCH, RefSwap, StateError, StateExporter};
use bongos_project_repo_model::authority::{
    AuthorityRecord, EngineId, GITHUB, LOCAL, LandingPath, RecordKey, refs,
};
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use parking_lot::Mutex;
use util::rel_path::{RelPath, RelPathBuf};

#[cfg(test)]
use super::Crashed;
use super::{
    DefinitionsChange, GROUPS_EXPORTER, HandoffConfig, HandoffRefused, HandoffRequest,
    HandoffStep, InFlight, LANES_EXPORTER, TRIGGERS_EXPORTER, group_file, land_definitions, landed_by, push_swaps, remote_main_now,
    take_handoff_lock, target_store, writer,
};
use crate::cache::{KindRoute, RecordRoute as _};
use crate::connection::hold_new_work;
use crate::flip::record_handoff_ref;
use crate::landing::{LandingGate, gate_landings};
use crate::locks::RemoteLocks;
use crate::store::{CLOSED_KEY, RemoteStore, closed_marker};

/// The subject of the definitions change a handoff to the local authority lands.
pub const TO_LOCAL_SUBJECT: &str = "hand the authority over to local";

/// What a handoff to the local authority will do.
#[derive(Clone, Debug, PartialEq)]
pub struct LocalHandoffPlan {
    /// The steps, in order.
    pub steps: Vec<HandoffStep>,
    /// The handoff number the definitions name now.
    pub current: u64,
    /// The handoff number after the handoff: `current + 1`.
    pub target: u64,
    /// The remote that holds the github state.
    pub remote: String,
    /// This engine.
    pub engine: EngineId,
    /// The records of the remote state imported into `state.db`, with their bodies, by ref
    /// name; task records are the claims adopted.
    pub records: Vec<(RecordKey, String)>,
    /// The task claims of the remote state, adopted by this machine's lanes.
    pub claims: Vec<RecordKey>,
    /// Each part of the remote state that is not imported, saying why.
    pub not_imported: Vec<String>,
    /// The `[authority]` table the definitions change lands.
    pub authority: AuthorityRecord,
    /// A resumed handoff: the main commit that landed the definitions change already, which
    /// the handoff confirms (handoff ref, close) without importing again.
    pub resume: Option<String>,
}

/// What a handoff to the local authority came to.
#[derive(Clone, Debug, PartialEq)]
pub enum LocalHandoffOutcome {
    /// A dry run: the plan, nothing done.
    Planned(LocalHandoffPlan),
    /// The authority is local now, at `plan.target`, from main commit `landed`.
    HandedOver {
        plan: LocalHandoffPlan,
        landed: String,
    },
}

/// The plan of a handoff of `config`'s project to the local authority. It reads the local
/// definitions and fetches the remote state (refusing while a lane record holds a job), and
/// changes nothing. A project whose main, or whose remote main while the github state is still
/// open, ends with the landed definitions change of such a handoff from `config.remote` gets the
/// plan of resuming it.
pub async fn plan_to_local(config: &HandoffConfig) -> Result<LocalHandoffPlan> {
    if config.remote.trim().is_empty() {
        return Err(HandoffRefused::NoRemote.into());
    }
    let record = config.repo.authority_record()?;
    if record.system != GITHUB {
        if let Some(landed) = landed_to_local(config, &record, MAIN_BRANCH).await {
            match closed_at(config, record.handoff).await {
                Ok(false) => {
                    ensure_own_landing(config, record.handoff, &landed).await?;
                    return Ok(resume_plan(config, record, landed));
                }
                Ok(true) => {}
                // The remote is gone or cannot be reached, and this machine closed (or saw
                // closed) the github state: the project is local already, nothing left to do.
                Err(error) if closed_here(config, record.handoff).await => log::warn!(
                    "project {}: the handoff to the local authority landed as main commit \
                     {landed} and was finished; {} cannot be reached: {error:#}",
                    config.repo.location().id,
                    config.remote
                ),
                Err(error) => {
                    return Err(error.context(format!(
                        "the handoff to the local authority landed as main commit {landed}, but \
                         whether it was finished on {} cannot be checked; run the handoff again \
                         once the remote can be reached",
                        config.remote
                    )));
                }
            }
        }
        return Err(HandoffRefused::NotGithub {
            system: record.system,
        }
        .into());
    }
    if record.remote.as_deref() != Some(config.remote.as_str()) {
        bail!(
            "the project's authority names the remote `{}`, not `{}`; hand it over from the \
             remote it names",
            record.remote.as_deref().unwrap_or_default(),
            config.remote
        );
    }
    let lands_on_remote = config.repo.opened_authority().is_some_and(|opened| {
        opened.record().system == GITHUB && matches!(opened.landing(), LandingRoute::Remote(_))
    });
    if !lands_on_remote {
        bail!(
            "the github authority of this project is not open here with landing = \"lock\"; \
             the handoff lands its definitions change on the remote main, so open the project \
             under it first"
        );
    }
    let target = record
        .handoff
        .checked_add(1)
        .ok_or_else(|| anyhow!("the handoff number cannot grow past {}", record.handoff))?;
    let authority = AuthorityRecord {
        system: LOCAL.to_string(),
        handoff: target,
        remote: None,
        landing: LandingPath::default(),
        extra: record.extra.clone(),
    };
    let remote = fetch_state(config, record.handoff).await?;
    // A run whose landing reached the remote main though this machine's main never followed it
    // (a lost push answer, a crash) left the remote state open at handoff N (`fetch_state`
    // refuses a closed one): it is resumed, not landed a second time.
    if let Some(landed) = landed_on_remote(config, &authority).await? {
        ensure_own_landing(config, target, &landed).await?;
        return Ok(resume_plan(config, authority, landed));
    }
    let running = lane_jobs(&remote, &config.engine);
    if !running.is_empty() {
        return Err(HandoffRefused::WorkRunning { activity: running }.into());
    }
    let (records, claims, not_imported) = split_remote(config, remote, record.handoff);
    let steps = vec![
        HandoffStep::RefuseWhileWorkRuns,
        HandoffStep::HoldNewWork,
        HandoffStep::TakeLock,
        HandoffStep::Fetch,
        HandoffStep::Import {
            records: records.len() - claims.len(),
            claims: claims.len(),
        },
        HandoffStep::LandDefinitions,
        HandoffStep::RecordHandoff,
        HandoffStep::Close,
        HandoffStep::Reopen,
        HandoffStep::Release,
    ];
    Ok(LocalHandoffPlan {
        steps,
        current: record.handoff,
        target,
        remote: config.remote.clone(),
        engine: config.engine.clone(),
        records,
        claims,
        not_imported,
        authority,
        resume: None,
    })
}

/// The `[authority]` table of `definitions/project.toml` at `commit`.
async fn authority_at(config: &HandoffConfig, commit: &str) -> Option<AuthorityRecord> {
    let text = config
        .repo
        .git()
        .run(
            &config.repo.location().repository,
            &["show", &format!("{commit}:definitions/project.toml")],
        )
        .await
        .ok()?;
    AuthorityRecord::parse_project_toml(&text).ok()
}

/// The main commit that landed the definitions change of a handoff from `config.remote` to the
/// local authority at `record`'s handoff, found in the first-parent history of `tip` (local
/// main, or a commit of the remote main) whatever landed after it: the newest commit whose definitions name `record` (local) while its
/// parent's did not; its subject is the handoff's, and its parent named github at that remote
/// one handoff before. `None` otherwise.
async fn landed_to_local(
    config: &HandoffConfig,
    record: &AuthorityRecord,
    tip: &str,
) -> Option<String> {
    if record.system != LOCAL || record.handoff == 0 {
        return None;
    }
    let git = config.repo.git();
    let repository = &config.repo.location().repository;
    let history = git
        .run(
            repository,
            &[
                "log",
                "--first-parent",
                "--format=%H",
                tip,
                "--",
                "definitions/project.toml",
            ],
        )
        .await
        .ok()?;
    for commit in history
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        if authority_at(config, commit).await.as_ref() != Some(record) {
            return None;
        }
        let before = authority_at(config, &format!("{commit}^1")).await?;
        if before == *record {
            continue;
        }
        let subject = git
            .run(repository, &["log", "-1", "--format=%s", commit])
            .await
            .ok()?;
        return (subject.trim() == TO_LOCAL_SUBJECT
            && before.system == GITHUB
            && before.handoff + 1 == record.handoff
            && before.remote.as_deref() == Some(config.remote.as_str()))
        .then(|| commit.to_string());
    }
    None
}

/// Whether the github state on `config.remote` is closed at `target` (or later) already: the
/// handoff to the local authority that landed was finished.
async fn closed_at(config: &HandoffConfig, target: u64) -> Result<bool> {
    let store = target_store(config, target.saturating_sub(1));
    let inner = &store.inner;
    let remote = inner.fetch().await?;
    let Some(meta) = remote.get(&RecordKey::Meta.ref_name()) else {
        return Ok(false);
    };
    let Some(Some(record)) = inner.load(std::slice::from_ref(meta)).await?.pop() else {
        return Ok(false);
    };
    Ok(closed_marker(&record.body).is_some_and(|closed| closed >= target))
}

/// The plan of resuming the handoff that landed as main commit `landed`: record the handoff
/// ref, close the remote state and reopen.
fn resume_plan(
    config: &HandoffConfig,
    record: AuthorityRecord,
    landed: String,
) -> LocalHandoffPlan {
    LocalHandoffPlan {
        steps: vec![
            HandoffStep::RefuseWhileWorkRuns,
            HandoffStep::HoldNewWork,
            HandoffStep::TakeLock,
            HandoffStep::RecordHandoff,
            HandoffStep::Close,
            HandoffStep::Reopen,
            HandoffStep::Release,
        ],
        current: record.handoff - 1,
        target: record.handoff,
        remote: config.remote.clone(),
        engine: config.engine.clone(),
        records: Vec::new(),
        claims: Vec::new(),
        not_imported: Vec::new(),
        authority: record,
        resume: Some(landed),
    }
}

/// Every record of the remote state at `handoff`, with its body, by ref name. Refused when the
/// remote state was handed over past `handoff` (its meta record names a later handoff, or is
/// closed at one).
async fn fetch_state(config: &HandoffConfig, handoff: u64) -> Result<Vec<(RecordKey, String)>> {
    let store = target_store(config, handoff);
    let inner = &store.inner;
    let remote = inner.fetch().await?;
    if let Some(meta) = remote.get(&RecordKey::Meta.ref_name())
        && let Some(Some(record)) = inner.load(std::slice::from_ref(meta)).await?.pop()
    {
        let later = closed_marker(&record.body)
            .into_iter()
            .chain([record.handoff])
            .filter(|number| *number > handoff)
            .max();
        if let Some(later) = later {
            return Err(HandoffRefused::AlreadyHandedOver { target: later }.into());
        }
    }
    let records = store.fetch_all().await?;
    Ok(records
        .into_iter()
        .map(|(key, record)| (key, record.body))
        .collect())
}

/// One line for each lane record of `remote` that holds a task or a job on an engine other than
/// `engine` (this machine's lanes are asked through the activity sources), naming the lane, its
/// engine and where it runs. A record that cannot be read counts as running a job.
pub(crate) fn lane_jobs(remote: &[(RecordKey, String)], engine: &EngineId) -> Vec<String> {
    let mut running = Vec::new();
    for (key, body) in remote {
        let RecordKey::Lane {
            engine: owner,
            lane,
        } = key
        else {
            continue;
        };
        if owner == engine {
            continue;
        }
        let Ok(table) = body.parse::<toml::Table>() else {
            running.push(format!(
                "lane {lane} of engine {owner}: its record cannot be read, so it may run a job"
            ));
            continue;
        };
        let runs_on = table
            .get("runs_on")
            .and_then(toml::Value::as_str)
            .map_or_else(|| format!("engine {owner}"), str::to_string);
        let job = table.get("job").and_then(toml::Value::as_table).map(|job| {
            job.get("run_id")
                .and_then(toml::Value::as_str)
                .map_or_else(|| "a job".to_string(), |run| format!("job {run}"))
        });
        let task = table.get("task").and_then(toml::Value::as_str);
        match (job, task) {
            (Some(job), _) => running.push(format!(
                "lane {lane} of engine {owner} runs {job}, running on {runs_on}"
            )),
            (None, Some(task)) => running.push(format!(
                "lane {lane} of engine {owner} holds task {task}, running on {runs_on}"
            )),
            (None, None) => {}
        }
    }
    running
}

/// The records of `remote` the handoff imports (the task records being the claims adopted),
/// the claims, and a line for each part of the remote state that is not imported.
fn split_remote(
    config: &HandoffConfig,
    remote: Vec<(RecordKey, String)>,
    handoff: u64,
) -> (Vec<(RecordKey, String)>, Vec<RecordKey>, Vec<String>) {
    let exporters = config.repo.exporters();
    let kept = |namespace: &str| {
        exporters
            .iter()
            .any(|exporter| exporter.namespace() == namespace)
    };
    let route = KindRoute;
    let mut records = Vec::new();
    let mut claims = Vec::new();
    let mut unkept: BTreeMap<String, usize> = BTreeMap::new();
    for (key, body) in remote {
        match &key {
            RecordKey::Task(_) => {
                claims.push(key.clone());
                records.push((key, body));
            }
            // The group run records are read fresh by their store under github and never cached,
            // so they come back through the groups exporter here: a design that ran there is
            // not run again on this machine.
            RecordKey::Group(_) => {
                if kept(GROUPS_EXPORTER) {
                    records.push((key, body));
                } else {
                    *unkept.entry(GROUPS_EXPORTER.to_string()).or_default() += 1;
                }
            }
            // Merged into this machine's triggers state by its exporter, not through the cache's
            // route (which keeps them out of the app's triggers).
            RecordKey::Trigger(_) => {
                if kept(TRIGGERS_EXPORTER) {
                    records.push((key, body));
                } else {
                    *unkept.entry(TRIGGERS_EXPORTER.to_string()).or_default() += 1;
                }
            }
            _ => {
                let Some((namespace, _)) = route.route(&key) else {
                    continue;
                };
                if kept(&namespace) {
                    records.push((key, body));
                } else {
                    *unkept.entry(namespace).or_default() += 1;
                }
            }
        }
    }
    let mut not_imported: Vec<String> = unkept
        .into_iter()
        .map(|(namespace, count)| {
            format!("{count} {namespace} records: no state exporter of this bongos keeps them")
        })
        .collect();
    not_imported.push(
        "lane records: each engine's lane records stay on the remote; this machine's lanes keep \
         their own, and the claims are adopted through the task records"
            .to_string(),
    );
    not_imported.push(format!(
        "ledgers: each engine's ledger stays on the remote at handoff {handoff}"
    ));
    (records, claims, not_imported)
}

/// Hands `config`'s project over from github to the local authority (see the module docs). A
/// dry run answers the plan and does nothing else.
pub async fn hand_over_to_local(
    config: HandoffConfig,
    request: HandoffRequest,
) -> Result<LocalHandoffOutcome> {
    let first = plan_to_local(&config).await?;
    if request.dry_run {
        return Ok(LocalHandoffOutcome::Planned(first));
    }
    let _in_flight = InFlight::start(&config)?;
    #[cfg(test)]
    if let Some(after_plan) = config.faults.after_plan.clone() {
        after_plan();
    }
    let project_id = config.repo.location().id.clone();
    // Held before the activity is read, so no job starts here between the check and the import.
    let _hold = hold_new_work(&project_id, config.hold_sources.clone());
    let activity = config.activity.running();
    if !activity.is_empty() {
        return Err(HandoffRefused::WorkRunning { activity }.into());
    }
    let store = target_store(&config, first.target);
    let locks = RemoteLocks::new(
        &store,
        writer(&config.repo)?,
        config.lock_clock.clone(),
        config.lock_expiry_seconds,
    );
    take_handoff_lock(&locks, &config.engine, TO_LOCAL_SUBJECT).await?;
    let result = match under_lock(&config, &store, first.target, request).await {
        #[cfg(test)]
        Err(error) if error.is::<Crashed>() => return Err(error),
        result => result,
    };
    if let Err(error) = locks.release_unleased(super::HANDOFF_LOCK).await {
        log::error!("releasing the handoff lock of project {project_id}: {error}");
    }
    let (plan, landed) = result?;
    Ok(LocalHandoffOutcome::HandedOver { plan, landed })
}

/// The handoff under the hold and the lock: the plan made again (a lane may have started a job
/// since the first, and the remote state may have changed), then a fresh handoff or a resumed
/// one.
async fn under_lock(
    config: &HandoffConfig,
    store: &RemoteStore,
    target: u64,
    request: HandoffRequest,
) -> Result<(LocalHandoffPlan, String)> {
    let plan = plan_to_local(config).await?;
    if plan.target != target {
        bail!(
            "the project's definitions changed during the handoff (handoff {} instead of {target}); \
             try again",
            plan.target
        );
    }
    match plan.resume.clone() {
        Some(landed) => {
            confirm(config, store, &plan, &landed).await?;
            Ok((plan, landed))
        }
        None => {
            let landed = run(config, store, &plan, request).await?;
            Ok((plan, landed))
        }
    }
}

/// The steps under the lock: import, check the lanes again, land (with the last check under the
/// `landing` lock), confirm. Answers the landed commit. A landing that failed is looked for on
/// the remote main: one whose push reached it though it reported a failure is a landing, and the
/// handoff goes on to confirm it with the adoption kept. A failure before the landing (a refusal
/// at once, any other failure once the remote main shows no landing) takes the adopted owner
/// records back out of the lanes state (kept when the remote main cannot be read, a rerun
/// replacing them or resuming with them).
async fn run(
    config: &HandoffConfig,
    store: &RemoteStore,
    plan: &LocalHandoffPlan,
    request: HandoffRequest,
) -> Result<String> {
    import(config, plan, request.now)?;
    #[cfg(test)]
    if config.faults.crash_after_import {
        return Err(Crashed.into());
    }
    #[cfg(test)]
    if let Some(after_import) = config.faults.after_import.clone() {
        after_import();
    }
    let landed = land_checked(config, plan, request).await;
    #[cfg(test)]
    let landed = match landed {
        Ok(_) if config.faults.fail_after_landing => {
            Err(StateError::RemoteUnreachable("the push timed out".to_string()).into())
        }
        landed => landed,
    };
    let landed = match landed {
        Ok(landed) => landed,
        // Refused before its push: nothing reached the remote main.
        Err(error) if error.is::<HandoffRefused>() => {
            if let Err(undo) = undo_adoption(config, plan) {
                log::error!(
                    "the handoff of project {} to the local authority was refused before the \
                     landing, and taking the adopted claims back out of the lanes state failed \
                     (a rerun replaces them): {undo:#}",
                    config.repo.location().id
                );
            }
            return Err(error);
        }
        Err(error) => {
            match landed_on_remote(config, &plan.authority).await {
                Ok(Some(landed)) => {
                    ensure_own_landing(config, plan.target, &landed).await?;
                    log::warn!(
                        "the landing of the handoff of project {} to the local authority \
                         reported a failure, but the remote main has it as commit {landed}: \
                         {error:#}",
                        config.repo.location().id
                    );
                    confirm(config, store, plan, &landed).await?;
                    return Ok(landed);
                }
                Ok(None) => {}
                Err(check) => {
                    log::error!(
                        "the handoff of project {} to the local authority did not land, and \
                         whether the remote main has it cannot be read, so the adopted claims \
                         stay in the lanes state (a rerun replaces them): {check:#}",
                        config.repo.location().id
                    );
                    return Err(error);
                }
            }
            if let Err(undo) = undo_adoption(config, plan) {
                log::error!(
                    "the handoff of project {} to the local authority stopped before the \
                     landing, and taking the adopted claims back out of the lanes state failed \
                     (a rerun replaces them): {undo:#}",
                    config.repo.location().id
                );
            }
            return Err(error);
        }
    };
    confirm(config, store, plan, &landed).await?;
    Ok(landed)
}

/// The main commit that landed the definitions change naming `authority` on the remote main
/// (its push reached the remote), found in the first-parent history of the remote main as
/// [`landed_to_local`] finds it; `None` when the remote main has no such landing.
async fn landed_on_remote(
    config: &HandoffConfig,
    authority: &AuthorityRecord,
) -> Result<Option<String>> {
    let Some(tip) = remote_main_now(config).await? else {
        return Ok(None);
    };
    config
        .repo
        .git()
        .fetch_refspecs(
            &config.repo.location().repository,
            &config.remote,
            &[format!("refs/heads/{MAIN_BRANCH}")],
            config.executor.timer(config.network_timeout),
        )
        .await
        .context("fetching the remote main")?;
    Ok(landed_to_local(config, authority, &tip).await)
}

/// Refuses to finish the handoff to `target` that landed as main commit `landed` unless this
/// engine made that landing: only it imported the remote state and adopted the claims. A landing
/// whose message names no engine (made before engines were named there) is taken as this one's.
async fn ensure_own_landing(config: &HandoffConfig, target: u64, landed: &str) -> Result<()> {
    match landed_by(config, landed).await {
        Some(engine) if engine != config.engine => Err(HandoffRefused::LandedByAnotherEngine {
            engine,
            target,
            commit: landed.to_string(),
        }
        .into()),
        _ => Ok(()),
    }
}

/// Checks the lane records again, then lands the definitions change of `plan` with a landing
/// gate that checks them a last time under the shared `landing` lock, right before the push: a
/// hosted lane may take a task while the landing waits for the lock. Answers the landed commit.
async fn land_checked(
    config: &HandoffConfig,
    plan: &LocalHandoffPlan,
    request: HandoffRequest,
) -> Result<String> {
    // A lane that took a task since the import is refused here, before the landing waits.
    let running = lane_jobs(&fetch_state(config, plan.current).await?, &config.engine);
    if !running.is_empty() {
        return Err(HandoffRefused::WorkRunning { activity: running }.into());
    }
    let refused = Arc::new(Mutex::new(None));
    let _gate = gate_landings(
        &config.repo.location().repository,
        lane_gate(config, plan, refused.clone()),
    );
    let change = DefinitionsChange {
        authority: &plan.authority,
        target: plan.target,
        subject: TO_LOCAL_SUBJECT,
    };
    let landed = land_definitions(config, change, request).await;
    if let Some(activity) = refused.lock().take() {
        return Err(HandoffRefused::WorkRunning { activity }.into());
    }
    landed
}

/// The landing gate of the handoff of `plan`: a push of a commit whose definitions name the
/// plan's authority (the handoff's own landing; any other landing passes) is refused while a
/// lane record of another engine holds a task or a job, the lines naming them kept in `refused`.
fn lane_gate(
    config: &HandoffConfig,
    plan: &LocalHandoffPlan,
    refused: Arc<Mutex<Option<Vec<String>>>>,
) -> LandingGate {
    let config = config.clone();
    let authority = plan.authority.clone();
    let current = plan.current;
    Arc::new(move |commit: String| {
        let config = config.clone();
        let authority = authority.clone();
        let refused = refused.clone();
        async move {
            if authority_at(&config, &commit).await.as_ref() != Some(&authority) {
                return Ok(());
            }
            let remote = fetch_state(&config, current).await.map_err(|error| {
                match error.downcast::<StateError>() {
                    Ok(error) => error,
                    Err(error) => StateError::Denied(format!("{error:#}")),
                }
            })?;
            let running = lane_jobs(&remote, &config.engine);
            if running.is_empty() {
                return Ok(());
            }
            let refusal = HandoffRefused::WorkRunning {
                activity: running.clone(),
            };
            *refused.lock() = Some(running);
            Err(StateError::Denied(refusal.to_string()))
        }
        .boxed()
    })
}

/// Imports the records of `plan` into `state.db` in one transaction through the project's state
/// exporters: each namespace of [`KindRoute`] with an exporter, and the groups namespace, is
/// replaced by the remote's records (none clears it), the triggers this machine lacks are added to its triggers state
/// ([`added_triggers`]), and the task claims are adopted into the lanes state, which loses the
/// owner records an earlier run adopted (with no claim left, too).
fn import(config: &HandoffConfig, plan: &LocalHandoffPlan, now: DateTime<Utc>) -> Result<()> {
    let exporters = config.repo.exporters();
    let find = |namespace: &str| {
        exporters
            .iter()
            .find(|exporter| exporter.namespace() == namespace)
            .cloned()
    };
    let route = KindRoute;
    let mut files: BTreeMap<String, (Arc<dyn StateExporter>, Vec<(RelPathBuf, String)>)> = route
        .namespaces()
        .into_iter()
        .filter_map(|namespace| {
            let exporter = find(&namespace)?;
            Some((namespace, (exporter, Vec::new())))
        })
        .collect();
    let mut adopted = Vec::new();
    let mut triggers = Vec::new();
    let mut groups = Vec::new();
    for (key, body) in &plan.records {
        match key {
            RecordKey::Task(task) => {
                adopted.push((task.clone(), body.clone()));
                continue;
            }
            RecordKey::Group(group) => {
                groups.push((group_file(group)?, body.clone()));
                continue;
            }
            RecordKey::Trigger(name) => {
                triggers.push((name.clone(), body.clone()));
                continue;
            }
            _ => {}
        }
        let Some((namespace, path)) = route.route(key) else {
            continue;
        };
        if let Some((_, entry)) = files.get_mut(&namespace) {
            entry.push((path, body.clone()));
        }
    }
    let mut imports: Vec<Import> = files
        .into_values()
        .map(|(exporter, files)| Import {
            exporter,
            files,
            only_missing: false,
        })
        .collect();
    // The remote's group records replace this machine's (none clears them), as a namespace of
    // the cache's route does.
    if let Some(exporter) = find(GROUPS_EXPORTER) {
        imports.push(Import {
            exporter,
            files: groups,
            only_missing: false,
        });
    }
    if let Some(exporter) = find(TRIGGERS_EXPORTER)
        && let Some(file) = added_triggers(config, &exporter, &triggers)?
    {
        imports.push(Import {
            exporter,
            files: vec![file],
            only_missing: true,
        });
    }
    match find(LANES_EXPORTER) {
        Some(exporter) => {
            let (file, changed) = lanes_file(config, &exporter, &adopted, plan.target, now)?;
            if changed {
                imports.push(Import {
                    exporter,
                    files: vec![file],
                    only_missing: false,
                });
            }
        }
        None if !adopted.is_empty() => bail!(
            "the remote holds the claims of {} tasks and no `{LANES_EXPORTER}` state exporter \
             is registered to adopt them; nothing was handed over",
            adopted.len()
        ),
        None => {}
    }
    import_files(config, &imports)
}

/// The files one exporter takes in an import.
struct Import {
    exporter: Arc<dyn StateExporter>,
    files: Vec<(RelPathBuf, String)>,
    /// Only what the state lacks is added ([`StateExporter::import_missing`]); otherwise the
    /// files replace the exporter's state.
    only_missing: bool,
}

/// Imports each exporter's files in one transaction.
fn import_files(config: &HandoffConfig, imports: &[Import]) -> Result<()> {
    writer(&config.repo)?.transact(|tx| {
        for import in imports {
            let exporter = &import.exporter;
            let imported = if import.only_missing {
                exporter.import_missing(tx, &import.files)
            } else {
                exporter.import(tx, &import.files)
            };
            imported.with_context(|| {
                format!(
                    "importing the remote {} into this machine's state",
                    exporter.namespace()
                )
            })?;
        }
        Ok(())
    })?;
    Ok(())
}

/// The one file of this machine's state that `exporter` (of namespace `file`) exports, as a
/// table; an empty table when it exports none.
fn exported_table(
    config: &HandoffConfig,
    exporter: &Arc<dyn StateExporter>,
    file: &str,
) -> Result<toml::Table> {
    let state = config
        .repo
        .state()
        .ok_or_else(|| anyhow!("the project has no state store"))?;
    let exported = state
        .read(|read| exporter.export(read))
        .with_context(|| format!("reading this machine's {file}"))?;
    let mut table = toml::Table::new();
    for (path, text) in exported {
        if path.as_unix_str() != file {
            bail!("{} is not the file {file}", path.as_unix_str());
        }
        table = text
            .parse()
            .with_context(|| format!("reading this machine's {file}"))?;
    }
    Ok(table)
}

/// The table `name` of `table`, made empty when missing.
fn table_entry<'a>(
    table: &'a mut toml::Table,
    name: &str,
    file: &str,
) -> Result<&'a mut toml::Table> {
    match table
        .entry(name)
        .or_insert_with(|| toml::Value::Table(toml::Table::new()))
    {
        toml::Value::Table(entry) => Ok(entry),
        _ => bail!("the `{name}` of this machine's {file} is not a table"),
    }
}

/// The table of the triggers file that holds each trigger's record by name.
const TRIGGER_TABLE: &str = "trigger";

/// A triggers file of the remote trigger records `remote` (name, record) this machine's triggers
/// state lacks, each without the marker of a firing in flight, which the import adds through
/// [`StateExporter::import_missing`]: nothing of this machine's triggers state is replaced or
/// cleared, so its record of a trigger (its `last_slot` and a firing in flight are its own,
/// newer than the snapshot the handoff to github left on the remote, which nothing writes under
/// github), its firing markers and its pending conditions all stay. `None` when the remote adds
/// no trigger, so the triggers state is not touched at all.
fn added_triggers(
    config: &HandoffConfig,
    exporter: &Arc<dyn StateExporter>,
    remote: &[(String, String)],
) -> Result<Option<(RelPathBuf, String)>> {
    let mut local = exported_table(config, exporter, TRIGGERS_EXPORTER)?;
    let known = table_entry(&mut local, TRIGGER_TABLE, TRIGGERS_EXPORTER)?;
    let mut added = toml::Table::new();
    for (name, body) in remote {
        if known.contains_key(name) {
            continue;
        }
        let mut record: toml::Table = body
            .parse()
            .with_context(|| format!("the record of trigger {name} cannot be read"))?;
        record.remove("firing");
        added.insert(name.clone(), toml::Value::Table(record));
    }
    if added.is_empty() {
        return Ok(None);
    }
    let file = toml::Table::from_iter([(TRIGGER_TABLE.to_string(), toml::Value::Table(added))]);
    let text = toml::to_string(&file).context("writing the triggers state")?;
    Ok(Some((
        RelPath::unix(TRIGGERS_EXPORTER)?.to_rel_path_buf(),
        text,
    )))
}

/// The lanes file of this machine's lanes state with the claims `adopted` (task id, task record)
/// adopted at handoff `target`: the owner records an earlier run of this handoff adopted are
/// taken out first (a claim may have moved or ended since), then an owner record of the claim's
/// lane is added for each task this machine's lanes do not own. Says whether the file differs
/// from this machine's lanes state.
fn lanes_file(
    config: &HandoffConfig,
    exporter: &Arc<dyn StateExporter>,
    adopted: &[(String, String)],
    target: u64,
    now: DateTime<Utc>,
) -> Result<((RelPathBuf, String), bool)> {
    let mut table = exported_table(config, exporter, LANES_EXPORTER)?;
    let owners = table_entry(&mut table, "owners", LANES_EXPORTER)?;
    let before = owners.len();
    owners.retain(|_, owner| !is_adoption(owner, target));
    let mut changed = owners.len() != before;
    for (task, body) in adopted {
        if owners.contains_key(task) {
            continue;
        }
        let Some(owner) = adopted_owner(task, body, target, now)? else {
            continue;
        };
        owners.insert(task.clone(), toml::Value::Table(owner));
        changed = true;
    }
    let text = toml::to_string(&table).context("writing the lanes state")?;
    Ok((
        (RelPath::unix(LANES_EXPORTER)?.to_rel_path_buf(), text),
        changed,
    ))
}

/// Takes the owner records the import of `plan` adopted back out of this machine's lanes state,
/// after the handoff stopped before its landing: github stays in force, and the claims stay the
/// remote's.
fn undo_adoption(config: &HandoffConfig, plan: &LocalHandoffPlan) -> Result<()> {
    let Some(exporter) = config
        .repo
        .exporters()
        .into_iter()
        .find(|exporter| exporter.namespace() == LANES_EXPORTER)
    else {
        return Ok(());
    };
    let (file, changed) = lanes_file(config, &exporter, &[], plan.target, Utc::now())?;
    if changed {
        import_files(
            config,
            &[Import {
                exporter,
                files: vec![file],
                only_missing: false,
            }],
        )?;
    }
    Ok(())
}

/// The end of the reason of an owner record adopted at handoff `target`.
fn adoption_mark(target: u64) -> String {
    format!("adopted by this machine at handoff {target}")
}

/// Whether `owner` is an owner record a handoff to the local authority at `target` adopted.
fn is_adoption(owner: &toml::Value, target: u64) -> bool {
    owner.get("by").and_then(toml::Value::as_str) == Some("system")
        && owner
            .get("reason")
            .and_then(toml::Value::as_str)
            .is_some_and(|reason| reason.ends_with(&adoption_mark(target)))
}

/// The owner record of this machine's lanes for the claim `body` of task `task`: the claim's
/// lane holds it, stopped, so no other lane takes it and a person or the dispatcher goes on with
/// it on this machine. A record with no lane was released by its engine: prepared work, and
/// stopped or halted work with a prepared commit, is kept with no lane (and its commit) for a
/// lane to take over, and anything else adopts nothing.
fn adopted_owner(
    task: &str,
    body: &str,
    target: u64,
    now: DateTime<Utc>,
) -> Result<Option<toml::Table>> {
    let mut claim: toml::Table = body
        .parse()
        .with_context(|| format!("the claim of task {task} cannot be read"))?;
    let Some(lane) = claim.remove("lane") else {
        return Ok(released_owner(&claim, target, now));
    };
    let engine = claim
        .get("engine")
        .and_then(toml::Value::as_str)
        .unwrap_or("another engine")
        .to_string();
    Ok(Some(toml::Table::from_iter([
        ("lane".to_string(), lane),
        ("state".to_string(), toml::Value::from("stopped")),
        ("since".to_string(), toml::Value::from(now.to_rfc3339())),
        ("by".to_string(), toml::Value::from("system")),
        (
            "reason".to_string(),
            toml::Value::from(format!(
                "claimed under github by engine {engine}; {}",
                adoption_mark(target)
            )),
        ),
    ])))
}

/// The owner record for a released claim `claim` (one with no lane): a prepared owner with its
/// commit when the work was prepared, a stopped or halted owner with no lane when the work was
/// stopped or halted at a prepared commit (the lane that takes it over goes on from that commit),
/// otherwise `None`.
fn released_owner(claim: &toml::Table, target: u64, now: DateTime<Utc>) -> Option<toml::Table> {
    let state = claim.get("state").and_then(toml::Value::as_str)?;
    let commit = claim.get("prepared_commit");
    let kept = match state {
        "prepared" => true,
        "stopped" | "halted" => commit.is_some(),
        _ => false,
    };
    if !kept {
        return None;
    }
    let mut owner = toml::Table::from_iter([
        ("state".to_string(), toml::Value::from(state)),
        ("since".to_string(), toml::Value::from(now.to_rfc3339())),
        ("by".to_string(), toml::Value::from("system")),
        (
            "reason".to_string(),
            toml::Value::from(format!(
                "{state} under github and released; {}",
                adoption_mark(target)
            )),
        ),
    ]);
    if let Some(commit) = commit {
        owner.insert("prepared_commit".to_string(), commit.clone());
    }
    Some(owner)
}

/// The body of the meta record that closes the github state at `plan.target`.
fn close_body(plan: &LocalHandoffPlan) -> String {
    let table = toml::Table::from_iter([
        (
            CLOSED_KEY.to_string(),
            toml::Value::Integer(i64::try_from(plan.target).unwrap_or(i64::MAX)),
        ),
        (
            "note".to_string(),
            toml::Value::from(format!(
                "handed over from {GITHUB} to {LOCAL} by engine {}",
                plan.engine
            )),
        ),
    ]);
    toml::to_string(&table).unwrap_or_default()
}

/// Records the handoff ref of the plan's target at main commit `landed`, brings this machine's
/// main up to `landed` ([`follow_landing`]), closes the remote state at the target and reopens
/// the project. A failure leaves the landing in place; running the handoff again resumes here.
async fn confirm(
    config: &HandoffConfig,
    store: &RemoteStore,
    plan: &LocalHandoffPlan,
    landed: &str,
) -> Result<()> {
    record_handoff_ref(
        store,
        &config.executor,
        config.network_timeout,
        plan.target,
        landed,
    )
    .await
    .with_context(|| {
        format!(
            "the handoff landed as main commit {landed} but recording the handoff ref failed; \
             run the handoff again to finish it"
        )
    })?;
    #[cfg(test)]
    if config.faults.crash_before_close {
        return Err(Crashed.into());
    }
    // The reopen reads this machine's definitions, so they must name the local authority
    // before the github state is closed.
    follow_landing(config, landed).await?;
    close(config, store, plan).await.with_context(|| {
        format!(
            "the handoff landed as main commit {landed} but closing the remote state failed; \
             run the handoff again to finish it"
        )
    })?;
    if let Err(error) = (config.reopen)(&config.repo) {
        log::error!(
            "the authority of project {} is local now, but reopening it here failed: {error:#}",
            config.repo.location().id
        );
    }
    Ok(())
}

/// Brings this machine's main and verified commit up to `landed`, the landed definitions change,
/// by adopting the remote main (its handoff ref is recorded, so the adoption goes past it), unless
/// they hold it already. Fails, asking for a rerun, when they still do not hold it.
async fn follow_landing(config: &HandoffConfig, landed: &str) -> Result<()> {
    let repository = &config.repo.location().repository;
    let git = config.repo.git();
    let holds = || async {
        let verified = config.repo.shown_commit().await?.0;
        anyhow::Ok(
            git.is_ancestor(repository, landed, &verified).await
                && git.is_ancestor(repository, landed, MAIN_BRANCH).await,
        )
    };
    if holds().await? {
        return Ok(());
    }
    let why = match config.repo.adopt_fetched_remote_main().await {
        Ok(Some(adoption)) => format!("{adoption:?}"),
        Ok(None) => "the project does not land on the remote here".to_string(),
        Err(error) => format!("{error:#}"),
    };
    if holds().await? {
        return Ok(());
    }
    let main = git.rev_parse(repository, MAIN_BRANCH).await?;
    if !git.is_ancestor(repository, &main, landed).await {
        bail!(
            "the handoff landed as main commit {landed} on {}, but this machine's main ({main}) \
             has commits the remote main does not, so it cannot follow it ({why}); keep those \
             commits on another branch, move main back to the last commit it shares with the \
             remote main, then run the handoff again to finish it",
            config.remote
        );
    }
    bail!(
        "the handoff landed as main commit {landed} on {}, but this machine's main could not \
         follow it ({why}); run the handoff again to finish it",
        config.remote
    )
}

/// The ref of this repository that mirrors the remote's ref `reference`.
fn mirror_ref(reference: &str) -> String {
    format!(
        "{}{}",
        refs::MIRROR_PREFIX,
        reference.strip_prefix(refs::PREFIX).unwrap_or(reference)
    )
}

/// Whether this repository's copy of the remote meta record (as last fetched, or as this
/// machine's close wrote it) is closed at `target` or later: the handoff was finished.
async fn closed_here(config: &HandoffConfig, target: u64) -> bool {
    let store = target_store(config, target.saturating_sub(1));
    let inner = &store.inner;
    let Ok(commit) = inner
        .config
        .git
        .rev_parse(
            &inner.config.directory,
            &mirror_ref(&RecordKey::Meta.ref_name()),
        )
        .await
    else {
        return false;
    };
    match inner.load(&[commit]).await {
        Ok(mut records) => records.pop().flatten().is_some_and(|record| {
            closed_marker(&record.body).is_some_and(|closed| closed >= target)
        }),
        Err(error) => {
            log::warn!("reading this repository's copy of the remote meta record: {error}");
            false
        }
    }
}

/// Writes the meta record closed at the plan's target (unless it is closed there already),
/// leased at what the remote holds, so every write leasing the old meta record fails and every
/// later read of it refuses the old handoff. This repository's copy of the meta record follows,
/// so a later run knows the handoff was finished while the remote cannot be reached.
async fn close(config: &HandoffConfig, store: &RemoteStore, plan: &LocalHandoffPlan) -> Result<()> {
    let inner = &store.inner;
    let remote = inner.fetch().await?;
    let reference = RecordKey::Meta.ref_name();
    let expected = remote.get(&reference).cloned();
    if let Some(commit) = &expected
        && let Some(Some(record)) = inner.load(std::slice::from_ref(commit)).await?.pop()
        && closed_marker(&record.body).is_some_and(|closed| closed >= plan.target)
    {
        return Ok(());
    }
    let commit = inner
        .commit(
            &RecordKey::Meta,
            &close_body(plan),
            &[],
            expected.as_deref(),
        )
        .await?;
    push_swaps(
        config,
        store,
        &[RefSwap {
            reference: reference.clone(),
            new: Some(commit.clone()),
            expected,
        }],
    )
    .await?;
    if let Err(error) = inner
        .config
        .git
        .run(
            &inner.config.directory,
            &["update-ref", &mirror_ref(&reference), &commit],
        )
        .await
    {
        log::warn!("recording the closed meta record in this repository: {error:#}");
    }
    Ok(())
}
