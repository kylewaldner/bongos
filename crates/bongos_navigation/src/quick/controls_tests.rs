//! Tests of the controls of the quick project search modal: what they show, and that a click
//! reaches the same state as the key of the control.

use std::sync::Arc;

use bongos_minibuffer::SessionView;
use bongos_navigation_model::quick::{Mode, QuickQuery};
use gpui::{
    BorrowAppContext as _, Entity, Modifiers, Pixels, TestAppContext, VisualTestContext, point,
};
use search::ProjectSearchView;
use settings::{QuickStyleContent, SettingsStore};
use workspace::Workspace;

use super::{Kind, PatternRow, pattern_rows};
use crate::find::picker::tests::{dispatch, open_file, setup, type_text};
use crate::quick::actions::{
    QuickToBuffer, QuickToggleCaseSensitive, QuickToggleRegex, QuickToggleWholeWord,
};
use crate::quick::engine::QuickRow;
use crate::quick::patterns::PATTERN_HOST;
use crate::quick::session::{HOST, QuickSession, open_with};
use crate::registry;

const FILES: [(&str, &str); 3] = [
    ("a.rs", "foo\nFoo\nfoobar\nf.o\n"),
    ("b.rs", "foo\nfoo bar\n"),
    ("c.txt", "foo\n"),
];

async fn setup_modal(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let (workspace, mut cx_visual) = setup(cx, &FILES).await;
    cx_visual.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().enabled_for =
                    Some(vec![HOST.to_string(), PATTERN_HOST.to_string()]);
                content.project_search.get_or_insert_default().quick_style =
                    Some(QuickStyleContent::Modal);
            });
        });
    });
    open_file(&workspace, "a.rs", &mut cx_visual).await;
    (workspace, cx_visual)
}

fn open(
    modes: Vec<Mode>,
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
) -> std::rc::Rc<QuickSession> {
    let session = workspace.update_in(cx, |workspace, window, cx| {
        open_with(modes, workspace, window, cx)
    });
    cx.run_until_parked();
    session
}

fn current(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> (QuickQuery, Vec<String>) {
    let handle = cx
        .read(|cx| registry::current(cx, workspace.entity_id()))
        .expect("a session is open");
    let session = handle
        .as_any()
        .downcast_ref::<QuickSession>()
        .expect("a quick session");
    let handle = session.handle().expect("the session is open");
    let mut seen: Vec<bongos_minibuffer::Value> = Vec::new();
    let mut rows = Vec::new();
    while let Some(value) = cx.read(|cx| handle.selected(cx)) {
        if seen.iter().any(|old| Arc::ptr_eq(old, &value)) {
            break;
        }
        if let Some(QuickRow::Match { buffer, line, .. }) = value.downcast_ref::<QuickRow>() {
            let path = cx.read(|cx| {
                buffer
                    .read(cx)
                    .file()
                    .map(|file| file.path().as_unix_str().to_string())
                    .unwrap_or_default()
            });
            rows.push(format!("{path}:{line}"));
        }
        seen.push(value);
        assert!(seen.len() < 100, "the selection wraps");
        dispatch("menu::SelectNext", cx);
    }
    (session.query(), rows)
}

fn prompt(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    let view = cx
        .read(|cx| workspace.read(cx).active_modal::<SessionView>(cx))
        .expect("a prompt is open");
    cx.read(|cx| view.read(cx).prompt_text().to_string())
}

fn bounds(selector: &'static str, cx: &mut VisualTestContext) -> gpui::Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let bounds = bounds(selector, cx);
    cx.simulate_click(bounds.center(), Modifiers::none());
    cx.run_until_parked();
}

/// Clicks segment `segment` (0 off, 1 include, 2 exclude) of the group of row `row`.
fn click_segment(row: usize, segment: usize, cx: &mut VisualTestContext) {
    let selector: &'static str = Box::leak(format!("quick-controls-group-{row}").into_boxed_str());
    let bounds = bounds(selector, cx);
    let x = bounds.origin.x + bounds.size.width * ((segment as f32 + 0.5) / 3.);
    cx.simulate_click(point(x, bounds.center().y), Modifiers::none());
    cx.run_until_parked();
}

fn drawn(selector: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(selector).is_some()
}

fn close(cx: &mut VisualTestContext) {
    dispatch("menu::Cancel", cx);
}

fn bind_keys(cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.bind_keys([
            gpui::KeyBinding::new("alt-r", QuickToggleRegex, None),
            gpui::KeyBinding::new("alt-c", QuickToggleCaseSensitive, None),
            gpui::KeyBinding::new("alt-w", QuickToggleWholeWord, None),
            gpui::KeyBinding::new("ctrl-c ctrl-b", QuickToBuffer, None),
        ]);
    });
}

#[test]
fn the_pattern_rows_follow_the_set_patterns() {
    let mut query = QuickQuery::plain();
    assert_eq!(pattern_rows(&query), [PatternRow::Off]);
    query.include = "*.rs".into();
    assert_eq!(
        pattern_rows(&query),
        [
            PatternRow::Set(Kind::Include, "*.rs".into()),
            PatternRow::Off
        ]
    );
    query.include.clear();
    query.exclude = "a*".into();
    assert_eq!(
        pattern_rows(&query),
        [PatternRow::Set(Kind::Exclude, "a*".into()), PatternRow::Off]
    );
    query.include = "*.rs".into();
    assert_eq!(
        pattern_rows(&query),
        [
            PatternRow::Set(Kind::Include, "*.rs".into()),
            PatternRow::Set(Kind::Exclude, "a*".into())
        ]
    );
}

#[gpui::test]
async fn the_dialog_shows_the_toggles_the_pattern_section_and_open_in_buffer_with_keys(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup_modal(cx).await;
    let cx = &mut cx;
    open(Vec::new(), &workspace, cx);
    for selector in [
        "minibuffer-dialog-controls",
        "quick-controls-regex",
        "quick-controls-case",
        "quick-controls-word",
        "quick-controls-group-0",
        "quick-controls-open-in-buffer",
    ] {
        assert!(drawn(selector, cx), "{selector}");
    }
    assert!(!drawn("quick-controls-group-1", cx), "one row of files");
    assert!(!drawn("quick-controls-pattern-0", cx));
    let unbound = [
        bounds("quick-controls-regex", cx).size.width,
        bounds("quick-controls-case", cx).size.width,
        bounds("quick-controls-word", cx).size.width,
        bounds("quick-controls-open-in-buffer", cx).size.width,
    ];
    close(cx);

    bind_keys(cx);
    open(Vec::new(), &workspace, cx);
    let bound = [
        bounds("quick-controls-regex", cx).size.width,
        bounds("quick-controls-case", cx).size.width,
        bounds("quick-controls-word", cx).size.width,
        bounds("quick-controls-open-in-buffer", cx).size.width,
    ];
    for (ix, (before, after)) in unbound.into_iter().zip(bound).enumerate() {
        assert!(after > before, "control {ix} shows its key");
    }
    close(cx);
}

#[gpui::test]
async fn clicking_regex_and_pressing_its_key_give_the_same_state_and_rows(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_modal(cx).await;
    let cx = &mut cx;
    bind_keys(cx);

    open(Vec::new(), &workspace, cx);
    type_text("fo.", cx);
    click("quick-controls-regex", cx);
    let by_click = current(&workspace, cx);
    close(cx);

    open(Vec::new(), &workspace, cx);
    type_text("fo.", cx);
    cx.simulate_keystrokes("alt-r");
    cx.run_until_parked();
    let by_key = current(&workspace, cx);
    close(cx);

    assert!(by_click.0.regex);
    assert!(!by_click.1.is_empty());
    assert_eq!(by_click, by_key);

    open(Vec::new(), &workspace, cx);
    type_text("fo.", cx);
    click("quick-controls-regex", cx);
    click("quick-controls-regex", cx);
    assert!(
        !current(&workspace, cx).0.regex,
        "a second click switches it off"
    );
    close(cx);
}

#[gpui::test]
async fn clicking_case_and_whole_word_match_their_keys(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_modal(cx).await;
    let cx = &mut cx;
    bind_keys(cx);
    for (selector, key, flags) in [
        ("quick-controls-case", "alt-c", (false, true, false)),
        ("quick-controls-word", "alt-w", (false, false, true)),
    ] {
        open(Vec::new(), &workspace, cx);
        type_text("foo", cx);
        click(selector, cx);
        let by_click = current(&workspace, cx);
        close(cx);

        open(Vec::new(), &workspace, cx);
        type_text("foo", cx);
        cx.simulate_keystrokes(key);
        cx.run_until_parked();
        let by_key = current(&workspace, cx);
        close(cx);

        let query = &by_click.0;
        assert_eq!(
            (query.regex, query.case_sensitive, query.whole_word),
            flags,
            "{selector}"
        );
        assert_eq!(by_click, by_key, "{selector}");
    }
}

#[gpui::test]
async fn choosing_include_on_the_off_row_asks_the_pattern(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_modal(cx).await;
    let cx = &mut cx;
    open(Vec::new(), &workspace, cx);
    type_text("foo", cx);
    click_segment(0, 1, cx);
    assert_eq!(prompt(&workspace, cx), "Include files: ");
    type_text("*.rs", cx);
    dispatch("menu::Confirm", cx);
    let (query, _) = current(&workspace, cx);
    assert_eq!(query.include, "*.rs");
    assert_eq!(query.text, "foo");
    assert!(drawn("quick-controls-pattern-0", cx));
    assert!(
        drawn("quick-controls-group-1", cx),
        "a row to add the other kind"
    );
    assert!(!drawn("quick-controls-pattern-1", cx));

    click_segment(1, 2, cx);
    assert_eq!(prompt(&workspace, cx), "Exclude files: ");
    dispatch("menu::Cancel", cx);
    close(cx);
}

#[gpui::test]
async fn with_both_patterns_set_two_rows_show_both(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_modal(cx).await;
    let cx = &mut cx;
    open(
        vec![Mode::Include("*.rs".into()), Mode::Exclude("b*".into())],
        &workspace,
        cx,
    );
    type_text("foo", cx);
    assert!(drawn("quick-controls-pattern-0", cx));
    assert!(drawn("quick-controls-pattern-1", cx));
    assert!(!drawn("quick-controls-group-2", cx));
    let (query, rows) = current(&workspace, cx);
    assert_eq!(
        (query.include.as_str(), query.exclude.as_str()),
        ("*.rs", "b*")
    );
    assert!(rows.iter().all(|row| row.starts_with("a.rs")));

    // The other kind is taken, so choosing it on a row moves nothing.
    click_segment(0, 2, cx);
    let (query, _) = current(&workspace, cx);
    assert_eq!(
        (query.include.as_str(), query.exclude.as_str()),
        ("*.rs", "b*")
    );
    close(cx);
}

#[gpui::test]
async fn off_clears_a_row_and_the_other_kind_moves_it(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_modal(cx).await;
    let cx = &mut cx;
    open(
        vec![Mode::Include("*.rs".into()), Mode::Exclude("b*".into())],
        &workspace,
        cx,
    );
    type_text("foo", cx);
    click_segment(0, 0, cx);
    let (query, rows) = current(&workspace, cx);
    assert_eq!((query.include.as_str(), query.exclude.as_str()), ("", "b*"));
    assert_eq!(query.text, "foo");
    assert!(rows.iter().any(|row| row.starts_with("a.rs")));
    assert!(rows.iter().all(|row| !row.starts_with("b.rs")));
    assert!(drawn("quick-controls-pattern-0", cx));
    assert!(drawn("quick-controls-group-1", cx), "the add row is back");
    assert!(!drawn("quick-controls-pattern-1", cx));

    // The first row is now the exclude pattern: moving it to include.
    click_segment(0, 1, cx);
    let (query, _) = current(&workspace, cx);
    assert_eq!((query.include.as_str(), query.exclude.as_str()), ("b*", ""));
    click_segment(0, 0, cx);
    let (query, _) = current(&workspace, cx);
    assert_eq!((query.include.as_str(), query.exclude.as_str()), ("", ""));
    assert!(!drawn("quick-controls-group-1", cx));
    close(cx);
}

#[gpui::test]
async fn the_open_in_buffer_button_opens_the_buffer_as_its_key_does(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup_modal(cx).await;
    let cx = &mut cx;
    bind_keys(cx);
    let views = |cx: &mut VisualTestContext| {
        cx.read(|cx| {
            workspace
                .read(cx)
                .items_of_type::<ProjectSearchView>(cx)
                .collect::<Vec<_>>()
        })
    };
    let summary = |view: &Entity<ProjectSearchView>, cx: &mut VisualTestContext| {
        cx.read(|cx| {
            let view = view.read(cx);
            (
                view.search_query_text(cx),
                view.search_options(),
                view.get_matches(cx).len(),
            )
        })
    };

    open(vec![Mode::Regex], &workspace, cx);
    type_text("fo.", cx);
    click("quick-controls-open-in-buffer", cx);
    let after_click = views(cx);
    assert_eq!(after_click.len(), 1);
    assert!(
        cx.read(|cx| registry::current(cx, workspace.entity_id()))
            .is_none()
    );
    let by_click = summary(&after_click[0], cx);

    open(vec![Mode::Regex], &workspace, cx);
    type_text("fo.", cx);
    cx.simulate_keystrokes("ctrl-c ctrl-b");
    cx.run_until_parked();
    let after_key = views(cx);
    assert_eq!(after_key.len(), 2);
    assert!(
        cx.read(|cx| registry::current(cx, workspace.entity_id()))
            .is_none()
    );
    let new = after_key
        .iter()
        .find(|view| !after_click.contains(view))
        .expect("a new item");
    assert_eq!(by_click, summary(new, cx));
    assert!(by_click.2 > 0);
}
