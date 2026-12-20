//! The [`HostedSource`] over a project repository and the forge. Its methods block, so a caller
//! uses it on a background thread. It is the thin, untested layer: every choice of what to show
//! is in [`crate::source`] and [`crate::render`].

use bongos_forge::{Forge as _, GhForge};
use bongos_hosted::dispatch::{
    PASS_RECORD, PassRecord, TIMER_WORKFLOW, VERIFY_RECORD, VerifyRecord, lane_key,
};
use bongos_hosted::github_words::requirements_list;
use bongos_hosted_model::dispatch::workflow_file;
use bongos_lanes::github_host::{
    HostedView, actions_call, in_transaction, load, read_hosted_view, workflow_repository,
};
use bongos_project_repo::ProjectRepo;
use bongos_project_repo_model::authority::{Provenance, RecordKey};

use crate::render::{KindLive, StatusData, SyncData, WorkflowRuns};
use crate::source::{HostedSource, RequirementsData};

/// The namespace whose provenance labels what the commands show.
const NAMESPACE: &str = "hosted";

/// How many runs of one workflow a sync lists.
const RUNS_LIMIT: u32 = 50;

/// The prefix every record's ref name has.
const REF_PREFIX: &str = "refs/bongos/state/v1/";

pub struct RepoSource {
    repo: ProjectRepo,
}

impl RepoSource {
    pub fn new(repo: ProjectRepo) -> Self {
        Self { repo }
    }

    fn provenance(&self) -> Provenance {
        self.repo
            .opened_authority()
            .map_or(Provenance::Live, |system| system.provenance(NAMESPACE))
    }
}

impl HostedSource for RepoSource {
    fn local_authority(&self) -> bool {
        smol::block_on(in_transaction(&self.repo))
    }

    fn requirements(&self) -> Result<RequirementsData, String> {
        let loaded =
            smol::block_on(load(&self.repo, true)).map_err(|error| format!("{error:#}"))?;
        let list = requirements_list(&loaded, &GhForge::new());
        Ok(RequirementsData {
            list,
            provenance: self.provenance(),
        })
    }

    fn status(&self) -> Result<StatusData, String> {
        let loaded =
            smol::block_on(load(&self.repo, true)).map_err(|error| format!("{error:#}"))?;
        let settings = loaded.hosted.clone();
        let planned: Vec<(String, u32)> = loaded
            .plan
            .kinds
            .iter()
            .map(|kind| (kind.name.clone(), kind.cap))
            .collect();
        drop(loaded);
        let mut keys = vec![
            RecordKey::Hosted(PASS_RECORD.to_string()),
            RecordKey::Hosted(VERIFY_RECORD.to_string()),
        ];
        for (kind, cap) in &planned {
            keys.extend((1..=*cap).filter_map(|slot| lane_key(kind, slot)));
        }
        let fresh = smol::block_on(self.repo.read_fresh(&keys))
            .map_err(|error| format!("reading the shared state: {error:#}"))?;
        let kinds = planned
            .into_iter()
            .map(|(name, cap)| {
                let live = (1..=cap)
                    .filter(|slot| {
                        lane_key(&name, *slot)
                            .and_then(|key| fresh.get(&key))
                            .and_then(|record| record.body.parse::<toml::Table>().ok())
                            .is_some_and(|table| {
                                table.get("task").and_then(|v| v.as_str()).is_some()
                            })
                    })
                    .count() as u32;
                KindLive { name, cap, live }
            })
            .collect();
        let record = |name: &str| fresh.get(&RecordKey::Hosted(name.to_string()));
        Ok(StatusData {
            settings,
            kinds,
            pass: record(PASS_RECORD).and_then(|stored| PassRecord::parse(&stored.body)),
            verify: record(VERIFY_RECORD)
                .and_then(|stored| toml::from_str::<VerifyRecord>(&stored.body).ok()),
            provenance: self.provenance(),
        })
    }

    fn hosted_view(&self) -> Result<HostedView, String> {
        smol::block_on(read_hosted_view(&self.repo)).map_err(|error| format!("{error:#}"))
    }

    fn sync(&self) -> Result<SyncData, String> {
        let system = self
            .repo
            .opened_authority()
            .ok_or_else(|| "the project's authority is not open here".to_string())?;
        let report = smol::block_on(system.refresh())
            .map_err(|error| format!("refreshing the shared state: {error:#}"))?;
        let loaded =
            smol::block_on(load(&self.repo, true)).map_err(|error| format!("{error:#}"))?;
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
        let forge = GhForge::new();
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
