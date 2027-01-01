//! The built-in landing checks, pure over parsed trees, and the data a landing check works with.
//! This file holds check 1, `schema`, over the paths and blobs of one tree: every file is in
//! `definitions/` (or is `.gitattributes` or a hosted workflow `.github/workflows/bongos-*.yml`),
//! in a known file or folder, and the definitions parse;
//! [`landing_declaration_problems`] adds the project's `[[landing.checks]]` entries.

mod amendment;
mod amendment_split;
mod approval;
mod declared;
mod groups;
mod live;
mod no_cycle;
mod no_state;
mod outcome;
mod references;
mod secrets;
mod size_and_kind;
mod started;

pub use amendment::{AmendmentInput, OUT_OF_BOUNDS, amendment_bounds, bound_amendment, split_goal};
pub use approval::{
    APPROVAL_TABLE, ApprovalBasis, ApprovalOpinion, ApprovalPolicy, ApprovalVerdict, AutomaticRule,
    Judgment, PersonApproval, PersonRule, WeakerRule, approval_policy_problems, judge, own_subtree,
    person_line, rollback_opinion,
};
pub use declared::{
    APPROVAL_CHECK, CANNOT_DISABLE, DECLARATIONS_VALID_CHECK, GROUP_BRANCHES_CHECK,
    HOSTED_PROTECTED_CHECK, NO_CYCLE_CHECK, NO_STATE_CHECK, PROTECTED_CHANGES_CHECK,
    REFERENCES_CHECK, RELEASE_PIN_CHECK, SECRETS_CHECK, SIZE_AND_KIND_CHECK,
    STARTED_UNCHANGED_CHECK, landing_declaration_problems,
};
pub use groups::{
    GROUP_BRANCHES_PHASE, GroupsInput, group_branches, group_finish_has_started,
    group_started_child,
};
pub use live::{HoldReason, LiveFacts, LiveSource, MoveHold, state_is_started};
pub use no_cycle::dep_graph;
pub use no_cycle::{no_cycle, no_cycle_refusals};
pub use no_state::{no_state, no_state_refusals};
pub use outcome::{AmendOutcome, CheckOutcome, CheckPhase, Stamp};
pub use references::{Reference, references, references_in, references_refusals};
pub use secrets::{compile_secret_patterns, secrets, secrets_refusals};
pub use size_and_kind::{
    BINARY_SNIFF_BYTES, FileFacts, IMAGE_EXTENSIONS, SizeLimits, size_and_kind,
    size_and_kind_refusals,
};
pub use started::{
    MOVE_MARKER, StagedTodoMove, StartedInput, started_unchanged, strip_move_meta, strip_move_text,
};

#[cfg(test)]
mod amendment_tests;
#[cfg(test)]
mod approval_tests;
#[cfg(test)]
mod declared_tests;
#[cfg(test)]
mod groups_tests;
#[cfg(test)]
mod pure_checks_tests;
#[cfg(test)]
mod started_tests;

use crate::definitions::{DefinitionTree, Problem, RelPath};
use crate::layout::{
    DEFINITIONS_DIR, GITATTRIBUTES_FILE, HOSTED_WORKFLOW_PREFIX, HOSTED_WORKFLOW_SUFFIX, PLAN_FILE,
    PROJECT_FILE, TASK_FILE, is_hosted_workflow_file, is_known_folder,
};

/// The name of the schema check, as results and trailers show it.
pub const SCHEMA_CHECK: &str = "schema";

/// The problems of the layout of a tree whose files are `paths` (relative to the repository
/// root). `extra` lists more paths under `definitions/` that are allowed, such as the files an
/// amending check writes; an entry ending in `/` allows a whole folder (a registered definition
/// folder).
pub fn layout_problems<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    extra: &[String],
) -> Vec<Problem> {
    let prefix = format!("{DEFINITIONS_DIR}/");
    let mut problems = Vec::new();
    for path in paths {
        if path == GITATTRIBUTES_FILE || is_hosted_workflow_file(path) {
            continue;
        }
        let Some(relative) = path.strip_prefix(&prefix) else {
            problems.push(Problem {
                path: path.to_string(),
                reason: format!(
                    "only {DEFINITIONS_DIR}/, {GITATTRIBUTES_FILE} and \
                     {HOSTED_WORKFLOW_PREFIX}*{HOSTED_WORKFLOW_SUFFIX} may be committed"
                ),
            });
            continue;
        };
        let known = match relative.split_once('/') {
            None => {
                [PROJECT_FILE, TASK_FILE, PLAN_FILE].contains(&relative)
                    || extra.iter().any(|allowed| allowed == relative)
            }
            Some((folder, _)) => {
                is_known_folder(folder)
                    || extra.iter().any(|allowed| {
                        allowed == relative || allowed.strip_suffix('/') == Some(folder)
                    })
            }
        };
        if !known {
            problems.push(Problem {
                path: relative.to_string(),
                reason: "not a known file or folder of definitions/".to_string(),
            });
        }
    }
    problems
}

/// Every problem the schema check finds in a tree: its layout, then its definitions, each of
/// `files` being a blob under `definitions/` with its path relative to it.
pub fn schema_problems<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    files: impl IntoIterator<Item = (RelPath, Vec<u8>)>,
    extra: &[String],
) -> Vec<Problem> {
    let mut problems = layout_problems(paths, extra);
    if let Err(parse) = DefinitionTree::parse_files(files) {
        problems.extend(parse);
    }
    problems
}
