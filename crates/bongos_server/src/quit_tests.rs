//! Quitting with the session on: the list and its question in a real window, each answer, the
//! live runs' keep-or-stop choice through a fake host, and the command line's quit.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_minibuffer::ReadKeyView;
use bongos_server_model::{QuitChoice, QuitSummary};
use editor::Editor;
use futures::channel::{mpsc, oneshot};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Entity, Focusable as _, Task, TestAppContext,
    VisualTestContext,
};
use language::Buffer;
use util::path;
use workspace::{AppState, MinibufferRouting, OpenResult};

use crate::quit::{self, CliReply, QuitHost, RunsSettled};
use crate::session_tests::{Harness, init_harness, open_editor, open_window, set_server_enabled};
use crate::{RECOVERY_DEBOUNCE, RecoveryRecord};

/// Stands in for the app: the chats and runs it reports, the keep-or-stop answer it gives, and
/// the quits it was asked for.
#[derive(Default)]
struct FakeHost {
    chats: RefCell<Vec<String>>,
    runs: RefCell<Vec<String>>,
    /// The window each keep-or-stop choice was asked in (`None`: answered without asking).
    settled_in: RefCell<Vec<Option<AnyWindowHandle>>>,
    settle_answer: RefCell<Option<RunsSettled>>,
    /// Quits with nothing listed, through the app's own quit.
    unasked_quits: Cell<usize>,
    /// Quits after the answer, which close the workspaces without asking.
    quits: Cell<usize>,
    /// Whether the app's quit runs until the test ends it through `held_quit`.
    hold_quits: Cell<bool>,
    held_quit: RefCell<Option<oneshot::Sender<Result<()>>>>,
    /// The recovery directory, and the texts of its files as the app's quit began.
    recovery_dir: RefCell<Option<PathBuf>>,
    recovery_at_quit: RefCell<Vec<String>>,
}

impl QuitHost for FakeHost {
    fn live_chats(&self, _: &App) -> Vec<String> {
        self.chats.borrow().clone()
    }

    fn live_runs(&self, _: &mut App) -> Vec<String> {
        self.runs.borrow().clone()
    }

    fn settle_runs(&self, window: Option<AnyWindowHandle>, _: &mut App) -> Task<RunsSettled> {
        self.settled_in.borrow_mut().push(window);
        let answer = self
            .settle_answer
            .borrow()
            .clone()
            .unwrap_or(RunsSettled::Proceed);
        Task::ready(answer)
    }

    fn ensure_window(&self, _: &mut App) -> Task<Result<()>> {
        Task::ready(Err(anyhow::anyhow!("the tests open their windows")))
    }

    fn quit_unasked(&self, _: &mut App) {
        self.unasked_quits.set(self.unasked_quits.get() + 1);
    }

    fn quit_now(&self, cx: &mut App) -> Task<Result<()>> {
        self.quits.set(self.quits.get() + 1);
        if let Some(dir) = self.recovery_dir.borrow().as_ref() {
            let mut texts = recovery_records(dir)
                .into_iter()
                .map(|record| record.text)
                .collect::<Vec<_>>();
            texts.sort();
            *self.recovery_at_quit.borrow_mut() = texts;
        }
        // Writes no recovery file: the quit must have written them before it gets here.
        if !self.hold_quits.get() {
            return Task::ready(Ok(()));
        }
        let (finish, finished) = oneshot::channel();
        *self.held_quit.borrow_mut() = Some(finish);
        cx.spawn(async move |_| {
            finished
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!("dropped")))
        })
    }
}

type Echoes = Rc<RefCell<Vec<String>>>;

struct Test {
    app_state: Arc<AppState>,
    harness: Harness,
    host: Rc<FakeHost>,
    echoes: Echoes,
}

async fn init_test(cx: &mut TestAppContext) -> Test {
    let (app_state, harness) = init_harness(cx).await;
    let echoes = Echoes::default();
    let log = echoes.clone();
    let host = Rc::new(FakeHost::default());
    *host.recovery_dir.borrow_mut() = Some(harness.recovery_dir());
    let installed = host.clone();
    cx.update(|cx| {
        cx.default_global::<MinibufferRouting>()
            .set_message_hook(Some(Rc::new(move |_, _, text, _| {
                log.borrow_mut().push(text.to_string());
                true
            })));
        quit::set_host(installed, cx);
    });
    set_server_enabled(true, cx);
    Test {
        app_state,
        harness,
        host,
        echoes,
    }
}

fn edit(buffer: &Entity<Buffer>, cx: &mut TestAppContext) {
    buffer.update(cx, |buffer, cx| buffer.edit([(0..0, "edited ")], None, cx));
    cx.run_until_parked();
}

fn is_dirty(buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> bool {
    buffer.read_with(cx, |buffer, _| buffer.is_dirty())
}

fn start_quit(cx: &mut TestAppContext) {
    cx.update(quit::quit);
    cx.run_until_parked();
}

fn press(window: &OpenResult, keys: &str, cx: &mut TestAppContext) {
    let mut window = VisualTestContext::from_window(window.window.into(), cx);
    window.simulate_keystrokes(keys);
    window.run_until_parked();
}

/// The read-key question open in the window, if one is.
fn open_question(window: &OpenResult, cx: &mut TestAppContext) -> Option<String> {
    window.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_modal::<ReadKeyView>(cx)
            .map(|view| view.read(cx).prompt_text().to_string())
    })
}

fn is_asking(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| quit::is_asking(cx))
}

fn is_quitting(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| quit::is_quitting(cx))
}

async fn file_text(test: &Test, name: &str) -> String {
    let path = PathBuf::from(path!("/root")).join(name);
    test.app_state.fs.load(&path).await.unwrap()
}

fn recovery_records(dir: &Path) -> Vec<RecoveryRecord> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("reading {dir:?}: {error}"),
    };
    entries
        .map(|entry| {
            let bytes = std::fs::read(entry.unwrap().path()).unwrap();
            serde_json::from_slice(&bytes).unwrap()
        })
        .collect()
}

fn advance_past_debounce(cx: &mut TestAppContext) {
    cx.executor().advance_clock(RECOVERY_DEBOUNCE * 2);
    cx.run_until_parked();
}

/// Opens an untitled buffer in a focused tab of the window.
fn open_untitled(window: &OpenResult, cx: &mut TestAppContext) -> Entity<Buffer> {
    let project = window
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    let buffer = project.update(cx, |project, cx| {
        project.create_local_buffer("", None, false, cx)
    });
    let workspace = window.workspace.clone();
    let tab_buffer = buffer.clone();
    window
        .window
        .update(cx, |_, window, cx| {
            let editor = cx.new(|cx| Editor::for_buffer(tab_buffer, Some(project), window, cx));
            workspace.update(cx, |workspace, cx| {
                workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            });
            window.focus(&editor.focus_handle(cx), cx);
        })
        .unwrap();
    cx.run_until_parked();
    buffer
}

/// Starts a command line quit and returns what it answered so far and the sender of its answers.
fn quit_from_cli(
    force: bool,
    interactive: bool,
    cx: &mut TestAppContext,
) -> (
    Rc<RefCell<Vec<CliReply>>>,
    mpsc::UnboundedSender<QuitChoice>,
) {
    let replies = Rc::new(RefCell::new(Vec::new()));
    let (answers_tx, answers) = mpsc::unbounded();
    let log = replies.clone();
    cx.spawn(|mut cx| async move {
        let reply = Rc::new(move |reply| log.borrow_mut().push(reply));
        quit::quit_from_cli(force, interactive, answers, reply, &mut cx).await;
    })
    .detach();
    cx.run_until_parked();
    (replies, answers_tx)
}

#[gpui::test]
async fn test_nothing_pending_quits_at_once(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    assert!(!is_dirty(&buffer, cx));
    assert!(cx.update(|cx| quit::takes_over(cx)));

    start_quit(cx);

    assert_eq!(open_question(&window, cx), None, "nothing to ask about");
    assert_eq!(test.host.unasked_quits.get(), 1, "the app's own quit runs");
    assert!(!is_quitting(cx));

    // A command line quit with nothing pending exits 0 at once.
    let (replies, _answers) = quit_from_cli(false, false, cx);
    assert_eq!(*replies.borrow(), vec![CliReply::Exit(0)]);
    assert_eq!(test.host.quits.get(), 1);
    assert!(!is_quitting(cx), "the flag clears once the quit ran");

    // With the server off the quit is the app's, untouched.
    set_server_enabled(false, cx);
    assert!(!cx.update(|cx| quit::takes_over(cx)));
}

#[gpui::test]
async fn test_summary_names_buffers_chats_and_runs_and_discard_asks_keep_or_stop(
    cx: &mut TestAppContext,
) {
    let test = init_test(cx).await;
    *test.host.chats.borrow_mut() = vec!["review".to_string()];
    *test.host.runs.borrow_mut() = vec!["build (proj)".to_string()];
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    let (_, b) = open_editor(&window, "b.txt", cx).await;
    edit(&a, cx);
    edit(&b, cx);

    assert_eq!(
        cx.update(quit::summary),
        QuitSummary {
            unsaved: vec!["a.txt".to_string(), "b.txt".to_string()],
            chats: vec!["review".to_string()],
            runs: vec!["build (proj)".to_string()],
        }
    );
    start_quit(cx);
    let question = open_question(&window, cx).expect("the quit asks in the window");
    for name in ["a.txt", "b.txt", "review", "build (proj)"] {
        assert!(question.contains(name), "{name} missing from {question:?}");
    }
    assert!(
        test.host.settled_in.borrow().is_empty(),
        "nothing before the answer"
    );

    press(&window, "d", cx);

    assert_eq!(
        *test.host.settled_in.borrow(),
        vec![Some(AnyWindowHandle::from(window.window))],
        "after the discard the runs' keep-or-stop choice is asked in the window"
    );
    assert_eq!(test.host.quits.get(), 1);
    assert!(!is_dirty(&a, cx) && !is_dirty(&b, cx));

    // Cancelling that choice cancels the quit and leaves the next one free to ask.
    *test.host.settle_answer.borrow_mut() = Some(RunsSettled::Cancel(None));
    edit(&a, cx);
    start_quit(cx);
    press(&window, "d", cx);
    assert_eq!(test.host.settled_in.borrow().len(), 2);
    assert_eq!(test.host.quits.get(), 1, "no second quit");
    assert!(!is_quitting(cx));
}

#[gpui::test]
async fn test_default_and_ctrl_g_cancel(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, cx);

    for cancel in ["enter", "ctrl-g", "c"] {
        start_quit(cx);
        assert!(open_question(&window, cx).is_some());
        assert!(is_asking(cx));

        // A second quit while asking is ignored: the same question stays.
        start_quit(cx);
        assert!(open_question(&window, cx).is_some());
        assert_eq!(test.host.unasked_quits.get() + test.host.quits.get(), 0);

        press(&window, cancel, cx);
        assert_eq!(
            open_question(&window, cx),
            None,
            "{cancel} ends the question"
        );
        assert!(!is_asking(cx), "{cancel} clears the flag");
        assert!(!is_quitting(cx));
    }
    assert_eq!(test.host.quits.get(), 0, "nothing quit");
    assert!(is_dirty(&buffer, cx));
    assert_eq!(file_text(&test, "a.txt").await, "alpha\nsecond\n");
}

/// A key bound to the quit runs it while its window is being updated, the window the question
/// then goes to: the question still opens there, and the next key answers it.
#[gpui::test]
async fn test_quit_from_inside_the_window_asks_there(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, buffer) = open_editor(&window, "a.txt", cx).await;
    edit(&buffer, cx);

    window
        .window
        .update(cx, |_, _, cx| quit::quit(cx))
        .unwrap();
    cx.run_until_parked();

    assert!(
        open_question(&window, cx).is_some(),
        "the quit asks in the window it came from"
    );
    assert!(is_asking(cx));
    press(&window, "c", cx);
    assert_eq!(open_question(&window, cx), None);
    assert!(!is_asking(cx));
    assert_eq!(test.host.quits.get(), 0, "nothing quit");
    assert!(is_dirty(&buffer, cx));
}

#[gpui::test]
async fn test_save_all_writes_every_dirty_buffer_then_quits(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    edit(&a, cx);
    // b's tab is gone; only the session still holds its unsaved edit.
    let (editor, b) = open_editor(&window, "b.txt", cx).await;
    edit(&b, cx);
    drop(editor);
    crate::session_tests::remove_active_tab(&window, cx);
    advance_past_debounce(cx);
    assert_eq!(recovery_records(&test.harness.recovery_dir()).len(), 2);

    start_quit(cx);
    press(&window, "s", cx);

    assert_eq!(file_text(&test, "a.txt").await, "edited alpha\nsecond\n");
    assert_eq!(file_text(&test, "b.txt").await, "edited beta\n");
    assert!(!is_dirty(&a, cx) && !is_dirty(&b, cx));
    assert_eq!(test.host.quits.get(), 1);
    assert!(
        test.host.settled_in.borrow().is_empty(),
        "no live run to ask about"
    );
    assert!(recovery_records(&test.harness.recovery_dir()).is_empty());
    assert!(!is_quitting(cx));
    assert!(
        !cx.update(|cx| workspace::quit_answered(cx)),
        "reset once the quit ran"
    );
}

#[gpui::test]
async fn test_failed_save_cancels_with_an_echo_naming_the_file(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    let (_, b) = open_editor(&window, "b.txt", cx).await;
    edit(&a, cx);
    edit(&b, cx);
    // A directory now stands where a.txt was, so its save cannot write it.
    let file = PathBuf::from(path!("/root/a.txt"));
    let fs = test.app_state.fs.clone();
    fs.remove_file(&file, fs::RemoveOptions::default())
        .await
        .unwrap();
    fs.create_dir(&file).await.unwrap();
    cx.run_until_parked();

    start_quit(cx);
    press(&window, "s", cx);

    let echo = test.echoes.borrow().last().cloned().unwrap_or_default();
    assert!(
        echo.contains("Could not save a.txt"),
        "the echo names the file: {echo:?}"
    );
    assert_eq!(test.host.quits.get(), 0, "no quit");
    assert!(!is_quitting(cx), "the flag clears on the failure");
    assert!(is_dirty(&a, cx), "a.txt keeps its edit");
    advance_past_debounce(cx);
    let records = recovery_records(&test.harness.recovery_dir());
    assert!(
        records
            .iter()
            .any(|record| record.text == "edited alpha\nsecond\n"),
        "a.txt's edit stays in its recovery file"
    );

    // The next quit asks again.
    start_quit(cx);
    assert!(open_question(&window, cx).is_some());
}

#[gpui::test]
async fn test_discard_leaves_no_recovery_or_hot_exit_text(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    edit(&a, cx);
    let untitled = open_untitled(&window, cx);
    edit(&untitled, cx);
    advance_past_debounce(cx);
    assert_eq!(recovery_records(&test.harness.recovery_dir()).len(), 2);

    start_quit(cx);
    press(&window, "d", cx);

    assert_eq!(test.host.quits.get(), 1);
    assert_eq!(
        file_text(&test, "a.txt").await,
        "alpha\nsecond\n",
        "nothing saved"
    );
    assert!(!is_dirty(&a, cx), "a.txt was reloaded from disk");
    assert!(
        recovery_records(&test.harness.recovery_dir()).is_empty(),
        "no recovery file brings them back"
    );
    // Nothing a workspace would keep as unsaved text for the next start: no tab is dirty and
    // the untitled buffer's tab is gone.
    window.workspace.read_with(cx, |workspace, cx| {
        for item in workspace.items(cx) {
            assert!(!item.is_dirty(cx), "a tab still holds unsaved text");
            if let Some(editor) = item.act_as::<Editor>(cx) {
                assert_ne!(
                    editor.read(cx).buffer().read(cx).as_singleton(),
                    Some(untitled.clone()),
                    "the untitled tab closed"
                );
            }
        }
    });
    let session = crate::session_tests::session(cx);
    session.read_with(cx, |session, cx| {
        assert!(session.dirty_buffers(cx).is_empty());
    });
}

#[gpui::test]
async fn test_cli_non_interactive_refuses_with_exit_1_and_the_list(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    edit(&a, cx);
    let expected = QuitSummary {
        unsaved: vec!["a.txt".to_string()],
        ..QuitSummary::default()
    };

    let (replies, _answers) = quit_from_cli(false, false, cx);

    assert_eq!(
        *replies.borrow(),
        vec![CliReply::Blockers(expected.clone()), CliReply::Exit(1)]
    );
    assert_eq!(test.host.quits.get(), 0);
    assert!(!is_quitting(cx), "nothing waits for an answer");
    assert!(is_dirty(&a, cx));

    // An interactive one while the window asks gets the same list and waits for that answer.
    start_quit(cx);
    let (replies, _answers) = quit_from_cli(false, true, cx);
    assert_eq!(*replies.borrow(), vec![CliReply::Blockers(expected)]);
    press(&window, "c", cx);
    assert_eq!(
        replies.borrow().last(),
        Some(&CliReply::Exit(1)),
        "a cancel is not exit 0"
    );
    assert!(!is_quitting(cx));

    // Its own answer drives the quit; a client that goes away without one cancels.
    let (replies, answers) = quit_from_cli(false, true, cx);
    drop(answers);
    cx.run_until_parked();
    assert_eq!(replies.borrow().last(), Some(&CliReply::Exit(1)));
    assert!(!is_asking(cx));
    let (replies, answers) = quit_from_cli(false, true, cx);
    answers.unbounded_send(QuitChoice::SaveAll).unwrap();
    cx.run_until_parked();
    assert_eq!(replies.borrow().last(), Some(&CliReply::Exit(0)));
    assert_eq!(file_text(&test, "a.txt").await, "edited alpha\nsecond\n");
    assert_eq!(test.host.quits.get(), 1);
}

#[gpui::test]
async fn test_force_quits_keeping_recovery_files(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    *test.host.runs.borrow_mut() = vec!["build (proj)".to_string()];
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    edit(&a, cx);
    // An unsaved buffer that no editor tab ever showed: the store did not watch it yet.
    let project = window
        .workspace
        .read_with(cx, |workspace, _| workspace.project().clone());
    let b = project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/root/b.txt"), cx)
        })
        .await
        .unwrap();
    edit(&b, cx);

    let (replies, _answers) = quit_from_cli(true, false, cx);

    assert_eq!(*replies.borrow(), vec![CliReply::Exit(0)]);
    assert_eq!(test.host.quits.get(), 1);
    assert_eq!(
        *test.host.settled_in.borrow(),
        vec![None],
        "the runs are settled without asking"
    );
    assert_eq!(open_question(&window, cx), None, "nothing is asked");
    assert_eq!(
        file_text(&test, "a.txt").await,
        "alpha\nsecond\n",
        "nothing saved"
    );
    assert_eq!(file_text(&test, "b.txt").await, "beta\n");
    let mut texts = recovery_records(&test.harness.recovery_dir())
        .into_iter()
        .map(|record| record.text)
        .collect::<Vec<_>>();
    texts.sort();
    assert_eq!(
        texts,
        vec![
            "edited alpha\nsecond\n".to_string(),
            "edited beta\n".to_string()
        ],
        "every unsaved edit is in a recovery file"
    );
    assert_eq!(
        *test.host.recovery_at_quit.borrow(),
        texts,
        "the recovery files were on disk before the app's quit began"
    );
    assert!(is_dirty(&a, cx) && is_dirty(&b, cx));
}

#[gpui::test]
async fn test_save_all_never_writes_over_a_file_changed_on_disk(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    let (_, b) = open_editor(&window, "b.txt", cx).await;
    edit(&a, cx);
    edit(&b, cx);
    // Another program writes a.txt while it has unsaved edits.
    test.app_state
        .fs
        .write(Path::new(path!("/root/a.txt")), b"changed elsewhere\n")
        .await
        .unwrap();
    cx.run_until_parked();
    assert!(a.read_with(cx, |buffer, _| buffer.has_conflict()));

    start_quit(cx);
    press(&window, "s", cx);

    let echo = test.echoes.borrow().last().cloned().unwrap_or_default();
    assert!(
        echo.contains("Could not save a.txt") && echo.contains("changed on disk"),
        "the echo names the file and why: {echo:?}"
    );
    assert_eq!(test.host.quits.get(), 0, "no quit");
    assert!(!is_quitting(cx));
    assert_eq!(
        file_text(&test, "a.txt").await,
        "changed elsewhere\n",
        "the other program's text stays"
    );
    assert!(is_dirty(&a, cx), "a.txt keeps its edit");
    assert_eq!(file_text(&test, "b.txt").await, "beta\n", "nothing saved");

    // An untitled buffer cannot be saved either: it can only be discarded, or the quit cancelled.
    let reloaded = a.update(cx, |buffer, cx| buffer.reload(cx));
    cx.run_until_parked();
    reloaded.await.unwrap();
    assert!(!is_dirty(&a, cx));
    let untitled = open_untitled(&window, cx);
    edit(&untitled, cx);
    start_quit(cx);
    press(&window, "s", cx);
    let echo = test.echoes.borrow().last().cloned().unwrap_or_default();
    assert!(
        echo.contains("untitled") && echo.contains("can only be discarded or the quit cancelled"),
        "{echo:?}"
    );
    assert_eq!(test.host.quits.get(), 0);
    assert!(!is_quitting(cx));
}

#[gpui::test]
async fn test_cli_quit_while_the_app_quits_exits_0_at_once(cx: &mut TestAppContext) {
    let test = init_test(cx).await;
    let window = open_window(&test.app_state, cx).await;
    let (_, a) = open_editor(&window, "a.txt", cx).await;
    test.host.hold_quits.set(true);

    // Nothing pending: the app's quit begins and runs on.
    let (replies, _answers) = quit_from_cli(false, false, cx);
    assert_eq!(*replies.borrow(), vec![CliReply::Exit(0)]);
    assert_eq!(test.host.quits.get(), 1);
    assert!(is_quitting(cx));

    // An edit lands while it runs. Every later quit is told the app quits, and none waits.
    edit(&a, cx);
    for (force, interactive) in [(true, false), (false, false), (false, true)] {
        let (replies, _answers) = quit_from_cli(force, interactive, cx);
        assert_eq!(
            *replies.borrow(),
            vec![CliReply::Exit(0)],
            "force {force}, interactive {interactive}"
        );
    }
    start_quit(cx);
    assert_eq!(
        open_question(&window, cx),
        None,
        "a window's quit is ignored"
    );
    assert_eq!(test.host.quits.get(), 1, "the app's quit runs once");

    // The app's quit fails: the app keeps running and the next quit asks.
    let finish = test.host.held_quit.borrow_mut().take().unwrap();
    finish.send(Err(anyhow::anyhow!("a window refused"))).ok();
    cx.run_until_parked();
    assert!(!is_quitting(cx));
    assert!(!cx.update(|cx| workspace::quit_answered(cx)));
    start_quit(cx);
    assert!(open_question(&window, cx).is_some());
}
