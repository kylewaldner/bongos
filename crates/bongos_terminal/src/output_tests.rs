//! Tests of the output commands over a capture store with a fake clock; no terminal and no pty.

use std::path::PathBuf;
use std::sync::Arc;

use bongos_buffers::ScratchBuffers;
use bongos_buffers_core::live;
use bongos_terminal_capture::{
    CaptureHandle, FakeClock, LocalTime, Mark, Stream, StreamChoice, new_handle,
};
use chrono::{FixedOffset, TimeZone};
use gpui::{
    AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use terminal_view::TerminalView;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::*;

fn time() -> LocalTime {
    FixedOffset::west_opt(5 * 3600)
        .unwrap()
        .with_ymd_and_hms(2031, 3, 4, 9, 0, 0)
        .unwrap()
}

fn handle() -> CaptureHandle {
    new_handle(Arc::new(FakeClock::new(time())))
}

fn begin(handle: &CaptureHandle, command: &str) {
    let mut store = handle.lock();
    store.push_mark(Mark::PromptStart);
    store.push_mark(Mark::CommandStart {
        cwd: PathBuf::from("/work"),
        command: command.to_string(),
    });
    store.push_mark(Mark::OutputStart);
}

fn finish(handle: &CaptureHandle) {
    handle.lock().push_mark(Mark::CommandEnd { exit: Some(0) });
}

fn run(handle: &CaptureHandle, command: &str, stdout: &[u8], stderr: &[u8]) {
    begin(handle, command);
    {
        let mut store = handle.lock();
        store.push_output(Stream::Stdout, stdout);
        store.push_output(Stream::Stderr, stderr);
    }
    finish(handle);
}

fn planned(handle: &CaptureHandle, choice: StreamChoice) -> Result<Plan, String> {
    let snapshot = snapshot_last(handle);
    plan(&snapshot.records, snapshot.integration_active, choice)
}

fn ring_json(cx: &mut TestAppContext) -> String {
    cx.update(|cx| {
        editor::kill_ring::read(cx)
            .map(|ring| ring.to_json())
            .unwrap_or_default()
    })
}

fn newest(cx: &mut TestAppContext) -> Option<bongos_emacs_model::kill_ring::Entry> {
    cx.update(|cx| editor::kill_ring::read(cx).and_then(|ring| ring.newest().cloned()))
}

#[gpui::test]
fn both_streams_top_the_kill_ring_with_colors_stripped(cx: &mut TestAppContext) {
    let handle = handle();
    run(&handle, "make", b"\x1b[31mred\x1b[0m out\n", b"warn\n");
    let plan = planned(&handle, StreamChoice::Both).unwrap();
    let message = cx.update(|cx| push_to_kill_ring(&plan, cx));
    assert!(message.contains("kill ring"), "{message}");
    assert!(message.contains("bytes"), "{message}");
    let entry = newest(cx).expect("the ring has an entry");
    assert_eq!(entry.text, "red out\nwarn");
    assert!(!entry.persist);
    // The store's lock was released: another writer can take it.
    assert!(handle.try_lock().is_some());
}

#[gpui::test]
fn stderr_only_pushes_the_error_output(cx: &mut TestAppContext) {
    let handle = handle();
    run(&handle, "make", b"fine\n", b"\x1b[1mbroken\x1b[0m\n");
    let plan = planned(&handle, StreamChoice::Stderr).unwrap();
    cx.update(|cx| push_to_kill_ring(&plan, cx));
    assert_eq!(newest(cx).unwrap().text, "broken");
}

#[test]
fn a_running_command_delivers_what_it_has_and_says_so() {
    let handle = handle();
    begin(&handle, "tail -f log");
    handle.lock().push_output(Stream::Stdout, b"line one\n");
    let plan = planned(&handle, StreamChoice::Both).unwrap();
    assert_eq!(plan.text, "line one");
    assert_eq!(plan.notes, vec![RUNNING_SUFFIX]);
    assert!(with_notes("x".into(), &plan.notes).contains("still running"));

    let quiet = self::handle();
    begin(&quiet, "sleep 9");
    assert_eq!(
        planned(&quiet, StreamChoice::Both),
        Err(RUNNING_EMPTY.to_string())
    );
}

#[test]
fn a_full_screen_program_delivers_no_text() {
    let handle = handle();
    begin(&handle, "vim");
    {
        let mut store = handle.lock();
        store.push_output(Stream::Stdout, b"screen bytes");
        store.set_full_screen(true);
    }
    finish(&handle);
    assert_eq!(
        planned(&handle, StreamChoice::Both),
        Err(FULL_SCREEN.to_string())
    );
}

#[test]
fn an_empty_store_says_no_commands_or_no_marks() {
    let handle = handle();
    // No mark at all: the shell has no integration.
    assert_eq!(
        planned(&handle, StreamChoice::Both),
        Err(NO_MARKS.to_string())
    );
    // A prompt mark arrived but no command ran yet.
    handle.lock().push_mark(Mark::PromptStart);
    assert_eq!(
        planned(&handle, StreamChoice::Both),
        Err(NO_COMMANDS.to_string())
    );
}

#[test]
fn scratch_names_are_unique() {
    let mut taken: Vec<String> = Vec::new();
    for _ in 0..4 {
        let name = unique_scratch_name(|name| taken.iter().any(|taken| taken == name));
        assert!(!taken.contains(&name));
        taken.push(name);
    }
    assert_eq!(
        taken,
        [
            "*terminal output*",
            "*terminal output<2>*",
            "*terminal output<3>*",
            "*terminal output<4>*"
        ]
    );
}

#[gpui::test]
fn the_ring_json_and_yank_hold_no_output(cx: &mut TestAppContext) {
    let handle = handle();
    run(&handle, "cat secrets", b"hunter2 token", b"");
    let plan = planned(&handle, StreamChoice::Both).unwrap();
    cx.update(|cx| editor::kill_ring::push_plain_text("ordinary kill".to_string(), cx));
    cx.update(|cx| push_to_kill_ring(&plan, cx));
    // The kill ring's saved form is what `db::kvp` receives; the entry is yankable in the
    // editor but is in neither.
    let json = ring_json(cx);
    assert!(json.contains("ordinary kill"));
    assert!(!json.contains("hunter2"));
    assert!(
        cx.update(|cx| editor::kill_ring::yank_text_unless_secret(cx))
            .is_none()
    );
    // The text is the live newest entry.
    assert_eq!(newest(cx).unwrap().text, "hunter2 token");
}

#[test]
fn debug_output_prints_sizes_and_never_the_text() {
    let handle = handle();
    run(&handle, "cat secrets", b"hunter2 token", b"");
    let snapshot = snapshot_last(&handle);
    let plan = plan(&snapshot.records, true, StreamChoice::Both).unwrap();
    for printed in [format!("{snapshot:?}"), format!("{plan:?}")] {
        assert!(!printed.contains("hunter2"), "{printed}");
    }
    assert!(format!("{plan:?}").contains("13"));
}

#[test]
fn a_record_finished_after_the_snapshot_is_not_in_the_delivered_text() {
    let handle = handle();
    run(&handle, "first", b"one\n", b"");
    let snapshot = snapshot_last(&handle);
    // The next command finishes while the delivery works on its copy.
    run(&handle, "second", b"two\n", b"");
    assert!(
        handle.try_lock().is_some(),
        "snapshot_last released the lock"
    );
    let plan = plan(
        &snapshot.records,
        snapshot.integration_active,
        StreamChoice::Both,
    )
    .unwrap();
    assert_eq!(plan.text, "one");
    assert_eq!(snapshot.records.len(), 1);
}

struct Window {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
    _window: WindowHandle<MultiWorkspace>,
}

async fn open_window(cx: &mut TestAppContext) -> Window {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_buffers_core::init(cx);
        bongos_buffers::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        register(workspace);
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
    Window {
        workspace,
        cx,
        _window: window,
    }
}

impl Window {
    fn deliver(&mut self, handle: &CaptureHandle, destination: Destination) {
        let snapshot = snapshot_last(handle);
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                deliver_to(
                    workspace,
                    &snapshot.records,
                    snapshot.integration_active,
                    StreamChoice::Both,
                    destination,
                    window,
                    cx,
                )
            });
    }

    fn last_toast(&mut self) -> String {
        self.cx
            .update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
            .expect("a toast was shown")
    }

    fn scratch_text(&mut self, name: &str) -> Option<String> {
        self.cx.update(|_, cx| {
            let registry = ScratchBuffers::global(cx)?;
            let entry = registry.read(cx).get(name)?;
            Some(entry.buffer.read(cx).text())
        })
    }

    fn scratch_discardable(&mut self, name: &str) -> bool {
        self.cx.update(|_, cx| {
            let registry = ScratchBuffers::global(cx).expect("the registry is installed");
            let entry = registry.read(cx).get(name).expect("the buffer exists");
            entry.buffer.read(cx).is_discardable()
        })
    }
}

#[gpui::test]
async fn scratch_delivery_names_each_new_buffer_and_stores_no_text_in_the_session(
    cx: &mut TestAppContext,
) {
    let mut window = open_window(cx).await;
    let handle = handle();
    run(&handle, "cat secrets", b"hunter2 token", b"");
    window
        .cx
        .update(|_, cx| editor::kill_ring::push_plain_text("foo".to_string(), cx));

    window.deliver(&handle, Destination::ScratchNew);
    window.cx.run_until_parked();
    window.deliver(&handle, Destination::ScratchNew);
    window.cx.run_until_parked();

    let names: Vec<String> = window.cx.update(|_, cx| {
        live::list(cx)
            .into_iter()
            .map(|row| row.name.to_string())
            .collect()
    });
    for name in ["*terminal output*", "*terminal output<2>*"] {
        assert!(names.iter().any(|n| n == name), "{name} in {names:?}");
        assert_eq!(window.scratch_text(name).as_deref(), Some("hunter2 token"));
        // `Editor::serialize` (editor/src/items.rs) stores an empty text for a discardable
        // buffer. A real serialize needs a workspace with a database id, which a test
        // workspace does not have, so this asserts the flag that selects that branch.
        assert!(window.scratch_discardable(name), "{name} is discardable");
    }
    assert!(window.last_toast().contains("<2>"));
    // The kill ring was not touched by a scratch delivery.
    assert_eq!(newest(cx).unwrap().text, "foo");
}

#[gpui::test]
async fn appending_to_an_open_scratch_buffer_adds_the_text(cx: &mut TestAppContext) {
    let mut window = open_window(cx).await;
    let handle = handle();
    run(&handle, "ls", b"a b", b"");
    window.deliver(&handle, Destination::ScratchNew);
    window.cx.run_until_parked();
    window.deliver(
        &handle,
        Destination::ScratchAppend(SCRATCH_BASE_NAME.to_string()),
    );
    window.cx.run_until_parked();
    assert_eq!(
        window.scratch_text(SCRATCH_BASE_NAME).as_deref(),
        Some("a ba b")
    );
    assert!(window.last_toast().contains("Put terminal output in"));
}

#[gpui::test]
async fn appending_to_a_name_that_is_not_an_open_scratch_buffer_is_refused(
    cx: &mut TestAppContext,
) {
    let mut window = open_window(cx).await;
    let handle = handle();
    run(&handle, "ls", b"a b", b"");
    window
        .cx
        .update(|_, cx| editor::kill_ring::push_plain_text("foo".to_string(), cx));
    window.deliver(&handle, Destination::ScratchAppend("main.rs".to_string()));
    window.cx.run_until_parked();
    assert!(window.last_toast().contains("not an open scratch buffer"));
    assert_eq!(window.scratch_text("main.rs"), None, "no buffer was made");
    assert_eq!(newest(cx).unwrap().text, "foo");
}

#[gpui::test]
async fn a_failed_append_shows_an_error_and_leaves_the_kill_ring_alone(cx: &mut TestAppContext) {
    let mut window = open_window(cx).await;
    let handle = handle();
    run(&handle, "ls", b"a b", b"");
    window.deliver(&handle, Destination::ScratchNew);
    window.cx.run_until_parked();
    window
        .cx
        .update(|_, cx| editor::kill_ring::push_plain_text("foo".to_string(), cx));

    // The buffer is killed in the same update that queues the append, before it lands.
    let snapshot = snapshot_last(&handle);
    window
        .workspace
        .update_in(&mut window.cx, |workspace, window, cx| {
            deliver_to(
                workspace,
                &snapshot.records,
                snapshot.integration_active,
                StreamChoice::Both,
                Destination::ScratchAppend(SCRATCH_BASE_NAME.to_string()),
                window,
                cx,
            );
            assert!(ScratchBuffers::kill(SCRATCH_BASE_NAME, cx));
        });
    window.cx.run_until_parked();
    assert!(window.last_toast().contains("could not put the output"));
    assert!(window.last_toast().contains("kill ring is unchanged"));
    assert_eq!(newest(cx).unwrap().text, "foo");
}

#[gpui::test]
async fn the_clear_action_empties_the_focused_terminals_store(cx: &mut TestAppContext) {
    let mut window = open_window(cx).await;
    let terminal = window.cx.update(|_, cx| {
        cx.new(|cx| {
            terminal::TerminalBuilder::new_display_only(
                Default::default(),
                terminal::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                util::paths::PathStyle::local(),
            )
            .with_capture("nonce", Arc::new(FakeClock::new(time())))
            .subscribe(cx)
        })
    });
    let store = terminal.read_with(&window.cx, |terminal, _| terminal.capture().unwrap());
    run(&store, "ls", b"a\n", b"");
    assert_eq!(store.lock().len(), 1);
    let project = window
        .workspace
        .read_with(&window.cx, |workspace, _| workspace.project().clone());
    window
        .workspace
        .update_in(&mut window.cx, |workspace, window, cx| {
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
    window.cx.run_until_parked();
    window.cx.dispatch_action(ClearCapturedOutput);
    window.cx.run_until_parked();
    assert!(store.lock().is_empty());
    assert_eq!(store.lock().output_bytes(), 0);
}

/// Adds a display-only terminal with one captured command named `command` to the active pane of
/// the workspace and returns its view.
fn add_terminal(window: &mut Window, command: &str) -> Entity<TerminalView> {
    let terminal = window.cx.update(|_, cx| {
        cx.new(|cx| {
            terminal::TerminalBuilder::new_display_only(
                Default::default(),
                terminal::terminal_settings::AlternateScroll::On,
                None,
                0,
                cx.background_executor(),
                util::paths::PathStyle::local(),
            )
            .with_capture("nonce", Arc::new(FakeClock::new(time())))
            .subscribe(cx)
        })
    });
    let store = terminal.read_with(&window.cx, |terminal, _| terminal.capture().unwrap());
    run(&store, command, b"a\n", b"");
    let project = window
        .workspace
        .read_with(&window.cx, |workspace, _| workspace.project().clone());
    let view = window
        .workspace
        .update_in(&mut window.cx, |workspace, window, cx| {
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
            workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx);
            view
        });
    window.cx.run_until_parked();
    view
}

fn captured_command(window: &mut Window) -> String {
    let handle = window
        .workspace
        .read_with(&window.cx, |workspace, cx| focused_capture(workspace, cx))
        .expect("a terminal is found");
    let store = handle.lock();
    store.last().expect("a record").command().to_string()
}

fn focus(window: &mut Window, view: &Entity<TerminalView>) {
    window
        .cx
        .update(|window, cx| window.focus(&view.focus_handle(cx), cx));
    window.cx.run_until_parked();
}

/// Makes a new editor the active item of the active pane.
fn activate_editor(window: &mut Window) {
    window
        .workspace
        .update_in(&mut window.cx, |workspace, window, cx| {
            let editor = cx.new(|cx| editor::Editor::single_line(window, cx));
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx);
        });
    window.cx.run_until_parked();
}

#[gpui::test]
async fn with_an_editor_active_the_most_recently_focused_terminal_is_chosen(
    cx: &mut TestAppContext,
) {
    let mut window = open_window(cx).await;
    let first = add_terminal(&mut window, "first");
    let second = add_terminal(&mut window, "second");
    focus(&mut window, &first);
    focus(&mut window, &second);
    focus(&mut window, &first);
    activate_editor(&mut window);
    assert_eq!(captured_command(&mut window), "first");
    focus(&mut window, &second);
    activate_editor(&mut window);
    assert_eq!(captured_command(&mut window), "second");
}

#[test]
fn clear_empties_the_store() {
    let handle = handle();
    run(&handle, "ls", b"a\n", b"");
    assert_eq!(handle.lock().len(), 1);
    handle.lock().clear();
    let store = handle.lock();
    assert!(store.is_empty());
    assert_eq!(store.output_bytes(), 0);
    assert!(store.last().is_none());
}
