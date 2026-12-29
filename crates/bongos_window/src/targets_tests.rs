use bongos_emacs::prefix_arg::{Meaning, meaning};
use bongos_test_window::{Options, app_with_window};
use gpui::{Entity, TestAppContext, VisualTestContext};
use project::Project;
use workspace::{AppState, Pane, SplitDirection, Workspace};

use crate::actions::{IGNORED, READS};
use crate::targets::{is_side_window, letters, recent_other_item, targets};
use crate::test_support::{add_editor, add_side_window, add_terminal, split_center};

async fn setup(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let world = app_with_window(cx, Options::default().multi_workspace(false)).await;
    (world.workspace, world.cx)
}

/// A new pane along the `direction` edge of the center.
fn edge_pane(
    workspace: &Entity<Workspace>,
    direction: SplitDirection,
    window: &mut gpui::Window,
    cx: &mut gpui::App,
) -> Entity<Pane> {
    workspace.update(cx, |workspace, cx| {
        workspace.split_pane_at_edge(direction, 0.25, window, cx)
    })
}

fn current_targets(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<Entity<Pane>> {
    cx.update(|window, cx| targets(workspace.read(cx), window, cx))
}

#[test]
fn letters_start_on_the_home_row_then_the_top_row_and_stop_at_nineteen() {
    assert_eq!(letters(0), Vec::<char>::new());
    assert_eq!(letters(3), vec!['a', 's', 'd']);
    assert_eq!(
        letters(19).iter().collect::<String>(),
        "asdfghjklqwertyuiop"
    );
    assert_eq!(letters(40), letters(19));
}

#[gpui::test]
async fn recent_other_item_skips_the_current_item(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let (first, second, older, newer, current) = cx.update(|window, cx| {
        let panes = split_center(&workspace, 2, window, cx);
        let older = add_editor(&workspace, &panes[0], window, cx);
        let newer = add_editor(&workspace, &panes[1], window, cx);
        let current = add_editor(&workspace, &panes[0], window, cx);
        (panes[0].clone(), panes[1].clone(), older, newer, current)
    });
    let chosen = cx.update(|_, cx| recent_other_item(workspace.read(cx), &first, cx));
    let chosen = chosen.expect("another item can be shown");
    assert_ne!(chosen.item_id(), current.entity_id());
    assert_ne!(chosen.item_id(), older.entity_id());
    assert_eq!(chosen.item_id(), newer.entity_id());

    // From the other pane, the most recent item elsewhere is the one just added to the first.
    let from_second = cx.update(|_, cx| recent_other_item(workspace.read(cx), &second, cx));
    assert_eq!(
        from_second.map(|item| item.item_id()),
        Some(current.entity_id())
    );
}

#[gpui::test]
async fn recent_other_item_falls_back_to_the_current_item_then_to_none(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = cx.update(|_, cx| workspace.read(cx).active_pane().clone());
    let none = cx.update(|_, cx| recent_other_item(workspace.read(cx), &pane, cx));
    assert!(none.is_none());
    let only = cx.update(|window, cx| add_editor(&workspace, &pane, window, cx));
    let chosen = cx.update(|_, cx| recent_other_item(workspace.read(cx), &pane, cx));
    assert_eq!(chosen.map(|item| item.item_id()), Some(only.entity_id()));
}

#[gpui::test]
async fn controller_test_and_terminal_are_targets_in_that_order(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let (controller, test, terminal) = cx.update(|window, cx| {
        let panes = split_center(&workspace, 2, window, cx);
        add_editor(&workspace, &panes[0], window, cx);
        add_editor(&workspace, &panes[1], window, cx);
        let terminal_pane = edge_pane(&workspace, SplitDirection::Down, window, cx);
        add_terminal(&workspace, &terminal_pane, window, cx);
        (panes[0].clone(), panes[1].clone(), terminal_pane)
    });
    assert_eq!(
        current_targets(&workspace, cx),
        vec![controller, test, terminal]
    );
}

#[gpui::test]
async fn the_left_edge_comes_first_and_the_bottom_edge_last(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let (left, center, right, bottom) = cx.update(|window, cx| {
        let center = workspace.read(cx).active_pane().clone();
        add_editor(&workspace, &center, window, cx);
        let mut edges = Vec::new();
        // The bottom edge comes last, so it spans the others.
        for direction in [
            SplitDirection::Right,
            SplitDirection::Left,
            SplitDirection::Down,
        ] {
            let pane = edge_pane(&workspace, direction, window, cx);
            add_editor(&workspace, &pane, window, cx);
            edges.push(pane);
        }
        let bottom = edges.pop().unwrap();
        let left = edges.pop().unwrap();
        let right = edges.pop().unwrap();
        (left, center, right, bottom)
    });
    assert_eq!(
        current_targets(&workspace, cx),
        vec![left, center, right, bottom]
    );
}

#[gpui::test]
async fn side_windows_are_skipped(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| bongos_buffers_core::init(cx));
    let (center, sides) = cx.update(|window, cx| {
        let center = workspace.read(cx).active_pane().clone();
        add_editor(&workspace, &center, window, cx);
        // Surfaces shown on their sides, like the project tree and the git panel.
        let sides = [SplitDirection::Left, SplitDirection::Down]
            .map(|direction| add_side_window(&workspace, direction, window, cx).0);
        (center, sides)
    });
    let center_panes = cx.update(|_, cx| workspace.read(cx).center_panes());
    assert_eq!(center_panes.len(), 3);
    for side in &sides {
        assert!(center_panes.contains(side));
        assert!(cx.update(|_, cx| is_side_window(side, cx)));
    }
    assert!(!cx.update(|_, cx| is_side_window(&center, cx)));
    assert_eq!(current_targets(&workspace, cx), vec![center]);
}

/// The real terminal and a Chats session are too heavy to build in this crate's tests, so a
/// display-only terminal and an editor (as a Chats session's prompts pane shows) stand in, each
/// in a dedicated pane along an edge of the center.
#[gpui::test]
async fn a_terminal_and_a_chats_session_with_prompts_along_the_edges_are_targets(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| bongos_buffers_core::init(cx));
    let (terminal, prompts) = cx.update(|window, cx| {
        let terminal = edge_pane(&workspace, SplitDirection::Down, window, cx);
        add_terminal(&workspace, &terminal, window, cx);
        let prompts = edge_pane(&workspace, SplitDirection::Right, window, cx);
        add_editor(&workspace, &prompts, window, cx);
        for pane in [&terminal, &prompts] {
            pane.update(cx, |pane, cx| pane.set_dedicated(true, cx));
        }
        (terminal, prompts)
    });
    let found = current_targets(&workspace, cx);
    assert!(found.contains(&terminal));
    assert!(found.contains(&prompts));
}

#[gpui::test]
async fn a_zoomed_window_still_lists_every_pane(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let panes = cx.update(|window, cx| {
        let panes = split_center(&workspace, 3, window, cx);
        for pane in &panes {
            add_editor(&workspace, pane, window, cx);
        }
        panes
    });
    cx.update(|window, cx| {
        panes[2].update(cx, |pane, cx| pane.zoom_in(&workspace::ZoomIn, window, cx));
    });
    cx.run_until_parked();
    assert!(cx.update(|_, cx| panes[2].read(cx).is_zoomed()));
    assert_eq!(current_targets(&workspace, cx), panes);
}

#[gpui::test]
async fn the_split_actions_read_the_prefix_argument_and_the_others_ignore_it(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        bongos_emacs::init(cx);
        crate::init(cx);
        assert_eq!(READS.len() + IGNORED.len(), 13);
        for name in READS {
            assert!(matches!(meaning(cx, name), Some(Meaning::Reads)), "{name}");
        }
        for name in IGNORED {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::Ignored)),
                "{name}"
            );
        }
    });
}
