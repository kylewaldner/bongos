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
            filter.hide_action_types(&crate::action_types());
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

#[gpui::test]
fn the_release_entry_and_the_enter_hint_show_once_the_setting_is_on(cx: &mut TestAppContext) {
    let text = text();
    let row = row_starting(&text, "    t-a: ");
    let halted = bongos_lanes::HaltedRow {
        task: "t-a".to_string(),
        held_by: None,
        may_release: true,
        released: None,
    };
    let set_enabled = |cx: &mut TestAppContext, enabled: bool| {
        cx.update(|cx| {
            gpui::BorrowAppContext::update_global::<settings::SettingsStore, _>(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.github_lanes.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
    };
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = settings::SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        <bongos_project_repo::GithubLanesSettings as settings::Settings>::register(cx);
        crate::init_palette(cx);
    });
    set_enabled(cx, false);
    cx.update(|cx| {
        assert!(bongos_lanes_ui::lanes_view::release_action(&halted, cx).is_none());
        assert_eq!(
            line_hint(&text, row, cx).as_deref(),
            Some("release task t-a")
        );
    });
    set_enabled(cx, true);
    cx.update(|cx| {
        let action = bongos_lanes_ui::lanes_view::release_action(&halted, cx)
            .expect("the Release entry shows while on");
        assert_eq!(
            action.as_any().downcast_ref::<github::ReleaseTaskFor>(),
            Some(&github::ReleaseTaskFor {
                task: "t-a".to_string()
            })
        );
        assert_eq!(
            line_hint(&text, row, cx).as_deref(),
            Some("enter: release task t-a")
        );
    });
}

#[gpui::test]
async fn the_status_buffer_shows_the_hint_after_the_cursor_line(cx: &mut TestAppContext) {
    let (workspace, cx) = crate::release_tests::window(cx).await;
    let text = text();
    let held_row = row_starting(&text, "    t-a: ");
    let pause_row = row_starting(&text, "    ends ");
    workspace.update_in(cx, |workspace, window, cx| {
        bongos_lanes_ui::open_text_buffer_with(
            "github: status".to_string(),
            text.clone(),
            crate::status_line::attach,
            workspace,
            window,
            cx,
        );
    });
    cx.run_until_parked();
    let editor = workspace.update(cx, |workspace, cx| {
        workspace
            .active_item_as::<editor::Editor>(cx)
            .expect("the status buffer is open")
    });
    let shown = |editor: &gpui::Entity<editor::Editor>, cx: &mut gpui::VisualTestContext| {
        editor.update(cx, |editor, cx| editor.display_text(cx))
    };
    let move_to = |row: u32, cx: &mut gpui::VisualTestContext| {
        editor.update_in(cx, |editor, window, cx| {
            editor.change_selections(editor::SelectionEffects::no_scroll(), window, cx, |s| {
                s.select_ranges([multi_buffer::MultiBufferPoint::new(row, 0)
                    ..multi_buffer::MultiBufferPoint::new(row, 0)])
            })
        });
        cx.run_until_parked();
    };
    assert!(!shown(&editor, cx).contains("enter:"), "no hint on line 0");
    move_to(held_row as u32, cx);
    let display = shown(&editor, cx);
    assert!(
        display
            .lines()
            .nth(held_row)
            .is_some_and(|line| line.ends_with("  enter: release task t-a")),
        "{display}"
    );
    assert_eq!(display.matches("enter:").count(), 1, "{display}");
    move_to(pause_row as u32, cx);
    let display = shown(&editor, cx);
    assert!(
        display
            .lines()
            .nth(pause_row)
            .is_some_and(|line| line.ends_with("  enter: clear the pause")),
        "{display}"
    );
    assert_eq!(display.matches("enter:").count(), 1, "{display}");
    move_to(0, cx);
    assert!(
        !shown(&editor, cx).contains("enter:"),
        "the hint moved away"
    );
}
