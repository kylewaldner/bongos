//! The file model of bongos projects and tasks: the types in `task.toml`, `project.toml`,
//! `artifacts.toml` and `<name>.link.toml`, their parsing and serialization, slugs, the on-disk
//! layout, and atomic file writes; loading the tree, the derived state, and the rules and commands
//! that change it. It has no UI dependency and never touches the real home directory: every path
//! function takes the root it works under.

pub mod activity;
pub mod artifacts;
pub mod author;
pub mod commands;
pub mod deps;
pub mod derive;
mod error;
pub mod files;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
pub mod graph;
pub mod groups;
pub mod io;
pub mod journal;
pub mod layout;
pub mod mentions;
pub mod notes;
pub mod rollup;
pub mod rules;
#[cfg(feature = "gpui")]
mod selected_task;
pub mod slug;
pub mod store;
mod types;
pub mod work_ahead;
pub mod worktree_path;

pub use artifacts::{
    ProjectSessionContext, SessionContext, SharedArtifact, project_session_context,
    session_context, session_context_in_tree, session_context_of, shared_artifacts,
};
#[cfg(feature = "gpui")]
pub use author::AgentDrivenWindows;
pub use author::{AgentInput, AgentInputGuard, Author, AuthorKind, PersonAtKeyboard};
pub use error::{Error, ErrorKind, Result};
pub use io::{
    SchemaFile, parse_artifacts, parse_history, parse_link, parse_project, parse_task,
    read_artifacts, read_history, read_link, read_project, read_task, serialize_artifacts,
    serialize_history, serialize_link, serialize_project, serialize_task,
};
pub use rules::{DocsHomeKind, effective_docs_home};
#[cfg(feature = "gpui")]
pub use selected_task::SelectedTask;
pub use types::*;

#[cfg(test)]
mod activity_tests;

#[cfg(test)]
mod artifacts_tests;

#[cfg(test)]
mod author_context_tests;

#[cfg(test)]
mod author_tests;

#[cfg(test)]
mod commands_tests;

#[cfg(test)]
mod cross_edge_commands_tests;

#[cfg(test)]
mod cross_edge_tests;

#[cfg(test)]
mod deps_tests;

#[cfg(test)]
mod derive_depends_tests;

#[cfg(test)]
mod derive_tests;

#[cfg(test)]
mod done_hold_tests;

#[cfg(test)]
mod graph_tests;

#[cfg(test)]
mod groups_tests;

#[cfg(test)]
mod mentions_tests;

#[cfg(test)]
mod notes_tests;

#[cfg(test)]
mod rollup_tests;

#[cfg(test)]
mod rules_tests;

#[cfg(test)]
mod store_tests;

#[cfg(test)]
mod structure_tests;

#[cfg(test)]
mod tests;

#[cfg(test)]
mod work_ahead_tests;

#[cfg(test)]
mod worktree_path_tests;
