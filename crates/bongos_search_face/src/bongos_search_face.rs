//! The interactive face of the Emacs search commands: with `search.style` set to `interactive`,
//! `C-s`, `C-r`, `C-M-s` and `C-M-r` open the buffer search bar instead of the bare search.

use std::collections::HashMap;
use std::rc::Rc;

use bongos_isearch::actions::{Backward, BackwardRegexp, Forward, ForwardRegexp};
use bongos_isearch::seams::{
    Face, SearchRequest, carry_query, face, set_interactive_face, take_carried_query,
};
use bongos_isearch_model::{CaseMode, Direction as RequestDirection};
use bongos_query_replace::actions::{QueryReplace, QueryReplaceRegexp};
use bongos_query_replace::edits::merge_group;
use editor::{Editor, EditorSettings, SelectionEffects};
use gpui::{Action, App, Entity, EntityId, Global, Subscription, WeakEntity, Window};
use multi_buffer::ToOffset as _;
use search::SearchOptions;
use search::buffer_search::{BarState, BeforeReplace, BufferSearchBar, Dismiss};
use settings::{Settings as _, SettingsStore};
use workspace::{
    MultiWorkspace, Workspace,
    searchable::{Direction, FilteredSearchRange},
};

#[cfg(test)]
mod face_tests;

/// Installs the face and the starters that step an open bar.
pub fn init(cx: &mut App) {
    set_interactive_face(Rc::new(open), cx);
    observe_style_switch(cx);
    // A replacement from the bar's row opens the group when none is open, whichever way the row
    // was opened or the query typed; only the interactive face groups.
    cx.set_global(BeforeReplace(Rc::new(|bar, query, editor, cx| {
        if face(cx) == Face::Interactive {
            open_group_for(editor, bar, query, cx);
        }
    })));
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        register(workspace, |_: &Forward| (false, Direction::Next));
        register(workspace, |_: &Backward| (false, Direction::Prev));
        register(workspace, |_: &ForwardRegexp| (true, Direction::Next));
        register(workspace, |_: &BackwardRegexp| (true, Direction::Prev));
        register_replace::<QueryReplace>(workspace, false);
        register_replace::<QueryReplaceRegexp>(workspace, true);
    })
    .detach();
}

/// A change of `search.style` dismisses every open bar and carries the query of one of them to
/// the next search.
fn observe_style_switch(cx: &mut App) {
    let mut style = EditorSettings::get_global(cx).search.style;
    cx.observe_global::<SettingsStore>(move |cx| {
        let now = EditorSettings::get_global(cx).search.style;
        if std::mem::replace(&mut style, now) == now {
            return;
        }
        for window in cx.windows() {
            let Some(handle) = window.downcast::<MultiWorkspace>() else {
                continue;
            };
            handle
                .update(cx, |multi, window, cx| {
                    let workspaces: Vec<_> = multi.workspaces().cloned().collect();
                    for workspace in workspaces {
                        let panes = workspace.read(cx).panes().to_vec();
                        for pane in panes {
                            let bar = pane
                                .read(cx)
                                .toolbar()
                                .read(cx)
                                .item_of_type::<BufferSearchBar>();
                            let Some(bar) = bar.filter(|bar| !bar.read(cx).is_dismissed()) else {
                                continue;
                            };
                            carry_query(bar.read(cx).query(cx), cx);
                            bar.update(cx, |bar, cx| bar.dismiss(&Dismiss, window, cx));
                        }
                    }
                })
                .ok();
        }
    })
    .detach();
}

fn direction(direction: RequestDirection) -> Direction {
    match direction {
        RequestDirection::Forward => Direction::Next,
        RequestDirection::Backward => Direction::Prev,
    }
}

/// The bar of the pane that holds `editor`.
fn bar_of(editor: &Entity<Editor>, cx: &App) -> Option<Entity<BufferSearchBar>> {
    let workspace = editor.read(cx).workspace()?;
    let pane = workspace.read(cx).pane_for(editor)?;
    pane.read(cx)
        .toolbar()
        .read(cx)
        .item_of_type::<BufferSearchBar>()
}

/// An open group of replacements, one per editor: every replacement made from the replace row
/// while it is open becomes one undo step when the group closes.
struct Group {
    editor: WeakEntity<Editor>,
    /// The bar whose replace row the group belongs to.
    bar: WeakEntity<BufferSearchBar>,
    /// The query the group replaces; another query closes the group.
    query: String,
    _subscriptions: [Subscription; 3],
}

#[derive(Default)]
struct Groups(HashMap<EntityId, Group>);

impl Global for Groups {}

/// Opens a group on `editor` for the replace row of `bar` (keeping one already open for the same
/// bar; one left by another bar is closed first), closed when the bar is dismissed or released,
/// the replace row closes, the query changes or the editor is released.
///
/// Dropping a group's subscriptions from inside one of its own callbacks is fine: gpui takes the
/// callbacks being run out of its subscriber set first, so the drop only marks them as gone.
fn open_group(editor: &Entity<Editor>, bar: &Entity<BufferSearchBar>, cx: &mut App) {
    if !bar.read(cx).replacement_enabled() {
        return;
    }
    let query = bar.read(cx).query(cx);
    open_group_for(editor, bar, query, cx);
}

/// Opens the group for a bar whose replace row is open and whose query is `query`; the bar may be
/// mid-update, so it is not read.
fn open_group_for(
    editor: &Entity<Editor>,
    bar: &Entity<BufferSearchBar>,
    query: String,
    cx: &mut App,
) {
    let editor_id = editor.entity_id();
    let same_bar = cx
        .try_global::<Groups>()
        .and_then(|groups| groups.0.get(&editor_id))
        .map(|group| group.bar.upgrade().as_ref() == Some(bar));
    match same_bar {
        Some(true) => return,
        Some(false) => close_group(editor_id, cx),
        None => {}
    }
    editor.update(cx, |editor, _| editor.open_search_replace_group());
    let on_bar = cx.observe(bar, move |bar, cx| {
        let Some(group) = cx
            .try_global::<Groups>()
            .and_then(|groups| groups.0.get(&editor_id))
        else {
            return;
        };
        let bar = bar.read(cx);
        if bar.is_dismissed() || !bar.replacement_enabled() || bar.query(cx) != group.query {
            close_group(editor_id, cx);
        }
    });
    let on_bar_release = cx.observe_release(bar, move |_, cx| close_group(editor_id, cx));
    let on_release = cx.observe_release(editor, move |editor, cx| {
        cx.default_global::<Groups>().0.remove(&editor_id);
        let ids = editor.take_search_replace_group();
        merge_group(editor.buffer(), &ids, cx);
    });
    cx.default_global::<Groups>().0.insert(
        editor_id,
        Group {
            editor: editor.downgrade(),
            bar: bar.downgrade(),
            query,
            _subscriptions: [on_bar, on_bar_release, on_release],
        },
    );
}

/// Closes the group of the editor `editor_id`: its replacements become one undo step. A group
/// whose editor is being released is left for the editor's release callback, which merges it.
fn close_group(editor_id: EntityId, cx: &mut App) {
    let Some(editor) = cx
        .try_global::<Groups>()
        .and_then(|groups| groups.0.get(&editor_id))
        .and_then(|group| group.editor.upgrade())
    else {
        return;
    };
    cx.default_global::<Groups>().0.remove(&editor_id);
    let (buffer, ids) = editor.update(cx, |editor, _| {
        (editor.buffer().clone(), editor.take_search_replace_group())
    });
    merge_group(&buffer, &ids, cx);
}

/// Opens the bar for `request`: one cursor, the query seeded from a one-line selection (kept
/// when the bar is already open), the options and the direction of the request.
fn open(editor: &Entity<Editor>, request: SearchRequest, window: &mut Window, cx: &mut App) {
    let Some(bar) = bar_of(editor, cx) else {
        return;
    };
    let replace = request.replace.clone();
    let seed = editor.update(cx, |editor, cx| {
        let newest = editor.selections.newest_anchor().clone();
        editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            selections.select_anchors(vec![newest]);
        });
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let start = editor.selections.newest_anchor().start.to_offset(&snapshot);
        let end = editor.selections.newest_anchor().end.to_offset(&snapshot);
        let one_line = !snapshot
            .text_for_range(start..end)
            .any(|chunk| chunk.contains('\n'));
        if start != end && one_line {
            snapshot.text_for_range(start..end).collect::<String>()
        } else {
            String::new()
        }
    });
    // A region spanning lines bounds the replace; the bar searches within it and seeds nothing.
    let within_region = replace
        .as_ref()
        .is_some_and(|replace| replace.scope.is_some());
    let seed = match &replace {
        Some(_) if within_region => String::new(),
        Some(replace) => replace.from.clone().unwrap_or_default(),
        None => seed,
    };
    // The carried query is spent by every start; it seeds only one without another seed.
    let carried = take_carried_query(cx);
    let seed = if seed.is_empty() {
        carried.unwrap_or(seed)
    } else {
        seed
    };
    bar.update(cx, |bar, cx| {
        if within_region {
            drop(bar.set_search_within_selection(Some(FilteredSearchRange::Default), window, cx));
        }
        let state = BarState {
            query: bar.is_dismissed().then_some(seed),
            regex: request.regexp,
            case: request.case,
            replace: request.replace.is_some(),
            direction: direction(request.direction),
        };
        bar.apply(state, window, cx);
    });
    if replace.is_some() {
        open_group(editor, &bar, cx);
    }
}

fn register<A: Action>(
    workspace: &mut Workspace,
    meaning: impl Fn(&A) -> (bool, Direction) + 'static,
) {
    workspace.register_action(move |workspace, action: &A, window, cx| {
        let (regexp, direction) = meaning(action);
        step(workspace, regexp, direction, window, cx);
    });
}

/// Steps the open bar when focus is in its query editor; otherwise lets the key go on.
fn step(
    workspace: &mut Workspace,
    regexp: bool,
    direction: Direction,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) {
    if face(cx) != Face::Interactive {
        cx.propagate();
        return;
    }
    let bar = workspace
        .active_pane()
        .read(cx)
        .toolbar()
        .read(cx)
        .item_of_type::<BufferSearchBar>()
        .filter(|bar| {
            let bar = bar.read(cx);
            !bar.is_dismissed() && bar.query_editor_focused()
        });
    let Some(bar) = bar else {
        cx.propagate();
        return;
    };
    bar.update(cx, |bar, cx| {
        if regexp {
            bar.enable_search_option(SearchOptions::REGEX, window, cx);
        }
        bar.select_match(direction, 1, window, cx);
    });
}

fn register_replace<A: Action>(workspace: &mut Workspace, regexp: bool) {
    workspace.register_action(move |workspace, _: &A, window, cx| {
        replace_in_bar(workspace, regexp, window, cx);
    });
}

/// Opens the replace row of the open bar when focus is in its query or replacement editor,
/// keeping the query; otherwise lets the key go on.
fn replace_in_bar(
    workspace: &mut Workspace,
    regexp: bool,
    window: &mut Window,
    cx: &mut gpui::Context<Workspace>,
) {
    let bar = (face(cx) == Face::Interactive)
        .then(|| {
            workspace
                .active_pane()
                .read(cx)
                .toolbar()
                .read(cx)
                .item_of_type::<BufferSearchBar>()
        })
        .flatten()
        .filter(|bar| {
            let bar = bar.read(cx);
            !bar.is_dismissed() && (bar.query_editor_focused() || bar.replacement_editor_focused())
        });
    let Some(bar) = bar else {
        cx.propagate();
        return;
    };
    bar.update(cx, |bar, cx| {
        let case = if bar.has_search_option(SearchOptions::CASE_SENSITIVE) {
            CaseMode::Sensitive
        } else if bar.has_search_option(SearchOptions::CASE_INSENSITIVE) {
            CaseMode::Insensitive
        } else {
            CaseMode::Smart
        };
        let state = BarState {
            query: None,
            regex: regexp || bar.has_search_option(SearchOptions::REGEX),
            case,
            replace: true,
            direction: Direction::Next,
        };
        bar.apply(state, window, cx);
    });
    let editor = workspace
        .active_item(cx)
        .and_then(|item| item.act_as::<Editor>(cx));
    if let Some(editor) = editor {
        open_group(&editor, &bar, cx);
    }
}
