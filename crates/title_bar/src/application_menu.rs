use gpui::{Action, Entity, FocusHandle, OwnedMenu, OwnedMenuItem, actions};
use settings::Settings;

use schemars::JsonSchema;
use serde::Deserialize;

use smallvec::SmallVec;
use ui::{ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};

use crate::title_bar_settings::TitleBarSettings;

actions!(
    app_menu,
    [
        /// Activates the menu on the right in the client-side application menu.
        ///
        /// Does not apply to platform menu bars (e.g. on macOS).
        ActivateMenuRight,
        /// Activates the menu on the left in the client-side application menu.
        ///
        /// Does not apply to platform menu bars (e.g. on macOS).
        ActivateMenuLeft
    ]
);

/// Opens the named menu in the client-side application menu.
///
/// Does not apply to platform menu bars (e.g. on macOS).
#[derive(Clone, Deserialize, JsonSchema, PartialEq, Default, Action)]
#[action(namespace = app_menu)]
pub struct OpenApplicationMenu(String);

#[cfg(not(target_os = "macos"))]
pub enum ActivateDirection {
    Left,
    Right,
}

#[derive(Clone)]
struct MenuEntry {
    menu: OwnedMenu,
    handle: PopoverMenuHandle<ContextMenu>,
}

pub struct ApplicationMenu {
    entries: SmallVec<[MenuEntry; 8]>,
    pending_menu_open: Option<String>,
}

impl ApplicationMenu {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            entries: Self::entries_for(cx.get_menus().unwrap_or_default(), &[]),
            pending_menu_open: None,
        }
    }

    /// The entries of `menus`, keeping the handle of the entry of the same name in `previous`.
    fn entries_for(menus: Vec<OwnedMenu>, previous: &[MenuEntry]) -> SmallVec<[MenuEntry; 8]> {
        menus
            .into_iter()
            .map(|menu| {
                let handle = previous
                    .iter()
                    .find(|entry| entry.menu.name == menu.name)
                    .map(|entry| entry.handle.clone())
                    .unwrap_or_default();
                MenuEntry { menu, handle }
            })
            .collect()
    }

    /// Takes the menus the platform holds now. Linux notifies no window when the menus are set
    /// again (the command palette filter or the keymap changed), so every render reads them.
    fn refresh_entries(&mut self, cx: &App) {
        if let Some(menus) = cx.get_menus() {
            self.entries = Self::entries_for(menus, &self.entries);
        }
    }

    fn sanitize_menu_items(items: Vec<OwnedMenuItem>) -> Vec<OwnedMenuItem> {
        let mut cleaned = Vec::new();
        let mut last_was_separator = false;

        for item in items {
            match item {
                OwnedMenuItem::Separator => {
                    if !last_was_separator {
                        cleaned.push(item);
                        last_was_separator = true;
                    }
                }
                OwnedMenuItem::Submenu(submenu) => {
                    // Skip empty submenus
                    if !submenu.items.is_empty() {
                        cleaned.push(OwnedMenuItem::Submenu(submenu));
                        last_was_separator = false;
                    }
                }
                item => {
                    cleaned.push(item);
                    last_was_separator = false;
                }
            }
        }

        // Remove trailing separator
        if let Some(OwnedMenuItem::Separator) = cleaned.last() {
            cleaned.pop();
        }

        cleaned
    }

    /// Whether `action` has a handler along the dispatch path of `focused` (the element that had
    /// focus when the popup was built), or a global handler.
    fn action_available(
        action: &dyn Action,
        focused: Option<&FocusHandle>,
        window: &Window,
        cx: &mut App,
    ) -> bool {
        let in_focus_path = match focused {
            Some(focused) => window.is_action_available_in(action, focused),
            None => window.is_action_available(action, cx),
        };
        in_focus_path || cx.is_global_action_available(action)
    }

    /// An action entry, greyed out when its own flag says so or when nothing handles the action.
    /// Nothing is hidden for being unavailable; only the command palette filter hides entries.
    fn action_entry(
        menu: ContextMenu,
        item: OwnedMenuItem,
        focused: Option<&FocusHandle>,
        window: &Window,
        cx: &mut App,
    ) -> ContextMenu {
        match item {
            OwnedMenuItem::Separator => menu.separator(),
            OwnedMenuItem::Action {
                name,
                action,
                checked,
                disabled,
                ..
            } => {
                let disabled = disabled || !Self::action_available(&*action, focused, window, cx);
                menu.action_checked_with_disabled(name, action, checked, disabled)
            }
            // A submenu inside a submenu and a system menu don't make sense in this context.
            OwnedMenuItem::Submenu(_) | OwnedMenuItem::SystemMenu(_) => menu,
        }
    }

    /// The popup of `menu`, as the title bar shows it under the menu's name. An item runs its
    /// action in the element that had focus when the popup was built, and is greyed out when
    /// nothing handles its action there.
    pub fn build_menu_from_items(
        menu: OwnedMenu,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<ContextMenu> {
        ContextMenu::build(window, cx, |popup, window, cx| {
            // Grab current focus handle so menu can shown items in context with the focused element
            let menu_items = menu.items;
            let focused = window.focused(cx);
            let menu = popup.when_some(focused.clone(), |popup, focused| popup.context(focused));
            let sanitized_items = Self::sanitize_menu_items(menu_items);

            sanitized_items
                .into_iter()
                .fold(menu, |menu, item| match item {
                    OwnedMenuItem::Submenu(submenu) => {
                        submenu.items.into_iter().fold(menu, |menu, item| {
                            Self::action_entry(menu, item, focused.as_ref(), window, cx)
                        })
                    }
                    OwnedMenuItem::SystemMenu(_) => {
                        // A system menu doesn't make sense in this context, so ignore it
                        menu
                    }
                    item => Self::action_entry(menu, item, focused.as_ref(), window, cx),
                })
        })
    }

    /// `entry`'s menu as the platform holds it when the popup opens.
    fn current_menu(entry: &MenuEntry, cx: &App) -> OwnedMenu {
        cx.get_menus()
            .and_then(|menus| menus.into_iter().find(|menu| menu.name == entry.menu.name))
            .unwrap_or_else(|| entry.menu.clone())
    }

    fn render_application_menu(&self, entry: &MenuEntry) -> impl IntoElement {
        let handle = entry.handle.clone();

        let menu_name = entry.menu.name.clone();
        let entry = entry.clone();

        // Application menu must have same ids as first menu item in standard menu
        div()
            .id(format!("{}-menu-item", menu_name))
            .occlude()
            .child(
                PopoverMenu::new(format!("{}-menu-popover", menu_name))
                    .menu(move |window, cx| {
                        Self::build_menu_from_items(Self::current_menu(&entry, cx), window, cx)
                            .into()
                    })
                    .trigger_with_tooltip(
                        IconButton::new(
                            SharedString::from(format!("{}-menu-trigger", menu_name)),
                            ui::IconName::Menu,
                        )
                        .style(ButtonStyle::Subtle)
                        .icon_size(IconSize::Small)
                        .aria_label("Application menu"),
                        Tooltip::text("Open Application Menu"),
                    )
                    .with_handle(handle),
            )
    }

    fn render_standard_menu(&self, entry: &MenuEntry) -> impl IntoElement {
        let current_handle = entry.handle.clone();

        let menu_name = entry.menu.name.clone();
        let entry = entry.clone();

        let all_handles: Vec<_> = self
            .entries
            .iter()
            .map(|entry| entry.handle.clone())
            .collect();

        div()
            .id(format!("{}-menu-item", menu_name))
            .occlude()
            .child(
                PopoverMenu::new(format!("{}-menu-popover", menu_name))
                    .menu(move |window, cx| {
                        Self::build_menu_from_items(Self::current_menu(&entry, cx), window, cx)
                            .into()
                    })
                    .trigger(
                        Button::new(
                            SharedString::from(format!("{}-menu-trigger", menu_name)),
                            menu_name,
                        )
                        .style(ButtonStyle::Subtle)
                        .label_size(LabelSize::Small),
                    )
                    .with_handle(current_handle.clone()),
            )
            .on_hover(move |hover_enter, window, cx| {
                if *hover_enter && !current_handle.is_deployed() {
                    all_handles.iter().for_each(|h| h.hide(cx));

                    // We need to defer this so that this menu handle can take focus from the previous menu
                    let handle = current_handle.clone();
                    window.defer(cx, move |window, cx| handle.show(window, cx));
                }
            })
    }

    #[cfg(not(target_os = "macos"))]
    pub fn open_menu(
        &mut self,
        action: &OpenApplicationMenu,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.pending_menu_open = Some(action.0.clone());
    }

    #[cfg(not(target_os = "macos"))]
    pub fn navigate_menus_in_direction(
        &mut self,
        direction: ActivateDirection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current_index = self
            .entries
            .iter()
            .position(|entry| entry.handle.is_deployed());
        let Some(current_index) = current_index else {
            return;
        };

        let next_index = match direction {
            ActivateDirection::Left => {
                if current_index == 0 {
                    self.entries.len() - 1
                } else {
                    current_index - 1
                }
            }
            ActivateDirection::Right => {
                if current_index == self.entries.len() - 1 {
                    0
                } else {
                    current_index + 1
                }
            }
        };

        self.entries[current_index].handle.hide(cx);

        // We need to defer this so that this menu handle can take focus from the previous menu
        let next_handle = self.entries[next_index].handle.clone();
        cx.defer_in(window, move |_, window, cx| next_handle.show(window, cx));
    }

    pub fn all_menus_shown(&self, cx: &mut Context<Self>) -> bool {
        show_menus(cx)
            || self.entries.iter().any(|entry| entry.handle.is_deployed())
            || self.pending_menu_open.is_some()
    }
}

pub(crate) fn show_menus(cx: &mut App) -> bool {
    TitleBarSettings::get_global(cx).show_menus
        && (cfg!(not(target_os = "macos")) || option_env!("ZED_USE_CROSS_PLATFORM_MENU").is_some())
}

impl Render for ApplicationMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_entries(cx);
        let all_menus_shown = self.all_menus_shown(cx);

        if let Some(pending_menu_open) = self.pending_menu_open.take()
            && let Some(entry) = self
                .entries
                .iter()
                .find(|entry| entry.menu.name == pending_menu_open && !entry.handle.is_deployed())
        {
            let handle_to_show = entry.handle.clone();
            let handles_to_hide: Vec<_> = self
                .entries
                .iter()
                .filter(|e| e.menu.name != pending_menu_open && e.handle.is_deployed())
                .map(|e| e.handle.clone())
                .collect();

            if handles_to_hide.is_empty() {
                // We need to wait for the next frame to show all menus first,
                // before we can handle show/hide operations
                window.on_next_frame(move |window, cx| {
                    handles_to_hide.iter().for_each(|handle| handle.hide(cx));
                    window.defer(cx, move |window, cx| handle_to_show.show(window, cx));
                });
            } else {
                // Since menus are already shown, we can directly handle show/hide operations
                handles_to_hide.iter().for_each(|handle| handle.hide(cx));
                cx.defer_in(window, move |_, window, cx| handle_to_show.show(window, cx));
            }
        }

        div()
            .key_context("ApplicationMenu")
            .flex()
            .flex_row()
            .gap_x_1()
            .when(!all_menus_shown && !self.entries.is_empty(), |this| {
                this.child(self.render_application_menu(&self.entries[0]))
            })
            .when(all_menus_shown, |this| {
                this.children(
                    self.entries
                        .iter()
                        .map(|entry| self.render_standard_menu(entry)),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    actions!(application_menu_test, [Handled, Unhandled]);

    /// Two focusable children: the first handles `Handled`, the second handles nothing.
    struct Host {
        handling: FocusHandle,
        bare: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .child(
                    div()
                        .id("handling")
                        .track_focus(&self.handling)
                        .on_action(|_: &Handled, _, _| {}),
                )
                .child(div().id("bare").track_focus(&self.bare))
        }
    }

    fn host(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        cx.add_window_view(|_, cx| Host {
            handling: cx.focus_handle(),
            bare: cx.focus_handle(),
        })
    }

    /// Builds a popup holding one entry for `action` with the focus on `focus`, and reports
    /// whether the entry is listed and whether it can be selected (is not greyed out).
    fn entry_state(
        cx: &mut VisualTestContext,
        focus: &FocusHandle,
        action: Box<dyn Action>,
        static_disabled: bool,
    ) -> (bool, bool) {
        cx.update(|window, cx| window.focus(focus, cx));
        let menu = OwnedMenu {
            name: "Test".into(),
            items: vec![OwnedMenuItem::Action {
                name: "Entry".into(),
                action,
                os_action: None,
                checked: false,
                disabled: static_disabled,
            }],
            disabled: false,
        };
        let popup =
            cx.update(|window, cx| ApplicationMenu::build_menu_from_items(menu, window, cx));
        popup.update_in(cx, |popup, window, cx| {
            let listed = popup.entry_labels().len() == 1;
            (listed, popup.select_last(window, cx).is_some())
        })
    }

    #[gpui::test]
    fn an_entry_is_enabled_only_where_the_focused_element_handles_its_action(
        cx: &mut TestAppContext,
    ) {
        let (host, cx) = host(cx);
        let (handling, bare) =
            host.read_with(cx, |host, _| (host.handling.clone(), host.bare.clone()));
        assert_eq!(
            entry_state(cx, &handling, Box::new(Handled), false),
            (true, true)
        );
        assert_eq!(
            entry_state(cx, &bare, Box::new(Handled), false),
            (true, false)
        );
        // The static flag still greys out an entry that is available.
        assert_eq!(
            entry_state(cx, &handling, Box::new(Handled), true),
            (true, false)
        );
    }

    #[gpui::test]
    fn an_entry_nobody_handles_is_kept_and_greyed_out(cx: &mut TestAppContext) {
        let (host, cx) = host(cx);
        let handling = host.read_with(cx, |host, _| host.handling.clone());
        assert_eq!(
            entry_state(cx, &handling, Box::new(Unhandled), false),
            (true, false)
        );
    }

    #[gpui::test]
    fn an_entry_a_global_handler_runs_is_enabled(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.on_action(|_: &Unhandled, _| {});
        });
        let (host, cx) = host(cx);
        let bare = host.read_with(cx, |host, _| host.bare.clone());
        assert_eq!(
            entry_state(cx, &bare, Box::new(Unhandled), false),
            (true, true)
        );
    }

    /// The settings and theme a render of the bar reads.
    fn init_render(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
        });
    }

    fn bar(entries: &[(&'static str, &[&'static str])]) -> Vec<gpui::Menu> {
        entries
            .iter()
            .map(|(name, labels)| gpui::Menu {
                name: (*name).into(),
                items: labels
                    .iter()
                    .map(|label| gpui::MenuItem::action(*label, Handled))
                    .collect(),
                disabled: false,
            })
            .collect()
    }

    fn entry_names(menu: &Entity<ApplicationMenu>, cx: &mut VisualTestContext) -> Vec<String> {
        menu.read_with(cx, |menu, _| {
            menu.entries
                .iter()
                .map(|entry| entry.menu.name.to_string())
                .collect()
        })
    }

    fn popup_labels(
        menu: &Entity<ApplicationMenu>,
        name: &str,
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        let entry = menu.read_with(cx, |menu, _| {
            menu.entries
                .iter()
                .find(|entry| entry.menu.name == name)
                .cloned()
                .expect("the menu is in the bar")
        });
        let popup = cx.update(|window, cx| {
            let menu = ApplicationMenu::current_menu(&entry, cx);
            ApplicationMenu::build_menu_from_items(menu, window, cx)
        });
        popup.read_with(cx, |popup, _| {
            popup
                .entry_labels()
                .into_iter()
                .map(|label| label.to_string())
                .collect()
        })
    }

    #[gpui::test]
    fn a_window_opened_before_the_menus_changed_lists_the_new_menus(cx: &mut TestAppContext) {
        init_render(cx);
        cx.update(|cx| cx.set_menus(bar(&[("File", &["Open", "Save"]), ("Edit", &["Undo"])])));
        let (menu, cx) = cx.add_window_view(|window, cx| ApplicationMenu::new(window, cx));
        assert_eq!(entry_names(&menu, cx), ["File", "Edit"]);
        assert_eq!(popup_labels(&menu, "File", cx), ["Open", "Save"]);

        // A namespace is hidden: Edit is gone and File lost an entry.
        cx.update(|_, cx| cx.set_menus(bar(&[("File", &["Open"])])));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(entry_names(&menu, cx), ["File"]);
        assert_eq!(popup_labels(&menu, "File", cx), ["Open"]);

        // Shown again: both menus are back.
        cx.update(|_, cx| cx.set_menus(bar(&[("File", &["Open", "Save"]), ("Edit", &["Undo"])])));
        cx.update(|window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(entry_names(&menu, cx), ["File", "Edit"]);
        assert_eq!(popup_labels(&menu, "File", cx), ["Open", "Save"]);
    }

    /// Hosts the bar the way the title bar does: the navigation actions reach it from above.
    struct Bar {
        menu: Entity<ApplicationMenu>,
    }

    impl Render for Bar {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let menu = self.menu.clone();
            let left = self.menu.clone();
            div()
                .on_action(move |_: &ActivateMenuRight, window, cx| {
                    menu.update(cx, |menu, cx| {
                        menu.navigate_menus_in_direction(ActivateDirection::Right, window, cx)
                    });
                })
                .on_action(move |_: &ActivateMenuLeft, window, cx| {
                    left.update(cx, |menu, cx| {
                        menu.navigate_menus_in_direction(ActivateDirection::Left, window, cx)
                    });
                })
                .child(self.menu.clone())
        }
    }

    /// Runs the frames a popup needs to be drawn and to take focus.
    fn settle(cx: &mut VisualTestContext) {
        let window = cx.windows()[0];
        for _ in 0..3 {
            cx.update(|window, _| window.refresh());
            cx.test_window(window).simulate_frame();
            cx.run_until_parked();
        }
    }

    #[gpui::test]
    fn right_and_left_in_an_open_popup_move_to_the_adjacent_menu(cx: &mut TestAppContext) {
        init_render(cx);
        cx.update(|cx| {
            cx.set_menus(bar(&[
                ("File", &["Open"]),
                ("Edit", &["Undo"]),
                ("View", &["Zoom"]),
            ]));
            // The default keymap: the popup's own arrows rank above the bar's.
            cx.bind_keys([
                gpui::KeyBinding::new("right", menu::SelectChild, Some("menu")),
                gpui::KeyBinding::new("left", menu::SelectParent, Some("menu")),
                gpui::KeyBinding::new("right", ActivateMenuRight, Some("ApplicationMenu")),
                gpui::KeyBinding::new("left", ActivateMenuLeft, Some("ApplicationMenu")),
            ]);
        });
        let (bar_view, cx) = cx.add_window_view(|window, cx| {
            let menu = cx.new(|cx| ApplicationMenu::new(window, cx));
            Bar { menu }
        });
        let menu = bar_view.read_with(cx, |bar, _| bar.menu.clone());
        let deployed = |cx: &mut VisualTestContext| -> Vec<bool> {
            menu.read_with(cx, |menu, _| {
                menu.entries
                    .iter()
                    .map(|entry| entry.handle.is_deployed())
                    .collect()
            })
        };

        cx.update(|window, _| window.activate_window());
        let file = menu.read_with(cx, |menu, _| menu.entries[0].handle.clone());
        cx.update(|window, cx| file.show(window, cx));
        settle(cx);
        assert_eq!(deployed(cx), [true, false, false]);

        cx.simulate_keystrokes("right");
        settle(cx);
        assert_eq!(deployed(cx), [false, true, false]);

        cx.simulate_keystrokes("left");
        settle(cx);
        assert_eq!(deployed(cx), [true, false, false]);

        cx.simulate_keystrokes("left");
        settle(cx);
        assert_eq!(deployed(cx), [false, false, true]);
    }

    #[gpui::test]
    fn a_popup_built_from_a_stale_entry_reads_the_current_menu(cx: &mut TestAppContext) {
        init_render(cx);
        cx.update(|cx| cx.set_menus(bar(&[("File", &["Open", "Save"])])));
        let (menu, cx) = cx.add_window_view(|window, cx| ApplicationMenu::new(window, cx));
        // The entries are not refreshed: only the popup reads the menus again.
        cx.update(|_, cx| cx.set_menus(bar(&[("File", &["Save"])])));
        assert_eq!(popup_labels(&menu, "File", cx), ["Save"]);
    }
}
