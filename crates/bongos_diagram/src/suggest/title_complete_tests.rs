//! Title completion: a query per edit, the earlier one dropped, stale results ignored, nothing
//! queried while the setting is off, and the ghost gone on a commit.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_diagram_model::{Diagram, Direction, Node, NodeType, render};
use bongos_suggest_model::types::TitleCandidate;
use fs::FakeFs;
use futures::channel::oneshot;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, Task, TestAppContext,
    VisualContext as _, VisualTestContext, WeakEntity,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::super::{GlobalTitleSource, TitleSource};
use super::word_at_end;
use crate::DiagramSettings;
use crate::freeform::title_edit;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::view::{DiagramView, ViewRow};

type Pending = Arc<Mutex<Vec<(String, oneshot::Sender<Vec<TitleCandidate>>)>>>;

/// A source whose lookups wait for the test to answer them, and which counts the lookups dropped.
#[derive(Default)]
struct FakeSource {
    pending: Pending,
    drops: Arc<AtomicUsize>,
}

struct DropCount(Arc<AtomicUsize>);

impl Drop for DropCount {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl TitleSource for FakeSource {
    fn complete(
        &self,
        _: WeakEntity<Project>,
        prefix: String,
        cx: &mut gpui::App,
    ) -> Task<Vec<TitleCandidate>> {
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().push((prefix, tx));
        let guard = DropCount(self.drops.clone());
        cx.spawn(async move |_| {
            let _guard = guard;
            rx.await.unwrap_or_default()
        })
    }
}

fn candidate(title: &str) -> TitleCandidate {
    TitleCandidate {
        title: title.to_string(),
        detail: None,
    }
}

fn init(cx: &mut TestAppContext, suggestions: bool) -> (Pending, Arc<AtomicUsize>) {
    let source = FakeSource::default();
    let handles = (source.pending.clone(), source.drops.clone());
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.freeform = Some(true);
                diagram
                    .suggestions
                    .get_or_insert_default()
                    .enabled = Some(suggestions);
            });
        });
        cx.set_global(GlobalTitleSource(Arc::new(source)));
    });
    handles
}

fn seed(root: &Path) -> PathBuf {
    let task = root.join("task");
    let mut diagram = Diagram::new_freeform("Flow", Direction::Right);
    let mut node = Node::new("a", NodeType::Text, 0, 0, 160, 60);
    node.text = Some(String::new());
    diagram.nodes = vec![node];
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&diagram)).unwrap();
    task
}

/// A tab with the title of its box `a` being edited.
fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (Entity<DiagramView>, &'a mut VisualTestContext) {
    let task = seed(temp.path());
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    });
    let (view, cx) = cx.add_window_view(move |_, cx| {
        DiagramView::new(
            ViewRow::new("l1", "flow"),
            task,
            store,
            WeakEntity::new_invalid(),
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    view.update(cx, |view, cx| {
        view.select_box(Some("a".to_string()), false, cx)
    });
    let began = view.update_in(cx, |view, window, cx| {
        title_edit::begin(view, "a", window, cx)
    });
    assert!(began);
    cx.run_until_parked();
    (view, cx)
}

fn type_text(view: &Entity<DiagramView>, text: &str, cx: &mut VisualTestContext) {
    let editor = view.read_with(cx, |view, _| title_edit::editor(view).unwrap());
    editor.update_in(cx, |editor, window, cx| editor.insert(text, window, cx));
    cx.run_until_parked();
}

fn ghost_text(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| view.ghosts().title().map(|g| g.text.clone()))
}

fn answer(pending: &Pending, index: usize, titles: &[&str], cx: &mut VisualTestContext) {
    let tx = pending.lock().unwrap().remove(index).1;
    tx.send(titles.iter().map(|title| candidate(title)).collect())
        .ok();
    cx.run_until_parked();
}

#[test]
fn the_word_is_the_trailing_identifier_run() {
    assert_eq!(word_at_end("a Pa_1"), Some("Pa_1".to_string()));
    assert_eq!(word_at_end("Pay "), None);
    assert_eq!(word_at_end(""), None);
    assert_eq!(word_at_end("x-y"), Some("y".to_string()));
}

#[gpui::test]
async fn typing_again_drops_the_first_query_and_only_the_last_shows(cx: &mut TestAppContext) {
    let (pending, drops) = init(cx, true);
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    type_text(&view, "P", cx);
    assert_eq!(pending.lock().unwrap().len(), 1);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    type_text(&view, "a", cx);
    assert_eq!(drops.load(Ordering::SeqCst), 1, "the P query was dropped");
    {
        let calls = pending.lock().unwrap();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].0, "Pa");
    }
    // The first query's channel is closed, so answering it does nothing.
    answer(&pending, 1, &["Payment", "Pager"], cx);
    assert_eq!(ghost_text(&view, cx), Some("ger".to_string()));
}

#[gpui::test]
async fn a_stale_result_is_ignored(cx: &mut TestAppContext) {
    let (pending, _) = init(cx, true);
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    type_text(&view, "Pa", cx);
    // The word before the caret changes without a query starting (a late answer for "Pa").
    let editor = view.read_with(cx, |view, _| title_edit::editor(view).unwrap());
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text("Pb", window, cx);
        editor.move_to_end(&editor::actions::MoveToEnd, window, cx);
    });
    // Answer the "Pa" lookup (index 0) after the text moved on.
    let (prefix, tx) = pending.lock().unwrap().remove(0);
    assert_eq!(prefix, "Pa");
    tx.send(vec![candidate("Payment")]).ok();
    cx.run_until_parked();
    assert_eq!(ghost_text(&view, cx), None);
}

#[gpui::test]
async fn a_commit_clears_the_ghost_and_drops_the_query(cx: &mut TestAppContext) {
    let (pending, drops) = init(cx, true);
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    type_text(&view, "Pa", cx);
    answer(&pending, 0, &["Payment"], cx);
    assert_eq!(ghost_text(&view, cx), Some("yment".to_string()));
    type_text(&view, "y", cx);
    assert_eq!(ghost_text(&view, cx), None, "typing clears it");
    let before = drops.load(Ordering::SeqCst);
    view.update(cx, |view, cx| title_edit::commit_edit(view, cx));
    assert_eq!(ghost_text(&view, cx), None);
    assert_eq!(drops.load(Ordering::SeqCst), before + 1, "the query dropped");
    view.read_with(cx, |view, _| assert!(!view.ghosts().has_title_query()));
}

#[gpui::test]
async fn a_disabled_setting_makes_no_query(cx: &mut TestAppContext) {
    let (pending, drops) = init(cx, false);
    let temp = TempDir::new().unwrap();
    let (view, cx) = open(cx, &temp);
    assert!(!cx.update(|_, cx| DiagramSettings::get_global(cx).suggestions.enabled));
    type_text(&view, "Pa", cx);
    assert!(pending.lock().unwrap().is_empty());
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert_eq!(ghost_text(&view, cx), None);
}
