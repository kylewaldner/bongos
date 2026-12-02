//! Tests of the marking, expression, dabbrev and ignore commands.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use editor::Editor;
use editor::test::editor_test_context::EditorTestContext;
use gpui::{
    AppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use language::{Language, LanguageRegistry};
use multi_buffer::MultiBufferOffset;
use project::Project;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};

use crate::actions::{
    BackwardSexp, DabbrevExpand, ForwardSexp, Ignore, MarkParagraph, MarkSexp, MarkWord,
};
use crate::apply_tests::init_test;

async fn kotlin_language(cx: &TestAppContext) -> Arc<Language> {
    let registry = Arc::new(LanguageRegistry::test(cx.executor()));
    bongos_languages::init(&registry);
    registry.language_for_name("Kotlin").await.unwrap()
}

async fn kotlin_context(cx: &mut TestAppContext) -> EditorTestContext {
    let kotlin = kotlin_language(cx).await;
    init_test(cx);
    let mut cx = EditorTestContext::new(cx).await;
    cx.update_buffer(|buffer, cx| buffer.set_language(Some(kotlin), cx));
    cx
}

async fn plain_context(cx: &mut TestAppContext) -> EditorTestContext {
    init_test(cx);
    let mut cx = EditorTestContext::new(cx).await;
    cx.update_buffer(|buffer, _| buffer.set_group_interval(Duration::ZERO));
    cx
}

fn echo(cx: &mut EditorTestContext) -> Rc<RefCell<Vec<String>>> {
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| hook(&messages, cx));
    messages
}

fn hook(messages: &Rc<RefCell<Vec<String>>>, cx: &mut gpui::App) {
    let messages = messages.clone();
    cx.default_global::<MinibufferRouting>()
        .set_message_hook(Some(Rc::new(move |_, _, text, _| {
            messages.borrow_mut().push(text.to_string());
            true
        })));
}

fn dabbrev() -> DabbrevExpand {
    DabbrevExpand
}

#[gpui::test]
async fn mark_paragraph_selects_it_and_a_repeat_extends(cx: &mut TestAppContext) {
    let mut cx = plain_context(cx).await;
    cx.set_state("ˇone\ntwo\n\nthree\n\nfour\n");
    cx.dispatch_action(MarkParagraph::default());
    cx.assert_editor_state("«one\ntwo\nˇ»\nthree\n\nfour\n");
    cx.dispatch_action(MarkParagraph::default());
    cx.assert_editor_state("«one\ntwo\n\nthree\nˇ»\nfour\n");
}

#[gpui::test]
async fn mark_word_twice_extends_over_the_next_word(cx: &mut TestAppContext) {
    let mut cx = plain_context(cx).await;
    cx.set_state("ˇalpha beta gamma");
    cx.dispatch_action(MarkWord::default());
    cx.assert_editor_state("«alphaˇ» beta gamma");
    cx.dispatch_action(MarkWord::default());
    cx.assert_editor_state("«alpha betaˇ» gamma");
}

#[gpui::test]
async fn mark_sexp_selects_a_symbol_then_its_call_arguments(cx: &mut TestAppContext) {
    let mut cx = kotlin_context(cx).await;
    cx.set_state("fun f() { ˇfoo(a, b) + 1 }");
    cx.run_until_parked();
    cx.dispatch_action(MarkSexp::default());
    cx.assert_editor_state("fun f() { «fooˇ»(a, b) + 1 }");
    cx.dispatch_action(MarkSexp::default());
    cx.assert_editor_state("fun f() { «foo(a, b)ˇ» + 1 }");
}

#[gpui::test]
async fn forward_and_backward_sexp_move_over_kotlin_expressions(cx: &mut TestAppContext) {
    let mut cx = kotlin_context(cx).await;
    let messages = echo(&mut cx);
    cx.set_state("fun f() { ˇfoo(\")\", b) }");
    cx.run_until_parked();
    cx.dispatch_action(ForwardSexp::default());
    cx.assert_editor_state("fun f() { fooˇ(\")\", b) }");
    // The parenthesis inside the string does not close the group.
    cx.dispatch_action(ForwardSexp::default());
    cx.assert_editor_state("fun f() { foo(\")\", b)ˇ }");
    cx.dispatch_action(BackwardSexp::default());
    cx.assert_editor_state("fun f() { fooˇ(\")\", b) }");
    cx.dispatch_action(BackwardSexp::default());
    cx.assert_editor_state("fun f() { ˇfoo(\")\", b) }");

    // The closing brace is not an expression: the cursor stays and the echo says why.
    cx.set_state("fun f() { fooˇ }");
    cx.run_until_parked();
    cx.dispatch_action(ForwardSexp::default());
    cx.dispatch_action(ForwardSexp::default());
    cx.assert_editor_state("fun f() { fooˇ }");
    assert_eq!(
        messages.borrow().last().map(String::as_str),
        Some("Containing expression ends prematurely")
    );
}

#[gpui::test]
async fn dabbrev_completes_from_the_same_buffer(cx: &mut TestAppContext) {
    let mut cx = plain_context(cx).await;
    cx.set_state("foobar fooˇ");
    cx.dispatch_action(dabbrev());
    cx.assert_editor_state("foobar foobarˇ");
}

#[gpui::test]
async fn dabbrev_cycles_then_restores_the_prefix(cx: &mut TestAppContext) {
    let mut cx = plain_context(cx).await;
    let messages = echo(&mut cx);
    cx.set_state("foobar foobaz fooˇ");
    cx.dispatch_action(dabbrev());
    cx.assert_editor_state("foobar foobaz foobazˇ");
    cx.dispatch_action(dabbrev());
    cx.assert_editor_state("foobar foobaz foobarˇ");
    assert!(messages.borrow().is_empty());
    cx.dispatch_action(dabbrev());
    cx.assert_editor_state("foobar foobaz fooˇ");
    assert_eq!(
        messages.borrow().as_slice(),
        ["No further dynamic expansion".to_string()]
    );
}

#[gpui::test]
async fn dabbrev_without_a_candidate_changes_nothing(cx: &mut TestAppContext) {
    let mut cx = plain_context(cx).await;
    let messages = echo(&mut cx);
    cx.set_state("zzzˇ other");
    cx.dispatch_action(dabbrev());
    cx.assert_editor_state("zzzˇ other");
    assert_eq!(
        messages.borrow().as_slice(),
        ["No dynamic expansion".to_string()]
    );
}

#[gpui::test]
async fn ignore_changes_nothing(cx: &mut TestAppContext) {
    let mut cx = plain_context(cx).await;
    cx.set_state("«abcˇ» def");
    cx.dispatch_action(Ignore);
    cx.assert_editor_state("«abcˇ» def");
}

async fn workspace_with_editors(
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, Entity<Editor>, VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> = {
        let project = project.clone();
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx))
    };
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let editor = workspace.update_in(&mut cx, |workspace, window, cx| {
        let mut open = |text: &str,
                        caret: usize,
                        window: &mut gpui::Window,
                        cx: &mut gpui::Context<Workspace>| {
            let buffer = project.update(cx, |project, cx| {
                project.create_local_buffer(text, None, false, cx)
            });
            let editor = cx.new(|cx| Editor::for_buffer(buffer, Some(project.clone()), window, cx));
            workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
            editor.update(cx, |editor, cx| {
                editor.change_selections(Default::default(), window, cx, |s| {
                    s.select_ranges([MultiBufferOffset(caret)..MultiBufferOffset(caret)])
                })
            });
            editor
        };
        open("uniqueword here", 0, window, cx);
        let editor = open("start uniq", 10, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        editor
    });
    cx.run_until_parked();
    (workspace, editor, cx)
}

#[gpui::test]
async fn dabbrev_completes_from_another_open_buffer(cx: &mut TestAppContext) {
    let (_workspace, editor, mut cx) = workspace_with_editors(cx).await;
    cx.update(|_, cx| hook(&Rc::new(RefCell::new(Vec::new())), cx));
    cx.dispatch_action(dabbrev());
    cx.run_until_parked();
    editor.read_with(&cx, |editor, cx| {
        assert_eq!(
            editor.buffer().read(cx).snapshot(cx).text(),
            "start uniqueword"
        );
    });
}
