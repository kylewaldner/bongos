//! The text of `help: describe mode`.

use std::collections::HashSet;

use bongos_buffers_core::modes::{Mode, ModeKind};
use gpui::{KeyBinding, KeyBindingContextPredicate, KeyContext, KeybindingKeystroke, Keymap};

/// The modes of the buffer being described.
pub struct Described {
    pub major: Mode,
    pub minors: Vec<Mode>,
}

/// The text of the help buffer: the major mode, the minor modes with their descriptions, the
/// bindings active in `stack` whose context names a mode, then the `C-x` commands, each with its
/// key in `keymap`.
pub fn describe_text(described: &Described, keymap: &Keymap, stack: &[KeyContext]) -> String {
    let active = active_bindings(keymap, stack);
    let mut out = String::new();

    out.push_str(&format!("Major mode: {}\n", described.major.name));
    push_description(&mut out, &described.major);
    out.push_str("\nMinor modes:\n");
    if described.minors.is_empty() {
        out.push_str("  (none)\n");
    }
    for minor in &described.minors {
        out.push_str(&format!("  {}\n", minor.name));
        push_description(&mut out, minor);
    }

    for mode in std::iter::once(&described.major).chain(&described.minors) {
        let rows: Vec<&(String, &KeyBinding)> = active
            .iter()
            .filter(|(_, binding)| {
                binding
                    .predicate()
                    .is_some_and(|predicate| names_mode(&predicate, mode))
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        out.push_str(&format!("\nKey bindings of {}:\n", mode.name));
        for (keys, binding) in rows {
            push_row(&mut out, keys, binding);
        }
    }

    out.push_str("\nBuffer and window commands:\n");
    for (keys, binding) in active.iter().filter(|(_, binding)| is_c_x(binding)) {
        push_row(&mut out, keys, binding);
    }
    out
}

fn push_description(out: &mut String, mode: &Mode) {
    if !mode.description.is_empty() {
        out.push_str(&format!("    {}\n", mode.description));
    }
}

fn push_row(out: &mut String, keys: &str, binding: &KeyBinding) {
    out.push_str(&format!("  {keys:<16} {}\n", binding.action().name()));
}

/// The bindings that apply in `stack`, one per key sequence (the one with precedence), sorted
/// by keys. A key sequence whose winner unbinds it has no row.
fn active_bindings<'a>(keymap: &'a Keymap, stack: &[KeyContext]) -> Vec<(String, &'a KeyBinding)> {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    for binding in keymap.bindings().rev() {
        if binding
            .predicate()
            .is_some_and(|predicate| !predicate.eval(stack))
        {
            continue;
        }
        let keys = key_text(binding.keystrokes());
        if !seen.insert(keys.clone()) {
            continue;
        }
        if gpui::is_no_action(binding.action()) || gpui::is_unbind(binding.action()) {
            continue;
        }
        rows.push((keys, binding));
    }
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

fn is_c_x(binding: &KeyBinding) -> bool {
    binding.keystrokes().len() > 1
        && binding.keystrokes().first().is_some_and(|stroke| {
            let stroke = stroke.inner();
            stroke.key == "x" && stroke.modifiers.control && !stroke.modifiers.alt
        })
}

/// Whether `predicate` names the key context of `mode`: `major_mode == <name>` or `minor_<name>`.
fn names_mode(predicate: &KeyBindingContextPredicate, mode: &Mode) -> bool {
    let text = predicate.to_string();
    let tokens: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || "()!&|".contains(c))
        .filter(|token| !token.is_empty())
        .collect();
    match mode.kind {
        ModeKind::Major => tokens.windows(3).any(|window| {
            window[0] == "major_mode" && window[1] == "==" && window[2] == mode.name.as_str()
        }),
        ModeKind::Minor => tokens
            .iter()
            .any(|token| *token == mode.key_context.as_ref()),
    }
}

/// Keystrokes in the Emacs notation: `C-x b`, `M-w`.
fn key_text(keystrokes: &[KeybindingKeystroke]) -> String {
    keystrokes
        .iter()
        .map(|stroke| {
            let stroke = stroke.inner();
            let modifiers = &stroke.modifiers;
            let mut text = String::new();
            if modifiers.control {
                text.push_str("C-");
            }
            if modifiers.alt {
                text.push_str("M-");
            }
            if modifiers.shift {
                text.push_str("S-");
            }
            if modifiers.platform {
                text.push_str("s-");
            }
            if modifiers.function {
                text.push_str("fn-");
            }
            text.push_str(match stroke.key.as_str() {
                "space" => "SPC",
                "enter" => "RET",
                "escape" => "ESC",
                "tab" => "TAB",
                other => other,
            });
            text
        })
        .collect::<Vec<_>>()
        .join(" ")
}
