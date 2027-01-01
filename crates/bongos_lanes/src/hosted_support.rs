//! What the hosted code (`github_host`, `github_branch` and the hosted test support) reads of the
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
pub use crate::lanes_rows::{CapUsage, HOSTED_PLACE, HostedHalted, caps_line, hosted_rows_of_status};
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
    use super::*;

    /// Names every re-export, so removing one breaks the build of this test.
    #[test]
    fn names_every_reexport() {
        macro_rules! name {
            ($($item:path),* $(,)?) => {
                $(let _ = &$item;)*
            };
        }
        macro_rules! name_type {
            ($($ty:ty),* $(,)?) => {
                $(let _ = std::marker::PhantomData::<$ty>;)*
            };
        }
        name!(
            file_at,
            LANES_FILE,
            LANES_FOLDER,
            give_back_guard,
            snapshot_guard_of,
            pick_options_with,
            pipelining_setting,
            DEFAULT_TICK,
            fans_of,
            installed_fan_seam,
            fix_holds,
            live_facts,
            live_facts_on_disk,
            remote_authority,
            branch_tip,
            observe_hosted_progress,
            install_write_filter,
            install_without_token,
            job_work,
            HOSTED_PLACE,
            caps_line,
            hosted_rows_of_status,
            load_with_tree,
            location,
            read_only_repo,
            read_pick_state,
            DONE_TEXT,
            halted_unheld,
            hold_halted,
            lane_holding,
            lane_holding_ahead,
            leaves_now,
            publish_result,
            record_results,
            release_claim,
            release_halted,
            release_held,
            release_work_ahead,
            task_key,
            write_progress,
        );
        name_type!(
            HostedWait,
            EngineScope,
            Conditions,
            FanSeam,
            FanSeamSlot,
            Installed,
            PartsFactory,
            RepositoryGit,
            SeamConfig,
            SeamParts,
            FanSystemClock,
            Changed,
            GraphFacts<'static>,
            Observed,
            CapUsage,
            HostedHalted,
            PlannedPick,
            LaneProfiles,
            LoadedLanes,
            ClaimClass,
            ClaimNotes,
            ClaimResult,
            ExecutorWaiter,
            HaltedRelease,
            KeptState,
            LaneClaim,
            ProgressWrite,
            RemoteAuthority,
            TaskClaim,
            TreeOf,
            WorkAheadClaim,
        );
    }
}
