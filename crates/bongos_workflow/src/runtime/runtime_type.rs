//! The declaration of [`Runtime`]: a private layer of this crate.

use super::*;

/// The live runs and the loop that drives them.
pub struct Runtime<R: Runner> {
    pub(super) limits: Limits,
    pub(super) runner: R,
    /// In start order: that is the queue order and the order runs are stepped.
    pub(super) runs: Vec<LiveRun>,
    /// Queued runs, oldest first.
    pub(super) queue: VecDeque<String>,
    /// Set by [`Runtime::quit`]: nothing starts after it.
    pub(super) quitting: bool,
    /// Whether a succeeded end waits for the engine ([`Runtime::hold_success`]).
    pub(super) hold_success: bool,
    /// Runs whose succeeded end waits for [`Runtime::settle`], oldest first, not yet taken.
    pub(super) settling: Vec<String>,
    /// The built-in program nodes, run instead of through `runner`.
    pub(super) builtins: BuiltinNodes,
    /// Queued runs not admitted until let start ([`Runtime::hold_back`]).
    pub(super) held_back: BTreeSet<String>,
    /// Run slots taken by a person's test cases, which run in a bench's own runtime.
    pub(super) case_slots: usize,
    /// Set by [`Runtime::drain`], cleared by [`Runtime::undrain`]: no node starts.
    pub(super) draining: bool,
    /// The drains waiting for no node process to run.
    pub(super) drain_waiters: Vec<oneshot::Sender<()>>,
    /// The grants of the live runs, per run and scope, in memory only.
    pub(super) consents: Arc<dyn RunConsentStore>,
    /// Whether a graph edit sink is set ([`Runtime::set_graph_edits`]); without one a try
    /// returning a `graph_edits` field fails.
    pub(super) graph_edits: bool,
    /// The graph edit fields of held tries, not yet taken by the engine, in order.
    pub(super) graph_submissions: Vec<GraphEditSubmission>,
    /// What decides whether a key may start now ([`Runtime::set_admission`]); every start goes
    /// with none.
    pub(super) admission: Option<Box<dyn NodeAdmission>>,
    /// Whether environment failures wait instead of failing or being retried
    /// (`unattended_runs.enabled`, [`Runtime::set_env_waits`]).
    pub(super) env_waits: bool,
    /// Whether a start asks the start gates first ([`Runtime::set_start_gates`]); only while
    /// environment waits are on.
    pub(super) gated: bool,
    /// The start gates' questions and answers ([`StartGateQueue`]).
    pub(super) start_gates: StartGateQueue,
    /// What the engine does with questions, decisions and stops while environment waits are on
    /// ([`Runtime::set_unattended_rules`]).
    pub(super) rules: UnattendedRules,
    /// The tool-call rules a test-mode run's agent steps get besides their own
    /// ([`Runtime::set_test_mode_rules`]): their refusals are recorded as `TestModeRefused`, and
    /// a `command` wait of a test-mode run that one refuses never runs.
    pub(super) test_mode_rules: Vec<bongos_unattended_model::policy::Rule>,
    /// Where a node's gate reads the project's `[[gates]]` rules when it opens
    /// ([`Runtime::set_gate_rules`]); with none every gate asks.
    pub(super) gate_rules: Option<Box<dyn GateRuleSource>>,
    /// Where a spreading fan-out is placed ([`Runtime::set_fan_placement`]); with none every
    /// spread is kept here and runs as a plain fan-out.
    pub(super) fan_placement: Option<Box<dyn FanPlacement>>,
    /// The runs the placement was told to give up (once each, whichever way the run ended).
    pub(super) placement_released: BTreeSet<String>,
    /// The runs loaded from disk whose placed fans the placement has not been offered yet.
    pub(super) to_adopt: Vec<String>,
    /// The runs whose placement gave their task back ([`Runtime::given_back`]), until their
    /// cancel ends them as given back.
    pub(super) given_back: BTreeMap<String, GivenBack>,
    /// The spreads whose placement answered [`Placed::Wait`]: not offered again until the next
    /// tick, by run and fan.
    pub(super) spread_waits: BTreeSet<(String, NodeKey)>,
    /// The spreads waiting for their placement since an earlier answer, until another answer
    /// or their run's cancel: a wait is logged once, on the change into waiting.
    pub(super) spread_waiting: BTreeSet<(String, NodeKey)>,
    /// How many waits were logged.
    #[cfg(test)]
    pub(super) waits_logged: usize,
    /// `github_lanes.fan_out_checks` ([`Runtime::set_fan_out_checks`]): a spread program node may
    /// be placed, and a branch of it run here reads a frozen document.
    pub(super) fan_out_checks: bool,
    /// The programs registered as detached built-ins ([`Runtime::set_detached_programs`]): a
    /// [`Runtime::tick`] with no freeze keeps a fan with such a node here.
    pub(super) detached_programs: BTreeSet<String>,
    /// The placed keys whose finish waits for its bundle to be adopted, by run and key, in this
    /// process only: a crash before the finish is appended leaves the key placed, and the
    /// placement's news after the restart adopts it again.
    /// A key returned unfinished loses its entry, so a later placement of it adopts afresh.
    pub(super) adopting: BTreeMap<(String, NodeKey), PendingAdoption>,
    /// The adoptions that ended, not yet appended as finishes, in order, by run, key and id.
    pub(super) adopted: Vec<(String, NodeKey, u64, Result<Value, String>)>,
    /// The id the next pending adoption gets.
    pub(super) next_adoption: u64,
    /// The files the hosted branch of a placed key reported, by run and key, from its finish's
    /// news until that finish is appended (a finish held for its graph edits keeps them).
    pub(super) placed_files: BTreeMap<(String, NodeKey), Vec<FinishedFile>>,
}
