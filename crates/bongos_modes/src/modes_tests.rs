//! Tests of the mode indicator and `help: describe mode`.

use bongos_buffers_core::{
    live,
    modes::{Mode, ModeKind, apply},
};
use bongos_buffers_model::ModeName;
use gpui::{
    AnyWindowHandle, App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, KeyBinding, KeyContext, Keymap, Render, SharedString,
    TestAppContext, Window, actions,
};
use project::{FakeFs, Project};
use settings::SettingsStore;
use theme::LoadThemes;
use workspace::{AppState, Workspace, item::Item};

use crate::{
    Described, HELP_BUFFER_NAME, HELP_MODE, ModeIndicator, describe_mode, describe_text,
    help_view_of,
};

actions!(
    modes_test,
    [
        Quit,
        Other,
        Minor,
        SwitchBuffer,
        SplitWindow,
        FindFileOtherWindow
    ]
);

/// A tab with the modes the test gives it.
struct ModedView {
    focus_handle: FocusHandle,
    major: &'static str,
    minors: Vec<&'static str>,
}

impl EventEmitter<()> for ModedView {}

impl Focusable for ModedView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ModedView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl Item for ModedView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.major.into()
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(self.major))
    }

    fn minor_modes(&self, _: &App) -> Vec<ModeName> {
        self.minors
            .iter()
            .map(|name| ModeName::new(*name))
            .collect()
    }
}

fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        AppState::test(cx);
        theme_settings::init(LoadThemes::JustBase, cx);
        editor::init(cx);
        bongos_buffers_core::init(cx);
        crate::init(cx);
    });
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

async fn open_window(cx: &mut TestAppContext) -> (AnyWindowHandle, Entity<Workspace>) {
    let fs = FakeFs::new(cx.executor());
    let project = Project::test(fs, None, cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project, window, cx));
    let workspace = window.root(cx).expect("the window holds a workspace");
    (window.into(), workspace)
}

fn add_view(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    major: &'static str,
    minors: &[&'static str],
    cx: &mut TestAppContext,
) {
    let minors = minors.to_vec();
    cx.update_window(window, |_, window, cx| {
        let view = cx.new(|cx| ModedView {
            focus_handle: cx.focus_handle(),
            major,
            minors,
        });
        workspace.update(cx, |workspace, cx| {
            workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx)
        });
    })
    .expect("the window is open");
    cx.run_until_parked();
}

fn add_indicator(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) -> Entity<ModeIndicator> {
    let indicator = cx
        .update_window(window, |_, window, cx| {
            let indicator = cx.new(ModeIndicator::new);
            let status_bar = workspace.read(cx).status_bar().clone();
            status_bar.update(cx, |status_bar, cx| {
                status_bar.add_right_item(indicator.clone(), window, cx)
            });
            indicator
        })
        .expect("the window is open");
    cx.run_until_parked();
    indicator
}

fn indicator_text(indicator: &Entity<ModeIndicator>, cx: &mut TestAppContext) -> Option<String> {
    cx.update(|cx| indicator.read(cx).text(cx).map(|text| text.to_string()))
}

fn run_describe_mode(
    workspace: &Entity<Workspace>,
    window: AnyWindowHandle,
    cx: &mut TestAppContext,
) {
    cx.update_window(window, |_, window, cx| describe_mode(workspace, window, cx))
        .expect("the window is open");
    cx.run_until_parked();
}

fn stack(major: &str, minors: &[&str]) -> Vec<KeyContext> {
    let minors: Vec<ModeName> = minors.iter().map(|name| ModeName::new(*name)).collect();
    let mut context = KeyContext::default();
    apply(&mut context, &ModeName::new(major), &minors);
    vec![context]
}

fn described() -> Described {
    Described {
        major: Mode::new(
            ModeName::new("help-mode"),
            ModeKind::Major,
            "Shows help text.",
        ),
        minors: vec![Mode::new(
            ModeName::new("auto-save"),
            ModeKind::Minor,
            "Saves the buffer on a timer.",
        )],
    }
}

#[gpui::test]
async fn indicator_shows_the_active_items_modes_and_follows_focus(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    let (window, workspace) = open_window(cx).await;
    let indicator = add_indicator(&workspace, window, cx);
    add_view(
        &workspace,
        window,
        "rust-mode",
        &["auto-save", "flycheck"],
        cx,
    );
    assert_eq!(
        indicator_text(&indicator, cx).as_deref(),
        Some("rust-mode (auto-save flycheck)")
    );

    add_view(&workspace, window, "text-mode", &[], cx);
    assert_eq!(indicator_text(&indicator, cx).as_deref(), Some("text-mode"));

    cx.update_window(window, |_, window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        pane.update(cx, |pane, cx| pane.activate_item(0, true, true, window, cx));
    })
    .expect("the window is open");
    cx.run_until_parked();
    assert_eq!(
        indicator_text(&indicator, cx).as_deref(),
        Some("rust-mode (auto-save flycheck)")
    );
}

#[gpui::test]
async fn with_the_default_settings_the_indicator_shows(cx: &mut TestAppContext) {
    init_test(cx);
    let (window, workspace) = open_window(cx).await;
    let indicator = add_indicator(&workspace, window, cx);
    add_view(&workspace, window, "rust-mode", &["auto-save"], cx);
    assert_eq!(
        indicator_text(&indicator, cx).as_deref(),
        Some("rust-mode (auto-save)")
    );
}

#[gpui::test]
async fn indicator_renders_nothing_while_buffers_are_off(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, false);
    let (window, workspace) = open_window(cx).await;
    let indicator = add_indicator(&workspace, window, cx);
    add_view(&workspace, window, "rust-mode", &["auto-save"], cx);
    assert_eq!(indicator_text(&indicator, cx), None);

    set_enabled(cx, true);
    assert!(indicator_text(&indicator, cx).is_some());
}

#[gpui::test]
fn describe_mode_lists_its_mode_rows_and_omits_other_modes(cx: &mut TestAppContext) {
    let mut keymap = Keymap::default();
    keymap.add_bindings([
        KeyBinding::new("q", Quit, Some("major_mode == help-mode")),
        KeyBinding::new("z", Other, Some("major_mode == other-mode")),
        KeyBinding::new("m", Minor, Some("minor_auto-save")),
    ]);
    cx.update(|_| {
        let text = describe_text(&described(), &keymap, &stack("help-mode", &["auto-save"]));
        assert!(text.contains("Major mode: help-mode"), "{text}");
        assert!(text.contains("Saves the buffer on a timer."), "{text}");
        let quit = text
            .lines()
            .find(|line| line.trim_start().starts_with("q "))
            .expect(&text);
        assert!(quit.ends_with("modes_test::Quit"), "{text}");
        assert!(text.contains("modes_test::Minor"), "{text}");
        assert!(!text.contains("modes_test::Other"), "{text}");
    });
}

#[gpui::test]
fn describe_mode_lists_the_c_x_commands_with_their_keys(cx: &mut TestAppContext) {
    let mut keymap = Keymap::default();
    keymap.add_bindings([
        KeyBinding::new("ctrl-x b", SwitchBuffer, None),
        KeyBinding::new("ctrl-x 2", SplitWindow, None),
        KeyBinding::new("ctrl-x 4 ctrl-f", FindFileOtherWindow, None),
        KeyBinding::new("ctrl-x o", Other, Some("major_mode == other-mode")),
    ]);
    cx.update(|_| {
        let text = describe_text(&described(), &keymap, &stack("help-mode", &[]));
        let row = |keys: &str| {
            text.lines()
                .find(|line| line.trim_start().starts_with(keys))
                .unwrap_or_else(|| panic!("no row for {keys}: {text}"))
        };
        assert!(row("C-x b").ends_with("modes_test::SwitchBuffer"), "{text}");
        assert!(row("C-x 2").ends_with("modes_test::SplitWindow"), "{text}");
        assert!(
            row("C-x 4 C-f").ends_with("modes_test::FindFileOtherWindow"),
            "{text}"
        );
        assert!(!text.contains("C-x o"), "{text}");
    });
}

#[gpui::test]
async fn describing_a_mode_twice_reuses_one_help_buffer(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    let (window, workspace) = open_window(cx).await;
    add_view(&workspace, window, "rust-mode", &["auto-save"], cx);

    run_describe_mode(&workspace, window, cx);
    let (first, text) = cx.update(|cx| {
        let item = workspace
            .read(cx)
            .active_item(cx)
            .expect("the help view is active");
        let view = help_view_of(&*item, cx).expect("the active item is the help view");
        (item.item_id(), view.read(cx).text(cx))
    });
    assert!(text.contains("Major mode: rust-mode"), "{text}");

    run_describe_mode(&workspace, window, cx);
    cx.update(|cx| {
        let helps = live::list(cx)
            .into_iter()
            .filter(|row| row.name == HELP_BUFFER_NAME)
            .count();
        assert_eq!(helps, 1);
        let pane = workspace.read(cx).active_pane().read(cx);
        assert_eq!(pane.items_len(), 2);
        let item = pane.active_item().expect("the help view is active");
        assert_eq!(item.item_id(), first);
        let view = help_view_of(&*item, cx).expect("the active item is the help view");
        assert!(view.read(cx).text(cx).contains("Major mode: help-mode"));
    });
}

#[gpui::test]
async fn the_help_buffer_is_read_only(cx: &mut TestAppContext) {
    init_test(cx);
    set_enabled(cx, true);
    let (window, workspace) = open_window(cx).await;
    add_view(&workspace, window, "rust-mode", &[], cx);
    run_describe_mode(&workspace, window, cx);

    let (editor, before) = cx.update(|cx| {
        let item = workspace
            .read(cx)
            .active_item(cx)
            .expect("the help view is active");
        assert_eq!(item.major_mode(cx).as_str(), HELP_MODE);
        let view = help_view_of(&*item, cx).expect("the active item is the help view");
        let editor = view.read(cx).editor().clone();
        assert!(editor.read(cx).read_only(cx));
        let before = view.read(cx).text(cx);
        (editor, before)
    });
    cx.update_window(window, |_, window, cx| {
        editor.update(cx, |editor, cx| editor.insert("typed", window, cx))
    })
    .expect("the window is open");
    cx.run_until_parked();
    let after = cx.update(|cx| editor.read(cx).text(cx));
    assert_eq!(before, after);
}
