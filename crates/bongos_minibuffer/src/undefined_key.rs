//! Dead-end key sequences under the Emacs base keymap. A sequence that is neither a binding nor
//! the prefix of one says `C-x q is undefined` in the echo area, and `C-g` in a pending sequence
//! says `Quit`, as in Emacs. Either way the sequence is consumed: nothing is replayed to the
//! focused view. In a terminal, which gets its keys as bytes, and under any other base keymap the
//! handler declines and the keys are replayed as before.

use bongos_minibuffer_model::emacs_notation;
use gpui::{App, Keystroke, Window};
use picker::model_keystroke;

use ::settings::Settings as _;

use crate::echo;

/// What the echo area says for a dead-end sequence, or `None` when the keys are replayed.
pub fn undefined_message(
    keystrokes: &[Keystroke],
    in_terminal: bool,
    emacs_base: bool,
) -> Option<String> {
    if !emacs_base || in_terminal {
        return None;
    }
    let last = keystrokes.last()?;
    let modifiers = &last.modifiers;
    if last.key == "g" && modifiers.control && !modifiers.alt && !modifiers.shift {
        return Some("Quit".to_string());
    }
    let keys: Vec<_> = keystrokes.iter().map(model_keystroke).collect();
    Some(format!("{} is undefined", emacs_notation(&keys)))
}

fn on_undefined(keystrokes: &[Keystroke], window: &mut Window, cx: &mut App) -> bool {
    let emacs_base = *::settings::BaseKeymap::get_global(cx) == ::settings::BaseKeymap::Emacs;
    let in_terminal = window
        .context_stack()
        .iter()
        .any(|context| context.contains("Terminal"));
    let Some(text) = undefined_message(keystrokes, in_terminal, emacs_base) else {
        return false;
    };
    echo::message(window, cx, text);
    true
}

/// Registers the handler for dead-end key sequences.
pub fn init_undefined_keys(cx: &mut App) {
    cx.on_undefined_key_sequence(on_undefined).detach();
}
