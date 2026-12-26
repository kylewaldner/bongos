//! The input tools against test windows whose focused root view records the keys it gets and
//! the person-proof markers its actions build.

use std::cell::RefCell;
use std::rc::Rc;

use bongos_work_model::{AgentDrivenWindows, AgentInput, PersonAtKeyboard};
use gpui::{
    AnyWindowHandle, AppContext as _, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyBinding, KeyDownEvent, Keystroke, MouseMoveEvent, PlatformInput, Render, Styled as _,
    TestAppContext, Window, actions, div,
};
use serde_json::json;

use super::*;

actions!(attach_input_test, [Probe, CloseThisWindow, GlobalProbe]);

/// What a probe window saw.
#[derive(Default)]
pub(crate) struct Seen {
    /// The text of each key that reached the root, in order.
    pub keys: Vec<String>,
    /// For each `Probe`: whether its marker was refused, and whether agent input was active.
    pub probes: Vec<(bool, bool)>,
    /// Whether the window was agent-driven when `CloseThisWindow` ran.
    pub driven_at_close: Option<bool>,
}

pub(crate) struct ProbeView {
    seen: Rc<RefCell<Seen>>,
    focus: FocusHandle,
}

impl ProbeView {
    /// A probe view with nothing focused.
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            seen: Rc::default(),
            focus: cx.focus_handle(),
        }
    }
}

impl Render for ProbeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let seen = self.seen.clone();
        let probes = self.seen.clone();
        let closes = self.seen.clone();
        div()
            .size_full()
            .track_focus(&self.focus)
            .on_key_down(move |event: &KeyDownEvent, _, _| {
                let keystroke = &event.keystroke;
                seen.borrow_mut().keys.push(
                    keystroke
                        .key_char
                        .clone()
                        .unwrap_or_else(|| keystroke.key.clone()),
                );
            })
            .on_action(move |_: &Probe, window, cx| {
                probes.borrow_mut().probes.push((
                    PersonAtKeyboard::from_action(window, cx).is_refused(),
                    AgentInput::active(),
                ));
            })
            .on_action(move |_: &CloseThisWindow, window, cx| {
                closes.borrow_mut().driven_at_close = Some(AgentInput::drives(window, cx));
                window.remove_window();
            })
    }
}

/// Binds the probe keys: `ctrl-x p` probes, `ctrl-x k` closes the window.
pub(crate) fn bind_probe_keys(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.bind_keys([
            KeyBinding::new("ctrl-x p", Probe, None),
            KeyBinding::new("ctrl-x k", CloseThisWindow, None),
        ])
    });
}

/// A window whose root is a focused [`ProbeView`], and what it sees.
pub(crate) fn open_probe(cx: &mut TestAppContext) -> (AnyWindowHandle, Rc<RefCell<Seen>>) {
    let seen = Rc::new(RefCell::new(Seen::default()));
    let window = cx.add_window({
        let seen = seen.clone();
        |window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            ProbeView { seen, focus }
        }
    });
    cx.run_until_parked();
    (window.into(), seen)
}

fn id(window: AnyWindowHandle) -> u64 {
    window.window_id().as_u64()
}

async fn press(cx: &mut TestAppContext, window: AnyWindowHandle, keys: &str) -> ToolOutcome {
    let input = json!({ "keys": keys, "window": id(window) });
    let outcome = cx.update(|cx| press_keys(input, cx)).await;
    cx.run_until_parked();
    outcome
}

async fn type_into(cx: &mut TestAppContext, window: AnyWindowHandle, text: &str) -> ToolOutcome {
    let input = json!({ "text": text, "window": id(window) });
    let outcome = cx.update(|cx| type_text(input, cx)).await;
    cx.run_until_parked();
    outcome
}

fn marked(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update(|cx| {
        cx.try_global::<AgentDrivenWindows>()
            .is_some_and(|marks| marks.contains(window.window_id()))
    })
}

/// Whether an action in `window` now builds a refused marker.
fn refused(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
    cx.update_window(window, |_, window, cx| {
        PersonAtKeyboard::from_action(window, cx).is_refused()
    })
    .unwrap()
}

fn person_presses_a_key(cx: &mut TestAppContext, window: AnyWindowHandle) {
    cx.simulate_platform_input(
        window,
        PlatformInput::KeyDown(KeyDownEvent {
            keystroke: Keystroke::parse("z").unwrap(),
            is_held: false,
            prefer_character_input: false,
        }),
    );
}

fn text_of(outcome: &ToolOutcome) -> String {
    let content = outcome.as_ref().expect("the call succeeded");
    content[0]["text"].as_str().unwrap_or_default().to_string()
}

#[gpui::test]
async fn with_nothing_focused_keys_are_dispatched_as_a_person_s_would_be(cx: &mut TestAppContext) {
    let runs = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        cx.bind_keys([KeyBinding::new("ctrl-x g", GlobalProbe, None)]);
        let runs = runs.clone();
        cx.on_action(move |_: &GlobalProbe, _| runs.borrow_mut().push(AgentInput::active()));
    });
    let window: AnyWindowHandle = cx
        .add_window(|_, cx| ProbeView {
            seen: Rc::default(),
            focus: cx.focus_handle(),
        })
        .into();
    cx.run_until_parked();
    assert!(!marked(cx, window), "a window no agent touched has no mark");

    press(cx, window, "ctrl-x g").await.unwrap();
    for key in ["ctrl-x", "g"] {
        cx.simulate_platform_input(
            window,
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse(key).unwrap(),
                is_held: false,
                prefer_character_input: false,
            }),
        );
    }
    cx.run_until_parked();
    assert_eq!(
        *runs.borrow(),
        vec![true, false],
        "the agent's run, then the person's"
    );
}

#[gpui::test]
async fn keys_reach_the_window_root_and_an_action_they_run_gets_a_refused_marker(
    cx: &mut TestAppContext,
) {
    bind_probe_keys(cx);
    let (window, seen) = open_probe(cx);
    // A window no agent touched has no mark: a person's action there is a person's.
    assert!(!marked(cx, window));
    assert!(!refused(cx, window));

    let outcome = press(cx, window, "ctrl-x p").await;
    assert_eq!(text_of(&outcome), "pressed 2 keystrokes");
    assert_eq!(seen.borrow().probes, vec![(true, true)]);
    assert!(marked(cx, window));
}

#[gpui::test]
async fn the_guard_ends_with_each_call_and_the_mark_outlives_it(cx: &mut TestAppContext) {
    bind_probe_keys(cx);
    let (window, _) = open_probe(cx);
    press(cx, window, "a").await.unwrap();
    assert!(!AgentInput::active(), "the guard was dropped");
    assert!(refused(cx, window), "the mark is still set");
    type_into(cx, window, "b").await.unwrap();
    assert!(!AgentInput::active(), "the guard was dropped");
    assert!(refused(cx, window), "the mark is still set");
}

#[gpui::test]
async fn a_stroke_that_does_not_parse_sends_nothing(cx: &mut TestAppContext) {
    bind_probe_keys(cx);
    let (window, seen) = open_probe(cx);
    let error = press(cx, window, "ctrl-x p foo-bar").await.unwrap_err();
    assert!(error.contains("`foo-bar`"), "{error}");
    assert!(seen.borrow().keys.is_empty());
    assert!(seen.borrow().probes.is_empty());
    assert!(
        !marked(cx, window),
        "nothing was sent, so nothing was marked"
    );

    let error = press(cx, window, "  ").await.unwrap_err();
    assert_eq!(error, "no keystrokes to press");
}

#[gpui::test]
async fn a_closed_window_is_not_found_and_its_mark_goes_at_the_next_mark(cx: &mut TestAppContext) {
    bind_probe_keys(cx);
    let (closed, _) = open_probe(cx);
    let (open, _) = open_probe(cx);
    press(cx, closed, "a").await.unwrap();
    cx.update_window(closed, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();

    assert_eq!(
        press(cx, closed, "a").await,
        Err(WINDOW_NOT_FOUND.to_string())
    );
    assert_eq!(
        type_into(cx, closed, "a").await,
        Err(WINDOW_NOT_FOUND.to_string())
    );
    assert!(marked(cx, closed), "no mark happened since it closed");

    press(cx, open, "a").await.unwrap();
    assert!(!marked(cx, closed));
    assert!(marked(cx, open));
}

#[gpui::test]
async fn a_sequence_stops_at_the_first_failure_and_says_how_many_were_sent(
    cx: &mut TestAppContext,
) {
    bind_probe_keys(cx);
    let (window, seen) = open_probe(cx);
    let error = press(cx, window, "ctrl-x k a b").await.unwrap_err();
    assert_eq!(error, "window not found: 2 of 4 keystrokes were sent");
    assert_eq!(
        seen.borrow().driven_at_close,
        Some(true),
        "the window was marked before its first stroke"
    );
    assert!(!seen.borrow().keys.contains(&"a".to_string()));
}

#[gpui::test]
async fn a_person_s_key_press_ends_the_mark_and_the_next_agent_call_sets_it_again(
    cx: &mut TestAppContext,
) {
    bind_probe_keys(cx);
    let (window, seen) = open_probe(cx);
    press(cx, window, "a").await.unwrap();
    assert!(refused(cx, window));

    // A mouse move from the platform is not a person pressing anything.
    cx.simulate_platform_input(window, PlatformInput::MouseMove(MouseMoveEvent::default()));
    assert!(refused(cx, window));

    person_presses_a_key(cx, window);
    assert!(!refused(cx, window));
    cx.simulate_keystrokes(window, "ctrl-x p");
    assert_eq!(seen.borrow().probes.last(), Some(&(false, false)));

    press(cx, window, "b").await.unwrap();
    assert!(refused(cx, window));
}

#[gpui::test]
async fn typed_text_reaches_the_window_key_by_key(cx: &mut TestAppContext) {
    let (window, seen) = open_probe(cx);
    let outcome = type_into(cx, window, "a B\tc\n").await;
    assert_eq!(text_of(&outcome), "typed 6 characters");
    assert_eq!(seen.borrow().keys, vec!["a", " ", "B", "\t", "c", "\n"]);
}

#[gpui::test]
async fn the_default_window_is_the_active_one_else_the_first(cx: &mut TestAppContext) {
    assert_eq!(
        cx.update(|cx| resolve_window(None, cx)),
        Err(WINDOW_NOT_FOUND.to_string())
    );
    let (window, seen) = open_probe(cx);
    let outcome = cx.update(|cx| type_text(json!({ "text": "x" }), cx)).await;
    assert_eq!(text_of(&outcome), "typed 1 characters");
    assert_eq!(seen.borrow().keys, vec!["x"]);
    assert!(marked(cx, window));
}

/// An action that cannot be built without its field.
#[derive(
    Clone, PartialEq, serde::Deserialize, gpui::private::schemars::JsonSchema, gpui::Action,
)]
#[action(namespace = attach_input_test)]
#[schemars(crate = "gpui::private::schemars")]
struct NeedsField {
    field: u32,
}

const PROBE: &str = "attach_input_test::Probe";

/// Lets exactly the names in `allowed` run.
fn allowing(allowed: &'static [&'static str]) -> impl FnOnce(&str, &App) -> Result<String, String> {
    move |name, _| {
        allowed
            .contains(&name)
            .then(|| name.to_string())
            .ok_or_else(|| allowlist::refusal(name))
    }
}

async fn run_allowing(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    name: &str,
    allowed: &'static [&'static str],
) -> ToolOutcome {
    let input = json!({ "name": name, "window": id(window) });
    let outcome = cx
        .update(|cx| run_command_with(input, allowing(allowed), cx))
        .await;
    cx.run_until_parked();
    outcome
}

#[gpui::test]
async fn a_command_runs_as_agent_input_until_a_person_presses_a_key(cx: &mut TestAppContext) {
    bind_probe_keys(cx);
    let (window, seen) = open_probe(cx);
    assert!(!marked(cx, window));

    let outcome = run_allowing(cx, window, PROBE, &[PROBE]).await;
    assert_eq!(text_of(&outcome), format!("ran {PROBE}"));
    assert_eq!(seen.borrow().probes, vec![(true, true)]);
    assert!(!AgentInput::active(), "the guard was dropped");
    assert!(marked(cx, window));
    assert!(refused(cx, window), "the mark outlives the call");

    person_presses_a_key(cx, window);
    assert!(!refused(cx, window));
    cx.simulate_keystrokes(window, "ctrl-x p");
    assert_eq!(seen.borrow().probes.last(), Some(&(false, false)));
}

#[gpui::test]
async fn forbidden_and_unknown_commands_are_refused_by_name(cx: &mut TestAppContext) {
    let (window, seen) = open_probe(cx);
    for name in [
        "approvals::Approve",
        "attach_input_test::NoSuchCommand",
        PROBE,
    ] {
        let input = json!({ "name": name, "window": id(window) });
        let error = cx.update(|cx| run_command(input, cx)).await.unwrap_err();
        assert_eq!(error, allowlist::refusal(name));
        assert!(error.contains(name), "{error}");
    }
    cx.run_until_parked();
    assert!(seen.borrow().probes.is_empty());
    assert!(!marked(cx, window), "nothing ran, so nothing was marked");
}

#[gpui::test]
async fn the_command_list_is_the_runnable_allowlist_with_palette_text(cx: &mut TestAppContext) {
    let outcome = cx.update(|cx| commands(json!({}), cx)).await;
    let listed: AttachCommandsOutput = serde_json::from_str(&text_of(&outcome)).unwrap();
    let expected = cx.update(|cx| allowlist::runnable(cx.all_action_names().iter().copied()));
    assert_eq!(
        listed
            .commands
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    for entry in &listed.commands {
        assert_eq!(entry.text, palette_text(&entry.name));
    }
}

#[test]
fn palette_text_is_the_command_palette_s() {
    assert_eq!(palette_text("pane::SplitDown"), "pane: split down");
    assert_eq!(palette_text("file_finder::Toggle"), "file finder: toggle");
    assert_eq!(
        palette_text("workspace::ActivateNextPane"),
        "workspace: activate next pane"
    );
    assert_eq!(palette_text("x::OpenHTMLFile"), "x: open HTML file");
    assert_eq!(palette_text("Toggle"), "toggle");
}

#[gpui::test]
async fn a_command_that_cannot_be_built_answers_the_build_error(cx: &mut TestAppContext) {
    let (window, _) = open_probe(cx);
    for name in [
        "attach_input_test::NeedsField",
        "attach_input_test::NotRegistered",
    ] {
        let expected = cx.update(|cx| cx.build_action(name, None).err().unwrap().to_string());
        let names: &'static [&'static str] = &[
            "attach_input_test::NeedsField",
            "attach_input_test::NotRegistered",
        ];
        let error = run_allowing(cx, window, name, names).await.unwrap_err();
        assert_eq!(error, expected);
        assert!(error.contains(name), "{error}");
    }
    assert!(!marked(cx, window), "nothing ran, so nothing was marked");
}

#[test]
fn text_becomes_the_keys_a_person_would_press() {
    let keys: Vec<(String, Option<String>)> = text_keystrokes("a \n\té")
        .into_iter()
        .map(|stroke| (stroke.key, stroke.key_char))
        .collect();
    let expected = [
        ("a", "a"),
        ("space", " "),
        ("enter", "\n"),
        ("tab", "\t"),
        ("é", "é"),
    ];
    assert_eq!(
        keys,
        expected
            .iter()
            .map(|(key, character)| (key.to_string(), Some(character.to_string())))
            .collect::<Vec<_>>()
    );
}
