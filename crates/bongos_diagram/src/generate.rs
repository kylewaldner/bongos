//! Generating a diagram from code and regenerating it: `diagram: generate` starts the shipped
//! workflow `diagram code` on the selection (or the file at point), `diagram: regenerate` starts
//! it again with the prompt and scope the open diagram was made from. When a run succeeds the
//! draft it delivered is checked, laid out and merged into the diagram of the same slug (so the
//! notes, pins and collapsed state of boxes that are still there are kept), written atomically and
//! opened. Anything that goes wrong shows its reasons and leaves the files as they were.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use bongos_diagram_model::draft::{DEFAULT_MAX_BOXES, parse_draft, validate};
use bongos_diagram_model::merge::merge;
use bongos_diagram_model::{Diagram, DiagramMeta, GeneratedFrom, parse, render};
use bongos_work_model::files::write_atomic_checked;
use bongos_workflow::{RunId, RunStatus, StartRequest, WorkflowEngine, WorkflowEvent};
use bongos_workflow_model::InputValue;
use editor::Editor;
use gpui::{AnyWindowHandle, App, Context, Global, WeakEntity, Window};
use serde_json::Value;
use settings::Settings as _;
use workspace::Workspace;

use crate::actions::show_toast;
use crate::open::{self, Listed};
use crate::store::DiagramStore;
use crate::store::disk::{self, WRITE_RETRIES};

/// The name of the shipped workflow that drafts a diagram.
pub const WORKFLOW: &str = "diagram code";

/// The request a generation starts with, and the one `C-u` offers to change.
pub const DEFAULT_PROMPT: &str = "Diagram the async flow of the selection";

/// The toast when the task has no code to read.
pub const NO_CODE_ROOT_MESSAGE: &str = "The task has no code folder to diagram";

/// The toast when there is no file to take a scope from.
pub const NO_SCOPE_MESSAGE: &str = "Open a file or select code to diagram";

/// The toast of `diagram: regenerate` for a diagram that does not know where it came from.
pub const NO_ORIGIN_MESSAGE: &str = "This diagram was not generated, so it cannot be regenerated";

/// The key of the scope in the diagram's `generatedFrom` extension data.
pub const SCOPE_KEY: &str = "scope";

/// One generation: what to draw, for which task, into which diagram.
#[derive(Clone, Debug, PartialEq)]
pub struct Generation {
    pub task_id: String,
    pub task_dir: PathBuf,
    /// The task's code root; code paths are relative to it.
    pub root: PathBuf,
    pub slug: String,
    pub prompt: String,
    /// `path:start-end`, a path or a symbol.
    pub scope: String,
}

/// The diagram slug for a scope: lowercase letters, digits and `-`.
pub fn slug_for(scope: &str) -> String {
    let mut slug = String::from("diagram");
    let mut pending_dash = true;
    for ch in scope.chars() {
        if ch.is_ascii_alphanumeric() {
            if std::mem::take(&mut pending_dash) {
                slug.push('-');
            }
            slug.push(ch.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
        if slug.len() >= 48 {
            break;
        }
    }
    slug
}

/// The scope of a selection: `path:start-end` with 1-based lines. A selection ending at the start
/// of a line does not include that line.
pub fn selection_scope(path: &str, start_row: u32, end_row: u32, end_column: u32) -> String {
    let last = if end_column == 0 && end_row > start_row {
        end_row - 1
    } else {
        end_row
    };
    format!("{path}:{}-{}", start_row + 1, last + 1)
}

/// The prompt a generation asks for: the default, or what the person typed.
pub fn prompt_for(prefix: bool) -> PromptPlan {
    PromptPlan {
        ask: prefix,
        initial: DEFAULT_PROMPT.to_string(),
    }
}

/// Whether to ask for the prompt (`C-u`) and what the line starts with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PromptPlan {
    pub ask: bool,
    pub initial: String,
}

/// The newest draft of `slug` in `task_dir`: `diagram-draft-<slug>.json`, or the highest
/// `diagram-draft-<slug>-<n>.json` when the name was taken.
pub fn find_draft(task_dir: &Path, slug: &str) -> Option<PathBuf> {
    let base = format!("diagram-draft-{slug}");
    let mut best: Option<(u32, PathBuf)> = None;
    for entry in std::fs::read_dir(task_dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".json") else {
            continue;
        };
        let number = if stem == base {
            1
        } else if let Some(n) = stem
            .strip_prefix(&base)
            .and_then(|rest| rest.strip_prefix('-'))
            .and_then(|n| n.parse::<u32>().ok())
        {
            n
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(known, _)| number > *known) {
            best = Some((number, entry.path()));
        }
    }
    best.map(|(_, path)| path)
}

#[derive(Debug)]
struct Changed;

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the diagram changed")
    }
}

impl std::error::Error for Changed {}

/// Merges `new` into the diagram at `path` (if any) and writes the result atomically. The file is
/// read again just before the write; when it changed in between, the merge is done again on the
/// newest file. Nothing is written on an error.
fn write_merged(path: &Path, new: &Diagram) -> Result<Diagram, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("could not make {}: {error}", dir.display()))?;
    }
    for _ in 0..=WRITE_RETRIES {
        let fresh = disk::read_optional(path)
            .map_err(|error| format!("could not read {}: {error}", path.display()))?;
        let merged = match &fresh {
            Some(bytes) => {
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| format!("{}: the file is not UTF-8 text", path.display()))?;
                let old =
                    parse(&path.to_string_lossy(), text).map_err(|error| error.to_string())?;
                merge(&old, new).0
            }
            None => new.clone(),
        };
        let bytes = render(&merged);
        let result = write_atomic_checked(path, bytes.as_bytes(), || {
            match disk::read_optional(path)? {
                now if now == fresh => Ok(()),
                _ => Err(io::Error::other(Changed)),
            }
        });
        match result {
            Ok(()) => return Ok(merged),
            Err(error) if error.get_ref().is_some_and(|inner| inner.is::<Changed>()) => {}
            Err(error) => return Err(format!("could not write {}: {error}", path.display())),
        }
    }
    Err("The diagram kept changing while bongos tried to write it".to_string())
}

/// Turns the draft text a run delivered into the diagram of `generation`: checks it, lays it out,
/// merges it into the diagram already there and writes it. The reasons of a failure come back as
/// lines; nothing is written then.
pub fn complete(
    generation: &Generation,
    run: &str,
    draft_text: &str,
) -> Result<Diagram, Vec<String>> {
    let lines = |errors: Vec<bongos_diagram_model::draft::DraftError>| {
        errors.iter().map(ToString::to_string).collect::<Vec<_>>()
    };
    let draft = parse_draft(draft_text).map_err(lines)?;
    let mut diagram = validate(&draft, &generation.root, None, DEFAULT_MAX_BOXES).map_err(lines)?;
    let mut generated = GeneratedFrom {
        workflow: Some(WORKFLOW.to_string()),
        run: Some(run.to_string()),
        prompt: Some(generation.prompt.clone()),
        ..GeneratedFrom::default()
    };
    generated.extra.insert(
        SCOPE_KEY.to_string(),
        Value::String(generation.scope.clone()),
    );
    diagram
        .bongos
        .get_or_insert_with(DiagramMeta::default)
        .generated_from = Some(generated);
    crate::layout_run::apply(&mut diagram).map_err(|error| vec![error.to_string()])?;
    let path = disk::canvas_path(&generation.task_dir, &generation.slug);
    write_merged(&path, &diagram).map_err(|error| vec![error])
}

/// The prompt and scope a diagram was generated from.
pub fn origin_of(diagram: &Diagram) -> Option<(String, String)> {
    let generated = diagram.bongos.as_ref()?.generated_from.as_ref()?;
    let prompt = generated.prompt.clone()?;
    let scope = generated.extra.get(SCOPE_KEY)?.as_str()?.to_string();
    Some((prompt, scope))
}

/// What a running generation needs when its run ends.
struct Job {
    generation: Generation,
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
}

#[derive(Default)]
struct Pending(HashMap<RunId, Job>);

impl Global for Pending {}

/// The text a person reads for a refused start.
fn refusal_text(message: &str, fix: &str) -> String {
    if fix.is_empty() {
        message.to_string()
    } else {
        format!("{message} {fix}")
    }
}

/// The error toast for `reasons`.
pub fn failure_text(reasons: &[String]) -> String {
    format!("Diagram not generated: {}", reasons.join("; "))
}

/// Starts the run of `generation`; the answer is the toast to show.
fn start_run(
    generation: Generation,
    window: AnyWindowHandle,
    workspace: WeakEntity<Workspace>,
    cx: &mut App,
) -> String {
    let Some(engine) = WorkflowEngine::ensure(cx) else {
        return "Workflows are off".to_string();
    };
    let mut request = StartRequest::new(generation.task_id.clone());
    request.workflow = Some(WORKFLOW.to_string());
    for (name, value) in [
        ("request", generation.prompt.clone()),
        ("scope", generation.scope.clone()),
        ("slug", generation.slug.clone()),
    ] {
        request
            .overrides
            .insert(name.to_string(), InputValue::Text(value));
    }
    match engine.start(request, cx) {
        Ok(run) => {
            let message = format!("Generating diagram {}", generation.slug);
            cx.default_global::<Pending>().0.insert(
                run,
                Job {
                    generation,
                    window,
                    workspace,
                },
            );
            message
        }
        Err(refusal) => refusal_text(&refusal.message, &refusal.fix),
    }
}

fn failed_text(run: &str, cx: &App) -> String {
    cx.try_global::<WorkflowEngine>()
        .and_then(|engine| engine.lifecycle().state(run))
        .and_then(|state| state.ended)
        .and_then(|(_, failure)| failure)
        .map(|failure| failure.detail)
        .filter(|detail| !detail.is_empty())
        .unwrap_or_else(|| "the run did not finish".to_string())
}

/// Hears a workflow event: the end of a run of a pending generation.
pub fn on_event(event: &WorkflowEvent, cx: &mut App) {
    let WorkflowEvent::Changed { run, state, .. } = event;
    if !matches!(
        state,
        RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled
    ) {
        return;
    }
    let Some(job) = cx
        .try_global::<Pending>()
        .is_some()
        .then(|| cx.global_mut::<Pending>().0.remove(run))
        .flatten()
    else {
        return;
    };
    let outcome: Result<Diagram, Vec<String>> = match state {
        RunStatus::Succeeded => finish(&job.generation, run),
        RunStatus::Cancelled => Err(vec!["the run was cancelled".to_string()]),
        _ => Err(vec![failed_text(run, cx)]),
    };
    let Job {
        generation,
        window,
        workspace,
    } = job;
    window
        .update(cx, move |_, window, cx| {
            workspace
                .update(cx, |workspace, cx| match outcome {
                    Ok(_) => open_generated(workspace, &generation, window, cx),
                    Err(reasons) => show_toast(workspace, failure_text(&reasons), cx),
                })
                .ok();
        })
        .ok();
}

fn finish(generation: &Generation, run: &str) -> Result<Diagram, Vec<String>> {
    let path = find_draft(&generation.task_dir, &generation.slug)
        .ok_or_else(|| vec!["the run delivered no draft".to_string()])?;
    let text = std::fs::read_to_string(&path)
        .map_err(|error| vec![format!("could not read the draft: {error}")])?;
    complete(generation, run, &text)
}

fn open_generated(
    workspace: &mut Workspace,
    generation: &Generation,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let fs = workspace.project().read(cx).fs().clone();
    let store = DiagramStore::install(fs, cx);
    store
        .update(cx, |store, cx| {
            store.open_task(&generation.task_dir, cx);
            store.reload(&generation.task_dir, cx)
        })
        .detach();
    let path = disk::canvas_path(&generation.task_dir, &generation.slug);
    let summary = disk::summarize(&generation.slug, path, b"{}", None);
    let listed = Listed {
        task_id: generation.task_id.clone(),
        task_dir: generation.task_dir.clone(),
        summary,
    };
    open::open_tab(workspace, &listed, window, cx);
}

/// The code root of the task `id`, or `None`.
fn root_of(id: &str, cx: &App) -> Option<PathBuf> {
    let tree = bongos_work::WorkStore::global(cx)?.read(cx).snapshot()?;
    let repositories = bongos_work::WorkSettings::get_global(cx)
        .repositories
        .clone();
    bongos_work::code_root(&tree, id, &repositories)
}

/// The scope at point: the selection as `path:start-end`, else the file.
fn scope_at_point(workspace: &Workspace, root: &Path, cx: &mut App) -> Option<String> {
    let editor = workspace.active_item_as::<Editor>(cx)?;
    editor.update(cx, |editor, cx| {
        let absolute = editor.target_file_abs_path(cx)?;
        let relative = absolute
            .strip_prefix(root)
            .ok()?
            .to_string_lossy()
            .into_owned();
        let selection = editor
            .selections
            .newest::<text::Point>(&editor.display_snapshot(cx));
        if selection.is_empty() {
            return Some(relative);
        }
        Some(selection_scope(
            &relative,
            selection.start.row,
            selection.end.row,
            selection.end.column,
        ))
    })
}

fn begin(
    workspace: &mut Workspace,
    generation: Generation,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let handle = window.window_handle();
    let message = start_run(generation, handle, cx.entity().downgrade(), cx);
    show_toast(workspace, message, cx);
}

/// `diagram: generate`: draws the selection, or the file at point. `C-u` asks for the request
/// first, starting from the default one.
pub fn generate(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let plan = prompt_for(bongos_emacs::prefix_arg::take(window, cx).is_some());
    let Some((task_id, task_dir)) = open::current_task(cx) else {
        show_toast(workspace, open::NO_TASK_MESSAGE.to_string(), cx);
        return;
    };
    let Some(root) = root_of(&task_id, cx) else {
        show_toast(workspace, NO_CODE_ROOT_MESSAGE.to_string(), cx);
        return;
    };
    let Some(scope) = scope_at_point(workspace, &root, cx) else {
        show_toast(workspace, NO_SCOPE_MESSAGE.to_string(), cx);
        return;
    };
    let generation = Generation {
        task_id,
        task_dir,
        root,
        slug: slug_for(&scope),
        prompt: plan.initial.clone(),
        scope,
    };
    if plan.ask {
        bongos_work::ask(
            workspace,
            "Diagram",
            &plan.initial,
            false,
            Box::new(move |prompt, workspace, window, cx| {
                begin(
                    workspace,
                    Generation {
                        prompt,
                        ..generation
                    },
                    window,
                    cx,
                );
            }),
            window,
            cx,
        );
    } else {
        begin(workspace, generation, window, cx);
    }
}

/// `diagram: regenerate`: draws the open diagram again from its stored prompt and scope.
pub fn regenerate(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(active) = DiagramStore::global(cx).and_then(|store| store.read(cx).active().cloned())
    else {
        show_toast(
            workspace,
            crate::actions::NO_DIAGRAM_MESSAGE.to_string(),
            cx,
        );
        return;
    };
    let path = disk::canvas_path(&active.task_dir, &active.slug);
    let origin = disk::load(&path)
        .ok()
        .flatten()
        .and_then(|diagram| origin_of(&diagram));
    let Some((prompt, scope)) = origin else {
        show_toast(workspace, NO_ORIGIN_MESSAGE.to_string(), cx);
        return;
    };
    let Some(root) = root_of(&active.task_id, cx) else {
        show_toast(workspace, NO_CODE_ROOT_MESSAGE.to_string(), cx);
        return;
    };
    let generation = Generation {
        task_id: active.task_id,
        task_dir: active.task_dir,
        root,
        slug: active.slug,
        prompt,
        scope,
    };
    begin(workspace, generation, window, cx);
}

/// Registers this part of diagrams: hears the end of the runs it started.
pub fn register(cx: &mut App) {
    WorkflowEngine::observe(cx, on_event);
}

#[cfg(test)]
#[path = "generate_tests.rs"]
mod tests;
