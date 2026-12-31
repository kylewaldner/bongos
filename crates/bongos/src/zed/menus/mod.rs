//! The application menu bar as a table: one file per menu, each returning a `MenuSpec`, and
//! `build` turning the specs into the gpui menus.

mod app;
#[cfg(test)]
mod bar_tests;
#[cfg(test)]
mod binding_tests;
mod chat;
#[cfg(test)]
mod chat_tests;
#[cfg(test)]
pub(crate) mod checks;
mod edit;
#[cfg(test)]
mod edit_tests;
mod file;
mod go;
mod help;
mod notes;
#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod registration_tests;
mod view;
mod window;
mod work;
#[cfg(test)]
mod work_tests;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, App, Menu, MenuItem, OsAction, SystemMenuType};

/// The platform the bar is built for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuPlatform {
    Linux,
    MacOs,
}

impl MenuPlatform {
    /// macOS on macOS, Linux everywhere else (Windows included).
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            MenuPlatform::MacOs
        } else {
            MenuPlatform::Linux
        }
    }
}

/// One menu of the bar.
pub struct MenuSpec {
    pub name: &'static str,
    pub entries: Vec<Entry>,
}

impl MenuSpec {
    pub fn new(name: &'static str, entries: Vec<Entry>) -> Self {
        Self { name, entries }
    }

    /// A menu with no entries; `build` drops it.
    #[cfg(test)]
    pub fn empty(name: &'static str) -> Self {
        Self::new(name, Vec::new())
    }
}

/// One entry of a menu.
pub enum Entry {
    Action {
        label: &'static str,
        action: Box<dyn Action>,
        os: Option<OsAction>,
    },
    Separator,
    Submenu(MenuSpec),
    /// A submenu the operating system fills in, such as Services on macOS.
    SystemMenu(&'static str, SystemMenuType),
}

impl Entry {
    pub fn action(label: &'static str, action: impl Action) -> Self {
        Entry::Action {
            label,
            action: Box::new(action),
            os: None,
        }
    }

    pub fn os_action(label: &'static str, action: impl Action, os: OsAction) -> Self {
        Entry::Action {
            label,
            action: Box::new(action),
            os: Some(os),
        }
    }
}

/// Builds the bar and hands it to the platform. Every change that can alter the bar (a keymap
/// reload, a palette filter change) goes through here.
pub(crate) fn set_menus(cx: &mut App) {
    let menus = super::app_menus(cx);
    #[cfg(test)]
    binding_tests::record(&menus, cx);
    cx.set_menus(menus);
}

/// Sets the bar again each time the command palette filter changes, so the bar never shows an
/// action the palette hides.
pub(crate) fn init(cx: &mut App) {
    CommandPaletteFilter::observe(cx, set_menus).detach();
}

/// The menus of the bar, in the order they appear.
pub fn build(platform: MenuPlatform, cx: &mut App) -> Vec<Menu> {
    let specs = vec![
        app::menu(platform, cx),
        file::menu(platform, cx),
        edit::menu(platform, cx),
        view::menu(platform, cx),
        go::menu(platform, cx),
        work::menu(platform, cx),
        chat::menu(platform, cx),
        notes::menu(platform, cx),
        window::menu(platform, cx),
        help::menu(platform, cx),
    ];
    // The palette's own test decides; a bare app has no filter and hides nothing.
    build_filtered(specs, CommandPaletteFilter::try_global(cx))
}

/// `build_specs` after dropping the action entries `filter` hides.
pub(crate) fn build_filtered(
    mut specs: Vec<MenuSpec>,
    filter: Option<&CommandPaletteFilter>,
) -> Vec<Menu> {
    if let Some(filter) = filter {
        for spec in &mut specs {
            drop_hidden(spec, &|action| filter.is_hidden(action));
        }
    }
    build_specs(specs)
}

/// Removes the action entries `hidden` rejects, inside submenus too. A menu left with no action
/// entry is dropped later by `build_specs`.
fn drop_hidden(spec: &mut MenuSpec, hidden: &dyn Fn(&dyn Action) -> bool) {
    spec.entries.retain_mut(|entry| match entry {
        Entry::Action { action, .. } => !hidden(action.as_ref()),
        Entry::Submenu(inner) => {
            drop_hidden(inner, hidden);
            true
        }
        Entry::Separator | Entry::SystemMenu(..) => true,
    });
}

/// Turns specs into menus: drops leading, trailing and doubled separators (inside submenus too)
/// and every menu left with no action entry.
pub(crate) fn build_specs(specs: Vec<MenuSpec>) -> Vec<Menu> {
    specs.into_iter().filter(has_action).map(to_menu).collect()
}

fn has_action(spec: &MenuSpec) -> bool {
    spec.entries.iter().any(|entry| match entry {
        Entry::Action { .. } | Entry::SystemMenu(..) => true,
        Entry::Submenu(inner) => has_action(inner),
        Entry::Separator => false,
    })
}

fn to_menu(spec: MenuSpec) -> Menu {
    let mut items: Vec<MenuItem> = Vec::new();
    let mut pending_separator = false;
    for entry in spec.entries {
        let item = match entry {
            Entry::Separator => {
                pending_separator = !items.is_empty();
                continue;
            }
            Entry::Action { label, action, os } => MenuItem::Action {
                name: label.into(),
                action,
                os_action: os,
                checked: false,
                disabled: false,
            },
            Entry::Submenu(inner) => {
                if !has_action(&inner) {
                    continue;
                }
                MenuItem::submenu(to_menu(inner))
            }
            Entry::SystemMenu(name, menu_type) => MenuItem::os_submenu(name, menu_type),
        };
        if pending_separator {
            items.push(MenuItem::separator());
            pending_separator = false;
        }
        items.push(item);
    }
    Menu {
        name: spec.name.into(),
        disabled: false,
        items,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, actions};

    actions!(test_only, [Marker]);

    fn flat(prefix: &str, items: &[MenuItem], out: &mut Vec<String>) {
        for item in items {
            match item {
                MenuItem::Action { name, action, .. } => {
                    out.push(format!("{prefix}/{name}={}", action.name()))
                }
                MenuItem::Submenu(menu) => {
                    flat(&format!("{prefix}/{}", menu.name), &menu.items, out)
                }
                MenuItem::SystemMenu(menu) => out.push(format!("{prefix}/{}=system", menu.name)),
                MenuItem::Separator => {}
            }
        }
    }

    fn shape(items: &[MenuItem]) -> String {
        items
            .iter()
            .map(|item| match item {
                MenuItem::Separator => "-".to_string(),
                MenuItem::Action { name, .. } => name.to_string(),
                MenuItem::Submenu(menu) => format!("[{}]", shape(&menu.items)),
                MenuItem::SystemMenu(menu) => menu.name.to_string(),
            })
            .collect::<Vec<_>>()
            .join(",")
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn the_built_bar_is_todays_bar(cx: &mut TestAppContext) {
        let menus = cx.update(|cx| build(MenuPlatform::current(), cx));
        let mut lines = Vec::new();
        for menu in &menus {
            flat(&menu.name, &menu.items, &mut lines);
        }
        let expected: Vec<&str> = include_str!("bar_linux.txt").lines().collect();
        assert_eq!(lines, expected);
    }

    #[test]
    fn empty_menus_and_stray_separators_are_dropped() {
        let specs = vec![
            MenuSpec::empty("Empty"),
            MenuSpec::new("OnlySeparators", vec![Entry::Separator, Entry::Separator]),
            MenuSpec::new(
                "Kept",
                vec![
                    Entry::Separator,
                    Entry::action("One", Marker),
                    Entry::Separator,
                    Entry::Separator,
                    Entry::Submenu(MenuSpec::new(
                        "Inner",
                        vec![
                            Entry::Separator,
                            Entry::action("Two", Marker),
                            Entry::Separator,
                            Entry::Separator,
                            Entry::action("Three", Marker),
                            Entry::Separator,
                        ],
                    )),
                    Entry::Submenu(MenuSpec::new("EmptyInner", vec![Entry::Separator])),
                    Entry::Separator,
                ],
            ),
        ];
        let menus = build_specs(specs);
        assert_eq!(menus.len(), 1);
        assert_eq!(menus[0].name.as_ref(), "Kept");
        assert_eq!(shape(&menus[0].items), "One,-,[Two,-,Three]");
    }
}
