//! The estimated duration of a job or run: the median wall time of the last earlier finished jobs
//! of the same workflow (and lane kind, for a lane job), with a margin. Pure: the ledger's rows
//! come in as [`HistoryJob`]s and the clock is injected.
//!
//! The row of a run is `supervision/estimate/<run id>` in the `kv` namespace `supervision`.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::snapshot::Timestamp;

/// The prefix of an estimate row's key.
pub const ESTIMATE_PREFIX: &str = "supervision/estimate/";

/// The prefix of the rows that mark a run dismissed as legitimately long.
pub const DISMISSED_PREFIX: &str = "supervision/overrun/dismissed/";

/// The key of the estimate row of `run`.
pub fn estimate_key(run: &str) -> String {
    format!("{ESTIMATE_PREFIX}{run}")
}

/// The key of the row that says `run` was dismissed as legitimately long.
pub fn dismissed_key(run: &str) -> String {
    format!("{DISMISSED_PREFIX}{run}")
}

/// The run ids of the dismissed rows among `keys`.
pub fn dismissed_runs<'a>(keys: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
    keys.into_iter()
        .filter_map(|key| key.strip_prefix(DISMISSED_PREFIX))
        .map(str::to_string)
        .collect()
}

/// Where an estimate comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstimateSource {
    /// The median of `n` earlier jobs.
    History { n: u32 },
    /// Too few earlier jobs: there is no estimate.
    #[default]
    Fallback,
}

/// The settings that shape an estimate: `watch.estimate_history`, `watch.estimate_min_jobs` and
/// `watch.estimate_margin_percent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EstimateParams {
    pub history: usize,
    pub min_jobs: usize,
    pub margin_percent: u64,
}

impl Default for EstimateParams {
    fn default() -> Self {
        Self {
            history: 20,
            min_jobs: 3,
            margin_percent: 50,
        }
    }
}

/// One job of the ledger, as far as an estimate reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryJob {
    pub run: String,
    pub workflow: String,
    /// The kind of the lane that ran the job; `None` for a hand-started run.
    pub lane_kind: Option<String>,
    pub started: Timestamp,
    /// `None` while the job runs.
    pub ended: Option<Timestamp>,
    pub succeeded: bool,
    pub test_mode: bool,
}

impl HistoryJob {
    /// The wall time from start to end, in milliseconds; `None` for a job that has not ended.
    pub fn wall_ms(&self) -> Option<i64> {
        self.ended.map(|ended| (ended - self.started).max(0))
    }
}

/// An estimate row: the estimated wall time and its margin in milliseconds, where they come from
/// and when the row was written (the start of the job or run).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Estimate {
    pub estimate: i64,
    pub margin: i64,
    pub source: EstimateSource,
    pub at: Timestamp,
}

impl Estimate {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|error| error.to_string())
    }

    /// Whether the estimate comes from earlier jobs.
    pub fn has_history(&self) -> bool {
        matches!(self.source, EstimateSource::History { .. })
    }

    /// The estimate plus its margin, when there is an estimate.
    pub fn limit(&self) -> Option<i64> {
        self.has_history().then_some(self.estimate + self.margin)
    }
}

/// Whether `job` counts toward an estimate: it has ended, it is not a test-mode job, and a run
/// dismissed as legitimately long (`dismissed`, from the `supervision/overrun/dismissed/` rows)
/// counts only when it succeeded.
pub fn counts(job: &HistoryJob, dismissed: &BTreeSet<String>) -> bool {
    job.ended.is_some() && !job.test_mode && (job.succeeded || !dismissed.contains(&job.run))
}

fn median(sorted: &[i64]) -> i64 {
    let n = sorted.len();
    if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2
    }
}

/// The 90th percentile by the nearest rank.
fn p90(sorted: &[i64]) -> i64 {
    let rank = (sorted.len() * 9).div_ceil(10).max(1);
    sorted[rank - 1]
}

/// The estimate of a job of `workflow` (and `lane_kind`, for a lane job) starting at `now`: the
/// median wall time of the last `params.history` finished jobs of the same workflow and lane
/// kind, the margin the larger of the 90th percentile minus the median and
/// `params.margin_percent` of the median. With fewer than `params.min_jobs` such jobs the source
/// is [`EstimateSource::Fallback`].
pub fn estimate(
    jobs: &[HistoryJob],
    workflow: &str,
    lane_kind: Option<&str>,
    dismissed: &BTreeSet<String>,
    params: &EstimateParams,
    now: Timestamp,
) -> Estimate {
    let mut same: Vec<&HistoryJob> = jobs
        .iter()
        .filter(|job| {
            job.workflow == workflow
                && counts(job, dismissed)
                && lane_kind.is_none_or(|kind| job.lane_kind.as_deref() == Some(kind))
        })
        .collect();
    // The most recently ended first; the run id settles ties.
    same.sort_by(|a, b| (b.ended, &b.run).cmp(&(a.ended, &a.run)));
    same.truncate(params.history);
    if same.is_empty() || same.len() < params.min_jobs.max(1) {
        return Estimate {
            estimate: 0,
            margin: 0,
            source: EstimateSource::Fallback,
            at: now,
        };
    }
    let mut walls: Vec<i64> = same.iter().filter_map(|job| job.wall_ms()).collect();
    walls.sort_unstable();
    let middle = median(&walls);
    let spread = p90(&walls) - middle;
    let floor = middle * params.margin_percent as i64 / 100;
    Estimate {
        estimate: middle,
        margin: spread.max(floor),
        source: EstimateSource::History {
            n: walls.len() as u32,
        },
        at: now,
    }
}

/// How long `ms` is, as "1 h 40 m" (hours dropped under one hour, minutes under one minute).
pub fn duration_text(ms: i64) -> String {
    let minutes = (ms.max(0) + 30_000) / 60_000;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} m"),
        (h, 0) => format!("{h} h"),
        (h, m) => format!("{h} h {m} m"),
    }
}
