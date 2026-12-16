//! The seam between the engine half of this crate (the store and what it needs, which name no UI
//! crate) and the views. The engine modules are `changes_engine`, `code_root`,
//! `move_commands_engine`, `oneoffs_engine`, `opening`, `overview`, `project_repos`,
//! `projects_engine`, `rebase_engine`, `ref_watch`, `registry_engine`, `repositories_engine`,
//! `root_engine`, `root_resolvers`, `seams`, `settings`, `start_hooks`, `store`,
//! `worktrees_engine` and this one; `engine_seam_tests` checks that none of them names a UI crate
//! or a view module. `gpui` is not a UI crate here: the engine keeps its state in entities and
//! globals and runs on gpui's executors. The old modules (`changes`, `move_commands`, `oneoffs`,
//! `projects`, `rebase`, `registry`, `repositories`, `worktrees`, `focus` and the crate root)
//! re-export what moved, so every existing path still resolves.
//!
//! Engine code reaches the views only through hooks the views install (`init` and `init_palette`
//! run `install_view_hooks`); with none installed, each does nothing:
//!
//! - Opening a project repository registers the built-in row chips (pending marks, what is
//!   missing on this machine, master warnings) through `registry_engine::register_builtin_chips`.
//!   Row chips stay in `registry` because `RowChipsSource::badges` returns `ui::Badge`. The crate
//!   root's `register_project_repo` and `register_project_repo_following` install the hook first,
//!   so a repository registered without `init` still gets its chips.
//! - `WorkStore::refresh_changed_files` asks the git store of an open window, through the hook
//!   `changes` installs, before it runs git.
//!
//! No engine module names a view module any more. What stays in the crate root is `init`, which
//! also wires up the views (`focus::init`, `master_files::init`, `authority_commands::init`,
//! `rebase::observe_focus`), and the view re-exports.

/// The key value store namespace of the Work view's UI state (D20).
pub const KVP_NAMESPACE: &str = "bongos_work";
