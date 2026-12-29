//! Workflow definitions on disk: where the three layers live, materializing the shipped set,
//! checking definitions and creating a new one from the built-in minimal template.
//!
//! Everything here is synchronous and takes its directories as parameters, so tests run over a
//! temporary directory and nothing reaches the real home. Nothing calls into this module while
//! `workflows.enabled` is false.

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Component, Path, PathBuf};

use crate::shipped::{self, Template};
use bongos_project_repo::DefinitionRuleSet;
use bongos_project_repo::{CommitId, PinGuard, ProjectRepo};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_model::layout::{WORKFLOWS_DIR, project_dir};
use bongos_work_model::slug::slugify;
use bongos_work_model::store::Task;
use bongos_workflow_model::layers::{self, DEFINITION_FILE};
use bongos_workflow_model::schema::document_from;
use bongos_workflow_model::{
    Definition, DefinitionSource, Diagnostic, FsSource, Layer, LayerDirs, Resolved, Severity,
    ValidationContext, ValidationHook, WORKFLOWS_FOLDER, Warning, hook_folder, parse, source,
    validate,
};

/// The work directory under the home directory (`<home>/.bongos`, as `bongos_work::WorkDirs`).
const WORK_DIR: &str = ".bongos";
/// The name `workflow: new` starts from when none is given.
pub const DEFAULT_NAME: &str = "new-workflow";
/// The prompt file of the minimal template.
pub const TEMPLATE_PROMPT_FILE: &str = "work.md";
/// The longest workflow name `workflow: new` accepts.
const MAX_NAME_LEN: usize = 80;

/// A file bongos ships inside a definition, embedded with `include_str!`.
pub struct ShippedFile {
    /// Relative to the shipped directory, with `/` separators: `<definition>/workflow.toml`.
    pub path: &'static str,
    pub contents: &'static str,
}

/// The shipped definitions: every file of [`crate::shipped::TEMPLATES`].
pub const SHIPPED_FILES: &[ShippedFile] = crate::shipped::FILES;

/// The hash a run records as its attempt's `definition_hash` for a definition copied from `dir`.
pub fn definition_hash(dir: &Path) -> String {
    crate::lifecycle::hash_dir(dir)
}

/// The shipped definition named `name`: the text of its `workflow.toml` and the hash a run
/// records for it. `None` when bongos ships none of that name.
fn shipped_definition(name: &str) -> Option<(&'static str, String)> {
    let mut dirs: Vec<&str> = SHIPPED_FILES
        .iter()
        .filter_map(|file| file.path.split_once('/').map(|(dir, _)| dir))
        .collect();
    dirs.sort_unstable();
    dirs.dedup();
    dirs.into_iter().find_map(|dir| {
        let prefix = format!("{dir}/");
        let files: Vec<(&str, &'static str)> = SHIPPED_FILES
            .iter()
            .filter_map(|file| {
                file.path
                    .strip_prefix(&prefix)
                    .map(|relative| (relative, file.contents))
            })
            .collect();
        let text = files
            .iter()
            .find(|(relative, _)| *relative == DEFINITION_FILE)
            .map(|(_, contents)| *contents)?;
        parse(text)
            .ok()
            .filter(|definition| definition.name == name)?;
        let hash = crate::lifecycle::hash_files(
            files
                .iter()
                .map(|(relative, contents)| (PathBuf::from(relative), contents.as_bytes().to_vec()))
                .collect(),
        );
        Some((text, hash))
    })
}

/// The text of the `workflow.toml` of the shipped definition named `name` whose files hash to
/// `hash`, as an attempt copied from it records: bongos's embedded copy, which nothing on disk
/// can change. `None` when no shipped definition of that name has that hash.
pub fn shipped_definition_text(name: &str, hash: &str) -> Option<&'static str> {
    shipped_definition(name)
        .filter(|(_, hashed)| hashed == hash)
        .map(|(text, _)| text)
}

/// [`definition_hash`] of a definition holding `files` (paths relative to its directory, with
/// their contents), read from somewhere other than a directory, such as a commit.
pub fn definition_hash_of_files(files: Vec<(PathBuf, Vec<u8>)>) -> String {
    crate::lifecycle::hash_files(files)
}

/// The hash a run records for the shipped definition named `name`; `None` when bongos ships none
/// of that name.
pub fn shipped_definition_hash(name: &str) -> Option<String> {
    shipped_definition(name).map(|(_, hash)| hash)
}

#[derive(Debug, thiserror::Error)]
pub enum DefinitionError {
    #[error("There is no profile directory to create the workflow in")]
    NoProfileDir,
    #[error("'{0}' is not a usable workflow name")]
    InvalidName(String),
    #[error("A workflow named '{0}' already exists in {1}")]
    NameTaken(String, PathBuf),
    #[error("{0} already exists")]
    DirectoryExists(PathBuf),
    #[error("There is no workflow named '{0}'")]
    NotFound(String),
    #[error("There are no workflow definitions")]
    NoDefinitions,
    #[error("{0}: {1}")]
    Io(PathBuf, #[source] io::Error),
}

/// `<data dir>/workflows/shipped/<version>/`: a version change writes a new directory.
pub fn shipped_dir(data_dir: &Path, version: &str) -> PathBuf {
    data_dir.join("workflows").join("shipped").join(version)
}

/// `<home>/.bongos/workflows`, the profile layer when `workflows.definitions_dir` is null.
pub fn profile_dir(home: &Path) -> PathBuf {
    home.join(WORK_DIR).join(WORKFLOWS_DIR)
}

/// The profile layer directory: `definitions_dir` when the setting names one, else
/// [`profile_dir`] under `home`.
pub fn profile_layer_dir(home: &Path, definitions_dir: Option<&Path>) -> PathBuf {
    definitions_dir.map_or_else(|| profile_dir(home), Path::to_path_buf)
}

/// `<work root>/projects/<slug>/workflows`, the project layer of the project `slug`.
pub fn project_layer_dir(work_root: &Path, project_slug: &str) -> PathBuf {
    project_dir(work_root, project_slug).join(WORKFLOWS_DIR)
}

/// The project layer of a new-format project: `definitions/workflows/` of a commit of its
/// repository, materialized read-only under the project's `state/pins/` until this is dropped.
#[derive(Debug)]
pub struct ProjectLayer {
    /// What [`LayerDirs::project`] is set to; it need not exist (a commit with no workflows).
    pub dir: PathBuf,
    /// The commit the layer was read from, which a run records as its `definition_commit`.
    pub commit: CommitId,
    _pin: PinGuard,
}

/// The project layer of `repo` at `commit`, or at the commit the project shows (the last
/// verified one) with none. Reads git on the calling thread, as creating a run worktree does.
pub fn project_layer_in(
    repo: &ProjectRepo,
    commit: Option<CommitId>,
) -> anyhow::Result<ProjectLayer> {
    let commit = match commit {
        Some(commit) => commit,
        None => futures::executor::block_on(repo.shown_commit())?,
    };
    let pin = futures::executor::block_on(repo.materialize(&commit.0))?;
    let dir = pin.path().join(DEFINITIONS_DIR).join(WORKFLOWS_DIR);
    Ok(ProjectLayer {
        dir,
        commit,
        _pin: pin,
    })
}

/// The project layer of the new-format project `task` belongs to, at the project's verified
/// commit: what the picker, `workflow: validate`, a start, a restart and a fresh retry read.
/// `None` for an old-format task ([`project_layer_dir`] is its layer), for a project whose
/// repository is not open, and when the commit cannot be read (logged). A run keeps reading the
/// files copied into its attempt from the commit it recorded, so nothing pins an older commit.
pub fn project_layer_for(task: &Task, cx: &gpui::App) -> Option<ProjectLayer> {
    match try_project_layer_for(task, cx) {
        Ok(layer) => layer,
        Err(error) => {
            log::warn!("workflows: could not read the project's workflows: {error:#}");
            None
        }
    }
}

/// [`project_layer_for`] that says why the commit could not be read.
pub fn try_project_layer_for(task: &Task, cx: &gpui::App) -> anyhow::Result<Option<ProjectLayer>> {
    bongos_work::project_repo_of(task, cx)
        .map(|repo| project_layer_in(&repo, None))
        .transpose()
}

/// Writes the files of `files` that are missing under `dir` and returns how many it wrote. A file
/// that exists is never touched, so a shipped directory is written once. With no files it creates
/// nothing, not even `dir`.
pub fn materialize(dir: &Path, files: &[ShippedFile]) -> Result<usize, DefinitionError> {
    let mut written = 0;
    for file in files {
        let relative = Path::new(file.path);
        let safe = relative
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
        if !safe {
            return Err(DefinitionError::Io(
                relative.to_path_buf(),
                io::Error::new(io::ErrorKind::InvalidInput, "not a relative path"),
            ));
        }
        let path = dir.join(relative);
        if path.exists() {
            continue;
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| DefinitionError::Io(parent.into(), error))?;
        }
        write_new(&path, file.contents)?;
        written += 1;
    }
    Ok(written)
}

/// Writes `contents` to `path`, which must not exist.
fn write_new(path: &Path, contents: &str) -> Result<(), DefinitionError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|error| DefinitionError::Io(path.into(), error))?;
    file.write_all(contents.as_bytes())
        .map_err(|error| DefinitionError::Io(path.into(), error))
}

/// What checking one definition found.
#[derive(Debug, Clone, PartialEq)]
pub struct DefinitionReport {
    pub name: String,
    pub layer: Layer,
    pub dir: PathBuf,
    /// Why the file could not be read or parsed; then there are no diagnostics.
    pub load_error: Option<String>,
    pub warnings: Vec<Warning>,
    pub diagnostics: Vec<Diagnostic>,
}

impl DefinitionReport {
    pub fn error_count(&self) -> usize {
        usize::from(self.load_error.is_some())
            + self
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == Severity::Error)
                .count()
    }

    pub fn warning_count(&self) -> usize {
        self.warnings.len()
            + self
                .diagnostics
                .iter()
                .filter(|diagnostic| diagnostic.severity == Severity::Warning)
                .count()
    }

    /// The first error: the load error, else the first error diagnostic's message.
    pub fn first_error(&self) -> Option<String> {
        self.load_error.clone().or_else(|| {
            self.diagnostics
                .iter()
                .find(|diagnostic| diagnostic.severity == Severity::Error)
                .map(|diagnostic| diagnostic.message.clone())
        })
    }
}

/// The result of checking every definition, or one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Report {
    pub definitions: Vec<DefinitionReport>,
    /// Duplicate names and unreadable directories found while resolving, each an error.
    pub resolution_errors: Vec<String>,
}

impl Report {
    pub fn error_count(&self) -> usize {
        self.resolution_errors.len()
            + self
                .definitions
                .iter()
                .map(DefinitionReport::error_count)
                .sum::<usize>()
    }

    pub fn warning_count(&self) -> usize {
        self.definitions
            .iter()
            .map(DefinitionReport::warning_count)
            .sum()
    }

    /// The text shown in the diagnostics buffer: one block per definition with a line for each
    /// finding (severity, node, line, message), then a total.
    pub fn render(&self) -> String {
        let mut text = String::new();
        if self.definitions.is_empty() && self.resolution_errors.is_empty() {
            text.push_str("No workflow definitions found.\n");
            return text;
        }
        for error in &self.resolution_errors {
            text.push_str(&format!("error: {error}\n"));
        }
        for definition in &self.definitions {
            let status = match (definition.error_count(), definition.warning_count()) {
                (0, 0) => "ok".to_string(),
                (errors, warnings) => format!(
                    "{}, {}",
                    plural(errors, "error"),
                    plural(warnings, "warning")
                ),
            };
            text.push_str(&format!(
                "{} ({}) {}: {status}\n",
                definition.name,
                definition.layer.label(),
                definition.dir.join(DEFINITION_FILE).display(),
            ));
            if let Some(error) = &definition.load_error {
                text.push_str(&format!("  error: {error}\n"));
            }
            for warning in &definition.warnings {
                text.push_str(&format!(
                    "  warning: {}line {}: {}\n",
                    node_prefix(warning.node.as_deref()),
                    warning.line,
                    warning.message
                ));
            }
            for diagnostic in &definition.diagnostics {
                let severity = match diagnostic.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                };
                text.push_str(&format!(
                    "  {severity}: {}line {}: {}\n",
                    node_prefix(diagnostic.node.as_deref()),
                    diagnostic.line,
                    diagnostic.message
                ));
            }
        }
        text.push_str(&format!(
            "\n{} in {}, {}.\n",
            plural(self.error_count(), "error"),
            plural(self.definitions.len(), "definition"),
            plural(self.warning_count(), "warning"),
        ));
        text
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("1 {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn node_prefix(node: Option<&str>) -> String {
    node.map(|node| format!("[{node}] ")).unwrap_or_default()
}

/// Parses and validates the definition in `dir`, with the default [`ValidationContext`] and the
/// files found in `dir`.
pub fn check_definition(resolved: &Resolved) -> DefinitionReport {
    check_definition_with(resolved, |_, _| {})
}

/// [`check_definition`] with `adjust` completing the [`ValidationContext`] from the parsed
/// definition before it is validated (a start fills in what it checks itself).
pub fn check_definition_with(
    resolved: &Resolved,
    adjust: impl FnOnce(&Definition, &mut ValidationContext),
) -> DefinitionReport {
    check_definition_in(resolved, ValidationContext::default(), adjust)
}

/// [`check_definition_with`] starting from `base` (the settings' ceilings and network switch)
/// instead of the default context; the files found in the definition's directory replace
/// `base.files`.
pub fn check_definition_in(
    resolved: &Resolved,
    base: ValidationContext,
    adjust: impl FnOnce(&Definition, &mut ValidationContext),
) -> DefinitionReport {
    check_parsed_in(resolved, base, adjust).0
}

/// [`check_definition_in`] that also hands back the parsed definition, `None` when it could not
/// be read or parsed.
pub fn check_parsed_in(
    resolved: &Resolved,
    base: ValidationContext,
    adjust: impl FnOnce(&Definition, &mut ValidationContext),
) -> (DefinitionReport, Option<Definition>) {
    let base = ValidationContext {
        prompt_dir: Some(resolved.dir.clone()),
        ..base
    };
    check_parsed_from(&FsSource::new(&resolved.dir), resolved, base, adjust)
}

/// [`check_parsed_in`] reading the definition's files through `source`, rooted at the definition's
/// directory: `workflow.toml`, the output-schema documents and the file list. Each file is read
/// once; `resolved` only names the definition in the report.
pub fn check_parsed_from(
    source: &dyn DefinitionSource,
    resolved: &Resolved,
    base: ValidationContext,
    adjust: impl FnOnce(&Definition, &mut ValidationContext),
) -> (DefinitionReport, Option<Definition>) {
    check_parsed_judging(source, resolved, base, NeedsJudge::Registered, adjust)
}

/// Who judges the nodes' `needs` while a definition is checked.
#[derive(Clone, Copy)]
pub enum NeedsJudge {
    /// The validator set in this process ([`crate::NodeNeeds::set`]), as the app judges them.
    Registered,
    /// Exactly this validator, whatever this process set: `None` refuses every `needs` as not
    /// available (a check with no app, judging under settings of its own).
    Exactly(Option<crate::NeedsValidator>),
}

/// [`check_parsed_from`] with the nodes' `needs` judged by `needs`.
pub fn check_parsed_judging(
    source: &dyn DefinitionSource,
    resolved: &Resolved,
    base: ValidationContext,
    needs: NeedsJudge,
    adjust: impl FnOnce(&Definition, &mut ValidationContext),
) -> (DefinitionReport, Option<Definition>) {
    let mut report = DefinitionReport {
        name: resolved.name.clone(),
        layer: resolved.layer,
        dir: resolved.dir.clone(),
        load_error: None,
        warnings: Vec::new(),
        diagnostics: Vec::new(),
    };
    let file = resolved.dir.join(DEFINITION_FILE);
    let text = match source.read(DEFINITION_FILE).and_then(source::utf8) {
        Ok(text) => text,
        Err(error) => {
            report.load_error = Some(format!("cannot read {}: {error}", file.display()));
            return (report, None);
        }
    };
    let mut definition = match parse(&text) {
        Ok(definition) => definition,
        Err(error) => {
            report.load_error = Some(error.to_string());
            return (report, None);
        }
    };
    // A node with `output_schema` takes its fields and its one compiled schema from the file,
    // read here at load, before validation looks at the node's routes.
    let mut schema_errors = Vec::new();
    let mut from_file = Vec::new();
    for node in &mut definition.nodes {
        if node.output_schema.is_some() && node.output.is_empty() {
            match document_from(node, source) {
                Ok(schema) => {
                    from_file.push(node.name.clone());
                    node.output = schema.fields().to_vec();
                    node.schema = std::sync::Arc::new(schema);
                }
                Err(diagnostic) => schema_errors.push(diagnostic),
            }
        }
    }
    let mut context = ValidationContext {
        files: source
            .list("")
            .unwrap_or_default()
            .into_iter()
            .collect::<BTreeSet<_>>(),
        ..base
    };
    adjust(&definition, &mut context);
    report.warnings = definition.warnings();
    report.diagnostics = validate(&definition, &context);
    // A node's `needs` is judged by whoever reads it, or refused when nothing does.
    let needs = match needs {
        NeedsJudge::Registered => crate::admission::NodeNeeds::check(&definition),
        NeedsJudge::Exactly(validator) => {
            crate::admission::NodeNeeds::check_with(&definition, validator)
        }
    };
    if !needs.is_empty() {
        report.diagnostics.extend(needs);
        report.diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    }
    // Fields the loader took from a schema file are not a second declaration beside it.
    report.diagnostics.retain(|diagnostic| {
        !(diagnostic
            .message
            .starts_with("set either `output` or `output_schema`")
            && diagnostic
                .node
                .as_ref()
                .is_some_and(|node| from_file.contains(node)))
    });
    if !schema_errors.is_empty() {
        report.diagnostics.extend(schema_errors);
        report.diagnostics.sort_by_key(|diagnostic| diagnostic.line);
    }
    (report, Some(definition))
}

/// The source a validation hook reads (see [`bongos_workflow_model::ValidationHook`]): the project's
/// definitions, with the definition's own files under `workflows/<name>` wherever they are.
pub struct HookView<'a> {
    /// The definition's own directory.
    own: &'a dyn DefinitionSource,
    /// Where the definition's files show up in the view.
    folder: String,
    /// The project's definitions, when there are any to read.
    project: Option<&'a dyn DefinitionSource>,
    /// A source rooted at the `workflows` folder, standing for it when `project` is none.
    workflows: Option<&'a dyn DefinitionSource>,
}

/// The rest of `path` under the folder `prefix`: `""` for the folder itself.
fn under<'p>(path: &'p str, prefix: &str) -> Option<&'p str> {
    if path == prefix {
        return Some("");
    }
    path.strip_prefix(prefix)?.strip_prefix('/')
}

impl DefinitionSource for HookView<'_> {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        if let Some(rest) = under(path, &self.folder) {
            return self.own.read(rest);
        }
        if let Some(project) = self.project {
            return project.read(path);
        }
        match (self.workflows, under(path, WORKFLOWS_FOLDER)) {
            (Some(workflows), Some(rest)) => workflows.read(rest),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        }
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        if let Some(rest) = under(dir, &self.folder) {
            return self.own.list(rest);
        }
        if let Some(project) = self.project {
            return project.list(dir);
        }
        let Some(workflows) = self.workflows else {
            return Ok(Vec::new());
        };
        if dir.is_empty() {
            let mut files: Vec<String> = workflows
                .list("")?
                .into_iter()
                .map(|path| format!("{WORKFLOWS_FOLDER}/{path}"))
                .collect();
            files.sort();
            return Ok(files);
        }
        match under(dir, WORKFLOWS_FOLDER) {
            Some(rest) => workflows.list(rest),
            None => Ok(Vec::new()),
        }
    }
}

/// The diagnostics `hooks` report on `definition`, whose directory is `dir`: they
/// read the project's definitions, the two folders up, through the filesystem (a [`HookView`]).
pub fn run_hooks_on_disk(
    hooks: &[ValidationHook],
    definition: &Definition,
    dir: &Path,
) -> Vec<Diagnostic> {
    if hooks.is_empty() {
        return Vec::new();
    }
    let own = FsSource::new(dir);
    let project = dir.parent().and_then(Path::parent).map(FsSource::new);
    let view = HookView {
        own: &own,
        folder: hook_folder(definition),
        project: project
            .as_ref()
            .map(|source| source as &dyn DefinitionSource),
        workflows: None,
    };
    bongos_project_repo::run_hooks(hooks, definition, &view)
}

/// Resolves the layers fresh and checks the definition named `name`, or every resolved definition
/// when `name` is `None`. Duplicate names and unreadable directories are errors of the report.
pub fn validate_definitions(
    dirs: &LayerDirs,
    name: Option<&str>,
) -> Result<Report, DefinitionError> {
    validate_definitions_in(
        dirs,
        name,
        &ValidationContext::default(),
        &DefinitionRuleSet::new(),
    )
}

/// [`validate_definitions`] under `context`, such as the settings' [`ValidationContext`], with the
/// hooks of `rules` added to every definition's diagnostics.
pub fn validate_definitions_in(
    dirs: &LayerDirs,
    name: Option<&str>,
    context: &ValidationContext,
    rules: &DefinitionRuleSet,
) -> Result<Report, DefinitionError> {
    let check = |resolved: &Resolved| {
        let (mut report, definition) = check_parsed_in(resolved, context.clone(), |_, _| {});
        if let Some(definition) = definition {
            report
                .diagnostics
                .extend(run_hooks_on_disk(rules.hooks(), &definition, &resolved.dir));
            report.diagnostics.sort_by_key(|diagnostic| diagnostic.line);
        }
        report
    };
    let resolution = layers::resolve(dirs);
    let mut report = Report::default();
    match name {
        Some(name) => {
            let resolved = resolution
                .get(name)
                .ok_or_else(|| DefinitionError::NotFound(name.to_string()))?;
            report.definitions.push(check(resolved));
        }
        None => {
            report.resolution_errors.extend(
                resolution
                    .duplicates
                    .iter()
                    .map(|duplicate| format!("{}: {}", duplicate.name, duplicate.message())),
            );
            report
                .resolution_errors
                .extend(resolution.problems.iter().map(|problem| {
                    format!(
                        "{} ({}): {}",
                        problem.dir.display(),
                        problem.layer.label(),
                        problem.message
                    )
                }));
            report
                .definitions
                .extend(resolution.resolved.iter().map(check));
        }
    }
    Ok(report)
}

/// A [`DefinitionSource`] seen from a subdirectory of another.
struct SubSource<'a> {
    inner: &'a dyn DefinitionSource,
    prefix: &'a str,
}

impl DefinitionSource for SubSource<'_> {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        self.inner.read(&format!("{}/{path}", self.prefix))
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        if dir.is_empty() {
            self.inner.list(self.prefix)
        } else {
            self.inner.list(&format!("{}/{dir}", self.prefix))
        }
    }
}

/// Checks the definitions held by `source`, under `context`: each immediate directory of the
/// source's root that holds a `workflow.toml` is one definition, named by its directory (its layer
/// is [`Layer::Project`]). With `name`, only that directory is checked and a missing one is
/// [`DefinitionError::NotFound`]. Layers are not resolved. Every file the definition itself reads is
/// read once.
///
/// Limitation: the hooks of `rules` read the source as the `workflows` folder of the project's
/// definitions, so nothing beside it exists for them (no `lanes/`, no `policy/`, no
/// `project.toml`). Only hooks that read workflow files run fully here (the rebalancer and
/// projects checks). The lane, policy and pools hooks find nothing to check and report nothing,
/// silently. For those, use [`validate_project_definitions_from`], whose source is rooted at the
/// project's definitions.
pub fn validate_definitions_from(
    source: &dyn DefinitionSource,
    name: Option<&str>,
    context: &ValidationContext,
    rules: &DefinitionRuleSet,
) -> Result<Report, DefinitionError> {
    validate_from(source, None, name, context, rules, NeedsJudge::Registered)
}

/// [`validate_definitions_from`] over the workflows of a project's definitions: `definitions` is
/// rooted at `definitions/`, the workflows are its `workflows` folder, and the hooks of `rules`
/// read the whole definitions (`lanes/`, `policy/`, `project.toml`) through a [`HookView`], as
/// [`run_hooks_on_disk`] does from a directory.
pub fn validate_project_definitions_from(
    definitions: &dyn DefinitionSource,
    name: Option<&str>,
    context: &ValidationContext,
    rules: &DefinitionRuleSet,
) -> Result<Report, DefinitionError> {
    validate_project_definitions_judging(definitions, name, context, rules, NeedsJudge::Registered)
}

/// [`validate_project_definitions_from`] with the nodes' `needs` judged by `needs`.
pub fn validate_project_definitions_judging(
    definitions: &dyn DefinitionSource,
    name: Option<&str>,
    context: &ValidationContext,
    rules: &DefinitionRuleSet,
    needs: NeedsJudge,
) -> Result<Report, DefinitionError> {
    let workflows = SubSource {
        inner: definitions,
        prefix: WORKFLOWS_FOLDER,
    };
    validate_from(&workflows, Some(definitions), name, context, rules, needs)
}

/// Checks the definitions of `source` (rooted at a workflows folder); the hooks read `project`
/// when it is given, else `source` as the `workflows` folder alone.
fn validate_from(
    source: &dyn DefinitionSource,
    project: Option<&dyn DefinitionSource>,
    name: Option<&str>,
    context: &ValidationContext,
    rules: &DefinitionRuleSet,
    needs: NeedsJudge,
) -> Result<Report, DefinitionError> {
    let listing = source
        .list("")
        .map_err(|error| DefinitionError::Io(PathBuf::new(), error))?;
    let suffix = format!("/{DEFINITION_FILE}");
    let mut names: Vec<&str> = listing
        .iter()
        .filter_map(|path| path.strip_suffix(&suffix))
        .filter(|dir| !dir.contains('/'))
        .collect();
    names.sort_unstable();
    names.dedup();
    if let Some(name) = name {
        if !names.contains(&name) {
            return Err(DefinitionError::NotFound(name.to_string()));
        }
        names.retain(|dir| *dir == name);
    }
    let mut report = Report::default();
    for dir in names {
        let resolved = Resolved {
            name: dir.to_string(),
            layer: Layer::Project,
            dir: PathBuf::from(dir),
            overrides: Vec::new(),
        };
        let view = SubSource {
            inner: source,
            prefix: dir,
        };
        let (mut found, definition) =
            check_parsed_judging(&view, &resolved, context.clone(), needs, |_, _| {});
        if let Some(definition) = definition {
            let hook_view = HookView {
                own: &view,
                folder: hook_folder(&definition),
                project,
                workflows: project.is_none().then_some(source),
            };
            found
                .diagnostics
                .extend(rules.hook_diagnostics(&definition, &hook_view));
            found.diagnostics.sort_by_key(|diagnostic| diagnostic.line);
        }
        report.definitions.push(found);
    }
    Ok(report)
}

/// Finds the definition to open: the one called `name`, or with no name the first by name.
pub fn find_definition(dirs: &LayerDirs, name: Option<&str>) -> Result<Resolved, DefinitionError> {
    let resolution = layers::resolve(dirs);
    match name {
        Some(name) => resolution
            .get(name)
            .cloned()
            .ok_or_else(|| DefinitionError::NotFound(name.to_string())),
        None => resolution
            .resolved
            .into_iter()
            .next()
            .ok_or(DefinitionError::NoDefinitions),
    }
}

/// The path of `workflow.toml` of the definition `name` (or the first by name).
pub fn definition_path(dirs: &LayerDirs, name: Option<&str>) -> Result<PathBuf, DefinitionError> {
    find_definition(dirs, name).map(|resolved| resolved.dir.join(DEFINITION_FILE))
}

/// The minimal template: one agent node that reads the task's goal, with healing on (`[heal]`; it
/// takes effect only while `supervision.enabled` is). `name` is a TOML string literal, already
/// quoted.
fn minimal_template(quoted_name: &str) -> String {
    format!(
        "schema = 1\n\
         name = {quoted_name}\n\
         description = \"Describe what this workflow does\"\n\
         start = \"work\"\n\
         \n\
         [heal]\n\
         enabled = true\n\
         \n\
         [inputs]\n\
         goal = {{ type = \"text\", from = \"task.goal\" }}\n\
         \n\
         [nodes.work]\n\
         kind = \"agent\"\n\
         purpose = \"Do the work\"\n\
         prompt = \"{TEMPLATE_PROMPT_FILE}\"\n\
         output = {{ summary = {{ type = \"text\" }} }}\n\
         routes = [{{ to = \"done\" }}]\n\
         \n\
         [ends.done]\n\
         kind = \"success\"\n"
    )
}

/// The prompt of the minimal template.
const MINIMAL_PROMPT: &str = "{{inputs.goal}}\n";

/// `text` with its top-level `name = ...` line replaced by `name = <quoted_name>`.
fn with_name(text: &str, quoted_name: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut top_level = true;
    let mut renamed = false;
    for line in text.split_inclusive('\n') {
        top_level &= !line.starts_with('[');
        if top_level && !renamed && line.starts_with("name = ") {
            output.push_str(&format!("name = {quoted_name}\n"));
            renamed = true;
        } else {
            output.push_str(line);
        }
    }
    output
}

/// A definition [`new_definition`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDefinition {
    pub name: String,
    pub dir: PathBuf,
    /// The `workflow.toml` to open.
    pub file: PathBuf,
}

fn name_is_usable(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_NAME_LEN
        && !name.chars().any(char::is_control)
        && name
            .chars()
            .any(|character| character.is_ascii_alphanumeric())
}

/// The first of `new-workflow`, `new-workflow-2`, ... that names no definition and no directory
/// in `profile`.
pub fn next_free_name(profile: &Path) -> String {
    let taken = layers::resolve(&LayerDirs {
        profile: Some(profile.to_path_buf()),
        ..LayerDirs::default()
    });
    let free = |name: &str| {
        taken.get(name).is_none()
            && !taken
                .duplicates
                .iter()
                .any(|duplicate| duplicate.name == name)
            && !profile.join(slugify(name)).exists()
    };
    if free(DEFAULT_NAME) {
        return DEFAULT_NAME.to_string();
    }
    (2..)
        .map(|number| format!("{DEFAULT_NAME}-{number}"))
        .find(|name| free(name))
        .expect("an unbounded range has a free name")
}

/// Creates a definition from the minimal template in a fresh directory of the profile layer, named
/// from the workflow name (`name`, or the first free `new-workflow`). It refuses an unusable name,
/// a name a profile definition already has and an existing directory, and never overwrites.
pub fn new_definition(
    profile: Option<&Path>,
    name: Option<&str>,
) -> Result<NewDefinition, DefinitionError> {
    new_definition_from(profile, name, None)
}

/// [`new_definition`] starting from a shipped definition instead of the minimal template: every
/// file of `template` is copied into the new directory and the workflow takes `name`, or with no
/// name the template's own name. A copy with the template's name shadows the shipped definition
/// (the profile layer wins), which is how a shipped workflow is customized.
pub fn new_definition_from(
    profile: Option<&Path>,
    name: Option<&str>,
    template: Option<&Template>,
) -> Result<NewDefinition, DefinitionError> {
    let profile = profile.ok_or(DefinitionError::NoProfileDir)?;
    let name = match (name, template) {
        (Some(name), _) => name.trim().to_string(),
        (None, Some(template)) => template.name.to_string(),
        (None, None) => next_free_name(profile),
    };
    if !name_is_usable(&name) {
        return Err(DefinitionError::InvalidName(name));
    }
    let existing = layers::resolve(&LayerDirs {
        profile: Some(profile.to_path_buf()),
        ..LayerDirs::default()
    });
    if let Some(resolved) = existing.get(&name) {
        return Err(DefinitionError::NameTaken(name, resolved.dir.clone()));
    }
    if let Some(duplicate) = existing
        .duplicates
        .iter()
        .find(|duplicate| duplicate.name == name)
    {
        return Err(DefinitionError::NameTaken(name, duplicate.dirs[0].clone()));
    }

    let dir = profile.join(slugify(&name));
    fs::create_dir_all(profile).map_err(|error| DefinitionError::Io(profile.into(), error))?;
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            return Err(DefinitionError::DirectoryExists(dir));
        }
        Err(error) => return Err(DefinitionError::Io(dir, error)),
    }
    let file = dir.join(DEFINITION_FILE);
    let quoted = toml::Value::String(name.clone()).to_string();
    let files: Vec<(&str, String)> = match template {
        None => vec![
            (DEFINITION_FILE, minimal_template(&quoted)),
            (TEMPLATE_PROMPT_FILE, MINIMAL_PROMPT.to_string()),
        ],
        Some(template) => shipped::files_of(template)
            .map(|(relative, contents)| {
                if relative == DEFINITION_FILE {
                    (relative, with_name(contents, &quoted))
                } else {
                    (relative, contents.to_string())
                }
            })
            .collect(),
    };
    let written = files
        .iter()
        .try_for_each(|(relative, contents)| write_new(&dir.join(relative), contents));
    if let Err(error) = written {
        // The directory is ours, made a moment ago, so removing it leaves nothing behind.
        fs::remove_dir_all(&dir).ok();
        return Err(error);
    }
    Ok(NewDefinition { name, dir, file })
}
