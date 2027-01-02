use crate::pass_seams::PassState;
use std::sync::Arc;

use crate::give_back::last_runs_of;
use crate::parts::HostedServices;
use crate::writers::unix_now;
use crate::{hosted_read_async, hosted_settings_shown, job_budget};
use anyhow::{Context as _, Result, anyhow, bail};
use bongos_hosted::dispatch::PassStore;
use bongos_hosted::evidence::evidence_name;
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::progress::cancel_requested;
use bongos_hosted_model::note::HostedRun;
use bongos_lanes::github_host::in_transaction;
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::RecordKey;
use gpui::{App, Task};
use serde_json::{Value, json};

/// The answer of `github healing` for a lane with `runs`: no while self-healing is off, whatever
/// the probe says.
pub(crate) fn heal_answer_found(
    enabled: bool,
    project: &str,
    runs: &[String],
    cx: &mut App,
) -> bool {
    enabled && !runs.is_empty() && {
        let probe = HostedServices::get(cx).parts.healing.probe.clone();
        probe(project, runs, cx)
    }
}

/// The answer of `github healing`: its message is `{"healing": <bool>}`.
pub(crate) fn healing_answer(found: bool) -> Value {
    json!({ "message": json!({ bongos_hosted::job::HEALING_KEY: found }).to_string() })
}

/// The runs of `lane` in `state`: its job's run and the newest run of the task it holds (a halted
/// lane may keep the task but no job).
pub(crate) fn runs_of_lane(
    state: &bongos_lanes_model::LanesState,
    lane: &bongos_lanes_model::LaneId,
    cx: &App,
) -> Vec<String> {
    let mut runs: Vec<String> = state
        .lanes
        .get(lane)
        .and_then(|record| record.job.as_ref())
        .map(|job| job.run_id.clone())
        .into_iter()
        .collect();
    if let Some(task) = state.task_of(lane) {
        let task = task.to_string();
        for last in last_runs_of(std::slice::from_ref(&task), cx).into_values() {
            if !runs.contains(&last.run) {
                runs.push(last.run);
            }
        }
    }
    runs
}

/// `github healing`: whether a heal for the run of the payload's `kind`'s lane is in flight, as
/// the healing probe part ([`crate::parts::HealingParts::probe`]) says. While self-healing is
/// off, with no heal coordinator or with no run on the lane, the answer is no.
pub fn healing(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let kind = payload["kind"].as_str().map(str::to_string);
    cx.spawn(async move |cx| {
        let enabled = hosted_settings_shown(&repo, hosted_read_async(&cx))
            .await
            .unwrap_or_default()
            .self_healing
            .enabled;
        if !enabled {
            return Ok(healing_answer(false));
        }
        let kind = kind.context("github healing names no kind")?;
        let lane = bongos_lanes_model::LaneId::parse(&format!("{kind}-1"))
            .with_context(|| format!("{kind} is not a lane kind"))?;
        let read = match repo
            .state()
            .map(|state| state.read(bongos_lanes::hosted_support::read_pick_state))
        {
            Some(read) => read?,
            None => return Ok(healing_answer(false)),
        };
        let project = repo.location().id.clone();
        let found = cx.update(|cx| {
            let runs = runs_of_lane(&read.state, &lane, cx);
            heal_answer_found(enabled, &project, &runs, cx)
        });
        Ok(healing_answer(found))
    })
}

/// Reads `hosted/evidence-<run>` fresh from the remote: its text, or `None` when no engine
/// pushed one.
pub async fn read_evidence(
    state: &dyn bongos_project_repo::SharedState,
    run: &str,
) -> Result<Option<String>, String> {
    bongos_hosted::evidence::check_run_id(run)?;
    let key = RecordKey::Hosted(evidence_name(run));
    let fresh = state
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(|error| error.to_string())?;
    Ok(fresh.get(&key).map(|held| held.body.clone()))
}

/// `github evidence`: the evidence record of the payload's `run`, read fresh from the remote
/// whichever engine wrote it. The answer's message is `{"found": <bool>, "record": <text>}`.
pub fn evidence_read(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    let run = payload["run"].as_str().map(str::to_string);
    cx.spawn(async move |_| {
        let run = run.ok_or_else(|| anyhow!("github evidence names no run"))?;
        bongos_hosted::evidence::check_run_id(&run).map_err(|error| anyhow!(error))?;
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let remote = remote?.ok_or_else(|| anyhow!(AUTHORITY_REFUSAL))?;
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            tx.send(smol::block_on(read_evidence(remote.state.as_ref(), &run)))
                .ok();
        });
        let record = rx
            .await
            .map_err(|_| anyhow!("the evidence read ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        Ok(json!({
            "message": json!({ "found": record.is_some(), "record": record }).to_string()
        }))
    })
}

/// Reads the evidence record of `run` fresh from the remote, from a window: its text, or `None`
/// when none is recorded. Refused under local authority.
pub fn evidence_from_window(
    repo: ProjectRepo,
    run: String,
    cx: &mut App,
) -> Task<Result<Option<String>>> {
    let answer = evidence_read(repo, json!({ "run": run }), cx);
    cx.spawn(async move |_| {
        let value = answer.await?;
        let message = value["message"].as_str().unwrap_or_default();
        let parsed: Value =
            serde_json::from_str(message).context("the evidence answer did not parse")?;
        Ok(parsed["found"]
            .as_bool()
            .unwrap_or(false)
            .then(|| parsed["record"].as_str().unwrap_or_default().to_string()))
    })
}

/// Deletes `hosted/pause` at the version read and writes `hosted/pause-cleared` (the pause and
/// `acted`, who cleared it) at the version read, in one swap: the answer's text, or why nothing
/// was written. No pause is a no-op that says so.
pub async fn clear_pause_on(
    state: &dyn bongos_project_repo::SharedState,
    acted: bongos_hosted_model::acted::ActedBy,
) -> Result<String, String> {
    use bongos_hosted::dispatch::{PAUSE_CLEARED_RECORD, PAUSE_RECORD, PauseCleared, PauseRecord};
    let key = RecordKey::Hosted(PAUSE_RECORD.to_string());
    let cleared_key = RecordKey::Hosted(PAUSE_CLEARED_RECORD.to_string());
    let fresh = state
        .read_fresh(&[key.clone(), cleared_key.clone()])
        .await
        .map_err(|error| format!("the pause cannot be read: {error}"))?;
    let Some(record) = fresh.get(&key) else {
        return Ok("no pause recorded\n".to_string());
    };
    let pause = toml::from_str::<PauseRecord>(&record.body).unwrap_or_default();
    let line = acted.line();
    let cleared = toml::to_string(&PauseCleared {
        until: pause.until,
        reason: pause.reason,
        since: pause.since,
        cleared_by: acted,
    })
    .map_err(|error| format!("the pause was not cleared: {error}"))?;
    // One swap: the store applies both writes or neither.
    state
        .swap(vec![
            bongos_project_repo::RecordWrite {
                key: cleared_key.clone(),
                expected: fresh.version(&cleared_key),
                body: Some(cleared),
            },
            bongos_project_repo::RecordWrite {
                key: key.clone(),
                expected: Some(record.version.clone()),
                body: None,
            },
        ])
        .await
        .map_err(|error| match error {
            bongos_project_repo::StateError::Contention { .. } => {
                "the pause changed on the remote before it was cleared; nothing was written"
                    .to_string()
            }
            error => format!("the pause was not cleared: {error}"),
        })?;
    log::info!("github: the recorded pause was cleared {line}");
    Ok("the recorded pause is cleared\n".to_string())
}

/// Releases `task`, kept halted, on `state` as `acted` ([`bongos_lanes::hosted_support::release_halted`]):
/// the answer's text, or why nothing was written.
pub async fn release_halted_on(
    state: &dyn bongos_project_repo::SharedState,
    task: &str,
    acted: bongos_hosted_model::acted::ActedBy,
) -> Result<String, String> {
    let task = bongos_lanes_model::TaskId::new(task.to_string());
    match bongos_lanes::hosted_support::release_halted(state, &task, acted).await {
        Ok(bongos_lanes::hosted_support::HaltedRelease::Released) => Ok(format!(
            "task {task} is released; a lane takes it as any released task\n"
        )),
        Ok(bongos_lanes::hosted_support::HaltedRelease::Refused(why)) => Err(why),
        Err(error) => Err(format!("task {task} was not released: {error}")),
    }
}

/// Runs `write` against the remote authority of `repo` on a thread of its own, refusing under
/// local authority first: the `github release` and `github clear-pause` commands.
pub(crate) fn remote_write(
    repo: ProjectRepo,
    cx: &mut App,
    write: impl FnOnce(Arc<dyn bongos_project_repo::SharedState>) -> Result<String, String>
    + Send
    + 'static,
) -> Task<Result<Value>> {
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    cx.spawn(async move |_| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let remote = remote?.ok_or_else(|| anyhow!(AUTHORITY_REFUSAL))?;
        // A host that just started writes nothing until its first refresh reached the remote and
        // the adoption of the remote main that refresh started decided, so both are waited for.
        if let Some(system) = repo.opened_authority() {
            system
                .refresh()
                .await
                .context("refreshing the project's shared state")?;
            system.settled().await;
        }
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            tx.send(write(remote.state)).ok();
        });
        let message = rx
            .await
            .map_err(|_| anyhow!("the remote write ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        Ok(json!({ "message": message }))
    })
}

/// `github release`: releases the payload's `task`, kept halted, for a lane to take, recording
/// who released it.
pub fn release_task(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let Some(task) = payload["task"].as_str().map(str::to_string) else {
        return Task::ready(Err(anyhow!("github release names no task")));
    };
    release_from_window(repo, task, payload_acted(&payload, unix_now()), cx)
}

/// Releases `task`, kept halted, from a window, as `acted`: the answer's message is the text of
/// [`release_halted_on`]. Refused under local authority.
pub fn release_from_window(
    repo: ProjectRepo,
    task: String,
    acted: bongos_hosted_model::acted::ActedBy,
    cx: &mut App,
) -> Task<Result<Value>> {
    remote_write(repo, cx, move |state| {
        smol::block_on(release_halted_on(state.as_ref(), &task, acted))
    })
}

/// Who a `github clear-pause` or `github release` payload says acted, at `now`: its `actor` and
/// `reason`; a payload without them (an older command line) is the command line, with no reason.
pub fn payload_acted(payload: &Value, now: u64) -> bongos_hosted_model::acted::ActedBy {
    let actor = serde_json::from_value(payload["actor"].clone())
        .unwrap_or(bongos_hosted_model::acted::Actor::CommandLine);
    bongos_hosted_model::acted::ActedBy {
        actor,
        at: now,
        reason: payload["reason"].as_str().unwrap_or_default().to_string(),
    }
}

/// `github clear-pause`: deletes the recorded pause of the hosted lanes, recording who cleared it.
pub fn clear_pause(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    clear_pause_from_window(repo, payload_acted(&payload, unix_now()), cx)
}

/// Clears the recorded pause of the hosted lanes from a window, as `acted`: the answer's message
/// is the text of [`clear_pause_on`]. Refused under local authority.
pub fn clear_pause_from_window(
    repo: ProjectRepo,
    acted: bongos_hosted_model::acted::ActedBy,
    cx: &mut App,
) -> Task<Result<Value>> {
    remote_write(repo, cx, move |state| {
        smol::block_on(clear_pause_on(state.as_ref(), acted))
    })
}

/// Whether a run with `state` is live: the engine holds it and it has not ended, as
/// `run_failure` reads the state. A run the engine does not know (`None`) is not live.
pub fn state_is_live(state: Option<&bongos_workflow_model::record::RunState>) -> bool {
    state.is_some_and(|state| state.ended.is_none())
}

/// Whether the engine holds run `run` and it has not ended.
pub fn run_is_live(run: &str, cx: &App) -> bool {
    let Some(engine) = cx.try_global::<bongos_workflow::WorkflowEngine>() else {
        return false;
    };
    let state = engine.lifecycle().state(run);
    state_is_live(state.as_ref())
}

/// The answer of `github run-live`: the message is `{"live": <bool>}`.
pub fn run_live_answer(run: &str, cx: &App) -> Value {
    json!({ "message": json!({ "live": run_is_live(run, cx) }).to_string() })
}

/// `github cancel-check`: whether `hosted/cancel-<run id>` of this job's hosted run exists, read
/// fresh from the remote. The answer's message is `{"cancel": <bool>}`. When it exists, the fans
/// this job placed are ended too ([`bongos_lanes::hosted_support::FanSeam::cancel_all_now`]); what of that
/// failed is logged and tried again by the next check.
pub fn cancel_check(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    let run = HostedRun::from_env();
    let seam = bongos_lanes::hosted_support::installed_fan_seam(cx);
    cx.spawn(async move |_| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let Some(remote) = remote? else {
            return Ok(json!({ "message": json!({ "cancel": false }).to_string() }));
        };
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let found = cancel_requested(run.as_ref(), |name| {
                let key = RecordKey::Hosted(name.to_string());
                smol::block_on(remote.state.read_fresh(std::slice::from_ref(&key)))
                    .map(|fresh| fresh.get(&key).is_some())
                    .map_err(|error| error.to_string())
            });
            tx.send(found).ok();
        });
        let found = rx
            .await
            .map_err(|_| anyhow!("the cancel read ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        if found && let Some(seam) = seam {
            let (tx, rx) = futures::channel::oneshot::channel();
            std::thread::spawn(move || {
                tx.send(seam.cancel_all_now()).ok();
            });
            for problem in rx.await.unwrap_or_default() {
                log::warn!("github: a placed fan-out was not ended yet: {problem}");
            }
        }
        Ok(json!({ "message": json!({ "cancel": found }).to_string() }))
    })
}

/// `github firing`: claims the firing record `hosted/firing-<id>` of the payload's `firing` by a
/// swap for this job's engine and run. The answer's message is `{"claimed": <bool>, "trigger":
/// <name or null>, "inputs": <the firing's stored inputs>, "why": <text or null>}`; a claim another job won (or a record already gone) is
/// an answer, not an error. The caller fires the trigger when it holds the claim.
pub fn claim_firing_verb(repo: ProjectRepo, payload: Value, cx: &mut App) -> Task<Result<Value>> {
    let remote = bongos_lanes::hosted_support::remote_authority(&repo, cx);
    let run = HostedRun::from_env();
    let id = payload["firing"].as_str().map(str::to_string);
    cx.spawn(async move |_| {
        if in_transaction(&repo).await {
            bail!(AUTHORITY_REFUSAL);
        }
        let id = id.ok_or_else(|| anyhow!("github firing names no firing"))?;
        let remote = remote?.ok_or_else(|| anyhow!(AUTHORITY_REFUSAL))?;
        // The claim is the job's first write, made before its lanes start: a host that just
        // started takes no write until its first refresh reached the remote and the adoption of
        // the remote main that refresh started decided, so both are waited for here.
        if let Some(system) = repo.opened_authority() {
            system
                .refresh()
                .await
                .context("refreshing the project's shared state")?;
            system.settled().await;
        }
        let claimant = bongos_hosted::triggers::FiringClaim {
            engine: remote.engine.as_str().to_string(),
            run_id: run.map(|run| run.run_id).unwrap_or_default(),
        };
        let (tx, rx) = futures::channel::oneshot::channel();
        std::thread::spawn(move || {
            let store = PassState {
                state: remote.state,
                code: None,
            };
            tx.send(bongos_hosted::triggers::claim_firing(&store, &id, claimant))
                .ok();
        });
        let claimed = rx
            .await
            .map_err(|_| anyhow!("the firing claim ended without an answer"))?
            .map_err(|error| anyhow!(error))?;
        let message = match claimed {
            Ok(record) => json!({
                "claimed": true,
                "trigger": record.trigger,
                "inputs": record.inputs,
                "why": null,
            }),
            Err(why) => json!({ "claimed": false, "trigger": null, "why": format!("{why:?}") }),
        };
        Ok(json!({ "message": message.to_string() }))
    })
}

/// The unit the pass planned for this job's slot, as a job under the job budget takes it. With the
/// budget off nothing is read and the plan is ignored. A record that cannot be read gives no pick.
pub fn pick_under_budget(budget: bool, store: &dyn PassStore, engine: &str) -> Option<String> {
    budget
        .then(|| bongos_hosted::dispatch::planned_pick_of(store, engine))
        .flatten()
}

/// `github planned-pick`: reads the pick of this job's start in the pass record (`hosted/pass`,
/// read fresh from the remote) and hands it to the lane before its start, to the pick and every
/// pick extension ([`bongos_lanes::hosted_support::PlannedPick`]). The answer's message is `{"pick": <id or null>}`;
/// every failure, a missing record and the job budget being off answer no pick, which leaves the
/// lane taking work as it did before.
pub fn planned_pick(repo: ProjectRepo, cx: &mut App) -> Task<Result<Value>> {
    let budget = job_budget(cx);
    let remote = if budget {
        bongos_lanes::hosted_support::remote_authority(&repo, cx)
            .ok()
            .flatten()
    } else {
        None
    };
    cx.spawn(async move |cx| {
        let pick = match remote {
            Some(remote) => {
                let engine = remote.engine.as_str().to_string();
                let (tx, rx) = futures::channel::oneshot::channel();
                std::thread::spawn(move || {
                    let store = PassState {
                        state: remote.state,
                        code: None,
                    };
                    tx.send(pick_under_budget(true, &store, &engine)).ok();
                });
                rx.await.ok().flatten()
            }
            None => None,
        };
        cx.update(|cx| bongos_lanes::hosted_support::PlannedPick::set(pick.clone(), cx));
        Ok(json!({ "message": json!({ "pick": pick }).to_string() }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parts::HostedParts;
    use std::cell::Cell;
    use std::rc::Rc;

    /// Sets the services of `cx` over the inert parts with `probe` as the healing probe.
    fn install_probe(probe: crate::parts::HealingProbePart, cx: &mut App) {
        let mut parts = HostedParts::inert();
        parts.healing.probe = probe;
        cx.set_global(HostedServices::new(parts));
    }

    #[gpui::test]
    fn the_production_probe_answers_no_with_no_heal_coordinator(cx: &mut gpui::TestAppContext) {
        let runs = vec!["run-1".to_string()];
        cx.update(|cx| {
            let probe = HostedParts::production().healing.probe;
            assert!(!probe("p1", &runs, cx));
            assert!(!heal_answer_found(true, "p1", &runs, cx));
        });
        // The driver reads the answer under the shared key.
        let answer = healing_answer(false);
        let message: serde_json::Value =
            serde_json::from_str(answer["message"].as_str().unwrap()).unwrap();
        assert_eq!(message[bongos_hosted::job::HEALING_KEY], false);
    }

    #[gpui::test]
    fn the_healing_answer_is_yes_while_self_healing_is_on_and_a_heal_is_in_flight(
        cx: &mut gpui::TestAppContext,
    ) {
        let runs = vec!["run-1".to_string()];
        cx.update(|cx| {
            install_probe(
                Rc::new(|project, runs, _| {
                    project == "p1" && runs.iter().any(|run| run == "run-1")
                }),
                cx,
            );
            assert!(heal_answer_found(true, "p1", &runs, cx));
            assert!(!heal_answer_found(true, "p2", &runs, cx));
            assert!(!heal_answer_found(true, "p1", &["run-2".to_string()], cx));
        });
    }

    #[gpui::test]
    fn the_healing_answer_is_no_while_self_healing_is_off_without_asking_the_probe(
        cx: &mut gpui::TestAppContext,
    ) {
        let runs = vec!["run-1".to_string()];
        let asked = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let counter = asked.clone();
            install_probe(
                Rc::new(move |_, _, _| {
                    counter.set(counter.get() + 1);
                    true
                }),
                cx,
            );
            assert!(!heal_answer_found(false, "p1", &runs, cx));
            assert_eq!(asked.get(), 0, "self-healing off asks no probe");
            assert!(heal_answer_found(true, "p1", &runs, cx));
            assert_eq!(asked.get(), 1);
        });
    }
}
