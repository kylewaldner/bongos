//! The start dialog of a review and `review: run workflow`: five radio rows (the workflows of
//! `review.workflows` that exist, then `None, just review`), picked with the keys 1 to 5 and
//! confirmed with `Start`.
//!
//! `None, just review` skips the `prepare` todo of the review leaf (`todo: skip`). A workflow
//! starts through [`WorkflowEngine::start`] with its own name on the task's current todo, exactly
//! as `workflow: run` does, and runs with its own default inputs; the outputs are the ones the
//! workflow defines.
//!
//! Before a workflow starts, the review worktree is moved to the current head of the pull request,
//! but only when `git status --porcelain` is empty and its `HEAD` equals the head recorded at its
//! last move. The record is the file [`REVIEW_HEAD_FILE`] in the worktree's own git directory,
//! outside the working tree, so `git status` ignores it. The record is rewritten right after each
//! move, so a crash between the move and the start leaves a worktree that is at the new head and
//! recorded, and a retry starts normally. A start the engine refuses puts the worktree back.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_git::{EnvPolicy, GitCommand, run_blocking};
use bongos_work::{LiveModesRegistry, REVIEW_HEAD_FILE};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::TodoState;
use bongos_work_model::commands::{Context as WorkContext, todo_reopen, todo_skip};
use bongos_workflow::task_link::TaskWrites;
use bongos_workflow::{RunId, StartRequest, WorkflowEngine};
use gpui::{
    App, ClickEvent, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    SharedString, Task, Window, div, prelude::*, px,
};
use settings::Settings as _;
use theme::ActiveTheme as _;
use ui::{StyledExt as _, StyledTypography as _, h_flex, v_flex};
use workspace::{ModalView, Workspace};

use crate::submit_dialog::outline_button;
use crate::view::{ReviewView, base_label, stacked_parent};
use bongos_review::ReviewSettings;
use bongos_review::store::PrData;

/// The label of the row that starts no workflow.
pub const NONE_LABEL: &str = "None, just review";

/// The todo of a review leaf that `None, just review` skips.
pub const PREPARE: &str = "prepare";

/// The most workflow rows; the number keys stop at 9.
const MAX_WORKFLOWS: usize = 8;

/// What a row of the dialog starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// The workflow of this name.
    Workflow(String),
    /// No workflow: the `prepare` todo is skipped.
    None,
}

impl Row {
    /// The text of the row: a workflow's configured name, or [`NONE_LABEL`].
    pub fn label(&self) -> &str {
        match self {
            Row::Workflow(name) => name,
            Row::None => NONE_LABEL,
        }
    }
}

/// The rows of the dialog: each workflow of `configured` that `exists`, once and in order, then
/// [`Row::None`].
pub fn rows(configured: &[String], exists: impl Fn(&str) -> bool) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for name in configured {
        let row = Row::Workflow(name.clone());
        if rows.len() < MAX_WORKFLOWS && !rows.contains(&row) && exists(name) {
            rows.push(row);
        }
    }
    rows.push(Row::None);
    rows
}

/// What the check of the review worktree found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeCheck {
    /// The worktree is at the current head already.
    Current,
    /// The worktree is clean and at the head it was last moved to: it can move.
    Moves { from: String },
    /// The worktree stays where it is, for this reason.
    Stays(String),
}

/// What moving the review worktree did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeMove {
    /// The worktree was at the current head already.
    Current,
    /// The worktree moved from one head to the current one.
    Moved { from: String },
    /// The worktree stays where it is, for this reason.
    Stays(String),
}

fn is_object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn short(oid: &str) -> String {
    oid.chars().take(7).collect()
}

fn git(worktree: &Path, args: &[&str]) -> Result<String, String> {
    let mut command = GitCommand::new("git", &EnvPolicy::PLAIN);
    command
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(worktree)
        .args(args);
    let output =
        run_blocking(command.output()).map_err(|error| format!("could not run git: {error}"))?;
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git {} failed: {message}", args.join(" ")));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The file that records the head the worktree was last moved to.
pub(crate) fn record_path(worktree: &Path) -> Result<PathBuf, String> {
    let git_dir = git(worktree, &["rev-parse", "--git-dir"])?;
    Ok(worktree.join(git_dir.trim()).join(REVIEW_HEAD_FILE))
}

pub(crate) fn write_record(worktree: &Path, oid: &str) -> Result<(), String> {
    let path = record_path(worktree)?;
    bongos_core::fs::write_atomic_with_options(
        &path,
        format!("{oid}\n").as_bytes(),
        bongos_core::fs::WriteOptions {
            mode: bongos_core::fs::FileMode::KeepOrUmask,
        },
    )
    .map_err(|error| format!("could not record the head in {}: {error}", path.display()))
}

/// Whether the worktree at `worktree` may move to `head`: its status is empty and its `HEAD` is
/// the head recorded at its last move. Only a record that lags a finished move is rewritten.
pub fn check_worktree(worktree: &Path, head: &str) -> WorktreeCheck {
    let stays = |reason: &str| WorktreeCheck::Stays(reason.to_string());
    if !is_object_id(head) {
        return stays("the head of the pull request is not known yet");
    }
    let current = match git(worktree, &["rev-parse", "HEAD"]) {
        Ok(oid) => oid.trim().to_string(),
        Err(error) => return WorktreeCheck::Stays(error),
    };
    let recorded = match record_path(worktree) {
        Ok(path) => std::fs::read_to_string(path).map(|text| text.trim().to_string()),
        Err(error) => return WorktreeCheck::Stays(error),
    };
    let Ok(recorded) = recorded else {
        return stays("it has no record of the head it was last moved to");
    };
    match git(worktree, &["status", "--porcelain"]) {
        Ok(status) if status.trim().is_empty() => {}
        Ok(_) => return stays("it has uncommitted changes"),
        Err(error) => return WorktreeCheck::Stays(error),
    }
    if current == head {
        // The record is behind a move that finished (a crash or a failed write): catch it up.
        if recorded != head
            && let Err(error) = write_record(worktree, head)
        {
            log::warn!("could not record the review worktree head: {error}");
        }
        return WorktreeCheck::Current;
    }
    if current != recorded {
        return WorktreeCheck::Stays(format!(
            "it is at {}, not at {} where the review left it",
            short(&current),
            short(&recorded)
        ));
    }
    WorktreeCheck::Moves { from: current }
}

/// Moves the worktree to `head` when [`check_worktree`] allows it, and records the new head
/// right after the move. `git reset --keep` is the move: it refuses to touch a change.
pub fn move_worktree(worktree: &Path, head: &str) -> WorktreeMove {
    match check_worktree(worktree, head) {
        WorktreeCheck::Current => WorktreeMove::Current,
        WorktreeCheck::Stays(reason) => WorktreeMove::Stays(reason),
        WorktreeCheck::Moves { from } => {
            if let Err(error) = git(worktree, &["reset", "--keep", head]) {
                return WorktreeMove::Stays(error);
            }
            match write_record(worktree, head) {
                Ok(()) => WorktreeMove::Moved { from },
                Err(error) => {
                    // The worktree did move, so report it: a refusal then moves it back.
                    log::warn!("could not record the review worktree head: {error}");
                    WorktreeMove::Moved { from }
                }
            }
        }
    }
}

/// Puts a worktree that [`move_worktree`] moved from `from` to `head` back there, unless it has
/// left `head` or has changes since.
pub fn move_back(worktree: &Path, from: &str, head: &str) -> Result<(), String> {
    if git(worktree, &["rev-parse", "HEAD"])?.trim() != head
        || !git(worktree, &["status", "--porcelain"])?.trim().is_empty()
    {
        return Ok(());
    }
    git(worktree, &["reset", "--keep", from])?;
    write_record(worktree, from)
}

/// The words the dialog says about a check, before anything moves.
fn note_for(check: &WorktreeCheck, head: &str) -> Option<String> {
    match check {
        WorktreeCheck::Current => None,
        WorktreeCheck::Moves { .. } => Some(format!(
            "The worktree moves to the current head, {}.",
            short(head)
        )),
        WorktreeCheck::Stays(reason) => Some(format!("The worktree stays where it is: {reason}.")),
    }
}

/// The summary line under the title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub number: u64,
    pub title: String,
    pub base: String,
    pub stacked_on: Option<u64>,
    pub files: usize,
    pub added: u64,
    pub removed: u64,
}

impl Summary {
    pub fn from_data(data: &PrData) -> Self {
        Self {
            number: data.pr.key.number(),
            title: data.pr.title.clone(),
            base: base_label(&data.pr, &data.stack, false),
            stacked_on: stacked_parent(&data.pr, &data.stack).map(|parent| parent.key.number()),
            files: data.files.len(),
            added: data.files.iter().map(|file| file.added).sum(),
            removed: data.files.iter().map(|file| file.removed).sum(),
        }
    }

    /// The line without its colored counts.
    pub fn text(&self) -> String {
        let mut parts = vec![self.title.clone(), self.base.clone()];
        if let Some(parent) = self.stacked_on {
            parts.push(format!("stacked on #{parent}"));
        }
        parts.push(format!(
            "{} file{}",
            self.files,
            if self.files == 1 { "" } else { "s" }
        ));
        parts.join(" \u{b7} ")
    }
}

/// What the dialog was asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Started {
    /// A run of a workflow started.
    Workflow { run: RunId, worktree: WorktreeMove },
    /// `prepare` was skipped (or was not open).
    Skipped,
}

/// What the dialog is made from.
pub struct StartInput {
    pub task_id: String,
    pub data: Option<Arc<PrData>>,
    /// The names of `review.workflows`.
    pub configured: Vec<String>,
    /// `None` while workflows are off: no workflow row is offered.
    pub engine: Option<WorkflowEngine>,
    pub writes: Arc<dyn TaskWrites>,
}

/// The start dialog, a modal.
pub struct StartDialog {
    task_id: String,
    summary: Option<Summary>,
    rows: Vec<Row>,
    selected: usize,
    worktree: Option<PathBuf>,
    head: String,
    note: Option<String>,
    error: Option<String>,
    busy: bool,
    started: Option<Started>,
    engine: Option<WorkflowEngine>,
    writes: Arc<dyn TaskWrites>,
    focus_handle: FocusHandle,
}

impl ModalView for StartDialog {
    fn scrim(&self) -> Option<gpui::Hsla> {
        Some(gpui::black().opacity(crate::submit_dialog::DIALOG_SCRIM_OPACITY))
    }
}

impl EventEmitter<DismissEvent> for StartDialog {}

impl Focusable for StartDialog {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl StartDialog {
    pub fn new(input: StartInput, cx: &mut Context<Self>) -> Self {
        let tree = input.writes.tree(cx);
        let task = tree
            .as_ref()
            .and_then(|tree| tree.task_by_id(&input.task_id));
        let worktree = task
            .and_then(|task| task.file.as_ref())
            .and_then(|file| file.worktree.as_ref())
            .map(PathBuf::from)
            .filter(|path| path.is_dir());
        let rows = match (&input.engine, task) {
            (Some(engine), task) => match engine.dirs_for(task, cx) {
                Ok(dirs) => rows(&input.configured, |name| {
                    bongos_workflow::definitions::find_definition(&dirs.dirs, Some(name)).is_ok()
                }),
                Err(_) => rows(&[], |_| false),
            },
            (None, _) => rows(&[], |_| false),
        };
        let mut note = None;
        if input.engine.is_none() {
            note = Some(
                "Workflows are off (workflows.enabled), so only a plain review starts.".to_string(),
            );
        } else if worktree.is_none() {
            note = Some(NO_WORKTREE.to_string());
        }
        Self {
            task_id: input.task_id,
            summary: input.data.as_deref().map(Summary::from_data),
            head: input
                .data
                .as_deref()
                .map(|data| data.pr.head_oid.clone())
                .unwrap_or_default(),
            rows,
            selected: 0,
            worktree,
            note,
            error: None,
            busy: false,
            started: None,
            engine: input.engine,
            writes: input.writes,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    pub fn selected(&self) -> usize {
        self.selected
    }

    pub fn selected_row(&self) -> &Row {
        &self.rows[self.selected]
    }

    /// What the dialog says about the worktree.
    pub fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    /// Why the last start did not happen.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn started(&self) -> Option<&Started> {
        self.started.as_ref()
    }

    pub fn summary(&self) -> Option<&Summary> {
        self.summary.as_ref()
    }

    /// Picks row `index`; nothing happens past the last row.
    pub fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.rows.len() && !self.busy {
            self.selected = index;
            self.error = None;
            cx.notify();
        }
    }

    /// The number key `key` (`"1"` to `"9"`) picks the row it names.
    pub fn press_digit(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let Some(number) = key.parse::<usize>().ok().filter(|number| *number >= 1) else {
            return false;
        };
        if number > self.rows.len() {
            return false;
        }
        self.select(number - 1, cx);
        true
    }

    /// Looks at the review worktree and says what a start would do to it.
    pub fn check(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let (Some(path), true) = (self.worktree.clone(), !self.head.is_empty()) else {
            return Task::ready(());
        };
        let head = self.head.clone();
        cx.spawn(async move |this, cx| {
            let found = {
                let head = head.clone();
                cx.background_spawn(async move { check_worktree(&path, &head) })
                    .await
            };
            this.update(cx, |this, cx| {
                this.note = note_for(&found, &head);
                cx.notify();
            })
            .ok();
        })
    }

    fn refuse(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(message);
        self.busy = false;
        cx.notify();
    }

    /// Runs the selected row. A refusal is kept in [`Self::error`] and the dialog stays open;
    /// otherwise it closes. Nothing moves when a refusal can be told beforehand.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<Option<Started>> {
        if self.busy {
            return Task::ready(None);
        }
        self.error = None;
        match self.selected_row().clone() {
            Row::None => self.skip_prepare(window, cx),
            Row::Workflow(name) => self.start_workflow(name, cx),
        }
    }

    /// Starts `workflow` again for a regenerated artifact: reopens the `prepare` todo when it was
    /// closed, then starts the workflow the way the dialog does, worktree move included. Nothing
    /// is reopened when the start would be refused beforehand.
    pub fn regenerate(
        &mut self,
        workflow: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Started>> {
        if self.busy {
            return Task::ready(None);
        }
        self.error = None;
        if let Some(message) = self.refusal_before_move(cx) {
            self.refuse(message, cx);
            return Task::ready(None);
        }
        let task_id = self.task_id.clone();
        let closed = self.writes.tree(cx).and_then(|tree| {
            let task = tree.task_by_id(&task_id)?;
            let file = task.file.as_ref()?;
            file.todos
                .iter()
                .position(|todo| todo.name == PREPARE && todo.state != TodoState::Open)
        });
        let Some(index) = closed else {
            return self.start_workflow(workflow, cx);
        };
        let ctx = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
        let write = self.writes.write(
            ctx,
            Box::new(move |tree, ctx| todo_reopen(tree, ctx, &task_id, index)),
            cx,
        );
        self.busy = true;
        cx.spawn(async move |this, cx| match write.await {
            Ok(_) => {
                let started = this
                    .update(cx, |this, cx| {
                        this.busy = false;
                        this.start_workflow(workflow, cx)
                    })
                    .ok()?;
                started.await
            }
            Err(error) => {
                this.update(cx, |this, cx| this.refuse(error.to_string(), cx))
                    .ok();
                None
            }
        })
    }

    fn finish(&mut self, started: Started, cx: &mut Context<Self>) {
        self.started = Some(started);
        self.busy = false;
        cx.emit(DismissEvent);
    }

    fn skip_prepare(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<Started>> {
        let task_id = self.task_id.clone();
        let index = self.writes.tree(cx).and_then(|tree| {
            let task = tree.task_by_id(&task_id)?;
            let file = task.file.as_ref()?;
            file.todos
                .iter()
                .position(|todo| todo.name == PREPARE && todo.state == TodoState::Open)
        });
        let Some(index) = index else {
            self.finish(Started::Skipped, cx);
            return Task::ready(Some(Started::Skipped));
        };
        let ctx = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
        let write = self.writes.write(
            ctx,
            Box::new(move |tree, ctx| todo_skip(tree, ctx, &task_id, Some(index))),
            cx,
        );
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = write.await;
            this.update(cx, |this, cx| match result {
                Ok(_) => {
                    this.finish(Started::Skipped, cx);
                    Some(Started::Skipped)
                }
                Err(error) => {
                    this.refuse(error.to_string(), cx);
                    None
                }
            })
            .ok()
            .flatten()
        })
    }

    /// The reason a workflow cannot start, told before anything moves.
    fn refusal_before_move(&self, cx: &App) -> Option<String> {
        if self.engine.is_none() {
            return Some("Workflows are off (workflows.enabled)".to_string());
        }
        if self.worktree.is_none() {
            return Some(NO_WORKTREE.to_string());
        }
        let engine = self.engine.as_ref()?;
        let start = LiveModesRegistry::can_start_run(&self.task_id, cx);
        if let Some(chip) = start.chip.filter(|_| !start.allowed) {
            return Some(format!("{chip}; cancel the run first (workflow: cancel)"));
        }
        engine
            .active_run(&self.task_id)
            .map(|run| format!("{}; cancel the run first (workflow: cancel)", run.chip()))
    }

    fn start_workflow(&mut self, name: String, cx: &mut Context<Self>) -> Task<Option<Started>> {
        if let Some(message) = self.refusal_before_move(cx) {
            self.refuse(message, cx);
            return Task::ready(None);
        }
        let (Some(engine), Some(worktree)) = (self.engine.clone(), self.worktree.clone()) else {
            return Task::ready(None);
        };
        let task_id = self.task_id.clone();
        let head = self.head.clone();
        self.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let moved = cx
                .background_spawn({
                    let worktree = worktree.clone();
                    let head = head.clone();
                    async move {
                        if head.is_empty() {
                            WorktreeMove::Stays(
                                "the head of the pull request is not known yet".into(),
                            )
                        } else {
                            move_worktree(&worktree, &head)
                        }
                    }
                })
                .await;
            let request = StartRequest {
                workflow: Some(name),
                ..StartRequest::new(task_id)
            };
            let started = this.update(cx, |_, cx| engine.start(request, cx)).ok()?;
            match started {
                Ok(run) => this
                    .update(cx, |this, cx| {
                        let started = Started::Workflow {
                            run,
                            worktree: moved.clone(),
                        };
                        this.note = match &moved {
                            WorktreeMove::Stays(reason) => {
                                log::warn!("the review worktree stays where it is: {reason}");
                                Some(format!("The worktree stays where it is: {reason}."))
                            }
                            _ => None,
                        };
                        this.finish(started.clone(), cx);
                        Some(started)
                    })
                    .ok()
                    .flatten(),
                Err(refusal) => {
                    if let WorktreeMove::Moved { from } = &moved {
                        let from = from.clone();
                        let back = cx
                            .background_spawn(async move { move_back(&worktree, &from, &head) })
                            .await;
                        if let Err(error) = back {
                            log::warn!("could not put the review worktree back: {error}");
                        }
                    }
                    this.update(cx, |this, cx| this.refuse(refusal.to_string(), cx))
                        .ok();
                    None
                }
            }
        })
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }

    fn confirm(&mut self, _: &menu::Confirm, window: &mut Window, cx: &mut Context<Self>) {
        self.start(window, cx).detach();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        if self.press_digit(&event.keystroke.key, cx) {
            cx.stop_propagation();
        }
    }
}

/// Why a workflow cannot start on a review with no worktree.
const NO_WORKTREE: &str =
    "The review has no worktree yet, so no workflow can run on it; pick None, just review";

impl gpui::Render for StartDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        // One text that wraps as a line does, with the counts colored.
        let mut summary_line = div().w_full().text_sm().text_color(colors.text_muted);
        if let Some(summary) = &self.summary {
            let mut line = summary.text();
            let added = format!("+{}", summary.added);
            let removed = format!("-{}", summary.removed);
            let added_at = line.len() + 1;
            let removed_at = added_at + added.len() + 1;
            line.push_str(&format!(" {added} {removed}"));
            let color = |color| gpui::HighlightStyle {
                color: Some(color),
                ..Default::default()
            };
            summary_line =
                summary_line.child(gpui::StyledText::new(line.clone()).with_highlights([
                    (added_at..added_at + added.len(), color(status.success)),
                    (removed_at..removed_at + removed.len(), color(status.error)),
                ]));
        }
        let title = self
            .summary
            .as_ref()
            .map(|summary| format!("Review #{}", summary.number))
            .unwrap_or_else(|| "Review".to_string());
        let mut rows = v_flex().gap_2().px_4().py_3();
        for (index, row) in self.rows.iter().enumerate() {
            let selected = index == self.selected;
            let radio = div()
                .flex_none()
                .size(px(14.))
                .rounded_full()
                .border_1()
                .border_color(if selected {
                    colors.text_accent
                } else {
                    colors.border
                })
                .flex()
                .items_center()
                .justify_center()
                .when(selected, |radio| {
                    radio.child(div().size(px(8.)).rounded_full().bg(colors.text_accent))
                });
            rows = rows.child(
                h_flex()
                    .id(("start-row", index))
                    .h(px(42.))
                    .px_3()
                    .gap_3()
                    .items_center()
                    .rounded_md()
                    .border_1()
                    .border_color(if selected {
                        colors.border_focused
                    } else {
                        colors.border_variant
                    })
                    .when(selected, |row| row.bg(colors.ghost_element_selected))
                    .hover(|row| row.bg(colors.ghost_element_hover))
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.select(index, cx)),
                    )
                    .child(radio)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_color(colors.text)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(SharedString::from(row.label().to_string())),
                    )
                    .child(
                        div()
                            .font_buffer(cx)
                            .text_color(colors.text_placeholder)
                            .child((index + 1).to_string()),
                    ),
            );
        }
        let mut body = v_flex().child(
            v_flex()
                .px_4()
                .pt_3()
                .gap_1()
                .child(div().font_weight(gpui::FontWeight::BOLD).child(title))
                .child(summary_line),
        );
        body = body.child(rows);
        if let Some(note) = &self.note {
            body = body.child(
                div()
                    .px_4()
                    .pb_2()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child(note.clone()),
            );
        }
        if let Some(error) = &self.error {
            body = body.child(
                div()
                    .px_4()
                    .pb_2()
                    .text_sm()
                    .text_color(status.error)
                    .child(error.clone()),
            );
        }
        let footer = h_flex()
            .justify_end()
            .gap_2()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                outline_button("start-cancel", "Cancel", false, cx)
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DismissEvent))),
            )
            .child(
                outline_button("start-run", "Start", true, cx).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.start(window, cx).detach();
                    },
                )),
            );
        v_flex()
            .key_context("ReviewStartDialog")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::cancel))
            .on_action(cx.listener(Self::confirm))
            .on_key_down(cx.listener(Self::on_key))
            .w(px(440.))
            .elevation_3(cx)
            .rounded_xl()
            .overflow_hidden()
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .text_color(colors.text)
            .child(body)
            .child(footer)
    }
}

/// Opens the start dialog for the active Review tab. Does nothing without one.
pub fn open(
    workspace: &mut Workspace,
    view: &gpui::Entity<ReviewView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (task_id, data) = {
        let view = view.read(cx);
        (view.task_id().to_string(), view.session.read(cx).data())
    };
    let input = StartInput {
        task_id,
        data,
        configured: ReviewSettings::get_global(cx).workflows.clone(),
        engine: cx.try_global::<WorkflowEngine>().cloned(),
        writes: Arc::new(bongos_workflow::task_link::StoreWrites),
    };
    workspace.hide_modal(window, cx);
    workspace.toggle_modal(window, cx, |_, cx| {
        let mut dialog = StartDialog::new(input, cx);
        dialog.check(cx).detach();
        dialog
    });
}
