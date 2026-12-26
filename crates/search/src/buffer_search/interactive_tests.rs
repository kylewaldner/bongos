//! The buffer search bar over the shared search backend: smart case, the buttons, the counter, the
//! cancel of a stale scan and deleted diff hunks.

use super::tests::{init_globals, init_test};
use super::*;
use editor::{
    SelectionEffects, items::search_cancels, test::editor_test_context::EditorTestContext,
};
use gpui::{TestAppContext, VisualTestContext};
use multi_buffer::ToOffset as _;
use workspace::searchable::SearchableItem as _;

const TEXT: &str = "foo Foo FOO foo\nxfoo foobar foo\n";

fn bar_over<'a>(
    text: &str,
    cx: &'a mut TestAppContext,
) -> (
    Entity<Editor>,
    Entity<BufferSearchBar>,
    &'a mut VisualTestContext,
) {
    let (editor, search_bar, cx) = init_test(cx);
    editor.update_in(cx, |editor, window, cx| {
        editor.set_text(text, window, cx);
        editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(0)])
        });
    });
    (editor, search_bar, cx)
}

async fn search(
    search_bar: &Entity<BufferSearchBar>,
    query: &str,
    options: SearchOptions,
    cx: &mut VisualTestContext,
) -> usize {
    let done = search_bar.update_in(cx, |search_bar, window, cx| {
        search_bar.search(query, Some(options), true, window, cx)
    });
    // The edit of the query editor starts a newer search that replaces this one.
    done.await.ok();
    cx.run_until_parked();
    search_bar.read_with(cx, |search_bar, _| {
        search_bar
            .searchable_items_with_matches
            .values()
            .map(|(matches, _)| matches.len())
            .sum()
    })
}

#[gpui::test]
async fn test_case_button_off_is_smart_case(cx: &mut TestAppContext) {
    let (_editor, search_bar, cx) = bar_over(TEXT, cx);
    let off = SearchOptions::NONE;

    assert_eq!(
        search(&search_bar, "foo", off, cx).await,
        7,
        "lowercase matches every case"
    );
    assert_eq!(
        search(&search_bar, "Foo", off, cx).await,
        1,
        "an uppercase letter makes it exact"
    );
    assert_eq!(search(&search_bar, "FOO", off, cx).await, 1);
    assert_eq!(
        search_bar.read_with(cx, |search_bar, _| search_bar.search_options),
        off,
        "typing an uppercase letter does not press the case button"
    );
}

#[gpui::test]
async fn test_case_button_on_is_case_sensitive(cx: &mut TestAppContext) {
    let (_editor, search_bar, cx) = bar_over(TEXT, cx);
    let on = SearchOptions::CASE_SENSITIVE;

    assert_eq!(
        search(&search_bar, "foo", on, cx).await,
        5,
        "lowercase no longer matches Foo and FOO"
    );
    assert_eq!(search(&search_bar, "Foo", on, cx).await, 1);
    assert_eq!(search(&search_bar, "fOo", on, cx).await, 0);
    assert_eq!(
        search_bar.read_with(cx, |search_bar, _| search_bar.search_options),
        on
    );
}

#[gpui::test]
async fn test_regex_and_whole_word_buttons(cx: &mut TestAppContext) {
    let (_editor, search_bar, cx) = bar_over(TEXT, cx);

    assert_eq!(
        search(&search_bar, "foo", SearchOptions::WHOLE_WORD, cx).await,
        5,
        "xfoo and foobar are not whole words"
    );
    assert_eq!(
        search(&search_bar, "fo+", SearchOptions::REGEX, cx).await,
        7
    );
    assert_eq!(
        search(
            &search_bar,
            "foo",
            SearchOptions::REGEX | SearchOptions::WHOLE_WORD,
            cx
        )
        .await,
        5
    );
    assert_eq!(
        search(&search_bar, "foo$", SearchOptions::REGEX, cx).await,
        2,
        "$ matches at the end of each line"
    );
    // `\W` is not an uppercase letter, so the pattern stays case insensitive.
    assert_eq!(
        search(&search_bar, "\\Wfoo", SearchOptions::REGEX, cx).await,
        5
    );
    assert_eq!(
        search(
            &search_bar,
            "\\Wfoo",
            SearchOptions::REGEX | SearchOptions::CASE_SENSITIVE,
            cx
        )
        .await,
        3
    );
    // A pattern that does not compile shows its error and finds nothing.
    assert_eq!(
        search(&search_bar, "fo(", SearchOptions::REGEX, cx).await,
        0
    );
    search_bar.read_with(cx, |search_bar, _| {
        assert!(search_bar.query_error.is_some());
    });
}

#[gpui::test]
async fn test_counter_counts_every_match_and_is_blank_without_one(cx: &mut TestAppContext) {
    let text = "ab\n".repeat(17);
    let (_editor, search_bar, cx) = bar_over(&text, cx);
    let counter = |cx: &mut VisualTestContext| {
        search_bar.read_with(cx, |search_bar, cx| search_bar.counter_text(cx))
    };

    assert_eq!(counter(cx), (String::new(), None), "blank before a search");
    assert_eq!(search(&search_bar, "ab", SearchOptions::NONE, cx).await, 17);
    assert_eq!(counter(cx), ("1/17".to_string(), None));

    search_bar.update_in(cx, |search_bar, window, cx| {
        search_bar.select_match(Direction::Next, 1, window, cx);
        search_bar.select_match(Direction::Next, 1, window, cx);
    });
    assert_eq!(counter(cx), ("3/17".to_string(), None));

    assert_eq!(search(&search_bar, "zz", SearchOptions::NONE, cx).await, 0);
    assert_eq!(
        counter(cx),
        (String::new(), Some(Color::Error)),
        "blank in the error color, never 0/0"
    );
}

#[gpui::test]
async fn test_a_second_keystroke_cancels_the_first_scan(cx: &mut TestAppContext) {
    let text = "ab\n".repeat(50);
    let (_editor, search_bar, cx) = bar_over(&text, cx);
    let query_editor = search_bar.read_with(cx, |search_bar, _| search_bar.query_editor.clone());
    search_cancels::take();

    query_editor.update_in(cx, |editor, window, cx| editor.set_text("a", window, cx));
    query_editor.update_in(cx, |editor, window, cx| editor.set_text("ab", window, cx));

    let scans = search_cancels::take();
    assert_eq!(scans.len(), 2, "one scan for each keystroke");
    assert!(
        scans[0].is_canceled(),
        "the second keystroke canceled the first scan"
    );
    assert!(!scans[1].is_canceled(), "the second scan is still wanted");

    cx.run_until_parked();
    let (counter, _) = search_bar.read_with(cx, |search_bar, cx| search_bar.counter_text(cx));
    assert_eq!(counter, "1/50", "only the scan of the whole query reported");
}

#[gpui::test]
async fn test_a_match_in_a_deleted_hunk_is_found(cx: &mut TestAppContext) {
    init_globals(cx);
    let mut editor_cx = EditorTestContext::new(cx).await;
    editor_cx.set_state("ˇone\nthree\nfour\n");
    editor_cx.set_head_text("one\ntwo\nthree\nfour\n");
    editor_cx.update_editor(|editor, window, cx| {
        editor.expand_all_diff_hunks(&Default::default(), window, cx);
    });
    editor_cx.run_until_parked();
    let editor = editor_cx.editor.clone();
    let search_bar = editor_cx.cx.update(|window, cx| {
        cx.new(|cx| {
            let mut search_bar = BufferSearchBar::new(None, window, cx);
            search_bar.set_active_pane_item(Some(&editor), window, cx);
            search_bar.show(window, cx);
            search_bar
        })
    });
    let cx = &mut editor_cx.cx;

    assert_eq!(
        search(&search_bar, "two", SearchOptions::NONE, cx).await,
        1,
        "the deleted line is found"
    );
    assert_eq!(
        search(&search_bar, "three", SearchOptions::NONE, cx).await,
        1,
        "a live line is found once"
    );
    // Live and deleted matches share one list in text order: `o` is in one, two and four.
    assert_eq!(search(&search_bar, "o", SearchOptions::NONE, cx).await, 3);
    editor.update_in(cx, |editor, window, cx| {
        let (matches, _) = editor.get_matches(window, cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let starts = matches
            .iter()
            .map(|found| found.start.to_offset(&snapshot).0)
            .collect::<Vec<_>>();
        assert!(starts.is_sorted(), "{starts:?}");
    });
}
