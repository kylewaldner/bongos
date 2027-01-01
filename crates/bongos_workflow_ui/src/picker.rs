//! The picker and review behind `workflow: run` (feature 20). The logic is plain data so
//! it can be tested without a window: the candidate definitions with their layers, the one the
//! todo names preselected, the review of a pick (the [`Summary`], the rows of the review list,
//! one input overridden at a time) and what Enter does: start with the overrides, or refuse while
//! an input is missing.
//!
//! Nothing here writes. Choosing another workflow than the todo's names it only in the
//! [`StartRequest`]; `task.toml` is left as it is.

use std::collections::BTreeMap;

use bongos_work::WorkStore;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::store::WorkTree;
use bongos_workflow_model::inputs::resolve_declared;
use bongos_workflow_model::layers::{self, DEFINITION_FILE, Resolved};
use bongos_workflow_model::{Definition, InputValue, LayerDirs, ValidationContext, parse};
use gpui::{AppContext as _, Context, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::actions::show_toast;
use crate::commands::{VALIDATE_TITLE, open_report};
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::definitions::{NeedsJudge, Report, check_parsed_in, definition_hash};
use bongos_workflow::engine::WorkflowEngine;
use bongos_workflow::lifecycle::{StartRequest, open_todo};
use bongos_workflow::runner_claude::AgentDefaults;
use bongos_workflow::runner_program::ProgramSettings;
use bongos_workflow::summary::{SandboxState, Summary, SummaryChoices, SummaryFacts, SummaryLines};

/// One definition the picker offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    /// `name (layer)`, with the layers it shadows.
    pub label: String,
    /// The rendered diagnostics of a definition that fails to parse or validate; choosing its row
    /// opens them instead of starting it.
    pub diagnostics: Option<String>,
}

/// The definitions of every layer, by name, each labeled with its winning layer and the lower
/// layers it shadows. A definition with an error is a row with its name and first error. A
/// dispatcher is never a row: it is not started on a task.
pub fn candidates(
    dirs: &LayerDirs,
    context: &ValidationContext,
    needs: NeedsJudge,
) -> Vec<Candidate> {
    layers::resolve(dirs)
        .resolved
        .into_iter()
        .filter_map(|resolved| {
            let mut label = format!("{} ({}", resolved.name, resolved.layer.label());
            if !resolved.overrides.is_empty() {
                let shadowed: Vec<&str> = resolved
                    .overrides
                    .iter()
                    .map(|layer| layer.label())
                    .collect();
                label.push_str(&format!(", shadows {}", shadowed.join(", ")));
            }
            label.push(')');
            let (report, definition) =
                check_parsed_in(&resolved, context.clone(), needs, |_, _| {});
            if definition.is_some_and(|definition| definition.dispatcher) {
                return None;
            }
            let diagnostics = report.first_error().map(|first| {
                label.push_str(&format!(": error: {first}"));
                let report = Report {
                    definitions: vec![report],
                    resolution_errors: Vec::new(),
                };
                report.render()
            });
            Some(Candidate {
                name: resolved.name,
                label,
                diagnostics,
            })
        })
        .collect()
}

/// The list of definitions with the todo's workflow selected first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picker {
    pub candidates: Vec<Candidate>,
    selected: usize,
}

impl Picker {
    /// A picker over `candidates` with the one named `todo_workflow` selected; the first when the
    /// todo names none or the definition is gone.
    pub fn new(candidates: Vec<Candidate>, todo_workflow: Option<&str>) -> Self {
        let selected = todo_workflow
            .and_then(|name| candidates.iter().position(|found| found.name == name))
            .unwrap_or(0);
        Self {
            candidates,
            selected,
        }
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn labels(&self) -> Vec<String> {
        self.candidates.iter().map(|c| c.label.clone()).collect()
    }

    pub fn select(&mut self, index: usize) {
        if index < self.candidates.len() {
            self.selected = index;
        }
    }

    /// The name of the selected definition.
    pub fn chosen(&self) -> Option<&str> {
        self.candidates
            .get(self.selected)
            .map(|found| found.name.as_str())
    }
}

/// The workflow the open todo (the one a run completes) of `task_id` names.
pub fn todo_workflow(tree: &WorkTree, task_id: &str) -> Option<String> {
    let task = tree.task_by_id(task_id)?;
    open_todo(task, None)?.1.workflow.clone()
}

/// A row of the review list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    Start,
    /// Flips the registered choice of this name.
    Toggle(String),
    Override(String),
}

/// What choosing a row does.
#[derive(Debug, Clone, PartialEq)]
pub enum Choice {
    Start(StartRequest),
    /// Enter is refused until these inputs have a value.
    Blocked(Vec<String>),
    /// Flip the choice of this name and show the review again.
    Toggle(String),
    /// Ask for a new value of this input, starting from `initial`.
    Ask {
        name: String,
        initial: String,
    },
}

/// A workflow chosen for a task, with the inputs overridden so far.
#[derive(Debug, Clone, PartialEq)]
pub struct Review {
    pub task_id: String,
    pub workflow: String,
    pub overrides: BTreeMap<String, InputValue>,
    /// The values the person flipped the registered choices to, by name.
    pub toggled: BTreeMap<String, bool>,
}

impl Review {
    pub fn new(task_id: impl Into<String>, workflow: impl Into<String>) -> Self {
        Self {
            task_id: task_id.into(),
            workflow: workflow.into(),
            overrides: BTreeMap::new(),
            toggled: BTreeMap::new(),
        }
    }

    /// Flips the choice `name`, which shows `current`.
    pub fn toggle(&mut self, name: &str, current: bool) {
        self.toggled.insert(name.to_string(), !current);
    }

    /// The summary of a run of the workflow on the task, with the overrides applied.
    /// `merge_method` is the merge method the task's repository declares, which
    /// `task.merge_method` shows (`squash` when it declares none), as the run would read it.
    pub fn summary(
        &self,
        dirs: &LayerDirs,
        tree: &WorkTree,
        sandbox: &SandboxState,
        agents: &AgentDefaults,
        programs: &ProgramSettings,
        merge_method: Option<&str>,
    ) -> Result<Summary, String> {
        let task = tree
            .task_by_id(&self.task_id)
            .ok_or_else(|| format!("No task {} is loaded.", self.task_id))?;
        let todo = open_todo(task, None)
            .map(|(index, _)| index)
            .ok_or("This task has no open todo for a workflow to complete.")?;
        let (resolved, definition) = self.definition(dirs)?;
        let inputs = resolve_declared(
            &definition,
            Some(task),
            tree,
            Some(todo),
            &self.overrides,
            merge_method,
        )
        .map_err(|error| error.to_string())?;
        Ok(Summary::build(
            &definition,
            resolved.layer,
            inputs,
            sandbox,
            agents,
            programs,
        ))
    }

    /// The chosen workflow's definition in `dirs`, with where it resolved.
    fn definition(&self, dirs: &LayerDirs) -> Result<(Resolved, Definition), String> {
        let resolved = layers::resolve(dirs)
            .get(&self.workflow)
            .cloned()
            .ok_or_else(|| format!("No workflow is named '{}'.", self.workflow))?;
        let file = resolved.dir.join(DEFINITION_FILE);
        let text = std::fs::read_to_string(&file)
            .map_err(|error| format!("{}: {error}", file.display()))?;
        let definition = parse(&text).map_err(|error| error.to_string())?;
        Ok((resolved, definition))
    }

    /// What the registered summary lines read of the run the review would start in the project
    /// `project_id`: the definition, its layer and the hash its attempt would record.
    pub fn facts(
        &self,
        dirs: &LayerDirs,
        project_id: Option<String>,
    ) -> Result<SummaryFacts, String> {
        let (resolved, definition) = self.definition(dirs)?;
        Ok(SummaryFacts {
            definition,
            layer: resolved.layer,
            definition_hash: definition_hash(&resolved.dir),
            project_id,
        })
    }

    /// The rows of the review list: Start, then one row per input to override.
    pub fn rows(&self, summary: &Summary) -> Vec<(Row, String)> {
        let start = if summary.can_start() {
            format!("Start the run of {}", summary.workflow)
        } else {
            let names: Vec<&str> = summary.missing().iter().map(|i| i.name.as_str()).collect();
            format!("Start (blocked, missing: {})", names.join(", "))
        };
        let mut rows = vec![(Row::Start, start)];
        for (name, choice) in &summary.choices {
            rows.push((
                Row::Toggle(name.clone()),
                format!("Change {}", choice.line()),
            ));
        }
        for input in &summary.inputs {
            let value = match &input.value {
                Some(value) => value
                    .to_text()
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
                None => "(no value)".to_string(),
            };
            rows.push((
                Row::Override(input.name.clone()),
                format!(
                    "Override input {}: {value} [from {}]",
                    input.name, input.source
                ),
            ));
        }
        rows
    }

    /// The row highlighted first: the first missing input, else Start.
    pub fn first_row(&self, summary: &Summary) -> usize {
        summary
            .inputs
            .iter()
            .position(|input| input.missing)
            .map_or(0, |position| position + 1 + summary.choices.len())
    }

    /// What choosing `row` does.
    pub fn choose(&self, row: &Row, summary: &Summary) -> Choice {
        match row {
            Row::Start => {
                if summary.can_start() {
                    Choice::Start(self.request())
                } else {
                    Choice::Blocked(summary.missing().iter().map(|i| i.name.clone()).collect())
                }
            }
            Row::Toggle(name) => Choice::Toggle(name.clone()),
            Row::Override(name) => Choice::Ask {
                name: name.clone(),
                initial: summary
                    .inputs
                    .iter()
                    .find(|input| &input.name == name)
                    .and_then(|input| input.value.as_ref())
                    .map(InputValue::to_text)
                    .unwrap_or_default(),
            },
        }
    }

    /// Overrides input `name` with `text`; an empty text drops the override.
    pub fn set_override(&mut self, name: &str, text: &str) {
        if text.trim().is_empty() {
            self.overrides.remove(name);
        } else {
            self.overrides
                .insert(name.to_string(), InputValue::Text(text.trim().to_string()));
        }
    }

    /// The request that starts the run: the chosen workflow and the overrides, on the task's
    /// current todo. Nothing is written to the task.
    pub fn request(&self) -> StartRequest {
        StartRequest {
            workflow: Some(self.workflow.clone()),
            overrides: self.overrides.clone(),
            ..StartRequest::new(self.task_id.clone())
        }
    }
}

/// The title of the buffer holding the summary of a run.
pub const SUMMARY_TITLE: &str = "Workflow run summary";

/// `workflow: run` on `task_id`: the picker of definitions with the todo's workflow selected,
/// then the review of the pick.
pub(crate) fn run_picker(
    engine: WorkflowEngine,
    task_id: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        show_toast(
            workspace,
            "The task tree is not loaded yet.".to_string(),
            cx,
        );
        return;
    };
    let task_dirs = match engine.dirs_for(tree.task_by_id(&task_id), cx) {
        Ok(task_dirs) => task_dirs,
        Err(refusal) => {
            show_toast(workspace, refusal.to_string(), cx);
            return;
        }
    };
    let context = WorkflowsSettings::get_global(cx)
        .validation_context(&bongos_workflow::extensions::EngineExtensions::read(cx).wiring);
    let picker = Picker::new(
        candidates(&task_dirs.dirs, &context, engine.needs_judge()),
        todo_workflow(&tree, &task_id).as_deref(),
    );
    if picker.candidates.is_empty() {
        show_toast(
            workspace,
            "No workflows are defined (workflow: new)".to_string(),
            cx,
        );
        return;
    }
    engine.refresh_mcp(cx).detach();
    let choices: Vec<(String, Option<String>)> = picker
        .candidates
        .iter()
        .map(|found| (found.name.clone(), found.diagnostics.clone()))
        .collect();
    bongos_work::pick(
        workspace,
        "Run workflow",
        picker.labels(),
        picker.selected(),
        Box::new(move |index, workspace, window, cx| {
            let Some((name, diagnostics)) = choices.get(index).cloned() else {
                return;
            };
            if let Some(diagnostics) = diagnostics {
                open_report(
                    VALIDATE_TITLE.to_string(),
                    diagnostics,
                    workspace,
                    window,
                    cx,
                );
                return;
            }
            probe_then_review(engine, Review::new(task_id, name), true, window, cx);
        }),
        window,
        cx,
    );
}

/// The sandbox state of this machine, probed with the narrowest policy a program runs under.
fn probe_sandbox(cwd: std::path::PathBuf) -> SandboxState {
    use sandbox::{GitSandboxPolicy, SandboxFsPolicy, SandboxNetPolicy, SandboxPolicy};
    let policy = SandboxPolicy {
        fs: SandboxFsPolicy::Restricted {
            writable_paths: Vec::new(),
        },
        network: SandboxNetPolicy::Blocked,
        git: GitSandboxPolicy::default(),
        read_only_masks: Vec::new(),
    };
    match bongos_workflow::runner_program::os_sandbox_probe()(&policy, &cwd) {
        Ok(()) => SandboxState::Sandboxed,
        Err(reason) => SandboxState::NotSandboxed(reason),
    }
}

fn probe_then_review(
    engine: WorkflowEngine,
    review: Review,
    show_summary: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("/"));
    let probe = cx.background_spawn(async move { probe_sandbox(cwd) });
    // One MCP discovery (capped at `mcp::LIST_TIMEOUT`) before the summary, so a server the
    // definition allows but the CLI lacks is named by the start that follows.
    let discovery = engine.refresh_mcp(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let sandbox = probe.await;
        discovery.await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                review_step(engine, review, sandbox, show_summary, workspace, window, cx)
            })
            .ok();
    })
    .detach();
}

/// Shows the summary (the first time) and the review list; each row does what [`Review::choose`]
/// says, and an override comes back here with the summary read again.
fn review_step(
    engine: WorkflowEngine,
    review: Review,
    sandbox: SandboxState,
    show_summary: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot()) else {
        show_toast(
            workspace,
            "The task tree is not loaded yet.".to_string(),
            cx,
        );
        return;
    };
    let programs = WorkflowsSettings::get_global(cx).programs.clone();
    let task_dirs = match engine.dirs_for(tree.task_by_id(&review.task_id), cx) {
        Ok(task_dirs) => task_dirs,
        Err(refusal) => {
            show_toast(workspace, refusal.to_string(), cx);
            return;
        }
    };
    // The merge method the task's repository declares, as the run's `task.merge_method` reads it.
    let merge_method = bongos_workflow::engine::declared_merge_method(&tree, &review.task_id, cx);
    let mut summary = match review.summary(
        &task_dirs.dirs,
        &tree,
        &sandbox,
        &AgentDefaults::default(),
        &programs,
        merge_method.as_deref(),
    ) {
        Ok(summary) => summary,
        Err(message) => {
            show_toast(workspace, message, cx);
            return;
        }
    };
    let project_id = task_dirs
        .repo
        .as_ref()
        .map(|repo| repo.location().id.clone());
    let facts = review.facts(&task_dirs.dirs, project_id).ok();
    if let Some(facts) = &facts {
        summary.notes = SummaryLines::lines(facts, cx);
    }
    summary.choices = SummaryChoices::read(
        task_dirs
            .repo
            .as_ref()
            .map(|repo| repo.location().id.as_str()),
        &review.toggled,
        cx,
    );
    if show_summary {
        open_report(
            SUMMARY_TITLE.to_string(),
            summary.text(),
            workspace,
            window,
            cx,
        );
    }
    let rows = review.rows(&summary);
    let labels: Vec<String> = rows.iter().map(|(_, label)| label.clone()).collect();
    let first = review.first_row(&summary);
    bongos_work::pick(
        workspace,
        format!("Run {}", summary.workflow),
        labels,
        first,
        Box::new(move |index, workspace, window, cx| {
            let Some((row, _)) = rows.get(index) else {
                return;
            };
            match review.choose(row, &summary) {
                Choice::Start(mut request) => {
                    SummaryChoices::apply(&review.toggled, &mut request, cx);
                    // Enter on Start, in this action's window: the person saw the summary's lines.
                    if let Some(facts) = &facts {
                        for line in SummaryLines::all(cx) {
                            let ctx =
                                WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
                            line.confirm(facts, &ctx, cx);
                        }
                    }
                    start(&engine, request, workspace, cx)
                }
                Choice::Toggle(name) => {
                    let mut review = review;
                    let current = summary
                        .choices
                        .iter()
                        .find(|(known, _)| *known == name)
                        .is_some_and(|(_, choice)| choice.value);
                    review.toggle(&name, current);
                    review_step(engine, review, sandbox, false, workspace, window, cx);
                }
                Choice::Blocked(names) => {
                    show_toast(
                        workspace,
                        format!("Supply the missing input to start: {}", names.join(", ")),
                        cx,
                    );
                    review_step(engine, review, sandbox, false, workspace, window, cx);
                }
                Choice::Ask { name, initial } => {
                    let title = format!("Value of input {name}");
                    bongos_work::ask(
                        workspace,
                        title,
                        &initial,
                        true,
                        Box::new(move |text, workspace, window, cx| {
                            let mut review = review;
                            review.set_override(&name, &text);
                            review_step(engine, review, sandbox, false, workspace, window, cx);
                        }),
                        window,
                        cx,
                    );
                }
            }
        }),
        window,
        cx,
    );
}

fn start(
    engine: &WorkflowEngine,
    request: StartRequest,
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) {
    let run = match engine.start(request, cx) {
        Ok(run) => run,
        Err(refusal) => {
            show_toast(workspace, refusal.to_string(), cx);
            return;
        }
    };
    // The toast says how the start settled: a start held for its preflight answers once the
    // preflight did.
    let started = engine.started(&run);
    cx.spawn(async move |workspace, cx| {
        let message = start_toast(started.await);
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
            .ok();
    })
    .detach();
}

/// The start toast's text for how a start settled.
pub(crate) fn start_toast(outcome: Result<bongos_workflow::StartOutcome, String>) -> String {
    match outcome {
        Ok(bongos_workflow::StartOutcome::Started) => "Workflow run started".to_string(),
        Ok(bongos_workflow::StartOutcome::Waiting(text)) => text,
        Err(refusal) => refusal,
    }
}
