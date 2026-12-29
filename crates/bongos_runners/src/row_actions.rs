//! Acting on the row at point: each key calls the command that already does it (the run view,
//! the task focus, the browser, the cancel of a run, the hosted sync). The mode writes nothing
//! itself; the called command asks its own questions, owns its writes and reports its own
//! failures. The row's run is captured when the key is pressed, so a redraw after it does not
//! change what the command acts on. Every action is a no-op while `runners.enabled` is false.

use std::rc::Rc;

use bongos_runners_model::{ChartRun, NO_TASK_GROUP, RowKey, RunKey, RunSystem};
use bongos_workflow_ui::workflow;
use chrono::{DateTime, Utc};
use gpui::{
    Action, App, Context, Div, Focusable as _, Global, InteractiveElement as _, Window, actions,
};
use multi_buffer::ToPoint as _;
use workspace::Workspace;

use crate::RunnersSettings;
use crate::navigation::guarded;
use crate::view::RunnersView;

actions!(
    runners,
    [
        /// Opens the run at point: its run view, or the record of a hosted run; on a group
        /// heading, folds or opens the group.
        OpenRun,
        /// Focuses the task of the row at point.
        JumpToTask,
        /// Opens the hosted run at point on GitHub.
        OpenInBrowser,
        /// Cancels the run at point, through the command that cancels it from its own view.
        CancelRun,
        /// Syncs the project's hosted lanes, when it has any, and redraws.
        Refresh,
    ]
);

/// What a run action says on a heading or the header.
pub const NO_RUN_AT_POINT: &str = "no run at point";
/// What `b` says on a run with no GitHub run.
pub const NO_HOSTED_RUN: &str = "no hosted run for this row";
/// What `t` says on a row of no task.
pub const NO_TASK_AT_POINT: &str = "no task at point";
/// The last line of the record of a hosted run.
pub const LOG_ON_GITHUB: &str = "its log is on GitHub: b opens it";

/// The run a runners key captured, answered to the run commands it dispatches.
#[derive(Default)]
pub(crate) struct CapturedRun(pub(crate) Option<String>);

impl Global for CapturedRun {}

type FocusTask = Rc<dyn Fn(&str, &mut Workspace, &mut Window, &mut Context<Workspace>)>;

/// How `t` focuses a task; tests install their own.
struct FocusTaskHook(FocusTask);

impl Global for FocusTaskHook {}

/// Makes `focus` the way `t` focuses a task, in place of `bongos_work::focus_task`.
#[cfg(test)]
pub(crate) fn set_focus_task_hook(
    focus: impl Fn(&str, &mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
    cx: &mut App,
) {
    cx.set_global(FocusTaskHook(Rc::new(focus)));
}

/// Installs the run-at-point and task-at-point providers: the run commands take the captured
/// run of a runners key, else the local run at point of a focused runners view; the task
/// commands take the task of its row at point.
pub(crate) fn init(cx: &mut App) {
    bongos_workflow_ui::set_run_at_point_provider(run_at_point, cx);
    bongos_work::set_task_at_point_provider(cx, Rc::new(task_at_point));
}

/// The runners view in front of `workspace` while it has focus.
fn focused_view(
    workspace: &Workspace,
    window: &Window,
    cx: &App,
) -> Option<gpui::Entity<RunnersView>> {
    workspace
        .active_item_as::<RunnersView>(cx)
        .filter(|view| view.focus_handle(cx).contains_focused(window, cx))
}

/// The key of the row point is on in `view`.
fn key_at_point(view: &RunnersView, cx: &App) -> Option<RowKey> {
    let editor = view.editor().read(cx);
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let line = editor
        .selections
        .newest_anchor()
        .head()
        .to_point(&snapshot)
        .row as usize;
    view.model()
        .read(cx)
        .page()
        .keys
        .get(line)
        .cloned()
        .flatten()
}

/// The run-at-point provider of the workflow commands.
pub(crate) fn run_at_point(workspace: &Workspace, window: &Window, cx: &App) -> Option<String> {
    if let Some(run) = cx.try_global::<CapturedRun>().and_then(|run| run.0.clone()) {
        return Some(run);
    }
    if !RunnersSettings::enabled(cx) {
        return None;
    }
    let view = focused_view(workspace, window, cx)?;
    let view = view.read(cx);
    let key = key_at_point(view, cx)?;
    let model = view.model().read(cx);
    let run = model.run_of(&key)?;
    local_run_id(run, &**model.source(), cx)
}

/// The task-at-point provider of the task commands.
pub(crate) fn task_at_point(workspace: &Workspace, window: &Window, cx: &App) -> Option<String> {
    if !RunnersSettings::enabled(cx) {
        return None;
    }
    let view = focused_view(workspace, window, cx)?;
    let key = key_at_point(view.read(cx), cx)?;
    (key.task != NO_TASK_GROUP).then_some(key.task)
}

/// The id of `run` in the local workflow engine: a local run's own, or a hosted run's when this
/// process's lifecycle knows it.
fn local_run_id(run: &ChartRun, source: &dyn crate::RunnersSource, cx: &App) -> Option<String> {
    match (&run.system, &run.key) {
        (RunSystem::Local, RunKey::Local(id)) => Some(id.clone()),
        (RunSystem::Local, _) => run.run_id.clone(),
        _ => run
            .run_id
            .clone()
            .filter(|id| source.run_status(id, cx).is_some()),
    }
}

/// The GitHub run id of a hosted run: the number after `/runs/` in its URL, else the run id of
/// its engine when that is a number.
fn github_run_id(run: &ChartRun) -> Option<String> {
    let from_url = run.run_url.as_deref().and_then(|url| {
        let (_, after) = url.split_once("/runs/")?;
        let id: String = after.chars().take_while(char::is_ascii_digit).collect();
        (!id.is_empty()).then_some(id)
    });
    from_url.or_else(|| match &run.key {
        RunKey::Engine { run, .. } if run.parse::<u64>().is_ok() => Some(run.clone()),
        _ => None,
    })
}

fn time_of(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms).map_or_else(String::new, |time| time.to_rfc3339())
}

/// The record of a hosted run with no local record: the row's line, the run's facts and its
/// mirrored ledger row, then where its log is.
fn hosted_record(line: &str, run: &ChartRun, ledger: Option<String>) -> String {
    let mut lines = vec![line.trim_end().to_string(), String::new()];
    lines.push(format!("lane: {}", run.lane));
    if let Some(engine) = &run.engine {
        lines.push(format!("engine: {engine}"));
    }
    if let Some(task) = &run.task {
        lines.push(format!("task: {task}"));
    }
    if let Some(step) = &run.step {
        lines.push(format!("step: {step}"));
    }
    lines.push(format!("state: {}", run.state.tag()));
    lines.push(format!("started: {}", time_of(run.start)));
    if let Some(end) = run.end {
        lines.push(format!("ended: {}", time_of(end)));
    }
    if let Some(id) = &run.run_id {
        lines.push(format!("run id: {id}"));
    }
    if let Some(url) = &run.run_url {
        lines.push(format!("run: {url}"));
    }
    if let Some(ledger) = ledger {
        lines.push(format!("ledger: {ledger}"));
    }
    lines.push(String::new());
    lines.push(LOG_ON_GITHUB.to_string());
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// What point was on when a key was pressed.
enum AtPoint {
    /// The header, the axis or a line past the rows.
    Nothing,
    /// A group heading (or its folded summary) of `task`.
    Heading { task: String },
    /// A run row.
    Run {
        task: String,
        run: ChartRun,
        line: String,
    },
}

/// Dispatches the workflow command `action` on `run`: the run-at-point provider answers `run`
/// while the command runs.
fn dispatch_on_run(action: Box<dyn Action>, run: String, window: &mut Window, cx: &mut App) {
    cx.set_global(CapturedRun(Some(run)));
    // The dispatch is deferred; the capture is cleared after it.
    window.dispatch_action(action, cx);
    cx.defer(|cx| cx.set_global(CapturedRun(None)));
}

/// Runs `then` on the workspace of `window`, after the current update.
fn on_workspace(
    window: &mut Window,
    cx: &mut Context<RunnersView>,
    then: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let Some(workspace) = Workspace::for_window(window, cx) else {
        return;
    };
    window.defer(cx, move |window, cx| {
        workspace.update(cx, |workspace, cx| then(workspace, window, cx));
    });
}

impl RunnersView {
    /// What point is on, read now.
    fn at_point(&self, cx: &mut Context<Self>) -> AtPoint {
        let line = self.point_line(cx);
        let model = self.model().read(cx);
        let page = model.page();
        let Some(key) = page.keys.get(line).cloned().flatten() else {
            return AtPoint::Nothing;
        };
        if key.run.is_none() {
            return AtPoint::Heading { task: key.task };
        }
        match model.run_of(&key) {
            Some(run) => AtPoint::Run {
                task: key.task.clone(),
                run: run.clone(),
                line: page.lines.get(line).cloned().unwrap_or_default(),
            },
            None => AtPoint::Nothing,
        }
    }

    fn open_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.at_point(cx) {
            AtPoint::Nothing => bongos_minibuffer::message(window, cx, NO_RUN_AT_POINT),
            AtPoint::Heading { .. } => self.toggle_group(cx),
            AtPoint::Run { run, line, .. } => {
                let local = local_run_id(&run, &**self.model().read(cx).source(), cx);
                if let Some(id) = local {
                    dispatch_on_run(workflow::ShowRun.boxed_clone(), id, window, cx);
                    return;
                }
                let ledger = run.run_url.as_ref().and_then(|url| {
                    self.model()
                        .read(cx)
                        .ledger_rows()
                        .iter()
                        .find(|row| row.run_url == *url)
                        .and_then(|row| serde_json::to_string(row).ok())
                });
                let title = format!(
                    "hosted run {}",
                    github_run_id(&run).unwrap_or(run.lane.clone())
                );
                let text = hosted_record(&line, &run, ledger);
                on_workspace(window, cx, move |workspace, window, cx| {
                    bongos_lanes_ui::open_text_buffer(title, text, workspace, window, cx)
                });
            }
        }
    }

    fn jump_to_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let task = match self.at_point(cx) {
            AtPoint::Nothing => None,
            AtPoint::Heading { task } | AtPoint::Run { task, .. } => Some(task),
        };
        let Some(task) = task.filter(|task| task != NO_TASK_GROUP) else {
            bongos_minibuffer::message(window, cx, NO_TASK_AT_POINT);
            return;
        };
        let focus = cx.try_global::<FocusTaskHook>().map(|hook| hook.0.clone());
        on_workspace(window, cx, move |workspace, window, cx| match focus {
            Some(focus) => focus(&task, workspace, window, cx),
            None => bongos_work::focus_task(&task, workspace, window, cx),
        });
    }

    fn open_in_browser(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.at_point(cx) {
            AtPoint::Run { run, .. } => match run.run_url {
                Some(url) if !url.is_empty() => cx.open_url(&url),
                _ => bongos_minibuffer::message(window, cx, NO_HOSTED_RUN),
            },
            _ => bongos_minibuffer::message(window, cx, NO_RUN_AT_POINT),
        }
    }

    fn cancel_run(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let AtPoint::Run { run, .. } = self.at_point(cx) else {
            bongos_minibuffer::message(window, cx, NO_RUN_AT_POINT);
            return;
        };
        let model = self.model().read(cx);
        if run.system == RunSystem::Local {
            match local_run_id(&run, &**model.source(), cx) {
                Some(id) => dispatch_on_run(workflow::Cancel.boxed_clone(), id, window, cx),
                None => bongos_minibuffer::message(window, cx, NO_RUN_AT_POINT),
            }
            return;
        }
        let (repo, slug) = (model.source().repo(), model.slug().to_string());
        let Some(repo) = repo else {
            bongos_minibuffer::message(window, cx, crate::not_open_message(&slug));
            return;
        };
        let Some(selected) = github_run_id(&run) else {
            bongos_minibuffer::message(window, cx, NO_HOSTED_RUN);
            return;
        };
        on_workspace(window, cx, move |workspace, window, cx| {
            bongos_hosted_ui::actions::cancel_run_for(repo, Some(selected), workspace, window, cx)
        });
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let model = self.model().clone();
        let hosted = !model.read(cx).header().authority_local;
        if hosted && let Some(repo) = model.read(cx).source().repo() {
            on_workspace(window, cx, move |workspace, window, cx| {
                bongos_hosted_ui::actions::refresh_for(repo, workspace, window, cx)
            });
        }
        // The model tells every view the old page, this one included: after this update. The
        // sync's published hosted view redraws again when it lands, and so does the read of the
        // remote ledgers (a project that keeps none reads nothing).
        cx.defer(move |cx| {
            model.update(cx, |model, cx| {
                model.redraw(cx);
                model.read_remote(cx);
            })
        });
    }
}

/// Adds the handlers of the row actions to the view's root.
pub(crate) fn bind(root: Div, cx: &mut Context<RunnersView>) -> Div {
    root.on_action(
        cx.listener(|this, _: &OpenRun, window, cx| guarded(cx, |cx| this.open_run(window, cx))),
    )
    .on_action(cx.listener(|this, _: &JumpToTask, window, cx| {
        guarded(cx, |cx| this.jump_to_task(window, cx))
    }))
    .on_action(cx.listener(|this, _: &OpenInBrowser, window, cx| {
        guarded(cx, |cx| this.open_in_browser(window, cx))
    }))
    .on_action(
        cx.listener(|this, _: &CancelRun, window, cx| {
            guarded(cx, |cx| this.cancel_run(window, cx))
        }),
    )
    .on_action(
        cx.listener(|this, _: &Refresh, window, cx| guarded(cx, |cx| this.refresh(window, cx))),
    )
}
