//! What the commands reach outside the window: the forge, the proposal read from a project
//! repository and the source of the three read commands. Production uses [`Seam::default`]; a
//! test installs its own as a global so a fake can stand in for each.

use std::sync::Arc;

use bongos_forge::{CallOptions, Forge, GhForge};
use bongos_hosted::set_up::Proposal;
use bongos_lanes::github_host::{PlanSettings, actions_call};
use bongos_project_repo::ProjectRepo;
use gpui::{App, Global};

use crate::cancel::{CancelRead, CancelTarget, LiveRun};
use crate::repo_source::RepoSource;
use crate::source::HostedSource;

/// Reads the proposal of a project repository.
pub type ProposalReader =
    Arc<dyn Fn(&ProjectRepo, PlanSettings) -> Result<Proposal, String> + Send + Sync>;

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
    pub target: TargetReader,
    pub source: SourceFactory,
}

impl Default for Seam {
    fn default() -> Self {
        Self {
            forge: Arc::new(GhForge::new()),
            call: Arc::new(actions_call),
            proposal: Arc::new(crate::set_up::proposal_for),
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
