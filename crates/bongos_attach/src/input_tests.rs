//! The input tools against test windows whose focused root view records the keys it gets and
//! the person-proof markers its actions build.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use bongos_work_model::{AgentDrivenWindows, AgentInput, PersonAtKeyboard};
use editor::Editor;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyBinding, KeyDownEvent, Keystroke, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, PlatformInput, Render,
    StatefulInteractiveElement as _, Styled as _, Task, TestAppContext, Window, actions, div, px,
};
use picker::{Picker, PickerDelegate};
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
    /// Each press and release that reached the root: `down <x> <click count>` or `up <x> <click
    /// count>`.
    pub mouse: Vec<String>,
}

pub(crate) struct ProbeView {
    seen: Rc<RefCell<Seen>>,
    focus: FocusHandle,
    /// Two focusable panes, side by side.
    panes: [FocusHandle; 2],
}

/// The width of each of the root's children, laid out in a row from the top left corner: the
/// two panes and the probe button.
pub(crate) const CELL: f32 = 100.;

/// The middle of the `index`th child of the probe window's row.
pub(crate) fn cell(index: usize) -> (f32, f32) {
    (CELL * index as f32 + CELL / 2., CELL / 2.)
}

fn sized(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div().id(id).w(px(CELL)).h(px(CELL))
}

impl ProbeView {
    /// A probe view with nothing focused.
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        Self {
            seen: Rc::default(),
            focus: cx.focus_handle(),
            panes: [cx.focus_handle(), cx.focus_handle()],
        }
    }
}

impl Render for ProbeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let seen = self.seen.clone();
        let probes = self.seen.clone();
        let closes = self.seen.clone();
        let downs = self.seen.clone();
        let ups = self.seen.clone();
        div()
            .size_full()
            .flex()
            .flex_row()
            .items_start()
            .track_focus(&self.focus)
            .capture_any_mouse_down(move |event: &MouseDownEvent, _, _| {
                downs.borrow_mut().mouse.push(format!(
                    "down {} {}",
                    f32::from(event.position.x),
                    event.click_count
                ));
            })
            .capture_any_mouse_up(move |event: &MouseUpEvent, _, _| {
                ups.borrow_mut().mouse.push(format!(
                    "up {} {}",
                    f32::from(event.position.x),
                    event.click_count
                ));
            })
            .child(sized("left").track_focus(&self.panes[0]))
            .child(sized("right").track_focus(&self.panes[1]))
            .child(sized("probe").on_click(|_, window, cx| {
                window.dispatch_action(Box::new(Probe), cx);
            }))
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
            ProbeView {
                seen,
                focus,
                panes: [cx.focus_handle(), cx.focus_handle()],
            }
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

async fn click_at(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    (x, y): (f32, f32),
) -> ToolOutcome {
    let input = json!({ "x": x, "y": y, "window": id(window) });
    let outcome = cx.update(|cx| click(input, cx)).await;
    cx.run_until_parked();
    outcome
}

async fn scroll_at(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    (x, y): (f32, f32),
    dy: f32,
) -> ToolOutcome {
    let input = json!({ "x": x, "y": y, "dx": 0, "dy": dy, "window": id(window) });
    let outcome = cx.update(|cx| scroll(input, cx)).await;
    cx.run_until_parked();
    outcome
}

/// Which of the probe window's panes has focus, if either does.
fn focused_pane(cx: &mut TestAppContext, window: AnyWindowHandle) -> Option<usize> {
    cx.update_window(window, |root, window, cx| {
        let view = root.downcast::<ProbeView>().unwrap();
        view.read(cx)
            .panes
            .iter()
            .position(|pane| pane.is_focused(window))
    })
    .unwrap()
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
            panes: [cx.focus_handle(), cx.focus_handle()],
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
async fn a_click_focuses_the_pane_under_it(cx: &mut TestAppContext) {
    let (window, seen) = open_probe(cx);
    assert_eq!(focused_pane(cx, window), None);

    let outcome = click_at(cx, window, cell(1)).await;
    assert_eq!(text_of(&outcome), "clicked at (150, 50)");
    assert_eq!(focused_pane(cx, window), Some(1));
    assert_eq!(seen.borrow().mouse, vec!["down 150 1", "up 150 1"]);

    click_at(cx, window, cell(0)).await.unwrap();
    assert_eq!(focused_pane(cx, window), Some(0));
}

#[gpui::test]
async fn a_double_click_counts_its_clicks_and_another_button_can_be_named(cx: &mut TestAppContext) {
    let (window, seen) = open_probe(cx);
    let (x, y) = cell(0);
    let input = json!({ "x": x, "y": y, "count": 2, "button": "right", "window": id(window) });
    cx.update(|cx| click(input, cx)).await.unwrap();
    assert_eq!(
        seen.borrow().mouse,
        vec!["down 50 1", "up 50 1", "down 50 2", "up 50 2"]
    );
}

#[gpui::test]
async fn a_button_s_click_handler_dispatching_an_action_gets_a_refused_marker(
    cx: &mut TestAppContext,
) {
    let (window, seen) = open_probe(cx);
    click_at(cx, window, cell(2)).await.unwrap();
    assert_eq!(
        seen.borrow().probes,
        vec![(true, true)],
        "the deferred action ran inside the guard"
    );
    assert!(!AgentInput::active());
}

/// A picker delegate whose matching waits on a gate, and which records, for each confirm,
/// whether its marker was refused.
struct GatedDelegate {
    gate: smol::channel::Receiver<()>,
    confirms: Rc<RefCell<Vec<bool>>>,
}

impl PickerDelegate for GatedDelegate {
    type ListItem = gpui::Div;

    fn name() -> &'static str {
        "gated"
    }

    fn match_count(&self) -> usize {
        1
    }

    fn selected_index(&self) -> usize {
        0
    }

    fn set_selected_index(&mut self, _: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {}

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "gated".into()
    }

    fn update_matches(
        &mut self,
        _: String,
        _: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let gate = self.gate.clone();
        cx.background_spawn(async move {
            gate.recv().await.ok();
        })
    }

    fn confirm(&mut self, _: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.confirms
            .borrow_mut()
            .push(PersonAtKeyboard::from_action(window, cx).is_refused());
    }

    fn dismissed(&mut self, _: &mut Window, _: &mut Context<Picker<Self>>) {}

    fn render_match(
        &self,
        _: usize,
        _: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        Some(div().child("match"))
    }
}

/// A focused picker beside a button that dispatches `menu::Confirm`, as a picker's footer
/// buttons do.
struct PickerWithButton {
    picker: Entity<Picker<GatedDelegate>>,
}

impl Render for PickerWithButton {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_row()
            .items_start()
            .child(sized("confirm").on_click(|_, window, cx| {
                window.dispatch_action(Box::new(menu::Confirm), cx);
            }))
            .child(self.picker.clone())
    }
}

#[gpui::test]
async fn a_click_that_confirms_a_picker_still_matching_gets_a_refused_marker_when_it_ends(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    let (open, gate) = smol::channel::bounded::<()>(1);
    let confirms = Rc::new(RefCell::new(Vec::new()));
    let window: AnyWindowHandle = cx
        .add_window({
            let confirms = confirms.clone();
            |window, cx| {
                let delegate = GatedDelegate { gate, confirms };
                let picker = cx.new(|cx| Picker::uniform_list(delegate, window, cx));
                window.focus(&picker.focus_handle(cx), cx);
                PickerWithButton { picker }
            }
        })
        .into();
    cx.run_until_parked();

    // The picker's first matching is still waiting on the gate, so the click's confirm waits.
    click_at(cx, window, cell(0)).await.unwrap();
    assert!(
        confirms.borrow().is_empty(),
        "the confirm waits for matching"
    );
    assert!(!AgentInput::active(), "the call and its guard are over");

    open.send(()).await.unwrap();
    cx.run_until_parked();
    assert_eq!(*confirms.borrow(), vec![true]);
}

#[gpui::test]
async fn a_scroll_moves_an_editor_under_the_point(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    let text = (0..200)
        .map(|line| format!("line {line}"))
        .collect::<Vec<_>>()
        .join("\n");
    let editor: Entity<Editor> = cx
        .add_window(|window, cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_text(text, window, cx);
            editor
        })
        .root(cx)
        .unwrap();
    let window = cx.update(|cx| cx.windows()[0]);
    cx.run_until_parked();
    let before = editor.update(cx, |editor, cx| editor.scroll_position(cx));

    // A negative `dy` scrolls down, as a wheel turned toward the person.
    let outcome = scroll_at(cx, window, (50., 50.), -10.).await;
    assert_eq!(text_of(&outcome), "scrolled at (50, 50)");
    let after = editor.update(cx, |editor, cx| editor.scroll_position(cx));
    assert!(
        after.y > before.y,
        "the editor scrolled down: {before:?} {after:?}"
    );
    assert!(marked(cx, window));
}

#[gpui::test]
async fn a_window_is_marked_only_from_its_first_click_or_scroll(cx: &mut TestAppContext) {
    let (clicked, _) = open_probe(cx);
    let (scrolled, _) = open_probe(cx);
    assert!(!marked(cx, clicked));
    assert!(!refused(cx, clicked));
    assert!(!marked(cx, scrolled));

    click_at(cx, clicked, cell(0)).await.unwrap();
    assert!(marked(cx, clicked));
    assert!(!marked(cx, scrolled), "another window keeps no mark");

    scroll_at(cx, scrolled, cell(0), 1.).await.unwrap();
    assert!(marked(cx, scrolled));
}

#[gpui::test]
async fn a_closed_window_is_not_found_by_click_or_scroll(cx: &mut TestAppContext) {
    let (closed, _) = open_probe(cx);
    cx.update_window(closed, |_, window, _| window.remove_window())
        .unwrap();
    cx.run_until_parked();
    assert_eq!(
        click_at(cx, closed, cell(0)).await,
        Err(WINDOW_NOT_FOUND.to_string())
    );
    assert_eq!(
        scroll_at(cx, closed, cell(0), 1.).await,
        Err(WINDOW_NOT_FOUND.to_string())
    );
}

#[gpui::test]
async fn the_mark_of_a_click_or_scroll_lasts_until_a_person_presses_a_key(cx: &mut TestAppContext) {
    let (window, seen) = open_probe(cx);
    for scrolls in [false, true] {
        if scrolls {
            scroll_at(cx, window, cell(0), 1.).await.unwrap();
        } else {
            click_at(cx, window, cell(0)).await.unwrap();
        }
        assert!(!AgentInput::active(), "the guard was dropped");
        assert!(refused(cx, window), "the mark is still set");

        // A mouse move from the platform is not a person pressing anything.
        cx.simulate_platform_input(window, PlatformInput::MouseMove(MouseMoveEvent::default()));
        assert!(refused(cx, window));

        person_presses_a_key(cx, window);
        assert!(!refused(cx, window));
    }
    // A person's click on the probe button is a person's action.
    let position = gpui::point(px(cell(2).0), px(cell(2).1));
    cx.simulate_platform_input(
        window,
        PlatformInput::MouseDown(MouseDownEvent {
            position,
            click_count: 1,
            ..MouseDownEvent::default()
        }),
    );
    cx.simulate_platform_input(
        window,
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            click_count: 1,
            ..MouseUpEvent::default()
        }),
    );
    cx.run_until_parked();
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
    assert!(
        expected.contains(&"pane::SplitDown"),
        "the workspace's actions are registered in the test app: {expected:?}"
    );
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

#[gpui::test]
async fn bad_points_buttons_and_counts_send_nothing_and_mark_nothing(cx: &mut TestAppContext) {
    let (window, seen) = open_probe(cx);
    let (width, height) = cx
        .update_window(window, |_, window, _| {
            let size = window.viewport_size();
            (f32::from(size.width), f32::from(size.height))
        })
        .unwrap();
    let (x, y) = cell(0);
    let calls = [
        (json!({ "x": -1, "y": y }), "outside the window"),
        (json!({ "x": x, "y": -0.5 }), "outside the window"),
        (json!({ "x": width, "y": y }), "outside the window"),
        (json!({ "x": x, "y": height + 10. }), "outside the window"),
        (
            json!({ "x": x, "y": y, "button": "back" }),
            "`back` is not a mouse button",
        ),
        (json!({ "x": x, "y": y, "count": 0 }), "at least 1"),
        (
            json!({ "x": x, "y": y, "count": 4 }),
            "count 4 is more than 3",
        ),
        (json!({ "x": "left", "y": y }), "invalid arguments"),
    ];
    for (mut input, expected) in calls {
        input["window"] = json!(id(window));
        let error = cx.update(|cx| click(input, cx)).await.unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
    for (x, y) in [(-1., y), (x, height)] {
        let input = json!({ "x": x, "y": y, "dx": 0, "dy": 1, "window": id(window) });
        let error = cx.update(|cx| scroll(input, cx)).await.unwrap_err();
        assert!(error.contains("outside the window"), "{error}");
    }
    // A JSON number too large for an f32 arrives as infinity.
    for (dx, dy) in [(0., 1e40), (-1e40, 0.)] {
        let input = json!({ "x": x, "y": y, "dx": dx, "dy": dy, "window": id(window) });
        let error = cx.update(|cx| scroll(input, cx)).await.unwrap_err();
        assert_eq!(error, "dx and dy must be finite");
    }
    cx.run_until_parked();
    assert!(seen.borrow().mouse.is_empty(), "nothing was sent");
    assert!(!marked(cx, window), "nothing was marked");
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
