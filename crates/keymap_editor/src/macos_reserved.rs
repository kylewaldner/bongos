//! Marks keymap rows whose first keystroke macOS takes before the app sees it.

use settings::{MACOS_RESERVED_CHORDS, MetaModifier};

/// A keystroke with lowercase, sorted, deduplicated modifiers, so `cmd-shift-5` and
/// `Shift-Cmd-5` compare equal. The key may itself be `-` (`cmd--`).
fn canonical_keystroke(keystroke: &str) -> String {
    let lowered = keystroke.to_lowercase();
    let mut modifiers: Vec<&str> = Vec::new();
    let mut rest = lowered.as_str();
    'outer: loop {
        for modifier in [
            "ctrl",
            "alt",
            "shift",
            "cmd",
            "super",
            "win",
            "fn",
            "secondary",
        ] {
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
        break;
    }
    modifiers.sort_unstable();
    modifiers.dedup();
    let mut out = String::new();
    for modifier in modifiers {
        out.push_str(modifier);
        out.push('-');
    }
    out.push_str(rest);
    out
}

/// One keystroke in Emacs notation: `ctrl-c` is `C-c`, `space` is `SPC`.
fn emacs_keystroke(keystroke: &str) -> String {
    let lowered = keystroke.to_lowercase();
    let canonical = canonical_keystroke(&lowered);
    let mut out = String::new();
    let mut rest = canonical.as_str();
    for (name, letter) in [
        ("ctrl", 'C'),
        ("alt", 'M'),
        ("cmd", 'M'),
        ("shift", 'S'),
        ("super", 's'),
    ] {
        if let Some(after) = rest
            .strip_prefix(name)
            .and_then(|after| after.strip_prefix('-'))
            && !after.is_empty()
        {
            out.push(letter);
            out.push('-');
            rest = after;
        }
    }
    match rest {
        "space" => out.push_str("SPC"),
        "enter" => out.push_str("RET"),
        "tab" => out.push_str("TAB"),
        "escape" => out.push_str("ESC"),
        other => out.push_str(other),
    }
    out
}

fn emacs_notation(keys: &str) -> String {
    keys.split(' ')
        .map(emacs_keystroke)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The tooltip for a row whose first keystroke macOS takes, or `None` when the row is not
/// marked. Only marked under Command-as-Meta on macOS.
pub fn reserved_chord_tooltip(
    macos: bool,
    meta: MetaModifier,
    first_keystroke: &str,
) -> Option<String> {
    if !macos || meta != MetaModifier::Command {
        return None;
    }
    let canonical = canonical_keystroke(first_keystroke);
    let reserved = MACOS_RESERVED_CHORDS
        .iter()
        .find(|reserved| canonical_keystroke(reserved.chord) == canonical)?;
    Some(match reserved.stand_in_keys {
        Some(keys) => format!("macOS takes this chord; use {}", emacs_notation(keys)),
        None => "macOS takes this chord".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_meta_space_and_meta_percent_under_command() {
        assert!(reserved_chord_tooltip(true, MetaModifier::Command, "cmd-space").is_some());
        assert!(reserved_chord_tooltip(true, MetaModifier::Command, "cmd-%").is_some());
    }

    #[test]
    fn marks_nothing_under_option_or_off_macos() {
        assert_eq!(
            reserved_chord_tooltip(true, MetaModifier::Alt, "cmd-space"),
            None
        );
        assert_eq!(
            reserved_chord_tooltip(true, MetaModifier::Alt, "cmd-%"),
            None
        );
        assert_eq!(
            reserved_chord_tooltip(false, MetaModifier::Command, "cmd-space"),
            None
        );
        assert_eq!(
            reserved_chord_tooltip(false, MetaModifier::Command, "cmd-%"),
            None
        );
    }

    #[test]
    fn tooltip_for_meta_space_names_the_stand_in() {
        assert_eq!(
            reserved_chord_tooltip(true, MetaModifier::Command, "cmd-space").as_deref(),
            Some("macOS takes this chord; use C-c SPC")
        );
    }
}
