//! Focus mode: where each move goes and what the strip shows, as plain data; and in a workspace
//! on real files in a temporary directory, entering on a box, following the flow, a stale binding,
//! a note made on the first keystroke, leaving, and the pane shares coming back.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_diagram_model::{
    BindingState, CodeBinding, Diagram, DiagramMeta, Edge, Node, NodeMeta, NodeType, parse, render,
};
use bongos_review_model::{Clock, FakeClock};
use bongos_work::{WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, layout};
use editor::Editor;
use fs::{FakeFs, RealFs};
use gpui::WindowHandle;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, Pane, SplitDirection, Workspace};

use super::*;
use crate::DiagramSettings;
use crate::actions::{AddNote, ExitFocus, Focus, FocusNext, FocusPrevious, ToggleStrip};
use crate::store::DiagramStore;
use crate::store::artifacts::describe_with;
use crate::store::disk::canvas_path;
use crate::view::{DiagramView, ViewRow};

fn boxed(id: &str, title: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# {title}"));
    node
}

fn bound(mut node: Node, path: &str, lines: (u32, u32), state: Option<BindingState>) -> Node {
    node.bongos.get_or_insert_with(NodeMeta::default).code = Some(CodeBinding {
        path: path.to_string(),
        start_line: lines.0,
        end_line: lines.1,
        symbol: None,
        snippet: Some(vec!["fn old() {".to_string(), "}".to_string()]),
        state,
        proposal: None,
        extra: Default::default(),
    });
    node
}

fn child_of(mut node: Node, parent: &str) -> Node {
    node.bongos.get_or_insert_with(NodeMeta::default).parent = Some(parent.to_string());
    node
}

#[test]
fn moves_follow_the_flow_and_the_groups_and_the_strip_shows_the_neighbors() {
    let mut group = boxed("group", "Group", 0);
    group.width = 800.into();
    group.height = 400.into();
    let diagram = Diagram {
        nodes: vec![
            group,
            child_of(boxed("a", "A", 20), "group"),
            child_of(boxed("b", "B", 300), "group"),
            boxed("c", "C", 1000),
        ],
        edges: vec![Edge::new("e1", "a", "b"), Edge::new("e2", "b", "c")],
        ..Diagram::default()
    };
    assert_eq!(moved(&diagram, "a", FocusMove::Next).as_deref(), Some("b"));
    assert_eq!(
        moved(&diagram, "b", FocusMove::Previous).as_deref(),
        Some("a")
    );
    assert_eq!(
        moved(&diagram, "b", FocusMove::Parent).as_deref(),
        Some("group")
    );
    assert_eq!(
        moved(&diagram, "group", FocusMove::Child).as_deref(),
        Some("a")
    );
    assert_eq!(moved(&diagram, "c", FocusMove::Next), None);
    assert_eq!(moved(&diagram, "c", FocusMove::Parent), None);

    let roles: Vec<(String, StripRole)> = strip(&diagram, "b")
        .into_iter()
        .map(|entry| (entry.id, entry.role))
        .collect();
    assert_eq!(
        roles,
        [
            ("group".to_string(), StripRole::Parent),
            ("a".to_string(), StripRole::Previous),
            ("b".to_string(), StripRole::Current),
            (
                moved(&diagram, "b", FocusMove::Next).unwrap(),
                StripRole::Next
            ),
        ]
    );
    assert_eq!(strip(&diagram, "b")[2].title, "B");
}

#[test]
fn a_stale_or_unbound_box_gets_a_banner_and_a_bound_one_its_file() {
    let stale = bound(
        boxed("s", "S", 0),
        "src/s.rs",
        (3, 4),
        Some(BindingState::Stale),
    );
    match code_target(&stale) {
        CodeTarget::Banner { reason, text } => {
            assert!(reason.contains("stale"), "{reason}");
            assert_eq!(text, "fn old() {\n}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        code_target(&boxed("u", "U", 0)),
        CodeTarget::Banner {
            reason: UNBOUND.to_string(),
            text: String::new()
        }
    );
    let moved_box = bound(
        boxed("m", "M", 0),
        "src/m.rs",
        (3, 4),
        Some(BindingState::Moved),
    );
    assert!(matches!(
        code_target(&moved_box),
        CodeTarget::File {
            start: 3,
            end: 4,
            ..
        }
    ));
}

#[test]
fn the_focus_state_keeps_other_keys_and_falls_back_on_bad_shares() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("state").join("l1.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        r#"{"diagrams": {"flow": {"zoom": 2.0, "pan_x": 1.0, "pan_y": 2.0}}, "later": 1,
            "focus": {"focus_proportions": [1, 2, 1], "strip_shown": false, "newer": "kept"}}"#,
    )
    .unwrap();
    let read = view_state::read_focus(&path);
    assert_eq!(read.proportions(), [0.25, 0.5, 0.25]);
    assert!(!read.strip_shown);

    view_state::write_focus(&path, Some([0.1, 0.6, 0.3]), true).unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["later"], 1);
    assert_eq!(value["focus"]["newer"], "kept");
    assert_eq!(value["focus"]["strip_shown"], true);
    assert_eq!(value["diagrams"]["flow"]["zoom"], 2.0);
    // Keeping the saved shares changes only the strip.
    view_state::write_focus(&path, None, false).unwrap();
    let read = view_state::read_focus(&path);
    assert_eq!(read.focus_proportions, [0.1, 0.6, 0.3]);
    assert!(!read.strip_shown);

    for bad in [
        r#"{"focus": {"focus_proportions": [1, 2]}}"#,
        r#"{"focus": {"focus_proportions": [1, 0, 1]}}"#,
        r#"{"focus": {"focus_proportions": [1, -2, 1]}}"#,
    ] {
        std::fs::write(&path, bad).unwrap();
        assert_eq!(
            view_state::read_focus(&path).proportions(),
            view_state::DEFAULT_FOCUS_PROPORTIONS,
            "{bad}"
        );
    }
    std::fs::remove_file(&path).unwrap();
    assert_eq!(
        view_state::read_focus(&path),
        view_state::FocusViewState::default()
    );
}

// The app: a project `repo` with the bound files, and a task in `work` whose diagram `flow` runs
// validate → save → stale → missing.

const VALIDATE: &str = "fn a() {}\n\nfn validate() {\n    check();\n}\n\nfn b() {}\n";
const SAVE: &str = "fn save() {\n    write();\n}\n";
const OTHER: &str = "other\n";

fn flow() -> Diagram {
    Diagram {
        nodes: vec![
            bound(
                boxed("validate", "Validate input", 0),
                "src/validate.rs",
                (3, 5),
                None,
            ),
            bound(boxed("save", "Save", 300), "src/save.rs", (1, 2), None),
            bound(
                boxed("stale", "Stale", 600),
                "src/validate.rs",
                (1, 1),
                Some(BindingState::Stale),
            ),
            bound(
                boxed("missing", "Missing", 900),
                "src/missing.rs",
                (1, 2),
                None,
            ),
        ],
        edges: vec![
            Edge::new("e1", "validate", "save"),
            Edge::new("e2", "save", "stale"),
            Edge::new("e3", "stale", "missing"),
        ],
        bongos: Some(DiagramMeta {
            title: Some("Flow".to_string()),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    }
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n"
    )
}

/// The work tree with the task `l1`, whose diagram is `flow()`; returns the task's directory.
fn seed_task(root: &Path) -> PathBuf {
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &task_toml("l1", "Backfill"));
    write(&canvas_path(&task, "flow"), &render(&flow()));
    write(
        &task.join("notes/flow/validate.md"),
        "# Validate input\nchecks first\n",
    );
    write(&task.join("notes/flow/stale.md"), "# Stale\nwas here\n");
    task
}

struct Setup {
    temp: TempDir,
    task: PathBuf,
    state_dir: PathBuf,
    workspace: Entity<Workspace>,
    view: Entity<DiagramView>,
    canvas: Entity<Pane>,
}

/// A workspace on the project `repo`, with a diagram tab on `flow` in its only pane, focused.
/// With `work`, a work store that notes can be written through.
async fn setup(cx: &mut TestAppContext, work: bool) -> (Setup, VisualTestContext) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let repo = base.join("repo");
    write(&repo.join("src/validate.rs"), VALIDATE);
    write(&repo.join("src/save.rs"), SAVE);
    write(&repo.join("src/other.rs"), OTHER);
    let root = base.join("work");
    let task = seed_task(&root);
    let state_dir = base.join("state");

    let real: Arc<dyn fs::Fs> = Arc::new(RealFs::new(None, cx.executor()));
    let work = if work {
        let dirs = bongos_work::WorkDirs::for_test(root.clone());
        let work = cx.new(|cx| WorkStore::new(real.clone(), dirs, cx));
        let keyboard = WorkContext::at_keyboard(PersonAtKeyboard::for_test());
        cx.update(|cx| describe_with(&work, keyboard, "l1", "flow", 4, cx))
            .await
            .unwrap();
        Some(work)
    } else {
        None
    };
    let project = Project::test(real, [repo.as_path()], cx).await;
    let fake = FakeFs::new(cx.executor());
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fake);
        store.set_state_dir(state_dir.clone());
        store
    });
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    workspace.update(cx, |workspace, _| crate::actions::register(workspace));
    let mut owned = VisualTestContext::from_window(window.into(), cx);
    let vcx = &mut owned;
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::at_unix_seconds(951_782_400));
    let view = vcx.new_window_entity(|_, cx| {
        let mut view = DiagramView::new(
            ViewRow::new("l1", "flow"),
            task.clone(),
            store,
            gpui::WeakEntity::new_invalid(),
            cx,
        );
        view.set_clock(clock);
        view.set_work_store(work);
        view
    });
    workspace.update_in(vcx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    vcx.run_until_parked();
    let canvas = workspace.read_with(vcx, |workspace, _| workspace.active_pane().clone());
    view.update_in(vcx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    (
        Setup {
            temp,
            task,
            state_dir,
            workspace,
            view,
            canvas,
        },
        owned,
    )
}

fn select(setup: &Setup, id: &str, cx: &mut VisualTestContext) {
    setup.view.update(cx, |view, cx| {
        view.select_box(Some(id.to_string()), false, cx)
    });
}

/// Runs until `done` holds, waiting for the work on other threads behind it.
async fn until(
    setup: &Setup,
    cx: &mut VisualTestContext,
    done: impl Fn(&Entity<Workspace>, &App) -> bool,
) {
    cx.run_until_parked();
    let workspace = setup.workspace.clone();
    cx.condition(&setup.workspace, |_, cx| done(&workspace, cx))
        .await;
    cx.run_until_parked();
}

fn showing(id: &'static str) -> impl Fn(&Entity<Workspace>, &App) -> bool {
    move |workspace, cx| {
        info(workspace, cx).is_some_and(|info| {
            info.box_id == id
                && (info.code_editor.is_some() || info.banner.is_some())
                && (info.note_editor.is_some() || info.note_placeholder.is_some())
                && code_is_for(&info, id, cx)
        })
    }
}

/// Whether the code pane shows what the box `id` of `flow()` binds.
fn code_is_for(info: &FocusInfo, id: &str, cx: &App) -> bool {
    let file = match id {
        "validate" => Some("validate.rs"),
        "save" => Some("save.rs"),
        _ => None,
    };
    match (&info.code_editor, file) {
        (Some(editor), Some(file)) => file_of(editor, cx).as_deref() == Some(file),
        (None, None) => info.banner.is_some(),
        _ => false,
    }
}

fn file_of(editor: &Entity<Editor>, cx: &App) -> Option<String> {
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    let file = buffer.read(cx).file()?;
    Some(
        file.full_path(cx)
            .file_name()?
            .to_string_lossy()
            .into_owned(),
    )
}

fn text_of(editor: &Entity<Editor>, cx: &App) -> String {
    editor.read(cx).text(cx)
}

fn focus_info(setup: &Setup, cx: &mut VisualTestContext) -> FocusInfo {
    cx.read(|cx| info(&setup.workspace, cx))
        .expect("in focus mode")
}

fn centers(setup: &Setup, cx: &mut VisualTestContext) -> Vec<Entity<Pane>> {
    setup
        .workspace
        .read_with(cx, |workspace, _| workspace.center_panes())
}

async fn enter_on(setup: &Setup, id: &'static str, cx: &mut VisualTestContext) {
    select(setup, id, cx);
    cx.update(|window, cx| window.draw(cx).clear());
    cx.dispatch_action(Focus);
    cx.run_until_parked();
    until(setup, cx, showing(id)).await;
}

async fn leave(setup: &Setup, cx: &mut VisualTestContext) {
    cx.dispatch_action(ExitFocus);
    cx.run_until_parked();
    assert!(cx.read(|cx| info(&setup.workspace, cx)).is_none());
}

#[gpui::test]
async fn ret_opens_the_bound_file_at_the_range_with_rows_highlighted_and_the_note_on_the_right(
    cx: &mut TestAppContext,
) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "validate", cx).await;

    let info = focus_info(&setup, cx);
    let (code, note) = (
        info.code_pane.clone().unwrap(),
        info.note_pane.clone().unwrap(),
    );
    assert_eq!(
        centers(&setup, cx),
        [setup.canvas.clone(), code.clone(), note.clone()],
        "canvas, then code, then the note on the right"
    );
    let editor = info.code_editor.clone().unwrap();
    cx.read(|cx| {
        assert_eq!(file_of(&editor, cx).as_deref(), Some("validate.rs"));
        assert_eq!(text_of(&editor, cx), VALIDATE);
        assert_eq!(highlighted_rows(&editor, cx), [(2, 4)], "lines 3 to 5");
        assert!(!editor.read(cx).read_only(cx), "the code is editable");
        // Only what focus mode opened is in its panes.
        assert_eq!(code.read(cx).items_len(), 1);
        assert_eq!(note.read(cx).items_len(), 1);
    });
    let cursor = editor.update(cx, |editor, cx| {
        editor
            .selections
            .newest::<text::Point>(&editor.display_snapshot(cx))
            .head()
    });
    assert_eq!(cursor, text::Point::new(2, 0));
    let (note_editor, key) = info.note_editor.unwrap();
    assert_eq!(key, "notes/flow/validate.md");
    cx.read(|cx| {
        assert_eq!(
            text_of(&note_editor, cx),
            "# Validate input\nchecks first\n"
        );
        assert_eq!(file_of(&note_editor, cx).as_deref(), Some("validate.md"));
    });
    // The canvas narrows to the strip, and its pane keeps a smaller share.
    setup
        .view
        .read_with(cx, |view, _| assert_eq!(view.focus_strip(), Some(true)));
    let flexes = setup.workspace.read_with(cx, |workspace, _| {
        bongos_window::split_flexes(workspace, &setup.canvas).unwrap()
    });
    let shares = shares([flexes[0].1, flexes[1].1, flexes[2].1]).unwrap();
    for (share, expected) in shares.iter().zip(view_state::DEFAULT_FOCUS_PROPORTIONS) {
        assert!((share - expected).abs() < 1e-4, "{shares:?}");
    }
    // `s` shows the whole canvas, and back.
    cx.dispatch_action(ToggleStrip);
    setup
        .view
        .read_with(cx, |view, _| assert_eq!(view.focus_strip(), Some(false)));
    cx.update(|window, cx| window.draw(cx).clear());
    cx.dispatch_action(ToggleStrip);
    setup
        .view
        .read_with(cx, |view, _| assert_eq!(view.focus_strip(), Some(true)));
    cx.update(|window, cx| window.draw(cx).clear());
}

#[gpui::test]
async fn next_updates_both_panes_to_the_next_box_on_the_flow(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "validate", cx).await;
    let before = focus_info(&setup, cx);

    cx.dispatch_action(FocusNext::default());
    until(&setup, cx, showing("save")).await;
    let info = focus_info(&setup, cx);
    assert_eq!(info.code_pane, before.code_pane, "the same panes follow");
    assert_eq!(info.note_pane, before.note_pane);
    let editor = info.code_editor.clone().unwrap();
    cx.read(|cx| {
        assert_eq!(file_of(&editor, cx).as_deref(), Some("save.rs"));
        assert_eq!(highlighted_rows(&editor, cx), [(0, 1)]);
        // The clean editor of the box left is gone; nothing piles up.
        assert_eq!(info.code_pane.as_ref().unwrap().read(cx).items_len(), 1);
        assert_eq!(info.note_pane.as_ref().unwrap().read(cx).items_len(), 1);
    });
    // `save` has no note: an empty editor, and no file yet.
    assert!(info.note_placeholder.is_some());
    assert!(!setup.task.join("notes/flow/save.md").exists());
    setup
        .view
        .read_with(cx, |view, _| assert_eq!(view.selected(), Some("save")));
    assert_eq!(centers(&setup, cx).len(), 3);

    // Back to the first box, whose rows are highlighted again.
    cx.dispatch_action(FocusPrevious::default());
    until(&setup, cx, showing("validate")).await;
    let back = focus_info(&setup, cx);
    cx.read(|cx| {
        assert_eq!(
            highlighted_rows(back.code_editor.as_ref().unwrap(), cx),
            [(2, 4)]
        );
    });
    cx.dispatch_action(FocusPrevious::default());
    cx.run_until_parked();
    assert_eq!(
        focus_info(&setup, cx).box_id,
        "validate",
        "the flow starts here"
    );
}

#[gpui::test]
async fn a_stale_binding_or_a_file_that_cannot_open_shows_a_banner_and_the_note_still_opens(
    cx: &mut TestAppContext,
) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "stale", cx).await;
    let info = focus_info(&setup, cx);
    let banner = info.banner.clone().expect("a banner");
    cx.read(|cx| {
        assert!(
            banner.read(cx).reason().contains("stale"),
            "{}",
            banner.read(cx).reason()
        );
        assert_eq!(
            banner.read(cx).text(),
            "fn old() {\n}",
            "the last known text"
        );
    });
    let (note, key) = info.note_editor.clone().expect("the note opens anyway");
    assert_eq!(key, "notes/flow/stale.md");
    cx.read(|cx| assert_eq!(text_of(&note, cx), "# Stale\nwas here\n"));
    cx.update(|window, cx| window.draw(cx).clear());

    // A bound file that is not there.
    cx.dispatch_action(FocusNext::default());
    until(&setup, cx, showing("missing")).await;
    let info = focus_info(&setup, cx);
    let banner = info.banner.clone().expect("a banner");
    cx.read(|cx| {
        let reason = banner.read(cx).reason().to_string();
        assert!(
            reason.starts_with("Could not open src/missing.rs"),
            "{reason}"
        );
        assert_eq!(banner.read(cx).text(), "fn old() {\n}");
        assert_eq!(info.code_pane.as_ref().unwrap().read(cx).items_len(), 1);
    });
    assert!(info.note_placeholder.is_some(), "the note pane is there");
}

#[gpui::test]
async fn a_box_without_a_note_gets_it_on_the_first_keystroke(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, true).await;
    let cx = &mut cx;
    enter_on(&setup, "save", cx).await;
    let key = "notes/flow/save.md";
    assert!(!setup.task.join(key).exists(), "entering writes no note");
    let placeholder = focus_info(&setup, cx).note_placeholder.unwrap();

    placeholder.update_in(cx, |editor, window, cx| {
        window.focus(&editor.focus_handle(cx), cx);
        editor.insert("first thought", window, cx);
    });
    until(&setup, cx, |workspace, cx| {
        info(workspace, cx).is_some_and(|info| info.note_editor.is_some())
    })
    .await;
    let file = std::fs::read_to_string(setup.task.join(key)).unwrap();
    assert!(
        file.starts_with("# Save\ndiagram: diagrams/flow.canvas"),
        "{file}"
    );
    let canvas = parse(
        "flow",
        &std::fs::read_to_string(canvas_path(&setup.task, "flow")).unwrap(),
    )
    .unwrap();
    let named = canvas
        .nodes
        .iter()
        .find(|node| node.id == "save")
        .and_then(|node| node.bongos.as_ref()?.note.clone());
    assert_eq!(named.as_deref(), Some(key), "the canvas names the note");
    let info = focus_info(&setup, cx);
    let (editor, shown) = info.note_editor.unwrap();
    assert_eq!(shown, key);
    cx.read(|cx| {
        let text = text_of(&editor, cx);
        assert!(text.starts_with(&file), "{text:?}");
        assert!(
            text.ends_with("first thought"),
            "what was typed is kept: {text:?}"
        );
        let pane = info.note_pane.as_ref().unwrap().read(cx);
        assert_eq!(pane.items_len(), 1, "the empty editor gave way");
    });
}

#[gpui::test]
async fn n_on_the_canvas_in_focus_mode_writes_the_note_into_the_note_pane(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, true).await;
    let cx = &mut cx;
    // A file was open in the canvas pane before the diagram, so the splits clone it.
    open_in(&setup, &setup.canvas, "other.rs", cx).await;
    setup.workspace.update_in(cx, |workspace, window, cx| {
        workspace.activate_item(&setup.view, true, true, window, cx);
    });
    cx.run_until_parked();
    enter_on(&setup, "save", cx).await;
    cx.update(|window, cx| window.draw(cx).clear());
    let canvas_has_keys = setup.view.update_in(cx, |view, window, cx| {
        view.focus_handle(cx).contains_focused(window, cx)
    });
    assert!(canvas_has_keys, "the canvas keeps the keys after RET");
    let key = "notes/flow/save.md";
    let before = focus_info(&setup, cx);
    assert!(before.note_placeholder.is_some());

    cx.dispatch_action(AddNote);
    until(&setup, cx, |workspace, cx| {
        info(workspace, cx).is_some_and(|info| info.note_editor.is_some())
    })
    .await;
    assert!(setup.task.join(key).is_file());
    let info = focus_info(&setup, cx);
    let (editor, shown) = info.note_editor.clone().unwrap();
    assert_eq!(shown, key);
    assert_eq!(
        info.note_pane, before.note_pane,
        "the note pane, not a new tab"
    );
    let note_has_keys = editor.update_in(cx, |editor, window, cx| {
        editor.focus_handle(cx).contains_focused(window, cx)
    });
    assert!(note_has_keys, "the note takes the keys");
    cx.read(|cx| {
        assert_eq!(info.note_pane.as_ref().unwrap().read(cx).items_len(), 1);
        assert!(
            setup
                .canvas
                .read(cx)
                .items()
                .filter_map(|item| item.downcast::<Editor>())
                .all(|editor| file_of(&editor, cx).as_deref() != Some("save.md")),
            "the note did not open in the canvas pane"
        );
    });
}

#[gpui::test]
async fn esc_closes_only_the_two_panes_and_the_canvas_keeps_the_selection(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    // Another pane, beside the canvas, with a file open.
    let other = setup.workspace.update_in(cx, |workspace, window, cx| {
        workspace.split_pane(setup.canvas.clone(), SplitDirection::Right, window, cx)
    });
    let other_file = std::fs::canonicalize(setup.temp.path())
        .unwrap()
        .join("repo/src/other.rs");
    let open = setup.workspace.update_in(cx, |workspace, window, cx| {
        let path = workspace
            .project()
            .read(cx)
            .find_project_path(&other_file, cx)
            .unwrap();
        workspace.open_path(path, Some(other.downgrade()), true, window, cx)
    });
    open.await.unwrap();
    setup.workspace.update(cx, |workspace, cx| {
        assert!(bongos_window::set_split_flexes(
            workspace,
            &setup.canvas,
            &[1.5, 0.5],
            cx
        ));
    });
    setup.view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();

    enter_on(&setup, "validate", cx).await;
    assert_eq!(centers(&setup, cx).len(), 4);
    cx.dispatch_action(FocusNext::default());
    until(&setup, cx, showing("save")).await;
    leave(&setup, cx).await;

    assert_eq!(centers(&setup, cx), [setup.canvas.clone(), other.clone()]);
    let flexes = setup.workspace.read_with(cx, |workspace, _| {
        bongos_window::split_flexes(workspace, &setup.canvas).unwrap()
    });
    assert_eq!(
        flexes.iter().map(|(_, flex)| *flex).collect::<Vec<_>>(),
        [1.5, 0.5],
        "the canvas gets its size back"
    );
    setup.view.read_with(cx, |view, _| {
        assert_eq!(view.selected(), Some("save"), "the last box stays selected");
        assert_eq!(view.focus_strip(), None);
    });
    let has_keys = setup.view.update_in(cx, |view, window, cx| {
        view.focus_handle(cx).is_focused(window)
    });
    assert!(has_keys, "the diagram tab takes the keys back");
    cx.read(|cx| {
        assert_eq!(setup.canvas.read(cx).items_len(), 1, "only the diagram");
        assert_eq!(other.read(cx).items_len(), 1);
    });
    // A second `Esc` has nothing to leave.
    cx.dispatch_action(ExitFocus);
    cx.run_until_parked();
    assert_eq!(centers(&setup, cx).len(), 2);
}

#[gpui::test]
async fn a_dirty_code_buffer_survives_esc_in_the_previous_pane(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "validate", cx).await;
    let editor = focus_info(&setup, cx).code_editor.unwrap();
    editor.update_in(cx, |editor, window, cx| {
        editor.insert("// edited\n", window, cx);
    });
    leave(&setup, cx).await;

    assert_eq!(centers(&setup, cx), std::slice::from_ref(&setup.canvas));
    cx.read(|cx| {
        let pane = setup.canvas.read(cx);
        assert_eq!(pane.items_len(), 2, "the diagram and the moved editor");
        let moved = pane
            .items()
            .find_map(|item| item.downcast::<Editor>())
            .expect("the editor moved");
        assert_eq!(moved, editor);
        assert!(moved.read(cx).is_dirty(cx));
        assert!(text_of(&moved, cx).contains("// edited"));
    });
    let file = std::fs::canonicalize(setup.temp.path())
        .unwrap()
        .join("repo/src/validate.rs");
    assert_eq!(
        std::fs::read_to_string(file).unwrap(),
        VALIDATE,
        "nothing was saved or lost"
    );
}

#[gpui::test]
async fn proportions_and_the_strip_restore_on_the_next_entry(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "validate", cx).await;
    setup.workspace.update(cx, |workspace, cx| {
        assert!(bongos_window::set_split_flexes(
            workspace,
            &setup.canvas,
            &[0.3, 1.5, 1.2],
            cx
        ));
    });
    cx.dispatch_action(ToggleStrip);
    leave(&setup, cx).await;
    assert_eq!(centers(&setup, cx), std::slice::from_ref(&setup.canvas));

    let saved = view_state::read_focus(&view_state::state_path(&setup.state_dir, "l1"));
    assert!(!saved.strip_shown);
    let expected = [0.1, 0.5, 0.4];
    for (share, expected) in saved.proportions().iter().zip(expected) {
        assert!((share - expected).abs() < 1e-4, "{saved:?}");
    }

    enter_on(&setup, "save", cx).await;
    let flexes = setup.workspace.read_with(cx, |workspace, _| {
        bongos_window::split_flexes(workspace, &setup.canvas).unwrap()
    });
    let restored = shares([flexes[0].1, flexes[1].1, flexes[2].1]).unwrap();
    for (share, expected) in restored.iter().zip(expected) {
        assert!((share - expected).abs() < 1e-4, "{restored:?}");
    }
    assert!(!focus_info(&setup, cx).strip_shown);
    setup
        .view
        .read_with(cx, |view, _| assert_eq!(view.focus_strip(), Some(false)));
}

/// Opens `repo/src/<name>` in `pane`, returning its editor.
async fn open_in(
    setup: &Setup,
    pane: &Entity<Pane>,
    name: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let file = std::fs::canonicalize(setup.temp.path())
        .unwrap()
        .join("repo/src")
        .join(name);
    let open = setup.workspace.update_in(cx, |workspace, window, cx| {
        let path = workspace
            .project()
            .read(cx)
            .find_project_path(&file, cx)
            .unwrap();
        workspace.open_path(path, Some(pane.downgrade()), true, window, cx)
    });
    let item = open.await.unwrap();
    cx.run_until_parked();
    item.downcast::<Editor>().expect("an editor")
}

#[gpui::test]
async fn esc_keeps_a_clean_tab_the_user_opened_in_the_code_pane(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "validate", cx).await;
    let info = focus_info(&setup, cx);
    let code = info.code_pane.clone().unwrap();
    let focus_editor = info.code_editor.clone().unwrap();
    let opened = open_in(&setup, &code, "other.rs", cx).await;
    cx.read(|cx| assert_eq!(code.read(cx).items_len(), 2));
    leave(&setup, cx).await;

    assert_eq!(centers(&setup, cx), std::slice::from_ref(&setup.canvas));
    cx.read(|cx| {
        let pane = setup.canvas.read(cx);
        assert_eq!(
            pane.items_len(),
            2,
            "the diagram and the file the user opened"
        );
        let editors: Vec<Entity<Editor>> = pane
            .items()
            .filter_map(|item| item.downcast::<Editor>())
            .collect();
        assert_eq!(
            editors,
            std::slice::from_ref(&opened),
            "focus mode's own editor went"
        );
        assert!(!opened.read(cx).is_dirty(cx));
        assert_ne!(opened, focus_editor);
    });
}

#[gpui::test]
async fn a_double_click_in_a_pane_that_is_not_active_enters_on_that_diagram(
    cx: &mut TestAppContext,
) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    let other = setup.workspace.update_in(cx, |workspace, window, cx| {
        workspace.split_pane(setup.canvas.clone(), SplitDirection::Right, window, cx)
    });
    open_in(&setup, &other, "other.rs", cx).await;
    let active = setup
        .workspace
        .read_with(cx, |workspace, _| workspace.active_pane().clone());
    assert_eq!(active, other, "the other pane is active");
    cx.update(|window, cx| window.draw(cx).clear());

    let at = setup
        .view
        .read_with(cx, |view, _| view.screen_point_in("save"))
        .expect("the box is painted");
    cx.simulate_event(gpui::MouseDownEvent {
        button: gpui::MouseButton::Left,
        position: at,
        modifiers: gpui::Modifiers::default(),
        click_count: 2,
        first_mouse: false,
    });
    cx.simulate_event(gpui::MouseUpEvent {
        button: gpui::MouseButton::Left,
        position: at,
        modifiers: gpui::Modifiers::default(),
        click_count: 2,
    });
    cx.run_until_parked();
    until(&setup, cx, showing("save")).await;

    let info = focus_info(&setup, cx);
    assert_eq!(info.canvas_pane.as_ref(), Some(&setup.canvas));
    let (code, note) = (info.code_pane.unwrap(), info.note_pane.unwrap());
    assert_eq!(
        centers(&setup, cx),
        [setup.canvas.clone(), code, note, other.clone()],
        "the clicked diagram's pane was split, not the active one"
    );
    cx.read(|cx| assert_eq!(other.read(cx).items_len(), 1));
}

#[gpui::test]
async fn a_dirty_note_survives_esc_in_the_previous_pane(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "validate", cx).await;
    let (note, _) = focus_info(&setup, cx).note_editor.unwrap();
    note.update_in(cx, |editor, window, cx| editor.insert("more\n", window, cx));
    leave(&setup, cx).await;

    assert_eq!(centers(&setup, cx), std::slice::from_ref(&setup.canvas));
    cx.read(|cx| {
        let pane = setup.canvas.read(cx);
        assert_eq!(pane.items_len(), 2, "the diagram and the note");
        let moved = pane
            .items()
            .find_map(|item| item.downcast::<Editor>())
            .expect("the note moved");
        assert_eq!(moved, note);
        assert!(moved.read(cx).is_dirty(cx));
    });
    assert_eq!(
        std::fs::read_to_string(setup.task.join("notes/flow/validate.md")).unwrap(),
        "# Validate input\nchecks first\n",
        "nothing was saved or lost"
    );
}

#[gpui::test]
async fn esc_with_the_canvas_pane_closed_keeps_the_code_pane(cx: &mut TestAppContext) {
    let (setup, mut cx) = setup(cx, false).await;
    let cx = &mut cx;
    enter_on(&setup, "validate", cx).await;
    let info = focus_info(&setup, cx);
    let code = info.code_pane.clone().unwrap();
    let (note, _) = info.note_editor.clone().unwrap();
    note.update_in(cx, |editor, window, cx| editor.insert("more\n", window, cx));
    // The user closes the canvas pane; its diagram tab goes into the code pane.
    setup.workspace.update_in(cx, |workspace, window, cx| {
        workspace
            .close_pane_keeping_tabs(&setup.canvas, &code, window, cx)
            .unwrap()
    });
    cx.run_until_parked();
    leave(&setup, cx).await;

    assert_eq!(
        centers(&setup, cx),
        std::slice::from_ref(&code),
        "the note pane closed into the code pane"
    );
    cx.read(|cx| {
        let pane = code.read(cx);
        assert_eq!(pane.items_len(), 2, "the diagram and the dirty note");
        assert!(
            pane.items()
                .any(|item| item.item_id() == setup.view.entity_id())
        );
        let editors: Vec<Entity<Editor>> = pane
            .items()
            .filter_map(|item| item.downcast::<Editor>())
            .collect();
        assert_eq!(
            editors,
            std::slice::from_ref(&note),
            "the clean code editor went"
        );
    });
}

#[gpui::test]
async fn the_focus_banner_reports_focus_banner_mode(cx: &mut TestAppContext) {
    let banner = cx.new(|cx| FocusBanner {
        reason: "no code".to_string(),
        text: "The box has no code.".to_string(),
        focus_handle: cx.focus_handle(),
    });
    let mode = cx.read(|cx| {
        workspace::item::ItemHandle::major_mode(&banner, cx)
            .as_str()
            .to_string()
    });
    assert_eq!(mode, "focus-banner-mode");
}
