//! The attach input tools in a test workspace with the real Emacs profile keymap: `ctrl-x ctrl-f`
//! opens the file prompt and typed text lands in it, typed text reaches an editor, and a picker
//! that confirms the agent's `enter` only once its matching ends builds a refused person-proof
//! marker.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_attach::server::ToolOutcome;
use bongos_minibuffer::SessionView;
use bongos_work_model::{AgentInput, PersonAtKeyboard};
use editor::{Editor, MultiBufferOffset};
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, Focusable as _, Task,
    TestAppContext, VisualTestContext, Window, WindowHandle,
};
use picker::{Picker, PickerDelegate};
use project::Project;
use serde_json::{Value, json};
use settings::{BaseKeymap, BaseKeymapContent, MetaModifier, SettingsStore};
use workspace::{AppState, MultiWorkspace, OpenOptions, Workspace};

use super::tests::init_keymap_test;

/// The app with the Emacs profile keymap and the minibuffer, and a workspace on `/root`
/// holding `tree`, focused.
async fn start(
    tree: Value,
    cx: &mut TestAppContext,
) -> (Arc<AppState>, Entity<Workspace>, VisualTestContext) {
    let app_state = init_keymap_test(cx);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_navigation::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |settings| {
                settings.base_keymap = Some(BaseKeymapContent::Emacs);
                let minibuffer = settings.minibuffer.get_or_insert_default();
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
        let bindings =
            super::profile_key_bindings(BaseKeymap::Emacs, false, false, MetaModifier::Alt, cx);
        cx.bind_keys(bindings);
    });
    app_state.fs.as_fake().insert_tree("/root", tree).await;
    let project = Project::test(app_state.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (app_state, workspace, cx)
}

/// Runs an attach tool's handler on the test window, as the attach server does, and waits until
/// everything it started is parked.
async fn call(
    handler: fn(Value, &mut App) -> Task<ToolOutcome>,
    mut arguments: Value,
    cx: &mut VisualTestContext,
) -> ToolOutcome {
    let window = cx.update(|window, _| window.window_handle().window_id().as_u64());
    arguments["window"] = json!(window);
    let task = cx.update(|_, cx| handler(arguments, cx));
    let outcome = task.await;
    cx.run_until_parked();
    outcome
}

async fn press(keys: &str, cx: &mut VisualTestContext) -> ToolOutcome {
    call(
        bongos_attach::input::press_keys,
        json!({ "keys": keys }),
        cx,
    )
    .await
}

async fn type_text(text: &str, cx: &mut VisualTestContext) -> ToolOutcome {
    call(
        bongos_attach::input::type_text,
        json!({ "text": text }),
        cx,
    )
    .await
}

#[gpui::test]
async fn attach_ctrl_x_ctrl_f_opens_the_file_prompt_and_typed_text_lands_in_it(
    cx: &mut TestAppContext,
) {
    let (_, workspace, mut cx) = start(json!({ "Alpha.kt": "alpha\n" }), cx).await;
    let prompt = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace
                .modal_layer()
                .read(cx)
                .active_modal::<SessionView>()
        })
    };
    assert!(prompt(&mut cx).is_none());

    press("ctrl-x ctrl-f", &mut cx).await.unwrap();
    let prompt = prompt(&mut cx).expect("the file prompt opened");
    assert_eq!(
        prompt.read_with(&cx, |view, _| view.prompt_text()),
        "Go to file: "
    );

    type_text("Alpha", &mut cx).await.unwrap();
    assert_eq!(prompt.read_with(&cx, |view, cx| view.input(cx)), "Alpha");
    assert!(!AgentInput::active());
}

#[gpui::test]
async fn attach_typed_text_reaches_an_editor(cx: &mut TestAppContext) {
    let (_, workspace, mut cx) = start(json!({ "a.kt": "fun a()\n" }), cx).await;
    let item = workspace
        .update_in(&mut cx, |workspace, window, cx| {
            workspace.open_abs_path(
                PathBuf::from("/root/a.kt"),
                OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .unwrap();
    let editor = item.downcast::<Editor>().unwrap();
    cx.update(|window, cx| {
        editor.update(cx, |editor, cx| {
            editor.change_selections(Default::default(), window, cx, |selections| {
                selections.select_ranges([MultiBufferOffset(0)..MultiBufferOffset(0)])
            });
        });
        window.focus(&editor.focus_handle(cx), cx);
    });
    cx.run_until_parked();

    type_text("val x = 1\n", &mut cx).await.unwrap();
    assert_eq!(
        editor.update(&mut cx, |editor, cx| editor.text(cx)),
        "val x = 1\nfun a()\n"
    );
}

/// A picker whose matching ends only when the test says so, recording the marker its confirm
/// builds.
struct GatedDelegate {
    gate: smol::channel::Receiver<()>,
    confirmed: Rc<RefCell<Vec<bool>>>,
}

impl PickerDelegate for GatedDelegate {
    type ListItem = ui::ListItem;

    fn name() -> &'static str {
        "attach-gated-test"
    }

    fn match_count(&self) -> usize {
        1
    }

    fn selected_index(&self) -> usize {
        0
    }

    fn set_selected_index(&mut self, _: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {}

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        "Pick".into()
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
        self.confirmed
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
        None
    }
}

#[gpui::test]
async fn attach_enter_on_a_picker_still_matching_confirms_later_with_a_refused_marker(
    cx: &mut TestAppContext,
) {
    let (_, workspace, mut cx) = start(json!({}), cx).await;
    let (open, gate) = smol::channel::bounded::<()>(1);
    let confirmed = Rc::new(RefCell::new(Vec::new()));
    let picker = workspace.update_in(&mut cx, |workspace, window, cx| {
        let delegate = GatedDelegate {
            gate,
            confirmed: confirmed.clone(),
        };
        workspace.toggle_modal(window, cx, |window, cx| {
            Picker::uniform_list(delegate, window, cx)
        });
        workspace
            .active_modal::<Picker<GatedDelegate>>(cx)
            .expect("the picker opened")
    });
    picker.update_in(&mut cx, |picker, window, cx| {
        picker.update_matches("query".to_string(), window, cx)
    });
    cx.run_until_parked();

    press("enter", &mut cx).await.unwrap();
    assert!(
        confirmed.borrow().is_empty(),
        "the picker waits for its matching before it confirms"
    );
    assert!(!AgentInput::active(), "the call and its guard are over");

    open.send(()).await.unwrap();
    cx.run_until_parked();
    assert_eq!(*confirmed.borrow(), vec![true]);
}
