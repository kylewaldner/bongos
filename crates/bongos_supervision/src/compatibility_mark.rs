//! The landing check `compatibility-mark`: a change marked safe to run beside the old version
//! may not touch a path that is never safe (lane, queue and pool files, the dispatcher's
//! workflow, the paths the project declares shared). Such a change fails; nothing else does, so
//! an unmarked change, or one marked as needing every lane stopped, passes.

use std::collections::BTreeSet;
use std::path::Path;

use bongos_project_repo::{CheckInput, CheckOutcome, CheckPhase, LandingCheck};
use bongos_project_repo_model::checks::Stamp;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, WORKFLOW_FILE, WORKFLOWS_DIR};
use bongos_project_repo_model::{ChangeSummary, CompatibilityMark};
use bongos_supervision_model::FileSet;
use bongos_supervision_model::compat::{self, Declaration, Mark, classify};
use futures::FutureExt as _;
use futures::future::BoxFuture;

use crate::heal::heal_approval::{Switch, read_files};

/// The name of the landing check.
pub const COMPATIBILITY_MARK_CHECK: &str = "compatibility-mark";

/// The `compatibility-mark` check, judging while supervision is on.
#[derive(Clone)]
pub struct CompatibilityMarkCheck {
    switch: Switch,
}

impl CompatibilityMarkCheck {
    pub fn new(switch: Switch) -> Self {
        Self { switch }
    }
}

/// The workflow definitions (`workflows/<dir>/workflow.toml`) under the checkout `root`.
fn definition_paths(root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.join(DEFINITIONS_DIR).join(WORKFLOWS_DIR)) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .map(|dir| format!("{WORKFLOWS_DIR}/{dir}/{WORKFLOW_FILE}"))
        .collect()
}

/// The changed files, the compatibility declaration and every workflow definition of the
/// checkout `root`.
fn tree(root: &Path, changed: &[String]) -> FileSet {
    let definitions = definition_paths(root);
    let paths: BTreeSet<&str> = changed
        .iter()
        .chain(&definitions)
        .map(String::as_str)
        .chain([compat::DECLARATION_FILE])
        .collect();
    read_files(root, paths)
}

/// The project's compatibility declaration in `tree`; none (only the built-in classes) when it
/// is missing or does not parse.
fn declaration(tree: &FileSet) -> Declaration {
    tree.get(compat::DECLARATION_FILE)
        .and_then(|text| Declaration::parse(text).ok())
        .unwrap_or_default()
}

/// What is said of a change that touches the never-safe `never_safe` (`<path> (<class>)`) and is
/// marked safe.
pub fn never_safe_message(never_safe: &str) -> String {
    format!(
        "this change touches {never_safe}; it cannot be marked safe to run beside the \
         old version. Remove the mark; it will need every lane stopped"
    )
}

/// What the check says of the change of `files` from `master` to `change` with `mark`. The
/// declarations of both trees are used, so a change cannot unshare a path and mark itself safe.
pub fn compatibility_mark_outcome(
    files: &[String],
    master: &FileSet,
    change: &FileSet,
    mark: Option<&CompatibilityMark>,
) -> CheckOutcome {
    if !mark.is_some_and(|mark| mark.safe) {
        return CheckOutcome::Pass;
    }
    for declared in [declaration(master), declaration(change)] {
        let kind = classify(files, master, change, &declared, Mark::Safe);
        if let Some(never_safe) = kind.never_safe {
            return CheckOutcome::fail(never_safe_message(&never_safe));
        }
    }
    CheckOutcome::Pass
}

impl LandingCheck for CompatibilityMarkCheck {
    fn name(&self) -> &str {
        COMPATIBILITY_MARK_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn applies(&self, _summary: &ChangeSummary) -> bool {
        self.switch.on()
    }

    fn stamp(&self, input: &CheckInput) -> Stamp {
        let mark = match &input.meta.compatibility {
            Some(mark) if mark.safe => "safe",
            Some(_) => "stop",
            None => "none",
        };
        Stamp(format!(
            "{}:{}:{mark}:{}",
            input.master.0,
            input.tree.0,
            self.switch.on()
        ))
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let outcome = self.judge(
            input.master_root,
            input.root,
            input.summary,
            input.meta.compatibility.as_ref(),
        );
        async move { outcome }.boxed()
    }
}

impl CompatibilityMarkCheck {
    /// What the check says of the change `summary` from the checkout `master_root` to the
    /// checkout `root` (each with `definitions/` under it) carrying `mark`: a pass while
    /// supervision is off.
    pub fn judge(
        &self,
        master_root: &Path,
        root: &Path,
        summary: &ChangeSummary,
        mark: Option<&CompatibilityMark>,
    ) -> CheckOutcome {
        if !self.switch.on() {
            return CheckOutcome::Pass;
        }
        let files: Vec<String> = summary.files.iter().map(|(path, _)| path.clone()).collect();
        let master = tree(master_root, &files);
        let change = tree(root, &files);
        compatibility_mark_outcome(&files, &master, &change, mark)
    }
}
