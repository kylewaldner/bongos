//! The estimate of each job and run, written when it starts: the pure rule is
//! [`bongos_supervision_model::estimate`]; this reads the ledger's job rows and the dismissed-run
//! rows and writes `supervision/estimate/<run id>` in the `kv` namespace `supervision`.
//!
//! The estimate is written once, at the start of the job or run; it is shown with the row's age
//! in the Supervision view and read by the `stuck-holder` watcher through the snapshot.

use std::collections::BTreeSet;
use std::sync::Arc;

use bongos_lanes_model::LaneId;
use bongos_supervision_model::estimate::{
    DISMISSED_PREFIX, ESTIMATE_PREFIX, Estimate, EstimateParams, HistoryJob, dismissed_runs,
    estimate, estimate_key,
};
use bongos_supervision_model::snapshot::{EstimateEntry, Timestamp};
use bongos_unattended_model::ledger::{JobOutcome, JobRow};

use crate::core::heal_store::{HealOp, HealStore, json_of, json_value};
use crate::router::router_store::SUPERVISION_NAMESPACE;

/// The ledger's job rows (53's `Ledger::jobs`).
pub(crate) trait JobHistory: Send + Sync {
    fn jobs(&self) -> Result<Vec<JobRow>, String>;
}

impl JobHistory for bongos_unattended::Ledger {
    fn jobs(&self) -> Result<Vec<JobRow>, String> {
        bongos_unattended::Ledger::jobs(self, None).map_err(|error| format!("{error:#}"))
    }
}

/// The kind of lane `lane` (`build-2`) is.
pub(crate) fn lane_kind_of(lane: &str) -> Option<String> {
    LaneId::parse(lane).map(|id| id.kind)
}

fn millis(text: &str) -> Option<Timestamp> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.timestamp_millis())
}

/// The ledger rows as an estimate reads them; a row with no readable start is left out.
pub(crate) fn history_of(rows: &[JobRow]) -> Vec<HistoryJob> {
    rows.iter()
        .filter_map(|row| {
            Some(HistoryJob {
                run: row.run.clone(),
                workflow: row.workflow.clone(),
                lane_kind: row.lane.as_deref().and_then(lane_kind_of),
                started: millis(&row.started)?,
                ended: row.ended.as_deref().and_then(millis),
                succeeded: row.outcome == JobOutcome::Succeeded,
                test_mode: row.test_mode,
            })
        })
        .collect()
}

/// Writes the estimate of a job or run when it starts.
pub(crate) struct EstimateWriter {
    store: Arc<dyn HealStore>,
    history: Arc<dyn JobHistory>,
    params: Arc<dyn Fn() -> EstimateParams + Send + Sync>,
    clock: crate::watch::supervision_participant::Clock,
    enabled: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl EstimateWriter {
    pub fn new(
        store: Arc<dyn HealStore>,
        history: Arc<dyn JobHistory>,
        params: Arc<dyn Fn() -> EstimateParams + Send + Sync>,
        clock: crate::watch::supervision_participant::Clock,
        enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Self {
        Self {
            store,
            history,
            params,
            clock,
            enabled,
        }
    }

    /// The estimate of the run `run` of `workflow` (on lane `lane`, for a lane job) that starts
    /// now, written to `supervision/estimate/<run id>`. Nothing is written while
    /// `supervision.enabled` is off (`None`).
    pub fn on_start(
        &self,
        run: &str,
        workflow: &str,
        lane: Option<&str>,
    ) -> Result<Option<Estimate>, String> {
        if !(self.enabled)() {
            return Ok(None);
        }
        let dismissed = self.dismissed()?;
        let jobs = history_of(&self.history.jobs()?);
        let kind = lane.and_then(lane_kind_of);
        let row = estimate(
            &jobs,
            workflow,
            kind.as_deref(),
            &dismissed,
            &(self.params)(),
            (self.clock)(),
        );
        self.store.commit(&[HealOp::Put {
            namespace: SUPERVISION_NAMESPACE,
            key: estimate_key(run),
            value: json_value(row.to_json()),
        }])?;
        Ok(Some(row))
    }

    /// The runs dismissed as legitimately long.
    fn dismissed(&self) -> Result<BTreeSet<String>, String> {
        let rows = self.store.scan(SUPERVISION_NAMESPACE, DISMISSED_PREFIX)?;
        Ok(dismissed_runs(rows.iter().map(|(key, _)| key.as_str())))
    }

    /// The estimate rows of the project, for the snapshot.
    #[cfg(test)]
    pub fn entries(&self) -> Result<Vec<EstimateEntry>, String> {
        read_entries(self.store.as_ref())
    }
}

/// The estimate rows of the store as snapshot entries, by run id.
pub(crate) fn read_entries(store: &dyn HealStore) -> Result<Vec<EstimateEntry>, String> {
    let mut entries: Vec<EstimateEntry> = store
        .scan(SUPERVISION_NAMESPACE, ESTIMATE_PREFIX)?
        .into_iter()
        .filter_map(|(key, value)| {
            let run = key.strip_prefix(ESTIMATE_PREFIX)?;
            let row = Estimate::from_json(json_of(&value)?).ok()?;
            Some(EstimateEntry {
                run: run.to_string(),
                estimate: row.estimate,
                margin: row.margin,
                source: row.source,
                at: row.at,
            })
        })
        .collect();
    entries.sort_by(|a, b| a.run.cmp(&b.run));
    Ok(entries)
}
