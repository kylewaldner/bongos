//! Which shortcut a menu item shows: the one keystroke it is bound to, or a hint when the action
//! is bound only to a multi-keystroke chord.

use crate::{KeyBinding, KeyContext, Keystroke};
use std::sync::OnceLock;

/// What a menu item shows for its action's shortcut.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuShortcut {
    /// A single keystroke, shown as the item's key equivalent.
    Key(Keystroke),
    /// A multi-keystroke chord, written in Mac symbols, for the item title.
    Hint(String),
    /// The action has no binding.
    None,
}

/// The fixed `Workspace > Pane > Editor` context menus are resolved against.
pub fn default_menu_context() -> &'static [KeyContext] {
    static DEFAULT_CONTEXT: OnceLock<Vec<KeyContext>> = OnceLock::new();
    DEFAULT_CONTEXT.get_or_init(|| {
        let mut workspace_context = KeyContext::new_with_defaults();
        workspace_context.add("Workspace");
        let mut pane_context = KeyContext::new_with_defaults();
        pane_context.add("Pane");
        let mut editor_context = KeyContext::new_with_defaults();
        editor_context.add("Editor");

        pane_context.extend(&editor_context);
        workspace_context.extend(&pane_context);
        vec![workspace_context]
    })
}

/// Chooses the shortcut for a menu item from the bindings of one action, in load order. Earlier
/// bindings win, unlike typical display precedence (see zed-industries/zed#23621): the first
/// binding whose context is empty or matches `context`, else the first binding in any context.
pub fn menu_shortcut<'a>(
    bindings: impl IntoIterator<Item = &'a KeyBinding>,
    context: &[KeyContext],
) -> MenuShortcut {
    let mut first = None;
    let mut chosen = None;
    for binding in bindings {
        first.get_or_insert(binding);
        if binding
            .predicate()
            .is_none_or(|predicate| predicate.eval(context))
        {
            chosen = Some(binding);
            break;
        }
    }
    let Some(binding) = chosen.or(first) else {
        return MenuShortcut::None;
    };
    match binding.keystrokes() {
        [] => MenuShortcut::None,
        [single] => MenuShortcut::Key(single.inner().clone()),
        many => MenuShortcut::Hint(
            many.iter()
                .map(|keystroke| mac_symbols(keystroke.inner()))
                .collect::<Vec<_>>()
                .join(" "),
        ),
    }
}

fn mac_symbols(keystroke: &Keystroke) -> String {
    let modifiers = &keystroke.modifiers;
    let mut out = String::new();
    if modifiers.control {
        out.push('⌃');
    }
    if modifiers.alt {
        out.push('⌥');
    }
    if modifiers.shift {
        out.push('⇧');
    }
    if modifiers.platform {
        out.push('⌘');
    }
    match keystroke.key.as_str() {
        "space" => out.push_str("Space"),
        "enter" => out.push_str("Enter"),
        "escape" => out.push_str("Esc"),
        "tab" => out.push_str("Tab"),
        "backspace" => out.push_str("Backspace"),
        "delete" => out.push_str("Delete"),
        "up" => out.push('↑'),
        "down" => out.push('↓'),
        "left" => out.push('←'),
        "right" => out.push('→'),
        key => out.push_str(&key.to_uppercase()),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(keys: &str) -> KeyBinding {
        KeyBinding::new(keys, crate::NoAction, None)
    }

    #[test]
    fn a_single_keystroke_is_a_key_equivalent() {
        let bindings = [binding("cmd-q")];
        match menu_shortcut(&bindings, default_menu_context()) {
            MenuShortcut::Key(keystroke) => {
                assert!(keystroke.modifiers.platform);
                assert_eq!(keystroke.key, "q");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_chord_is_a_hint_in_mac_symbols() {
        let bindings = [binding("ctrl-x ctrl-c"), binding("alt-shift-space")];
        assert_eq!(
            menu_shortcut(&bindings, default_menu_context()),
            MenuShortcut::Hint("⌃X ⌃C".into())
        );
        assert_eq!(
            menu_shortcut(&bindings[1..], default_menu_context()),
            MenuShortcut::Key(Keystroke::parse("alt-shift-space").unwrap())
        );
        assert_eq!(
            menu_shortcut(&[binding("cmd-k escape")], default_menu_context()),
            MenuShortcut::Hint("⌘K Esc".into())
        );
    }

    #[test]
    fn no_binding_is_none() {
        assert_eq!(
            menu_shortcut(&[], default_menu_context()),
            MenuShortcut::None
        );
    }
}
