//! Checks over a built menu bar, for the tests of the menu bar.

use std::collections::HashSet;

use gpui::{App, Menu, MenuItem, Window};

use crate::zed::bongos_tests::{
    REMOVED_ACTIONS, REMOVED_BY_AGENT_UI, REMOVED_BY_ZED_LEFTOVERS, REMOVED_NAMESPACES,
    matching_removed_names,
};

/// Label fragments that mark a leftover of a surface bongos removed.
const REMOVED_LABEL_WORDS: &[&str] = &["Agent", "Assistant", "Collab", "Zed", "Documentation"];

/// The names of the actions available in `window`'s focus chain, for `unhandled`.
#[expect(dead_code, reason = "the checks of later steps call it")]
pub fn available_action_names(window: &Window, cx: &App) -> HashSet<String> {
    window
        .available_actions(cx)
        .iter()
        .map(|action| action.name().to_string())
        .collect()
}

/// Every action entry of `menus` (submenus included) as `(label, action name)`.
fn action_entries(menus: &[Menu]) -> Vec<(String, String)> {
    fn walk(items: &[MenuItem], out: &mut Vec<(String, String)>) {
        for item in items {
            match item {
                MenuItem::Action { name, action, .. } => {
                    out.push((name.to_string(), action.name().to_string()))
                }
                MenuItem::Submenu(menu) => walk(&menu.items, out),
                MenuItem::SystemMenu(_) | MenuItem::Separator => {}
            }
        }
    }
    let mut out = Vec::new();
    for menu in menus {
        walk(&menu.items, &mut out);
    }
    out
}

/// The entries of `menus` whose action no element of the focus chain handles, as
/// "label (action name)". Takes the available names (see `available_action_names`) instead of an
/// `App`, because a bare `App` cannot build the window that owns a focus chain.
pub fn unhandled(menus: &[Menu], available: &HashSet<String>) -> Vec<String> {
    action_entries(menus)
        .into_iter()
        .filter(|(_, name)| !available.contains(name))
        .map(|(label, name)| format!("{label} ({name})"))
        .collect()
}

/// Whether an entry named `label` with action `name` is a removed one, and why.
pub fn removed_reason(label: &str, name: &str) -> Option<String> {
    let namespace = name.rsplit_once("::").map_or("", |(ns, _)| ns);
    if REMOVED_NAMESPACES.contains(&namespace)
        || !matching_removed_names(&[REMOVED_ACTIONS], name).is_empty()
        || !matching_removed_names(REMOVED_BY_ZED_LEFTOVERS, name).is_empty()
        || !matching_removed_names(REMOVED_BY_AGENT_UI, name).is_empty()
    {
        return Some(format!("{label} ({name})"));
    }
    REMOVED_LABEL_WORDS
        .iter()
        .any(|word| label.contains(word))
        .then(|| format!("{label} ({name})"))
}

/// The entries of `menus` that are removed: a removed action name, or a label with one of the
/// removed words.
pub fn removed(menus: &[Menu]) -> Vec<String> {
    action_entries(menus)
        .into_iter()
        .filter_map(|(label, name)| removed_reason(&label, &name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::actions;

    actions!(test_only, [Unhandled, Handled]);

    fn bar(entries: Vec<(&'static str, Box<dyn gpui::Action>)>) -> Vec<Menu> {
        vec![Menu {
            name: "Test".into(),
            disabled: false,
            items: entries
                .into_iter()
                .map(|(label, action)| MenuItem::Action {
                    name: label.into(),
                    action,
                    os_action: None,
                    checked: false,
                    disabled: false,
                })
                .collect(),
        }]
    }

    #[test]
    fn unhandled_names_the_action_nothing_handles() {
        let menus = bar(vec![
            ("Fine", Box::new(Handled)),
            ("Broken", Box::new(Unhandled)),
        ]);
        let available: HashSet<String> = ["test_only::Handled".to_string()].into();
        assert_eq!(
            unhandled(&menus, &available),
            vec!["Broken (test_only::Unhandled)".to_string()]
        );
    }

    #[test]
    fn removed_names_removed_actions_and_words() {
        assert!(!REMOVED_ACTIONS.is_empty());
        let name = REMOVED_ACTIONS[0];
        assert_eq!(
            removed_reason("Anything", name),
            Some(format!("Anything ({name})"))
        );
        let menus = bar(vec![
            ("Open Zed Repo", Box::new(Handled)),
            ("Fine", Box::new(Unhandled)),
        ]);
        assert_eq!(
            removed(&menus),
            vec!["Open Zed Repo (test_only::Handled)".to_string()]
        );
    }
}
