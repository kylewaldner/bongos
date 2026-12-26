//! The project search button follows `status_bar.project_search_button`: shown by default,
//! hidden at once when the setting turns off (no box, gap or divider left behind), written by its
//! "Hide Button" entry, and project search still opens with the button hidden.

use super::SearchButton;
use crate::project_search::ProjectSearchView;
use fs::Fs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, px, size,
};
use project::{FakeFs, Project};
use serde_json::json;
use settings::SettingsStore;
use util::{path, rel_path::rel_path};
use workspace::{
    DeploySearch, HideStatusItem, ItemHandle, MultiWorkspace, StatusGroup, StatusItemView,
    StatusSlot, Workspace,
};

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::init(cx);
    });
}

/// A plain item with a fixed width, for the slots around the button.
struct Neighbor;

impl gpui::Render for Neighbor {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        use gpui::Styled as _;
        gpui::div().w(px(40.)).h(px(16.))
    }
}

impl StatusItemView for Neighbor {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &gpui::App) -> Option<HideStatusItem> {
        None
    }
}

struct Harness {
    fs: std::sync::Arc<FakeFs>,
    workspace: Entity<Workspace>,
    button: Entity<SearchButton>,
}

/// A window with one open file, the search button in its slot, a task item before it and a
/// cursor position item after it.
async fn open(cx: &mut TestAppContext) -> (Harness, &mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree(path!("/dir"), json!({ "one.rs": "const ONE: usize = 1;" }))
        .await;
    cx.update(|cx| <dyn Fs>::set_global(fs.clone(), cx));
    let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
    let worktree_id = project.update(cx, |project, cx| {
        project.worktrees(cx).next().unwrap().read(cx).id()
    });
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.simulate_resize(size(px(2000.), px(600.)));
    workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, rel_path("one.rs")), None, true, window, cx)
        })
        .await
        .unwrap();

    let button = cx.update(|_, cx| cx.new(|_| SearchButton::new()));
    let task = cx.update(|_, cx| cx.new(|_| Neighbor));
    let position = cx.update(|_, cx| cx.new(|_| Neighbor));
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.status_bar().update(cx, |bar, cx| {
            bar.add_item(StatusSlot::Position, position, window, cx);
            bar.add_item(StatusSlot::Search, button.clone(), window, cx);
            bar.add_item(StatusSlot::Task, task, window, cx);
        });
    });
    cx.run_until_parked();
    (
        Harness {
            fs,
            workspace,
            button,
        },
        cx,
    )
}

fn set_project_search_button(value: Option<bool>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings
                    .status_bar
                    .get_or_insert_default()
                    .project_search_button = value;
            });
        });
    });
    cx.run_until_parked();
}

fn is_shown(button: &Entity<SearchButton>, cx: &VisualTestContext) -> bool {
    button.read_with(cx, |button, cx| button.is_shown(cx))
}

fn slot_x(cx: &mut VisualTestContext, slot: StatusSlot) -> Option<f32> {
    let selector = format!("status-slot-{}", slot.name());
    cx.debug_bounds(Box::leak(selector.into_boxed_str()))
        .map(|bounds| f32::from(bounds.origin.x))
}

fn divider(cx: &mut VisualTestContext, left: StatusGroup, right: StatusGroup) -> bool {
    let selector = format!("status-divider-{}-{}", left.name(), right.name());
    cx.debug_bounds(Box::leak(selector.into_boxed_str()))
        .is_some()
}

fn assert_neighbors_in_order(cx: &mut VisualTestContext) {
    let task = slot_x(cx, StatusSlot::Task).expect("the task item is drawn");
    let position = slot_x(cx, StatusSlot::Position).expect("the position item is drawn");
    assert!(task < position, "task at {task}, position at {position}");
}

#[gpui::test]
async fn the_project_search_button_is_shown_when_the_setting_is_unset(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx).await;
    assert!(is_shown(&harness.button, cx));
    assert!(slot_x(cx, StatusSlot::Search).is_some());
}

#[gpui::test]
async fn turning_the_setting_off_hides_the_button_at_once_and_on_brings_it_back(
    cx: &mut TestAppContext,
) {
    let (harness, cx) = open(cx).await;
    let search = slot_x(cx, StatusSlot::Search).expect("the button is drawn");
    let position = slot_x(cx, StatusSlot::Position).unwrap();
    assert!(search < position);
    assert!(divider(cx, StatusGroup::System, StatusGroup::Place));
    assert_neighbors_in_order(cx);

    set_project_search_button(Some(false), cx);
    assert!(!is_shown(&harness.button, cx));
    assert!(slot_x(cx, StatusSlot::Search).is_none());
    // The button was the only system item, so the divider before the place group goes too.
    assert!(!divider(cx, StatusGroup::System, StatusGroup::Place));
    assert_neighbors_in_order(cx);
    let slots = harness.workspace.read_with(cx, |workspace, cx| {
        workspace.status_bar().read(cx).placed_slots()
    });
    assert_eq!(
        slots,
        [StatusSlot::Task, StatusSlot::Search, StatusSlot::Position]
    );

    set_project_search_button(Some(true), cx);
    assert!(is_shown(&harness.button, cx));
    assert_eq!(slot_x(cx, StatusSlot::Search), Some(search));
    assert!(divider(cx, StatusGroup::System, StatusGroup::Place));
    assert_neighbors_in_order(cx);
}

#[gpui::test]
async fn the_hide_entry_writes_the_status_bar_key(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx).await;
    let hide = harness
        .button
        .read_with(cx, |button, cx| button.hide_setting(cx))
        .expect("the button has a hide entry");
    cx.update(|_, cx| hide.apply(cx));
    cx.run_until_parked();

    let text = harness.fs.load(paths::settings_file()).await.unwrap();
    let written =
        <settings::UserSettingsContent as settings::RootUserSettings>::parse_json_with_comments(
            &text,
        )
        .unwrap();
    assert_eq!(
        written
            .content
            .status_bar
            .as_ref()
            .and_then(|status_bar| status_bar.project_search_button),
        Some(false),
        "{text}"
    );
    assert_eq!(
        written
            .content
            .editor
            .search
            .as_ref()
            .and_then(|search| search.button),
        None,
        "{text}"
    );
    assert!(!is_shown(&harness.button, cx));
    assert!(slot_x(cx, StatusSlot::Search).is_none());
}

#[gpui::test]
async fn deploy_search_opens_project_search_with_the_button_hidden(cx: &mut TestAppContext) {
    let (harness, cx) = open(cx).await;
    set_project_search_button(Some(false), cx);
    assert!(!is_shown(&harness.button, cx));

    cx.dispatch_action(DeploySearch::default());
    cx.run_until_parked();
    let opened = harness.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_pane()
            .read(cx)
            .active_item()
            .and_then(|item| item.downcast::<ProjectSearchView>())
            .is_some()
    });
    assert!(opened, "project search opens with the button hidden");
}
