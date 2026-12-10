//! Which modifier acts as Meta in the Emacs keymap.

use crate::BaseKeymap;
use crate::MacMetaKey;
use serde_json::{Map, Value};
use std::collections::HashSet;

/// The modifier the keymap's Meta bindings are written with.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MetaModifier {
    Alt,
    Command,
}

/// Command acts as Meta only on macOS, under the Emacs base keymap, when the user chose it.
/// Every other case keeps Alt.
pub fn meta_modifier(macos: bool, base: BaseKeymap, choice: MacMetaKey) -> MetaModifier {
    if macos && base == BaseKeymap::Emacs && choice == MacMetaKey::Command {
        MetaModifier::Command
    } else {
        MetaModifier::Alt
    }
}

/// The modifier `meta` stands for right now: the platform, base keymap and macOS setting.
pub fn effective_meta_modifier(cx: &gpui::App) -> MetaModifier {
    use crate::Settings as _;
    meta_modifier(
        cfg!(target_os = "macos"),
        *BaseKeymap::get_global(cx),
        *MacMetaKey::get_global(cx),
    )
}

const MODIFIERS: [&str; 8] = [
    "ctrl",
    "alt",
    "shift",
    "cmd",
    "super",
    "win",
    "fn",
    "secondary",
];

/// Splits one keystroke into its modifiers and key. The key may itself be `-`
/// (`alt--`) because only known modifier names are taken as prefixes.
fn split_keystroke(keystroke: &str) -> (Vec<&str>, &str) {
    let mut modifiers = Vec::new();
    let mut rest = keystroke;
    'outer: loop {
        for modifier in MODIFIERS {
            if let Some(after) = rest
                .strip_prefix(modifier)
                .and_then(|after| after.strip_prefix('-'))
                && !after.is_empty()
            {
                modifiers.push(modifier);
                rest = after;
                continue 'outer;
            }
        }
        return (modifiers, rest);
    }
}

fn join_keystroke(modifiers: &[&str], key: &str) -> String {
    let mut out = String::new();
    for modifier in modifiers {
        out.push_str(modifier);
        out.push('-');
    }
    out.push_str(key);
    out
}

/// The keystroke with its modifiers in a fixed order, so `cmd-alt-p` and `alt-cmd-p` compare equal.
fn canonical_keystroke(keystroke: &str) -> String {
    let (mut modifiers, key) = split_keystroke(keystroke);
    modifiers.sort_unstable();
    modifiers.dedup();
    join_keystroke(&modifiers, key)
}

/// Whether a keystroke has `alt` and no `cmd`, so `alt_to_cmd` changes it.
fn is_translatable(keystroke: &str) -> bool {
    let (modifiers, _) = split_keystroke(keystroke);
    modifiers.contains(&"alt") && !modifiers.contains(&"cmd")
}

fn alt_to_cmd_keystroke(keystroke: &str) -> String {
    if !is_translatable(keystroke) {
        return keystroke.to_string();
    }
    let (modifiers, key) = split_keystroke(keystroke);
    let modifiers: Vec<&str> = modifiers
        .into_iter()
        .map(|modifier| if modifier == "alt" { "cmd" } else { modifier })
        .collect();
    join_keystroke(&modifiers, key)
}

/// Replaces `alt` with `cmd` in each keystroke of a space separated sequence, leaving
/// keystrokes that already hold `cmd` alone.
pub fn alt_to_cmd(keystrokes: &str) -> String {
    keystrokes
        .split(' ')
        .map(alt_to_cmd_keystroke)
        .collect::<Vec<_>>()
        .join(" ")
}

fn resolve_meta_keystroke(keystroke: &str, word: &str) -> String {
    let mut out = String::new();
    let mut rest = keystroke;
    'outer: loop {
        for modifier in MODIFIERS.iter().copied().chain(["meta"]) {
            if let Some(after) = rest
                .strip_prefix(modifier)
                .and_then(|after| after.strip_prefix('-'))
                && !after.is_empty()
            {
                out.push_str(if modifier == "meta" { word } else { modifier });
                out.push('-');
                rest = after;
                continue 'outer;
            }
        }
        out.push_str(rest);
        return out;
    }
}

/// Replaces the modifier word `meta` with `alt` or `cmd` in each keystroke of a space
/// separated sequence. Only modifier position counts: a key named `meta` is left alone.
pub fn resolve_meta_word(keystrokes: &str, meta: MetaModifier) -> String {
    let word = match meta {
        MetaModifier::Alt => "alt",
        MetaModifier::Command => "cmd",
    };
    keystrokes
        .split(' ')
        .map(|keystroke| resolve_meta_keystroke(keystroke, word))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_translatable_sequence(keystrokes: &str) -> bool {
    keystrokes.split(' ').any(is_translatable)
}

fn sections_of(sections: &[Value]) -> impl Iterator<Item = &Map<String, Value>> {
    sections.iter().filter_map(Value::as_object)
}

/// Rebuilds each section with the bindings `keep` maps to a new key, preserving order.
/// Sections that are not objects pass through; other section fields are copied.
fn map_bindings(
    sections: &[Value],
    mut map: impl FnMut(&str, &Value) -> Option<String>,
) -> Vec<Value> {
    sections
        .iter()
        .map(|section| {
            let Some(object) = section.as_object() else {
                return section.clone();
            };
            let mut out = object.clone();
            if let Some(bindings) = object.get("bindings").and_then(Value::as_object) {
                let mut kept = Map::new();
                for (keystrokes, action) in bindings {
                    if let Some(key) = map(keystrokes, action) {
                        kept.insert(key, action.clone());
                    }
                }
                out.insert("bindings".to_string(), Value::Object(kept));
            }
            Value::Object(out)
        })
        .collect()
}

/// Command chords that keep their macOS action while Command is Meta: no Meta row is
/// translated onto them, and `drop_swallowed` leaves their bindings in place.
pub const MACOS_KEPT_COMMAND_CHORDS: &[&str] = &["cmd-h", "cmd-`"];

/// Named keys that count as printable for `drop_swallowed`. Every other named key (`enter`,
/// `tab`, arrows, `escape` and the rest) is never swallowed.
pub const SWALLOWED_NAMED_KEYS: &[&str] = &["space"];

fn is_kept(keystroke: &str) -> bool {
    let canonical = canonical_keystroke(keystroke);
    MACOS_KEPT_COMMAND_CHORDS
        .iter()
        .any(|kept| canonical_keystroke(kept) == canonical)
}

fn is_reserved(keystroke: &str) -> bool {
    let canonical = canonical_keystroke(keystroke);
    MACOS_RESERVED_CHORDS
        .iter()
        .any(|reserved| canonical_keystroke(reserved.chord) == canonical)
}

/// Whether the `cmd` form of a translatable sequence starts on a kept chord, so the row stays out.
fn lands_on_kept(keystrokes: &str) -> bool {
    alt_to_cmd(keystrokes)
        .split(' ')
        .next()
        .is_some_and(is_kept)
}

/// Applies `alt_to_cmd` to every binding key; action values are untouched. A row whose `cmd`
/// form starts on a kept chord is left out.
pub fn alt_to_cmd_sections(sections: &[Value]) -> Vec<Value> {
    map_bindings(sections, |keystrokes, _| {
        (!(is_translatable_sequence(keystrokes) && lands_on_kept(keystrokes)))
            .then(|| alt_to_cmd(keystrokes))
    })
}

/// Splits a keymap part into its translated rows (bindings with an `alt` keystroke and no
/// `cmd`, already rewritten with `cmd`) and its other rows (unchanged). Take the taken set from
/// the translated rows and apply `drop_taken` to the other rows, so translated rows never
/// drop themselves. A translatable row whose `cmd` form starts on a kept chord is in neither.
pub fn split_translated(sections: &[Value]) -> (Vec<Value>, Vec<Value>) {
    let translated = map_bindings(sections, |keystrokes, _| {
        (is_translatable_sequence(keystrokes) && !lands_on_kept(keystrokes))
            .then(|| alt_to_cmd(keystrokes))
    });
    let others = map_bindings(sections, |keystrokes, _| {
        (!is_translatable_sequence(keystrokes)).then(|| keystrokes.to_string())
    });
    (translated, others)
}

/// The first keystrokes of every binding, across all contexts.
pub fn taken_first_keystrokes(sections: &[Value]) -> HashSet<String> {
    sections_of(sections)
        .filter_map(|section| section.get("bindings")?.as_object())
        .flat_map(|bindings| bindings.keys())
        .filter_map(|keystrokes| keystrokes.split(' ').next())
        .map(canonical_keystroke)
        .collect()
}

/// Drops, in any context, each binding whose first keystroke is in `taken`.
pub fn drop_taken(sections: &[Value], taken: &HashSet<String>) -> Vec<Value> {
    map_bindings(sections, |keystrokes, _| {
        let first = keystrokes.split(' ').next().unwrap_or_default();
        (!taken.contains(&canonical_keystroke(first))).then(|| keystrokes.to_string())
    })
}

fn is_printable_key(key: &str) -> bool {
    key.chars().count() == 1
}

/// Drops bindings whose first keystroke is Option plus a printable key with no `ctrl` or `cmd`.
pub fn drop_option_printables(sections: &[Value]) -> Vec<Value> {
    map_bindings(sections, |keystrokes, _| {
        let first = keystrokes.split(' ').next().unwrap_or_default();
        let (modifiers, key) = split_keystroke(first);
        let printable_option = modifiers.contains(&"alt")
            && !modifiers.contains(&"ctrl")
            && !modifiers.contains(&"cmd")
            && is_printable_key(key);
        (!printable_option).then(|| keystrokes.to_string())
    })
}

/// Drops, in any context, each binding whose first keystroke is Command, optionally with
/// Shift and no other modifier, on a printable key or a key in `SWALLOWED_NAMED_KEYS`, unless a
/// Meta row took it (`taken`), it is kept or macOS reserves it. Under Command as Meta such a
/// chord does nothing instead of running its usual action.
pub fn drop_swallowed(sections: &[Value], taken: &HashSet<String>) -> Vec<Value> {
    map_bindings(sections, |keystrokes, _| {
        let first = keystrokes.split(' ').next().unwrap_or_default();
        (!is_swallowed(first, taken)).then(|| keystrokes.to_string())
    })
}

fn is_swallowed(keystroke: &str, taken: &HashSet<String>) -> bool {
    let (modifiers, key) = split_keystroke(keystroke);
    let command_only = modifiers.contains(&"cmd")
        && modifiers
            .iter()
            .all(|modifier| *modifier == "cmd" || *modifier == "shift");
    command_only
        && (is_printable_key(key) || SWALLOWED_NAMED_KEYS.contains(&key))
        && !taken.contains(&canonical_keystroke(keystroke))
        && !is_kept(keystroke)
        && !is_reserved(keystroke)
}

/// A chord macOS or the system keeps for itself while Command is Meta.
pub struct ReservedChord {
    pub chord: &'static str,
    /// The action the chord would have run in the Emacs keymap, when it has a stand-in.
    pub stand_in_action: Option<&'static str>,
    /// The keys that run that action instead.
    pub stand_in_keys: Option<&'static str>,
}

pub const MACOS_RESERVED_CHORDS: &[ReservedChord] = &[
    ReservedChord {
        chord: "cmd-space",
        stand_in_action: Some("emacs::JustOneSpace"),
        stand_in_keys: Some("ctrl-c space"),
    },
    ReservedChord {
        chord: "cmd-%",
        stand_in_action: Some("query_replace::QueryReplace"),
        stand_in_keys: Some("ctrl-c %"),
    },
    ReservedChord {
        chord: "cmd-tab",
        stand_in_action: None,
        stand_in_keys: None,
    },
    ReservedChord {
        chord: "cmd-shift-tab",
        stand_in_action: None,
        stand_in_keys: None,
    },
    ReservedChord {
        chord: "cmd-#",
        stand_in_action: None,
        stand_in_keys: None,
    },
    ReservedChord {
        chord: "cmd-$",
        stand_in_action: None,
        stand_in_keys: None,
    },
    ReservedChord {
        chord: "ctrl-cmd-q",
        stand_in_action: None,
        stand_in_keys: None,
    },
    ReservedChord {
        chord: "cmd-alt-escape",
        stand_in_action: None,
        stand_in_keys: None,
    },
];

#[cfg(test)]
mod resolve_meta_tests {
    use super::{MetaModifier, resolve_meta_word};
    use gpui::Keystroke;

    #[test]
    fn meta_is_alt_or_cmd() {
        assert_eq!(resolve_meta_word("meta-x", MetaModifier::Alt), "alt-x");
        assert_eq!(resolve_meta_word("meta-x", MetaModifier::Command), "cmd-x");
        assert_eq!(
            resolve_meta_word("ctrl-meta-x meta-y", MetaModifier::Command),
            "ctrl-cmd-x cmd-y"
        );
        assert_eq!(
            resolve_meta_word("ctrl-meta", MetaModifier::Alt),
            "ctrl-meta"
        );
        assert_eq!(resolve_meta_word("meta", MetaModifier::Alt), "meta");
    }

    #[test]
    fn physical_words_pass_through() {
        for meta in [MetaModifier::Alt, MetaModifier::Command] {
            assert_eq!(resolve_meta_word("alt-x", meta), "alt-x");
            assert_eq!(resolve_meta_word("cmd-x", meta), "cmd-x");
        }
    }

    #[test]
    fn unknown_word_still_errors() {
        let resolved = resolve_meta_word("bogus-x", MetaModifier::Alt);
        assert_eq!(resolved, "bogus-x");
        assert!(Keystroke::parse(&resolved).is_err());
    }
}
