//! The UI-free half of the work app: the `work` settings, the project opening seam, the worktree
//! root resolvers, the task start hooks and the wait arrival lookups. Nothing here depends on a
//! UI crate.

pub mod opening;
pub mod root_resolvers;
pub mod settings;
pub mod start_hooks;
pub mod wait_arrival;
