//! The declaration of [`Lifecycle`]: a private layer of this crate.

use super::*;

/// The live runs and their records, over a [`Runtime`].
pub struct Lifecycle<R: Runner> {
    pub(super) runtime: Runtime<R>,
    pub(super) worktrees: Box<dyn RunWorktrees>,
    pub(super) settings: WorkflowsSettings,
    pub(super) runs: Vec<RunEntry>,
    /// What the last event for a run said: its status and its open gates, so a second gate in a
    /// run that already waits is an update too.
    pub(super) statuses: BTreeMap<RunId, (RunStatus, BTreeSet<NodeKey>)>,
    pub(super) events: Vec<WorkflowEvent>,
    /// How many decisions of each run were handed on, and those not taken yet.
    pub(super) decisions_seen: BTreeMap<RunId, usize>,
    pub(super) new_decisions: Vec<NewDecision>,
    /// The files of the projects whose writer moves to another process now: no run starts under
    /// them ([`Self::refuse_starts_under`]).
    pub(super) moving: Vec<PathBuf>,
    /// The runs of the projects another process writes, read from their records to be shown
    /// ([`Self::observe_runs`]), in start order. Nothing drives them here and no command reaches
    /// them: every command looks among `runs` only.
    pub(super) observed: Vec<ObservedRun>,
    /// The wall clock an answer to a sandbox ask is timed by; tests set a fixed one.
    pub(super) clock: WallClock,
    /// Whether a start of a checked run is held until its start preflight passed.
    pub(super) gating: bool,
    /// The runs held for their start preflight, with what the start left to make.
    pub(super) gated: BTreeMap<RunId, Gated>,
    /// The version of this process, recorded on each attempt it creates; tests set another.
    pub(super) bongos_version: String,
    /// `work.repositories` as the app has them, each name with its expanded checkout path: where
    /// a run with no task finds the declared repository of its tree when it is bound.
    pub(super) checkouts: Vec<(String, PathBuf)>,
}
