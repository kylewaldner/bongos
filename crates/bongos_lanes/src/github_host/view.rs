use super::*;

/// What the views of the hosted lanes read after a pass or a desktop read: live jobs per cap, why
/// hosted lanes take nothing, the held tasks, the hosted runs, and where it was read.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct HostedView {
    pub(crate) caps: Vec<crate::lanes_rows::CapUsage>,
    /// The halted tasks holding no lane, from the records the view already read.
    pub(crate) halted: bongos_hosted::alert_needs::HeldRead,
    pub(crate) waits: Vec<crate::dry_run::HostedWait>,
    pub(crate) held: Vec<(String, crate::remote_claims::TaskClaim)>,
    pub(crate) runs: BTreeMap<String, (String, Option<String>)>,
    /// The progress the lane refs among the records carry, by lane.
    pub(crate) progress: Vec<(bongos_lanes_model::LaneId, Progress)>,
    /// Where the records were read; `None` for a pass, which reads them live.
    pub(crate) provenance: Option<Provenance>,
}

/// The view of one pass, from what the pass saw: its records and the lane runs it listed, with
/// the warm runs `warm_runs` (empty for a plan with no warm profile).
///
/// Under the job budget (`budget`) the cap waits are the plan's own ([`plan_waits`]).
pub(crate) fn hosted_view(
    report: &bongos_hosted::dispatch::PassReport,
    warm_runs: &[bongos_forge::RunInfo],
    settings: &HostedSettings,
    kinds: &[String],
    budget: bool,
) -> HostedView {
    let runs: Vec<bongos_forge::RunInfo> =
        report.lane_runs.iter().chain(warm_runs).cloned().collect();
    hosted_view_with(
        report
            .records
            .iter()
            .map(|(key, stored)| (key, stored.body.as_str())),
        &runs,
        settings,
        kinds,
        budget.then_some(report.plan.waits.as_slice()),
    )
}

/// The cap waits a fair plan's `waits` stand for: a full kind or the lanes' room reads as a full
/// cap, a full fan-out as the fan cap, once each, in the plan's order.
pub(crate) fn plan_waits(
    waits: &[bongos_hosted_model::dispatch::Wait],
) -> Vec<crate::dry_run::HostedWait> {
    use crate::dry_run::HostedWait;
    use bongos_hosted_model::dispatch::WaitReason;
    let mut out: Vec<HostedWait> = Vec::new();
    for wait in waits {
        let shown = match (wait.reason, &wait.kind) {
            (WaitReason::KindCapFull, Some(kind)) => HostedWait::CapFull { name: kind.clone() },
            (WaitReason::FanOutFull, _) => HostedWait::FanCapFull {
                name: "fan-out".into(),
            },
            _ => HostedWait::CapFull {
                name: "total".into(),
            },
        };
        if !out.contains(&shown) {
            out.push(shown);
        }
    }
    out
}

/// How many runs of one lane workflow a desktop read lists.
const DESKTOP_RUNS_LIMIT: u32 = 50;

/// The runs of the warm workflow on `slug`, each with its `workflow` set to
/// [`bongos_hosted::warm_pass::WARM_WORKFLOW`] so the view tells them from the lane runs; a
/// failed listing is logged and counts none.
pub(crate) fn warm_runs_listed(
    forge: &dyn bongos_forge::Forge,
    call: &CallOptions,
    slug: &RepoRef,
) -> Vec<bongos_forge::RunInfo> {
    let workflow = bongos_hosted::warm_pass::WARM_WORKFLOW;
    let mut runs = forge
        .runs_list(call, slug, workflow, DESKTOP_RUNS_LIMIT)
        .unwrap_or_else(|error| {
            log::warn!("github: listing the runs of {workflow}: {error}");
            Vec::new()
        });
    for run in &mut runs {
        run.workflow = workflow.to_string();
    }
    runs
}

/// The runs of every hosted kind's lane workflow on `slug`, and of the warm workflow when `warm`
/// (the plan has a warm profile), or the first lane listing's error.
pub(crate) fn lane_runs_listed(
    forge: &dyn bongos_forge::Forge,
    call: &CallOptions,
    slug: &RepoRef,
    kinds: &[String],
    warm: bool,
) -> Result<Vec<bongos_forge::RunInfo>, String> {
    let mut runs = Vec::new();
    for kind in kinds {
        let workflow = bongos_hosted_model::dispatch::workflow_file(kind);
        let listed = forge
            .runs_list(call, slug, &workflow, DESKTOP_RUNS_LIMIT)
            .map_err(|error| format!("listing the runs of {workflow}: {error}"))?;
        runs.extend(listed);
    }
    if warm {
        runs.extend(warm_runs_listed(forge, call, slug));
    }
    Ok(runs)
}

/// The view a desktop shows from a fresh remote read: the tasks' records, the lane workflows'
/// runs (or why they could not be listed, which leaves the caps unknown and names no full cap),
/// and where the records were read.
pub(crate) fn desktop_hosted_view<'a>(
    records: impl IntoIterator<Item = (&'a RecordKey, &'a str)>,
    runs: Result<Vec<bongos_forge::RunInfo>, String>,
    settings: &HostedSettings,
    kinds: &[String],
    provenance: Provenance,
) -> HostedView {
    let listed = runs.as_ref().ok().cloned().unwrap_or_default();
    let mut view = hosted_view_of(records, &listed, settings, kinds);
    if let Err(error) = runs {
        log::warn!("github: {error}; the caps line is left out");
        view.caps.clear();
        view.waits.retain(|wait| {
            !matches!(
                wait,
                crate::dry_run::HostedWait::CapFull { .. }
                    | crate::dry_run::HostedWait::FanCapFull { .. }
            )
        });
    }
    view.provenance = Some(provenance);
    view
}

/// Reads what the hosted views show from the remote, for the desktop's `github: status` and
/// `github: sync` (on a runner only the dispatcher pass fills them): the remote records of the
/// project's tasks, of every planned lane slot (whose progress carries the fan branches the Lanes
/// view and the Runs panel show) and of the fans, and the runs of the lane workflows. Its forge
/// calls block, so it runs on a background thread.
pub async fn read_hosted_view(repo: &ProjectRepo, settings: PlanSettings) -> Result<HostedView> {
    let loaded = load(repo, true, settings).await?;
    let (lanes, _tree) = crate::read_modes::load_with_tree(repo.location(), usize::MAX).await?;
    let keys: Vec<RecordKey> = lanes
        .graph
        .walk()
        .filter_map(|task| crate::remote_claims::task_key(&task.id).ok())
        .collect();
    let records =
        read_records_with_status(repo, keys, &planned_kinds(&loaded), fan_cap(&loaded), false)
            .await
            .context("reading the tasks' shared state")?;
    let kinds: Vec<String> = loaded
        .plan
        .kinds
        .iter()
        .map(|kind| kind.name.clone())
        .collect();
    let runs = match workflow_repository(&loaded) {
        Some(slug) => lane_runs_listed(
            &GhForge::new(),
            &ambient_actions_options(),
            &slug,
            &kinds,
            !loaded.plan.warm.is_empty(),
        ),
        None => Err("the repository the workflows run in is not known".to_string()),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let provenance = bongos_project_repo::fresh_read_provenance(
        repo.opened_authority().as_deref(),
        "hosted",
        now,
    );
    Ok(desktop_hosted_view(
        records
            .iter()
            .map(|(key, stored)| (key, stored.body.as_str())),
        runs,
        &loaded.hosted,
        &kinds,
        provenance,
    ))
}

/// The view of `records` (each key with its body) and the runs `runs`: the lane runs, and the
/// warm runs as [`warm_runs_listed`] gives them (their `workflow` the warm workflow's file).
pub(crate) fn hosted_view_of<'a>(
    records: impl IntoIterator<Item = (&'a RecordKey, &'a str)>,
    runs: &[bongos_forge::RunInfo],
    settings: &HostedSettings,
    kinds: &[String],
) -> HostedView {
    hosted_view_with(records, runs, settings, kinds, None)
}

/// [`hosted_view_of`], with the plan's waits (`plan`) taking the place of the cap waits it works
/// out itself.
pub(crate) fn hosted_view_with<'a>(
    records: impl IntoIterator<Item = (&'a RecordKey, &'a str)>,
    runs: &[bongos_forge::RunInfo],
    settings: &HostedSettings,
    kinds: &[String],
    plan: Option<&[bongos_hosted_model::dispatch::Wait]>,
) -> HostedView {
    use crate::dry_run::HostedWait;
    use crate::lanes_rows::{CapUsage, HOSTED_PLACE};

    let (warm_runs, lane_runs): (Vec<bongos_forge::RunInfo>, Vec<bongos_forge::RunInfo>) = runs
        .iter()
        .cloned()
        .partition(|run| run.workflow == bongos_hosted::warm_pass::WARM_WORKFLOW);
    let live: Vec<&bongos_forge::RunInfo> = lane_runs
        .iter()
        .filter(|run| run.status != "completed")
        .collect();
    let live_of = |kind: &str| {
        let prefix = format!("bongos {kind}-");
        live.iter()
            .filter(|run| {
                run.name
                    .strip_prefix(&prefix)
                    .is_some_and(|slot| slot.parse::<u32>().is_ok())
            })
            .count() as u32
    };
    let records: Vec<(&RecordKey, &str)> = records.into_iter().collect();
    let stored: bongos_hosted::dispatch::Records = records
        .iter()
        .map(|(key, body)| {
            (
                (*key).clone(),
                bongos_hosted::dispatch::Stored {
                    version: String::new(),
                    body: (*body).to_string(),
                },
            )
        })
        .collect();
    let fans = bongos_hosted::fan_pass::listed_fans(&stored).0;
    let fan_jobs = bongos_hosted::fan_pass::live(&fans);
    // Every live warm run, named yet or not, holds a job of the total cap, as the plan counts it.
    let warm_jobs = bongos_hosted::warm_pass::live_runs(&warm_runs);
    let mut caps = Vec::new();
    let mut waits = Vec::new();
    let total = CapUsage {
        name: "total".into(),
        live: kinds.iter().map(|kind| live_of(kind)).sum::<u32>() + fan_jobs + warm_jobs,
        cap: settings.caps.total,
    };
    if total.live >= total.cap {
        waits.push(HostedWait::CapFull {
            name: total.name.clone(),
        });
    }
    let total_live = total.live;
    caps.push(total);
    if !fans.is_empty() {
        let usage = CapUsage {
            name: "fan-out".into(),
            live: fan_jobs,
            cap: settings.caps.fan_out,
        };
        // The plan's all-or-nothing rule: a demand waits when the live jobs and its own
        // size together pass the cap, and one that starts counts for the demands after it.
        let mut simulated = fan_jobs;
        let mut total_used = total_live;
        let mut over_cap = false;
        for demand in bongos_hosted::fan_pass::demands(&fans) {
            if simulated + demand.wanted > usage.cap {
                over_cap = true;
            } else if total_used + demand.wanted <= settings.caps.total {
                simulated += demand.wanted;
                total_used += demand.wanted;
            }
        }
        if over_cap {
            waits.push(HostedWait::FanCapFull {
                name: usage.name.clone(),
            });
        }
        caps.push(usage);
    }
    for kind in kinds {
        let usage = CapUsage {
            name: kind.clone(),
            live: live_of(kind),
            cap: settings.caps.kind_cap(kind),
        };
        if usage.live >= usage.cap {
            waits.push(HostedWait::CapFull {
                name: usage.name.clone(),
            });
        }
        caps.push(usage);
    }
    if !settings.switches.dispatch {
        waits.push(HostedWait::SwitchOff {
            name: "dispatch".into(),
        });
    }
    if !settings.switches.health_actions {
        waits.push(HostedWait::SwitchOff {
            name: "health_actions".into(),
        });
    }

    if let Some(plan) = plan {
        waits.retain(|wait| {
            !matches!(
                wait,
                HostedWait::CapFull { .. } | HostedWait::FanCapFull { .. }
            )
        });
        waits.extend(plan_waits(plan));
    }
    let mut held = Vec::new();
    let mut progress = Vec::new();
    for (key, body) in records {
        if let RecordKey::Lane { lane, .. } = key {
            if let (Some(lane), Ok(claim)) = (
                bongos_lanes_model::LaneId::parse(lane),
                toml::from_str::<crate::remote_claims::LaneClaim>(body),
            ) && let Some(lane_progress) = claim.progress
            {
                progress.push((lane, lane_progress));
            }
            continue;
        }
        let RecordKey::Task(task) = key else {
            continue;
        };
        let Ok(claim) = toml::from_str::<crate::remote_claims::TaskClaim>(body) else {
            continue;
        };
        // The ending the note names (a held task reads as its fix queued); only while
        // self-healing is on, so with it off every wait reads as it always did.
        let ending = settings
            .self_healing
            .enabled
            .then(|| {
                claim
                    .note
                    .as_ref()
                    .and_then(bongos_hosted::github_words::note_ending)
            })
            .flatten();
        if claim.lane.is_some() {
            let engine = claim.engine.as_ref().map_or("an engine", |e| e.as_str());
            waits.push(HostedWait::RemoteClaim {
                engine: engine.to_string(),
            });
            if let Some(ending) = ending {
                waits.push(HostedWait::Ended(ending));
            }
            held.push((task.clone(), claim));
        } else if claim.state == Some(bongos_lanes_model::OwnerState::Halted) {
            waits.push(match ending {
                Some(ending) => HostedWait::Ended(ending),
                None => HostedWait::Halted,
            });
        } else if claim.released_done(None) {
            waits.push(HostedWait::FinishedWaitingToMerge);
        } else if let Some(ending) = ending {
            waits.push(HostedWait::Ended(ending));
        }
    }
    held.sort_by(|a, b| a.0.cmp(&b.0));

    let runs = live
        .iter()
        .map(|run| {
            (
                run.id.to_string(),
                (HOSTED_PLACE.to_string(), Some(run.url.clone())),
            )
        })
        .collect();
    let halted = bongos_hosted::alert_needs::held_tasks(
        &stored,
        fix_items_in(&stored, settings.self_healing.queue.as_deref()).as_deref(),
    );
    HostedView {
        caps,
        halted,
        waits,
        held,
        runs,
        progress,
        provenance: None,
    }
}
