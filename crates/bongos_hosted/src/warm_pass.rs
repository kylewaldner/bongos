//! The warm step of the dispatcher pass: which warm profiles start a `bongos-warm.yml` run now.
//!
//! [`run`] gathers each warm profile's facts into the input of
//! [`bongos_hosted_model::warm::decide`] and dispatches what it says. It is two-phase, as `decide`
//! is: a profile's tip comes from the [`WarmSeam`] (unless a warm run of the profile is live), and
//! its keys (`blob_shas`, then one `caches_list` per `budget = "first"` cache) are computed only
//! when [`warm::needs_keys`] says they matter, so a restart with an unchanged tip and no due timer
//! makes no contents or cache call.
//!
//! A failing call (tip, key files, cache list, dispatch) means no warm start for the affected
//! profile this pass, one line in the pass report, and no tip recorded for it, so the next pass
//! decides again. The pass itself never fails on a warm call. `--report` decides and dispatches
//! nothing. The step writes no record of its own: the caller keeps [`WarmOutcome::tips`] in the
//! pass record, and a run it dispatched is seen by the next pass as a live run of the host.

use std::collections::{BTreeMap, BTreeSet};

use bongos_forge::{CallOptions, Forge, ForgeError, RepoRef, RunInfo};
use bongos_hosted_model::cache_key::{self, KeyError};
use bongos_hosted_model::dispatch::RunState;
use bongos_hosted_model::plan::{PlanCache, PlanWarm};
use bongos_hosted_model::warm::{
    self, CurrentKey, ProfileWarm, RunOutcome, WarmInput, WarmRun, WarmStart, parse_run_name,
};
use bongos_project_profile_model::format::{Cache, CacheBudget};

use crate::dispatch::{run_created, run_state};

/// The workflow file the warm job is started from, and whose runs the pass lists.
pub const WARM_WORKFLOW: &str = "bongos-warm.yml";

/// What the warm step reads from the host: the plan's warm profiles and the code repositories.
pub trait WarmSeam {
    /// The profiles with a `[warm]` run.
    fn profiles(&self) -> &[PlanWarm];
    /// The caches of the plan; the step reads the keyed ones of each warm profile.
    fn caches(&self) -> &[PlanCache];
    /// The tip of the default branch of the declared repository `repository`, or why it could not
    /// be read.
    fn tip(&mut self, repository: &str) -> Result<String, String>;
    /// The git blob sha of every file of `repository` at `commit` that is one of `paths` or lies
    /// inside one of them (a key file or a key folder), by path. A path with no file is simply
    /// absent from the answer (the key computation reports it); `Err` is a failed call.
    fn blob_shas(
        &mut self,
        repository: &str,
        commit: &str,
        paths: &[String],
    ) -> Result<BTreeMap<String, String>, String>;
}

/// What one run of the warm step reads.
pub struct WarmPass<'a> {
    pub forge: &'a dyn Forge,
    /// The repository the workflows run in, with the Actions credential.
    pub repo: &'a RepoRef,
    pub call: &'a CallOptions,
    pub git_ref: &'a str,
    /// Unix seconds.
    pub now: u64,
    /// The runs of [`WARM_WORKFLOW`] as listed.
    pub runs: &'a [RunInfo],
    /// The pass record's `warm_tips`: profile to the tip last fully evaluated.
    pub recorded_tips: &'a BTreeMap<String, String>,
    /// Jobs free for warm runs.
    pub free_jobs: u32,
    /// `--report`: decide, dispatch nothing.
    pub report_only: bool,
}

/// What the warm step did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WarmOutcome {
    /// The runs dispatched (with `--report`: the runs that would be).
    pub started: Vec<WarmStart>,
    /// The `warm_tips` of the pass record: the recorded tips, with those of the profiles fully
    /// evaluated this pass.
    pub tips: BTreeMap<String, String>,
    /// Every line for the pass report.
    pub notes: Vec<String>,
    /// The lines that say what the step did not do, and why (also in the record's `skipped`).
    pub problems: Vec<String>,
}

/// How many runs of the listing are not completed.
pub fn live_runs(runs: &[RunInfo]) -> u32 {
    let live = runs
        .iter()
        .filter(|run| run_state(&run.status) != RunState::Completed)
        .count();
    u32::try_from(live).unwrap_or(u32::MAX)
}

fn live_of(runs: &[RunInfo], profile: &str) -> bool {
    runs.iter().any(|run| {
        run_state(&run.status) != RunState::Completed
            && parse_run_name(&run.name).is_some_and(|(name, _)| name == profile)
    })
}

fn completed_of(runs: &[RunInfo], profile: &str) -> Vec<WarmRun> {
    runs.iter()
        .filter(|run| run_state(&run.status) == RunState::Completed)
        .filter_map(|run| {
            let (name, key_set) = parse_run_name(&run.name)?;
            let started_at = run_created(run)?;
            (name == profile).then(|| WarmRun {
                key_set: key_set.to_string(),
                started_at,
                outcome: match run.conclusion.as_deref() {
                    Some("success") => RunOutcome::Succeeded,
                    Some("cancelled") => RunOutcome::Cancelled,
                    _ => RunOutcome::Failed,
                },
            })
        })
        .collect()
}

/// The keys of `profile`'s keyed caches at `tip`. The outer `Err` is a failed call (the profile
/// is left out of the decision); the inner one a missing key file (the decision reports it).
fn keys_of(
    seam: &mut dyn WarmSeam,
    pass: &WarmPass,
    warm: &PlanWarm,
    caches: &[PlanCache],
    tip: &str,
) -> Result<Result<Vec<CurrentKey>, KeyError>, String> {
    let profile = &warm.profile;
    let keyed: Vec<_> = caches
        .iter()
        .filter(|cache| cache.profile == *profile)
        .filter_map(|cache| Some((cache, cache.keyed.as_ref()?)))
        .collect();
    if keyed.is_empty() {
        return Err(format!("warm `{profile}`: the profile has no keyed cache"));
    }
    let paths: Vec<String> = keyed
        .iter()
        .flat_map(|(_, keyed)| keyed.key_files.iter().chain(&keyed.key_files_in))
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let blobs = seam
        .blob_shas(&warm.repository, tip, &paths)
        .map_err(|error| format!("warm `{profile}`: the key files could not be read: {error}"))?;
    let mut names = Vec::new();
    for (cache, keyed) in &keyed {
        let model = Cache {
            name: cache.name.clone(),
            key_files: keyed.key_files.clone(),
            key_files_in: keyed.key_files_in.clone(),
            ..Cache::default()
        };
        match cache_key::cache_key(profile, &model, &blobs) {
            Ok(key) => names.push((
                key,
                keyed.namespace.clone(),
                keyed.budget == CacheBudget::First,
            )),
            Err(error) => return Ok(Err(error)),
        }
    }
    let mut keys = Vec::new();
    for (key, namespace, first_budget) in names {
        // Only a `first` cache's exact entry decides; a `last` cache's is not read.
        let has_entry = first_budget
            && pass
                .forge
                .caches_list(pass.call, pass.repo, &namespace)
                .map(|entries| {
                    // A cache with toolchain commands is keyed under a toolchain tag this pass
                    // does not read: its entry of any toolchain for these files counts as
                    // present, so a toolchain change alone starts no warm run before
                    // `every_hours` is due; only a change of the key files does.
                    entries.iter().any(|entry| {
                        cache_key::same_files_any_toolchain(&namespace, &key, &entry.key)
                    })
                })
                .map_err(|error| {
                    format!("warm `{profile}`: the cache entries could not be listed: {error}")
                })?;
        keys.push(CurrentKey {
            key,
            first_budget,
            has_entry,
        });
    }
    Ok(Ok(keys))
}

/// The warm step of one pass: decides and dispatches the warm runs.
pub fn run(seam: &mut dyn WarmSeam, pass: &WarmPass) -> WarmOutcome {
    let profiles = seam.profiles().to_vec();
    let caches = seam.caches().to_vec();
    let mut out = WarmOutcome::default();
    let mut tips_by_repository: BTreeMap<String, Result<String, String>> = BTreeMap::new();
    let mut facts = Vec::new();
    for warm in &profiles {
        let live = live_of(pass.runs, &warm.profile);
        let current_tip = if live {
            Err("a warm run is live".to_string())
        } else {
            tips_by_repository
                .entry(warm.repository.clone())
                .or_insert_with(|| seam.tip(&warm.repository))
                .clone()
        };
        let mut profile = ProfileWarm {
            profile: warm.profile.clone(),
            every_hours: warm.every_hours,
            live,
            completed: completed_of(pass.runs, &warm.profile),
            recorded_tip: pass.recorded_tips.get(&warm.profile).cloned(),
            current_tip,
            keys: None,
        };
        if warm::needs_keys(&profile, pass.now)
            && let Ok(tip) = profile.current_tip.clone()
        {
            match keys_of(seam, pass, warm, &caches, &tip) {
                Ok(keys) => profile.keys = Some(keys),
                Err(problem) => {
                    out.problems.push(problem);
                    continue;
                }
            }
        }
        facts.push(profile);
    }
    let decision = warm::decide(&WarmInput {
        profiles: facts,
        free_jobs: pass.free_jobs,
        now: pass.now,
    });
    out.problems.extend(decision.report);
    out.tips = pass
        .recorded_tips
        .iter()
        .filter(|(profile, _)| profiles.iter().any(|warm| &warm.profile == *profile))
        .map(|(profile, tip)| (profile.clone(), tip.clone()))
        .collect();
    out.tips.extend(decision.tips);
    let mut limited = false;
    for start in decision.starts {
        let undo =
            |tips: &mut BTreeMap<String, String>| match pass.recorded_tips.get(&start.profile) {
                Some(tip) => {
                    tips.insert(start.profile.clone(), tip.clone());
                }
                None => {
                    tips.remove(&start.profile);
                }
            };
        if pass.report_only {
            out.notes.push(format!(
                "warm `{}`: would start ({})",
                start.profile, start.reason
            ));
            out.started.push(start);
            continue;
        }
        if limited {
            out.problems.push(format!(
                "warm `{}`: not dispatched: the provider's rate limit",
                start.profile
            ));
            undo(&mut out.tips);
            continue;
        }
        let inputs = [
            ("profile".to_string(), start.profile.clone()),
            ("key".to_string(), start.key_set.clone()),
        ];
        match pass.forge.workflow_dispatch(
            pass.call,
            pass.repo,
            WARM_WORKFLOW,
            pass.git_ref,
            &inputs,
        ) {
            Ok(()) => {
                out.notes.push(format!(
                    "warm `{}`: started ({})",
                    start.profile, start.reason
                ));
                out.started.push(start);
            }
            Err(error) => {
                limited = matches!(error, ForgeError::RateLimited { .. });
                out.problems.push(format!(
                    "warm `{}`: the dispatch failed: {error}",
                    start.profile
                ));
                undo(&mut out.tips);
            }
        }
    }
    out.notes.extend(out.problems.iter().cloned());
    out
}
