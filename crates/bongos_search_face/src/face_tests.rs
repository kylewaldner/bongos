//! Tests of the interactive face: the four starters open the search bar with the request's
//! options, seed it from a one-line selection, keep it over an open bar, and step it from its
//! query editor. With the `emacs` style nothing opens a bar.

use std::ops::Range;

use bongos_isearch::actions::{Backward, BackwardRegexp, Forward, ForwardRegexp};
use bongos_query_replace::actions::{QueryReplace, QueryReplaceRegexp};
use editor::Editor;
use gpui::{
    Action, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext, WindowHandle,
};
use language::{Buffer, Capability, Point};
use multi_buffer::{MultiBuffer, MultiBufferOffset, MultiBufferRow, PathKey};
use project::Project;
use search::{BufferSearchBar, SearchOptions};
use settings::{SearchStyle, SettingsStore};
use workspace::{AppState, MultiWorkspace, Workspace};

const TEXT: &str = "foo bar foo bar foo";

struct Harness {
    workspace: Entity<Workspace>,
    editor: Entity<Editor>,
    bar: Entity<BufferSearchBar>,
    cx: VisualTestContext,
}

async fn harness(
    style: Option<SearchStyle>,
    cx: &mut TestAppContext,
    make: impl FnOnce(&Entity<Project>, &mut gpui::Window, &mut gpui::App) -> Entity<Editor>,
) -> Harness {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_isearch::init(cx);
        bongos_query_replace::init(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> = {
        let project = project.clone();
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx))
    };
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    if let Some(style) = style {
        cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.editor.search.get_or_insert_default().style = Some(style);
                });
            });
        });
    }
    let (editor, bar) = workspace.update_in(&mut cx, |workspace, window, cx| {
        let bar = cx.new(|cx| BufferSearchBar::new(None, window, cx));
        workspace.active_pane().update(cx, |pane, cx| {
            pane.toolbar()
                .update(cx, |toolbar, cx| toolbar.add_item(bar.clone(), window, cx));
        });
        let editor = make(&project, window, cx);
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        (editor, bar)
    });
    cx.run_until_parked();
    Harness {
        workspace,
        editor,
        bar,
        cx,
    }
}

async fn text_harness(text: &'static str, cx: &mut TestAppContext) -> Harness {
    harness(
        Some(SearchStyle::Interactive),
        cx,
        move |project, window, cx| {
            let buffer = project.update(cx, |project, cx| {
                project.create_local_buffer(text, None, false, cx)
            });
            cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx))
        },
    )
    .await
}

impl Harness {
    fn press(&mut self, action: impl Action) {
        self.cx.dispatch_action(action);
        self.cx.run_until_parked();
    }

    fn select(&mut self, ranges: Vec<Range<usize>>) {
        self.editor.update_in(&mut self.cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.select_ranges(
                    ranges
                        .into_iter()
                        .map(|range| MultiBufferOffset(range.start)..MultiBufferOffset(range.end)),
                )
            });
            window.focus(&editor.focus_handle(cx), cx);
        });
        self.cx.run_until_parked();
    }

    /// Puts the cursor at `offset` and focus back in the editor.
    fn cursor_to(&mut self, offset: usize) {
        self.select(vec![offset..offset]);
    }

    fn set_style(&mut self, style: SearchStyle) {
        self.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.editor.search.get_or_insert_default().style = Some(style);
                });
            });
        });
        self.cx.run_until_parked();
    }

    fn type_query(&mut self, query: &'static str) {
        self.bar.update_in(&mut self.cx, |bar, window, cx| {
            drop(bar.search(query, None, true, window, cx))
        });
        self.cx.run_until_parked();
    }

    fn session_open(&mut self) -> bool {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .active_modal::<bongos_minibuffer::SessionView>(cx)
                .is_some()
        })
    }

    fn carried(&mut self) -> Option<String> {
        self.cx
            .update(|_, cx| bongos_isearch::seams::take_carried_query(cx))
    }

    fn dismiss(&mut self) {
        self.bar.update_in(&mut self.cx, |bar, window, cx| {
            bar.dismiss(&search::buffer_search::Dismiss, window, cx)
        });
        self.cx.run_until_parked();
    }

    fn selections(&mut self) -> Vec<Range<usize>> {
        self.editor.update(&mut self.cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            editor
                .selections
                .all::<MultiBufferOffset>(&display)
                .iter()
                .map(|selection| selection.start.0..selection.end.0)
                .collect()
        })
    }

    fn open(&mut self) -> bool {
        self.bar.read_with(&self.cx, |bar, _| !bar.is_dismissed())
    }

    fn query(&mut self) -> String {
        self.bar.read_with(&self.cx, |bar, cx| bar.query(cx))
    }

    fn has(&mut self, option: SearchOptions) -> bool {
        self.bar
            .update(&mut self.cx, |bar, _| bar.has_search_option(option))
    }

    fn replace_row(&mut self) -> bool {
        self.bar
            .read_with(&self.cx, |bar, _| bar.replacement_enabled())
    }

    fn within_selection(&mut self) -> bool {
        self.bar
            .read_with(&self.cx, |bar, _| bar.search_within_selection_enabled())
    }

    fn bar_count(&mut self) -> usize {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            let toolbar = workspace.active_pane().read(cx).toolbar().clone();
            toolbar
                .read(cx)
                .item_of_type::<BufferSearchBar>()
                .into_iter()
                .count()
        })
    }
}

#[gpui::test]
async fn forward_and_backward_open_the_bar_with_plain_options(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.press(Forward);
    assert!(h.open());
    assert!(!h.has(SearchOptions::REGEX));
    assert!(!h.has(SearchOptions::CASE_SENSITIVE));
    assert!(!h.has(SearchOptions::CASE_INSENSITIVE));
    assert_eq!(h.query(), "");

    // Over the open bar the cursor decides which match comes first.
    h.dismiss();
    h.select(vec![8..11]);
    h.press(Forward);
    assert_eq!(h.query(), "foo");
    h.cursor_to(12);
    h.press(Forward);
    assert_eq!(h.selections(), vec![16..19]);
    h.cursor_to(12);
    h.press(Backward);
    assert_eq!(h.selections(), vec![8..11]);
    assert!(!h.has(SearchOptions::REGEX));
}

#[gpui::test]
async fn regexp_commands_open_the_bar_with_regex_on(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![8..11]);
    h.press(ForwardRegexp);
    assert!(h.open());
    assert!(h.has(SearchOptions::REGEX));
    assert!(!h.has(SearchOptions::CASE_SENSITIVE));
    assert_eq!(h.query(), "foo");
    h.cursor_to(12);
    h.press(ForwardRegexp);
    assert_eq!(h.selections(), vec![16..19]);
    h.cursor_to(12);
    h.press(BackwardRegexp);
    assert_eq!(h.selections(), vec![8..11]);
    assert!(h.has(SearchOptions::REGEX));
}

#[gpui::test]
async fn a_one_line_selection_seeds_the_query(cx: &mut TestAppContext) {
    let mut h = text_harness("alpha beta\ngamma\n", cx).await;
    h.press(Forward);
    assert!(h.open());
    assert_eq!(h.query(), "");

    // A selection spanning lines seeds nothing.
    h.dismiss();
    h.select(vec![6..16]);
    h.press(Forward);
    assert_eq!(h.query(), "");

    h.dismiss();
    h.select(vec![6..10]);
    h.press(Forward);
    assert_eq!(h.query(), "beta");
    assert_eq!(h.selections(), vec![6..10]);
}

#[gpui::test]
async fn several_cursors_collapse_to_one(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![0..0, 4..4, 8..8]);
    assert_eq!(h.selections().len(), 3);
    h.press(Forward);
    assert!(h.open());
    assert_eq!(h.selections().len(), 1);
}

#[gpui::test]
async fn a_multibuffer_search_lands_in_the_second_excerpt(cx: &mut TestAppContext) {
    let mut h = harness(Some(SearchStyle::Interactive), cx, |project, window, cx| {
        let first = cx.new(|cx| Buffer::local("one\ntwo\n", cx));
        let second = cx.new(|cx| Buffer::local("find beta\n", cx));
        let multibuffer = cx.new(|cx| {
            let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
            multibuffer.set_excerpts_for_path(
                PathKey::sorted(0),
                first,
                [Point::new(0, 0)..Point::new(1, 3)],
                0,
                cx,
            );
            multibuffer.set_excerpts_for_path(
                PathKey::sorted(1),
                second,
                [Point::new(0, 0)..Point::new(0, 9)],
                0,
                cx,
            );
            multibuffer
        });
        cx.new(|cx| Editor::for_multibuffer(multibuffer, Some(project.clone()), window, cx))
    })
    .await;
    let content = h.editor.update(&mut h.cx, |editor, cx| editor.text(cx));
    let first_e = content.find('e').unwrap();
    let beta_e = content.find("beta").unwrap() + 1;
    h.select(vec![first_e..first_e + 1]);
    h.press(Forward);
    assert_eq!(h.query(), "e");
    h.cursor_to(first_e + 1);
    h.press(Forward);
    assert_eq!(h.selections(), vec![beta_e..beta_e + 1]);
}

#[gpui::test]
async fn a_regexp_command_over_an_open_bar_keeps_the_query(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![8..11]);
    h.press(Forward);
    assert!(!h.has(SearchOptions::REGEX));
    assert_eq!(h.query(), "foo");

    // Another selection must not re-seed the open bar.
    h.cursor_to(4);
    h.select(vec![4..7]);
    h.press(ForwardRegexp);
    assert!(h.open());
    assert!(h.has(SearchOptions::REGEX));
    assert_eq!(h.query(), "foo");
    assert_eq!(h.bar_count(), 1);

    h.cursor_to(4);
    h.press(Forward);
    assert!(!h.has(SearchOptions::REGEX));
    assert_eq!(h.query(), "foo");
    assert_eq!(h.bar_count(), 1);
}

#[gpui::test]
async fn a_search_key_in_the_query_editor_steps_the_bar(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![0..3]);
    h.press(Forward);
    assert_eq!(h.selections(), vec![0..3]);
    let focused = h
        .bar
        .update_in(&mut h.cx, |bar, _, _| bar.query_editor_focused());
    assert!(focused, "the bar's query editor has focus");

    h.press(Forward);
    assert_eq!(h.selections(), vec![8..11]);
    h.press(Forward);
    assert_eq!(h.selections(), vec![16..19]);
    h.press(Backward);
    assert_eq!(h.selections(), vec![8..11]);
    assert_eq!(h.query(), "foo");

    h.press(ForwardRegexp);
    assert!(h.has(SearchOptions::REGEX));
    assert_eq!(h.selections(), vec![16..19]);
    assert_eq!(h.bar_count(), 1);
}

#[gpui::test]
async fn a_match_inside_a_fold_opens_the_fold(cx: &mut TestAppContext) {
    let mut h = text_harness("foo\nfn a() {\n    foo\n}\nfoo\n", cx).await;
    h.select(vec![0..3]);
    h.press(Forward);
    assert_eq!(h.query(), "foo");
    h.editor.update_in(&mut h.cx, |editor, window, cx| {
        editor.fold_ranges(
            vec![MultiBufferOffset(12)..MultiBufferOffset(22)],
            false,
            window,
            cx,
        );
    });
    let folded = |h: &mut Harness| {
        h.editor.update(&mut h.cx, |editor, cx| {
            editor
                .display_snapshot(cx)
                .is_line_folded(MultiBufferRow(2))
        })
    };
    assert!(folded(&mut h), "the fold is in place");
    h.cursor_to(4);
    h.press(Forward);
    assert_eq!(h.selections(), vec![17..20]);
    assert!(!folded(&mut h), "the match opened the fold");
}

#[gpui::test]
async fn the_emacs_style_opens_no_bar(cx: &mut TestAppContext) {
    let mut h = harness(Some(SearchStyle::Emacs), cx, |project, window, cx| {
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer(TEXT, None, false, cx)
        });
        cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx))
    })
    .await;
    h.select(vec![8..11]);
    h.press(Forward);
    assert!(!h.open());
    h.press(ForwardRegexp);
    assert!(!h.open());
    assert_eq!(h.query(), "");
}

#[gpui::test]
async fn query_replace_with_a_query_to_start_from_types_into_the_replacement(
    cx: &mut TestAppContext,
) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![4..7]);
    h.press(QueryReplace);
    assert_eq!(h.query(), "bar");
    h.cx.simulate_input("zz");
    h.cx.run_until_parked();
    assert_eq!(h.query(), "bar");
    let replacement = h.bar.update(&mut h.cx, |bar, cx| bar.replacement(cx));
    assert_eq!(replacement, "zz");
}

#[gpui::test]
async fn query_replace_with_a_one_line_region_fills_the_query(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![4..7]);
    h.press(QueryReplace);
    assert!(h.open());
    assert!(h.replace_row());
    assert_eq!(h.query(), "bar");
    assert!(!h.has(SearchOptions::REGEX));
}

#[gpui::test]
async fn query_replace_without_a_region_takes_the_word_at_point(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.cursor_to(5);
    h.press(QueryReplace);
    assert!(h.open());
    assert!(h.replace_row());
    assert_eq!(h.query(), "bar");
}

#[gpui::test]
async fn query_replace_regexp_turns_regex_on(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![8..11]);
    h.press(QueryReplaceRegexp);
    assert!(h.open());
    assert!(h.replace_row());
    assert!(h.has(SearchOptions::REGEX));
    assert_eq!(h.query(), "foo");
}

#[gpui::test]
async fn query_replace_over_a_multi_line_region_searches_within_it(cx: &mut TestAppContext) {
    let mut h = text_harness("alpha beta\ngamma\n", cx).await;
    h.select(vec![6..16]);
    h.press(QueryReplace);
    assert!(h.open());
    assert!(h.replace_row());
    assert!(h.within_selection());
    assert_eq!(h.query(), "");
}

#[gpui::test]
async fn query_replace_over_an_open_bar_keeps_the_query(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.select(vec![8..11]);
    h.press(Forward);
    assert_eq!(h.query(), "foo");
    assert!(!h.replace_row());

    h.press(QueryReplace);
    assert!(h.open());
    assert!(h.replace_row());
    assert_eq!(h.query(), "foo");
    assert_eq!(h.bar_count(), 1);

    h.press(QueryReplaceRegexp);
    assert!(h.has(SearchOptions::REGEX));
    assert_eq!(h.query(), "foo");
    assert_eq!(h.bar_count(), 1);
}

impl Harness {
    fn text(&mut self) -> String {
        self.editor
            .update(&mut self.cx, |editor, cx| editor.text(cx))
    }

    fn undo(&mut self) {
        self.editor.update_in(&mut self.cx, |editor, window, cx| {
            editor.undo(&editor::actions::Undo, window, cx)
        });
        self.cx.run_until_parked();
    }

    fn group_open(&mut self) -> bool {
        self.editor
            .read_with(&self.cx, |editor, _| editor.search_replace_group_open())
    }

    /// Opens the replace row on the `foo` at the start with `x` as the replacement.
    fn replace_foo_with_x(&mut self) {
        self.select(vec![0..3]);
        self.press(QueryReplace);
        assert!(self.replace_row());
        assert_eq!(self.query(), "foo");
        self.bar
            .update(&mut self.cx, |bar, cx| bar.set_replacement(Some("x"), cx));
        assert!(self.group_open());
    }

    fn replace_next(&mut self) {
        self.press(search::ReplaceNext);
    }

    /// An edit made outside the search: `!` appended as its own transaction.
    fn outside_edit(&mut self) {
        self.editor.update_in(&mut self.cx, |editor, window, cx| {
            editor.finalize_last_transaction(cx);
            let end = editor.buffer().read(cx).len(cx);
            editor.transact(window, cx, |editor, _, cx| {
                editor.edit([(end..end, "!")], cx)
            });
            editor.finalize_last_transaction(cx);
        });
        self.cx.run_until_parked();
    }
}

#[gpui::test]
async fn replace_all_from_the_row_is_one_undo_step(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.replace_foo_with_x();
    h.bar.update_in(&mut h.cx, |bar, window, cx| {
        bar.replace_all(&search::ReplaceAll, window, cx)
    });
    h.cx.run_until_parked();
    assert_eq!(h.text(), "x bar x bar x");
    h.dismiss();
    assert!(!h.group_open());
    h.undo();
    assert_eq!(h.text(), TEXT);
}

#[gpui::test]
async fn three_replace_next_are_one_undo_step(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.replace_foo_with_x();
    for _ in 0..3 {
        h.replace_next();
    }
    assert_eq!(h.text(), "x bar x bar x");
    h.dismiss();
    h.undo();
    assert_eq!(h.text(), TEXT, "one undo restores all three");
}

#[gpui::test]
async fn the_bars_own_replace_toggle_groups_three_replacements(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.press(Forward);
    h.type_query("foo");
    h.press(search::ToggleReplace);
    assert!(h.replace_row());
    h.bar
        .update(&mut h.cx, |bar, cx| bar.set_replacement(Some("x"), cx));
    for _ in 0..3 {
        h.replace_next();
    }
    assert_eq!(h.text(), "x bar x bar x");
    h.dismiss();
    assert!(!h.group_open());
    h.undo();
    assert_eq!(h.text(), TEXT, "one undo restores all three");
}

#[gpui::test]
async fn a_new_query_typed_into_the_open_row_groups_three_replacements(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.replace_foo_with_x();
    h.replace_next();
    h.type_query("o");
    assert!(!h.group_open());
    h.bar
        .update(&mut h.cx, |bar, cx| bar.set_replacement(Some("y"), cx));
    for _ in 0..3 {
        h.replace_next();
    }
    let text = h.text();
    assert_eq!(text.matches('y').count(), 3, "{text}");
    h.dismiss();
    h.undo();
    assert_eq!(h.text(), "x bar foo bar foo", "one undo restores all three");
    h.undo();
    assert_eq!(h.text(), TEXT);
}

#[gpui::test]
async fn the_group_closes_on_dismiss_row_close_and_query_change(cx: &mut TestAppContext) {
    let closes: [fn(&mut Harness); 3] = [
        |h| h.dismiss(),
        |h| h.press(search::ToggleReplace),
        |h| {
            h.bar.update_in(&mut h.cx, |bar, window, cx| {
                drop(bar.search("bar", None, true, window, cx))
            });
            h.cx.run_until_parked();
        },
    ];
    let mut h = text_harness(TEXT, cx).await;
    for (case, close) in closes.into_iter().enumerate() {
        if h.open() {
            h.dismiss();
        }
        h.replace_foo_with_x();
        h.replace_next();
        h.replace_next();
        assert_eq!(h.text(), "x bar x bar foo", "case {case}");
        close(&mut h);
        assert!(!h.group_open(), "case {case}: the group closed");
        h.undo();
        assert_eq!(h.text(), TEXT, "case {case}: one undo restores both");
    }
}

#[gpui::test]
async fn a_replacement_undone_inside_the_group_stays_undone(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.replace_foo_with_x();
    h.replace_next();
    h.replace_next();
    assert_eq!(h.text(), "x bar x bar foo");
    h.undo();
    assert_eq!(h.text(), "x bar foo bar foo", "the undo reverts the second");
    h.dismiss();
    assert!(!h.group_open());
    h.undo();
    assert_eq!(h.text(), TEXT, "the next undo reverts the first only");
}

#[gpui::test]
async fn a_read_only_buffer_records_no_replacement(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.outside_edit();
    // The row does not open over a read-only editor, so it turns read-only with the row open.
    h.replace_foo_with_x();
    h.editor
        .update(&mut h.cx, |editor, _| editor.set_read_only(true));
    h.replace_next();
    assert_eq!(h.text(), "foo bar foo bar foo!");
    h.dismiss();
    assert!(!h.group_open());
    h.editor
        .update(&mut h.cx, |editor, _| editor.set_read_only(false));
    h.undo();
    assert_eq!(h.text(), TEXT, "the undo history is the outside edit alone");
}

#[gpui::test]
async fn another_bar_or_a_released_bar_closes_the_group(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.replace_foo_with_x();
    h.replace_next();
    h.replace_next();
    let stray = h.cx.update(|window, cx| {
        let stray = cx.new(|cx| BufferSearchBar::new(None, window, cx));
        stray.update(cx, |bar, cx| bar.set_replacement(Some("y"), cx));
        crate::open_group(&h.editor, &stray, cx);
        stray
    });
    h.cx.run_until_parked();
    assert!(h.group_open(), "a group is open for the other bar");
    h.undo();
    assert_eq!(h.text(), TEXT, "the first bar's group closed as one step");

    let weak = stray.downgrade();
    drop(stray);
    // Released entities are dropped when the next update flushes its effects.
    h.cx.update(|_, _| {});
    h.cx.run_until_parked();
    assert!(weak.upgrade().is_none(), "the stray bar was released");
    assert!(!h.group_open(), "releasing the bar closed its group");

    // The first bar opens a fresh group of its own.
    h.replace_foo_with_x();
    h.replace_next();
    h.replace_next();
    h.dismiss();
    h.undo();
    assert_eq!(h.text(), TEXT);
}

#[gpui::test]
async fn two_editors_in_two_panes_keep_their_own_groups(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.replace_foo_with_x();
    h.replace_next();
    assert_eq!(h.text(), "x bar foo bar foo");

    let (editor, bar) = h.workspace.update_in(&mut h.cx, |workspace, window, cx| {
        let project = workspace.project().clone();
        let pane = workspace.split_pane(
            workspace.active_pane().clone(),
            workspace::SplitDirection::Right,
            window,
            cx,
        );
        let bar = cx.new(|cx| BufferSearchBar::new(None, window, cx));
        pane.update(cx, |pane, cx| {
            pane.toolbar()
                .update(cx, |toolbar, cx| toolbar.add_item(bar.clone(), window, cx));
        });
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer(TEXT, None, false, cx)
        });
        let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
        workspace.add_item(pane, Box::new(editor.clone()), None, true, true, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        (editor, bar)
    });
    h.cx.run_until_parked();
    let first = std::mem::replace(&mut h.editor, editor);
    let first_bar = std::mem::replace(&mut h.bar, bar);
    h.replace_foo_with_x();
    h.replace_next();
    h.replace_next();
    assert_eq!(h.text(), "x bar x bar foo");
    h.dismiss();
    assert!(!h.group_open());
    let first_open = first.read_with(&h.cx, |editor, _| editor.search_replace_group_open());
    assert!(first_open, "the first editor's group is still open");
    h.undo();
    assert_eq!(h.text(), TEXT);

    h.editor = first;
    h.bar = first_bar;
    assert_eq!(h.text(), "x bar foo bar foo");
    h.dismiss();
    assert!(!h.group_open());
    h.undo();
    assert_eq!(h.text(), TEXT);
}

#[gpui::test]
async fn an_outside_edit_between_replacements_stays_its_own_undo_step(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.replace_foo_with_x();
    h.replace_next();
    h.outside_edit();
    h.replace_next();
    assert_eq!(h.text(), "x bar x bar foo!");
    h.dismiss();
    h.undo();
    assert_eq!(
        h.text(),
        "x bar x bar foo",
        "the first undo reverts the outside edit"
    );
    h.undo();
    assert_eq!(
        h.text(),
        "foo bar foo bar foo",
        "the second reverts both replacements"
    );
}

#[gpui::test]
async fn a_style_switch_dismisses_the_bar_and_the_next_search_starts_with_its_query(
    cx: &mut TestAppContext,
) {
    let mut h = text_harness(TEXT, cx).await;
    h.press(Forward);
    h.type_query("foo");
    assert!(h.open());
    h.set_style(SearchStyle::Emacs);
    assert!(!h.open());
    h.cursor_to(5);
    h.press(Forward);
    assert!(h.session_open());
    assert_eq!(h.selections(), vec![11..11]);
}

#[gpui::test]
async fn a_style_switch_ends_an_isearch_at_the_match_and_the_bar_starts_with_its_string(
    cx: &mut TestAppContext,
) {
    let mut h = harness(Some(SearchStyle::Emacs), cx, |project, window, cx| {
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer(TEXT, None, false, cx)
        });
        cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx))
    })
    .await;
    h.press(Forward);
    assert!(h.session_open());
    for character in "bar".chars() {
        h.cx.simulate_input(&character.to_string());
        h.cx.run_until_parked();
    }
    h.set_style(SearchStyle::Interactive);
    assert!(!h.session_open());
    assert_eq!(h.selections(), vec![7..7]);
    h.press(Forward);
    assert!(h.open());
    assert_eq!(h.query(), "bar");
}

#[gpui::test]
async fn a_selection_seed_beats_the_carried_query(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.press(Forward);
    h.type_query("foo");
    h.set_style(SearchStyle::Emacs);
    h.select(vec![4..7]);
    h.press(Forward);
    assert!(h.session_open());
    // The seed "bar" searched past the selection, not the carried "foo".
    assert_eq!(h.selections(), vec![15..15]);
    // The carried query was spent by that start.
    assert_eq!(h.carried(), None);
}

#[gpui::test]
async fn the_carried_query_is_used_once(cx: &mut TestAppContext) {
    let mut h = text_harness(TEXT, cx).await;
    h.press(Forward);
    h.type_query("foo");
    h.set_style(SearchStyle::Emacs);
    h.cursor_to(5);
    h.press(Forward);
    assert_eq!(h.selections(), vec![11..11]);
    assert_eq!(h.carried(), None);
}
