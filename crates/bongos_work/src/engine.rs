//! The seam between the engine half of this crate (the store and what it needs, which name no UI
//! crate) and the views. The engine modules are `changes_engine`, `rebase_engine`,
//! `registry_engine`, `repositories_engine`, `overview` and this one; `engine_seam_tests` checks
//! that none of them names a UI crate or a view module. The old modules (`changes`, `rebase`,
//! `registry`, `repositories`, `focus`) re-export what moved, so every existing path still
//! resolves.
//!
//! Engine code still reaches into a view module (a module that names `workspace` or `ui`) here:
//!
//! - `store`, `overview`, `ref_watch`, `changes_engine` and `rebase_engine` name `worktrees`
//!   (`Layout`, `expand_home`, `resolve_sha`, `common_git_dir`, `configured`, `normalize`, ...).
//! - `project_repos` names `move_commands::{on_own_thread, resume_moves}`.
//! - `project_repos` names `registry::RowChipsRegistry::changed` and the chip registrations
//!   `registry::register_{pending,missing,master}_chips`; the chip sources name `project_repos`
//!   back. Row chips stay in `registry` because `RowChipsSource::badges` returns `ui::Badge`.
//! - `WorkStore::refresh_changed_files` is defined in `changes`: it asks the git store of an open
//!   window first, then calls the engine's `WorkStore::count_changed_files`.
//! - The crate root holds `WorkDirs`, `WorkStore::global` and `init` beside the view re-exports.

/// The key value store namespace of the Work view's UI state (D20).
pub const KVP_NAMESPACE: &str = "bongos_work";
