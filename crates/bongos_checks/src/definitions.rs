//! The check declarations in a project's definitions: the validator of the `checks` folder, which
//! reads the named sets in `checks/sets/*.toml`, and the landing check `checks-valid`, which reads
//! the `checks` table of every task definition a change adds or redefines. Both name the file and
//! the line of each problem, so a broken set never reaches master. The
//! validator also parses `checks/flaky.toml`.

use std::collections::BTreeSet;
use std::path::{Component, Path};

use bongos_checks_model::{Finding, NamedSets, Severity, decl, effective_set, flaky, validate};
use bongos_project_repo::{
    CheckInput, CheckOutcome, CheckPhase, Contributor, DefinitionRuleSet, FolderValidator,
    LandingCheck, LandingChecks, OwnedTreeFiles, RuleContext, TreeFiles, install_contributor,
    refusal_diagnostics,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, TASK_FILE};
use bongos_project_repo_model::{ChangeSummary, Diagnostic, Problem};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::App;

/// The folder of `definitions/` that task checks own.
pub const CHECKS_FOLDER: &str = "checks";
/// The folder of the named sets, inside [`CHECKS_FOLDER`].
pub(crate) const SETS_FOLDER: &str = "sets";
/// The name of the landing check over the task definitions of a change.
pub const CHECKS_VALID: &str = "checks-valid";

/// Registers the `checks` definition folder and the `checks-valid` landing check. The folder
/// validator also parses the flaky test registry whatever `task_checks.flaky_registry` says now:
/// the setting is read afresh by each run, so a registry that lands while it is off must still
/// parse.
pub fn register(cx: &mut App) {
    install_contributor(RULES, cx);
    LandingChecks::register(std::sync::Arc::new(ChecksValid), cx);
}

/// The `checks` folder and check names as an installable contributor.
pub const RULES: Contributor = Contributor {
    name: "checks",
    contribute,
};

/// Adds the `checks` folder to `set`, whatever the context's settings say: the validator also parses the
/// flaky test registry (`checks/flaky.toml`).
pub fn contribute(set: &mut DefinitionRuleSet, _context: &RuleContext) {
    set.add_check_name(CHECKS_VALID);
    set.add_check_name(crate::flaky_guard::FLAKY_REGISTRY);
    set.add_folder_validator(
        CHECKS_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&validate_folder_with_registry),
            |path, text, _| folder_diagnostics_with_registry(path, text),
        ),
    );
    set.add_tree_rule(CHECKS_VALID, |files, _| {
        checks_valid_diagnostics(&task_findings(files, None))
    });
}

/// The tree findings of `checks-valid` for `findings`, built from their fields. A finding with a
/// line and no check name has its line as the span; any other keeps the text of its refusal line,
/// split at the first ": " into file and message.
pub(crate) fn checks_valid_diagnostics(findings: &[Finding]) -> Vec<Diagnostic> {
    findings
        .iter()
        .flat_map(|finding| match (finding.line, &finding.check) {
            (Some(line), None) => {
                let mut diagnostic = Diagnostic::new(finding.file.clone(), finding.message.clone())
                    .at(u32::try_from(line).unwrap_or(u32::MAX));
                diagnostic.rule = CHECKS_VALID.to_string();
                vec![diagnostic]
            }
            _ => refusal_diagnostics(CHECKS_VALID, vec![finding.to_string()]),
        })
        .collect()
}

/// [`folder_diagnostics`], and the errors of the flaky test registry (`checks/flaky.toml`) with
/// their lines, so a registry that does not parse never reaches master.
pub fn validate_folder_with_registry(path: &Path, text: &str) -> Vec<Problem> {
    to_problems(folder_diagnostics_with_registry(path, text))
}

/// The findings [`validate_folder_with_registry`] prints.
pub fn folder_diagnostics_with_registry(path: &Path, text: &str) -> Vec<Diagnostic> {
    if path.to_string_lossy().replace('\\', "/") != flaky::REGISTRY_PATH {
        return folder_diagnostics(path, text);
    }
    let (_, findings) = flaky::parse(text);
    findings
        .iter()
        .filter(|finding| finding.severity == Severity::Error)
        .map(diagnostic)
        .collect()
}

fn to_problems(diagnostics: Vec<Diagnostic>) -> Vec<Problem> {
    diagnostics.iter().map(Diagnostic::to_problem).collect()
}

/// Whether `path` (relative to `definitions/`) is a named set file.
fn is_set_file(path: &Path) -> bool {
    let mut parts = path.components();
    parts
        .next()
        .is_some_and(|part| part.as_os_str() == CHECKS_FOLDER)
        && parts
            .next()
            .is_some_and(|part| part.as_os_str() == SETS_FOLDER)
        && path
            .extension()
            .is_some_and(|extension| extension == "toml")
}

/// `finding` with its line as the span when the printed text is `line N: message` (a line and no
/// check name); otherwise the whole text the folder has always printed is the message, so
/// [`Diagnostic::to_problem`] gives the same text either way.
pub(crate) fn diagnostic(finding: &Finding) -> Diagnostic {
    match (finding.line, &finding.check) {
        (Some(line), None) => Diagnostic::new(finding.file.clone(), finding.message.clone())
            .at(u32::try_from(line).unwrap_or(u32::MAX)),
        (line, check) => {
            let line =
                line.map_or_else(|| "line unknown".to_string(), |line| format!("line {line}"));
            let reason = match check {
                Some(check) => format!("{line}, check {check}: {}", finding.message),
                None => format!("{line}: {}", finding.message),
            };
            Diagnostic::new(finding.file.clone(), reason)
        }
    }
}

/// The findings for one file of the `checks` folder: `path` is relative to `definitions/`. Only
/// the named sets are read; scripts and other files are not this folder's to judge, and a script a
/// set names is looked for by `checks-valid` in the tasks that use it. Each finding has its line
/// as its span where the text allows.
pub fn folder_diagnostics(path: &Path, text: &str) -> Vec<Diagnostic> {
    if !is_set_file(path) {
        return Vec::new();
    }
    let shown = path.to_string_lossy().replace('\\', "/");
    let table = match decl::parse_file(&shown, text) {
        Ok(table) => table,
        Err(finding) => return vec![diagnostic(&finding)],
    };
    let mut decls = table.check.clone();
    decls.extend(table.closing.iter().cloned());
    table
        .findings
        .iter()
        .cloned()
        .chain(validate(&shown, &decls, &|_| true))
        .filter(|finding| finding.severity == Severity::Error)
        .map(|finding| diagnostic(&finding))
        .collect()
}

/// A landing check that parses the `checks` table of every task definition the change adds or
/// redefines, and refuses the change with the file and line of each error.
pub struct ChecksValid;

impl LandingCheck for ChecksValid {
    fn name(&self) -> &str {
        CHECKS_VALID
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        !summary.tasks_added.is_empty() || !summary.tasks_redefined.is_empty()
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let definitions = input.root.join(DEFINITIONS_DIR);
        let touched: BTreeSet<String> = input
            .summary
            .tasks_added
            .iter()
            .chain(&input.summary.tasks_redefined)
            .cloned()
            .collect();
        async move {
            let files = OwnedTreeFiles::read(&definitions);
            check_task_sets(&files.view(), Some(&touched))
        }
        .boxed()
    }
}

/// Whether `path`, relative to `definitions/`, names a file of the tree.
fn exists_in(files: &TreeFiles, path: &str) -> bool {
    let relative = Path::new(path);
    if !relative
        .components()
        .all(|part| matches!(part, Component::Normal(_)))
    {
        return false;
    }
    let normal: Vec<_> = relative
        .components()
        .map(|part| part.as_os_str().to_string_lossy())
        .collect();
    files.file(&normal.join("/")).is_some()
}

/// The named sets of the tree at `definitions`, read from `checks/sets/*.toml`.
pub(crate) fn named_sets(definitions: &Path) -> NamedSets {
    let directory = definitions.join(CHECKS_FOLDER).join(SETS_FOLDER);
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|extension| extension != "toml") {
                continue;
            }
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if let Ok(text) = std::fs::read_to_string(&path) {
                files.push((format!("{CHECKS_FOLDER}/{SETS_FOLDER}/{name}"), text));
            }
        }
    }
    files.sort();
    NamedSets::parse(files)
}

/// The named sets among `files`, from `checks/sets/*.toml`.
fn named_sets_in(files: &TreeFiles) -> NamedSets {
    let prefix = format!("{CHECKS_FOLDER}/{SETS_FOLDER}/");
    let mut found: Vec<(String, String)> = files
        .all_relative()
        .filter(|(path, _)| {
            path.strip_prefix(&prefix)
                .is_some_and(|name| !name.contains('/') && name.ends_with(".toml"))
        })
        .filter_map(|(path, bytes)| {
            Some((path.to_string(), String::from_utf8(bytes.to_vec()).ok()?))
        })
        .collect();
    found.sort();
    NamedSets::parse(found)
}

/// The errors in the `checks` tables of the tasks `touched` (every task when `None`) in the
/// definitions `files` hold.
pub(crate) fn task_set_findings(
    files: &TreeFiles,
    touched: Option<&BTreeSet<String>>,
) -> Vec<String> {
    task_findings(files, touched)
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// The error findings behind [`task_set_findings`].
pub(crate) fn task_findings(files: &TreeFiles, touched: Option<&BTreeSet<String>>) -> Vec<Finding> {
    // Definitions that do not parse are refused by the schema check.
    let Some(tree) = files.definitions() else {
        return Vec::new();
    };
    let sets = named_sets_in(files);
    let mut found: Vec<Finding> = Vec::new();
    for node in tree.nodes() {
        let id = node.definition.id.as_str();
        if touched.is_some_and(|touched| !touched.contains(id))
            || !node.definition.extra.contains_key("checks")
        {
            continue;
        }
        let file = if node.folder.is_empty() {
            TASK_FILE.to_string()
        } else {
            format!("{}/{TASK_FILE}", node.folder)
        };
        let mut task_findings: Vec<Finding> = Vec::new();
        match files
            .text(&file)
            .ok_or("it is not in the tree or is not text")
        {
            Ok(text) => match decl::parse_file(&file, &text) {
                Ok(table) => {
                    let mut decls = table.check.clone();
                    decls.extend(table.closing.iter().cloned());
                    task_findings.extend(table.findings);
                    task_findings.extend(validate(&file, &decls, &|path| exists_in(files, path)));
                }
                Err(finding) => task_findings.push(finding),
            },
            Err(error) => {
                found.push(Finding {
                    severity: Severity::Error,
                    file: file.clone(),
                    line: None,
                    check: None,
                    message: format!("the file could not be read: {error}"),
                });
                continue;
            }
        }
        // What only the effective set sees, such as a `use` naming a set that is not there; the
        // rest of its findings repeat what the file's own parse said.
        for finding in effective_set(id, &tree, &sets, &|_| false).findings {
            let known = task_findings
                .iter()
                .any(|seen| seen.file == finding.file && seen.message == finding.message);
            if finding.file == file && !known {
                task_findings.push(finding);
            }
        }
        found.extend(
            task_findings
                .iter()
                .filter(|finding| finding.severity == Severity::Error)
                .cloned(),
        );
    }
    found
}

/// The outcome of `checks-valid` for the definitions `files` hold: a failure naming the file,
/// line and check of every error, or a pass. `touched` limits it to those tasks; `None` judges
/// them all.
pub(crate) fn check_task_sets(
    files: &TreeFiles,
    touched: Option<&BTreeSet<String>>,
) -> CheckOutcome {
    CheckOutcome::from_refusals(task_set_findings(files, touched))
}
