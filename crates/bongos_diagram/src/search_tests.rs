//! Searching the boxes: the flattened text and the search over it with plain strings, and the tab's
//! search over a diagram and its notes in real files in a temporary directory.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_diagram_model::{CodeBinding, Diagram, Kind, Node, NodeMeta, NodeType, render};
use bongos_isearch_model::Direction;
use bongos_review_model::FakeClock;
use fs::FakeFs;
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{Aborted, BoxSearch, SearchText};
use crate::DiagramSettings;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::view::{DiagramView, ViewRow};

const DAY_ONE: u64 = 951_782_400;

fn boxed(id: &str, title: &str, x: i64, y: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, y, 160, 60);
    node.text = Some(format!("# {title}"));
    node
}

/// Four boxes: "Reserve stock" bound to code, "Release stock", "Ship order" whose note mentions a
/// reservation, and "Bill customer".
fn flow() -> Diagram {
    let mut reserve = boxed("reserve", "Reserve stock", 0, 0);
    reserve.bongos = Some(NodeMeta {
        kind: Some(Kind::Function),
        code: Some(CodeBinding {
            path: "src/stock.rs".to_string(),
            start_line: 1,
            end_line: 9,
            symbol: None,
            snippet: None,
            state: None,
            proposal: None,
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    let release = boxed("release", "Release stock", 220, 0);
    let mut ship = boxed("ship", "Ship order", 440, 0);
    ship.bongos = Some(NodeMeta {
        note: Some("notes/flow/ship.md".to_string()),
        ..NodeMeta::default()
    });
    let bill = boxed("bill", "Bill customer", 660, 0);
    Diagram {
        nodes: vec![reserve, release, ship, bill],
        ..Diagram::default()
    }
}

fn notes() -> HashMap<String, String> {
    HashMap::from([(
        "ship".to_string(),
        "# Ship order\n\nWaits for the pallet\nafter the reservation clears.\n".to_string(),
    )])
}

fn text() -> SearchText {
    SearchText::build(&flow(), &notes())
}

fn search(selected: Option<&str>) -> BoxSearch {
    BoxSearch::new(
        text(),
        Direction::Forward,
        false,
        selected.map(str::to_string),
    )
}

#[test]
fn the_text_has_a_line_for_each_box_with_its_title_kind_path_and_folded_note() {
    let text = text();
    let lines: Vec<&str> = text.as_str().lines().collect();
    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], "Reserve stock | function | src/stock.rs");
    assert_eq!(lines[1], "Release stock | box");
    assert_eq!(
        lines[2],
        "Ship order | box | # Ship order Waits for the pallet after the reservation clears."
    );
    assert_eq!(lines[3], "Bill customer | box");
    // Every offset of a line is that line's box.
    let mut start = 0;
    for (line, id) in lines.iter().zip(["reserve", "release", "ship", "bill"]) {
        for offset in start..start + line.len() {
            assert_eq!(text.box_at(offset), Some(id));
        }
        assert_eq!(text.line_of(id), Some(start..start + line.len()));
        start += line.len() + 1;
    }
}

#[test]
fn c_s_finds_the_title_then_the_next_match_and_c_r_goes_back() {
    let mut search = search(None);
    assert_eq!(search.set_string("res").as_deref(), Some("reserve"));
    // The next match is in the note of "Ship order": a match in a note selects its box.
    assert_eq!(search.repeat(Direction::Forward).as_deref(), Some("ship"));
    assert_eq!(
        search.repeat(Direction::Backward).as_deref(),
        Some("reserve")
    );
    assert!(!search.is_failing());
}

#[test]
fn a_search_past_the_last_match_fails_then_wraps_like_the_editors() {
    let mut search = search(None);
    search.set_string("res");
    search.repeat(Direction::Forward);
    // No more: the search fails and stays on the last match.
    assert_eq!(search.repeat(Direction::Forward).as_deref(), Some("ship"));
    assert!(search.is_failing());
    assert!(search.prompt().starts_with("Failing"));
    // Repeating again wraps to the first.
    assert_eq!(
        search.repeat(Direction::Forward).as_deref(),
        Some("reserve")
    );
    assert!(!search.is_failing());
}

#[test]
fn a_match_only_in_a_note_selects_its_box() {
    let mut search = search(None);
    assert_eq!(search.set_string("pallet").as_deref(), Some("ship"));
}

#[test]
fn case_folds_while_the_string_is_lowercase_and_not_once_it_has_a_capital() {
    let mut search = search(None);
    assert_eq!(search.set_string("BILL").as_deref(), None);
    assert!(search.is_failing());
    let mut search = self::search(None);
    assert_eq!(search.set_string("bill").as_deref(), Some("bill"));
    let mut search = self::search(None);
    assert_eq!(search.set_string("Bill").as_deref(), Some("bill"));
}

#[test]
fn the_search_starts_from_the_selected_box() {
    let mut search = search(Some("release"));
    assert_eq!(search.set_string("stock").as_deref(), Some("release"));
    assert_eq!(
        search.repeat(Direction::Forward).as_deref(),
        Some("release"),
        "a failing search stays on its last match"
    );
    assert!(search.is_failing());
}

#[test]
fn toggling_regexp_searches_the_string_as_a_pattern() {
    let mut search = search(None);
    // As text, "r.s" is not in any line.
    assert_eq!(search.set_string("r.s").as_deref(), None);
    assert!(search.is_failing());
    assert!(!search.is_regexp());
    assert_eq!(search.toggle_regexp().as_deref(), Some("reserve"));
    assert!(search.is_regexp());
    assert!(!search.is_failing());
    assert!(search.prompt().contains("Regexp"));
    // Back to text: nothing matches again.
    assert_eq!(search.toggle_regexp().as_deref(), Some("reserve"));
    assert!(search.is_failing());
}

#[test]
fn a_regexp_that_does_not_compile_says_so_and_keeps_the_selection() {
    let mut search = BoxSearch::new(text(), Direction::Forward, true, None);
    assert_eq!(search.set_string("res").as_deref(), Some("reserve"));
    assert_eq!(search.set_string("res(").as_deref(), Some("reserve"));
    assert!(search.prompt().contains('['));
}

#[test]
fn c_g_puts_the_selection_back_and_trims_a_failing_search_first() {
    // Like the editor's search, it looks on from where it started: the box selected.
    let mut search = search(Some("release"));
    assert_eq!(search.set_string("res").as_deref(), Some("ship"));
    assert_eq!(search.abort(), Aborted::Quit(Some("release".to_string())));

    let mut search = self::search(Some("release"));
    search.set_string("res");
    search.set_string("resx");
    assert!(search.is_failing());
    // The first C-g drops the failing part and goes on, the second ends the search.
    assert_eq!(search.abort(), Aborted::Trimmed(Some("ship".to_string())));
    assert_eq!(search.abort(), Aborted::Quit(Some("release".to_string())));

    let mut search = self::search(None);
    search.set_string("res");
    assert_eq!(search.abort(), Aborted::Quit(None));
}

// The tab.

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

/// A task directory under `root` whose diagram `flow` is [`flow`], with the note of "Ship order".
fn seed(root: &Path) -> PathBuf {
    let task = root.join("task");
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&flow())).unwrap();
    let note = task.join("notes/flow/ship.md");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(&note, &notes()["ship"]).unwrap();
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

fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (Entity<DiagramView>, &'a mut VisualTestContext) {
    init(cx);
    let task = seed(temp.path());
    let store = new_store(cx, &temp.path().join("state"));
    let (view, cx) = cx.add_window_view(|_, cx| {
        let mut view = DiagramView::new(
            ViewRow::new("l1", "flow"),
            task,
            store,
            gpui::WeakEntity::new_invalid(),
            cx,
        );
        view.set_clock(Arc::new(FakeClock::at_unix_seconds(DAY_ONE)));
        view
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    (view, cx)
}

fn selected(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.selected().map(str::to_string))
}

fn begin(view: &Entity<DiagramView>, cx: &mut VisualTestContext, regexp: bool) {
    let task = view.update(cx, |view, cx| {
        view.begin_search(Direction::Forward, regexp, cx)
    });
    cx.run_until_parked();
    drop(task);
    assert!(view.read_with(cx, |view, _| view.search_active()));
}

#[gpui::test]
async fn c_s_res_selects_reserve_stock_and_c_s_again_the_next_match(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    begin(&view, cx, false);
    view.update(cx, |view, cx| view.search_set_string("res", cx));
    assert_eq!(selected(&view, cx).as_deref(), Some("reserve"));
    view.update(cx, |view, cx| view.search_repeat(true, cx));
    assert_eq!(
        selected(&view, cx).as_deref(),
        Some("ship"),
        "the next match is in a note, and it selects its box"
    );
    view.update(cx, |view, cx| view.search_repeat(false, cx));
    assert_eq!(selected(&view, cx).as_deref(), Some("reserve"));
}

#[gpui::test]
async fn a_match_in_note_text_selects_its_box_and_ret_keeps_it(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    begin(&view, cx, false);
    view.update(cx, |view, cx| view.search_set_string("pallet", cx));
    assert_eq!(selected(&view, cx).as_deref(), Some("ship"));
    view.update(cx, |view, cx| view.search_accept(cx));
    assert!(!view.read_with(cx, |view, _| view.search_active()));
    assert_eq!(selected(&view, cx).as_deref(), Some("ship"));
}

#[gpui::test]
async fn the_regexp_toggle_searches_the_string_as_a_pattern(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    begin(&view, cx, false);
    view.update(cx, |view, cx| view.search_set_string("rel.*stock", cx));
    assert_eq!(selected(&view, cx), None, "no line has a literal dot");
    view.update(cx, |view, cx| view.search_toggle_regexp(cx));
    assert_eq!(selected(&view, cx).as_deref(), Some("release"));
}

#[gpui::test]
async fn c_g_puts_the_previous_selection_back(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    view.update(cx, |view, cx| {
        view.select_box(Some("release".to_string()), false, cx)
    });
    begin(&view, cx, false);
    view.update(cx, |view, cx| view.search_set_string("res", cx));
    assert_eq!(selected(&view, cx).as_deref(), Some("ship"));
    let ended = view.update(cx, |view, cx| view.search_abort(cx));
    assert!(ended);
    assert!(!view.read_with(cx, |view, _| view.search_active()));
    assert_eq!(selected(&view, cx).as_deref(), Some("release"));
}
