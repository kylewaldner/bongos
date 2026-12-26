//! The tools that send input to a window: `attach_press_keys` and `attach_type_text`.
//!
//! Every input goes through [`with_agent_input`], which marks the window agent-driven and holds an
//! [`AgentInput`] scope over the whole outermost window update, so whatever the input causes,
//! synchronously, in the effects flushed when the update ends, or later in a spawned task, builds
//! a refused [`bongos_work_model::PersonAtKeyboard`].

use bongos_attach_model::{AttachPressKeysInput, AttachTypeTextInput};
use bongos_mcp_model::text_content;
use bongos_work_model::AgentInput;
use gpui::{AnyWindowHandle, App, AppContext as _, AsyncApp, Keystroke, Modifiers, Task, Window};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::server::{AttachServer, ToolOutcome};

/// The answer when the target window is not open (or closed during a call).
pub const WINDOW_NOT_FOUND: &str = "window not found";

/// The window `id` names (a `WindowId` as `u64`), or by default the active window, else the
/// first one.
pub fn resolve_window(id: Option<u64>, cx: &App) -> Result<AnyWindowHandle, String> {
    let windows = cx.windows();
    let found = match id {
        Some(id) => windows
            .into_iter()
            .find(|window| window.window_id().as_u64() == id),
        None => cx
            .active_window()
            .filter(|active| windows.contains(active))
            .or_else(|| windows.first().copied()),
    };
    found.ok_or_else(|| WINDOW_NOT_FOUND.to_string())
}

/// Runs `f` on `window` as agent input: marks the window agent-driven (see [`AgentInput::mark`])
/// and holds an [`AgentInput::scope`] from before the window update until after it returns, so
/// the effects gpui defers to the end of the outermost update (`Window::dispatch_action`,
/// button clicks) run inside the scope too. Call it from a task, outside any update, so this
/// update is the outermost one. A closed window answers [`WINDOW_NOT_FOUND`].
pub fn with_agent_input<R>(
    cx: &mut AsyncApp,
    window: AnyWindowHandle,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> Result<R, String> {
    let guard = AgentInput::scope();
    let result = cx.update_window(window, |_, window, cx| {
        AgentInput::mark(window, cx);
        f(window, cx)
    });
    drop(guard);
    result.map_err(|_| WINDOW_NOT_FOUND.to_string())
}

/// The keystrokes of `keys`, separated by whitespace. Every one is parsed before any is sent, so
/// a stroke that does not parse sends nothing.
pub fn parse_keys(keys: &str) -> Result<Vec<Keystroke>, String> {
    let strokes = keys
        .split_whitespace()
        .map(|stroke| {
            Keystroke::parse(stroke).map_err(|_| format!("`{stroke}` is not a keystroke"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if strokes.is_empty() {
        return Err("no keystrokes to press".to_string());
    }
    Ok(strokes)
}

/// The keystrokes that type `text`: each character as its own key, a newline as `enter`, a tab
/// as `tab` and a space as `space`, as the platform reports a person's keys.
pub fn text_keystrokes(text: &str) -> Vec<Keystroke> {
    text.chars()
        .map(|character| {
            let key = match character {
                '\n' => "enter".to_string(),
                '\t' => "tab".to_string(),
                ' ' => "space".to_string(),
                other => other.to_string(),
            };
            Keystroke {
                modifiers: Modifiers::default(),
                key,
                key_char: Some(character.to_string()),
            }
        })
        .collect()
}

/// Sends `strokes` to `window` one at a time, each in its own [`with_agent_input`], so the
/// effects of one (a prompt opening, focus moving) are in place before the next. Stops at the
/// first stroke that cannot be sent; the error says how many were sent before it.
pub fn send_keystrokes(
    cx: &mut AsyncApp,
    window: AnyWindowHandle,
    strokes: Vec<Keystroke>,
) -> Result<usize, String> {
    let total = strokes.len();
    for (sent, stroke) in strokes.into_iter().enumerate() {
        let delivered = with_agent_input(cx, window, |window, cx| {
            // The dispatch path is the one last drawn: draw what the previous stroke changed, as
            // the frames between a person's keys would, even in a window that gets no frames.
            window.draw_if_dirty(cx);
            window.dispatch_keystroke(stroke, cx);
        });
        if let Err(error) = delivered {
            return Err(if sent == 0 {
                error
            } else {
                format!("{error}: {sent} of {total} keystrokes were sent")
            });
        }
    }
    Ok(total)
}

pub(crate) fn arguments<T: DeserializeOwned>(input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|error| format!("invalid arguments: {error}"))
}

/// Resolves the window and the strokes on the foreground, then sends them from a task, outside
/// the update the handler is called in (see [`with_agent_input`]).
fn send_from_task(
    window: Option<u64>,
    strokes: Result<Vec<Keystroke>, String>,
    answer: impl FnOnce(usize) -> String + 'static,
    cx: &mut App,
) -> Task<ToolOutcome> {
    let prepared = strokes.and_then(|strokes| Ok((resolve_window(window, cx)?, strokes)));
    let (window, strokes) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.spawn(async move |cx| {
        let sent = send_keystrokes(cx, window, strokes)?;
        Ok(vec![text_content(&answer(sent))])
    })
}

/// `attach_press_keys { keys, window? }`.
pub fn press_keys(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachPressKeysInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    send_from_task(
        input.window,
        parse_keys(&input.keys),
        |sent| format!("pressed {sent} keystrokes"),
        cx,
    )
}

/// `attach_type_text { text, window? }`. The text is in the call's arguments, which the attach
/// log keeps in full (in memory only).
pub fn type_text(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachTypeTextInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    send_from_task(
        input.window,
        Ok(text_keystrokes(&input.text)),
        |sent| format!("typed {sent} characters"),
        cx,
    )
}

/// Registers the input tools' handlers on `server`.
pub fn register(server: &mut AttachServer) {
    server.register_handler("attach_press_keys", press_keys);
    server.register_handler("attach_type_text", type_text);
}

#[cfg(test)]
#[path = "input_tests.rs"]
pub(crate) mod tests;
