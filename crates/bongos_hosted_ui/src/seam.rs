//! What the commands reach outside the window: the forge, the proposal and the set up input read
//! from a project repository, the git writes, the verify record, the clock of the waits and the
//! source of the three read commands. Production uses [`Seam::default`]; a
//! test installs its own as a global so a fake can stand in for each.

use std::sync::Arc;

use bongos_forge::{CallOptions, Forge, GhForge};
use bongos_hosted::retry::{Clock, SystemClock};
use bongos_hosted::set_up::{Proposal, SetUpInput, Writes};
use bongos_lanes::github_host::PlanSettings;
use bongos_project_repo::ProjectRepo;
use gpui::{App, Global};

/// The provider call options of the hosted actions, over the process's environment.
pub(crate) fn process_actions_options() -> CallOptions {
    bongos_hosted::tokens::actions_options(&|name| std::env::var(name).ok())
}

use crate::cancel::{CancelRead, CancelTarget, LiveRun};
use crate::repo_source::RepoSource;
use crate::source::HostedSource;

/// Reads the proposal of a project repository.
pub type ProposalReader =
    Arc<dyn Fn(&ProjectRepo, PlanSettings) -> Result<Proposal, String> + Send + Sync>;

/// Reads what set up needs from a project repository.
pub type InputReader =
    Arc<dyn Fn(&ProjectRepo, PlanSettings) -> Result<SetUpInput, String> + Send + Sync>;

/// Makes the git writes of a proposal.
pub type WritesFactory = Arc<dyn Fn(&Proposal) -> Box<dyn Writes + Send + Sync> + Send + Sync>;

/// Reads the body of the `hosted/verify` record of a project repository, fresh.
pub type RecordReader = Arc<dyn Fn(&ProjectRepo) -> Result<Option<String>, String> + Send + Sync>;

/// Makes the source of the read commands for a project repository.
pub type SourceFactory =
    Arc<dyn Fn(ProjectRepo, PlanSettings, Arc<dyn Forge>) -> Box<dyn HostedSource> + Send + Sync>;

/// Reads the target of cancelling a run (whether a lane ref holds a task).
pub type TargetReader =
    Arc<dyn Fn(&ProjectRepo, &CancelRead, &LiveRun) -> Result<CancelTarget, String> + Send + Sync>;

/// The options of a forge call (the token the commands use), read when a command runs.
pub type CallReader = Arc<dyn Fn() -> CallOptions + Send + Sync>;

#[derive(Clone)]
pub struct Seam {
    pub forge: Arc<dyn Forge>,
    pub call: CallReader,
    pub proposal: ProposalReader,
    pub input: InputReader,
    pub writes: WritesFactory,
    pub record: RecordReader,
    /// The clock of the requirement reads and of the waits after set up.
    pub clock: Arc<dyn Clock>,
    pub target: TargetReader,
    pub source: SourceFactory,
}

impl Default for Seam {
    fn default() -> Self {
        Self {
            forge: Arc::new(GhForge::new()),
            call: Arc::new(process_actions_options),
            proposal: Arc::new(crate::set_up::proposal_for),
            input: Arc::new(crate::set_up::read_input),
            writes: Arc::new(|proposal| Box::new(crate::set_up::GitWrites::for_proposal(proposal))),
            record: Arc::new(crate::set_up::read_verify_record),
            clock: Arc::new(SystemClock::new()),
            target: Arc::new(crate::cancel::read_target),
            source: Arc::new(|repo, settings, forge| {
                Box::new(RepoSource::new(repo, settings, forge))
            }),
        }
    }
}

impl Global for Seam {}

impl Seam {
    /// The installed seam, else the production one.
    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>().cloned().unwrap_or_default()
    }
}
