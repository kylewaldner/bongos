//! What a click on a box opens in a review: the diff with a chip, the code, or a fallback that
//! says why; the mode kept per task; and show in diagram. Real files in a temporary directory,
//! a fake clock and a Review tab with no files, so a reveal says which file it asked for.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_diagram_model::{
    CodeBinding, Diagram, HunkBinding, HunkRef, Node, NodeMeta, NodeType, render,
};
use bongos_review::objects::ObjectStore;
use bongos_review::{ReviewStore, ViewStateStore};
use bongos_review_model::{FakeClock, PrKey, Side, parse_pr_ref};
use bongos_review_ui::{RevealTarget, ReviewView};
use editor::Editor;
use fs::{FakeFs, RealFs};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Modifiers, TestAppContext, VisualContext as _,
    VisualTestContext, WindowHandle,
};
use project::Project;
use settings::{DiagramReviewClickMode as ClickMode, Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, MultiWorkspace, Workspace};

use super::{DiagramView, ViewRow};
use crate::DiagramSettings;
use crate::actions::{OpenCode, OpenDiff};
use crate::focus::highlighted_rows;
use crate::review_clicks::*;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;

const TASK: &str = "l1";
const HEAD: &str = "aaaaaaaa1111111111111111111111111111111a";
const VALIDATE: &str = "fn a() {}\n\nfn validate() {\n    check();\n}\n\nfn b() {}\n";

fn pr() -> PrKey {
    parse_pr_ref("acme/shop#7").unwrap()
}

fn boxed(id: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

fn with_code(mut node: Node, path: &str, start: u32, end: u32) -> Node {
    node.bongos.get_or_insert_with(NodeMeta::default).code = Some(CodeBinding {
        path: path.to_string(),
        start_line: start,
        end_line: end,
        symbol: None,
        snippet: None,
        state: None,
        proposal: None,
        extra: Default::default(),
    });
    node
}

fn hunk(path: &str, new_start: u32, new_len: u32) -> HunkRef {
    HunkRef {
        path: path.to_string(),
        side: "RIGHT".to_string(),
        new_start,
        new_len,
        extra: Default::default(),
    }
}

fn with_hunks(mut node: Node, hunks: Vec<HunkRef>) -> Node {
    node.bongos.get_or_insert_with(NodeMeta::default).hunks = Some(HunkBinding {
        pr: serde_json::to_value(pr()).unwrap(),
        head: HEAD.to_string(),
        hunks: Some(hunks),
        extra: Default::default(),
    });
    node
}

/// `both` shows two hunks and code, `hunks` one hunk, `code` code only, `plain` nothing, and
/// `twin` the same hunk as `hunks`.
fn flow() -> Diagram {
    Diagram {
        nodes: vec![
            with_hunks(
                with_code(boxed("both", 0), "src/validate.rs", 3, 5),
                vec![hunk("src/a.rs", 10, 3), hunk("src/b.rs", 2, 1)],
            ),
            with_hunks(boxed("hunks", 220), vec![hunk("src/a.rs", 11, 2)]),
            with_code(boxed("code", 440), "src/validate.rs", 1, 1),
            boxed("plain", 660),
            with_hunks(boxed("twin", 880), vec![hunk("src/a.rs", 12, 1)]),
        ],
        ..Diagram::default()
    }
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

fn seed(root: &Path) -> PathBuf {
    let task = root.join("task");
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&flow())).unwrap();
    task
}

fn new_store(cx: &mut TestAppContext, state_dir: &Path) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    let state_dir = state_dir.to_path_buf();
    cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state_dir);
        store
    })
}

/// A Review tab of the pull request, with no files, for the task `TASK`.
fn review_tab(cx: &mut TestAppContext, root: &Path) -> Entity<ReviewView> {
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let store = {
        let (clock, root) = (clock.clone(), root.to_path_buf());
        cx.new(move |_| {
            ReviewStore::new(
                ObjectStore::new("git", root.join("mirror")),
                root.join("cache"),
                clock,
            )
        })
    };
    let session = cx
        .update(|cx| store.update(cx, |store, cx| store.session(TASK, pr(), None, cx)))
        .unwrap();
    let state = ViewStateStore::new(root.join("review-state"));
    cx.new(|cx| ReviewView::new(session, state, clock, cx))
}

struct Rig {
    temp: TempDir,
    view: Entity<DiagramView>,
    review: Option<Entity<ReviewView>>,
}

/// A diagram tab on `flow` in a window of its own, with a Review tab for its task when `review`.
fn rig(cx: &mut TestAppContext, review: bool) -> (Rig, &mut VisualTestContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let task = seed(&root);
    let review = review.then(|| review_tab(cx, &root));
    let store = new_store(cx, &root.join("state"));
    let (view, cx) = cx.add_window_view(move |_, cx| {
        DiagramView::new(
            ViewRow::new(TASK, "flow"),
            task,
            store,
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    cx.run_until_parked();
    view.update_in(cx, |view, window, cx| window.focus(&view.focus_handle, cx));
    cx.update(|window, cx| window.draw(cx).clear());
    (Rig { temp, view, review }, cx)
}

fn click(rig: &Rig, id: &str, cx: &mut VisualTestContext) {
    let at = rig.view.read_with(cx, |view, _| {
        let rect = view.rect_of(id).unwrap();
        let on_canvas = view
            .transform()
            .to_screen(bongos_diagram_model::layout::Point::new(
                rect.x + 10.0,
                rect.y + 10.0,
            ));
        view.viewport.get().origin + on_canvas
    });
    cx.simulate_click(at, Modifiers::default());
    cx.run_until_parked();
}

fn chip(rig: &Rig, cx: &mut VisualTestContext) -> Option<(String, Vec<(String, Option<u32>)>)> {
    rig.review.as_ref().unwrap().read_with(cx, |view, _| {
        view.node_chip().map(|chip| {
            (
                chip.title.clone(),
                chip.hunks
                    .iter()
                    .map(|hunk| (hunk.file.clone(), hunk.line))
                    .collect(),
            )
        })
    })
}

fn notice(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.view
        .read_with(cx, |view, _| view.notice().map(str::to_string))
}

fn set_mode(rig: &Rig, mode: ClickMode, cx: &mut VisualTestContext) {
    rig.view
        .update(cx, |view, cx| view.set_review_click_mode(mode, cx));
    cx.run_until_parked();
}

#[test]
fn a_box_opens_what_the_mode_says_and_falls_back_to_what_it_has() {
    let bound = |code: bool, hunks: usize| Bound {
        code: code.then(|| ("src/a.rs".to_string(), 1, 2)),
        hunks: (0..hunks)
            .map(|_| RevealTarget {
                file: "src/a.rs".to_string(),
                line: Some(1),
                side: Side::Right,
                hunk: None,
            })
            .collect(),
    };
    let said = |open, notice| Decision { open, notice };
    assert_eq!(
        decide(ClickMode::Diff, &bound(true, 1)),
        said(Open::Diff, None)
    );
    assert_eq!(
        decide(ClickMode::Code, &bound(true, 1)),
        said(Open::Code, None)
    );
    assert_eq!(
        decide(ClickMode::Diff, &bound(true, 0)),
        said(Open::Code, Some(ONLY_CODE))
    );
    assert_eq!(
        decide(ClickMode::Code, &bound(false, 2)),
        said(Open::Diff, Some(ONLY_HUNKS))
    );
    assert_eq!(
        decide(ClickMode::Code, &bound(true, 0)),
        said(Open::Code, None)
    );
    assert_eq!(
        decide(ClickMode::Diff, &bound(false, 2)),
        said(Open::Diff, None)
    );
    assert_eq!(
        decide(ClickMode::Ask, &bound(true, 1)),
        said(Open::Ask, None)
    );
    assert_eq!(
        decide(ClickMode::Diff, &bound(false, 0)),
        said(Open::Nothing, Some(NOTHING_BOUND))
    );
}

#[test]
fn the_mode_cycles_and_defaults_to_the_setting_in_a_review_and_to_code_outside_one() {
    assert_eq!(next_mode(ClickMode::Diff), ClickMode::Code);
    assert_eq!(next_mode(ClickMode::Code), ClickMode::Ask);
    assert_eq!(next_mode(ClickMode::Ask), ClickMode::Diff);
    assert_eq!(effective_mode(None, ClickMode::Diff, true), ClickMode::Diff);
    assert_eq!(effective_mode(None, ClickMode::Ask, true), ClickMode::Ask);
    assert_eq!(
        effective_mode(None, ClickMode::Diff, false),
        ClickMode::Code
    );
    assert_eq!(
        effective_mode(Some(ClickMode::Ask), ClickMode::Diff, false),
        ClickMode::Ask
    );
}

#[test]
fn a_place_finds_the_boxes_whose_hunks_overlap_it_on_its_side() {
    let diagram = flow();
    let ids = |file: &str, side, lines| boxes_for_place(&diagram, file, side, lines);
    assert_eq!(
        ids("src/a.rs", Side::Right, 12..13),
        ["both", "hunks", "twin"]
    );
    assert_eq!(ids("src/a.rs", Side::Right, 10..11), ["both"]);
    assert!(ids("src/a.rs", Side::Right, 13..14).is_empty());
    assert_eq!(ids("src/b.rs", Side::Right, 2..3), ["both"]);
    assert!(ids("src/a.rs", Side::Left, 12..13).is_empty());
    assert!(ids("src/a.rs", Side::Right, 20..21).is_empty());
    assert!(ids("src/c.rs", Side::Right, 1..99).is_empty());
}

#[gpui::test]
async fn in_mode_diff_a_click_asks_for_the_first_hunk_and_shows_the_chip(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, true);
    click(&rig, "both", cx);

    assert_eq!(
        chip(&rig, cx),
        Some((
            "Box both".to_string(),
            vec![
                ("src/a.rs".to_string(), Some(10)),
                ("src/b.rs".to_string(), Some(2))
            ]
        ))
    );
    // The Review tab has no files, so the reveal of the first hunk says which file it asked for.
    assert!(
        notice(&rig, cx).is_some_and(|text| text.starts_with("src/a.rs ")),
        "{:?}",
        notice(&rig, cx)
    );
    let label = rig
        .review
        .as_ref()
        .unwrap()
        .read_with(cx, |view, _| view.chip_label());
    assert_eq!(label.as_deref(), Some("from diagram: Box both"));
}

#[gpui::test]
async fn a_click_outside_a_review_only_selects_and_shows_the_popover(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, false);
    click(&rig, "both", cx);
    rig.view.read_with(cx, |view, cx| {
        assert_eq!(view.selected(), Some("both"));
        assert!(view.popover().is_some());
        assert_eq!(view.notice(), None);
        assert_eq!(
            view.review_click_mode(cx),
            ClickMode::Code,
            "code outside a review"
        );
    });
}

#[gpui::test]
async fn a_box_with_only_one_kind_of_binding_falls_back_and_says_so(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, true);
    // Mode diff on a box with only code: the code opens (nothing here to open it in) and it says so.
    click(&rig, "code", cx);
    assert_eq!(notice(&rig, cx).as_deref(), Some(ONLY_CODE));
    assert_eq!(chip(&rig, cx), None, "no diff was shown");

    // Mode code on a box with only hunks: the diff.
    set_mode(&rig, ClickMode::Code, cx);
    click(&rig, "hunks", cx);
    assert_eq!(
        chip(&rig, cx).map(|chip| chip.0).as_deref(),
        Some("Box hunks")
    );
    // The notice names the reveal's error, replacing "only hunks bound" once it failed.
    assert!(notice(&rig, cx).is_some());

    click(&rig, "plain", cx);
    assert_eq!(notice(&rig, cx).as_deref(), Some(NOTHING_BOUND));
}

#[gpui::test]
async fn in_mode_ask_a_box_with_both_asks_and_a_box_with_one_opens_it(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, true);
    set_mode(&rig, ClickMode::Ask, cx);
    // Only hunks: nothing to ask, the diff opens.
    rig.view.update_in(cx, |view, window, cx| {
        view.select_box(Some("hunks".to_string()), false, cx);
        view.open_selected(None, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(
        chip(&rig, cx).map(|chip| chip.0).as_deref(),
        Some("Box hunks")
    );

    // Both: the pick offers the diff and the code, and the first is taken.
    let offered: Rc<Cell<usize>> = Rc::new(Cell::new(0));
    rig.view.update(cx, |view, _| {
        let offered = offered.clone();
        view.set_edge_picker(Some(Box::new(move |choices| {
            offered.set(choices.len());
            assert_eq!(choices[0].target, "diff");
            assert_eq!(choices[1].target, "code");
            Some(0)
        })));
    });
    rig.view.update_in(cx, |view, window, cx| {
        view.select_box(Some("both".to_string()), false, cx);
        view.open_selected(None, window, cx);
    });
    cx.run_until_parked();
    assert_eq!(offered.get(), 2);
    assert_eq!(
        chip(&rig, cx).map(|chip| chip.0).as_deref(),
        Some("Box both")
    );
}

#[gpui::test]
async fn o_and_capital_o_open_the_other_mode_for_once(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, true);
    set_mode(&rig, ClickMode::Code, cx);
    rig.view.update(cx, |view, cx| {
        view.select_box(Some("both".to_string()), false, cx)
    });
    assert_eq!(chip(&rig, cx), None);

    cx.dispatch_action(OpenDiff);
    cx.run_until_parked();
    assert_eq!(
        chip(&rig, cx).map(|chip| chip.0).as_deref(),
        Some("Box both")
    );
    rig.view.read_with(cx, |view, cx| {
        assert_eq!(view.review_click_mode(cx), ClickMode::Code)
    });

    // Nothing is selected: it says so.
    rig.view
        .update(cx, |view, cx| view.select_box(None, false, cx));
    cx.dispatch_action(OpenCode);
    assert_eq!(notice(&rig, cx).as_deref(), Some(SELECT_FIRST));
}

#[gpui::test]
async fn the_mode_survives_a_new_store_and_keeps_the_rest_of_the_file(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, true);
    let state = rig.temp.path().join("state");
    rig.view
        .update(cx, |view, cx| view.cycle_review_click_mode(cx));
    rig.view
        .update(cx, |view, cx| view.cycle_review_click_mode(cx));
    cx.run_until_parked();
    rig.view.read_with(cx, |view, cx| {
        assert_eq!(view.review_click_mode(cx), ClickMode::Ask)
    });
    let file = crate::view_state::state_path(&state, TASK);
    assert_eq!(
        crate::view_state::read_click_mode(&file),
        Some(ClickMode::Ask)
    );

    // A tab on a new store reads it back.
    let root = std::fs::canonicalize(rig.temp.path()).unwrap();
    let store = new_store(cx, &state);
    let task = root.join("task");
    let (again, cx) = cx.add_window_view(move |_, cx| {
        DiagramView::new(
            ViewRow::new(TASK, "flow"),
            task,
            store,
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    cx.run_until_parked();
    again.read_with(cx, |view, cx| {
        assert_eq!(view.review_click_mode(cx), ClickMode::Ask)
    });
}

#[test]
fn a_mode_this_version_does_not_know_does_not_cost_the_zoom() {
    let temp = TempDir::new().unwrap();
    let file = temp.path().join("l1.json");
    std::fs::write(
        &file,
        r#"{"diagrams": {"flow": {"zoom": 2.0}}, "review_click_mode": "teleport"}"#,
    )
    .unwrap();
    assert_eq!(crate::view_state::read_click_mode(&file), None);
    assert_eq!(crate::view_state::read_diagram(&file, "flow").zoom, 2.0);
    crate::view_state::write_click_mode(&file, ClickMode::Code).unwrap();
    assert_eq!(crate::view_state::read_diagram(&file, "flow").zoom, 2.0);
    assert_eq!(
        crate::view_state::read_click_mode(&file),
        Some(ClickMode::Code)
    );
}

#[gpui::test]
async fn show_in_diagram_selects_the_box_of_the_hunk_and_asks_when_several_match(
    cx: &mut TestAppContext,
) {
    let (rig, cx) = rig(cx, true);
    let place = |file: &str, line| RevealTarget {
        file: file.to_string(),
        line: Some(line),
        side: Side::Right,
        hunk: Some(0),
    };
    // Only `both` holds b.rs line 2.
    rig.view.update_in(cx, |view, window, cx| {
        view.show_place(&place("src/b.rs", 2), 2..3, window, cx)
    });
    rig.view
        .read_with(cx, |view, _| assert_eq!(view.selected(), Some("both")));

    // Nothing holds a.rs line 40.
    rig.view.update_in(cx, |view, window, cx| {
        view.show_place(&place("src/a.rs", 40), 40..41, window, cx)
    });
    assert_eq!(notice(&rig, cx).as_deref(), Some(NO_BOX_FOR_PLACE));

    // Three boxes hold a.rs line 12: the pick list offers them and the second is taken.
    let offered: Rc<Cell<usize>> = Rc::new(Cell::new(0));
    rig.view.update(cx, |view, _| {
        let offered = offered.clone();
        view.set_edge_picker(Some(Box::new(move |choices| {
            offered.set(choices.len());
            assert_eq!(choices[1].label, "Box hunks");
            Some(1)
        })));
    });
    rig.view.update_in(cx, |view, window, cx| {
        view.show_place(&place("src/a.rs", 12), 12..13, window, cx)
    });
    assert_eq!(offered.get(), 3);
    rig.view
        .read_with(cx, |view, _| assert_eq!(view.selected(), Some("hunks")));
}

#[gpui::test]
async fn a_review_tab_without_a_diff_has_no_place_at_the_cursor(cx: &mut TestAppContext) {
    let (rig, cx) = rig(cx, true);
    // The Review tab has no diff, so there is no cursor to show.
    let place = rig
        .review
        .as_ref()
        .unwrap()
        .read_with(cx, |view, cx| view.place_at_cursor(cx));
    assert_eq!(place, None);
}

/// A workspace on a project holding `src/validate.rs`, with a diagram tab and a Review tab of the
/// task.
async fn app_rig(
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<DiagramView>,
    Entity<ReviewView>,
    TempDir,
    VisualTestContext,
) {
    cx.executor().allow_parking();
    cx.update(|cx| {
        AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/validate.rs"), VALIDATE).unwrap();
    let task = seed(&root);
    let real: Arc<dyn fs::Fs> = Arc::new(RealFs::new(None, cx.executor()));
    let project = Project::test(real, [repo.as_path()], cx).await;
    let store = new_store(cx, &root.join("state"));
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    workspace.update(cx, |workspace, _| crate::actions::register(workspace));
    let mut owned = VisualTestContext::from_window(window.into(), cx);
    let review = review_tab(cx, &root);
    let view = owned.new_window_entity(|_, cx| {
        DiagramView::new(
            ViewRow::new(TASK, "flow"),
            task.clone(),
            store,
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    workspace.update_in(&mut owned, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    owned.run_until_parked();
    view.update_in(&mut owned, |view, window, cx| {
        window.focus(&view.focus_handle, cx)
    });
    (workspace, view, review, temp, owned)
}

#[gpui::test]
async fn in_mode_code_the_head_file_opens_at_the_bound_range(cx: &mut TestAppContext) {
    let (workspace, view, _review, _temp, mut cx) = app_rig(cx).await;
    let cx = &mut cx;
    view.update(cx, |view, cx| {
        view.set_review_click_mode(ClickMode::Code, cx);
        view.select_box(Some("both".to_string()), false, cx);
    });
    cx.dispatch_action(OpenCode);
    cx.run_until_parked();
    cx.condition(&workspace, |workspace, cx| {
        workspace.active_item_as::<Editor>(cx).is_some()
    })
    .await;
    cx.run_until_parked();

    workspace.read_with(cx, |workspace, cx| {
        let editor = workspace.active_item_as::<Editor>(cx).unwrap();
        let buffer = editor.read(cx).buffer().read(cx).as_singleton().unwrap();
        let name = buffer.read(cx).file().unwrap().file_name(cx).to_string();
        assert_eq!(name, "validate.rs");
        assert_eq!(highlighted_rows(&editor, cx), [(2, 4)], "lines 3 to 5");
    });
}
