use bongos_checks_model::NoVerdictReason;

use crate::engine::Refusal;

/// What went wrong in the checks crate, one variant per message of the string-result seams
/// (`FlakyQueue`, `RegistryRepo`, `RegistryProof`, `ProofSource`). Each Display is the text the
/// seams produced as a bare `String`.
#[derive(Debug, thiserror::Error)]
pub enum ChecksError {
    #[error("{0}")]
    Refused(#[from] Refusal),
    #[error("{0}")]
    NoVerdict(NoVerdictReason),
    #[error("no fix queue is available")]
    NoQueue,
    #[error("no flaky.toml in the definitions")]
    NoRegistry,
    #[error("the project {project} is not open here")]
    ProjectNotOpen { project: String },
    #[error("the state of the project {project} is not open")]
    ProjectStateNotOpen { project: String },
    #[error("reading flaky.toml at master: {0}")]
    ReadingMaster(String),
    #[error("listing the changes: {0}")]
    ListingChanges(String),
    #[error("making the working copy: {0}")]
    MakingWorkingCopy(String),
    #[error("no working copy of the change {change_id} is known")]
    NoWorkingCopy { change_id: String },
    #[error("creating {path}: {why}")]
    CreatingFolder { path: String, why: String },
    #[error("writing {path}: {why}")]
    WritingFile { path: String, why: String },
    #[error("landing the change {change_id}: {why}")]
    Landing { change_id: String, why: String },
    #[error("abandoning the change: {0}")]
    Abandoning(String),
    #[error("reading the pull request of {change_id}: {why}")]
    ReadingPullRequest { change_id: String, why: String },
    #[error("master moved at every landing ({tries} tries): {reason}")]
    MasterMoved { tries: usize, reason: String },
    #[error("the checks engine is not running")]
    EngineNotRunning,
    #[error("the checks engine stopped")]
    EngineStopped,
    #[error("reading the flaky proofs: {0}")]
    ReadingProofs(String),
    #[error("reading {path}: {why}")]
    ReadingRegistry { path: String, why: String },
    #[error("no evidence is known to {subject}")]
    NoEvidence { subject: String },
    #[error("writing the proof to {subject}: {why}")]
    WritingProof { subject: String, why: String },
    #[error("the filing names no fix queue")]
    NoFilingQueue,
    #[error("flaky.toml at master is invalid: line {line}: {message}")]
    MasterInvalid { line: usize, message: String },
    #[error("{0}")]
    LandRefused(String),
    #[error("{0:#}")]
    Failed(#[from] anyhow::Error),
}

impl From<NoVerdictReason> for ChecksError {
    fn from(reason: NoVerdictReason) -> Self {
        Self::NoVerdict(reason)
    }
}
