//! The lane declarations in a project's definitions: the validator of the `lanes` folder, which
//! reads `lanes/lanes.toml` and refuses a landing whose table does not parse or validate, and the
//! workflow validation hook that refuses a prompt naming a lane instance (`build-2`) where it must
//! name the kind. Both name the line of each problem.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bongos_lanes_model::validate_lane_table;
use bongos_lanes_model::{
    LaneTable, ValidationContext, parse, parse_accepting, prompt_lane_problems,
};
use bongos_project_repo::{CheckSettings, DefinitionFolders, DefinitionRuleSet};
use bongos_project_repo_model::Problem;
use bongos_workflow_model::{
    Definition, DefinitionSource, Diagnostic, Severity, hook_folder, source::utf8,
};
use gpui::{App, Global};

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
    let context = LanesDefinitionsContext::get_or_install(cx);
    let mut rules = DefinitionRuleSet::new();
    add_rules(&mut rules, move |path, text| {
        context.validate_folder(path, text)
    });
    DefinitionFolders::register_all(&rules, cx);
}

/// Adds the folders lanes own to `set`, whatever `settings` say: `lanes`, `github` (the hosted
/// lanes' settings, which two validators read) and the hosted settings' own validator of the
/// `github` folder, and the prompt check of workflow validation. The `lanes` folder accepts no key
/// beyond the lanes' own; the app's rules ([`register`]) accept those registered in its context.
pub fn contribute(set: &mut DefinitionRuleSet, _settings: &CheckSettings) {
    add_rules(set, validate_folder);
}

fn add_rules(
    set: &mut DefinitionRuleSet,
    lanes: impl Fn(&Path, &str) -> Vec<Problem> + Send + Sync + 'static,
) {
    set.add_hook(bongos_workflow_model::ValidationHook::new(
        prompt_lane_diagnostics,
    ));
    set.add_folder(LANES_FOLDER, lanes);
    set.add_folder(GITHUB_FOLDER, validate_github_folder);
    set.add_folder(
        crate::github_host::HOSTED_FOLDER,
        crate::github_host::validate_hosted_folder,
    );
}

/// The problems of one file of the `github` folder: `path` is relative to `definitions/`. Only
/// `github/github.toml` is read, with the hosted settings' own parser; each problem names its
/// line.
pub fn validate_github_folder(path: &Path, text: &str) -> Vec<Problem> {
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
            .map(|diagnostic| Problem {
                path: shown.clone(),
                reason: diagnostic.to_string(),
            })
            .collect(),
    }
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
fn names_taken_as_known(table: &LaneTable) -> ValidationContext {
    let mut context = ValidationContext {
        pipelining: PIPELINING.load(Ordering::Relaxed),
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

/// The user setting `lanes.pipelining`, as the validators see it: they run without settings access.
static PIPELINING: AtomicBool = AtomicBool::new(false);

/// Records the user setting `lanes.pipelining` for the validators, which say that a `[pipeline]`
/// table is ignored while it is off.
pub fn set_pipelining(on: bool) {
    PIPELINING.store(on, Ordering::Relaxed);
}

/// The lane table keys this app accepts beyond the lanes' own, held as a global so each app (and
/// each test app) keeps its own. A clone shares the keys, so the folder validator registered in
/// the app sees a key registered later.
#[derive(Clone, Default)]
pub struct LanesDefinitionsContext {
    fields: Arc<Mutex<Vec<String>>>,
}

impl Global for LanesDefinitionsContext {}

impl LanesDefinitionsContext {
    /// A context accepting no extra keys.
    pub fn new() -> Self {
        Self::default()
    }

    /// The context of this app, installed empty when there is none yet.
    pub fn get_or_install(cx: &mut App) -> Self {
        cx.default_global::<Self>().clone()
    }

    /// The context of this app, `None` before anything installed one.
    pub fn try_get(cx: &App) -> Option<Self> {
        cx.try_global::<Self>().cloned()
    }

    fn keys(&self) -> std::sync::MutexGuard<'_, Vec<String>> {
        self.fields
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The keys registered now, in the order they were registered.
    pub fn registered(&self) -> Vec<String> {
        self.keys().clone()
    }

    /// [`validate_folder_accepting`] with the keys registered in this context.
    pub fn validate_folder(&self, path: &Path, text: &str) -> Vec<Problem> {
        let registered = self.registered();
        let accepted: Vec<&str> = registered.iter().map(String::as_str).collect();
        validate_folder_accepting(path, text, &accepted)
    }
}

/// The lane table keys other features define (`kind.pulls`, `kind.binding.pools`,
/// `kind.binding.hooks`). The table refuses such a key ("pulls are not available yet") until the
/// feature that reads it registers it; its value is kept raw on the kind or binding either way.
/// The keys live in the app's [`LanesDefinitionsContext`].
pub struct LaneTableFields;

impl LaneTableFields {
    /// Accepts `key` in the lane table; registering it twice keeps it once.
    pub fn register(key: &str, cx: &mut App) {
        let context = LanesDefinitionsContext::get_or_install(cx);
        let mut keys = context.keys();
        if !keys.iter().any(|known| known == key) {
            keys.push(key.to_string());
        }
    }

    /// Refuses `key` again, as when the feature that reads it is turned off.
    pub fn unregister(key: &str, cx: &App) {
        if let Some(context) = LanesDefinitionsContext::try_get(cx) {
            context.keys().retain(|known| known != key);
        }
    }

    /// The keys registered now.
    pub fn registered(cx: &App) -> Vec<String> {
        LanesDefinitionsContext::try_get(cx)
            .map(|context| context.registered())
            .unwrap_or_default()
    }

    /// The problems of one file of the `lanes` folder, accepting the keys registered in this app.
    pub fn validate_folder(path: &Path, text: &str, cx: &App) -> Vec<Problem> {
        match LanesDefinitionsContext::try_get(cx) {
            Some(context) => context.validate_folder(path, text),
            None => validate_folder(path, text),
        }
    }
}

/// The problems of one file of the `lanes` folder: `path` is relative to `definitions/`. Only
/// `lanes/lanes.toml` is read; each problem names its line. No key beyond the lanes' own is
/// accepted; [`LanesDefinitionsContext::validate_folder`] accepts those registered with
/// [`LaneTableFields`].
pub fn validate_folder(path: &Path, text: &str) -> Vec<Problem> {
    validate_folder_accepting(path, text, &[])
}

/// [`validate_folder`] with the lane table keys `accepted` (key paths such as `kind.pulls`).
pub fn validate_folder_accepting(path: &Path, text: &str, accepted: &[&str]) -> Vec<Problem> {
    if !is_lane_table(path) {
        return Vec::new();
    }
    let shown = path.to_string_lossy().replace('\\', "/");
    let problem = |line: usize, message: &str| Problem {
        path: shown.clone(),
        reason: format!("line {line}: {message}"),
    };
    match parse_accepting(text, accepted) {
        Err(error) => vec![problem(error.line, &error.message)],
        Ok(table) => validate_lane_table(&table, &names_taken_as_known(&table))
            .iter()
            .map(|diagnostic| problem(diagnostic.line, &diagnostic.message))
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
/// names, are not checked.
pub fn prompt_lane_diagnostics(
    definition: &Definition,
    source: &dyn DefinitionSource,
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
    let mut out: Vec<Diagnostic> =
        bongos_lanes_model::lane_table_warnings_in(&table, &names_taken_as_known(&table))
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
