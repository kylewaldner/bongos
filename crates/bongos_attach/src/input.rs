//! The tools that send input to a window: `attach_press_keys`, `attach_type_text`,
//! `attach_click`, `attach_scroll` and `attach_run_command`, and `attach_commands`, which lists the
//! commands the last may run.
//!
//! Every input goes through [`with_agent_input`], which marks the window agent-driven and holds an
//! [`AgentInput`] scope over the whole outermost window update, so whatever the input causes,
//! synchronously, in the effects flushed when the update ends, or later in a spawned task, builds
//! a refused [`bongos_work_model::PersonAtKeyboard`]. Events sent this way do not count as a
//! person's input ([`Window::platform_input_count`]), so they never end the window's mark.

use bongos_attach_model::{
    AttachClickInput, AttachCommandsOutput, AttachPressKeysInput, AttachRunCommandInput,
    AttachScrollInput, AttachTypeTextInput, CommandEntry, allowlist,
};
use bongos_mcp_model::text_content;
use bongos_work_model::AgentInput;
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, PlatformInput, Point, ScrollDelta,
    ScrollWheelEvent, Task, Window, point, px,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::describe::json_answer;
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

/// The most clicks one `attach_click` sends (a triple click).
pub const MAX_CLICK_COUNT: u32 = 3;

/// One input an agent sends: a keystroke, or a mouse event in logical pixels.
pub enum AgentEvent {
    Keystroke(Keystroke),
    Mouse(PlatformInput),
}

/// Sends `events` to `window` one at a time, each in its own [`with_agent_input`], so the
/// effects of one (a prompt opening, focus moving) are in place before the next. Stops at the
/// first event that cannot be sent; the error says how many `noun` were sent before it.
pub fn send_events(
    cx: &mut AsyncApp,
    window: AnyWindowHandle,
    events: Vec<AgentEvent>,
    noun: &str,
) -> Result<usize, String> {
    let total = events.len();
    for (sent, event) in events.into_iter().enumerate() {
        let delivered = with_agent_input(cx, window, |window, cx| {
            // The dispatch path and the hitboxes are the ones last drawn: draw what the previous
            // event changed, as the frames between a person's inputs would, even in a window that
            // gets no frames.
            window.draw_if_dirty(cx);
            match event {
                AgentEvent::Keystroke(stroke) => {
                    window.dispatch_keystroke(stroke, cx);
                }
                AgentEvent::Mouse(event) => {
                    window.dispatch_event(event, cx);
                }
            }
        });
        if let Err(error) = delivered {
            return Err(if sent == 0 {
                error
            } else {
                format!("{error}: {sent} of {total} {noun} were sent")
            });
        }
    }
    Ok(total)
}

/// The mouse button `name` names: `left` (the default), `right` or `middle`.
pub fn parse_button(name: Option<&str>) -> Result<MouseButton, String> {
    match name {
        None | Some("left") => Ok(MouseButton::Left),
        Some("right") => Ok(MouseButton::Right),
        Some("middle") => Ok(MouseButton::Middle),
        Some(other) => Err(format!(
            "`{other}` is not a mouse button (left, right or middle)"
        )),
    }
}

/// The number of clicks `count` asks for: 1 by default, at most [`MAX_CLICK_COUNT`].
pub fn parse_count(count: Option<u32>) -> Result<u32, String> {
    match count.unwrap_or(1) {
        0 => Err("count must be at least 1".to_string()),
        count if count > MAX_CLICK_COUNT => Err(format!(
            "count {count} is more than {MAX_CLICK_COUNT} clicks"
        )),
        count => Ok(count),
    }
}

/// The point `(x, y)` of `window` in logical pixels, refused when it is not inside the window.
fn point_in(
    window: AnyWindowHandle,
    x: f32,
    y: f32,
    cx: &mut App,
) -> Result<Point<Pixels>, String> {
    let size = window
        .update(cx, |_, window, _| window.viewport_size())
        .map_err(|_| WINDOW_NOT_FOUND.to_string())?;
    let (width, height) = (f32::from(size.width), f32::from(size.height));
    let inside = x.is_finite() && y.is_finite() && x >= 0. && y >= 0. && x < width && y < height;
    if !inside {
        return Err(format!(
            "({x}, {y}) is outside the window, which is {width} by {height}"
        ));
    }
    Ok(point(px(x), px(y)))
}

/// The events of `count` clicks of `button` at `position`: a move there, then a press and a
/// release per click, each press counting the clicks so far, as the platform reports a double
/// click.
pub fn click_events(position: Point<Pixels>, button: MouseButton, count: u32) -> Vec<AgentEvent> {
    let mut events = vec![AgentEvent::Mouse(PlatformInput::MouseMove(
        MouseMoveEvent {
            position,
            ..MouseMoveEvent::default()
        },
    ))];
    for click_count in 1..=count as usize {
        events.push(AgentEvent::Mouse(PlatformInput::MouseDown(
            MouseDownEvent {
                button,
                position,
                click_count,
                ..MouseDownEvent::default()
            },
        )));
        events.push(AgentEvent::Mouse(PlatformInput::MouseUp(MouseUpEvent {
            button,
            position,
            click_count,
            ..MouseUpEvent::default()
        })));
    }
    events
}

/// The events of a scroll by `dx`, `dy` lines at `position`: a move there, then the wheel.
pub fn scroll_events(position: Point<Pixels>, dx: f32, dy: f32) -> Vec<AgentEvent> {
    vec![
        AgentEvent::Mouse(PlatformInput::MouseMove(MouseMoveEvent {
            position,
            ..MouseMoveEvent::default()
        })),
        AgentEvent::Mouse(PlatformInput::ScrollWheel(ScrollWheelEvent {
            position,
            delta: ScrollDelta::Lines(point(dx, dy)),
            ..ScrollWheelEvent::default()
        })),
    ]
}

pub(crate) fn arguments<T: DeserializeOwned>(input: Value) -> Result<T, String> {
    serde_json::from_value(input).map_err(|error| format!("invalid arguments: {error}"))
}

/// Resolves the window and builds the events on the foreground, then sends them from a task,
/// outside the update the handler is called in (see [`with_agent_input`]). An error from
/// `events` sends nothing and marks nothing.
fn send_from_task(
    window: Option<u64>,
    events: impl FnOnce(AnyWindowHandle, &mut App) -> Result<Vec<AgentEvent>, String>,
    noun: &'static str,
    answer: impl FnOnce(usize) -> String + 'static,
    cx: &mut App,
) -> Task<ToolOutcome> {
    let prepared = resolve_window(window, cx).and_then(|window| Ok((window, events(window, cx)?)));
    let (window, events) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.spawn(async move |cx| {
        let sent = send_events(cx, window, events, noun)?;
        Ok(vec![text_content(&answer(sent))])
    })
}

fn keystroke_events(strokes: Vec<Keystroke>) -> Vec<AgentEvent> {
    strokes.into_iter().map(AgentEvent::Keystroke).collect()
}

/// `attach_press_keys { keys, window? }`.
pub fn press_keys(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachPressKeysInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    let strokes = parse_keys(&input.keys);
    send_from_task(
        input.window,
        |_, _| strokes.map(keystroke_events),
        "keystrokes",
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
        |_, _| Ok(keystroke_events(text_keystrokes(&input.text))),
        "keystrokes",
        |sent| format!("typed {sent} characters"),
        cx,
    )
}

/// The command palette text of the action `name`: `pane::SplitDown` is `pane: split down`.
pub fn palette_text(name: &str) -> String {
    let (namespace, identifier) = name.rsplit_once("::").unwrap_or(("", name));
    let chars: Vec<char> = identifier.chars().collect();
    let mut words = Vec::new();
    let mut word = String::new();
    for (index, &character) in chars.iter().enumerate() {
        let previous = index.checked_sub(1).map(|index| chars[index]);
        let next = chars.get(index + 1).copied();
        // A capital starts a word after a lowercase letter or a digit, and the last capital of a
        // run followed by a lowercase letter starts one too (`HTMLFile` is `HTML file`).
        let starts_word = character.is_uppercase()
            && previous.is_some_and(|previous| {
                !previous.is_uppercase() || next.is_some_and(char::is_lowercase)
            });
        if (character == '_' || starts_word) && !word.is_empty() {
            words.push(std::mem::take(&mut word));
        }
        if character != '_' {
            word.push(character);
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    let identifier = words
        .into_iter()
        .map(|word| {
            if word.chars().count() > 1 && word.chars().all(char::is_uppercase) {
                word
            } else {
                word.to_lowercase()
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    if namespace.is_empty() {
        identifier
    } else {
        format!(
            "{}: {identifier}",
            namespace.replace("::", " ").replace('_', " ")
        )
    }
}

/// `attach_commands`: the allowed commands registered in this app, with their palette text.
pub fn commands(_: Value, cx: &mut App) -> Task<ToolOutcome> {
    let commands = allowlist::runnable(cx.all_action_names().iter().copied())
        .into_iter()
        .map(|name| CommandEntry {
            name: name.to_string(),
            text: palette_text(name),
        })
        .collect();
    Task::ready(json_answer(&AttachCommandsOutput { commands }))
}

/// `attach_run_command { name, window? }`, running only what the attach allowlist lets run among
/// the actions this app registers.
pub fn run_command(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    run_command_with(
        input,
        |name, cx| {
            allowlist::check_runnable(name, cx.all_action_names().iter().copied())
                .map(str::to_string)
        },
        cx,
    )
}

/// `attach_click { x, y, button?, count?, window? }`: a move to the point, then `count` presses
/// and releases of `button` there.
pub fn click(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachClickInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    let (x, y) = (input.x, input.y);
    send_from_task(
        input.window,
        |window, cx| {
            let button = parse_button(input.button.as_deref())?;
            let count = parse_count(input.count)?;
            Ok(click_events(point_in(window, x, y, cx)?, button, count))
        },
        "mouse events",
        move |_| format!("clicked at ({x}, {y})"),
        cx,
    )
}

/// [`run_command`] with `check` deciding which names may run: it answers the name to build, or
/// the text of the refusal. The action is dispatched from a task, as agent input (see
/// [`with_agent_input`]), after drawing what is dirty so the dispatch path is current.
pub fn run_command_with(
    input: Value,
    check: impl FnOnce(&str, &App) -> Result<String, String>,
    cx: &mut App,
) -> Task<ToolOutcome> {
    let input: AttachRunCommandInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    let prepared = check(&input.name, cx).and_then(|name| {
        let window = resolve_window(input.window, cx)?;
        let action = cx
            .build_action(&name, None)
            .map_err(|error| error.to_string())?;
        Ok((name, window, action))
    });
    let (name, window, action) = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.spawn(async move |cx| {
        with_agent_input(cx, window, |window, cx| {
            window.draw_if_dirty(cx);
            window.dispatch_action(action, cx);
        })?;
        Ok(vec![text_content(&format!("ran {name}"))])
    })
}

/// `attach_scroll { x, y, dx, dy, window? }`: a move to the point, then a scroll by `dx`, `dy`
/// lines there.
pub fn scroll(input: Value, cx: &mut App) -> Task<ToolOutcome> {
    let input: AttachScrollInput = match arguments(input) {
        Ok(input) => input,
        Err(error) => return Task::ready(Err(error)),
    };
    let (x, y) = (input.x, input.y);
    send_from_task(
        input.window,
        |window, cx| {
            if !input.dx.is_finite() || !input.dy.is_finite() {
                return Err("dx and dy must be finite".to_string());
            }
            Ok(scroll_events(
                point_in(window, x, y, cx)?,
                input.dx,
                input.dy,
            ))
        },
        "mouse events",
        move |_| format!("scrolled at ({x}, {y})"),
        cx,
    )
}

/// Registers the input tools' handlers on `server`.
pub fn register(server: &mut AttachServer) {
    server.register_handler("attach_press_keys", press_keys);
    server.register_handler("attach_type_text", type_text);
    server.register_handler("attach_commands", commands);
    server.register_handler("attach_run_command", run_command);
    server.register_handler("attach_click", click);
    server.register_handler("attach_scroll", scroll);
}

#[cfg(test)]
#[path = "input_tests.rs"]
pub(crate) mod tests;
