//! Spike: a buffer (the model) outlives the pane or tab that shows it. Each test proves one claim
//! with today's APIs only: an editor, a display-only terminal, the Work view and a file shown in
//! two panes.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use editor::{Editor, MultiBufferOffset};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable, IntoElement, ParentElement as _, Render, SharedString, Styled as _, TestAppContext,
    VisualTestContext, Window, div,
};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use terminal::Terminal;
use terminal_view::TerminalView;
use util::path;
use util::rel_path::rel_path;
use workspace::item::Item;
use workspace::{MultiWorkspace, SaveIntent, SplitDirection, Workspace};

use super::tests::init_test;

const TEXT: &str = "line one\nline two\n";

/// A window on `/dir` holding `a.txt`, and its workspace.
async fn open_window(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, Entity<Project>, VisualTestContext) {
    let app_state = init_test(cx);
    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/dir"), json!({ "a.txt": TEXT }))
        .await;
    let project = Project::test(app_state.fs.clone(), [path!("/dir").as_ref()], cx).await;
    let window = cx.add_window({
        let project = project.clone();
        |window, cx| MultiWorkspace::test_new(project, window, cx)
    });
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx);
    (workspace, project, cx)
}

/// Opens `a.txt` in `pane` as a new editor.
async fn open_a(
    workspace: &Entity<Workspace>,
    project: &Entity<Project>,
    pane: &Entity<workspace::Pane>,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let worktree_id = project.update(cx, |project, cx| {
        project.worktrees(cx).next().unwrap().read(cx).id()
    });
    let pane = pane.downgrade();
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path(
                (worktree_id, rel_path("a.txt")),
                Some(pane),
                true,
                window,
                cx,
            )
        })
        .await
        .unwrap()
        .downcast::<Editor>()
        .unwrap()
}

fn text(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> String {
    editor.update(cx, |editor, cx| editor.text(cx))
}

/// The offset of the newest cursor.
fn point(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> usize {
    editor.update(cx, |editor, cx| {
        let display = editor.display_snapshot(cx);
        editor
            .selections
            .newest::<MultiBufferOffset>(&display)
            .head()
            .0
    })
}

fn set_point(editor: &Entity<Editor>, offset: usize, cx: &mut VisualTestContext) {
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |s| {
            s.select_ranges([MultiBufferOffset(offset)..MultiBufferOffset(offset)])
        });
    });
}

/// Claim 1: an editor held outside any pane keeps its point and undo history after its tab
/// (and the pane it was alone in) is closed, and shows them again when added back to a pane.
#[gpui::test]
async fn buffer_spike_editor_outlives_its_tab(cx: &mut TestAppContext) {
    let (workspace, project, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let first = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    let second = workspace.update_in(cx, |workspace, window, cx| {
        workspace.split_pane(first.clone(), SplitDirection::Right, window, cx)
    });
    let editor = open_a(&workspace, &project, &second, cx).await;

    set_point(&editor, 0, cx);
    editor.update_in(cx, |editor, window, cx| editor.insert("X", window, cx));
    set_point(&editor, 7, cx);
    cx.run_until_parked();

    // Close the tab the ordinary way; the pane it was alone in goes with it.
    let id = editor.entity_id();
    second
        .update_in(cx, |pane, window, cx| {
            pane.close_item_by_id(id, SaveIntent::Save, window, cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        workspace.read_with(cx, |workspace, _| workspace.panes().len()),
        1,
        "the emptied pane closed"
    );

    // Show the same entity again.
    first.update_in(cx, |pane, window, cx| {
        pane.add_item(Box::new(editor.clone()), true, true, None, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(text(&editor, cx), format!("X{TEXT}"));
    assert_eq!(point(&editor, cx), 7, "the point survived");
    editor.update_in(cx, |editor, window, cx| {
        editor.undo(&editor::actions::Undo, window, cx)
    });
    assert_eq!(
        text(&editor, cx),
        TEXT,
        "undo reverts the edit made before the close"
    );
}

fn display_only_terminal(cx: &mut App) -> Entity<Terminal> {
    cx.new(|cx| {
        terminal::TerminalBuilder::new_display_only(
            terminal::terminal_settings::CursorShape::default(),
            terminal::terminal_settings::AlternateScroll::On,
            None,
            0,
            cx.background_executor(),
            util::paths::PathStyle::local(),
        )
        .subscribe(cx)
    })
}

/// Claim 2: a display-only terminal with no view takes output and rings; a view made later over
/// the same terminal shows that output. Today the bell flag lives on the view and is set only by
/// bells the view saw, so a bell rung before the view existed is not shown: the bell part of the
/// claim does not hold with today's APIs, and the asserts record what happens.
#[gpui::test]
async fn buffer_spike_terminal_without_a_view(cx: &mut TestAppContext) {
    let (workspace, project, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let terminal = cx.update(|_, cx| display_only_terminal(cx));
    let rang = Rc::new(Cell::new(0));
    let _bells = cx.update(|_, cx| {
        let rang = rang.clone();
        cx.subscribe(&terminal, move |_, event: &terminal::Event, _| {
            if matches!(event, terminal::Event::Bell) {
                rang.set(rang.get() + 1);
            }
        })
    });

    terminal.update(cx, |terminal, cx| {
        terminal.write_output(b"hello from nowhere\n\x07", cx)
    });
    cx.run_until_parked();
    assert_eq!(rang.get(), 1, "the bell reached a model-level subscriber");

    let view = workspace.update_in(cx, |workspace, window, cx| {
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
        workspace.active_pane().update(cx, |pane, cx| {
            pane.add_item(Box::new(view.clone()), false, false, None, window, cx)
        });
        view
    });
    cx.run_until_parked();
    let shown = view.read_with(cx, |view, cx| {
        view.terminal().read(cx).last_n_non_empty_lines(5)
    });
    assert!(
        shown.iter().any(|line| line.contains("hello from nowhere")),
        "the late view shows the earlier output: {shown:?}"
    );
    assert!(
        !view.read_with(cx, |view, _| view.has_bell()),
        "today a bell rung before the view existed is not shown by it"
    );

    // A bell rung while the view exists is shown.
    terminal.update(cx, |terminal, cx| terminal.write_output(b"\x07", cx));
    cx.run_until_parked();
    assert_eq!(rang.get(), 2);
    assert!(view.read_with(cx, |view, _| view.has_bell()));
}

/// The Work view as a center item, for the spike.
struct WorkItem {
    panel: Entity<bongos_work::WorkPanel>,
}

impl EventEmitter<()> for WorkItem {}

impl Focusable for WorkItem {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.panel.focus_handle(cx)
    }
}

impl Render for WorkItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.panel.clone())
    }
}

impl Item for WorkItem {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "Work".into()
    }
}

/// Writes a Work tree with two projects under a fresh directory and starts the store on it.
fn start_work_store(dir: &std::path::Path, cx: &mut TestAppContext) {
    let task = |id: &str, goal: &str| {
        format!(
            "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\nstatus = \"open\"\n\
             created = 2020-01-01T10:00:00Z\n"
        )
    };
    for (slug, title, id) in [
        ("invoicing", "Invoicing", "p1"),
        ("billing", "Billing", "p2"),
    ] {
        let project_dir = dir.join("work/projects").join(slug);
        std::fs::create_dir_all(&project_dir).unwrap();
        std::fs::write(
            project_dir.join("project.toml"),
            format!("schema = 1\ntitle = \"{title}\"\n"),
        )
        .unwrap();
        std::fs::write(project_dir.join("task.toml"), task(id, title)).unwrap();
    }
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
        let fs = Arc::new(fs::RealFs::new(None, cx.background_executor().clone()));
        bongos_work::init(fs, bongos_work::WorkDirs::for_test(dir.join("work")), cx);
    });
}

/// Claim 3: the Work view, as an item in a dedicated left center pane, renders there and
/// survives hiding and showing that pane's item with its state (the selected row) unchanged.
#[gpui::test]
async fn buffer_spike_work_view_in_a_left_pane(cx: &mut TestAppContext) {
    let (workspace, _project, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    cx.executor().allow_parking();
    let dir = tempfile::tempdir().unwrap();
    start_work_store(dir.path(), cx);

    let (left, item, panel) = workspace.update_in(cx, |workspace, window, cx| {
        let center = workspace.active_pane().clone();
        let left = workspace.split_pane(center, SplitDirection::Left, window, cx);
        let fs = workspace.app_state().fs.clone();
        let weak = workspace.weak_handle();
        let panel = cx.new(|cx| bongos_work::WorkPanel::new(weak, fs, window, cx));
        let item = cx.new(|_| WorkItem {
            panel: panel.clone(),
        });
        left.update(cx, |pane, cx| {
            pane.add_item(Box::new(item.clone()), true, true, None, window, cx)
        });
        (left, item, panel)
    });

    // Wait for the tree, woken by the panel's own notifications.
    let (tx, mut rx) = futures::channel::mpsc::unbounded();
    let _observe = cx.update(|_, cx| {
        cx.observe(&panel, move |_, _| {
            tx.unbounded_send(()).ok();
        })
    });
    let rows = |cx: &mut VisualTestContext| panel.read_with(cx, |panel, _| panel.lines());
    loop {
        cx.run_until_parked();
        let lines = rows(cx);
        if lines.iter().any(|l| l.contains("Invoicing"))
            && lines.iter().any(|l| l.contains("Billing"))
        {
            break;
        }
        rx.next().await;
    }

    // The panel only answers actions while it is drawn in the window, so a move of the
    // selection shows it renders in the left pane.
    let dispatch = |name: &str, cx: &mut VisualTestContext| {
        let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
        cx.update(|window, cx| {
            window.focus(&panel.focus_handle(cx), cx);
            window.dispatch_action(action, cx)
        });
        cx.run_until_parked();
    };
    let view_text = |cx: &mut VisualTestContext| panel.read_with(cx, |panel, _| panel.view_text());
    let before = view_text(cx);
    dispatch("menu::SelectNext", cx);
    let selected = view_text(cx);
    assert_ne!(before, selected, "the selection moved in the left pane");

    // Hide the item, keeping the pane, then show the same entity again.
    let id = item.entity_id();
    left.update_in(cx, |pane, window, cx| {
        pane.remove_item(id, false, false, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(left.read_with(cx, |pane, _| pane.items_len()), 0);
    assert_eq!(view_text(cx), selected, "hidden, the state is unchanged");
    left.update_in(cx, |pane, window, cx| {
        pane.add_item(Box::new(item.clone()), true, true, None, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        left.read_with(cx, |pane, _| pane.active_item().map(|i| i.item_id())),
        Some(id)
    );
    assert_eq!(
        view_text(cx),
        selected,
        "shown again, the state is unchanged"
    );
    dispatch("menu::SelectPrevious", cx);
    assert_eq!(view_text(cx), before, "it is drawn and answers again");
}

/// Claim 4: one file shown in two panes shares its text and keeps a point per pane.
#[gpui::test]
async fn buffer_spike_file_in_two_panes(cx: &mut TestAppContext) {
    let (workspace, project, mut cx) = open_window(cx).await;
    let cx = &mut cx;
    let first = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    let left = open_a(&workspace, &project, &first, cx).await;
    let second = workspace.update_in(cx, |workspace, window, cx| {
        workspace.split_pane(first.clone(), SplitDirection::Right, window, cx)
    });
    let right = open_a(&workspace, &project, &second, cx).await;
    assert_ne!(left.entity_id(), right.entity_id(), "one editor per pane");

    set_point(&left, 2, cx);
    set_point(&right, 12, cx);
    left.update_in(cx, |editor, window, cx| editor.insert("ZZ", window, cx));
    cx.run_until_parked();

    let expected = "liZZne one\nline two\n";
    assert_eq!(text(&left, cx), expected);
    assert_eq!(
        text(&right, cx),
        expected,
        "the edit reached the other pane"
    );
    assert_eq!(
        point(&left, cx),
        4,
        "the editing pane's point follows its insert"
    );
    assert_eq!(
        point(&right, cx),
        14,
        "the other pane's point stays on its character"
    );
}
