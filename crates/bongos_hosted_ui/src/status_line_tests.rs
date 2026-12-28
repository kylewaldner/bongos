//! Tests of the key of the `github: status` buffer, over the lines `HeldView` writes.

use command_palette_hooks::CommandPaletteFilter;
use gpui::TestAppContext;

use crate::actions::github;
use crate::clear_pause_tests::paused;
use crate::release_tests::three_held;
use crate::status_line::{line_action, line_hint};

const NOW: u64 = 1_800_000_000;

/// The status text's held and pause sections: three held tasks and a recorded pause.
fn text() -> String {
    let mut view = paused(90, 30, Some("the quota is spent")).view;
    view.held = three_held().held;
    view.evidence = three_held().evidence;
    let mut text = String::from("switches\n    dispatch: on, holds back nothing\n");
    for line in view.lines(360, NOW) {
        text.push_str(&line);
        text.push('\n');
    }
    text
}

fn row_starting(text: &str, start: &str) -> usize {
    text.lines()
        .position(|line| line.starts_with(start))
        .unwrap_or_else(|| panic!("no line starts with {start:?} in\n{text}"))
}

#[test]
fn acting_on_a_held_line_releases_that_task() {
    let text = text();
    let action = line_action(&text, row_starting(&text, "    t-c: ")).expect("a held line acts");
    assert_eq!(
        action.as_any().downcast_ref::<github::ReleaseTaskFor>(),
        Some(&github::ReleaseTaskFor {
            task: "t-c".to_string()
        })
    );
}

#[test]
fn acting_on_the_pause_line_clears_the_pause() {
    let text = text();
    let action = line_action(&text, row_starting(&text, "    ends ")).expect("the pause acts");
    assert!(action.as_any().is::<github::ClearPause>());
}

#[test]
fn acting_on_any_other_line_does_nothing() {
    let text = text();
    for start in [
        "held",
        "pause",
        "switches",
        "    dispatch: ",
        "    age ",
        "    reason: ",
    ] {
        assert!(
            line_action(&text, row_starting(&text, start)).is_none(),
            "{start}"
        );
    }
    assert!(line_action(&text, 10_000).is_none(), "past the last line");
}

#[gpui::test]
fn the_hint_names_enter_only_while_the_action_is_shown(cx: &mut TestAppContext) {
    let text = text();
    let row = row_starting(&text, "    t-a: ");
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        CommandPaletteFilter::update_global(cx, |filter, _| {
            filter.hide_action_types(&crate::unfinished_types());
        });
        assert_eq!(
            line_hint(&text, row, cx).as_deref(),
            Some("release task t-a")
        );
        CommandPaletteFilter::update_global(cx, |filter, _| {
            filter.show_action_types(&[std::any::TypeId::of::<github::ActOnStatusLine>()]);
        });
        assert_eq!(
            line_hint(&text, row, cx).as_deref(),
            Some("enter: release task t-a")
        );
        assert_eq!(line_hint(&text, 0, cx), None, "no hint on another line");
    });
}
