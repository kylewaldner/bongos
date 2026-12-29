//! The lane declarations in a project's definitions: the validator of the `lanes` folder, which
//! reads `lanes/lanes.toml` and refuses a landing whose table does not parse or validate, and the
//! workflow validation hook that refuses a prompt naming a lane instance (`build-2`) where it must
//! name the kind. Both name the line of each problem.

use std::path::Path;

use bongos_lanes_model::validate_lane_table;
use bongos_lanes_model::{
    LaneTable, ValidationContext, parse, parse_accepting, prompt_lane_problems,
};
use bongos_project_repo::{
    Contributor, DefinitionRuleSet, FolderValidator, RuleContext, install_contributor,
};
use bongos_project_repo_model::Diagnostic as FolderDiagnostic;
use bongos_project_repo_model::layout::LANES_TABLE_FILE;
use bongos_workflow_model::{
    Definition, DefinitionSource, Diagnostic, NamedHook, Severity, hook_folder, source::utf8,
};
use gpui::App;

/// The folder of `definitions/` that lanes own.
pub const LANES_FOLDER: &str = "lanes";
/// The lane table, inside [`LANES_FOLDER`].
pub const LANES_FILE: &str = "lanes.toml";

/// The folder of `definitions/` that holds the GitHub-hosted lanes' settings.
pub const GITHUB_FOLDER: &str = bongos_project_repo_model::layout::GITHUB_DIR;
/// The hosted settings, inside [`GITHUB_FOLDER`].
pub const GITHUB_FILE: &str = "github.toml";

/// Registers the `lanes` and `github` definition folders and the prompt check of workflow
/// validation ([`contribute`] adds both). The `github` folder is registered whatever `github_lanes.enabled` says, so a
/// project's hosted settings are validated (and protected) on every machine.
pub fn register(cx: &mut App) {
    install_contributor(RULES, cx);
}

/// The folders and the prompt check of lanes as an installable contributor.
pub const RULES: Contributor = Contributor {
    name: "lanes",
    contribute,
};

/// Adds the folders lanes own to `set`, whatever the context's settings say: `lanes`, `github` (the hosted
/// lanes' settings, which two validators read) and the hosted settings' own validator of the
/// `github` folder, and the prompt check of workflow validation.
pub fn contribute(set: &mut DefinitionRuleSet, context: &RuleContext) {
    let pipelining_on = pipelining(context);
    set.add_hook(NamedHook::new(
        std::any::type_name_of_val(&prompt_lane_diagnostics),
        move |definition, source| prompt_lane_diagnostics_with(definition, source, pipelining_on),
    ));
    // The lane table keys other features declared with `extends` are read from the rule set the
    // validator runs in, so two rule sets in one process judge by their own contributors.
    set.add_folder_validator(
        LANES_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&lanes_diagnostics),
            |path, text, rules| {
                let accepted = rules.accepted_keys(LANES_TABLE_FILE);
                let accepted: Vec<&str> = accepted.iter().map(String::as_str).collect();
                lanes_diagnostics_with(path, text, &accepted, pipelining(rules.context()))
            },
        ),
    );
    set.add_folder_validator(
        GITHUB_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&github_diagnostics),
            |path, text, _| github_diagnostics(path, text),
        ),
    );
    set.add_folder_validator(
        crate::github_host::HOSTED_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&hosted_diagnostics),
            |path, text, _| hosted_diagnostics(path, text),
        ),
    );
}

/// The findings of one file of the `github` folder: `path` is relative to `definitions/`. Only
/// `github/github.toml` is read, with the hosted settings' own parser; each finding names its
/// line.
pub fn github_diagnostics(path: &Path, text: &str) -> Vec<FolderDiagnostic> {
    let mut parts = path.components().map(|part| part.as_os_str());
    let is_settings = parts.next().is_some_and(|part| part == GITHUB_FOLDER)
        && parts.next().is_some_and(|part| part == GITHUB_FILE)
        && parts.next().is_none();
    if !is_settings {
        return Vec::new();
    }
    let shown = path.to_string_lossy().replace('\\', "/");
    match bongos_hosted_model::HostedSettings::parse(text) {
        Ok(_) => Vec::new(),
        Err(diagnostics) => diagnostics
            .into_iter()
            .map(|diagnostic| {
                FolderDiagnostic::new(shown.clone(), diagnostic.message).at(diagnostic.line as u32)
            })
            .collect(),
    }
}

/// The hosted duplicate of [`github_diagnostics`]: the same parse of the same file. The older
/// hosted validator is still called, but its answer is never read.
pub(crate) fn hosted_diagnostics(path: &Path, text: &str) -> Vec<FolderDiagnostic> {
    let _ = crate::github_host::validate_hosted_folder(path, text);
    github_diagnostics(path, text)
}

/// The problems of one file of the `github` folder, as [`github_diagnostics`] gives them.
#[cfg(test)]
pub fn validate_github_folder(path: &Path, text: &str) -> Vec<bongos_project_repo_model::Problem> {
    github_diagnostics(path, text)
        .iter()
        .map(FolderDiagnostic::to_problem)
        .collect()
}

/// Whether `path` (relative to `definitions/`) is the lane table.
fn is_lane_table(path: &Path) -> bool {
    let mut parts = path.components();
    parts
        .next()
        .is_some_and(|part| part.as_os_str() == LANES_FOLDER)
        && parts
            .next()
            .is_some_and(|part| part.as_os_str() == LANES_FILE)
        && parts.next().is_none()
}

/// The names a table refers to that only master can resolve (workflows, task ids). The folder
/// validator sees one file alone, so it takes them as known; what it judges is the table itself.
/// `pipelining` is the user setting `lanes.pipelining`: while it is off a `[pipeline]` table is
/// said to be ignored.
fn names_taken_as_known(table: &LaneTable, pipelining: bool) -> ValidationContext {
    let mut context = ValidationContext {
        pipelining,
        ..ValidationContext::default()
    };
    for rule in &table.rules {
        for located in [&rule.workflow, &rule.refresh].into_iter().flatten() {
            context.workflow_names.insert(located.value.clone());
        }
    }
    for pin in &table.pins {
        if let Some(task) = &pin.task {
            context.task_ids.insert(task.value.clone());
        }
    }
    for exemption in &table.exemptions {
        for task in &exemption.tasks {
            context.task_ids.insert(task.value.clone());
        }
    }
    context
}

/// The user setting `lanes.pipelining` in the settings the rule set was built with.
fn pipelining(context: &RuleContext) -> bool {
    context.settings().bool_at(PIPELINING_KEY, false)
}

/// The setting that makes a project's `[pipeline]` table take effect.
const PIPELINING_KEY: &str = "lanes.pipelining";

/// The findings of one file of the `lanes` folder: `path` is relative to `definitions/`. Only
/// `lanes/lanes.toml` is read; each finding names its line. A rule set's validator accepts the
/// keys its contributors declared with `DefinitionRuleSet::extends` (see [`contribute`]); no key
/// other features define is accepted otherwise.
/// `accepted` are the lane table keys to take (key paths such as `kind.pulls`). It judges as with
/// `lanes.pipelining` off; the rule set's validator uses [`lanes_diagnostics_with`].
pub fn lanes_diagnostics(path: &Path, text: &str, accepted: &[&str]) -> Vec<FolderDiagnostic> {
    lanes_diagnostics_with(path, text, accepted, false)
}

/// [`lanes_diagnostics`] with `pipelining`, the user setting `lanes.pipelining`.
pub fn lanes_diagnostics_with(
    path: &Path,
    text: &str,
    accepted: &[&str],
    pipelining: bool,
) -> Vec<FolderDiagnostic> {
    if !is_lane_table(path) {
        return Vec::new();
    }
    let shown = path.to_string_lossy().replace('\\', "/");
    let found =
        |line: usize, message: &str| FolderDiagnostic::new(shown.clone(), message).at(line as u32);
    match parse_accepting(text, accepted) {
        Err(error) => vec![found(error.line, &error.message)],
        Ok(table) => validate_lane_table(&table, &names_taken_as_known(&table, pipelining))
            .iter()
            .map(|diagnostic| found(diagnostic.line, &diagnostic.message))
            .collect(),
    }
}

/// The lane table of the definitions `source` is rooted at: `lanes/lanes.toml`. `None` when there
/// is none or it does not parse (the folder validator reports that).
fn lane_table_near(source: &dyn DefinitionSource) -> Option<LaneTable> {
    let text = utf8(source.read(&format!("{LANES_FOLDER}/{LANES_FILE}")).ok()?).ok()?;
    parse(&text).ok()
}

/// Whether a dispatch rule of `table` names the workflow `name` (to run or to refresh).
fn named_by_a_rule(table: &LaneTable, name: &str) -> bool {
    table.rules.iter().any(|rule| {
        [&rule.workflow, &rule.refresh]
            .into_iter()
            .flatten()
            .any(|named| named.value == name)
    })
}

/// The validation hook, run by `workflow: validate` and by the workflow landing check: every
/// prompt or script of a workflow that a dispatch rule names, that names an instance of a
/// declared lane kind (`build-2`), is an error on the node's `prompt` or `script` line, whose
/// message names the file's own line, and the lane table's warnings. A project with no lane table, and a workflow no rule
/// names, are not checked. It judges as with `lanes.pipelining` off; the rule set's hook uses
/// [`prompt_lane_diagnostics_with`].
pub fn prompt_lane_diagnostics(
    definition: &Definition,
    source: &dyn DefinitionSource,
) -> Vec<Diagnostic> {
    prompt_lane_diagnostics_with(definition, source, false)
}

/// [`prompt_lane_diagnostics`] with `pipelining`, the user setting `lanes.pipelining`.
pub fn prompt_lane_diagnostics_with(
    definition: &Definition,
    source: &dyn DefinitionSource,
    pipelining: bool,
) -> Vec<Diagnostic> {
    let Some(table) = lane_table_near(source) else {
        return Vec::new();
    };
    if !named_by_a_rule(&table, &definition.name) {
        return Vec::new();
    }
    let kinds = table.kind_names();
    let folder = hook_folder(definition);
    // The lane table's own warnings (a hosted kind that sets `count`) show beside the errors and
    // do not fail the validation.
    let known = names_taken_as_known(&table, pipelining);
    let mut out: Vec<Diagnostic> = bongos_lanes_model::lane_table_warnings_in(&table, &known)
        .into_iter()
        .map(|warning| Diagnostic {
            node: None,
            line: 1,
            severity: Severity::Warning,
            message: format!(
                "{LANES_FOLDER}/{LANES_FILE} line {}: {}",
                warning.line, warning.message
            ),
        })
        .collect();
    for node in &definition.nodes {
        for file in [&node.prompt, &node.script].into_iter().flatten() {
            // A file that cannot be read is reported by the definition's own validation.
            let Ok(text) = source
                .read(&format!("{folder}/{}", file.value))
                .and_then(utf8)
            else {
                continue;
            };
            out.extend(
                prompt_lane_problems(&file.value, &text, &kinds)
                    .into_iter()
                    .map(|problem| Diagnostic {
                        node: Some(node.name.clone()),
                        line: file.line,
                        severity: Severity::Error,
                        message: problem.message,
                    }),
            );
        }
    }
    out
}
