//! The UI-free half of the work app: the `work` settings, [`WorkStore`] and what it needs (the
//! seams, the ref watches, the repository overview, the project repositories, the worktree,
//! move, one-off and project engines), the project opening seam, the worktree root resolvers, the
//! task start hooks and the wait arrival lookups. Nothing here depends on a UI crate.

pub mod changes_engine;
pub mod engine;
pub mod move_commands_engine;
pub mod oneoffs_engine;
pub mod opening;
pub mod overview;
pub mod project_repos;
pub mod projects_engine;
pub mod rebase_engine;
pub mod ref_watch;
pub mod registry_engine;
pub mod repositories_engine;
pub mod root_engine;
pub mod root_resolvers;
pub mod seams;
pub mod settings;
pub mod start_hooks;
pub mod store;
pub mod wait_arrival;
pub mod worktrees_engine;

pub use engine::KVP_NAMESPACE;
pub use root_engine::{GlobalWorkStore, WorkDirs, central_worktrees_dir};
pub use seams::{ProjectSource, WriteOutcome};
pub use settings::WorkSettings;
pub use store::{Stats, WorkStore, WorkStoreEvent, WriteError};
