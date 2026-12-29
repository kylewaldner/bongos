//! The definition model of a project repository: how a `task.toml` divides into the part that
//! travels in the repository (the definition) and the part that stays on one machine (the
//! state), and the layout of the repository and of the project folder around it. Pure data and
//! functions; no UI. Only the loader of definitions reads files.

pub mod authority;
mod change_record;
pub mod checks;
pub mod convert;
mod declared;
mod definitions;
pub mod diagnostic;
pub mod documents;
pub mod hosted_approvals;
pub mod layout;
pub mod moves;
pub mod records;
pub mod release;
mod remote;
pub mod removal;
mod split;
mod summary;
mod token_grants;

pub use bongos_work_model::{Author, AuthorKind, PersonAtKeyboard};
pub use change_record::{
    ChangeMeta, CompatibilityMark, LandingFacts, TRAILER_PREFIX, author_kind_word, commit_message,
    parse_trailers, strip_trailers,
};
pub use declared::{
    CODE_REPOSITORY_TABLE, DeclaredRepository, GATE_LAYERS, GATES_TABLE, GateRule, MERGE_METHODS,
    RepositoryToken, TOKEN_GRANTS_TABLE, TokenGrant, declaration_problems, declaration_warnings,
    declared_repositories, gate_rules, token_grants,
};
pub use definitions::{
    DefinitionNode, DefinitionOp, DefinitionTree, Problem, RelPath, StateLookup, task_parses,
    work_tree_from,
};
pub use diagnostic::{Diagnostic, MachineDependence, Severity, Span};
pub use remote::repo_ref_of_url;
pub use split::{
    RESERVED_STATE_KEYS, TaskDefinition, TaskStateRecord, TodoDefinition, TodoStateRecord, join,
    reserved_keys_in, split,
};
pub use summary::{ChangeSummary, EdgeChange, EdgeKind, FileChange, Finding, summarize};
pub use token_grants::{Choice, Held, Refusal, StaleGrant, TokenFacts, choose, held};

#[cfg(test)]
mod authority_tests;
#[cfg(test)]
mod change_record_tests;
#[cfg(test)]
mod checks_tests;
#[cfg(test)]
mod convert_tests;
#[cfg(test)]
mod declared_tests;
#[cfg(test)]
mod definitions_tests;
#[cfg(test)]
mod diagnostic_tests;
#[cfg(test)]
mod documents_tests;
#[cfg(test)]
mod hosted_approvals_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod moves_tests;
#[cfg(test)]
mod records_tests;
#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod split_tests;
#[cfg(test)]
mod summary_tests;
#[cfg(test)]
mod test_trees;
#[cfg(test)]
mod token_grants_tests;
