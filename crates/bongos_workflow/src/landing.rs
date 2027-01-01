//! Workflows in the landing of a project repository: check 5, `workflow-valid`, which refuses a
//! change that leaves a workflow invalid, and the `workflow` check kind, which starts a workflow
//! on a change and takes its end for the check's verdict. Both are registered with the landing
//! checks of `bongos_project_repo` by [`register`]. Other crates' checks start a workflow on the
//! change itself, as a project run in its materialized tree, with [`run_on_change`].

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

use bongos_project_repo::{CheckInput, CheckOutcome, CheckPhase, LandingCheck};
use bongos_project_repo::{
    CheckKindParser, Contributor, DefinitionRuleSet, LandingChecks, RuleContext, WorkflowResolver,
    install_contributor,
};
use bongos_project_repo_model::ChangeSummary;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, WORKFLOWS_DIR};
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::layers::resolve;
use bongos_workflow_model::{
    InputValue, Layer, LayerDirs, Resolved, Severity, ValidationContext, parse,
};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::App;

use crate::definitions::{check_parsed_in, run_hooks_on_disk};
use crate::extensions::EngineWiring;

/// The name of check 5.
pub const WORKFLOW_VALID_CHECK: &str = "workflow-valid";
/// The key of a `[[landing.checks]]` entry's `run` table that names a workflow.
pub const WORKFLOW_KIND: &str = "workflow";
/// The longest workflow name a `workflow` check accepts; the same bound as `workflow: new`.
const MAX_WORKFLOW_NAME: usize = 80;

/// Registers check 5 and the `workflow` check kind. Call before a project repository is opened
/// ([`bongos_project_repo::ProjectRepo::use_registered_checks`] copies what is registered then).
pub fn register(cx: &mut App) {
    LandingChecks::register(Arc::new(WorkflowValid), cx);
    install_contributor(RULES, cx);
}

/// Check 5 and the `workflow` check kind as an installable contributor.
pub const RULES: Contributor = Contributor {
    name: "workflow-landing",
    contribute,
};

/// Adds check 5's name, the `workflow` check kind and a resolver over the shipped workflows to
/// `set`, whatever the settings say. When the context holds the workflow layers (the engine sets
/// them when it starts), the resolver reads every one of them but the project's own; otherwise
/// the user and profile layers, which are on this machine's disk, are not in the set, and no
/// resolver is added. The kind's checks start their runs through the wiring of the engine that
/// put its parser in the context ([`bongos_project_repo::set_workflow_kind`], when it starts);
/// with none there, they have no verdict, since no engine is running.
pub fn contribute(set: &mut DefinitionRuleSet, context: &RuleContext) {
    let parser = context.workflow_kind().cloned().unwrap_or_else(|| {
        Arc::new(|value: &toml::Value| parse_workflow(None, value)) as CheckKindParser
    });
    contribute_with(set, context, parser);
}

/// [`contribute`] with the `workflow` kind parsed by `parser`.
fn contribute_with(set: &mut DefinitionRuleSet, context: &RuleContext, parser: CheckKindParser) {
    if let Some(layers) = context.workflow_layers() {
        set.add_check_name(WORKFLOW_VALID_CHECK);
        set.add_kind(WORKFLOW_KIND, parser);
        let mut dirs = layers.clone();
        dirs.project = None;
        set.set_workflow_resolver(Arc::new(move |name: &str| {
            resolve(&dirs).get(name).is_some()
        }));
        return;
    }
    add_over(set, None, parser);
}

/// [`contribute`] with the shipped workflow folder `shipped` given.
pub fn contribute_over(
    set: &mut DefinitionRuleSet,
    shipped: Option<PathBuf>,
    wiring: &Arc<EngineWiring>,
) {
    add_over(set, shipped, workflow_parser(wiring));
}

/// [`contribute_over`] with the `workflow` kind parsed by `parser`.
fn add_over(set: &mut DefinitionRuleSet, shipped: Option<PathBuf>, parser: CheckKindParser) {
    set.add_check_name(WORKFLOW_VALID_CHECK);
    set.add_kind(WORKFLOW_KIND, parser);
    if let Some(shipped) = shipped {
        set.set_workflow_resolver(Arc::new(move |name: &str| {
            let dirs = LayerDirs {
                shipped: Some(shipped.clone()),
                profile: None,
                project: None,
            };
            resolve(&dirs).get(name).is_some()
        }));
    }
}

/// The landing state of the engine's wiring: the folders its resolver reads and who starts the
/// runs of its `workflow` checks.
#[derive(Default)]
pub struct LandingState {
    resolver_dirs: RwLock<Option<LayerDirs>>,
    runs: RwLock<Option<Arc<dyn LandingRuns>>>,
}

impl EngineWiring {
    /// Sets the shipped and user workflow folders the landing resolver reads (the engine does this
    /// when it starts); `None` makes the resolver accept every name again.
    pub fn set_resolver_dirs(&self, dirs: Option<LayerDirs>) {
        *self
            .landing
            .resolver_dirs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = dirs;
    }

    /// The shipped and user workflow folders the landing resolver reads; `None` until the engine
    /// sets them.
    pub fn resolver_dirs(&self) -> Option<LayerDirs> {
        self.landing
            .resolver_dirs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Resolves a workflow name in the user's and the shipped workflows for check 4. The
    /// project's own workflows are looked up by the check itself in the change. With no folders
    /// set, every name resolves, since nothing can be said.
    pub fn workflow_resolver(self: &Arc<Self>) -> WorkflowResolver {
        let wiring = self.clone();
        Arc::new(move |name: &str| {
            let Some(mut dirs) = wiring.resolver_dirs() else {
                return true;
            };
            dirs.project = None;
            resolve(&dirs).get(name).is_some()
        })
    }

    /// Sets who starts the runs of `workflow` checks; `None` when the engine is gone.
    pub fn set_landing_runs(&self, runs: Option<Arc<dyn LandingRuns>>) {
        *self
            .landing
            .runs
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = runs;
    }

    /// Who starts the runs of landing checks now; `None` while the workflow engine is not
    /// running.
    pub fn landing_runs(&self) -> Option<Arc<dyn LandingRuns>> {
        self.landing
            .runs
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Starts `workflow` on a change for a landing check ([`LandingRuns::run_on_change`]); `None`
    /// when the workflow engine is not running.
    pub fn run_on_change(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> Option<BoxFuture<'static, LandingRunEnd>> {
        Some(self.landing_runs()?.run_on_change(workflow, change))
    }
}

/// Check 5, `workflow-valid` (`InQueue`): every workflow folder the change touches, which covers
/// a changed prompt or script since those live in the folder, is validated as `workflow:
/// validate` validates it. An error reads "workflow <name>: node <node>, line <line>: <message>".
pub struct WorkflowValid;

impl LandingCheck for WorkflowValid {
    fn name(&self) -> &str {
        WORKFLOW_VALID_CHECK
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::InQueue
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        !summary.workflows_touched.is_empty()
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let workflows = input.root.join(DEFINITIONS_DIR).join(WORKFLOWS_DIR);
        let touched = input.summary.workflows_touched.clone();
        let hooks = input.rules.hooks().to_vec();
        let needs = input.rules.node_key_rule("needs");
        async move { CheckOutcome::from_refusals(problems(&workflows, &touched, &hooks, needs)) }
            .boxed()
    }
}

/// The errors of the workflows in `touched` (folder names under `workflows`), one line each.
/// A folder with no `workflow.toml` (a workflow the change removed) has nothing to validate. The
/// `hooks` (other crates' checks of `workflow: validate`) judge a landing too, and `needs` is the
/// rule a contributor declared for a node's `needs` (`None`: nodes with `needs` are refused).
pub fn problems(
    workflows: &Path,
    touched: &[String],
    hooks: &[bongos_workflow_model::NamedHook],
    needs: Option<bongos_workflow_model::NodeKeyRule>,
) -> Vec<String> {
    let mut folders: Vec<&str> = touched.iter().map(String::as_str).collect();
    folders.sort_unstable();
    folders.dedup();
    let mut lines = Vec::new();
    for folder in folders {
        // The folder names come from paths in a change; only one plain name stays under
        // `workflows`.
        let mut parts = Path::new(folder).components();
        if !matches!(
            (parts.next(), parts.next()),
            (Some(Component::Normal(_)), None)
        ) {
            lines.push(format!(
                "workflow folder {folder:?} is not a plain folder name"
            ));
            continue;
        }
        let dir = workflows.join(folder);
        let Ok(text) = std::fs::read_to_string(dir.join(DEFINITION_FILE)) else {
            continue;
        };
        let name = parse(&text)
            .map(|definition| definition.name)
            .unwrap_or_else(|_| folder.to_string());
        let resolved = Resolved {
            name: name.clone(),
            layer: Layer::Project,
            dir,
            overrides: Vec::new(),
        };
        let (mut report, definition) = check_parsed_in(
            &resolved,
            ValidationContext::default().with_needs(needs.clone()),
            |_, _| {},
        );
        // The checks other crates add to `workflow: validate` judge a landing too.
        if let Some(definition) = definition {
            report
                .diagnostics
                .extend(run_hooks_on_disk(hooks, &definition, &resolved.dir));
            report.diagnostics.sort_by_key(|diagnostic| diagnostic.line);
        }
        if let Some(error) = &report.load_error {
            lines.push(format!("workflow {name}: {error}"));
        }
        for diagnostic in &report.diagnostics {
            if diagnostic.severity != Severity::Error {
                continue;
            }
            let node = match &diagnostic.node {
                Some(node) => format!("node {node}, "),
                None => String::new(),
            };
            lines.push(format!(
                "workflow {name}: {node}line {}: {}",
                diagnostic.line, diagnostic.message
            ));
        }
    }
    lines
}

/// How a run a landing check started ended, or why none started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LandingRunEnd {
    Succeeded,
    /// The run failed; what it says.
    Failed(String),
    Cancelled,
    /// No run started; why.
    NotStarted(String),
}

/// The input of a run on a change that holds the id of the change's tree.
pub const CHANGE_TREE_INPUT: &str = "change_tree";
/// The input of a run on a change that holds the master commit the change is based on.
pub const CHANGE_MASTER_INPUT: &str = "change_master";
/// The input of a run on a change that holds the change's subject.
pub const CHANGE_SUBJECT_INPUT: &str = "change_subject";
/// The input of a run on a change that holds what the change does, as the landing view says it.
pub const CHANGE_SUMMARY_INPUT: &str = "change_summary";

/// A run a landing check starts on the change itself rather than on a task: a project run with
/// `StartedBy::Landing` on the project `project`, in the change's materialized tree `snapshot`,
/// which it reads and never writes, with `inputs` given as overrides.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangeRun {
    /// The project's id: its `project.toml` id or its top task's id.
    pub project: String,
    pub snapshot: PathBuf,
    pub inputs: BTreeMap<String, InputValue>,
    /// The output field of the node that routed to a failure end whose text follows the end's
    /// own reason in [`LandingRunEnd::Failed`]: how a review's text reaches the landing.
    pub failure_text: Option<String>,
    /// The node whose last result [`LandingRuns::run_on_change_report`] reports: a node of that
    /// name, or the program node whose `use` it names.
    pub result_of: Option<String>,
}

/// How a run on a change ended, with its id and the last result of [`ChangeRun::result_of`].
#[derive(Debug, Clone, PartialEq)]
pub struct LandingRunReport {
    /// The run's id; `None` when no run started.
    pub run: Option<String>,
    pub end: LandingRunEnd,
    /// The last result of the node `result_of` names, whether that try succeeded or not; `None`
    /// when it never returned one.
    pub result: Option<serde_json::Value>,
    /// Whether the run failed by reaching a failure end of its definition (not at a node).
    pub failure_end: bool,
}

impl LandingRunReport {
    /// A report of `end` that knows no run and no result.
    pub fn of_end(end: LandingRunEnd) -> Self {
        Self {
            run: None,
            end,
            result: None,
            failure_end: false,
        }
    }
}

impl ChangeRun {
    /// A run on the change `input` checks, in its materialized tree, with the change's tree,
    /// master, subject and summary as its inputs ([`CHANGE_TREE_INPUT`] and the others). `None`
    /// when the project has no id.
    pub fn of(input: &CheckInput) -> Option<Self> {
        let project = input.project.id.clone()?;
        let inputs = [
            (CHANGE_TREE_INPUT, input.tree.0.clone()),
            (CHANGE_MASTER_INPUT, input.master.0.clone()),
            (CHANGE_SUBJECT_INPUT, input.meta.subject.clone()),
            (CHANGE_SUMMARY_INPUT, input.summary.row_text()),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), InputValue::Text(value)))
        .collect();
        Some(Self {
            project,
            snapshot: input.root.to_path_buf(),
            inputs,
            failure_text: None,
            result_of: None,
        })
    }
}

/// Starts workflow runs for landing checks. The app's implementation hands each request to the
/// engine on the main thread ([`crate::engine`]); tests give their own.
pub trait LandingRuns: Send + Sync + 'static {
    /// Starts `workflow` on the task `task_id` with `StartedBy::Landing` and resolves when the
    /// run ends.
    fn run(&self, workflow: &str, task_id: &str) -> BoxFuture<'static, LandingRunEnd>;

    /// Starts `workflow` on a change as `change` says and resolves when the run ends. The
    /// snapshot must stay materialized until then.
    fn run_on_change(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> BoxFuture<'static, LandingRunEnd> {
        let _ = (workflow, change);
        Box::pin(std::future::ready(LandingRunEnd::NotStarted(
            "this engine cannot start a run on a change".to_string(),
        )))
    }

    /// [`Self::run_on_change`], resolving with the run's id and the last result of the node
    /// `change.result_of` names besides its end.
    fn run_on_change_report(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> BoxFuture<'static, LandingRunReport> {
        let end = self.run_on_change(workflow, change);
        Box::pin(async move { LandingRunReport::of_end(end.await) })
    }
}

/// The verdict of a landing check whose run of `workflow` ended as `end`: a success passes, a
/// failure fails with what the run says, and a cancelled run or one that did not start has no
/// verdict.
pub fn verdict(workflow: &str, end: LandingRunEnd) -> CheckOutcome {
    match end {
        LandingRunEnd::Succeeded => CheckOutcome::Pass,
        LandingRunEnd::Failed(detail) => {
            CheckOutcome::fail(format!("workflow {workflow} failed: {detail}"))
        }
        LandingRunEnd::Cancelled => {
            CheckOutcome::no_verdict(format!("workflow {workflow} was cancelled"))
        }
        LandingRunEnd::NotStarted(why) => {
            CheckOutcome::no_verdict(format!("workflow {workflow} did not start: {why}"))
        }
    }
}

/// A `[[landing.checks]]` entry `run = { workflow = "<name>" }`: starts that workflow on the
/// first task the change adds or redefines and passes when the run succeeds, fails when it
/// fails, and has no verdict when it is cancelled, when no run could start, or when the engine
/// is not running. Its runs start with `StartedBy::Landing`.
pub struct WorkflowCheck {
    workflow: String,
    name: String,
    /// Whose runs the check starts; `None` when no engine was running when the rules were
    /// built, so the check has no verdict.
    wiring: Option<Arc<EngineWiring>>,
}

/// The parser of the `workflow` check kind, whose checks start their runs through `wiring`.
pub fn workflow_parser(wiring: &Arc<EngineWiring>) -> CheckKindParser {
    let wiring = wiring.clone();
    Arc::new(move |value: &toml::Value| parse_workflow(Some(&wiring), value))
}

/// Parses the `workflow` value of a `run` table; the check starts its runs through `wiring`, or
/// with none, has no verdict.
pub fn parse_workflow(
    wiring: Option<&Arc<EngineWiring>>,
    value: &toml::Value,
) -> Result<Arc<dyn LandingCheck>, String> {
    let wiring = wiring.cloned();
    let workflow = value
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .ok_or("workflow must be the name of a workflow")?;
    if workflow.chars().count() > MAX_WORKFLOW_NAME || workflow.chars().any(char::is_control) {
        return Err(format!(
            "workflow must be a name of at most {MAX_WORKFLOW_NAME} characters with no control characters"
        ));
    }
    Ok(Arc::new(WorkflowCheck {
        name: format!("workflow {workflow}"),
        workflow: workflow.to_string(),
        wiring,
    }))
}

/// The task a change's workflow check runs on: the first task it adds, else the first it
/// redefines.
fn run_task(summary: &ChangeSummary) -> Option<&str> {
    summary
        .tasks_added
        .first()
        .or_else(|| summary.tasks_redefined.first())
        .map(String::as_str)
}

impl LandingCheck for WorkflowCheck {
    fn name(&self) -> &str {
        &self.name
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::BeforeQueue
    }

    /// A workflow's judgment of the change stands after a rebase over unrelated files.
    fn survives_unrelated(&self) -> bool {
        true
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let workflow = self.workflow.clone();
        let wiring = self.wiring.clone();
        let task = run_task(input.summary).map(str::to_string);
        async move {
            let Some(runs) = wiring.and_then(|wiring| wiring.landing_runs()) else {
                return CheckOutcome::no_verdict("the workflow engine is not running");
            };
            let Some(task) = task else {
                return CheckOutcome::no_verdict(format!(
                    "the change adds or redefines no task for workflow {workflow} to run on"
                ));
            };
            verdict(&workflow, runs.run(&workflow, &task).await)
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workflow_in(root: &tempfile::TempDir, name: &str) {
        let dir = root.path().join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(DEFINITION_FILE), format!("name = \"{name}\"\n")).unwrap();
    }

    #[test]
    fn the_context_layers_give_the_resolver_and_no_layers_give_none() {
        let shipped = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        workflow_in(&shipped, "ship-it");
        workflow_in(&profile, "mine");
        workflow_in(&project, "own");
        let layers = LayerDirs {
            shipped: Some(shipped.path().to_path_buf()),
            profile: Some(profile.path().to_path_buf()),
            project: Some(project.path().to_path_buf()),
        };
        let context = RuleContext::default().with_workflow_layers(layers);
        let mut given = DefinitionRuleSet::new(context.clone());
        contribute(&mut given, &context);
        assert!(given.workflow_resolves("ship-it"));
        assert!(given.workflow_resolves("mine"));
        assert!(
            !given.workflow_resolves("own"),
            "the project's own layer is left out"
        );
        assert!(given.has_check(WORKFLOW_VALID_CHECK));

        // The process-wide folders are not read: with no layers in the context the set has no
        // resolver, so every name resolves.
        let mut none = DefinitionRuleSet::default();
        contribute(&mut none, &RuleContext::default());
        assert!(!none.has_workflow_resolver());
        assert!(none.workflow_resolves("mine"));
        assert!(none.has_check(WORKFLOW_VALID_CHECK));
    }

    #[test]
    fn the_contributed_resolver_finds_a_shipped_workflow_and_not_a_profile_one() {
        let shipped = tempfile::tempdir().unwrap();
        let profile = tempfile::tempdir().unwrap();
        for (root, name) in [(&shipped, "ship-it"), (&profile, "mine")] {
            let dir = root.path().join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join(DEFINITION_FILE), format!("name = \"{name}\"\n")).unwrap();
        }
        let mut set = DefinitionRuleSet::default();
        contribute_over(
            &mut set,
            Some(shipped.path().to_path_buf()),
            &Arc::default(),
        );
        assert!(set.workflow_resolves("ship-it"));
        assert!(!set.workflow_resolves("mine"));
        assert!(set.has_check(WORKFLOW_VALID_CHECK));
        assert!(set.kind(WORKFLOW_KIND).is_some());
    }
}
