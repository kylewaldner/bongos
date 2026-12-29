//! Checks over the files of `definitions/` alone: each is a name and a pure function over the
//! paths and files of one tree, held by a [`DefinitionRuleSet`] so they run with no app, no git
//! and no master. This crate contributes the built-ins that judge the new tree by itself; the
//! ones that compare with master, read live state or look at the author are not here.

use std::path::Path;
use std::sync::{Arc, OnceLock};

use bongos_project_repo_model::checks::{
    CheckOutcome, DECLARATIONS_VALID_CHECK, NO_CYCLE_CHECK, NO_STATE_CHECK, REFERENCES_CHECK,
    RELEASE_PIN_CHECK, SECRETS_CHECK, SIZE_AND_KIND_CHECK, SizeLimits, no_cycle_refusals,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE, TASK_FILE};
use bongos_project_repo_model::{
    DefinitionTree, Diagnostic, FileChange, Problem, RelPath, summarize,
};

use crate::builtin_checks::{
    declarations_lines, no_state_lines, references_findings, release_pin_lines, secrets_lines,
    size_and_kind_lines,
};
use crate::definition_rules::DefinitionRuleSet;
use crate::{Contributor, DEFAULT_SECRET_PATTERNS, RuleContext};

/// The files of one tree, as check 1 reads them.
#[derive(Clone, Copy)]
pub struct TreeFiles<'a> {
    /// Every path of the tree, from the repository root.
    pub paths: &'a [String],
    /// `project.toml` and the `task.toml` files, relative to `definitions/`.
    pub files: &'a [(RelPath, Vec<u8>)],
    /// The files of the registered folders, relative to `definitions/`.
    pub folder_files: &'a [(String, Vec<u8>)],
    /// The definitions parsed once, for every check that asks.
    pub parsed: &'a OnceLock<Result<DefinitionTree, Vec<Problem>>>,
}

impl<'a> TreeFiles<'a> {
    fn paths(&self) -> impl Iterator<Item = &'a str> {
        self.paths.iter().map(String::as_str)
    }

    /// The bytes of the file `path`, relative to `definitions/`, among the definition files and
    /// the files of the registered folders.
    pub fn file(&self, path: &str) -> Option<&'a [u8]> {
        let files = self
            .files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes));
        let folder = self
            .folder_files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes));
        files
            .chain(folder)
            .find(|(candidate, _)| *candidate == path)
            .map(|(_, bytes)| bytes.as_slice())
    }

    /// The text of the file `path` (relative to `definitions/`); `None` when it is missing or
    /// not UTF-8.
    pub fn text(&self, path: &str) -> Option<String> {
        String::from_utf8(self.file(path)?.to_vec()).ok()
    }

    /// Every file with its path relative to `definitions/`, definition files first.
    pub fn all_relative(&self) -> impl Iterator<Item = (&'a str, &'a [u8])> {
        let files = self
            .files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()));
        let folder = self
            .folder_files
            .iter()
            .map(|(path, bytes)| (path.as_str(), bytes.as_slice()));
        files.chain(folder)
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
    pub fn definitions(&self) -> Option<DefinitionTree> {
        self.parse().ok()
    }

    /// The definitions parsed, or why they do not; parsed once however many checks ask.
    pub fn parse(&self) -> Result<DefinitionTree, Vec<Problem>> {
        self.parsed
            .get_or_init(|| DefinitionTree::parse_files(self.files.iter().cloned()))
            .clone()
    }
}

/// The files of a `definitions/` folder on disk, owned, so a landing check can judge them with
/// the function a tree check runs over [`TreeFiles`]. Every file is read; `project.toml` and the
/// `task.toml` files are the definition files and the rest are folder files. `.git` is skipped.
#[derive(Clone, Debug, Default)]
pub struct OwnedTreeFiles {
    paths: Vec<String>,
    files: Vec<(RelPath, Vec<u8>)>,
    folder_files: Vec<(String, Vec<u8>)>,
    parsed: OnceLock<Result<DefinitionTree, Vec<Problem>>>,
}

impl OwnedTreeFiles {
    /// Reads every file under `definitions`; a folder that is missing holds no files.
    pub fn read(definitions: &Path) -> Self {
        let mut tree = Self::default();
        tree.read_folder(definitions, "");
        tree
    }

    fn read_folder(&mut self, dir: &Path, relative: &str) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name == ".git" {
                continue;
            }
            let path = if relative.is_empty() {
                name.clone()
            } else {
                format!("{relative}/{name}")
            };
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                self.read_folder(&entry.path(), &path);
                continue;
            }
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            self.add(path, bytes);
        }
    }

    /// Adds the file `path`, relative to `definitions/`.
    fn add(&mut self, path: String, bytes: Vec<u8>) {
        let name = path.rsplit('/').next().unwrap_or(&path);
        self.parsed = OnceLock::new();
        self.paths.push(format!("{DEFINITIONS_DIR}/{path}"));
        match RelPath::new(path.clone()) {
            Some(rel) if name == TASK_FILE || name == PROJECT_FILE => {
                self.files.push((rel, bytes));
            }
            _ => self.folder_files.push((path, bytes)),
        }
    }

    /// Every file `source` lists (rooted at `definitions/`), read through it; `.git` is skipped
    /// and a file that cannot be read is left out, as in [`Self::read`].
    pub fn from_source(source: &dyn bongos_workflow_model::DefinitionSource) -> Self {
        let mut paths = source.list("").unwrap_or_default();
        paths.sort_by(|a, b| a.split('/').cmp(b.split('/')));
        let mut tree = Self::default();
        for path in paths {
            if path == ".git" || path.starts_with(".git/") {
                continue;
            }
            if let Ok(bytes) = source.read(&path) {
                tree.add(path, bytes);
            }
        }
        tree
    }

    /// The files `files` (paths relative to `definitions/`, with their bytes).
    pub fn from_files(files: impl IntoIterator<Item = (String, Vec<u8>)>) -> Self {
        let mut tree = Self::default();
        for (path, bytes) in files {
            tree.add(path, bytes);
        }
        tree
    }

    /// The files as a tree check reads them.
    pub fn view(&self) -> TreeFiles<'_> {
        TreeFiles {
            paths: &self.paths,
            files: &self.files,
            folder_files: &self.folder_files,
            parsed: &self.parsed,
        }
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

impl TreeProblem {
    /// The finding this problem is. A machine dependent problem names no workflow, so its
    /// dependence is on the empty name.
    pub fn to_diagnostic(&self) -> Diagnostic {
        let mut diagnostic = Diagnostic::from_problem(&self.problem);
        diagnostic.rule = self.rule.clone();
        if self.machine_dependent {
            diagnostic = diagnostic.machine_dependent_on(String::new());
        }
        diagnostic
    }

    /// The problem `diagnostic` is; the inverse of [`Self::to_diagnostic`].
    pub fn from_diagnostic(diagnostic: &Diagnostic) -> Self {
        Self {
            rule: diagnostic.rule.clone(),
            problem: diagnostic.to_problem(),
            machine_dependent: diagnostic.machine.is_some(),
        }
    }
}

/// What a tree check is: its function over the files of a tree, with the rule set it runs in.
/// It leaves each finding's `rule` empty; the set stamps the check's name.
pub type TreeCheckFn = Arc<dyn Fn(&TreeFiles, &DefinitionRuleSet) -> Vec<Diagnostic> + Send + Sync>;

/// A named check over the files of one tree.
#[derive(Clone)]
pub struct TreeCheck {
    pub name: String,
    pub run: TreeCheckFn,
}

impl TreeCheck {
    /// What the check finds in `files`, each finding with an empty `rule` stamped with the
    /// check's name.
    pub fn diagnostics(&self, files: &TreeFiles, rules: &DefinitionRuleSet) -> Vec<Diagnostic> {
        let mut found = (self.run)(files, rules);
        for diagnostic in &mut found {
            if diagnostic.rule.is_empty() {
                diagnostic.rule = self.name.clone();
            }
        }
        found
    }

    /// [`Self::diagnostics`] as problems.
    pub fn problems(&self, files: &TreeFiles, rules: &DefinitionRuleSet) -> Vec<TreeProblem> {
        self.diagnostics(files, rules)
            .iter()
            .map(TreeProblem::from_diagnostic)
            .collect()
    }
}

/// The problems of `outcome`, one per line of a refusal, each `rule`'s. A line is machine
/// dependent when `machine_dependent` says so.
pub fn problems_of(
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

/// The problems of `outcome` for the check `rule`, none of them machine dependent.
pub fn outcome_problems(rule: &str, outcome: &CheckOutcome) -> Vec<TreeProblem> {
    problems_of(rule, outcome, &never)
}

fn never(_: &str) -> bool {
    false
}

/// The finding for one refusal line of the check `rule`: its file is the path before the first
/// ": " (relative to `definitions/`), its message the rest; a line with no path has an empty file.
fn diagnostic_of(rule: &str, line: &str) -> Diagnostic {
    let line = line
        .strip_prefix(&format!("{DEFINITIONS_DIR}/"))
        .unwrap_or(line);
    let (file, message) = line.split_once(": ").unwrap_or(("", line));
    let mut diagnostic = Diagnostic::new(file, message);
    diagnostic.rule = rule.to_string();
    diagnostic
}

/// One finding for each line of `refusals`.
pub fn refusal_diagnostics(rule: &str, refusals: Vec<String>) -> Vec<Diagnostic> {
    refusals
        .iter()
        .flat_map(|refusal| refusal.lines())
        .map(|line| diagnostic_of(rule, line))
        .collect()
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

/// The built-in tree checks as an installable contributor.
pub const RULES: Contributor = Contributor {
    name: "project-repo",
    contribute: contribute_builtins,
};

/// Adds the built-in checks that judge the new tree alone to `set`, with the limits and patterns
/// of the context's settings (`project_repository.text_file_limit_bytes`, `image_limit_bytes` and
/// `secret_patterns`). `started-unchanged`, `group-branches`, `protected-changes`,
/// `hosted-protected` and `approval` compare with master, live state or the author, and are not
/// added.
pub fn contribute_builtins(set: &mut DefinitionRuleSet, context: &RuleContext) {
    let settings = context.settings();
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

    set.add_tree_rule(NO_STATE_CHECK, |files, _| {
        refusal_diagnostics(NO_STATE_CHECK, no_state_lines(files.paths(), files.files))
    });
    set.add_tree_rule(NO_CYCLE_CHECK, |files, _| {
        let Some(tree) = files.definitions() else {
            return Vec::new();
        };
        refusal_diagnostics(
            NO_CYCLE_CHECK,
            no_cycle_refusals(&tree, &all_added(&tree, files)),
        )
    });
    set.add_tree_rule(REFERENCES_CHECK, |files, rules| {
        let Some(tree) = files.definitions() else {
            return Vec::new();
        };
        let paths: Vec<&str> = files.paths().collect();
        references_findings(&tree, None, &paths, rules)
            .into_iter()
            .flat_map(|reference| {
                let workflow = reference.unresolved_workflow;
                refusal_diagnostics(REFERENCES_CHECK, vec![reference.line])
                    .into_iter()
                    .map(move |diagnostic| match &workflow {
                        Some(name) => diagnostic.machine_dependent_on(name.clone()),
                        None => diagnostic,
                    })
            })
            .collect()
    });
    set.add_tree_rule(SIZE_AND_KIND_CHECK, move |files, _| {
        let all = files.all_files();
        refusal_diagnostics(
            SIZE_AND_KIND_CHECK,
            size_and_kind_lines(
                all.iter().map(|(path, bytes)| (path.as_str(), *bytes)),
                limits,
            ),
        )
    });
    set.add_tree_rule(SECRETS_CHECK, move |files, _| {
        let all = files.all_files();
        match secrets_lines(
            all.iter().map(|(path, bytes)| (path.as_str(), *bytes)),
            &patterns,
        ) {
            Ok(lines) => refusal_diagnostics(SECRETS_CHECK, lines),
            Err(error) => vec![diagnostic_of(SECRETS_CHECK, &error)],
        }
    });
    set.add_tree_rule(RELEASE_PIN_CHECK, |files, _| {
        let text = files
            .files
            .iter()
            .find(|(path, _)| path.as_str() == PROJECT_FILE)
            .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned());
        refusal_diagnostics(RELEASE_PIN_CHECK, release_pin_lines(text.as_deref()))
    });
    set.add_tree_rule(DECLARATIONS_VALID_CHECK, |files, _| {
        let Some(tree) = files.definitions() else {
            return Vec::new();
        };
        refusal_diagnostics(DECLARATIONS_VALID_CHECK, declarations_lines(&tree))
    });
}
