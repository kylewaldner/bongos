//! The facts of a change that the checks read (both trees' files and parsed definitions, the
//! changed files with their contents, the change summary), and the built-in in-queue checks
//! 1 to 4 and 6 to 8, `protected-changes` and `hosted-protected`, run over them. The checks themselves are pure and
//! live in `bongos_project_repo_model::checks` (and [`crate::protected`]); this reads git once
//! per tree and feeds them.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Result;
use bongos_project_repo_model::authority::parse_handoff_trailer;
use bongos_project_repo_model::checks::{
    CheckOutcome, DECLARATIONS_VALID_CHECK, FileFacts, GROUP_BRANCHES_CHECK, GroupsInput,
    HOSTED_PROTECTED_CHECK, LiveFacts, NO_CYCLE_CHECK, NO_STATE_CHECK, PROTECTED_CHANGES_CHECK,
    REFERENCES_CHECK, RELEASE_PIN_CHECK, Reference, SCHEMA_CHECK, SECRETS_CHECK,
    SIZE_AND_KIND_CHECK, STARTED_UNCHANGED_CHECK, SizeLimits, StagedTodoMove, Stamp, StartedInput,
    approval_policy_problems, compile_secret_patterns, group_branches,
    landing_declaration_problems, no_cycle, no_state_refusals, references_refusals,
    schema_problems, secrets_refusals, size_and_kind_refusals, started_unchanged,
};
use bongos_project_repo_model::layout::{
    DEFINITIONS_DIR, PROJECT_FILE, TASK_FILE, WORKFLOW_FILE, WORKFLOWS_DIR,
};
use bongos_project_repo_model::{
    Author, ChangeMeta, ChangeSummary, DefinitionTree, FileChange, Problem, RelPath,
    TaskDefinition, summarize,
};

use crate::definition_rules::DefinitionRuleSet;
use crate::git::{Git, TreeEntry};
use crate::protected::{
    HostedProtectedInput, HostedTree, NOT_UTF8, ProtectedInput, hosted_protected, is_hosted_text,
    judged_kind, protected_changes,
};
use crate::state_ops::StateOp;

/// One tree as the checks read it.
pub(crate) struct TreeFacts {
    pub(crate) id: String,
    pub(crate) entries: Vec<TreeEntry>,
    /// `project.toml` and the `task.toml` files, relative to `definitions/`.
    pub(crate) files: Vec<(RelPath, Vec<u8>)>,
    /// The files of the registered definition folders, relative to `definitions/`.
    pub(crate) folder_files: Vec<(String, Vec<u8>)>,
    /// The texts `hosted-protected` parses, from the repository root (see
    /// [`crate::protected::is_hosted_text`]), read whether or not their folder is registered.
    pub(crate) hosted_texts: Vec<(String, Vec<u8>)>,
    pub(crate) definitions: Result<DefinitionTree, Vec<Problem>>,
}

impl TreeFacts {
    pub(crate) fn paths(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.path.as_str())
    }

    /// The text of `project.toml`, when the tree has one.
    pub(crate) fn project_text(&self) -> Option<String> {
        self.files
            .iter()
            .find(|(path, _)| path.as_str() == PROJECT_FILE)
            .map(|(_, bytes)| String::from_utf8_lossy(bytes).into_owned())
    }

    /// The parsed definitions, or empty ones when they do not parse.
    pub(crate) fn definitions_or_empty(&self) -> DefinitionTree {
        self.definitions.clone().unwrap_or_default()
    }
}

/// Reads the tree `treeish` with one `git ls-tree -r` and one `git cat-file --batch`.
pub(crate) async fn tree_facts(
    git: &Git,
    repository: &Path,
    treeish: &str,
    folders: &[String],
) -> Result<TreeFacts> {
    let id = git.tree_of(repository, treeish).await?;
    let entries = git.ls_tree_r(repository, &id).await?;
    let prefix = format!("{DEFINITIONS_DIR}/");
    // Each wanted blob: its path relative to `definitions/`, whether it is a registered folder's,
    // whether it is a definition file, and whether `hosted-protected` parses it (whatever is
    // registered: that check reads no setting).
    let mut wanted: Vec<(String, bool, bool, bool)> = Vec::new();
    let mut objects = Vec::new();
    for entry in &entries {
        if entry.kind != "blob" {
            continue;
        }
        let Some(relative) = entry.path.strip_prefix(&prefix) else {
            continue;
        };
        let name = relative.rsplit('/').next().unwrap_or(relative);
        let in_folder = relative
            .split_once('/')
            .is_some_and(|(folder, _)| folders.iter().any(|known| known == folder));
        let hosted = is_hosted_text(&entry.path);
        let definition = name == TASK_FILE || name == PROJECT_FILE;
        if !in_folder && !definition && !hosted {
            continue;
        }
        wanted.push((relative.to_string(), in_folder, definition, hosted));
        objects.push(entry.object.clone());
    }
    let blobs = git.cat_file_batch(repository, &objects).await?;
    let mut files = Vec::new();
    let mut folder_files = Vec::new();
    let mut hosted_texts = Vec::new();
    for ((relative, in_folder, definition, hosted), blob) in wanted.into_iter().zip(blobs) {
        let Some(bytes) = blob else {
            continue;
        };
        if hosted {
            hosted_texts.push((format!("{prefix}{relative}"), bytes.clone()));
        }
        if in_folder {
            folder_files.push((relative, bytes));
        } else if definition && let Some(path) = RelPath::new(relative) {
            files.push((path, bytes));
        }
    }
    let definitions = DefinitionTree::parse_files(files.clone());
    Ok(TreeFacts {
        id,
        entries,
        files,
        folder_files,
        hosted_texts,
        definitions,
    })
}

/// A tree as `hosted-protected` reads it: every file by its blob id, and the texts it parses.
pub(crate) fn hosted_tree(tree: &TreeFacts) -> HostedTree<'_> {
    HostedTree {
        files: tree
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.path.as_str(),
                    (
                        entry.mode.as_str(),
                        entry.kind.as_str(),
                        entry.object.as_str(),
                    ),
                )
            })
            .collect(),
        texts: tree
            .hosted_texts
            .iter()
            .map(|(path, bytes)| {
                (
                    path.as_str(),
                    std::str::from_utf8(bytes).unwrap_or(NOT_UTF8),
                )
            })
            .collect(),
    }
}

/// A file that differs between master and the change, with its contents in the change.
pub(crate) struct ChangedFile {
    /// From the repository root.
    pub(crate) path: String,
    pub(crate) change: FileChange,
    /// Its mode in the change (`100644`, `120000` for a symlink, ...); `None` once removed.
    pub(crate) mode: Option<String>,
    pub(crate) bytes: Option<Vec<u8>>,
}

/// What the checks of one change on one tree read.
pub(crate) struct ChangeFacts {
    pub(crate) master_commit: String,
    pub(crate) master: TreeFacts,
    pub(crate) new: TreeFacts,
    pub(crate) changed: Vec<ChangedFile>,
    pub(crate) summary: ChangeSummary,
    /// The handoff the newest `Bongos-Handoff` trailer of the change's commits names.
    pub(crate) handoff_trailer: Option<u64>,
}

impl ChangeFacts {
    /// Reads master at `master_commit` and the change at `treeish`.
    pub(crate) async fn read(
        git: &Git,
        repository: &Path,
        master_commit: &str,
        treeish: &str,
        folders: &[String],
        author: &Author,
    ) -> Result<Self> {
        let master = tree_facts(git, repository, master_commit, folders).await?;
        let new = tree_facts(git, repository, treeish, folders).await?;
        // A file whose mode alone changed (made executable, or a symlink to the same text) is
        // modified too.
        let before: BTreeMap<&str, (&str, &str)> = master
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.path.as_str(),
                    (entry.mode.as_str(), entry.object.as_str()),
                )
            })
            .collect();
        let mut changed: Vec<ChangedFile> = Vec::new();
        let mut objects = Vec::new();
        for entry in &new.entries {
            let change = match before.get(entry.path.as_str()) {
                None => FileChange::Added,
                Some(&(mode, object)) if mode != entry.mode || object != entry.object => {
                    FileChange::Modified
                }
                Some(_) => continue,
            };
            changed.push(ChangedFile {
                path: entry.path.clone(),
                change,
                mode: Some(entry.mode.clone()),
                bytes: None,
            });
            objects.push(entry.object.clone());
        }
        let blobs = git.cat_file_batch(repository, &objects).await?;
        for (file, blob) in changed.iter_mut().zip(blobs) {
            file.bytes = blob;
        }
        let now: std::collections::BTreeSet<&str> = new
            .entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        for entry in &master.entries {
            if !now.contains(entry.path.as_str()) {
                changed.push(ChangedFile {
                    path: entry.path.clone(),
                    change: FileChange::Removed,
                    mode: None,
                    bytes: None,
                });
            }
        }
        changed.sort_by(|a, b| a.path.cmp(&b.path));
        let prefix = format!("{DEFINITIONS_DIR}/");
        let files = changed
            .iter()
            .map(|file| {
                let path = file.path.strip_prefix(&prefix).unwrap_or(&file.path);
                (path.to_string(), file.change)
            })
            .collect();
        let summary = summarize(&master.definitions_or_empty(), &new.definitions_or_empty())
            .with_files(files)
            .with_author(author.clone());
        // The messages of the change's own commits, newest first, each ended by a NUL.
        let messages = git
            .run(
                repository,
                &[
                    "log",
                    "--format=%B%x00",
                    &format!("{master_commit}..{treeish}"),
                ],
            )
            .await?;
        let handoff_trailer = messages.split('\0').find_map(parse_handoff_trailer);
        Ok(Self {
            master_commit: master_commit.to_string(),
            master,
            new,
            changed,
            summary,
            handoff_trailer,
        })
    }

    /// The ids of the tasks the change adds, removes, moves or redefines; every task id of
    /// either tree when one of them does not parse.
    pub(crate) fn touched_task_ids(&self) -> Vec<String> {
        let (Ok(master), Ok(new)) = (&self.master.definitions, &self.new.definitions) else {
            return self.task_ids();
        };
        let shape = |tree: &DefinitionTree| -> BTreeMap<String, (String, TaskDefinition)> {
            tree.nodes()
                .into_iter()
                .map(|node| {
                    (
                        node.definition.id.clone(),
                        (node.folder.clone(), node.definition.clone()),
                    )
                })
                .collect()
        };
        let (before, after) = (shape(master), shape(new));
        let mut ids: Vec<String> = before
            .keys()
            .chain(after.keys())
            .filter(|id| before.get(*id) != after.get(*id))
            .cloned()
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Every task id of either tree.
    pub(crate) fn task_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = [&self.master, &self.new]
            .into_iter()
            .filter_map(|tree| tree.definitions.as_ref().ok())
            .flat_map(|tree| {
                tree.nodes()
                    .into_iter()
                    .map(|node| node.definition.id.clone())
            })
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }
}

/// The staged `MoveTodo` ops of a change, as check 6 reads them.
pub(crate) fn staged_moves(ops: &[StateOp]) -> Vec<StagedTodoMove> {
    ops.iter()
        .filter_map(|op| match op {
            StateOp::MoveTodo {
                from_task,
                to_task,
                todo_id,
            } => Some(StagedTodoMove {
                from_task: from_task.clone(),
                to_task: to_task.clone(),
                todo_id: todo_id.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// What the built-ins read besides the facts.
pub(crate) struct BuiltinInput<'a> {
    pub(crate) facts: &'a ChangeFacts,
    /// The definition rules of the landing, with the keys contributors extend files with.
    pub(crate) rules: &'a DefinitionRuleSet,
    pub(crate) live: &'a LiveFacts,
    pub(crate) change_id: &'a str,
    pub(crate) meta: &'a ChangeMeta,
    pub(crate) staged_moves: &'a [StagedTodoMove],
    pub(crate) size_limits: SizeLimits,
    pub(crate) secret_patterns: &'a [String],
    /// Whether project authority is on (the `project_authority.enabled` setting).
    pub(crate) authority_enabled: bool,
}

/// The paths under `definitions/` check 1 allows besides the known ones: the stamp files of the
/// amending checks and the folders of `rules`.
fn allowed_extra(stamp_paths: &[String], rules: &DefinitionRuleSet) -> Vec<String> {
    stamp_paths
        .iter()
        .cloned()
        .chain(rules.folder_names().map(|name| format!("{name}/")))
        .collect()
}

/// The layout and definitions part of check 1, with the folders of `rules` and `stamp_paths` as
/// the paths allowed besides the known ones.
fn layout_and_definition_problems<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    files: Vec<(RelPath, Vec<u8>)>,
    rules: &DefinitionRuleSet,
    stamp_paths: &[String],
) -> Vec<Problem> {
    schema_problems(paths, files, &allowed_extra(stamp_paths, rules))
}

/// The folder part of check 1: what the validators of `rules` find in `folder_files` (each a
/// path relative to `definitions/` with its bytes).
fn folder_problems(folder_files: &[(String, Vec<u8>)], rules: &DefinitionRuleSet) -> Vec<Problem> {
    folder_files
        .iter()
        .flat_map(|(path, bytes)| rules.folder_file_problems(path, bytes))
        .collect()
}

/// Check 1 over any file list, with no registry and no app: `paths` are the tree's paths
/// relative to the repository root, `files` the blobs under `definitions/` (`project.toml` and
/// the `task.toml` files) with their paths relative to it, `folder_files` the files of the
/// folders of `rules` in the same terms, and `stamp_paths` the files the amending checks may
/// write. It finds the layout problems (a folder not in `rules` is unknown), the definitions
/// that do not parse and what the folder validators find, in that order.
pub fn schema_check_files<'a>(
    paths: impl IntoIterator<Item = &'a str>,
    files: Vec<(RelPath, Vec<u8>)>,
    folder_files: &[(String, Vec<u8>)],
    rules: &DefinitionRuleSet,
    stamp_paths: &[String],
) -> Vec<Problem> {
    let mut problems = layout_and_definition_problems(paths, files, rules, stamp_paths);
    problems.extend(folder_problems(folder_files, rules));
    problems
}

/// Check 1 over a tree: its layout and definitions, the project's `[[landing.checks]]`
/// entries, and the files of the registered folders. `rules` is the landing's installed rule
/// set (it carries the keys contributors extend files with), and the problems are those of
/// [`schema_check_files`] with the project's declarations between the definitions' and the
/// folders'.
pub(crate) fn schema_check(tree: &TreeFacts, rules: &DefinitionRuleSet) -> Vec<Problem> {
    let mut problems = layout_and_definition_problems(
        tree.paths(),
        tree.files.clone(),
        rules,
        &rules.stamp_paths(),
    );
    if let Ok(definitions) = &tree.definitions
        && let Some(project) = &definitions.project
    {
        let amending: Vec<&str> = rules.amending_names().collect();
        problems.extend(landing_declaration_problems(project, &amending));
        problems.extend(approval_policy_problems(project));
        problems.extend(crate::declared_checks::entry_problems(Some(project), rules));
    }
    problems.extend(folder_problems(&tree.folder_files, rules));
    problems
}

const UNPARSED: &str = "the definitions do not parse (see the schema check)";

/// Check 2 over a tree's paths (from the repository root) and its definition files (relative to
/// `definitions/`).
pub(crate) fn no_state_outcome<'p>(
    paths: impl IntoIterator<Item = &'p str>,
    files: &[(RelPath, Vec<u8>)],
) -> CheckOutcome {
    CheckOutcome::from_refusals(no_state_lines(paths, files))
}

/// The refusals of check 2, one per problem.
pub(crate) fn no_state_lines<'p>(
    paths: impl IntoIterator<Item = &'p str>,
    files: &[(RelPath, Vec<u8>)],
) -> Vec<String> {
    let texts: Vec<(String, String)> = files
        .iter()
        .filter(|(path, _)| path.file_name() == TASK_FILE)
        .map(|(path, bytes)| {
            (
                format!("{DEFINITIONS_DIR}/{}", path.as_str()),
                String::from_utf8_lossy(bytes).into_owned(),
            )
        })
        .collect();
    no_state_refusals(
        paths.into_iter().map(|path| -> &str { path }),
        texts
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str())),
    )
}

/// Check 4 as an outcome, over the same arguments as [`references_findings`].
pub(crate) fn references_outcome(
    tree: &DefinitionTree,
    change: Option<(&DefinitionTree, &ChangeSummary)>,
    paths: &[&str],
    rules: &DefinitionRuleSet,
) -> CheckOutcome {
    CheckOutcome::from_refusals(
        references_findings(tree, change, paths, rules)
            .into_iter()
            .map(|refusal| refusal.line)
            .collect(),
    )
}

/// Check 4 over the parsed `tree` whose paths (from the repository root) are `paths`, with the
/// workflows of the tree's own folder and then those of `rules` resolving a todo's workflow.
/// The refusals carry the workflow they could not resolve. `change` is
/// master's tree and the change's summary, when there is a master.
pub(crate) fn references_findings(
    tree: &DefinitionTree,
    change: Option<(&DefinitionTree, &ChangeSummary)>,
    paths: &[&str],
    rules: &DefinitionRuleSet,
) -> Vec<Reference> {
    let prefix = format!("{DEFINITIONS_DIR}/{WORKFLOWS_DIR}/");
    let resolves = |workflow: &str| {
        let file = format!("{prefix}{workflow}/{WORKFLOW_FILE}");
        paths.iter().any(|path| *path == file) || rules.workflow_resolves(workflow)
    };
    references_refusals(tree, change, &resolves)
}

/// Check 7 over `(path from the repository root, bytes)` of the changed files.
pub(crate) fn size_and_kind_outcome<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    limits: SizeLimits,
) -> CheckOutcome {
    CheckOutcome::from_refusals(size_and_kind_lines(files, limits))
}

/// The refusals of check 7, one per problem.
pub(crate) fn size_and_kind_lines<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    limits: SizeLimits,
) -> Vec<String> {
    size_and_kind_refusals(
        files.into_iter().map(|(path, bytes)| FileFacts {
            path,
            len: bytes.len() as u64,
            head: bytes,
        }),
        limits,
    )
}

/// Check 8 over `(path from the repository root, bytes)` of the changed files; a file that is not
/// text is not read.
pub(crate) fn secrets_outcome<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    patterns: &[String],
) -> CheckOutcome {
    match secrets_lines(files, patterns) {
        Ok(refusals) => CheckOutcome::from_refusals(refusals),
        Err(error) => CheckOutcome::no_verdict(error),
    }
}

/// The refusals of check 8, one per problem, or why the patterns cannot be read.
pub(crate) fn secrets_lines<'a>(
    files: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    patterns: &[String],
) -> Result<Vec<String>, String> {
    match compile_secret_patterns(patterns) {
        Ok(patterns) => Ok(secrets_refusals(
            files
                .into_iter()
                .filter_map(|(path, bytes)| Some((path, std::str::from_utf8(bytes).ok()?))),
            &patterns,
            // The schema marks no key secret yet; the patterns are the whole check for now.
            &[],
        )),
        Err(error) => Err(error),
    }
}

/// The release pin check over the text of `project.toml`, when the tree has one.
pub(crate) fn release_pin_outcome(project_text: Option<&str>) -> CheckOutcome {
    CheckOutcome::from_refusals(release_pin_lines(project_text))
}

/// The refusal of the release pin check, if any.
pub(crate) fn release_pin_lines(project_text: Option<&str>) -> Vec<String> {
    match project_text.map(bongos_project_repo_model::release::parse) {
        Some(Err(error)) => vec![error.to_string()],
        _ => Vec::new(),
    }
}

/// The finding of the release pin check, if any, on the line of `project.toml` it names. The
/// landing check refuses with the same error's text ([`release_pin_lines`]).
pub(crate) fn release_pin_diagnostics(
    project_text: Option<&str>,
) -> Vec<bongos_project_repo_model::Diagnostic> {
    match project_text.map(bongos_project_repo_model::release::parse) {
        Some(Err(error)) => vec![
            bongos_project_repo_model::Diagnostic::new(error.file, error.message)
                .at(u32::try_from(error.line).unwrap_or(u32::MAX)),
        ],
        _ => Vec::new(),
    }
}

/// The declarations check over the parsed definitions.
pub(crate) fn declarations_outcome(tree: &DefinitionTree) -> CheckOutcome {
    CheckOutcome::from_refusals(declarations_lines(tree))
}

/// The refusals of the declarations check, one per problem.
pub(crate) fn declarations_lines(tree: &DefinitionTree) -> Vec<String> {
    let problems = tree
        .project
        .as_ref()
        .map(bongos_project_repo_model::declaration_problems)
        .unwrap_or_default();
    problems.iter().map(ToString::to_string).collect()
}

/// Runs the built-in `name`.
pub(crate) fn run_builtin(name: &str, input: &BuiltinInput) -> CheckOutcome {
    let facts = input.facts;
    let parsed = facts.new.definitions.as_ref();
    match name {
        SCHEMA_CHECK => {
            let problems = schema_check(&facts.new, input.rules);
            let list: Vec<String> = problems.iter().map(ToString::to_string).collect();
            CheckOutcome::from_refusals(if list.is_empty() {
                Vec::new()
            } else {
                vec![list.join("; ")]
            })
        }
        NO_STATE_CHECK => no_state_outcome(facts.new.paths(), &facts.new.files),
        NO_CYCLE_CHECK => match parsed {
            Ok(tree) => no_cycle(tree, &facts.summary),
            Err(_) => CheckOutcome::no_verdict(UNPARSED),
        },
        REFERENCES_CHECK => match parsed {
            Ok(tree) => {
                let paths: Vec<&str> = facts.new.paths().collect();
                let change = facts
                    .master
                    .definitions
                    .as_ref()
                    .ok()
                    .map(|master| (master, &facts.summary));
                references_outcome(tree, change, &paths, input.rules)
            }
            Err(_) => CheckOutcome::no_verdict(UNPARSED),
        },
        STARTED_UNCHANGED_CHECK => match (&facts.master.definitions, parsed) {
            (Ok(master), Ok(new)) => started_unchanged(&StartedInput {
                master,
                new,
                summary: &facts.summary,
                live: input.live,
                change_id: input.change_id,
                meta: input.meta,
                staged_moves: input.staged_moves,
            }),
            _ => CheckOutcome::no_verdict(UNPARSED),
        },
        GROUP_BRANCHES_CHECK => match (&facts.master.definitions, parsed) {
            (Ok(master), Ok(new)) => group_branches(&GroupsInput {
                master,
                new,
                live: input.live,
            }),
            _ => CheckOutcome::no_verdict(UNPARSED),
        },
        SIZE_AND_KIND_CHECK => size_and_kind_outcome(
            facts
                .changed
                .iter()
                .filter_map(|file| Some((file.path.as_str(), file.bytes.as_deref()?))),
            input.size_limits,
        ),
        SECRETS_CHECK => secrets_outcome(
            facts
                .changed
                .iter()
                .filter_map(|file| Some((file.path.as_str(), file.bytes.as_deref()?))),
            input.secret_patterns,
        ),
        PROTECTED_CHANGES_CHECK => {
            let master_project = facts.master.project_text();
            let new_project = facts.new.project_text();
            protected_changes(&ProtectedInput {
                master_project: master_project.as_deref(),
                new_project: new_project.as_deref(),
                author: judged_kind(
                    facts.summary.author.as_ref().map(Author::kind),
                    input.meta.author.kind(),
                ),
                trailer: facts.handoff_trailer,
                authority_enabled: input.authority_enabled,
            })
        }
        HOSTED_PROTECTED_CHECK => hosted_protected(&HostedProtectedInput {
            master: hosted_tree(&facts.master),
            new: hosted_tree(&facts.new),
            author: judged_kind(
                facts.summary.author.as_ref().map(Author::kind),
                input.meta.author.kind(),
            ),
        }),
        RELEASE_PIN_CHECK => release_pin_outcome(facts.new.project_text().as_deref()),
        DECLARATIONS_VALID_CHECK => match parsed {
            Ok(tree) => declarations_outcome(tree),
            Err(_) => CheckOutcome::no_verdict(UNPARSED),
        },
        other => CheckOutcome::no_verdict(format!("{other} is not a built-in check")),
    }
}

/// The stamp of a built-in's result: the tree, and for check 6 also the started tasks it saw,
/// so a task started since reruns it: a result judged against an older started set is stale.
pub(crate) fn builtin_stamp(name: &str, input: &BuiltinInput) -> Stamp {
    if name != STARTED_UNCHANGED_CHECK && name != GROUP_BRANCHES_CHECK {
        return Stamp::tree(input.facts.new.id.clone());
    }
    let ids = input.facts.task_ids();
    let started = input.live.started_set(ids.iter().map(String::as_str));
    let started: Vec<&str> = started.iter().map(String::as_str).collect();
    Stamp(format!(
        "{} started: {}",
        input.facts.new.id,
        started.join(",")
    ))
}

#[cfg(test)]
#[path = "builtin_checks_hosted_tests.rs"]
mod hosted_tests;
