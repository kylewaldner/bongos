//! The clickable controls of the modal: the regex, case and whole word toggles, the include and
//! exclude patterns, and the button that opens the results in a buffer. The element is built again
//! on every render, so a change of the session shows at once. Every click dispatches the action
//! its key runs, so a click and its key reach one handler; the two operations that have no
//! action (turning a pattern off, moving it to the other kind) edit the state of the session the
//! way the modes do.

use std::rc::{Rc, Weak};

use bongos_navigation_model::quick::QuickQuery;
use gpui::{Action, AnyElement, App, ClickEvent, IntoElement as _, Window, div, rems};
use ui::{
    Button, ButtonSize, ButtonStyle, KeyBinding, ToggleButtonGroup, ToggleButtonGroupStyle,
    ToggleButtonSimple, prelude::*,
};

use crate::quick::actions::{
    QuickSetExclude, QuickSetInclude, QuickToBuffer, QuickToggleCaseSensitive, QuickToggleRegex,
    QuickToggleWholeWord,
};
use crate::quick::session::QuickSession;

/// A kind of file pattern.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Include,
    Exclude,
}

/// One row of the pattern section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PatternRow {
    /// A row with no pattern, whose group offers to add one.
    Off,
    /// A row of a pattern that is set.
    Set(Kind, String),
}

/// The rows of the pattern section for `query`: one `Off` row when no pattern is set, each set
/// pattern (include first), and an `Off` row after a single one.
pub(crate) fn pattern_rows(query: &QuickQuery) -> Vec<PatternRow> {
    let include =
        (!query.include.is_empty()).then(|| PatternRow::Set(Kind::Include, query.include.clone()));
    let exclude =
        (!query.exclude.is_empty()).then(|| PatternRow::Set(Kind::Exclude, query.exclude.clone()));
    match (include, exclude) {
        (None, None) => vec![PatternRow::Off],
        (Some(row), None) | (None, Some(row)) => vec![row, PatternRow::Off],
        (Some(include), Some(exclude)) => vec![include, exclude],
    }
}

fn pattern_of(query: &mut QuickQuery, kind: Kind) -> &mut String {
    match kind {
        Kind::Include => &mut query.include,
        Kind::Exclude => &mut query.exclude,
    }
}

fn other(kind: Kind) -> Kind {
    match kind {
        Kind::Include => Kind::Exclude,
        Kind::Exclude => Kind::Include,
    }
}

/// Builds the controls row of the modal for `session`.
pub fn controls(session: Weak<QuickSession>) -> Rc<dyn Fn(&mut Window, &mut App) -> AnyElement> {
    Rc::new(move |_window, cx| {
        let Some(query) = session.upgrade().map(|session| session.query()) else {
            return div().into_any_element();
        };
        render(&query, &session, cx)
    })
}

fn render(query: &QuickQuery, session: &Weak<QuickSession>, cx: &App) -> AnyElement {
    let toggles = h_flex()
        .gap_2()
        .child(toggle(
            "regex",
            "Regex",
            query.regex,
            QuickToggleRegex.boxed_clone(),
            cx,
        ))
        .child(toggle(
            "case",
            "Case",
            query.case_sensitive,
            QuickToggleCaseSensitive.boxed_clone(),
            cx,
        ))
        .child(toggle(
            "word",
            "Whole word",
            query.whole_word,
            QuickToggleWholeWord.boxed_clone(),
            cx,
        ));
    let rows = pattern_rows(query);
    let open = div()
        .debug_selector(|| "quick-controls-open-in-buffer".to_string())
        .child(
            Button::new("quick-controls-open-in-buffer-button", "Open in buffer")
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Compact)
                .key_binding(KeyBinding::for_action(&QuickToBuffer, cx))
                .on_click(dispatching(QuickToBuffer.boxed_clone())),
        );
    v_flex()
        .w_full()
        .px_3()
        .py_2()
        .gap_2()
        .child(toggles)
        .children(
            rows.into_iter()
                .enumerate()
                .map(|(ix, row)| pattern_row(ix, row, session)),
        )
        .child(h_flex().w_full().justify_end().child(open))
        .into_any_element()
}

fn dispatching(action: Box<dyn Action>) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx)
}

fn toggle(
    id: &'static str,
    label: &'static str,
    on: bool,
    action: Box<dyn Action>,
    cx: &App,
) -> impl IntoElement {
    div()
        .debug_selector(|| format!("quick-controls-{id}"))
        .child(
            Button::new(format!("quick-controls-{id}-button"), label)
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Compact)
                .toggle_state(on)
                .key_binding(KeyBinding::for_action(action.as_ref(), cx))
                .on_click(dispatching(action)),
        )
}

fn pattern_row(ix: usize, row: PatternRow, session: &Weak<QuickSession>) -> impl IntoElement {
    let (label, pattern, selected) = match &row {
        PatternRow::Off => ("Files", None, 0),
        PatternRow::Set(Kind::Include, text) => ("Include", Some((Kind::Include, text)), 1),
        PatternRow::Set(Kind::Exclude, text) => ("Exclude", Some((Kind::Exclude, text)), 2),
    };
    let segment = |label: &'static str, target: usize| {
        let row = row.clone();
        let session = session.clone();
        ToggleButtonSimple::new(label, move |_, window, cx| {
            choose(&row, target, &session, window, cx)
        })
    };
    let group = ToggleButtonGroup::single_row(
        format!("quick-controls-files-{ix}"),
        [
            segment("Off", 0),
            segment("Include", 1),
            segment("Exclude", 2),
        ],
    )
    .style(ToggleButtonGroupStyle::Outlined)
    .selected_index(selected);
    h_flex()
        .w_full()
        .gap_2()
        .child(Label::new(label).color(Color::Muted).size(LabelSize::Small))
        .child(match pattern {
            Some((kind, text)) => {
                let action: Box<dyn Action> = match kind {
                    Kind::Include => QuickSetInclude.boxed_clone(),
                    Kind::Exclude => QuickSetExclude.boxed_clone(),
                };
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector(|| format!("quick-controls-pattern-{ix}"))
                    .child(
                        Button::new(format!("quick-controls-pattern-{ix}-button"), text.clone())
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Compact)
                            .truncate(true)
                            .on_click(dispatching(action)),
                    )
            }
            None => div().flex_1(),
        })
        .child(
            div()
                .w(rems(14.))
                .debug_selector(|| format!("quick-controls-group-{ix}"))
                .child(group),
        )
}

/// What choosing the segment `target` (0 off, 1 include, 2 exclude) of `row` does.
fn choose(
    row: &PatternRow,
    target: usize,
    session: &Weak<QuickSession>,
    window: &mut Window,
    cx: &mut App,
) {
    let target = match target {
        1 => Kind::Include,
        2 => Kind::Exclude,
        _ => {
            if let PatternRow::Set(kind, _) = row {
                let kind = *kind;
                edit(session, window, cx, move |query| {
                    pattern_of(query, kind).clear()
                });
            }
            return;
        }
    };
    match row {
        PatternRow::Off => {
            let action: Box<dyn Action> = match target {
                Kind::Include => QuickSetInclude.boxed_clone(),
                Kind::Exclude => QuickSetExclude.boxed_clone(),
            };
            window.dispatch_action(action, cx);
        }
        PatternRow::Set(kind, _) if *kind == target => {}
        PatternRow::Set(kind, _) => {
            let (from, to) = (*kind, other(*kind));
            edit(session, window, cx, move |query| {
                if pattern_of(query, to).is_empty() {
                    let moved = std::mem::take(pattern_of(query, from));
                    *pattern_of(query, to) = moved;
                }
            });
        }
    }
}

/// Edits the state of the session and searches again. The search reads the workspace, which may
/// be updating, so it runs right after.
fn edit(
    session: &Weak<QuickSession>,
    window: &mut Window,
    cx: &mut App,
    edit: impl FnOnce(&mut QuickQuery) + 'static,
) {
    let session = session.clone();
    window.defer(cx, move |window, cx| {
        let Some(session) = session.upgrade() else {
            return;
        };
        let mut query = session.query();
        edit(&mut query);
        session.set_query(query, window, cx);
    });
}

#[cfg(test)]
#[path = "controls_tests.rs"]
mod tests;
