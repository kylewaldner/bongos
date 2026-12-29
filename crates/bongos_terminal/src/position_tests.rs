//! Tests of where a new shell terminal is placed, over display-only terminals.

use ::terminal::terminal_settings::TerminalSettings;
use bongos_minibuffer::SessionView;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::{Settings as _, SettingsStore, TerminalPosition};
use terminal_view::terminals;
use workspace::{AppState, Member, MultiWorkspace, SplitDirection, Workspace};

use crate::position::{
    BOTTOM_HEIGHT_SHARE, COLUMN_WIDTH_SHARE, FULL_WIDTH_SHARE, Placement, ordered_positions,
};
use crate::{open_shell_terminal, open_shell_terminal_placed};

struct World {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

async fn setup(cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_buffers_core::init(cx);
        bongos_minibuffer::init(cx);
        terminal_view::init(cx);
        terminals::use_display_only_terminals(cx);
        params
    });
    let project = Project::test(params.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window has a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    World { workspace, cx }
}

fn set_position(world: &mut World, position: TerminalPosition) {
    world.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.terminal.get_or_insert_default().default_position = Some(position);
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![crate::MINIBUFFER_NAME.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
}

/// Splits the active pane of the (single pane) center once, so a test starts from a known shape.
fn split_active(world: &mut World, direction: SplitDirection) {
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            let active = workspace.active_pane().clone();
            workspace.split_pane(active, direction, window, cx);
        });
}

fn open(world: &mut World, placement: Placement) {
    world.cx.update(|window, cx| {
        let directory = std::env::temp_dir();
        match placement {
            Placement::Setting => open_shell_terminal(directory, None, window, cx),
            Placement::Ask => open_shell_terminal_placed(directory, None, placement, window, cx),
        }
    });
    world.cx.run_until_parked();
}

/// The center's tree: `T` for a pane holding the terminal, `P` for an empty one, `H(..)` and
/// `V(..)` for a horizontal and a vertical axis.
fn shape(world: &World, cx: &VisualTestContext) -> String {
    fn describe(member: &Member, cx: &VisualTestContext) -> String {
        match member {
            Member::Pane(pane) => {
                let held = pane.read_with(cx, |pane, _| pane.items_len());
                (if held > 0 { "T" } else { "P" }).to_string()
            }
            Member::Axis(axis) => {
                let letter = match axis.axis {
                    gpui::Axis::Horizontal => "H",
                    gpui::Axis::Vertical => "V",
                };
                let members: Vec<String> = axis
                    .members
                    .iter()
                    .map(|member| describe(member, cx))
                    .collect();
                format!("{letter}({})", members.join(","))
            }
        }
    }
    world.workspace.read_with(cx, |workspace, _| {
        describe(&workspace.center_group().root, cx)
    })
}

/// The flexes of the center's root axis.
fn root_flexes(world: &World, cx: &VisualTestContext) -> Vec<f32> {
    world
        .workspace
        .read_with(cx, |workspace, _| match &workspace.center_group().root {
            Member::Axis(axis) => axis.flexes.lock().clone(),
            Member::Pane(_) => panic!("the center is a single pane"),
        })
}

fn assert_flexes(actual: &[f32], expected: &[f32]) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{actual:?} against {expected:?}"
    );
    for (actual, expected) in actual.iter().zip(expected) {
        assert!(
            (actual - expected).abs() < 0.001,
            "{actual:?} against {expected:?}"
        );
    }
}

/// The flexes of an axis of `count` members whose member `index` has `share` of it.
fn flexes_with_share(count: usize, index: usize, share: f32) -> Vec<f32> {
    let others = (1. - share) * count as f32 / (count - 1) as f32;
    let mut flexes = vec![others; count];
    flexes[index] = share * count as f32;
    flexes
}

#[gpui::test]
async fn bottom_splits_the_active_pane_down(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    set_position(&mut world, TerminalPosition::Bottom);
    open(&mut world, Placement::Setting);
    assert_eq!(shape(&world, &world.cx), "V(P,T)");
    assert_flexes(
        &root_flexes(&world, &world.cx),
        &flexes_with_share(2, 1, BOTTOM_HEIGHT_SHARE),
    );
}

#[gpui::test]
async fn right_side_column_joins_the_outermost_axis_on_the_right(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    set_position(&mut world, TerminalPosition::RightSideColumn);
    split_active(&mut world, SplitDirection::Right);
    open(&mut world, Placement::Setting);
    assert_eq!(shape(&world, &world.cx), "H(P,P,T)");
    assert_flexes(
        &root_flexes(&world, &world.cx),
        &flexes_with_share(3, 2, COLUMN_WIDTH_SHARE),
    );
}

#[gpui::test]
async fn left_side_column_splits_the_active_pane_when_the_root_is_vertical(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    set_position(&mut world, TerminalPosition::LeftSideColumn);
    split_active(&mut world, SplitDirection::Down);
    open(&mut world, Placement::Setting);
    assert_eq!(shape(&world, &world.cx), "V(P,H(T,P))");
    let nested = world.workspace.read_with(&world.cx, |workspace, _| {
        match &workspace.center_group().root {
            Member::Axis(axis) => match &axis.members[1] {
                Member::Axis(nested) => nested.flexes.lock().clone(),
                Member::Pane(_) => panic!("the first member is an axis"),
            },
            Member::Pane(_) => panic!("the center is a single pane"),
        }
    });
    assert_flexes(&nested, &flexes_with_share(2, 0, COLUMN_WIDTH_SHARE));
    assert_flexes(&root_flexes(&world, &world.cx), &[1., 1.]);
}

#[gpui::test]
async fn right_side_full_takes_the_whole_height_on_the_right(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    set_position(&mut world, TerminalPosition::RightSideFull);
    split_active(&mut world, SplitDirection::Down);
    open(&mut world, Placement::Setting);
    assert_eq!(shape(&world, &world.cx), "H(V(P,P),T)");
    assert_flexes(
        &root_flexes(&world, &world.cx),
        &flexes_with_share(2, 1, FULL_WIDTH_SHARE),
    );
}

#[gpui::test]
async fn left_side_full_takes_the_whole_height_on_the_left(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    set_position(&mut world, TerminalPosition::LeftSideFull);
    split_active(&mut world, SplitDirection::Down);
    open(&mut world, Placement::Setting);
    assert_eq!(shape(&world, &world.cx), "H(T,V(P,P))");
    assert_flexes(
        &root_flexes(&world, &world.cx),
        &flexes_with_share(2, 0, FULL_WIDTH_SHARE),
    );
}

#[gpui::test]
async fn full_screen_shows_in_the_active_pane_and_zooms_it(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    set_position(&mut world, TerminalPosition::FullScreen);
    open(&mut world, Placement::Setting);
    assert_eq!(shape(&world, &world.cx), "T");
    world.workspace.read_with(&world.cx, |workspace, cx| {
        let panes = workspace.center_panes();
        assert_eq!(panes.len(), 1);
        assert!(panes[0].read(cx).is_zoomed());
        assert!(workspace.zoomed_item().is_some());
    });
}

#[gpui::test]
async fn a_prefix_argument_asks_for_the_position_and_keeps_the_setting(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    set_position(&mut world, TerminalPosition::RightSideColumn);
    assert_eq!(
        ordered_positions(TerminalPosition::LeftSideFull)[0],
        TerminalPosition::LeftSideFull,
        "the setting's value is offered first"
    );
    assert_eq!(ordered_positions(TerminalPosition::LeftSideFull).len(), 6);

    open(&mut world, Placement::Ask);
    assert_eq!(
        shape(&world, &world.cx),
        "P",
        "nothing opens before the answer"
    );

    world.workspace.read_with(&world.cx, |workspace, cx| {
        assert!(
            workspace.active_modal::<SessionView>(cx).is_some(),
            "the prompt is open"
        );
    });
    world.cx.simulate_input("bottom");
    world.cx.dispatch_action(zed_actions::minibuffer::Confirm);
    world.cx.run_until_parked();

    assert_eq!(shape(&world, &world.cx), "V(P,T)", "the answer places it");
    world.cx.update(|_, cx| {
        assert_eq!(
            TerminalSettings::get_global(cx).default_position,
            TerminalPosition::RightSideColumn,
            "the setting is unchanged"
        );
    });
}
