//! The progress of a hosted lane's live run, and the cancel record the driver reads.
//!
//! A hosted lane publishes [`Progress`] in its lane ref (`LaneClaim.progress`) so the dispatcher's
//! pass can judge the run (stall, overrun) without a machine of its own to look at: the fields
//! are the ones those tests read of a local run. This module holds the pure part:
//!
//! - [`build`] makes the [`Progress`] of a run from a plain [`RunInput`] (what the local
//!   workflow engine shows of it, read by the host). A node that waits on a gate or a pool gives
//!   the run an attention (`waiting`, with the time it began); a heal run says so in
//!   `started_by`. `overrun_dismissed` is not carried: it has no remote source.
//! - [`ProgressWriter`] decides when to write: never without a live run, only when the progress
//!   changed, at most every `progress_seconds` after the last write, and
//!   never while a write is in flight. A write the store skips (the write budget is spent) or
//!   that fails is dropped, not queued and not counted as a write, so the next tick offers the
//!   newer state.
//! - [`cancel_name`] and [`cancel_requested`]: the record `hosted/cancel-<run id>`, which the
//!   dispatcher's pass writes for a run it cancels, and the driver reads at its ticks.
//!
//! The write itself is one swap of the engine's own lane ref
//! (`bongos_lanes::remote_claims::write_progress`); the pass only reads that ref.

use bongos_hosted_model::note::HostedRun;
use bongos_lanes_model::{
    NodeProgress, Progress, ProgressAttention, ProgressLifecycle, ProgressWait,
};

/// The start of the name of a cancel record, `cancel-<run id>`, under `hosted/`.
pub const CANCEL_PREFIX: &str = "cancel-";

/// The name, under `hosted/`, of the record that asks for the hosted run `run_id` to be cancelled.
pub fn cancel_name(run_id: &str) -> String {
    format!("{CANCEL_PREFIX}{run_id}")
}

/// Whether the cancel record of `run` exists, read through `exists` with its name. A job with no
/// run identity has no cancel record; a record of another run id is not asked for.
pub fn cancel_requested(
    run: Option<&HostedRun>,
    exists: impl FnOnce(&str) -> Result<bool, String>,
) -> Result<bool, String> {
    match run {
        Some(run) => exists(&cancel_name(&run.run_id)),
        None => Ok(false),
    }
}

/// What the local engine shows of the live run, as the host reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunInput {
    pub lifecycle: ProgressLifecycle,
    pub attention: ProgressAttention,
    /// When the event that raised the attention happened, from the run log.
    pub attention_since: Option<i64>,
    pub test_mode: bool,
    /// Who started the run, as its record names it (`healer` for a heal run); empty when unknown.
    pub started_by: String,
    pub started_at: Option<i64>,
    pub progress_at: Option<i64>,
    pub last_event_at: Option<i64>,
    pub time_limit_at: Option<i64>,
    pub checked: bool,
    pub branch_tip: Option<String>,
    /// The phase text; made from what the nodes wait on when empty.
    pub phase: String,
    pub nodes: Vec<NodeProgress>,
}

fn waits(node: &NodeProgress) -> bool {
    node.waiting != ProgressWait::None
}

fn wait_word(wait: ProgressWait) -> &'static str {
    match wait {
        ProgressWait::None => "",
        ProgressWait::Pool => "a pool",
        ProgressWait::Wait => "a wait",
        ProgressWait::Gate => "a gate",
        ProgressWait::Environment => "its environment",
        ProgressWait::Check => "a check",
        ProgressWait::Parked => "being parked",
        ProgressWait::Prerequisite => "a prerequisite",
    }
}

/// The progress `input` publishes. A run that has a node waiting (on a gate, a pool and so on)
/// publishes `attention` (`waiting` unless it already has one), its `attention_since` (the time
/// the run log gives, else its last event, else its start) and the nodes' `waiting`; a run with
/// no wait publishes no `attention_since`. The nodes are sorted by key.
pub fn build(input: &RunInput) -> Progress {
    let mut nodes = input.nodes.clone();
    nodes.sort_by(|a, b| a.key.cmp(&b.key));
    let waiting = nodes
        .iter()
        .find(|node| waits(node))
        .map(|node| node.waiting);
    let attention = match (input.attention, waiting) {
        (ProgressAttention::None, Some(_)) => ProgressAttention::Waiting,
        (attention, _) => attention,
    };
    let attention_since = (attention != ProgressAttention::None)
        .then(|| {
            input
                .attention_since
                .or(input.last_event_at)
                .or(input.started_at)
        })
        .flatten();
    let phase = if input.phase.is_empty() {
        waiting
            .map(|wait| format!("waiting on {}", wait_word(wait)))
            .unwrap_or_default()
    } else {
        input.phase.clone()
    };
    Progress {
        lifecycle: input.lifecycle,
        attention,
        attention_since,
        test_mode: input.test_mode,
        started_by: input.started_by.clone(),
        started_at: input.started_at,
        progress_at: input.progress_at,
        last_event_at: input.last_event_at,
        time_limit_at: input.time_limit_at,
        checked: input.checked,
        branch_tip: input.branch_tip.clone(),
        phase,
        nodes,
        fans: Vec::new(),
        work_ahead: None,
    }
}

/// What the store did with a write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteResult {
    Written,
    /// The write budget is spent: nothing was written, nothing is queued.
    BudgetSpent,
    /// The lane holds no claim on the remote: nothing to write into.
    NoClaim,
    /// The write failed (the remote could not be reached, another writer won): dropped.
    Failed(String),
}

/// What one tick of the writer did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No live run: nothing is written.
    NoRun,
    /// The progress is what the last write carried. `progress_at` counts as part of it: it is the
    /// time the newest step finished, read from the run's files (never the clock), so it moves only
    /// when a step finishes, and the overrun deadline reads it, so it has to reach the ref.
    Unchanged,
    /// It changed, but the last write was less than the interval ago.
    NotDue,
    /// An earlier write has not ended yet.
    InFlight,
    Written,
    BudgetSpent,
    NoClaim,
    Failed(String),
}

impl Outcome {
    /// One line for the job's detail file; no task text.
    pub fn text(&self) -> String {
        match self {
            Outcome::NoRun => "no live run: nothing to publish".to_string(),
            Outcome::Unchanged => "unchanged: nothing written".to_string(),
            Outcome::NotDue => "changed, not due yet".to_string(),
            Outcome::InFlight => "the last write is still running".to_string(),
            Outcome::Written => "progress written".to_string(),
            Outcome::BudgetSpent => "the write budget is spent: skipped".to_string(),
            Outcome::NoClaim => "the lane holds no claim: nothing written".to_string(),
            Outcome::Failed(error) => format!("the write failed and was dropped: {error}"),
        }
    }
}

impl From<WriteResult> for Outcome {
    fn from(result: WriteResult) -> Self {
        match result {
            WriteResult::Written => Outcome::Written,
            WriteResult::BudgetSpent => Outcome::BudgetSpent,
            WriteResult::NoClaim => Outcome::NoClaim,
            WriteResult::Failed(error) => Outcome::Failed(error),
        }
    }
}

/// What [`ProgressWriter::begin`] decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begin {
    /// Nothing to write (the reason).
    Skip(Outcome),
    /// Write this; end it with [`ProgressWriter::finish`].
    Write(Progress),
}

/// The write of a progress through the store, for [`ProgressWriter::tick`].
pub trait ProgressSink {
    fn write(&mut self, progress: &Progress) -> WriteResult;
}

/// Decides when the progress of a run is written. `now` is Unix seconds, passed in by the caller.
#[derive(Debug)]
pub struct ProgressWriter {
    interval: u64,
    /// What the last successful write carried.
    written: Option<Progress>,
    /// When it was written.
    last_write: Option<u64>,
    in_flight: bool,
}

impl ProgressWriter {
    /// A writer that writes at most every `interval_seconds` (at least one).
    pub fn new(interval_seconds: u64) -> Self {
        Self {
            interval: interval_seconds.max(1),
            written: None,
            last_write: None,
            in_flight: false,
        }
    }

    /// The interval follows the settings.
    pub fn set_interval(&mut self, interval_seconds: u64) {
        self.interval = interval_seconds.max(1);
    }

    /// Decides at `now` what to do with `current`, the progress of the live run (`None` when the
    /// engine has no live run). A [`Begin::Write`] marks a write in flight until
    /// [`Self::finish`].
    pub fn begin(&mut self, now: u64, current: Option<&Progress>) -> Begin {
        let Some(current) = current else {
            // The run ended: the next run starts from nothing written.
            self.written = None;
            self.last_write = None;
            return Begin::Skip(Outcome::NoRun);
        };
        if self.in_flight {
            return Begin::Skip(Outcome::InFlight);
        }
        if self
            .written
            .as_ref()
            .is_some_and(|written| written == current)
        {
            return Begin::Skip(Outcome::Unchanged);
        }
        if self
            .last_write
            .is_some_and(|last| now.saturating_sub(last) < self.interval)
        {
            return Begin::Skip(Outcome::NotDue);
        }
        self.in_flight = true;
        Begin::Write(current.clone())
    }

    /// Ends the write [`Self::begin`] asked for: only a written progress is remembered, so one
    /// that was skipped or failed is offered again, newer, at the next tick.
    pub fn finish(&mut self, now: u64, progress: Progress, result: &WriteResult) {
        self.in_flight = false;
        if *result == WriteResult::Written {
            self.written = Some(progress);
            self.last_write = Some(now);
        }
    }

    /// [`Self::begin`], the write through `sink` and [`Self::finish`], for a caller that writes
    /// in line.
    pub fn tick(
        &mut self,
        now: u64,
        current: Option<&Progress>,
        sink: &mut dyn ProgressSink,
    ) -> Outcome {
        match self.begin(now, current) {
            Begin::Skip(outcome) => outcome,
            Begin::Write(progress) => {
                let result = sink.write(&progress);
                self.finish(now, progress, &result);
                result.into()
            }
        }
    }
}
