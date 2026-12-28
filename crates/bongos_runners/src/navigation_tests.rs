//! Tests of the navigation, folding, zoom and scroll actions of a runners view, on a fixed clock.

use bongos_lanes_model::LaneState;
use bongos_runners_model::RowKey;
use gpui::BorrowAppContext as _;
use gpui::{Entity, TestAppContext};
use language::Point;
use settings::SettingsStore;

use crate::view_tests::{World, fixture, job, lane, running_key, setup};
use crate::{
    Bury, CycleGroups, FirstRow, FollowNow, LastRow, NextGroup, NextRow, PreviousGroup,
    PreviousRow, RunnersView, ScrollBack, ScrollForward, ToggleGroup, ZoomIn, ZoomOut,
};

/// Opens a chart of two groups: `usage` (a running and a finished run) and `aardvark`, which
/// started earlier and is drawn first.
fn two_groups(world: &mut World) -> Entity<RunnersView> {
    let source = fixture("build", "usage");
    {
        let mut status = source.lanes.status.borrow_mut();
        let status = status.as_mut().expect("the status reads");
        let mut earlier = lane("build", 4, LaneState::Running, Some("aardvark"));
        earlier.job = Some(job("build-early", "aardvark", 50));
        status.lanes.push(earlier);
    }
    world.add("alpha", source);
    world.open("alpha")
}

fn keys(world: &mut World, view: &Entity<RunnersView>) -> Vec<Option<RowKey>> {
    let model = world.model(view);
    world.cx.update(|_, cx| model.read(cx).page().keys.clone())
}

fn head_line(world: &mut World, view: &Entity<RunnersView>) -> usize {
    world.selections(view)[0].1.row as usize
}

fn headings(keys: &[Option<RowKey>]) -> Vec<usize> {
    (0..keys.len())
        .filter(|line| keys[*line].as_ref().is_some_and(|key| key.run.is_none()))
        .collect()
}

fn rows(keys: &[Option<RowKey>]) -> Vec<usize> {
    (0..keys.len())
        .filter(|line| keys[*line].is_some())
        .collect()
}

#[gpui::test]
async fn next_and_previous_row_skip_the_header_and_the_axis(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    let keys = keys(&mut world, &view);
    let rows = rows(&keys);
    assert!(rows[0] > 0, "the header comes first");
    assert!(
        rows.windows(2).any(|pair| pair[1] > pair[0] + 1) || rows[0] > 1,
        "unkeyed lines lie before the rows"
    );
    world.put_cursor(&view, Point::new(0, 0));
    let mut seen = Vec::new();
    for _ in 0..rows.len() + 2 {
        world.run(NextRow);
        let line = head_line(&mut world, &view);
        assert!(keys[line].is_some(), "line {line} is not a row");
        seen.push(line);
    }
    assert_eq!(seen[..rows.len()], rows[..]);
    // At the last row point stays.
    assert_eq!(*seen.last().unwrap(), *rows.last().unwrap());
    for index in (0..rows.len() - 1).rev() {
        world.run(PreviousRow);
        assert_eq!(head_line(&mut world, &view), rows[index]);
    }
    // At the first row point stays: the header and the axis are not rows.
    world.run(PreviousRow);
    assert_eq!(head_line(&mut world, &view), rows[0]);
}

#[gpui::test]
async fn next_and_previous_group_move_by_heading(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    let keys = keys(&mut world, &view);
    let headings = headings(&keys);
    assert!(headings.len() >= 2, "{headings:?}");
    world.put_cursor(&view, Point::new(0, 0));
    for heading in &headings {
        world.run(NextGroup);
        assert_eq!(head_line(&mut world, &view), *heading);
    }
    world.run(NextGroup);
    assert_eq!(head_line(&mut world, &view), *headings.last().unwrap());
    for heading in headings.iter().rev().skip(1) {
        world.run(PreviousGroup);
        assert_eq!(head_line(&mut world, &view), *heading);
    }
    // The meta-key forms are the same actions as the capitals; from a run row the previous
    // group is its own heading.
    let run_line = world
        .line_of(&view, &running_key("build", "usage"))
        .expect("the running row is drawn");
    world.put_cursor(&view, Point::new(run_line as u32, 2));
    world.run(PreviousGroup);
    let line = head_line(&mut world, &view);
    assert!(headings.contains(&line) && line < run_line);
}

#[gpui::test]
async fn first_and_last_row_reach_the_ends(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    let keys = keys(&mut world, &view);
    let rows = rows(&keys);
    world.put_cursor(&view, Point::new(0, 0));
    world.run(LastRow);
    assert_eq!(head_line(&mut world, &view), *rows.last().unwrap());
    world.run(FirstRow);
    assert_eq!(head_line(&mut world, &view), rows[0]);
}

#[gpui::test]
async fn toggle_group_folds_and_the_fold_survives_a_redraw(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    let key = running_key("build", "usage");
    let line = world.line_of(&view, &key).expect("the running row");
    world.put_cursor(&view, Point::new(line as u32, 0));
    world.run(ToggleGroup);
    assert_eq!(
        world.line_of(&view, &key),
        None,
        "the run row is folded away"
    );
    let group = RowKey::group("usage");
    let summary = world.line_of(&view, &group).expect("the summary row");
    // Point stays in the group.
    assert_eq!(head_line(&mut world, &view), summary);
    let model = world.model(&view);
    world
        .cx
        .update(|_, cx| model.update(cx, |model, cx| model.redraw(cx)));
    world.cx.run_until_parked();
    assert_eq!(
        world.line_of(&view, &key),
        None,
        "still folded after a redraw"
    );
    assert!(world.line_of(&view, &group).is_some());
    world.run(ToggleGroup);
    assert!(
        world.line_of(&view, &key).is_some(),
        "the group is open again"
    );
}

#[gpui::test]
async fn cycle_groups_folds_all_then_opens_all(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    let before = keys(&mut world, &view);
    assert!(before.iter().flatten().any(|key| key.run.is_some()));
    world.run(CycleGroups);
    let folded = keys(&mut world, &view);
    assert!(
        folded.iter().flatten().all(|key| key.run.is_none()),
        "{folded:?}"
    );
    assert!(!headings(&folded).is_empty());
    world.run(CycleGroups);
    assert_eq!(keys(&mut world, &view), before);
}

fn window(world: &mut World, view: &Entity<RunnersView>) -> (u32, u32) {
    let model = world.model(view);
    world.cx.update(|_, cx| {
        (
            model.read(cx).span_minutes(),
            model.read(cx).offset_minutes(),
        )
    })
}

#[gpui::test]
async fn zoom_changes_the_span_within_its_limits(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    assert_eq!(window(&mut world, &view), (120, 0));
    world.run(ZoomIn);
    assert_eq!(window(&mut world, &view).0, 60);
    for _ in 0..10 {
        world.run(ZoomIn);
    }
    assert_eq!(window(&mut world, &view).0, 5);
    world.run(ZoomOut);
    assert_eq!(window(&mut world, &view).0, 10);
    for _ in 0..20 {
        world.run(ZoomOut);
    }
    assert_eq!(window(&mut world, &view).0, 7 * 24 * 60);
}

#[gpui::test]
async fn scrolling_moves_half_a_span_and_the_header_says_so(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    let following = world.text(&view);
    assert!(!following.contains("not following"), "{following}");
    world.run(ScrollBack);
    assert_eq!(window(&mut world, &view), (120, 60));
    // 12:00 UTC, an hour back.
    let text = world.text(&view);
    assert!(
        text.contains("window ends 11:00, not following now"),
        "{text}"
    );
    world.run(ScrollBack);
    assert_eq!(window(&mut world, &view), (120, 120));
    world.run(ScrollForward);
    assert_eq!(window(&mut world, &view), (120, 60));
    world.run(ScrollForward);
    assert_eq!(window(&mut world, &view), (120, 0));
    let text = world.text(&view);
    assert!(!text.contains("not following"), "{text}");
    // Forward stops at now.
    world.run(ScrollForward);
    assert_eq!(window(&mut world, &view), (120, 0));
    world.run(ScrollBack);
    world.run(ScrollBack);
    world.run(FollowNow);
    assert_eq!(window(&mut world, &view), (120, 0));
    assert!(!world.text(&view).contains("not following"));
}

#[gpui::test]
async fn bury_hides_the_buffer(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    assert!(world.active_view().is_some());
    world.run(Bury);
    assert!(world.active_view().is_none());
    // The buffer lives on, hidden; showing it again finds the same model.
    assert_eq!(world.buffer_rows("alpha"), 1);
    drop(view);
}

#[gpui::test]
async fn while_off_the_navigation_actions_do_nothing(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let view = two_groups(&mut world);
    world.put_cursor(&view, Point::new(0, 0));
    world.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.runners.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    world.cx.run_until_parked();
    let before = keys(&mut world, &view);
    world.run(NextRow);
    assert_eq!(head_line(&mut world, &view), 0);
    world.run(ZoomIn);
    world.run(ScrollBack);
    world.run(CycleGroups);
    assert_eq!(window(&mut world, &view), (120, 0));
    assert_eq!(keys(&mut world, &view), before);
    world.run(Bury);
    assert!(world.active_view().is_some());
    let hidden = world.cx.update(|_, cx| {
        command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .is_some_and(|filter| filter.is_hidden(&ZoomIn) && filter.is_hidden(&Bury))
    });
    assert!(hidden);
}
