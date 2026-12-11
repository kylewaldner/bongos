//! Tests of the status bar's slots: drawing order, dividers between shown groups, the old
//! registration calls, how the boxes shrink in a narrow window, and the shared item style.

use super::*;
use crate::{
    STATUS_ITEM_HEIGHT, StatusSlot, StatusText, StatusTone, status_button, status_text_size,
    tests::init_test,
};
use fs::FakeFs;
use gpui::{Bounds, Render, TestAppContext, VisualTestContext, size};
use project::Project;
use std::marker::PhantomData;
use ui::{TextSize, Toggleable};

/// Kinds of test item, so the old calls that look items up by type can tell them apart.
struct Placed;
struct OldLeft;
struct OldRightA;
struct OldRightB;
struct OldRightC;

/// A test item of a fixed width that can be hidden.
struct Probe<K: 'static> {
    width: Pixels,
    shown: bool,
    selector: Option<&'static str>,
    _kind: PhantomData<K>,
}

impl<K: 'static> Render for Probe<K> {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let selector = self.selector;
        div()
            .flex_none()
            .w(self.width)
            .h(px(16.))
            .when_some(selector, |this, selector| {
                this.debug_selector(|| selector.to_string())
            })
    }
}

impl<K: 'static> StatusItemView for Probe<K> {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }

    fn is_shown(&self, _: &App) -> bool {
        self.shown
    }
}

/// A test item drawn with the shared status button.
struct ButtonItem;

impl Render for ButtonItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        status_button(
            "status-button-probe",
            StatusText::new("Ln 4, Col 2", StatusTone::Muted),
        )
    }
}

impl StatusItemView for ButtonItem {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        None
    }
}

async fn open_workspace(cx: &mut TestAppContext) -> (Entity<Workspace>, &mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, [], cx).await;
    let (workspace, cx) = cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
    resize(cx, px(2000.));
    (workspace, cx)
}

fn resize(cx: &mut VisualTestContext, width: Pixels) {
    cx.simulate_resize(size(width, px(600.)));
    cx.run_until_parked();
}

fn probe<K: 'static>(
    cx: &mut VisualTestContext,
    width: f32,
    selector: Option<&'static str>,
) -> Entity<Probe<K>> {
    cx.update(|_, cx| {
        cx.new(|_| Probe {
            width: px(width),
            shown: true,
            selector,
            _kind: PhantomData,
        })
    })
}

fn place<T: StatusItemView>(
    cx: &mut VisualTestContext,
    workspace: &Entity<Workspace>,
    slot: StatusSlot,
    item: Entity<T>,
) {
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.status_bar().update(cx, |bar, cx| {
            bar.add_item(slot, item, window, cx);
        });
    });
}

fn place_probe(
    cx: &mut VisualTestContext,
    workspace: &Entity<Workspace>,
    slot: StatusSlot,
    width: f32,
) -> Entity<Probe<Placed>> {
    let item = probe::<Placed>(cx, width, None);
    place(cx, workspace, slot, item.clone());
    item
}

fn set_shown<K: 'static>(cx: &mut VisualTestContext, item: &Entity<Probe<K>>, shown: bool) {
    item.update(cx, |item, cx| {
        item.shown = shown;
        cx.notify();
    });
    cx.run_until_parked();
}

fn slot_selector(slot: StatusSlot) -> &'static str {
    Box::leak(format!("status-slot-{}", slot.name()).into_boxed_str())
}

fn slot_bounds(cx: &mut VisualTestContext, slot: StatusSlot) -> Option<Bounds<Pixels>> {
    cx.debug_bounds(slot_selector(slot))
}

fn drawn(cx: &mut VisualTestContext, slot: StatusSlot) -> Bounds<Pixels> {
    slot_bounds(cx, slot).unwrap_or_else(|| panic!("{slot:?} is drawn"))
}

fn divider(cx: &mut VisualTestContext, left: StatusGroup, right: StatusGroup) -> bool {
    let selector = format!("status-divider-{}-{}", left.name(), right.name());
    cx.debug_bounds(Box::leak(selector.into_boxed_str()))
        .is_some()
}

fn assert_near(actual: Pixels, expected: f32, what: &str) {
    assert!(
        (f32::from(actual) - expected).abs() <= 1.,
        "{what}: {actual:?}, expected {expected} within 1 px"
    );
}

#[gpui::test]
async fn shuffled_registrations_draw_in_slot_order(cx: &mut TestAppContext) {
    let slots = [
        StatusSlot::LeftDock,
        StatusSlot::NeedsYou,
        StatusSlot::Task,
        StatusSlot::KeyHint,
        StatusSlot::Mcp,
        StatusSlot::Position,
        StatusSlot::RightDock,
    ];
    let orders: [[usize; 7]; 3] = [
        [6, 2, 0, 5, 1, 4, 3],
        [3, 6, 5, 4, 2, 1, 0],
        [1, 4, 0, 6, 3, 5, 2],
    ];
    let (workspace, cx) = open_workspace(cx).await;
    for (round, order) in orders.iter().enumerate() {
        let bar = workspace.read_with(cx, |workspace, _| workspace.status_bar().clone());
        // A fresh bar each round, so every order starts from nothing.
        let fresh = workspace.update_in(cx, |workspace, window, cx| {
            let pane = workspace.active_pane().clone();
            let fresh = cx.new(|cx| StatusBar::new(&pane, None, window, cx));
            workspace.status_bar = fresh.clone();
            cx.notify();
            fresh
        });
        drop(bar);
        for &index in order {
            let item = probe::<Placed>(cx, 20., None);
            fresh.update_in(cx, |bar, window, cx| {
                bar.add_item(slots[index], item, window, cx);
            });
        }
        cx.run_until_parked();
        assert_eq!(
            fresh.read_with(cx, |bar, _| bar.placed_slots()),
            slots.to_vec(),
            "round {round}"
        );
        let mut previous: Option<(StatusSlot, Bounds<Pixels>)> = None;
        for slot in slots {
            let bounds = drawn(cx, slot);
            if let Some((previous_slot, previous_bounds)) = previous {
                assert!(
                    bounds.left() >= previous_bounds.right(),
                    "round {round}: {slot:?} {bounds:?} is after {previous_slot:?} {previous_bounds:?}"
                );
            }
            previous = Some((slot, bounds));
        }
    }
}

#[gpui::test]
async fn dividers_only_between_shown_groups(cx: &mut TestAppContext) {
    let (workspace, cx) = open_workspace(cx).await;
    place_probe(cx, &workspace, StatusSlot::LeftDock, 20.);
    let needs_you = place_probe(cx, &workspace, StatusSlot::NeedsYou, 60.);
    let inbox = place_probe(cx, &workspace, StatusSlot::Inbox, 60.);
    place_probe(cx, &workspace, StatusSlot::Task, 120.);
    let mcp = place_probe(cx, &workspace, StatusSlot::Mcp, 40.);
    place_probe(cx, &workspace, StatusSlot::Position, 40.);
    cx.run_until_parked();

    use StatusGroup::*;
    // Both pills shown: one group, no divider between the two.
    assert!(divider(cx, Docks, Attention));
    assert!(divider(cx, Attention, Task));
    assert!(!divider(cx, Docks, Task));
    assert!(divider(cx, System, Place));
    assert!(
        drawn(cx, StatusSlot::NeedsYou).right() <= drawn(cx, StatusSlot::Inbox).left(),
        "the pills sit side by side"
    );

    // One pill shown.
    set_shown(cx, &needs_you, false);
    assert!(
        slot_bounds(cx, StatusSlot::NeedsYou).is_none(),
        "a hidden item leaves no box"
    );
    assert!(divider(cx, Docks, Attention));
    assert!(divider(cx, Attention, Task));
    assert!(!divider(cx, Docks, Task));

    // Both pills hidden: the attention group is gone with its dividers.
    set_shown(cx, &inbox, false);
    assert!(slot_bounds(cx, StatusSlot::Inbox).is_none());
    assert!(!divider(cx, Docks, Attention));
    assert!(!divider(cx, Attention, Task));
    assert!(divider(cx, Docks, Task));

    // No shown system item: no divider before the place group.
    set_shown(cx, &mcp, false);
    assert!(!divider(cx, System, Place));
    // Never a divider across the gap.
    assert!(!divider(cx, Task, System));
    assert!(!divider(cx, Task, Place));

    set_shown(cx, &needs_you, true);
    set_shown(cx, &mcp, true);
    assert!(divider(cx, Docks, Attention));
    assert!(divider(cx, Attention, Task));
    assert!(!divider(cx, Docks, Task));
    assert!(divider(cx, System, Place));
}

#[gpui::test]
async fn a_hidden_task_leaves_no_box(cx: &mut TestAppContext) {
    let (workspace, cx) = open_workspace(cx).await;
    let task = place_probe(cx, &workspace, StatusSlot::Task, 50.);
    cx.run_until_parked();
    assert_near(
        drawn(cx, StatusSlot::Task).size.width,
        230.,
        "the task's minimum width",
    );
    set_shown(cx, &task, false);
    assert!(slot_bounds(cx, StatusSlot::Task).is_none());
}

#[gpui::test]
async fn the_old_calls_place_items_as_before(cx: &mut TestAppContext) {
    let (workspace, cx) = open_workspace(cx).await;
    let window_width = 2000.;

    // Only old calls: the left item starts the bar and the right items end it, last added
    // first.
    let left = probe::<OldLeft>(cx, 50., Some("old-left"));
    let right_a = probe::<OldRightA>(cx, 50., Some("old-right-a"));
    let right_b = probe::<OldRightB>(cx, 50., Some("old-right-b"));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.status_bar().update(cx, |bar, cx| {
            bar.add_left_item(left, window, cx);
            bar.add_right_item(right_a, window, cx);
            bar.add_right_item(right_b, window, cx);
        });
    });
    cx.run_until_parked();
    let old_left = cx.debug_bounds("old-left").expect("drawn");
    let old_a = cx.debug_bounds("old-right-a").expect("drawn");
    let old_b = cx.debug_bounds("old-right-b").expect("drawn");
    assert!(
        f32::from(old_left.left()) < 20.,
        "{old_left:?} starts the bar"
    );
    assert!(
        f32::from(old_a.right()) > window_width - 20.,
        "{old_a:?} ends the bar"
    );
    assert!(
        old_b.right() <= old_a.left(),
        "the last added is drawn first"
    );

    // Placed items around them: old left items after the task group and before the gap, old
    // right items after the right dock.
    for (slot, width) in [
        (StatusSlot::LeftDock, 20.),
        (StatusSlot::Task, 300.),
        (StatusSlot::Mcp, 40.),
        (StatusSlot::Position, 40.),
        (StatusSlot::RightDock, 20.),
    ] {
        place_probe(cx, &workspace, slot, width);
    }
    cx.run_until_parked();
    let old_left = cx.debug_bounds("old-left").expect("drawn");
    let old_a = cx.debug_bounds("old-right-a").expect("drawn");
    let old_b = cx.debug_bounds("old-right-b").expect("drawn");
    let gap = cx.debug_bounds("status-bar-gap").expect("drawn");
    assert!(drawn(cx, StatusSlot::Task).right() <= old_left.left());
    assert!(old_left.right() <= gap.left());
    assert!(gap.right() <= drawn(cx, StatusSlot::Mcp).left());
    assert!(drawn(cx, StatusSlot::RightDock).right() <= old_b.left());
    assert!(old_b.right() <= old_a.left());
    assert!(f32::from(old_a.right()) > window_width - 20.);

    // The index calls work on the old lists only; the type lookup finds placed items too.
    let bar = workspace.read_with(cx, |workspace, _| workspace.status_bar().clone());
    // The workspace registers its own dock buttons with the old calls, so positions are relative.
    let unplaced = bar.read_with(cx, |bar, _| {
        let left = bar.position_of_item::<Probe<OldLeft>>().unwrap();
        let a = bar.position_of_item::<Probe<OldRightA>>().unwrap();
        let b = bar.position_of_item::<Probe<OldRightB>>().unwrap();
        assert!(left < a, "left items come before right items");
        assert_eq!(b, a + 1);
        assert_eq!(bar.position_of_item::<Probe<Placed>>(), None);
        assert!(bar.item_of_type::<Probe<Placed>>().is_some());
        assert!(bar.item_of_type::<Probe<OldRightA>>().is_some());
        assert!(bar.unplaced_item_count() >= 3);
        assert_eq!(
            bar.slot_of_item::<Probe<Placed>>(),
            Some(StatusSlot::LeftDock)
        );
        bar.unplaced_item_count()
    });
    let right_c = probe::<OldRightC>(cx, 50., Some("old-right-c"));
    bar.update_in(cx, |bar, window, cx| {
        let position = bar.position_of_item::<Probe<OldRightA>>().unwrap();
        bar.insert_item_after(position, right_c, window, cx);
    });
    cx.run_until_parked();
    let old_a = cx.debug_bounds("old-right-a").expect("drawn");
    let old_b = cx.debug_bounds("old-right-b").expect("drawn");
    let old_c = cx.debug_bounds("old-right-c").expect("drawn");
    assert!(old_b.right() <= old_c.left() && old_c.right() <= old_a.left());
    bar.update(cx, |bar, cx| {
        let a = bar.position_of_item::<Probe<OldRightA>>().unwrap();
        let position = bar.position_of_item::<Probe<OldRightC>>().unwrap();
        assert_eq!(position, a + 1);
        assert_eq!(bar.unplaced_item_count(), unplaced + 1);
        bar.remove_item_at(position, cx);
    });
    cx.run_until_parked();
    assert!(cx.debug_bounds("old-right-c").is_none());
    assert_eq!(
        bar.read_with(cx, |bar, _| bar.unplaced_item_count()),
        unplaced
    );
    assert_eq!(bar.read_with(cx, |bar, _| bar.placed_slots().len()), 5);
}

#[gpui::test]
async fn a_narrow_window_shrinks_extension_then_server_then_task_and_never_clips_place(
    cx: &mut TestAppContext,
) {
    let (workspace, cx) = open_workspace(cx).await;
    let wide = 2000.;
    for (slot, width) in [
        (StatusSlot::Task, 400.),
        (StatusSlot::ExtensionBuild, 300.),
        (StatusSlot::KotlinServer, 200.),
        (StatusSlot::Mcp, 50.),
        (StatusSlot::Position, 300.),
    ] {
        place_probe(cx, &workspace, slot, width);
    }
    cx.run_until_parked();
    let gap = cx.debug_bounds("status-bar-gap").expect("drawn");
    let slack = f32::from(gap.size.width) - 8.;
    assert!(slack > 0., "the wide window has room to spare");
    let place_inset = wide - f32::from(cx.debug_bounds("status-bar-place").unwrap().right());
    assert_near(
        drawn(cx, StatusSlot::ExtensionBuild).size.width,
        300.,
        "extension, wide",
    );

    // 150 px short: only the extension line gives way.
    resize(cx, px(wide - slack - 150.));
    assert_near(
        drawn(cx, StatusSlot::ExtensionBuild).size.width,
        150.,
        "extension",
    );
    assert_near(
        drawn(cx, StatusSlot::KotlinServer).size.width,
        200.,
        "server",
    );
    assert_near(drawn(cx, StatusSlot::Task).size.width, 400., "task");
    assert_near(drawn(cx, StatusSlot::Position).size.width, 300., "position");

    // 400 px short: the extension line is gone, then the server text gives the rest.
    resize(cx, px(wide - slack - 400.));
    assert_near(
        drawn(cx, StatusSlot::ExtensionBuild).size.width,
        0.,
        "extension",
    );
    assert_near(
        drawn(cx, StatusSlot::KotlinServer).size.width,
        100.,
        "server",
    );
    assert_near(drawn(cx, StatusSlot::Task).size.width, 400., "task");
    assert_near(drawn(cx, StatusSlot::Position).size.width, 300., "position");

    // 800 px short, more than every box can give: the task stops at 230 px, the row before the
    // place group clips, and the place group is whole at the right edge.
    let narrow = wide - slack - 800.;
    resize(cx, px(narrow));
    assert_near(
        drawn(cx, StatusSlot::ExtensionBuild).size.width,
        0.,
        "extension",
    );
    assert_near(drawn(cx, StatusSlot::KotlinServer).size.width, 0., "server");
    assert!(
        f32::from(drawn(cx, StatusSlot::Task).size.width) >= 230. - 1.,
        "the task keeps 230 px"
    );
    let position = drawn(cx, StatusSlot::Position);
    assert_near(position.size.width, 300., "position");
    assert!(
        f32::from(position.right()) <= narrow + 1.,
        "{position:?} is inside the window"
    );
    let place = cx.debug_bounds("status-bar-place").unwrap();
    assert_near(
        place.right(),
        narrow - place_inset,
        "the place group's right edge",
    );
}

#[gpui::test]
async fn a_status_button_is_22_px_tall_with_text_at_the_status_size(cx: &mut TestAppContext) {
    fn popover_trigger<T: IntoElement + Clickable + Toggleable>(_: &T) {}
    let (workspace, cx) = open_workspace(cx).await;
    let item = cx.update(|_, cx| cx.new(|_| ButtonItem));
    place(cx, &workspace, StatusSlot::Position, item);
    cx.run_until_parked();
    let button = drawn(cx, StatusSlot::Position);
    assert_near(
        button.size.height,
        f32::from(STATUS_ITEM_HEIGHT),
        "button height",
    );
    assert_near(button.size.height, 22., "button height");

    cx.update(|_, cx| {
        assert_eq!(status_text_size(cx), TextSize::Ui.pixels(cx) - px(1.));
        let button = status_button("trigger", StatusText::new("x", StatusTone::Muted));
        popover_trigger(&button);
    });

    // The text's line is as tall as plain text at the status size, and not as tall as larger
    // text, so it is drawn at the status size.
    struct TextProbe;
    impl Render for TextProbe {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let size = status_text_size(cx);
            v_flex()
                .items_start()
                .child(div().debug_selector(|| "status-text".to_string()).child(
                    StatusText::new("Ln 4, ", StatusTone::Muted).segment("Col 2", StatusTone::Text),
                ))
                .child(
                    div()
                        .debug_selector(|| "plain-text".to_string())
                        .text_size(size)
                        .child("Ln 4, Col 2"),
                )
                .child(
                    div()
                        .debug_selector(|| "larger-text".to_string())
                        .text_size(size + px(6.))
                        .child("Ln 4, Col 2"),
                )
        }
    }
    let (_, cx) = cx.add_window_view(|_, _| TextProbe);
    cx.run_until_parked();
    let status = cx.debug_bounds("status-text").expect("drawn");
    let plain = cx.debug_bounds("plain-text").expect("drawn");
    let larger = cx.debug_bounds("larger-text").expect("drawn");
    assert_near(
        status.size.height,
        f32::from(plain.size.height),
        "line height",
    );
    assert!(larger.size.height > plain.size.height + px(1.));
}

#[test]
fn the_slots_are_declared_in_drawing_order_with_their_groups() {
    let mut sorted = StatusSlot::ALL;
    sorted.sort();
    assert_eq!(sorted, StatusSlot::ALL);
    let groups: Vec<StatusGroup> = StatusSlot::ALL.iter().map(|slot| slot.group()).collect();
    let mut sorted_groups = groups.clone();
    sorted_groups.sort();
    assert_eq!(groups, sorted_groups, "each group is one run of slots");
    assert_eq!(StatusSlot::Suggest.group(), StatusGroup::System);
    assert_eq!(StatusSlot::RightDock.group(), StatusGroup::Place);
    assert_eq!(
        StatusTone::Placeholder.color(),
        Color::Placeholder,
        "tones map to theme colors"
    );
}
