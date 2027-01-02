//! What the hosted code (`github_host`, the hosted engine crate's `branch` and the hosted test support) reads of the
//! rest of the lanes crate, named in one place. Every item is `pub`, so the hosted code can be
//! built on this surface alone.

pub use crate::accept_graph::file_at;
pub use crate::definitions::{LANES_FILE, LANES_FOLDER};
pub use crate::dispatch_job::{give_back_guard, snapshot_guard_of};
pub use crate::dispatcher::{pick_options_with, pipelining_setting};
pub use crate::dry_run::HostedWait;
pub use crate::engine_scope::EngineScope;
pub use crate::fan_seam::{
    Conditions, DEFAULT_TICK, FanSeam, FanSeamSlot, Installed, PartsFactory, RepositoryGit,
    SeamConfig, SeamParts, SystemClock as FanSystemClock, fans_of, installed as installed_fan_seam,
};
pub use crate::fix_facts::{Changed, GraphFacts, fix_holds};
pub use crate::host::{live_facts, live_facts_on_disk, remote_authority};
pub use crate::hosted_progress::{Observed, branch_tip, observe as observe_hosted_progress};
pub use crate::hosted_write_filter::{install as install_write_filter, install_without_token};
pub use crate::job_trees::job_work;
pub use crate::lanes_rows::{
    CapUsage, HOSTED_PLACE, HostedHalted, caps_line, hosted_rows_of_status,
};
pub use crate::pick_extension::PlannedPick;
pub use crate::profile::LaneProfiles;
pub use crate::read_modes::{
    Loaded as LoadedLanes, load_with_tree, location, read_only_repo, read_pick_state,
};
pub use crate::remote_claims::{
    ClaimClass, ClaimNotes, ClaimResult, DONE_TEXT, ExecutorWaiter, HaltedRelease, KeptState,
    LaneClaim, ProgressWrite, RemoteAuthority, TaskClaim, TreeOf, WorkAheadClaim, halted_unheld,
    hold_halted, lane_holding, lane_holding_ahead, leaves_now, publish_result, record_results,
    release as release_claim, release_halted, release_held, release_work_ahead, task_key,
    write_progress,
};

#[cfg(test)]
mod tests {
    /// Names every re-export, so removing one breaks the build of this test.
    #[test]
    fn names_every_reexport() {
        #[allow(unused_imports)]
        use crate::hosted_support::{
            CapUsage, Changed, ClaimClass, ClaimNotes, ClaimResult, Conditions, DEFAULT_TICK,
            DONE_TEXT, EngineScope, ExecutorWaiter, FanSeam, FanSeamSlot, FanSystemClock,
            GraphFacts, HOSTED_PLACE, HaltedRelease, HostedHalted, HostedWait, Installed,
            KeptState, LANES_FILE, LANES_FOLDER, LaneClaim, LaneProfiles, LoadedLanes, Observed,
            PartsFactory, PlannedPick, ProgressWrite, RemoteAuthority, RepositoryGit, SeamConfig,
            SeamParts, TaskClaim, TreeOf, WorkAheadClaim, branch_tip, caps_line, fans_of, file_at,
            fix_holds, give_back_guard, halted_unheld, hold_halted, hosted_rows_of_status,
            install_without_token, install_write_filter, installed_fan_seam, job_work,
            lane_holding, lane_holding_ahead, leaves_now, live_facts, live_facts_on_disk,
            load_with_tree, location, observe_hosted_progress, pick_options_with,
            pipelining_setting, publish_result, read_only_repo, read_pick_state, record_results,
            release_claim, release_halted, release_held, release_work_ahead, remote_authority,
            snapshot_guard_of, task_key, write_progress,
        };
    }
}
