//! What the heal and roll coordinators know of a run.

/// What the coordinator needs to know of a run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RunFacts {
    pub workflow: String,
    /// The id of the job the run counts against: the lane run, or the hand-started run itself.
    pub job: String,
    /// The healer started the run: its failures go to the person.
    pub healer_started: bool,
    /// A test-mode run: its failures go to the person.
    pub test_mode: bool,
    /// The only attention the run has is a prerequisite wait (will-arrive or cannot-arrive).
    pub prerequisite_only: bool,
    /// The key of the run's failure, for `heal: now`.
    pub failure_key: Option<String>,
    /// The engine's class of the run's failure; `None` when the run has none.
    pub failure_class: Option<bongos_workflow_model::FailureClass>,
    /// The target the run is parked on when its only attention is a prerequisite wait.
    pub waits_on: Option<String>,
    /// The lane whose job the run is (`build-1`); `None` for a hand-started run.
    pub lane: Option<String>,
    /// The run's status now; `None` when it is not known.
    pub status: Option<bongos_workflow::RunStatus>,
    /// The task the run works on; `None` for a run with no task.
    pub task: Option<String>,
    /// The run's last progress (a passed check or build, a landed result); `None` when it has
    /// made none.
    pub progress_at: Option<bongos_supervision_model::snapshot::Timestamp>,
    /// The definition commit the run's attempt is pinned to; `None` when it is not known.
    pub definition_commit: Option<String>,
}

/// Looks up a run.
pub trait RunFactsSource: Send + Sync {
    fn facts(&self, project: &str, run_id: &str) -> Option<RunFacts>;
}
