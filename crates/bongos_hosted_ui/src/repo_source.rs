//! The [`HostedSource`] over a project repository and the forge. Its methods block, so a caller
//! uses it on a background thread. It is the thin, untested layer: every choice of what to show
//! is in [`crate::source`] and [`crate::render`].

use std::sync::Arc;

use bongos_forge::Forge;
use bongos_hosted::dispatch::{
    PASS_RECORD, PassRecord, TIMER_WORKFLOW, VERIFY_RECORD, VerifyRecord,
};
use bongos_hosted::github_words::{LiveCounts, requirements_list};
use bongos_hosted_model::dispatch::workflow_file;
use bongos_lanes::github_host::{
    HostedView, PlanSettings, actions_call, fan_cap, held_view_of, in_transaction, load,
    planned_kinds, read_hosted_view, read_status_records, retry_rounds_of, workflow_repository,
};
use bongos_project_repo::{ProjectRepo, fresh_read_provenance};
use bongos_project_repo_model::authority::{Provenance, RecordKey, UnixSeconds};

use crate::render::{StatusData, SyncData, WorkflowRuns};
use crate::source::{HostedSource, RequirementsData};

/// The namespace whose provenance labels what the commands show.
const NAMESPACE: &str = "hosted";

/// How many runs of one workflow a sync lists.
const RUNS_LIMIT: u32 = 50;

/// The prefix every record's ref name has.
const REF_PREFIX: &str = "refs/bongos/state/v1/";

/// The wall clock in unix seconds; this layer is the thin, untested one.
fn unix_now() -> UnixSeconds {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

pub struct RepoSource {
    repo: ProjectRepo,
    /// `github_lanes.job_budget`, `github_lanes.warm_setup` and `github_lanes.cache_limits`,
    /// read once by the caller.
    settings: PlanSettings,
    forge: Arc<dyn Forge>,
}

impl RepoSource {
    pub fn new(repo: ProjectRepo, settings: PlanSettings, forge: Arc<dyn Forge>) -> Self {
        Self {
            repo,
            settings,
            forge,
        }
    }

    /// Where the records show just read fresh from the shared state come from.
    fn fresh_provenance(&self) -> Provenance {
        fresh_read_provenance(
            self.repo.opened_authority().as_deref(),
            NAMESPACE,
            unix_now(),
        )
    }
}

impl HostedSource for RepoSource {
    fn local_authority(&self) -> bool {
        smol::block_on(in_transaction(&self.repo))
    }

    fn requirements(&self) -> Result<RequirementsData, String> {
        let loaded = smol::block_on(load(&self.repo, true, self.settings))
            .map_err(|error| format!("{error:#}"))?;
        let list = requirements_list(&loaded, &*self.forge);
        Ok(RequirementsData {
            list,
            token_section: loaded.token_section,
            provenance: self.fresh_provenance(),
        })
    }

    fn status(&self) -> Result<StatusData, String> {
        let loaded = smol::block_on(load(&self.repo, true, self.settings))
            .map_err(|error| format!("{error:#}"))?;
        let settings = loaded.hosted.clone();
        let planned = planned_kinds(&loaded);
        let fan_cap = fan_cap(&loaded);
        drop(loaded);
        // The one read that feeds the counts; the word counts from the same function.
        let fresh = smol::block_on(read_status_records(
            &self.repo,
            &planned,
            fan_cap,
            self.settings.budget,
            settings.self_healing.queue.as_deref(),
        ))
        .map_err(|error| format!("reading the shared state: {error:#}"))?;
        let live = LiveCounts::from_records(&planned, fan_cap, &fresh);
        let held = held_view_of(
            &fresh,
            settings.self_healing.queue.as_deref(),
            retry_rounds_of(&settings.self_healing),
        );
        let record = |name: &str| fresh.get(&RecordKey::Hosted(name.to_string()));
        Ok(StatusData {
            settings,
            kinds: live.kinds,
            fan: live.fan,
            endings: live.endings,
            pass: record(PASS_RECORD).and_then(|stored| PassRecord::parse(&stored.body)),
            verify: record(VERIFY_RECORD)
                .and_then(|stored| toml::from_str::<VerifyRecord>(&stored.body).ok()),
            provenance: self.fresh_provenance(),
            refresh_error: self
                .repo
                .opened_authority()
                .and_then(|system| system.last_refresh_error()),
            job_budget: self.settings.budget,
            held: Some(held),
        })
    }

    fn hosted_view(&self) -> Result<HostedView, String> {
        smol::block_on(read_hosted_view(&self.repo, self.settings))
            .map_err(|error| format!("{error:#}"))
    }

    fn sync(&self) -> Result<SyncData, String> {
        let system = self
            .repo
            .opened_authority()
            .ok_or_else(|| "the project's authority is not open here".to_string())?;
        let report = smol::block_on(system.refresh())
            .map_err(|error| format!("refreshing the shared state: {error:#}"))?;
        let loaded = smol::block_on(load(&self.repo, true, self.settings))
            .map_err(|error| format!("{error:#}"))?;
        let slug = workflow_repository(&loaded).ok_or_else(|| {
            "the repository the workflows run in is not known (GITHUB_REPOSITORY)".to_string()
        })?;
        let mut workflows: Vec<String> = loaded
            .plan
            .kinds
            .iter()
            .map(|kind| workflow_file(&kind.name))
            .collect();
        workflows.push(TIMER_WORKFLOW.to_string());
        drop(loaded);
        let forge = &self.forge;
        let call = actions_call();
        let runs = workflows
            .into_iter()
            .map(
                |workflow| match forge.runs_list(&call, &slug, &workflow, RUNS_LIMIT) {
                    Ok(list) => WorkflowRuns {
                        workflow,
                        listed: list.len() as u32,
                        live: list.iter().filter(|run| run.status != "completed").count() as u32,
                        error: None,
                    },
                    Err(error) => WorkflowRuns {
                        workflow,
                        listed: 0,
                        live: 0,
                        error: Some(error.to_string()),
                    },
                },
            )
            .collect();
        let changed = report
            .changed
            .iter()
            .map(|key| {
                let name = key.ref_name();
                name.strip_prefix(REF_PREFIX).unwrap_or(&name).to_string()
            })
            .collect();
        Ok(SyncData {
            changed,
            read_at: report.at,
            runs,
        })
    }
}
