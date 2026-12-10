//! `review: submit` and `review: save draft body`: the submit dialog of a pull request.
//!
//! One dialog holds the verdict (comment, approve, request changes), the summary, the notes
//! whose lines left the diff and the notes not posted yet. The summary is typed in the dialog and
//! kept in `summary.md` beside the review's notes: `Save draft body` writes it there, and so does a
//! submit, so the draft is kept whatever happens to the review. The file holds the summary only.
//!
//! A line note whose line is no longer in the diff (it is stale, or its file left the diff) cannot
//! be posted on its line, so it is folded into the body of the review as `` `path:line`: text ``
//! ([`fold_into_body`]). The folded text goes into the body that is sent and nowhere else; it is
//! never written to `summary.md`, which chat sessions can read. The dialog shows the folded notes
//! and the question says how many there are, before anything is sent.
//!
//! The other unposted notes (draft or checked line notes still in the diff, and notes on the
//! whole pull request) are listed with a `Post` button each: a post goes through the same
//! question and single call as `review: post note`, one note at a time, never batched.
//!
//! A submit goes through [`post_with_confirm`]: refused before the question while the GitHub CLI
//! is not ready or another submit of the same review is in flight, then one question (only `y`
//! submits), then exactly one review submission on the head the dialog showed when it opened, with
//! no inline comments. When the pull request's head moved since, the submit is refused before the
//! question and again before the call. After a submit the folded notes are marked
//! `posted <review address>`; a failure marks nothing and keeps the summary, and a crash between
//! the submission and the mark leaves them unposted, so the next submit lists them again. Last,
//! the user is asked whether to mark the task's `review` todo done.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_minibuffer::yes_or_no;
use bongos_review_model::snapshot::artifact_dir;
use bongos_review_model::{
    Clock, FoldedNotes, Note, NoteAnchor, NoteRef, NoteStatus, NotesDoc, PrFile, PrKey, Side,
    Verdict, effective_status, fold_into_body,
};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::TodoState;
use bongos_work_model::commands::{Context as WorkContext, advance_todo};
use bongos_workflow::task_link::TaskWrites;
use collections::HashSet;
use editor::Editor;
use futures::FutureExt as _;
use gpui::{
    App, ClickEvent, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    SharedString, Subscription, Task, WeakEntity, Window, div, prelude::*, px,
};
use theme::ActiveTheme as _;
use ui::{StyledExt as _, StyledTypography as _, h_flex, v_flex};
use workspace::{ModalView, Workspace};

use crate::actions::show_toast;
use crate::diff_notes::{note_post_at, post_prepared};
use crate::notes_file::NotesFile;
use crate::store::PrSession;
use crate::view::ReviewView;
use crate::writes::{
    PROMPT_HOST, Write, WriteCall, WriteOutcome, WritePrepare, WriteTarget, post_with_confirm,
};

/// The file of the draft summary, beside the review's notes.
pub const SUMMARY_FILE: &str = "summary.md";

/// What a submit says when the head of the pull request moved since the dialog opened.
pub const HEAD_MOVED: &str = "Nothing was submitted: the head moved; refresh first (`review: refresh`). Your summary is kept.";

/// What a comment or a request for changes with no text says.
pub const NEEDS_TEXT: &str =
    "Nothing was submitted: this verdict needs text; write a summary first (Approve needs none).";

/// Added to the error of a submit whose outcome is unknown: the review may exist on GitHub.
pub const CHECK_GITHUB: &str = "The review may have been posted: check the pull request on GitHub before submitting again, or a second review is created.";

/// What a submit says before the pull request is loaded.
pub const NOT_LOADED: &str =
    "Nothing was submitted: the pull request is not loaded yet; run `review: refresh` first.";

/// What `Save draft body` says without a task directory to keep `summary.md` in.
pub const NO_DRAFT_FILE: &str =
    "The draft body cannot be saved: the review's task directory is not known.";

/// The todo of a review leaf the question after a submit offers to mark done.
pub const REVIEW_TODO: &str = "review";

/// The question after a submit, when the task's `review` todo is open.
pub const TODO_QUESTION: &str = "The review is submitted. Mark the review todo done? ";

/// The summary of the pull request `key` of the task in `task_dir`.
pub fn summary_path(task_dir: &Path, key: &PrKey) -> PathBuf {
    task_dir.join(artifact_dir(key)).join(SUMMARY_FILE)
}

/// The label of a verdict, as the segmented control and the primary button show it.
pub fn verdict_label(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Comment => "Comment",
        Verdict::Approve => "Approve",
        Verdict::RequestChanges => "Request changes",
    }
}

/// The verdict `review: cycle verdict` picks after `verdict`: comment, approve, request changes,
/// then comment again.
pub fn next_verdict(verdict: Verdict) -> Verdict {
    match verdict {
        Verdict::Comment => Verdict::Approve,
        Verdict::Approve => Verdict::RequestChanges,
        Verdict::RequestChanges => Verdict::Comment,
    }
}

/// The verdict as the question names it.
fn verdict_phrase(verdict: Verdict) -> &'static str {
    match verdict {
        Verdict::Comment => "a comment",
        Verdict::Approve => "an approval",
        Verdict::RequestChanges => "a request for changes",
    }
}

/// The body sent with the review: the summary, then each folded note on its own paragraph. The
/// summary on disk never gets the folded lines; only this body does.
pub fn compose_body(summary: &str, folded: &FoldedNotes) -> String {
    let summary = summary.trim();
    let mut parts: Vec<String> = Vec::new();
    if !summary.is_empty() {
        parts.push(summary.to_string());
    }
    if folded.count() > 0 {
        parts.push(folded.lines.join("\n\n"));
    }
    parts.join("\n\n")
}

/// Why a review with `verdict` and `body` cannot be submitted, if it cannot: a comment and a
/// request for changes need text, an approval does not.
pub fn submit_refusal(verdict: Verdict, body: &str) -> Option<&'static str> {
    (verdict != Verdict::Approve && body.trim().is_empty()).then_some(NEEDS_TEXT)
}

/// The question of a submit: `Submit a comment on #2? 2 notes will be added to the summary. `.
pub fn submit_prompt(verdict: Verdict, number: u64, notice: Option<&str>) -> String {
    let mut prompt = format!("Submit {} on #{number}?", verdict_phrase(verdict));
    if let Some(notice) = notice {
        prompt.push_str(&format!(" {notice}."));
    }
    prompt.push(' ');
    prompt
}

/// The badge of a row of unposted notes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowBadge {
    Draft,
    Checked,
    /// Checked, written by an agent.
    AgentChecked,
    /// Its line left the diff: it is folded into the body, and has no `Post`.
    NotInDiff,
    /// Posted from this dialog.
    Posted,
}

impl RowBadge {
    pub fn label(self) -> &'static str {
        match self {
            RowBadge::Draft => "draft",
            // A checked note is one the agent checked, as its block in the diff says.
            RowBadge::Checked | RowBadge::AgentChecked => "agent-checked",
            RowBadge::NotInDiff => "not in diff",
            RowBadge::Posted => "posted",
        }
    }
}

/// One row of the unposted notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpostedRow {
    /// The note's index in the notes file.
    pub index: usize,
    /// `a.rs:2 · right`, or `pull request`.
    pub place: String,
    /// The note's text on one line.
    pub text: String,
    pub badge: RowBadge,
}

impl UnpostedRow {
    /// Whether the row has a `Post` button.
    pub fn postable(&self) -> bool {
        matches!(
            self.badge,
            RowBadge::Draft | RowBadge::Checked | RowBadge::AgentChecked
        )
    }

    /// Whether the note is folded into the body.
    pub fn folded(&self) -> bool {
        self.badge == RowBadge::NotInDiff
    }
}

/// Where a note is, as its row says.
fn place_of(anchor: &NoteAnchor) -> String {
    match anchor {
        NoteAnchor::Pr => "pull request".to_string(),
        NoteAnchor::Line {
            path,
            line,
            end_line,
            side,
            ..
        } => {
            let side = match side {
                Side::Right => "right",
                Side::Left => "left",
            };
            // The row names the file alone, as the design has it; the diff shows the full path.
            let path = path.rsplit('/').next().unwrap_or(path.as_str());
            match end_line {
                Some(end) => format!("{path}:{line}-{end} · {side}"),
                None => format!("{path}:{line} · {side}"),
            }
        }
    }
}

/// A note's text on one line.
fn one_line(note: &Note) -> String {
    let text = note.body().lines().collect::<Vec<_>>().join(" ");
    if text.trim().is_empty() {
        note.heading().to_string()
    } else {
        text
    }
}

/// Whether `note` is folded into the body: a line note whose line left `files`.
fn is_folded(note: &Note, files: &[PrFile]) -> bool {
    fold_into_body(std::slice::from_ref(note), files).count() == 1
}

/// The rows of the unposted notes of `doc`, in file order: each draft or checked note, the
/// folded notes with their `not in diff` badge, and the notes whose ids are in `posted_here`
/// (posted from the dialog) as posted. `files` is the diff the dialog shows.
pub fn unposted_rows(
    doc: &NotesDoc,
    files: &[PrFile],
    posted_here: &HashSet<String>,
) -> Vec<UnpostedRow> {
    doc.notes()
        .iter()
        .enumerate()
        .filter_map(|(index, note)| {
            let badge = if is_folded(note, files) {
                RowBadge::NotInDiff
            } else {
                match effective_status(note) {
                    NoteStatus::Draft => RowBadge::Draft,
                    NoteStatus::Checked if note.by() == Some("agent") => RowBadge::AgentChecked,
                    NoteStatus::Checked => RowBadge::Checked,
                    NoteStatus::Posted(_)
                        if note.id().is_some_and(|id| posted_here.contains(id)) =>
                    {
                        RowBadge::Posted
                    }
                    _ => return None,
                }
            };
            Some(UnpostedRow {
                index,
                place: place_of(note.anchor()),
                text: one_line(note),
                badge,
            })
        })
        .collect()
}

/// The notes of `doc` folded into the body, and the references the folded notes are marked
/// posted through, in the same order.
pub fn folded_notes(doc: &NotesDoc, files: &[PrFile]) -> (FoldedNotes, Vec<NoteRef>) {
    let folded = fold_into_body(doc.notes(), files);
    let targets = doc
        .notes()
        .iter()
        .enumerate()
        .filter(|(_, note)| is_folded(note, files))
        .filter_map(|(index, _)| doc.note_ref(index))
        .collect();
    (folded, targets)
}

/// Writes the summary `text` to `path` atomically, making its directory.
fn write_summary(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    bongos_work_model::files::write_atomic(path, text.as_bytes())
}

/// What the submit dialog is made from.
pub struct SubmitInput {
    pub workspace: WeakEntity<Workspace>,
    pub task_id: String,
    pub session: Entity<PrSession>,
    /// The notes of the pull request, once the tab has them.
    pub notes: Option<Entity<NotesFile>>,
    /// `summary.md`; `None` when the task's directory is not known.
    pub summary_path: Option<PathBuf>,
    /// The time a note's post starts.
    pub clock: Arc<dyn Clock>,
    /// Where the `review` todo is marked done.
    pub writes: Arc<dyn TaskWrites>,
}

/// The state of a submit: what the dialog shows and edits. It outlives the dialog while a
/// question is open, so a declined or failed submit opens the dialog again as it was.
pub struct SubmitForm {
    workspace: WeakEntity<Workspace>,
    task_id: String,
    session: Entity<PrSession>,
    notes: Option<Entity<NotesFile>>,
    summary_path: Option<PathBuf>,
    clock: Arc<dyn Clock>,
    writes: Arc<dyn TaskWrites>,
    key: PrKey,
    /// The head the dialog shows, the one the review is submitted on.
    head: String,
    verdict: Verdict,
    summary: Entity<Editor>,
    error: Option<String>,
    message: Option<String>,
    /// A question is open or a call is in flight.
    busy: bool,
    /// The address of the submitted review.
    submitted: Option<String>,
    /// The ids of the notes posted from the dialog.
    posted_here: HashSet<String>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DismissEvent> for SubmitForm {}

impl SubmitForm {
    /// A form on the pull request of `input.session`, its summary read from `summary.md`.
    pub fn new(input: SubmitInput, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = input
            .summary_path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .unwrap_or_default();
        let summary = cx.new(|cx| {
            // A plain text box, as the design draws it: the UI font on the box's
            // `surface.background`, with no gutter (an auto-height editor has a transparent
            // background and no line numbers).
            let mut editor = Editor::auto_height(SUMMARY_ROWS, SUMMARY_ROWS, window, cx);
            editor.set_placeholder_text(
                "What the author should know about this review",
                window,
                cx,
            );
            editor.set_text(text, window, cx);
            editor
        });
        let (key, head) = {
            let session = input.session.read(cx);
            let head = session
                .data()
                .map(|data| data.pr.head_oid.clone())
                .unwrap_or_default();
            (session.key().clone(), head)
        };
        let mut subscriptions = vec![cx.observe(&input.session, |_, _, cx| cx.notify())];
        if let Some(notes) = &input.notes {
            subscriptions.push(cx.observe(notes, |_, _, cx| cx.notify()));
        }
        Self {
            workspace: input.workspace,
            task_id: input.task_id,
            session: input.session,
            notes: input.notes,
            summary_path: input.summary_path,
            clock: input.clock,
            writes: input.writes,
            key,
            head,
            verdict: Verdict::Comment,
            summary,
            error: None,
            message: None,
            busy: false,
            submitted: None,
            posted_here: HashSet::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn key(&self) -> &PrKey {
        &self.key
    }

    /// The head the review is submitted on.
    pub fn head(&self) -> &str {
        &self.head
    }

    pub fn verdict(&self) -> Verdict {
        self.verdict
    }

    pub fn set_verdict(&mut self, verdict: Verdict, cx: &mut Context<Self>) {
        if self.verdict != verdict {
            self.verdict = verdict;
            self.error = None;
            cx.notify();
        }
    }

    /// `review: cycle verdict`: the next verdict, for a keyboard that has no segmented control.
    pub fn cycle_verdict(&mut self, cx: &mut Context<Self>) {
        self.set_verdict(next_verdict(self.verdict), cx);
    }

    pub fn summary_editor(&self) -> &Entity<Editor> {
        &self.summary
    }

    /// The summary typed so far.
    pub fn summary_text(&self, cx: &App) -> String {
        self.summary.read(cx).text(cx)
    }

    pub fn set_summary(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.summary
            .update(cx, |editor, cx| editor.set_text(text, window, cx));
    }

    /// Why the last submit or post did not happen.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// What the last save said.
    pub fn message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// The address of the review, once submitted.
    pub fn submitted(&self) -> Option<&str> {
        self.submitted.as_deref()
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn files(&self, cx: &App) -> Vec<PrFile> {
        self.session
            .read(cx)
            .data()
            .map(|data| data.files.clone())
            .unwrap_or_default()
    }

    fn doc(&self, cx: &App) -> Arc<NotesDoc> {
        match &self.notes {
            Some(notes) => notes.read(cx).doc(),
            None => Arc::new(NotesDoc::parse("")),
        }
    }

    /// The unposted notes the dialog lists.
    pub fn rows(&self, cx: &App) -> Vec<UnpostedRow> {
        unposted_rows(&self.doc(cx), &self.files(cx), &self.posted_here)
    }

    /// The notes folded into the body now.
    pub fn folded(&self, cx: &App) -> FoldedNotes {
        folded_notes(&self.doc(cx), &self.files(cx)).0
    }

    /// The body a submit would send now: the summary and the folded notes.
    pub fn body(&self, cx: &App) -> String {
        compose_body(&self.summary_text(cx), &self.folded(cx))
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) -> Task<WriteOutcome<String>> {
        self.error = Some(message.clone());
        cx.notify();
        Task::ready(WriteOutcome::Refused(message))
    }

    /// `Save draft body` (`review: save draft body`): writes the summary, and only the summary, to
    /// `summary.md`.
    pub fn save_draft(&mut self, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let Some(path) = self.summary_path.clone() else {
            self.error = Some(NO_DRAFT_FILE.to_string());
            cx.notify();
            return Task::ready(Err(NO_DRAFT_FILE.to_string()));
        };
        let text = self.summary_text(cx);
        let written = cx.background_spawn(async move { write_summary(&path, &text) });
        cx.spawn(async move |this, cx| {
            let result = written
                .await
                .map_err(|error| format!("Could not save {SUMMARY_FILE}: {error}"));
            this.update(cx, |this, cx| {
                match &result {
                    Ok(()) => {
                        this.error = None;
                        this.message = Some(format!("Saved the draft body to {SUMMARY_FILE}."));
                    }
                    Err(message) => this.error = Some(message.clone()),
                }
                cx.notify();
            })
            .ok();
            result
        })
    }

    /// Submits the review after the question (see the module docs). The task ends with the
    /// outcome, once the folded notes were marked after a success. A declined or failed submit
    /// opens the dialog again with the reason; a success asks about the `review` todo.
    pub fn submit(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<WriteOutcome<String>> {
        if self.busy {
            return self.fail(
                "Already submitting this review; wait for it to finish. Your summary is kept."
                    .to_string(),
                cx,
            );
        }
        if self.submitted.is_some() {
            return self.fail("This review is already submitted.".to_string(), cx);
        }
        let Some(data) = self.session.read(cx).data() else {
            return self.fail(NOT_LOADED.to_string(), cx);
        };
        if self.head.is_empty() || data.pr.head_oid.is_empty() {
            return self.fail(NOT_LOADED.to_string(), cx);
        }
        if data.pr.head_oid != self.head {
            return self.fail(HEAD_MOVED.to_string(), cx);
        }
        let (folded, targets) = folded_notes(&self.doc(cx), &data.files);
        let summary = self.summary_text(cx);
        let body = compose_body(&summary, &folded);
        if let Some(reason) = submit_refusal(self.verdict, &body) {
            return self.fail(reason.to_string(), cx);
        }
        let Some(workspace) = self.workspace.upgrade() else {
            return Task::ready(WriteOutcome::Declined);
        };
        let notice = folded.notice();
        let prompt = submit_prompt(self.verdict, self.key.number(), notice.as_deref());
        let write = self.review_write(prompt, summary, body);
        self.busy = true;
        self.error = None;
        cx.notify();
        let sent = workspace.update(cx, |workspace, cx| {
            post_with_confirm(write, workspace, window, cx)
        });
        let form = cx.entity();
        let notes = self.notes.clone();
        let task_id = self.task_id.clone();
        let writes = self.writes.clone();
        let weak_workspace = self.workspace.clone();
        cx.spawn(async move |_, cx| {
            let outcome = sent.await;
            match &outcome {
                WriteOutcome::Posted(url) => {
                    let marked = match notes {
                        Some(notes) if !targets.is_empty() => {
                            let marked = notes.update(cx, |notes, cx| {
                                notes.mark_posted(targets, url.clone(), cx)
                            });
                            Some(marked.await)
                        }
                        _ => None,
                    };
                    let message = match marked {
                        Some(Err(error)) => format!(
                            "Submitted the review ({url}), but notes.md could not record the \
                             folded notes as posted ({error}); the next submit lists them again."
                        ),
                        _ => format!("Submitted the review: {url}"),
                    };
                    form.update(cx, |form, cx| {
                        form.busy = false;
                        form.submitted = Some(url.clone());
                        cx.notify();
                    });
                    weak_workspace
                        .update_in(cx, |workspace, window, cx| {
                            show_toast(workspace, message, cx);
                            ask_todo_done(workspace, task_id, writes, window, cx);
                        })
                        .ok();
                }
                WriteOutcome::Declined => {
                    form.update(cx, |form, cx| {
                        form.busy = false;
                        cx.notify();
                    });
                    reopen(&weak_workspace, form, cx);
                }
                WriteOutcome::Refused(message)
                | WriteOutcome::Failed(message)
                | WriteOutcome::Unknown(message) => {
                    let message = if matches!(outcome, WriteOutcome::Unknown(_)) {
                        format!("{message} {CHECK_GITHUB}")
                    } else {
                        message.clone()
                    };
                    form.update(cx, |form, cx| {
                        form.busy = false;
                        form.error = Some(message);
                        cx.notify();
                    });
                    reopen(&weak_workspace, form, cx);
                }
            }
            outcome
        })
    }

    /// The write of the review: on `y` it checks the head again, keeps the summary in
    /// `summary.md` and submits once with `body`.
    fn review_write(&self, prompt: String, summary: String, body: String) -> Write<String> {
        let session = self.session.clone();
        let head = self.head.clone();
        let summary_path = self.summary_path.clone();
        let prepare: WritePrepare = Box::new(move |cx: &mut App| {
            let current = session.read(cx).data().map(|data| data.pr.head_oid.clone());
            if head.is_empty() || current.as_deref().is_some_and(str::is_empty) {
                return Task::ready(Err(NOT_LOADED.to_string()));
            }
            if current.as_deref() != Some(head.as_str()) {
                return Task::ready(Err(HEAD_MOVED.to_string()));
            }
            let Some(path) = summary_path else {
                return Task::ready(Ok(()));
            };
            let saved = cx.background_spawn(async move {
                if summary.is_empty() && !path.exists() {
                    return Ok(());
                }
                write_summary(&path, &summary)
            });
            cx.spawn(async move |_| {
                if let Err(error) = saved.await {
                    log::warn!("could not keep the review summary in {SUMMARY_FILE}: {error}");
                }
                Ok(())
            })
        });
        let key = self.key.clone();
        let commit = self.head.clone();
        let verdict = self.verdict;
        let call: WriteCall<String> =
            Box::new(move |client| client.submit_review(key, commit, verdict, body));
        // Reviews are not read back, so a lost answer cannot be confirmed: the user is told to
        // check GitHub, and nothing is marked posted.
        let verify: WriteCall<Option<String>> =
            Box::new(|_| futures::future::ready(Ok(None)).boxed());
        Write {
            target: WriteTarget::review(self.key.clone()),
            prompt,
            prepare: Some(prepare),
            call,
            verify,
        }
    }

    /// `Post` on the row of the note at `index`: posts that note alone, after its question, as
    /// `review: post note` does, then opens the dialog again with the row marked posted.
    pub fn post_row(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.busy {
            self.error = Some("Wait for the current post or submit to finish.".to_string());
            cx.notify();
            return Task::ready(());
        }
        let (Some(notes), Some(workspace)) = (self.notes.clone(), self.workspace.upgrade()) else {
            return Task::ready(());
        };
        let post = match note_post_at(notes.clone(), index, &self.session, self.clock.clone(), cx) {
            None => return Task::ready(()),
            Some(Err(reason)) => {
                self.error = Some(reason);
                cx.notify();
                return Task::ready(());
            }
            Some(Ok(post)) => post,
        };
        self.busy = true;
        self.error = None;
        cx.notify();
        let posted = workspace.update(cx, |workspace, cx| {
            post_prepared(post, workspace, window, cx)
        });
        let form = cx.entity();
        let weak_workspace = self.workspace.clone();
        cx.spawn(async move |_, cx| {
            posted.await;
            form.update(cx, |form, cx| {
                form.busy = false;
                let doc = notes.read(cx).doc();
                if let Some(note) = doc.note(index)
                    && matches!(effective_status(note), NoteStatus::Posted(_))
                    && let Some(id) = note.id()
                {
                    form.posted_here.insert(id.to_string());
                }
                cx.notify();
            });
            reopen(&weak_workspace, form, cx);
        })
    }
}

/// Opens the dialog of `form` again, after a question closed it.
fn reopen(workspace: &WeakEntity<Workspace>, form: Entity<SubmitForm>, cx: &mut gpui::AsyncApp) {
    workspace
        .update_in(cx, |workspace, window, cx| {
            show(workspace, form, window, cx)
        })
        .ok();
}

/// After a submit: asks whether to mark the task's open `review` todo done (yes is
/// preselected: RET answers yes, C-g answers no), and marks it on yes. Nothing is asked when the task has no open `review` todo.
fn ask_todo_done(
    workspace: &mut Workspace,
    task_id: String,
    writes: Arc<dyn TaskWrites>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let index = writes.tree(cx).and_then(|tree| {
        let task = tree.task_by_id(&task_id)?;
        let file = task.file.as_ref()?;
        file.todos
            .iter()
            .position(|todo| todo.name == REVIEW_TODO && todo.state == TodoState::Open)
    });
    let Some(index) = index else {
        return;
    };
    let weak = cx.weak_entity();
    yes_or_no(
        workspace,
        PROMPT_HOST,
        TODO_QUESTION,
        true,
        move |yes, window, cx| {
            if !yes {
                return;
            }
            let ctx = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
            let written = writes.write(
                ctx,
                Box::new(move |tree, ctx| advance_todo(tree, ctx, &task_id, Some(index), false)),
                cx,
            );
            cx.spawn(async move |cx| {
                if let Err(error) = written.await {
                    let message = format!("Could not mark the review todo done: {error}");
                    weak.update(cx, |workspace, cx| show_toast(workspace, message, cx))
                        .ok();
                }
            })
            .detach();
        },
        window,
        cx,
    );
}

/// The submit dialog, a modal over the Review tab. Its state is a [`SubmitForm`].
pub struct SubmitDialog {
    form: Entity<SubmitForm>,
    _observe: Subscription,
}

impl ModalView for SubmitDialog {
    fn scrim(&self) -> Option<gpui::Hsla> {
        Some(gpui::black().opacity(DIALOG_SCRIM_OPACITY))
    }
}

/// The lines of the summary box.
const SUMMARY_ROWS: usize = 3;

/// How dark the scrim behind the submit and start dialogs is: a translucent black, so the window
/// dims in light and dark themes alike.
pub(crate) const DIALOG_SCRIM_OPACITY: f32 = 0.4;

impl EventEmitter<DismissEvent> for SubmitDialog {}

impl Focusable for SubmitDialog {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.form.read(cx).summary.focus_handle(cx)
    }
}

impl SubmitDialog {
    pub fn new(form: Entity<SubmitForm>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&form, |_, _, cx| cx.notify());
        Self {
            form,
            _observe: observe,
        }
    }

    pub fn form(&self) -> &Entity<SubmitForm> {
        &self.form
    }

    /// Runs `f` on the form once the current update is over, since a question replaces the dialog.
    fn later(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SubmitForm, &mut Window, &mut Context<SubmitForm>) + 'static,
    ) {
        let form = self.form.clone();
        window.defer(cx, move |window, cx| {
            form.update(cx, |form, cx| f(form, window, cx));
        });
    }

    fn submit(&mut self, _: &crate::review::Submit, window: &mut Window, cx: &mut Context<Self>) {
        self.later(window, cx, |form, window, cx| {
            form.submit(window, cx).detach()
        });
        cx.stop_propagation();
    }

    fn save(&mut self, _: &crate::review::SaveDraftBody, _: &mut Window, cx: &mut Context<Self>) {
        self.form
            .update(cx, |form, cx| form.save_draft(cx).detach());
        cx.stop_propagation();
    }

    fn cycle(&mut self, _: &crate::review::CycleVerdict, _: &mut Window, cx: &mut Context<Self>) {
        self.form.update(cx, |form, cx| form.cycle_verdict(cx));
        cx.stop_propagation();
    }

    fn cancel(&mut self, _: &menu::Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
    }
}

/// A dialog button as the design draws it: a `border` outline on `surface.background`; the
/// primary one has the `border.focused` outline on `ghost_element.selected`.
pub(crate) fn outline_button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    cx: &gpui::App,
) -> gpui::Stateful<gpui::Div> {
    let colors = cx.theme().colors();
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .border_1()
        .whitespace_nowrap()
        .cursor_pointer()
        .text_color(colors.text)
        .map(|button| {
            if primary {
                button
                    .bg(colors.ghost_element_selected)
                    .border_color(colors.border_focused)
            } else {
                let hover = colors.border_focused;
                button
                    .bg(colors.surface_background)
                    .border_color(colors.border)
                    .hover(move |button| button.border_color(hover))
            }
        })
        .child(label.into())
}

/// A small pill with `label`, in `color` over its faint fill.
fn pill(label: &'static str, color: gpui::Hsla) -> impl IntoElement {
    div()
        .px_1p5()
        .rounded_md()
        .text_xs()
        .text_color(color)
        .bg(color.opacity(0.16))
        .child(label)
}

impl gpui::Render for SubmitDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let status = cx.theme().status().clone();
        let form = self.form.read(cx);
        let verdict = form.verdict;
        let rows = form.rows(cx);
        let data = form.session.read(cx).data();
        let number = form.key.number();
        let short_head: String = form.head.chars().take(7).collect();
        let subtitle = match &data {
            Some(data) => format!(
                "review: submit · against {} · head {short_head}",
                data.pr.base_ref.as_str()
            ),
            None => "review: submit · the pull request is not loaded yet".to_string(),
        };
        let verdict_color = |verdict: Verdict| match verdict {
            Verdict::Comment => colors.text,
            Verdict::Approve => status.success,
            Verdict::RequestChanges => status.error,
        };
        let focused = form.summary.focus_handle(cx).is_focused(window);

        let mut segments = h_flex()
            .w_full()
            .rounded_md()
            .border_1()
            .border_color(colors.border)
            .overflow_hidden();
        for (index, choice) in [Verdict::Comment, Verdict::Approve, Verdict::RequestChanges]
            .into_iter()
            .enumerate()
        {
            let selected = choice == verdict;
            segments = segments.child(
                div()
                    .id(("submit-verdict", index))
                    .flex_1()
                    .h(px(30.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(index > 0, |part| {
                        part.border_l_1().border_color(colors.border)
                    })
                    .when(selected, |part| part.bg(colors.ghost_element_selected))
                    .hover(|part| part.bg(colors.ghost_element_hover))
                    .cursor_pointer()
                    .text_color(if selected {
                        verdict_color(choice)
                    } else {
                        colors.text_muted
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.form
                            .update(cx, |form, cx| form.set_verdict(choice, cx));
                    }))
                    .child(verdict_label(choice)),
            );
        }

        let summary = div()
            .h(px(84.))
            .p_2()
            .rounded_md()
            .bg(colors.surface_background)
            .border_1()
            .border_color(if focused {
                colors.border_focused
            } else {
                colors.border_variant
            })
            .child(form.summary.clone());

        let folded: Vec<&UnpostedRow> = rows.iter().filter(|row| row.folded()).collect();
        let mut top = v_flex()
            .px_4()
            .pt_3()
            .pb_3()
            .gap_2()
            .child(
                v_flex()
                    .gap_0p5()
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::BOLD)
                            .child(format!("Submit review on #{number}")),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(colors.text_muted)
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child("Verdict"),
            )
            .child(segments)
            .child(
                div()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child("Summary (optional)"),
            )
            .child(summary);
        if !folded.is_empty() {
            let lead = if folded.len() == 1 {
                "Added to the body, because its line is no longer in the diff:"
            } else {
                "Added to the body, because their lines are no longer in the diff:"
            };
            let mut block = v_flex()
                .p_2()
                .gap_0p5()
                .rounded_md()
                .border_1()
                .border_dashed()
                .border_color(colors.border)
                .text_sm()
                .text_color(colors.text_muted)
                .child(lead);
            for row in folded {
                let place = row
                    .place
                    .split(" · ")
                    .next()
                    .unwrap_or_default()
                    .to_string();
                block = block.child(
                    h_flex()
                        .flex_wrap()
                        .gap_1()
                        .child(div().font_buffer(cx).child(place))
                        .child(format!("“{}”", row.text)),
                );
            }
            top = top.child(block);
        }

        let mut list = v_flex()
            .px_4()
            .py_3()
            .gap_2()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                div().text_sm().text_color(colors.text_muted).child(format!(
                    "Unposted notes {}, post any as a thread now (each posts right away, nothing is batched)",
                    rows.iter().filter(|row| row.badge != RowBadge::Posted).count()
                )),
            );
        for row in &rows {
            let index = row.index;
            let badge_color = match row.badge {
                RowBadge::Posted => status.success,
                _ => colors.text_muted,
            };
            let mut line = h_flex()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded_md()
                .border_1()
                .border_color(colors.border_variant)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .font_buffer(cx)
                                .text_xs()
                                .text_color(colors.text_muted)
                                .child(row.place.clone()),
                        )
                        .child(
                            div()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .child(row.text.clone()),
                        ),
                )
                .child(pill(row.badge.label(), badge_color));
            if row.postable() {
                line = line.child(
                    outline_button(("submit-post", index), "Post", false, cx)
                        .flex_none()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.later(window, cx, move |form, window, cx| {
                                form.post_row(index, window, cx).detach()
                            });
                        })),
                );
            }
            list = list.child(line);
        }
        if let Some(error) = &form.error {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(status.error)
                    .child(error.clone()),
            );
        } else if let Some(message) = &form.message {
            list = list.child(
                div()
                    .text_sm()
                    .text_color(colors.text_muted)
                    .child(message.clone()),
            );
        }

        let primary_color = verdict_color(verdict);
        let footer = h_flex()
            .justify_between()
            .gap_2()
            .px_4()
            .py_3()
            .border_t_1()
            .border_color(colors.border_variant)
            .child(
                outline_button("submit-save-draft", "Save draft body", false, cx).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.form
                            .update(cx, |form, cx| form.save_draft(cx).detach());
                    }),
                ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(colors.text_placeholder)
                            .child(div().font_buffer(cx).child("C-c C-v"))
                            .child("verdict ·")
                            .child(div().font_buffer(cx).child("C-c C-c"))
                            .child("submit ·")
                            .child(div().font_buffer(cx).child("C-g"))
                            .child("close"),
                    )
                    .child(
                        div()
                            .id("submit-review")
                            .debug_selector(|| "review-submit-primary".to_string())
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(colors.ghost_element_selected)
                            .border_1()
                            .border_color(colors.border_focused)
                            .text_color(primary_color)
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.later(window, cx, |form, window, cx| {
                                    form.submit(window, cx).detach()
                                });
                            }))
                            .child(SharedString::from(verdict_label(verdict))),
                    ),
            );

        v_flex()
            .key_context("ReviewSubmitDialog")
            .on_action(cx.listener(Self::submit))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::cycle))
            .on_action(cx.listener(Self::cancel))
            .w(px(600.))
            .elevation_3(cx)
            .rounded_xl()
            .overflow_hidden()
            .bg(colors.elevated_surface_background)
            .border_1()
            .border_color(colors.border)
            .text_color(colors.text)
            .child(top)
            .child(list)
            .child(footer)
    }
}

/// Shows the dialog of `form`, in place of any other modal.
pub fn show(
    workspace: &mut Workspace,
    form: Entity<SubmitForm>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.hide_modal(window, cx);
    workspace.toggle_modal(window, cx, move |_, cx| SubmitDialog::new(form, cx));
}

/// `review: submit` on the active Review tab `view`: opens the submit dialog.
pub fn open(
    workspace: &mut Workspace,
    view: &Entity<ReviewView>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let input = {
        let view = view.read(cx);
        let key = view.session.read(cx).key().clone();
        SubmitInput {
            workspace: cx.weak_entity(),
            task_id: view.task_id().to_string(),
            session: view.session.clone(),
            notes: view.notes().cloned(),
            summary_path: view.task_dir.as_ref().map(|dir| summary_path(dir, &key)),
            clock: view.clock(),
            writes: Arc::new(bongos_workflow::task_link::StoreWrites),
        }
    };
    let form = cx.new(|cx| SubmitForm::new(input, window, cx));
    show(workspace, form, window, cx);
}

/// `review: save draft body`: saves the summary of the open submit dialog; nothing happens
/// without one.
pub fn save_draft_body(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    if let Some(dialog) = workspace.active_modal::<SubmitDialog>(cx) {
        let form = dialog.read(cx).form.clone();
        form.update(cx, |form, cx| form.save_draft(cx).detach());
    }
}

/// `review: cycle verdict`: picks the next verdict of the open submit dialog; nothing happens
/// without one.
pub fn cycle_verdict(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    if let Some(dialog) = workspace.active_modal::<SubmitDialog>(cx) {
        let form = dialog.read(cx).form.clone();
        form.update(cx, |form, cx| form.cycle_verdict(cx));
    }
}
