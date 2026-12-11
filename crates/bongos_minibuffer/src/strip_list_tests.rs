//! Tests of the strip's list box: its measures and its shadow.

use gpui::{hsla, point, px};

#[test]
fn strip_list_casts_a_soft_black_shadow_upward() {
    let shadow = picker::strip_list_shadow();
    assert_eq!(shadow.color, hsla(0., 0., 0., 0x40 as f32 / 255.));
    assert_eq!(shadow.offset, point(px(0.), px(-8.)));
    assert_eq!(shadow.blur_radius, px(24.));
    assert_eq!(shadow.spread_radius, px(0.));
    assert!(!shadow.inset);
    assert_eq!(picker::STRIP_LIST_PADDING, px(6.));
    assert_eq!(picker::STRIP_ROW_GAP, px(1.));
}

mod placement {
    use std::sync::Arc;

    use gpui::{
        Bounds, Context, Entity, Focusable as _, IntoElement, Pixels, Render, TestAppContext,
        VisualTestContext, Window, div, prelude::*, px,
    };
    use project::Project;
    use settings::SettingsStore;
    use workspace::{AppState, MultiWorkspace, StatusItemView, Workspace};

    use crate::{Candidate, Session, Source, open};

    const HOST: &str = "test_host";

    /// A status item whose height the test sets.
    struct TallItem {
        height: Pixels,
    }

    impl Render for TallItem {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().h(self.height).w(px(20.))
        }
    }

    impl StatusItemView for TallItem {
        fn set_active_pane_item(
            &mut self,
            _: Option<&dyn workspace::ItemHandle>,
            _: &mut Window,
            _: &mut Context<Self>,
        ) {
        }

        fn hide_setting(&self, _: &gpui::App) -> Option<workspace::HideStatusItem> {
            None
        }
    }

    fn init(cx: &mut TestAppContext, max_rows: usize, status_bar_shown: bool) -> Arc<AppState> {
        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            command_palette_hooks::init(cx);
            editor::init(cx);
            crate::init(cx);
            app_state
        });
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    let minibuffer = content.minibuffer.get_or_insert_default();
                    minibuffer.enabled_for = Some(vec![HOST.into()]);
                    minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
                    minibuffer.max_rows = Some(max_rows);
                    content.status_bar.get_or_insert_default().show = Some(status_bar_shown);
                });
            });
        });
        app_state
    }

    /// A window with no prompt open yet.
    async fn window(
        cx: &mut TestAppContext,
        max_rows: usize,
        status_bar_shown: bool,
    ) -> (Entity<Workspace>, VisualTestContext) {
        let app_state = init(cx, max_rows, status_bar_shown);
        let project = Project::test(app_state.fs.clone(), [], cx).await;
        let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
        let workspace = window
            .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
            .unwrap();
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        workspace.update_in(&mut cx, |workspace, window, cx| {
            window.focus(&workspace.focus_handle(cx), cx);
        });
        cx.run_until_parked();
        (workspace, cx)
    }

    fn prompt(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
        workspace.update_in(cx, |workspace, window, cx| {
            let session = Session::completing_read(HOST, "Pick: ").source(Source::Fixed(
                (0..20)
                    .map(|ix| Candidate::text(format!("item {ix}")))
                    .collect(),
            ));
            open(workspace, session, window, cx);
        });
        cx.run_until_parked();
    }

    fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is drawn"))
    }

    fn center(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Bounds<Pixels> {
        workspace.read_with(cx, |workspace, _| workspace.center_bounds_for_test())
    }

    #[gpui::test]
    async fn minibuffer_strip_list_bottom_edge_is_the_status_bar_top_edge(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window(cx, 5, true).await;
        prompt(&workspace, &mut cx);
        let list = bounds(&mut cx, "minibuffer-list");
        let status_bar = bounds(&mut cx, "status-bar");
        assert!(status_bar.size.height > px(0.));
        assert!(
            (list.bottom() - status_bar.top()).abs() < px(0.5),
            "{list:?} {status_bar:?} {:?}",
            bounds(&mut cx, "minibuffer-strip")
        );
    }

    #[gpui::test]
    async fn minibuffer_strip_list_sits_on_the_strip_without_a_status_bar(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window(cx, 5, false).await;
        prompt(&workspace, &mut cx);
        assert!(cx.debug_bounds("status-bar").is_none());
        let list = bounds(&mut cx, "minibuffer-list");
        let strip = bounds(&mut cx, "minibuffer-strip");
        assert!(
            (list.bottom() - strip.top()).abs() < px(0.5),
            "{list:?} {strip:?}"
        );
    }

    #[gpui::test]
    async fn minibuffer_strip_list_spans_the_window_width(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window(cx, 5, true).await;
        prompt(&workspace, &mut cx);
        let list = bounds(&mut cx, "minibuffer-list");
        let width = cx.update(|window, _| window.viewport_size().width);
        assert!((list.size.width - width).abs() < px(0.5));
        assert!(list.left().abs() < px(0.5));
    }

    #[gpui::test]
    async fn minibuffer_strip_list_leaves_the_pane_bounds_alone(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window(cx, 5, true).await;
        let before = center(&workspace, &mut cx);
        assert!(before.size.height > px(0.));
        prompt(&workspace, &mut cx);
        assert!(cx.debug_bounds("minibuffer-list").is_some());
        assert_eq!(center(&workspace, &mut cx), before);
    }

    #[gpui::test]
    async fn minibuffer_strip_list_shows_at_most_max_rows(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window(cx, 3, true).await;
        prompt(&workspace, &mut cx);
        let rows: Vec<Bounds<Pixels>> = (0..20)
            .filter_map(|ix| {
                let selector: &'static str =
                    Box::leak(format!("picker-item-{ix}").into_boxed_str());
                cx.debug_bounds(selector)
            })
            .collect();
        assert_eq!(rows.len(), 3, "{rows:?}");
        let row_height = rows[0].size.height;
        assert!(row_height > px(0.));
        let list = bounds(&mut cx, "minibuffer-list");
        // Three rows with their gaps, the list's padding on both sides, and the 1 px top border
        // of the strip's `border_t_1`.
        let expected =
            (row_height + picker::STRIP_ROW_GAP) * 3. + picker::STRIP_LIST_PADDING * 2. + px(1.);
        assert!(
            (list.size.height - expected).abs() < px(0.5),
            "{list:?} expected height {expected:?}"
        );
    }

    #[gpui::test]
    async fn minibuffer_strip_prompt_draws_no_modal_container_or_scrim(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window(cx, 5, true).await;
        prompt(&workspace, &mut cx);
        assert!(cx.debug_bounds("minibuffer-list").is_some());
        assert!(cx.debug_bounds("modal-dialog").is_none());
        assert!(cx.debug_bounds("modal-dialog-dim").is_none());
    }

    #[gpui::test]
    async fn minibuffer_strip_list_follows_a_taller_status_bar_without_input(
        cx: &mut TestAppContext,
    ) {
        let (workspace, mut cx) = window(cx, 5, true).await;
        let item = cx.new(|_| TallItem { height: px(10.) });
        workspace.update_in(&mut cx, |workspace, window, cx| {
            workspace.status_bar().update(cx, |status_bar, cx| {
                status_bar.add_left_item(item.clone(), window, cx)
            });
        });
        prompt(&workspace, &mut cx);
        let short = bounds(&mut cx, "status-bar");
        let list = bounds(&mut cx, "minibuffer-list");
        assert!((list.bottom() - short.top()).abs() < px(0.5));

        item.update(&mut cx, |item, cx| {
            item.height = px(80.);
            cx.notify();
        });
        cx.run_until_parked();
        let tall = bounds(&mut cx, "status-bar");
        assert!(tall.size.height > short.size.height + px(20.));
        let list = bounds(&mut cx, "minibuffer-list");
        assert!((list.bottom() - tall.top()).abs() < px(0.5));
    }
}
