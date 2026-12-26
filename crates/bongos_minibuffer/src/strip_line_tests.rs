//! Tests of the strip's line: its height, the order and place of the input line's items, the
//! colors and fonts of the echo area and the input line, and the hints.

use std::sync::Arc;

use gpui::{
    AppContext as _, BorrowAppContext as _, Bounds, Entity, FocusHandle, KeyBinding, Pixels,
    Styled as _, TestAppContext, VisualTestContext, px,
};
use project::Project;
use settings::{SettingsStore, ThemeName, ThemeSelection};
use theme::{ActiveTheme as _, ThemeRegistry};
use ui::{Color, prelude::*};
use workspace::item::Item;
use workspace::{AppState, MinibufferMessageKind, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::strip::{PENDING_KEY_COLOR, StripColors, echo_color};
use crate::{Candidate, Session, SessionHandle, SessionView, Source, error, message, open};

const HOST: &str = "test_host";

const LIGHT_THEME: &str = include_str!("../../../assets/themes/inner-light/inner-light.json");
const DARK_THEME: &str = include_str!("../../../assets/themes/true-dark/true-dark.json");

/// A pane item that draws a probe the tests can measure, to see where the pane's bounds are.
struct PaneProbe {
    focus_handle: FocusHandle,
}

impl Render for PaneProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .track_focus(&self.focus_handle)
            .debug_selector(|| "pane-probe".to_string())
    }
}

impl gpui::Focusable for PaneProbe {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui::EventEmitter<()> for PaneProbe {}

impl Item for PaneProbe {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &gpui::App) -> SharedString {
        "probe".into()
    }
}

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        crate::init(cx);
        let registry = ThemeRegistry::global(cx);
        for themes in [LIGHT_THEME, DARK_THEME] {
            theme_settings::load_user_theme(&registry, themes.as_bytes()).expect("the themes load");
        }
        cx.bind_keys([
            KeyBinding::new("enter", minibuffer::Confirm, Some("Picker")),
            KeyBinding::new("alt-o", minibuffer::Actions, Some("Picker")),
        ]);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![HOST.into(), crate::MESSAGES.into()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    app_state
}

async fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let app_state = init(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        let probe = cx.new(|cx| PaneProbe {
            focus_handle: cx.focus_handle(),
        });
        workspace.add_item_to_active_pane(Box::new(probe), None, true, window, cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn session() -> Session {
    Session::completing_read(HOST, "Pick: ")
        .source(Source::Fixed(
            ["alpha", "beta", "gamma"]
                .into_iter()
                .map(Candidate::text)
                .collect(),
        ))
        .hint(minibuffer::Confirm, "run")
        .hint(minibuffer::Actions, "actions")
}

fn open_session(
    workspace: &Entity<Workspace>,
    cx: &mut VisualTestContext,
    session: Session,
) -> SessionHandle {
    let handle = workspace.update_in(cx, |workspace, window, cx| {
        open(workspace, session, window, cx)
    });
    cx.run_until_parked();
    handle
}

/// Draws the probe again: the pane caches its item's paint, which would carry the old bounds.
fn redraw_probe(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    let probe = workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<PaneProbe>(cx)
            .expect("the probe is the active item")
    });
    probe.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is drawn"))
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

#[test]
fn strip_line_is_34_px_tall_with_12_px_hints() {
    assert_eq!(picker::STRIP_HEIGHT, px(34.));
    assert_eq!(picker::STRIP_HINT_TEXT_SIZE, px(12.));
}

#[gpui::test]
async fn strip_is_34_px_closed_and_open_and_never_moves_a_pane(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    let closed = bounds(cx, "pane-probe");
    assert_eq!(bounds(cx, "minibuffer-strip").size.height, px(34.));

    open_session(&workspace, cx, session());
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.modal_layer().read(cx).bottom_modal().is_some()
    }));
    assert_eq!(bounds(cx, "minibuffer-strip").size.height, px(34.));
    redraw_probe(&workspace, cx);
    assert_eq!(bounds(cx, "pane-probe"), closed, "opening moves no pane");

    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    assert!(workspace.read_with(cx, |workspace, cx| {
        workspace.modal_layer().read(cx).bottom_modal().is_none()
    }));
    assert_eq!(bounds(cx, "minibuffer-strip").size.height, px(34.));
    redraw_probe(&workspace, cx);
    assert_eq!(bounds(cx, "pane-probe"), closed, "closing moves no pane");
}

#[gpui::test]
async fn echo_message_error_and_pending_key_colors_come_from_the_theme(cx: &mut TestAppContext) {
    let (_workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    cx.update(|window, cx| message(window, cx, "saved"));
    cx.run_until_parked();
    assert!(
        cx.debug_bounds("echo-text").is_some(),
        "the message is drawn"
    );
    cx.update(|window, cx| error(window, cx, "no such file"));
    cx.run_until_parked();
    assert!(cx.debug_bounds("echo-text").is_some(), "the error is drawn");
    assert!(cx.debug_bounds("minibuffer-echo-area").is_some());

    cx.update(|_, cx| {
        let colors = cx.theme().colors();
        let status = cx.theme().status();
        assert_eq!(
            echo_color(MinibufferMessageKind::Message).color(cx),
            colors.text_placeholder
        );
        assert_eq!(
            echo_color(MinibufferMessageKind::Error).color(cx),
            status.error
        );
        assert_eq!(PENDING_KEY_COLOR, Color::Default);
        assert_eq!(PENDING_KEY_COLOR.color(cx), colors.text);
    });
}

#[gpui::test]
async fn input_line_items_run_count_prompt_editor_hints_with_hints_16_px_from_the_edge(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    open_session(&workspace, cx, session());

    let strip = bounds(cx, "minibuffer-strip");
    let count = bounds(cx, "minibuffer-count");
    let prompt = bounds(cx, "minibuffer-prompt");
    let editor = bounds(cx, "minibuffer-editor");
    let hints = bounds(cx, "minibuffer-hints");
    assert!(count.right() <= prompt.left(), "count, then prompt");
    assert!(prompt.right() <= editor.left(), "prompt, then editor");
    assert!(editor.right() <= hints.left(), "editor, then hints");
    assert_eq!(count.left(), strip.left() + px(16.), "16 px of padding");
    assert_eq!(hints.right(), strip.right() - px(16.), "hints end 16 px in");
    assert_eq!(prompt.left() - count.right(), px(10.), "10 px gap");
    assert!(cx.debug_bounds("minibuffer-status").is_none(), "no status");
}

#[gpui::test]
async fn a_status_is_drawn_once_between_the_editor_and_the_hints(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    let handle = open_session(&workspace, cx, session());
    cx.update(|_, cx| handle.set_status("no such file", cx));
    cx.run_until_parked();

    let strip = bounds(cx, "minibuffer-strip");
    let input = bounds(cx, "minibuffer-input");
    let editor = bounds(cx, "minibuffer-editor");
    let status = bounds(cx, "minibuffer-status");
    let hints = bounds(cx, "minibuffer-hints");
    assert!(editor.right() <= status.left(), "editor, then status");
    assert!(status.right() <= hints.left(), "status, then hints");
    assert_eq!(input.left(), strip.left());
    assert_eq!(
        input.size.width, strip.size.width,
        "the input spans the strip"
    );
    // A second copy of the status below the line would make the strip taller.
    assert_eq!(strip.size.height, px(34.));
    assert!(strip.contains(&status.origin));

    cx.update(|_, cx| handle.set_status("", cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("minibuffer-status").is_none(), "cleared");
}

#[gpui::test]
async fn the_count_uses_the_buffer_font(cx: &mut TestAppContext) {
    let (_workspace, mut cx) = window(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.theme.buffer_font_family =
                    Some(settings::FontFamilyName("Buffer Test".into()));
                content.theme.ui_font_family = Some(settings::FontFamilyName("Ui Test".into()));
            });
        });
    });
    cx.run_until_parked();
    cx.update(|_, cx| {
        let buffer = theme::theme_settings(cx).buffer_font(cx).family.clone();
        let ui = theme::theme_settings(cx).ui_font(cx).family.clone();
        assert_ne!(buffer, ui, "the fonts differ, so the check is not vacuous");
        let mut count = picker::strip_count("1/3".into(), cx);
        assert_eq!(count.style().text.font_family, Some(buffer));
    });
}

#[gpui::test]
async fn hints_read_keys_then_label_joined_with_a_middle_dot(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    open_session(&workspace, cx, session());
    let view = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx)
        })
        .expect("a session is open");
    let hints = view.update_in(cx, |view, window, cx| {
        let (_, hints) = view.picker.read(cx).minibuffer_count_and_hints(window, cx);
        hints
    });
    assert_eq!(hints, ["Enter run", "M-o actions"]);
    assert_eq!(
        picker::strip_hints_text(&hints).as_ref(),
        "Enter run \u{b7} M-o actions"
    );
    assert!(cx.debug_bounds("minibuffer-hints").is_some());
}

#[gpui::test]
async fn the_line_background_is_the_editor_background_in_two_themes(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    open_session(&workspace, cx, session());
    let mut seen = Vec::new();
    for name in ["The Inner Light", "True Dark"] {
        use_theme(name, cx);
        let (strip, editor_background, border) = cx.update(|_, cx| {
            let colors = cx.theme().colors();
            (StripColors::of(cx), colors.editor_background, colors.border)
        });
        assert_eq!(strip.background, editor_background, "{name}: background");
        assert_eq!(strip.border, border, "{name}: border");
        assert!(cx.debug_bounds("minibuffer-strip").is_some());
        seen.push(editor_background);
    }
    assert_ne!(seen[0], seen[1], "the themes differ");
}

#[gpui::test]
async fn a_string_prompt_shows_no_count_and_a_candidate_prompt_does(cx: &mut TestAppContext) {
    let (workspace, mut cx) = window(cx).await;
    let cx = &mut cx;
    open_session(&workspace, cx, Session::string(HOST, "Goto line: "));
    assert!(cx.debug_bounds("minibuffer-count").is_none(), "no count");
    let view = workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx)
        })
        .expect("a session is open");
    let count = view.update_in(cx, |view, window, cx| {
        view.picker
            .read(cx)
            .minibuffer_count_and_hints(window, cx)
            .0
    });
    assert_eq!(count, None);

    cx.dispatch_action(minibuffer::Cancel);
    cx.run_until_parked();
    open_session(&workspace, cx, session());
    assert!(cx.debug_bounds("minibuffer-count").is_some(), "a count");
}
