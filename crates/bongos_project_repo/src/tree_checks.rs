//! Checks over the files of `definitions/` alone: each is a name and a pure function over the
//! paths and files of one tree, held by a [`DefinitionRuleSet`] so they run with no app, no git
//! and no master. This crate contributes the built-ins that judge the new tree by itself; the
//! ones that compare with master, read live state or look at the author are not here.

use std::sync::Arc;

use bongos_project_repo_model::checks::{
    CheckOutcome, DECLARATIONS_VALID_CHECK, NO_CYCLE_CHECK, NO_STATE_CHECK, REFERENCES_CHECK,
    RELEASE_PIN_CHECK, SECRETS_CHECK, SIZE_AND_KIND_CHECK, SizeLimits, no_cycle,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_project_repo_model::{DefinitionTree, FileChange, Problem, RelPath, summarize};

use crate::builtin_checks::{
    declarations_outcome, no_state_outcome, references_outcome, release_pin_outcome,
    secrets_outcome, size_and_kind_outcome,
};
use crate::definition_rules::DefinitionRuleSet;
use crate::{CheckSettings, DEFAULT_SECRET_PATTERNS};

/// The files of one tree, as check 1 reads them.
#[derive(Clone, Copy)]
pub struct TreeFiles<'a> {
    /// Every path of the tree, from the repository root.
    pub paths: &'a [String],
    /// `project.toml` and the `task.toml` files, relative to `definitions/`.
    pub files: &'a [(RelPath, Vec<u8>)],
    /// The files of the registered folders, relative to `definitions/`.
    pub folder_files: &'a [(String, Vec<u8>)],
}

impl<'a> TreeFiles<'a> {
    fn paths(&self) -> impl Iterator<Item = &'a str> {
        self.paths.iter().map(String::as_str)
    }

    /// Every file under `definitions/` with its bytes, by path from the repository root.
    fn all_files(&self) -> Vec<(String, &'a [u8])> {
        let rooted = |path: &str| format!("{DEFINITIONS_DIR}/{path}");
        self.files
            .iter()
            .map(|(path, bytes)| (rooted(path.as_str()), bytes.as_slice()))
            .chain(
                self.folder_files
                    .iter()
                    .map(|(path, bytes)| (rooted(path), bytes.as_slice())),
            )
            .collect()
    }

    /// The parsed definitions; `None` when they do not parse (check 1 says why).
    fn definitions(&self) -> Option<DefinitionTree> {
        DefinitionTree::parse_files(self.files.iter().cloned()).ok()
    }
}

/// One problem a tree check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeProblem {
    /// The name of the check that found it.
    pub rule: String,
    pub problem: Problem,
    /// Whether it depends on this machine (a workflow only a user's folder holds), so it says
    /// nothing against the definitions.
    pub machine_dependent: bool,
}

/// What a tree check is: its function over the files of a tree, with the rule set it runs in.
pub type TreeCheckFn =
    Arc<dyn Fn(&TreeFiles, &DefinitionRuleSet) -> Vec<TreeProblem> + Send + Sync>;

/// A named check over the files of one tree.
#[derive(Clone)]
pub struct TreeCheck {
    pub name: String,
    pub run: TreeCheckFn,
}

/// The problems of `outcome`, one per line of a refusal, each `rule`'s. A line is machine
/// dependent when `machine_dependent` says so.
fn problems_of(
    rule: &str,
    outcome: &CheckOutcome,
    machine_dependent: &dyn Fn(&str) -> bool,
) -> Vec<TreeProblem> {
    let problem = |line: &str, machine_dependent: bool| {
        let line = line
            .strip_prefix(&format!("{DEFINITIONS_DIR}/"))
            .unwrap_or(line);
        let (path, reason) = line.split_once(": ").unwrap_or(("", line));
        TreeProblem {
            rule: rule.to_string(),
            problem: Problem {
                path: path.to_string(),
                reason: reason.to_string(),
            },
            machine_dependent,
        }
    };
    match outcome {
        CheckOutcome::Pass => Vec::new(),
        CheckOutcome::Fail { message, .. } => message
            .lines()
            .map(|line| problem(line, machine_dependent(line)))
            .collect(),
        CheckOutcome::NoVerdict { reason, .. } => vec![problem(reason, false)],
    }
}

fn never(_: &str) -> bool {
    false
}

/// The change summary of a tree against no master: every file added.
fn all_added(tree: &DefinitionTree, files: &TreeFiles) -> bongos_project_repo_model::ChangeSummary {
    let prefix = format!("{DEFINITIONS_DIR}/");
    let added = files
        .paths()
        .map(|path| {
            (
                path.strip_prefix(&prefix).unwrap_or(path).to_string(),
                FileChange::Added,
            )
        })
        .collect();
    summarize(&DefinitionTree::default(), tree).with_files(added)
}

/// Adds the built-in checks that judge the new tree alone to `set`, with the limits and patterns
/// of `settings` (`project_repository.text_file_limit_bytes`, `image_limit_bytes` and
/// `secret_patterns`). `started-unchanged`, `group-branches`, `protected-changes`,
/// `hosted-protected` and `approval` compare with master, live state or the author, and are not
/// added.
pub fn contribute_builtins(set: &mut DefinitionRuleSet, settings: &CheckSettings) {
    let defaults = SizeLimits::default();
    let limits = SizeLimits {
        text_file_limit_bytes: settings.u64_at(
            "project_repository.text_file_limit_bytes",
            defaults.text_file_limit_bytes,
        ),
        image_limit_bytes: settings.u64_at(
            "project_repository.image_limit_bytes",
            defaults.image_limit_bytes,
        ),
    };
    let patterns: Vec<String> = settings
        .value_at("project_repository.secret_patterns")
        .and_then(|value| value.as_array())
        .map(|list| {
            list.iter()
                .filter_map(|pattern| pattern.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_else(|| DEFAULT_SECRET_PATTERNS.map(str::to_string).to_vec());

    set.add_tree_check(NO_STATE_CHECK, |files, _| {
        let outcome = no_state_outcome(files.paths(), files.files);
        problems_of(NO_STATE_CHECK, &outcome, &never)
    });
    set.add_tree_check(NO_CYCLE_CHECK, |files, _| {
        let Some(tree) = files.definitions() else {
            return Vec::new();
        };
        let outcome = no_cycle(&tree, &all_added(&tree, files));
        problems_of(NO_CYCLE_CHECK, &outcome, &never)
    });
    set.add_tree_check(REFERENCES_CHECK, |files, rules| {
        let Some(tree) = files.definitions() else {
            return Vec::new();
        };
        let paths: Vec<&str> = files.paths().collect();
        let (outcome, unresolved) = references_outcome(&tree, None, &paths, rules);
        let machine_dependent = |line: &str| {
            unresolved
                .iter()
                .any(|name| line.ends_with(&format!("names workflow {name}, which does not exist")))
        };
        problems_of(REFERENCES_CHECK, &outcome, &machine_dependent)
    });
    set.add_tree_check(SIZE_AND_KIND_CHECK, move |files, _| {
        let all = files.all_files();
        let outcome = size_and_kind_outcome(
            all.iter().map(|(path, bytes)| (path.as_str(), *bytes)),
            limits,
        );
        problems_of(SIZE_AND_KIND_CHECK, &outcome, &never)
    });
    set.add_tree_check(SECRETS_CHECK, move |files, _| {
        let all = files.all_files();
        let outcome = secrets_outcome(
            all.iter().map(|(path, bytes)| (path.as_str(), *bytes)),
            &patterns,
        );
        problems_of(SECRETS_CHECK, &outcome, &never)
    });
    set.add_tree_check(RELEASE_PIN_CHECK, |files, _| {
        let text = files
            .files
            .iter()
            .find(|(path, _)| path.as_str() == PROJECT_FILE)
            .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned());
        let outcome = release_pin_outcome(text.as_deref());
        problems_of(RELEASE_PIN_CHECK, &outcome, &never)
    });
    set.add_tree_check(DECLARATIONS_VALID_CHECK, |files, _| {
        let Some(tree) = files.definitions() else {
            return Vec::new();
        };
        let outcome = declarations_outcome(&tree);
        problems_of(DECLARATIONS_VALID_CHECK, &outcome, &never)
    });
}
