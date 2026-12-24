//! The canonical rows of the Work panel in a window: badges and dots drawn at their sizes, the
//! selection band, the marks dump, and the badge colors following the theme.

use bongos_work_model::commands::default_todos;
use bongos_work_model::{Edge, Extra, Kind, ResultKind, TaskFile, TaskResult, UnblockPoint};
use bongos_work_model::{layout, serialize_task};
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, px};
use settings::{SettingsStore, ThemeName, ThemeSelection};
use theme::ThemeRegistry;
use ui::{ActiveTheme as _, BadgeKind, BadgeStyle, LIST_ROW_HEIGHT};

use crate::command_tests::{Harness, harness};
use crate::panel::WorkPanel;
use crate::panel_tests::{lines, next_row, open_panel, press};
use crate::store_tests::write;

const LIGHT_THEME: &str = include_str!("../../../assets/themes/inner-light/inner-light.json");
const DARK_THEME: &str = include_str!("../../../assets/themes/true-dark/true-dark.json");

fn leaf_file(id: &str, goal: &str) -> TaskFile {
    let mut file = TaskFile::new(goal, Kind::PrShip);
    file.id = id.to_string();
    file.todos = default_todos(Kind::PrShip);
    file
}

/// The project of `command_tests::seed` with two more leaves: `gamma` (`l5`) waits for `backfill`
/// to merge, and `review` (`l6`) has a pull request, number 941, as its result.
async fn add_marked_leaves(harness: &Harness, cx: &mut VisualTestContext) {
    let mut gamma = leaf_file("l5", "Gamma");
    gamma.after.push(Edge {
        task: "backfill".to_string(),
        unblock: UnblockPoint::Merged,
        extra: Extra::new(),
    });
    write(
        &layout::task_file(&harness.task_dir(&["gamma"])),
        &serialize_task(&gamma).unwrap(),
    );
    let mut review = leaf_file("l6", "Review");
    review.result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: Some("https://github.com/o/r/pull/941".to_string()),
        state: None,
        urls: Vec::new(),
        extra: Extra::new(),
    });
    write(
        &layout::task_file(&harness.task_dir(&["review"])),
        &serialize_task(&review).unwrap(),
    );
    crate::command_tests::wait_until(cx, "the store to see both leaves", |cx| {
        let tree = harness.tree(cx);
        tree.task_by_id("l5").is_some() && tree.task_by_id("l6").is_some()
    })
    .await;
}

/// The panel one level into the project, with a row selected.
async fn marked_panel(harness: &Harness, cx: &mut VisualTestContext) -> Entity<WorkPanel> {
    add_marked_leaves(harness, cx).await;
    let panel = open_panel(harness, cx).await;
    press(cx, menu::Confirm);
    next_row(cx);
    panel
}

fn bounds_height(cx: &mut VisualTestContext, selector: &'static str) -> gpui::Pixels {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
        .size
        .height
}

#[gpui::test]
async fn badges_are_drawn_17_px_tall(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let _panel = marked_panel(&harness, cx).await;
    assert_eq!(bounds_height(cx, "badge-blocked"), px(17.));
    assert_eq!(bounds_height(cx, "badge-941"), px(17.));
}

#[gpui::test]
async fn the_selection_band_is_28_px_tall(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let panel = marked_panel(&harness, cx).await;
    // The selected row is the title line the view text marks with `>`; its index is the index of
    // the line, which names the list item.
    let text = panel.read_with(cx, |panel, _| panel.view_text());
    let index = text
        .lines()
        .skip(1)
        .position(|line| line.starts_with('>'))
        .expect("a row is selected");
    // `debug_bounds` wants a `'static` name; a test may leak one.
    let selector: &'static str =
        Box::leak(format!("LIST-ITEM-INNER-work-line-{index}").into_boxed_str());
    let band = bounds_height(cx, selector);
    assert_eq!(band, LIST_ROW_HEIGHT);
    assert_eq!(band, px(28.));
}

#[gpui::test]
async fn the_marks_dump_lists_the_marks_of_each_row(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    let panel = marked_panel(&harness, cx).await;
    let marks = panel.read_with(cx, |panel, _| panel.marks_text());
    assert_eq!(
        marks,
        "Backfill | dot ring | - | progress -\n\
         Phase | dot - | - | progress 0/2\n\
         Gamma | dot ring | blocked | progress -\n\
         Review | dot ring | 941 | progress -\n",
        "{:?}",
        lines(&panel, cx)
    );
}

fn use_theme(name: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.theme.theme = Some(ThemeSelection::Static(ThemeName(name.into())));
            });
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| assert_eq!(cx.theme().name.as_ref(), name, "the theme is active"));
}

#[gpui::test]
async fn badge_colors_follow_the_theme_switched_live(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    cx.update(|_, cx| {
        for themes in [LIGHT_THEME, DARK_THEME] {
            theme_settings::load_user_theme(&ThemeRegistry::global(cx), themes.as_bytes())
                .expect("the themes load");
        }
    });
    let _panel = marked_panel(&harness, cx).await;
    let mut colors = Vec::new();
    for name in ["The Inner Light", "True Dark"] {
        use_theme(name, cx);
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(
            bounds_height(cx, "badge-blocked"),
            px(17.),
            "the badge is drawn again under {name}"
        );
        let style = cx.update(|_, cx| BadgeStyle::of(BadgeKind::Blocked, cx));
        assert_eq!(style.text, cx.update(|_, cx| cx.theme().status().error));
        colors.push(style.text);
    }
    assert_ne!(
        colors[0], colors[1],
        "the two themes color the badge differently"
    );
}
