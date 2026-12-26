//! The interactive face of the Emacs search commands: with `search.style` set to `interactive`,
//! `C-s`, `C-r`, `C-M-s` and `C-M-r` open the buffer search bar instead of the bare search.

use std::rc::Rc;

use bongos_isearch::actions::{Backward, BackwardRegexp, Forward, ForwardRegexp};
use bongos_isearch::seams::{Face, SearchRequest, face, set_interactive_face};
use bongos_isearch_model::{CaseMode, Direction as RequestDirection};
use bongos_query_replace::actions::{QueryReplace, QueryReplaceRegexp};
use editor::{Editor, SelectionEffects};
use gpui::{Action, App, Entity, Window};
use multi_buffer::ToOffset as _;
use search::SearchOptions;
use search::buffer_search::{BarState, BufferSearchBar};
use workspace::{
    Workspace,
    searchable::{Direction, FilteredSearchRange},
};

#[cfg(test)]
mod face_tests;

/// Installs the face and the starters that step an open bar.
pub fn init(cx: &mut App) {
    set_interactive_face(Rc::new(open), cx);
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

/// Opens the replace row of the open bar when focus is in its query editor, keeping the query;
/// otherwise lets the key go on.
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
            !bar.is_dismissed() && bar.query_editor_focused()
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
}
