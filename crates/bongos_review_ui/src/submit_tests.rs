//! Tests of `review: submit`: the body with the folded notes, the notice before the question, the
//! summary kept in `summary.md` without the folded text, the one submission on the head the dialog
//! shows, the refusals, a failure, two submits at once, a crash before the folded notes are
//! marked, posting one unposted note from the dialog, and the question about the `review` todo.
//! The keys are pressed in a test window over the fake file system and the fake GitHub; the
//! summary lives in a temporary directory of its own.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bongos_minibuffer::ReadKeyView;
use bongos_review_model::{
    Comment, FakeClock, FakeGitHub, FileStatus, FoldedNotes, GhError, GitHub, NewThread, NoteState,
    NotesDoc, Operation, PrFile, PrKey, PullRequest, RecordedWrite, RefName, StackEntry, Thread,
    Verdict, parse_pr_ref,
};
use bongos_work::WriteError;
use bongos_work_model::commands::{Change, Context as WorkContext, Write};
use bongos_work_model::store::{Project, Task, WorkTree};
use bongos_work_model::{Kind, TaskFile, Todo, TodoState};
use bongos_workflow::task_link::{TaskWrites, WriteCommand};
use collections::HashSet;
use fs::Fs as _;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::{BoxFuture, Shared};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, WindowHandle,
};
use project::{FakeFs, Project as WorkProject};
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::{MultiWorkspace, Workspace};

use crate::actions::LastToast;
use crate::submit::{
    CHECK_GITHUB, HEAD_MOVED, NEEDS_TEXT, NOT_LOADED, RowBadge, SubmitForm, SubmitInput,
    TODO_QUESTION, compose_body, submit_prompt, submit_refusal, summary_path, unposted_rows,
};
use crate::submit_dialog::SubmitDialog;
use crate::view::ReviewView;
use crate::writes::WriteOutcome;
use bongos_review::gh::set_gh_client;
use bongos_review::notes_file::NotesFile;
use bongos_review::objects::ObjectStore;
use bongos_review::state::ViewStateStore;
use bongos_review::store::{PrData, PrSession, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const NOTES_PATH: &str = "/notes/notes.md";
const SUMMARY: &str = "Rounding is right for totals.";
const IN_DIFF_BODY: &str = "Use half-even here.";
const GONE_BODY: &str = "Check half-even for tax lines.";
const STALE_BODY: &str = "The old rounding is gone.";
const FOLDED_GONE: &str = "`gone.rs:41`: Check half-even for tax lines.";
const FOLDED_STALE: &str = "`a.rs:7`: The old rounding is gone.";

/// A draft note on line 2 of `a.rs` (in the diff), a draft note on `gone.rs` (not in the diff), a
/// stale note on `a.rs` and a draft pull request note.
fn notes_text() -> String {
    format!(
        "# Review notes: acme/widgets#2

## Rounds half-even
file: a.rs:2, new, {HEAD}
id: n1 · by: kyle · state: draft
```snippet
    sum.round(HALF_EVEN)
```

{IN_DIFF_BODY}

## Tax lines
file: gone.rs:41, new, {HEAD}
id: n2 · by: kyle · state: draft

{GONE_BODY}

## Old rounding
file: a.rs:7, new, {HEAD}
id: n3 · by: kyle · state: stale

{STALE_BODY}

## The migration needs a down step
file: pr
id: n4 · by: kyle · state: draft

The PR adds a table but no down migration.
"
    )
}

fn key() -> PrKey {
    parse_pr_ref("acme/widgets#2").unwrap()
}

fn modified(path: &str) -> PrFile {
    PrFile {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Modified,
        added: 1,
        removed: 1,
        old_oid: "1".repeat(40),
        new_oid: "2".repeat(40),
        binary: false,
    }
}

fn data(head: &str) -> PrData {
    PrData {
        pr: pull_request(head, "main"),
        threads: Vec::new(),
        stack: Vec::new(),
        files: vec![modified("a.rs")],
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

/// The fake GitHub, whose review submissions can be held: the submission reaches the fake (it
/// is recorded) and its answer waits until released.
struct Held {
    inner: Arc<FakeGitHub>,
    release: Mutex<Option<Shared<oneshot::Receiver<()>>>>,
}

impl GitHub for Held {
    fn auth_status(&self) -> BoxFuture<'static, Result<(), GhError>> {
        self.inner.auth_status()
    }

    fn fetch_pr(&self, key: PrKey) -> BoxFuture<'static, Result<PullRequest, GhError>> {
        self.inner.fetch_pr(key)
    }

    fn fetch_threads(&self, key: PrKey) -> BoxFuture<'static, Result<Vec<Thread>, GhError>> {
        self.inner.fetch_threads(key)
    }

    fn fetch_stack(
        &self,
        key: PrKey,
        base_ref: RefName,
        head_ref: RefName,
    ) -> BoxFuture<'static, Result<Vec<StackEntry>, GhError>> {
        self.inner.fetch_stack(key, base_ref, head_ref)
    }

    fn reply(
        &self,
        thread_id: String,
        body: String,
    ) -> BoxFuture<'static, Result<Comment, GhError>> {
        self.inner.reply(thread_id, body)
    }

    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.inner.set_resolved(thread_id, resolved)
    }

    fn new_thread(
        &self,
        key: PrKey,
        thread: NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.new_thread(key, thread)
    }

    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<String, GhError>> {
        self.inner.pr_comment(key, body)
    }

    fn submit_review(
        &self,
        key: PrKey,
        commit: String,
        verdict: Verdict,
        body: String,
    ) -> BoxFuture<'static, Result<String, GhError>> {
        let answer = self.inner.submit_review(key, commit, verdict, body);
        match self.release.lock().unwrap().clone() {
            Some(release) => async move {
                release.await.ok();
                answer.await
            }
            .boxed(),
            None => answer,
        }
    }
}

fn todo(name: &str) -> Todo {
    Todo {
        id: None,
        name: name.to_string(),
        role: None,
        workflow: None,
        state: TodoState::Open,
        started: None,
        extra: Default::default(),
    }
}

/// The review task in memory, with the todos `prepare` and `review`.
struct Todos {
    tree: Mutex<WorkTree>,
}

fn task(slug: &str, dir: PathBuf, file: TaskFile, children: Vec<Task>) -> Task {
    Task {
        slug: slug.to_string(),
        dir,
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        definition: None,
        pending: None,
        needs_conversion: false,
        done_hold: None,
        broken_edges: Vec::new(),
        files: BTreeMap::<PathBuf, SystemTime>::new(),
        hashes: BTreeMap::new(),
        children,
    }
}

impl Todos {
    /// A project whose group task holds the review leaf.
    fn new(root: &Path) -> Self {
        let mut file = TaskFile::new("Review #2", Kind::Review);
        file.id = TASK.to_string();
        file.todos = vec![todo("prepare"), todo("review")];
        let project_dir = root.join("work").join("app");
        let leaf = task(
            "review-2",
            project_dir.join("tasks").join("review-2"),
            file,
            Vec::new(),
        );
        let mut group_file = TaskFile::new("App", Kind::Other);
        group_file.id = "group".to_string();
        let tree = WorkTree {
            root: root.join("work"),
            projects: vec![Project {
                slug: "app".to_string(),
                file: None,
                task: task("app", project_dir, group_file, vec![leaf]),
            }],
            ..WorkTree::default()
        };
        Self {
            tree: Mutex::new(tree),
        }
    }

    fn state(&self, name: &str) -> TodoState {
        let tree = self.tree.lock().unwrap();
        let task = tree.task_by_id(TASK).unwrap();
        let todos = &task.file.as_ref().unwrap().todos;
        todos.iter().find(|todo| todo.name == name).unwrap().state
    }
}

impl TaskWrites for Todos {
    fn tree(&self, _: &gpui::App) -> Option<Arc<WorkTree>> {
        Some(Arc::new(self.tree.lock().unwrap().clone()))
    }

    fn write(
        &self,
        ctx: WorkContext,
        command: WriteCommand,
        _: &mut gpui::App,
    ) -> gpui::Task<Result<Change, WriteError>> {
        let mut tree = self.tree.lock().unwrap();
        let change = match command(&tree, &ctx) {
            Ok(change) => change,
            Err(refusal) => return gpui::Task::ready(Err(WriteError::Refused(refusal))),
        };
        for write in &change.writes {
            match write {
                Write::Task { file, .. } => {
                    tree.projects[0].task.children[0].file = Some(file.clone());
                }
                other => panic!("unexpected write {other:?}"),
            }
        }
        gpui::Task::ready(Ok(change))
    }

    fn merge_is_ship(&self, _: &Task, _: &gpui::App) -> bool {
        false
    }
}

struct Rig {
    fake: Arc<FakeGitHub>,
    client: Arc<Held>,
    fs: Arc<FakeFs>,
    workspace: Entity<Workspace>,
    session: Entity<PrSession>,
    notes: Entity<NotesFile>,
    todos: Arc<Todos>,
    summary: PathBuf,
    dir: tempfile::TempDir,
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(LoadThemes::JustBase, cx);
        language::language_settings::AllLanguageSettings::register(cx);
        editor::init(cx);
        project::project_settings::ProjectSettings::register(cx);
        project::WorktreeSettings::register(cx);
        workspace::WorkspaceSettings::register(cx);
        command_palette_hooks::init(cx);
        bongos_minibuffer::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

/// A Review tab of `acme/widgets#2` at [`HEAD`] whose notes file holds `notes`, the fake GitHub,
/// and the review task with its todos; the summary lives in a fresh temporary directory.
async fn rig<'a>(notes: &str, cx: &'a mut TestAppContext) -> (Rig, &'a mut VisualTestContext) {
    init_test(cx);
    let fake = Arc::new(FakeGitHub::new());
    fake.set_threads(key(), Vec::new());
    let client = Arc::new(Held {
        inner: fake.clone(),
        release: Mutex::new(None),
    });
    cx.update(|cx| set_gh_client(Some(client.clone()), cx));
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree("/root", serde_json::json!({ "a.rs": "" }))
        .await;
    fs.create_dir(Path::new("/notes")).await.unwrap();
    fs.insert_file(NOTES_PATH, notes.as_bytes().to_vec()).await;
    let project = WorkProject::test(fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update(cx, |workspace, _| crate::register(workspace));

    let dir = tempfile::tempdir().unwrap();
    let session = new_session(&dir, cx);
    let view = cx.new(|cx| {
        ReviewView::with_notes_file(
            session.clone(),
            ViewStateStore::new(dir.path().join("state")),
            Arc::new(FakeClock::at_unix_seconds(1_700_000_000)),
            Some(NOTES_PATH.into()),
            cx,
        )
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    cx.run_until_parked();
    let notes = view.read_with(cx, |view, _| view.notes().cloned().expect("the notes"));
    let summary = summary_path(&dir.path().join("task"), &key());
    let todos = Arc::new(Todos::new(dir.path()));
    (
        Rig {
            fake,
            client,
            fs,
            workspace,
            session,
            notes,
            todos,
            summary,
            dir,
        },
        cx,
    )
}

/// A session of `acme/widgets#2` showing [`HEAD`], in a store of its own.
fn new_session(dir: &tempfile::TempDir, cx: &mut VisualTestContext) -> Entity<PrSession> {
    let objects = ObjectStore::new("git", dir.path().join("mirror"));
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let store = cx.new(|_| ReviewStore::new(objects, dir.path().join("cache"), clock));
    let session: Entity<PrSession> = store.update(cx, |store, cx| {
        store.session(TASK, key(), None, cx).unwrap()
    });
    session.update(cx, |session, cx| session.set_data_for_test(data(HEAD), cx));
    session
}

/// Opens the submit dialog on `session` and `notes`.
fn open_form(
    rig: &Rig,
    session: &Entity<PrSession>,
    notes: &Entity<NotesFile>,
    cx: &mut VisualTestContext,
) -> Entity<SubmitForm> {
    let input = SubmitInput {
        workspace: rig.workspace.downgrade(),
        task_id: TASK.to_string(),
        session: session.clone(),
        notes: Some(notes.clone()),
        summary_path: Some(rig.summary.clone()),
        clock: Arc::new(FakeClock::at_unix_seconds(1_700_000_000)),
        writes: rig.todos.clone(),
    };
    let form = rig.workspace.update_in(cx, |workspace, window, cx| {
        let form = cx.new(|cx| SubmitForm::new(input, window, cx));
        crate::submit_dialog::show(workspace, form.clone(), window, cx);
        form
    });
    cx.run_until_parked();
    form
}

fn form(rig: &Rig, cx: &mut VisualTestContext) -> Entity<SubmitForm> {
    open_form(rig, &rig.session, &rig.notes, cx)
}

fn set_summary(form: &Entity<SubmitForm>, text: &str, cx: &mut VisualTestContext) {
    form.update_in(cx, |form, window, cx| form.set_summary(text, window, cx));
}

fn submit(
    form: &Entity<SubmitForm>,
    cx: &mut VisualTestContext,
) -> gpui::Task<WriteOutcome<String>> {
    let task = form.update_in(cx, |form, window, cx| form.submit(window, cx));
    cx.run_until_parked();
    task
}

fn prompt(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn dialog_open(rig: &Rig, cx: &mut VisualTestContext) -> bool {
    rig.workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<SubmitDialog>(cx).is_some()
    })
}

fn toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
}

fn press(keys: &str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

async fn disk_notes(rig: &Rig) -> String {
    rig.fs.load(Path::new(NOTES_PATH)).await.unwrap()
}

/// The stored state of each note on disk, by id.
async fn states(rig: &Rig) -> Vec<(String, Option<NoteState>)> {
    NotesDoc::parse(&disk_notes(rig).await)
        .notes()
        .iter()
        .map(|note| {
            (
                note.id().unwrap_or_default().to_string(),
                note.state().cloned(),
            )
        })
        .collect()
}

fn read_summary(rig: &Rig) -> Option<String> {
    std::fs::read_to_string(&rig.summary).ok()
}

#[test]
fn the_body_is_the_summary_then_each_folded_note() {
    let folded = FoldedNotes {
        lines: vec![FOLDED_GONE.to_string(), FOLDED_STALE.to_string()],
    };
    assert_eq!(
        compose_body(&format!("  {SUMMARY}\n"), &folded),
        format!("{SUMMARY}\n\n{FOLDED_GONE}\n\n{FOLDED_STALE}")
    );
    assert_eq!(
        compose_body("", &folded),
        format!("{FOLDED_GONE}\n\n{FOLDED_STALE}")
    );
    assert_eq!(compose_body(SUMMARY, &FoldedNotes::default()), SUMMARY);
}

#[test]
fn approve_needs_no_text_and_the_other_verdicts_do() {
    assert_eq!(submit_refusal(Verdict::Approve, ""), None);
    assert_eq!(submit_refusal(Verdict::Comment, "  \n"), Some(NEEDS_TEXT));
    assert_eq!(
        submit_refusal(Verdict::RequestChanges, ""),
        Some(NEEDS_TEXT)
    );
    assert_eq!(submit_refusal(Verdict::Comment, SUMMARY), None);
    assert_eq!(Verdict::Approve.as_event(), "APPROVE");
}

#[test]
fn the_question_names_the_verdict_and_the_notice() {
    assert_eq!(
        submit_prompt(
            Verdict::Comment,
            2,
            Some("2 notes will be added to the summary")
        ),
        "Submit a comment on #2? 2 notes will be added to the summary. "
    );
    assert_eq!(
        submit_prompt(Verdict::Approve, 418, None),
        "Submit an approval on #418? "
    );
}

#[test]
fn the_unposted_rows_list_drafts_and_pr_notes_and_badge_the_folded_ones() {
    let doc = NotesDoc::parse(&notes_text());
    let rows = unposted_rows(&doc, &[modified("a.rs")], &HashSet::default());
    let summary: Vec<(&str, RowBadge, bool)> = rows
        .iter()
        .map(|row| (row.place.as_str(), row.badge, row.postable()))
        .collect();
    assert_eq!(
        summary,
        [
            ("a.rs:2 · right", RowBadge::Draft, true),
            ("gone.rs:41 · right", RowBadge::NotInDiff, false),
            ("a.rs:7 · right", RowBadge::NotInDiff, false),
            ("pull request", RowBadge::Draft, true),
        ]
    );
}

#[gpui::test]
async fn the_body_holds_the_folded_notes_and_the_notice_is_shown_before_the_confirm(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    assert!(dialog_open(&rig, cx));
    let notice = form.read_with(cx, |form, cx| form.folded(cx).notice());
    assert_eq!(
        notice.as_deref(),
        Some("2 notes will be added to the summary")
    );
    set_summary(&form, SUMMARY, cx);

    let submitted = submit(&form, cx);
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Submit a comment on #2? 2 notes will be added to the summary. ")
    );
    assert!(rig.fake.writes().is_empty(), "nothing before the answer");

    press("y", cx);
    let WriteOutcome::Posted(url) = submitted.await else {
        panic!("submitted");
    };
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::SubmitReview {
            key: key(),
            commit: HEAD.into(),
            verdict: Verdict::Comment,
            body: format!("{SUMMARY}\n\n{FOLDED_GONE}\n\n{FOLDED_STALE}"),
        }]
    );
    assert_eq!(
        states(&rig).await,
        [
            ("n1".to_string(), Some(NoteState::Draft)),
            ("n2".to_string(), Some(NoteState::Posted(url.clone()))),
            ("n3".to_string(), Some(NoteState::Posted(url.clone()))),
            ("n4".to_string(), Some(NoteState::Draft)),
        ],
        "the folded notes are posted with the review's address"
    );
    assert_eq!(toast(cx), Some(format!("Submitted the review: {url}")));
}

#[gpui::test]
async fn summary_md_on_disk_never_holds_folded_note_text(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let saved = form.update(cx, |form, cx| form.save_draft(cx));
    saved.await.unwrap();
    assert_eq!(read_summary(&rig).as_deref(), Some(SUMMARY));

    let submitted = submit(&form, cx);
    press("y", cx);
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    let on_disk = read_summary(&rig).unwrap();
    assert_eq!(on_disk, SUMMARY);
    for folded in [GONE_BODY, STALE_BODY, "gone.rs", "a.rs:7"] {
        assert!(
            !on_disk.contains(folded),
            "{folded} stays out of summary.md"
        );
    }
}

#[gpui::test]
async fn no_inline_comment_is_sent(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let submitted = submit(&form, cx);
    press("y", cx);
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    let writes = rig.fake.writes();
    let [RecordedWrite::SubmitReview { body, .. }] = writes.as_slice() else {
        panic!("one review and nothing else: {writes:?}");
    };
    assert!(
        !body.contains(IN_DIFF_BODY),
        "a note still in the diff is not sent with the review"
    );
    assert!(!body.contains("down migration"), "nor a pull request note");
    assert_eq!(
        states(&rig).await[0],
        ("n1".to_string(), Some(NoteState::Draft))
    );
}

#[gpui::test]
async fn a_moved_head_refuses_before_the_question_and_before_the_call(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let moved = "f".repeat(40);

    // Moved before the submit: refused, no question.
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    rig.session.update(cx, |session, cx| {
        session.set_data_for_test(data(&moved), cx)
    });
    let refused = submit(&form, cx);
    assert_eq!(refused.await, WriteOutcome::Refused(HEAD_MOVED.to_string()));
    assert!(HEAD_MOVED.contains("the head moved; refresh first"));
    assert!(prompt(&rig, cx).is_none());
    assert_eq!(
        form.read_with(cx, |form, _| form.error().map(str::to_string)),
        Some(HEAD_MOVED.to_string())
    );

    // Moved while the question is open: `y` sends nothing.
    rig.session
        .update(cx, |session, cx| session.set_data_for_test(data(HEAD), cx));
    let form = self::form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let submitted = submit(&form, cx);
    assert!(prompt(&rig, cx).is_some());
    rig.session.update(cx, |session, cx| {
        session.set_data_for_test(data(&moved), cx)
    });
    press("y", cx);
    assert_eq!(
        submitted.await,
        WriteOutcome::Failed(HEAD_MOVED.to_string())
    );
    assert!(rig.fake.writes().is_empty());
    assert_eq!(disk_notes(&rig).await, notes_text());
}

#[gpui::test]
async fn an_empty_head_says_the_review_is_not_loaded(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    rig.session
        .update(cx, |session, cx| session.set_data_for_test(data(""), cx));
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let refused = submit(&form, cx);
    assert_eq!(refused.await, WriteOutcome::Refused(NOT_LOADED.to_string()));
    assert!(NOT_LOADED.contains("not loaded yet"));
    assert!(!NOT_LOADED.contains("head moved"));
    assert!(prompt(&rig, cx).is_none());
    assert!(rig.fake.writes().is_empty());
}

#[gpui::test]
async fn a_folded_note_edited_while_the_question_is_open_sends_the_confirmed_body(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let submitted = submit(&form, cx);
    assert!(prompt(&rig, cx).is_some());

    // The notes file changes under the open question.
    let edited = notes_text().replace(GONE_BODY, "Something else entirely.");
    rig.fs.insert_file(NOTES_PATH, edited.into_bytes()).await;
    rig.notes
        .update(cx, |notes, cx| notes.reload(cx))
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(
        form.read_with(cx, |form, cx| form.body(cx))
            .contains("Something else entirely."),
        "the dialog sees the edit"
    );

    press("y", cx);
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    let writes = rig.fake.writes();
    let [RecordedWrite::SubmitReview { body, .. }] = writes.as_slice() else {
        panic!("one review: {writes:?}");
    };
    assert_eq!(
        body,
        &format!("{SUMMARY}\n\n{FOLDED_GONE}\n\n{FOLDED_STALE}"),
        "what the user confirmed is sent, not the later edit"
    );
    assert!(!body.contains("Something else entirely."));
}

#[gpui::test]
async fn declining_sends_nothing_and_opens_the_dialog_again(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    for answer in ["n", "enter"] {
        let submitted = submit(&form, cx);
        assert!(prompt(&rig, cx).is_some(), "asked before {answer}");
        press(answer, cx);
        assert_eq!(submitted.await, WriteOutcome::Declined, "{answer}");
        assert!(rig.fake.writes().is_empty(), "{answer} sends nothing");
        assert_eq!(
            disk_notes(&rig).await,
            notes_text(),
            "{answer} marks nothing"
        );
        assert!(dialog_open(&rig, cx), "{answer} opens the dialog again");
        assert_eq!(
            form.read_with(cx, |form, cx| form.summary_text(cx)),
            SUMMARY
        );
    }
}

#[gpui::test]
async fn the_draft_survives_a_new_store(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let saved = form.update(cx, |form, cx| form.save_draft(cx));
    saved.await.unwrap();
    drop(form);

    let session = new_session(&rig.dir, cx);
    let reopened = open_form(&rig, &session, &rig.notes, cx);
    assert_eq!(
        reopened.read_with(cx, |form, cx| form.summary_text(cx)),
        SUMMARY
    );
}

#[gpui::test]
async fn approve_is_sent_as_approve_with_no_text_on_first_use(cx: &mut TestAppContext) {
    let (rig, cx) = rig("", cx).await;
    let form = form(&rig, cx);
    assert!(read_summary(&rig).is_none(), "first use: no summary yet");
    form.update(cx, |form, cx| form.set_verdict(Verdict::Approve, cx));
    let submitted = submit(&form, cx);
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Submit an approval on #2? ")
    );
    press("y", cx);
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    assert_eq!(
        rig.fake.writes(),
        [RecordedWrite::SubmitReview {
            key: key(),
            commit: HEAD.into(),
            verdict: Verdict::Approve,
            body: String::new(),
        }]
    );
    assert_eq!(Verdict::Approve.as_event(), "APPROVE");
    assert!(
        read_summary(&rig).is_none(),
        "an empty summary writes no file"
    );
}

#[gpui::test]
async fn a_comment_with_no_text_is_refused_on_first_use(cx: &mut TestAppContext) {
    let (rig, cx) = rig("", cx).await;
    let form = form(&rig, cx);
    let refused = submit(&form, cx);
    assert_eq!(refused.await, WriteOutcome::Refused(NEEDS_TEXT.to_string()));
    assert!(prompt(&rig, cx).is_none());
    assert!(rig.fake.writes().is_empty());
}

#[gpui::test]
async fn two_submits_at_once_make_one_call(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let (release, held) = oneshot::channel();
    *rig.client.release.lock().unwrap() = Some(held.shared());
    let first = form(&rig, cx);
    set_summary(&first, SUMMARY, cx);
    let submitted = submit(&first, cx);
    press("y", cx);
    assert_eq!(rig.fake.writes().len(), 1, "the first submission left");

    // The same dialog again, and a second dialog on the same pull request.
    let again = submit(&first, cx);
    assert!(matches!(again.await, WriteOutcome::Refused(_)));
    let second = form(&rig, cx);
    set_summary(&second, SUMMARY, cx);
    let other = submit(&second, cx);
    let WriteOutcome::Refused(message) = other.await else {
        panic!("refused while the first is in flight");
    };
    assert!(message.contains("Already submitting"), "{message}");
    assert!(prompt(&rig, cx).is_none(), "refused before the question");

    release.send(()).unwrap();
    cx.run_until_parked();
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    assert_eq!(rig.fake.writes().len(), 1, "one call");
}

#[gpui::test]
async fn a_transient_failure_marks_nothing_posted_and_keeps_the_summary(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    rig.fake.fail_next(
        Operation::SubmitReview,
        GhError::Other("HTTP 502".to_string()),
    );
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let submitted = submit(&form, cx);
    press("y", cx);
    let outcome = submitted.await;
    assert!(matches!(outcome, WriteOutcome::Unknown(_)), "{outcome:?}");
    assert!(rig.fake.writes().is_empty());
    assert_eq!(
        disk_notes(&rig).await,
        notes_text(),
        "nothing marked posted"
    );
    assert_eq!(
        form.read_with(cx, |form, cx| form.summary_text(cx)),
        SUMMARY
    );
    assert_eq!(read_summary(&rig).as_deref(), Some(SUMMARY), "kept on disk");
    let error = form.read_with(cx, |form, _| form.error().map(str::to_string));
    let error = error.expect("an error");
    assert!(error.contains(CHECK_GITHUB), "{error}");
    assert!(
        error.contains("check the pull request on GitHub"),
        "{error}"
    );
    assert!(dialog_open(&rig, cx));
}

#[gpui::test]
async fn a_crash_between_the_submit_and_the_marking_leaves_the_folded_notes_unposted(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    // The submission reaches GitHub and the app stops before its answer is handled.
    let (_release, held) = oneshot::channel::<()>();
    *rig.client.release.lock().unwrap() = Some(held.shared());
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let _submitted = submit(&form, cx);
    press("y", cx);
    assert_eq!(rig.fake.writes().len(), 1, "the review exists on GitHub");
    assert_eq!(disk_notes(&rig).await, notes_text(), "nothing marked yet");

    // After a restart, the next submit lists them again.
    let notes = cx.new(|cx| NotesFile::new(rig.fs.clone(), PathBuf::from(NOTES_PATH), key(), cx));
    cx.run_until_parked();
    let session = new_session(&rig.dir, cx);
    let next = open_form(&rig, &session, &notes, cx);
    let folded = next.read_with(cx, |form, cx| form.folded(cx));
    assert_eq!(folded.lines, [FOLDED_GONE, FOLDED_STALE]);
    let badges: Vec<RowBadge> = next.read_with(cx, |form, cx| {
        form.rows(cx).iter().map(|row| row.badge).collect()
    });
    assert_eq!(
        badges.iter().filter(|b| **b == RowBadge::NotInDiff).count(),
        2
    );
}

#[gpui::test]
async fn after_a_submit_y_marks_the_review_todo_done(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let submitted = submit(&form, cx);
    press("y", cx);
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    cx.run_until_parked();
    assert_eq!(prompt(&rig, cx).as_deref(), Some(TODO_QUESTION));
    assert_eq!(rig.todos.state("review"), TodoState::Open);
    press("y", cx);
    assert_eq!(rig.todos.state("review"), TodoState::Done);
    assert_eq!(rig.todos.state("prepare"), TodoState::Open);
}

#[gpui::test]
async fn after_a_submit_n_leaves_the_review_todo_open(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let submitted = submit(&form, cx);
    press("y", cx);
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    cx.run_until_parked();
    assert_eq!(prompt(&rig, cx).as_deref(), Some(TODO_QUESTION));
    press("n", cx);
    assert!(prompt(&rig, cx).is_none());
    assert_eq!(rig.todos.state("review"), TodoState::Open);
}

#[gpui::test]
async fn after_a_submit_enter_takes_the_preselected_yes(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    let submitted = submit(&form, cx);
    press("y", cx);
    assert!(matches!(submitted.await, WriteOutcome::Posted(_)));
    cx.run_until_parked();
    assert_eq!(prompt(&rig, cx).as_deref(), Some(TODO_QUESTION));
    press("enter", cx);
    assert_eq!(rig.todos.state("review"), TodoState::Done);
}

#[gpui::test]
async fn post_on_a_row_posts_that_note_alone_and_marks_the_row_posted(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    let posted = form.update_in(cx, |form, window, cx| form.post_row(0, window, cx));
    cx.run_until_parked();
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Post this note as a new thread on a.rs:2 (new)? “Use half-even here.” ")
    );
    assert!(rig.fake.writes().is_empty());
    press("y", cx);
    posted.await;
    cx.run_until_parked();
    let writes = rig.fake.writes();
    let [RecordedWrite::NewThread { thread, .. }] = writes.as_slice() else {
        panic!("one thread for that note: {writes:?}");
    };
    assert_eq!(
        (thread.path.as_str(), thread.line, thread.body.as_str()),
        ("a.rs", 2, IN_DIFF_BODY)
    );
    let rows = form.read_with(cx, |form, cx| form.rows(cx));
    assert_eq!(rows[0].badge, RowBadge::Posted);
    assert!(!rows[0].postable());
    assert!(dialog_open(&rig, cx), "the dialog is back");
    // The folded notes stay unposted until the review is submitted.
    assert_eq!(
        states(&rig).await[1],
        ("n2".to_string(), Some(NoteState::Draft))
    );
}

#[gpui::test]
async fn the_dialog_draws_and_its_primary_button_asks_first(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(), cx).await;
    let form = form(&rig, cx);
    set_summary(&form, SUMMARY, cx);
    form.update(cx, |form, cx| form.set_verdict(Verdict::RequestChanges, cx));
    cx.run_until_parked();
    let bounds = cx
        .debug_bounds("review-submit-primary")
        .expect("the dialog is drawn with its primary button");
    cx.simulate_click(bounds.center(), gpui::Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        prompt(&rig, cx).as_deref(),
        Some("Submit a request for changes on #2? 2 notes will be added to the summary. ")
    );
    assert!(rig.fake.writes().is_empty());
    press("n", cx);
    assert!(rig.fake.writes().is_empty());
}
