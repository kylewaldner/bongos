//! Tests of the history modal over a capture store with a fake clock; no pty. The sessions are
//! the real minibuffer's, driven with its actions.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_buffers::ScratchBuffers;
use bongos_buffers_core::live::{self, BufferKind};
use bongos_buffers_model::{KillCheck, ModeName, RestoreRecord, ShowRule};
use bongos_minibuffer::SessionView;
use bongos_terminal_capture::{CaptureHandle, FakeClock, LocalTime, Mark, Stream, StreamChoice};
use chrono::{FixedOffset, TimeDelta, TimeZone};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, SharedString, Task,
    TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use settings::SettingsStore;
use terminal_view::TerminalView;
use workspace::item::ItemHandle;
use workspace::{AppState, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use super::*;
use crate::output::{LastToast, NO_BOUNDARIES, NO_COMMANDS, NO_MARKS, SCRATCH_BASE_NAME};

fn start() -> LocalTime {
    FixedOffset::west_opt(5 * 3600)
        .unwrap()
        .with_ymd_and_hms(2031, 3, 4, 9, 0, 0)
        .unwrap()
}

struct Store {
    handle: CaptureHandle,
    clock: Arc<FakeClock>,
}

impl Store {
    fn new() -> Self {
        let clock = Arc::new(FakeClock::new(start()));
        Self {
            handle: bongos_terminal_capture::new_handle(clock.clone()),
            clock,
        }
    }

    fn begin(&self, command: &str, cwd: &str, seconds: i64) {
        self.clock.advance(TimeDelta::seconds(seconds));
        let mut store = self.handle.lock();
        store.push_mark(Mark::PromptStart);
        store.push_mark(Mark::CommandStart {
            cwd: PathBuf::from(cwd),
            command: command.to_string(),
        });
        store.push_mark(Mark::OutputStart);
    }

    fn end(&self, exit: Option<i32>) {
        self.handle.lock().push_mark(Mark::CommandEnd { exit });
    }

    fn run(&self, command: &str, cwd: &str, seconds: i64, stdout: &[u8], exit: Option<i32>) {
        self.begin(command, cwd, seconds);
        self.handle.lock().push_output(Stream::Stdout, stdout);
        self.end(exit);
    }

    fn records(&self) -> Vec<CommandRecord> {
        snapshot_all(&self.handle).records
    }
}

fn texts(record: &Candidate) -> Vec<String> {
    record
        .cells
        .iter()
        .map(|cell| cell.text.to_string())
        .collect()
}

struct Env {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
    store: Store,
    _window: WindowHandle<MultiWorkspace>,
}

/// A window whose active pane holds a terminal view with a capture store on a fake clock.
async fn open_window(cx: &mut TestAppContext) -> Env {
    open_window_with(cx, true).await
}

/// As [`open_window`]; without `capture` the terminal has no capture store (shell integration
/// off), and `Env::store` is a store the terminal does not feed.
async fn open_window_with(cx: &mut TestAppContext, capture: bool) -> Env {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_buffers_core::init(cx);
        bongos_buffers::init(cx);
        bongos_minibuffer::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|settings, cx| {
            settings.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![MINIBUFFER_NAME.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&workspace.focus_handle(cx), cx);
    });
    let clock = Arc::new(FakeClock::new(start()));
    let terminal = cx.update(|_, cx| {
        let clock = clock.clone();
        cx.new(|cx| {
            let builder = terminal::TerminalBuilder::new_display_only(
                Default::default(),
                terminal::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                util::paths::PathStyle::local(),
            );
            if capture {
                builder.with_capture("nonce", clock).subscribe(cx)
            } else {
                builder.subscribe(cx)
            }
        })
    });
    let store = if capture {
        let handle = terminal.read_with(&cx, |terminal, _| terminal.capture().unwrap());
        Store { handle, clock }
    } else {
        Store::new()
    };
    let project = workspace.read_with(&cx, |workspace, _| workspace.project().clone());
    workspace.update_in(&mut cx, |workspace, window, cx| {
        let view = cx.new(|cx| {
            TerminalView::new(
                terminal.clone(),
                workspace.weak_handle(),
                None,
                project.downgrade(),
                window,
                cx,
            )
        });
        workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
    });
    cx.run_until_parked();
    Env {
        workspace,
        cx,
        store,
        _window: window,
    }
}

impl Env {
    fn press(&mut self, action: impl gpui::Action) {
        self.cx.dispatch_action(action);
        self.cx.run_until_parked();
    }

    fn open_history(&mut self) {
        self.press(History);
    }

    fn session_open(&mut self) -> bool {
        self.workspace
            .read_with(&self.cx, |workspace, cx| {
                workspace.active_modal::<SessionView>(cx)
            })
            .is_some()
    }

    fn confirm(&mut self) {
        self.press(minibuffer::Confirm);
    }

    /// Answers the records session as it stands, the stream session with its first row (both)
    /// and the destination session with the row `down` rows below its first.
    fn finish(&mut self, down: usize) {
        self.confirm();
        self.confirm();
        for _ in 0..down {
            self.press(minibuffer::SelectNext);
        }
        self.confirm();
    }

    fn scratch_text(&mut self, name: &str) -> Option<String> {
        self.cx.update(|_, cx| {
            let registry = ScratchBuffers::global(cx)?;
            let entry = registry.read(cx).get(name)?;
            Some(entry.buffer.read(cx).text())
        })
    }

    fn last_toast(&mut self) -> Option<String> {
        self.cx
            .update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
    }

    fn scratch_names(&mut self) -> Vec<String> {
        self.cx.update(|_, cx| open_scratch_names(cx))
    }
}

fn newest_ring(cx: &mut VisualTestContext) -> Option<bongos_emacs_model::kill_ring::Entry> {
    cx.update(|_, cx| editor::kill_ring::read(cx).and_then(|ring| ring.newest().cloned()))
}

#[test]
fn rows_are_newest_first_with_directory_exit_and_local_start_time() {
    let store = Store::new();
    store.run("ls", "/home/u/proj", 0, b"a", Some(0));
    store.run("make", "/home/u", 65, b"b", Some(2));
    store.begin("sleep 9", "/srv", 65);
    let rows = rows(&store.records(), Some(Path::new("/home/u")));
    let primary: Vec<&str> = rows.iter().map(|row| row.primary.as_ref()).collect();
    assert_eq!(primary, ["sleep 9", "make", "ls"]);
    // The fake clock is at UTC-5 and reads 09:00:00 at the start; the text is that offset's.
    assert_eq!(texts(&rows[0]), ["/srv", "running", "09:02:10"]);
    assert_eq!(texts(&rows[1]), ["~", "2", "09:01:05"]);
    assert_eq!(texts(&rows[2]), ["~/proj", "0", "09:00:00"]);
    assert!(rows[2].cells[0].filter, "the directory is narrowed");
    assert!(!rows[2].cells[1].filter && !rows[2].cells[2].filter);
    assert_eq!(rows[0].value.downcast_ref::<u64>(), Some(&3));
    let exits = Store::new();
    exits.run("true", "/x", 0, b"", None);
    assert_eq!(exit_label(&exits.records()[0]), "-");
    assert_eq!(columns().len(), 3);
}

#[gpui::test]
async fn typing_narrows_by_command_and_directory(cx: &mut TestAppContext) {
    let mut env = open_window(cx).await;
    env.store.run("ls", "/work/proj", 0, b"listing", Some(0));
    env.store.run("make", "/work/other", 1, b"built", Some(0));
    env.open_history();
    assert!(env.session_open());
    // "proj" is only in the directory of the older command.
    env.cx.simulate_input("proj");
    env.cx.run_until_parked();
    env.finish(0);
    env.cx.run_until_parked();
    assert_eq!(
        env.scratch_text(SCRATCH_BASE_NAME).as_deref(),
        Some("listing")
    );
}

#[gpui::test]
async fn two_picked_records_arrive_in_run_order_with_headings_in_a_new_scratch_buffer(
    cx: &mut TestAppContext,
) {
    let mut env = open_window(cx).await;
    env.store.run("first", "/w", 0, b"one\n", Some(0));
    env.store.run("second", "/w", 1, b"two\n", Some(0));
    env.open_history();
    // The newest row is first: mark it and the next one.
    env.press(minibuffer::ToggleMark);
    env.press(minibuffer::SelectNext);
    env.press(minibuffer::ToggleMark);
    // The scratch buffer is the first destination.
    env.finish(0);
    env.cx.run_until_parked();
    assert_eq!(
        env.scratch_text(SCRATCH_BASE_NAME).as_deref(),
        Some("$ first\none\n\n$ second\ntwo")
    );
    assert!(!env.session_open());
}

#[gpui::test]
async fn appending_adds_at_the_end_of_an_open_scratch_buffer_and_the_session_holds_no_text(
    cx: &mut TestAppContext,
) {
    let mut env = open_window(cx).await;
    env.store.run("one", "/w", 0, b"older", Some(0));
    env.store.run("two", "/w", 1, b"newer", Some(0));
    env.open_history();
    env.finish(0);
    env.cx.run_until_parked();
    assert_eq!(
        env.scratch_text(SCRATCH_BASE_NAME).as_deref(),
        Some("newer")
    );

    // No scratch buffer was open the first time, so appending was not offered; now it is.
    env.open_history();
    env.press(minibuffer::SelectNext);
    env.confirm();
    env.confirm();
    env.press(minibuffer::SelectNext);
    env.confirm();
    // The append picker lists the one scratch buffer.
    env.confirm();
    env.cx.run_until_parked();
    assert_eq!(
        env.scratch_text(SCRATCH_BASE_NAME).as_deref(),
        Some("newerolder")
    );
    assert!(env.scratch_names().contains(&SCRATCH_BASE_NAME.to_string()));
    // `Editor::serialize` stores no text for a discardable buffer, so the session holds none.
    let discardable = env.cx.update(|_, cx| {
        let registry = ScratchBuffers::global(cx).expect("the registry is installed");
        let entry = registry
            .read(cx)
            .get(SCRATCH_BASE_NAME)
            .expect("the buffer exists");
        entry.buffer.read(cx).is_discardable()
    });
    assert!(discardable);
}

/// A registry buffer of the file kind.
struct FileKind;

impl BufferKind for FileKind {
    fn kind_name(&self) -> &'static str {
        "file"
    }

    fn name(&self, _: &App) -> SharedString {
        "main.rs".into()
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new("rust")
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Moves
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        _: &mut Window,
        _: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        None
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, _: &mut App) -> Task<anyhow::Result<()>> {
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

#[gpui::test]
async fn an_open_file_buffer_is_not_an_append_target(cx: &mut TestAppContext) {
    let mut env = open_window(cx).await;
    let kind: Rc<dyn BufferKind> = Rc::new(FileKind);
    env.cx.update(|_, cx| live::register(kind, None, cx));
    let listed = env.cx.update(|_, cx| {
        live::list(cx)
            .iter()
            .any(|row| row.name.as_ref() == "main.rs" && row.kind == "file")
    });
    assert!(listed, "the file buffer is open");
    assert!(env.scratch_names().is_empty());
    let options = destination_options(!env.scratch_names().is_empty());
    assert!(
        options
            .iter()
            .all(|(_, option)| *option != DestinationOption::ScratchAppend)
    );
    assert_eq!(options.len(), 2);

    // With a scratch buffer open, only that one is listed.
    env.store.run("ls", "/w", 0, b"x", Some(0));
    env.open_history();
    env.finish(0);
    env.cx.run_until_parked();
    assert_eq!(env.scratch_names(), [SCRATCH_BASE_NAME]);
    assert!(
        destination_options(true)
            .iter()
            .any(|(_, option)| *option == DestinationOption::ScratchAppend)
    );
}

#[test]
fn single_streams_are_offered_only_when_every_pick_is_separable() {
    let store = Store::new();
    store.run("a", "/w", 0, b"x", Some(0));
    store.run("b", "/w", 1, b"y", Some(0));
    let all = store.records();
    let labels = |records: &[CommandRecord]| -> Vec<StreamChoice> {
        stream_options(records)
            .into_iter()
            .map(|(_, choice)| choice)
            .collect()
    };
    assert_eq!(
        labels(&all),
        [
            StreamChoice::Both,
            StreamChoice::Stdout,
            StreamChoice::Stderr
        ]
    );
    // The newest record's streams cannot be told apart.
    store.begin("c", "/w", 1);
    store.handle.lock().set_separable(false);
    store.end(Some(0));
    let mixed = store.records();
    assert_eq!(labels(&mixed), [StreamChoice::Both]);
    assert_eq!(
        labels(&mixed[..2]),
        [
            StreamChoice::Both,
            StreamChoice::Stdout,
            StreamChoice::Stderr
        ]
    );
    assert_eq!(stream_options(&mixed)[0].0, "both streams");
}

#[gpui::test]
async fn an_empty_history_opens_no_session_and_says_why(cx: &mut TestAppContext) {
    let mut env = open_window(cx).await;
    env.open_history();
    assert!(!env.session_open());
    assert_eq!(env.last_toast().as_deref(), Some(NO_MARKS));
    env.store.handle.lock().push_mark(Mark::PromptStart);
    env.open_history();
    assert!(!env.session_open());
    assert_eq!(env.last_toast().as_deref(), Some(NO_COMMANDS));
    assert_eq!(NO_COMMANDS, "no commands yet");
}

#[gpui::test]
async fn a_terminal_without_a_capture_store_says_it_has_no_command_boundaries(
    cx: &mut TestAppContext,
) {
    let mut env = open_window_with(cx, false).await;
    env.open_history();
    assert!(!env.session_open());
    assert_eq!(env.last_toast().as_deref(), Some(NO_BOUNDARIES));
    assert_eq!(NO_BOUNDARIES, "no command boundaries in this shell");
}

#[gpui::test]
async fn the_kill_ring_gets_an_unsaved_entry_of_the_highlighted_row_when_none_is_marked(
    cx: &mut TestAppContext,
) {
    let mut env = open_window(cx).await;
    env.store.run("old", "/w", 0, b"hunter2 token", Some(0));
    env.store.run("new", "/w", 1, b"other", Some(0));
    env.open_history();
    // Nothing marked: the highlighted row, the second (older) one, is the pick.
    env.press(minibuffer::SelectNext);
    // No scratch buffer is open, so the kill ring is the second destination.
    env.finish(1);
    env.cx.run_until_parked();
    let entry = newest_ring(&mut env.cx).expect("the ring has an entry");
    assert_eq!(entry.text, "hunter2 token");
    assert!(!entry.persist);
    let json = env.cx.update(|_, cx| {
        editor::kill_ring::read(cx)
            .map(|ring| ring.to_json())
            .unwrap_or_default()
    });
    assert!(!json.contains("hunter2"));
    assert!(env.scratch_names().is_empty());
}
