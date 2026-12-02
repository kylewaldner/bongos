use std::sync::Arc;

use editor::test::editor_test_context::EditorTestContext;
use gpui::TestAppContext;
use language::{Language, LanguageConfig};

use crate::actions::{BackwardSentence, ForwardSentence, KillSentence, Yank};
use crate::apply_tests::init_test;

/// Comments and strings of the Rust grammar, named as the sentence commands read them.
const OVERRIDES: &str = r#"
[(line_comment) (block_comment)] @comment
[(string_literal) (raw_string_literal)] @string
"#;

/// A code language with comment and string overrides (the nearest test language to Kotlin).
fn code_language() -> Arc<Language> {
    Arc::new(
        Language::new(
            LanguageConfig {
                name: "Rust".into(),
                ..Default::default()
            },
            Some(tree_sitter_rust::LANGUAGE.into()),
        )
        .with_override_query(OVERRIDES)
        .unwrap(),
    )
}

fn markdown_language() -> Arc<Language> {
    Arc::new(Language::new(
        LanguageConfig {
            name: "Markdown".into(),
            ..Default::default()
        },
        None,
    ))
}

async fn test_context(
    language: Option<Arc<Language>>,
    cx: &mut TestAppContext,
) -> EditorTestContext {
    init_test(cx);
    let mut cx = EditorTestContext::new(cx).await;
    if let Some(language) = language {
        cx.update_buffer(|buffer, cx| buffer.set_language(Some(language), cx));
    }
    cx
}

fn forward(count: Option<i32>) -> ForwardSentence {
    ForwardSentence {
        count,
        select: false,
    }
}

fn backward(count: Option<i32>) -> BackwardSentence {
    BackwardSentence {
        count,
        select: false,
    }
}

#[gpui::test]
async fn moves_over_sentences_in_a_comment(cx: &mut TestAppContext) {
    let mut cx = test_context(Some(code_language()), cx).await;
    cx.set_state("ˇ// First one. Second one.\nfn a() {}\n");
    cx.run_until_parked();

    cx.dispatch_action(forward(None));
    cx.assert_editor_state("// First one.ˇ Second one.\nfn a() {}\n");
    cx.dispatch_action(forward(None));
    cx.assert_editor_state("// First one. Second one.ˇ\nfn a() {}\n");
    cx.dispatch_action(backward(None));
    cx.assert_editor_state("// First one. ˇSecond one.\nfn a() {}\n");
    cx.dispatch_action(backward(None));
    cx.assert_editor_state("// ˇFirst one. Second one.\nfn a() {}\n");
}

#[gpui::test]
async fn moves_over_statements_in_a_code_body(cx: &mut TestAppContext) {
    let mut cx = test_context(Some(code_language()), cx).await;
    cx.set_state("fn a() {\n    ˇlet x = 1;\n    let y = \"p; q\";\n}\n");
    cx.run_until_parked();

    cx.dispatch_action(forward(None));
    cx.assert_editor_state("fn a() {\n    let x = 1;ˇ\n    let y = \"p; q\";\n}\n");
    // The string is one token: its semicolon does not end the statement.
    cx.dispatch_action(forward(None));
    cx.assert_editor_state("fn a() {\n    let x = 1;\n    let y = \"p; q\";ˇ\n}\n");
    cx.dispatch_action(backward(None));
    cx.assert_editor_state("fn a() {\n    let x = 1;\n    ˇlet y = \"p; q\";\n}\n");
    cx.dispatch_action(backward(None));
    cx.assert_editor_state("fn a() {\n    ˇlet x = 1;\n    let y = \"p; q\";\n}\n");
    // Past the first statement the step leaves the body for the block around it.
    cx.dispatch_action(backward(None));
    cx.assert_editor_state("ˇfn a() {\n    let x = 1;\n    let y = \"p; q\";\n}\n");
}

#[gpui::test]
async fn leaves_a_nested_body_after_its_last_statement(cx: &mut TestAppContext) {
    let mut cx = test_context(Some(code_language()), cx).await;
    cx.set_state("fn a() {\n    if b { ˇc(); }\n    d();\n}\n");
    cx.run_until_parked();

    cx.dispatch_action(forward(None));
    cx.assert_editor_state("fn a() {\n    if b { c();ˇ }\n    d();\n}\n");
    cx.dispatch_action(forward(None));
    cx.assert_editor_state("fn a() {\n    if b { c(); }ˇ\n    d();\n}\n");
    cx.dispatch_action(forward(None));
    cx.assert_editor_state("fn a() {\n    if b { c(); }\n    d();ˇ\n}\n");
    cx.dispatch_action(forward(None));
    cx.assert_editor_state("fn a() {\n    if b { c(); }\n    d();\n}ˇ\n");
}

#[gpui::test]
async fn moves_over_markdown_list_items(cx: &mut TestAppContext) {
    let mut cx = test_context(Some(markdown_language()), cx).await;
    cx.set_state("# Title\n\n- one é. two.\n- three.\n\nˇ");

    cx.dispatch_action(backward(None));
    // A list item's sentence starts at its marker.
    cx.assert_editor_state("# Title\n\n- one é. two.\nˇ- three.\n\n");
    cx.dispatch_action(backward(None));
    cx.assert_editor_state("# Title\n\n- one é. ˇtwo.\n- three.\n\n");
}

#[gpui::test]
async fn select_extends_the_region(cx: &mut TestAppContext) {
    let mut cx = test_context(Some(code_language()), cx).await;
    cx.set_state("ˇ// A one. B two.\n");
    cx.run_until_parked();

    cx.dispatch_action(ForwardSentence {
        count: None,
        select: true,
    });
    cx.assert_editor_state("«// A one.ˇ» B two.\n");
    cx.dispatch_action(ForwardSentence {
        count: None,
        select: true,
    });
    cx.assert_editor_state("«// A one. B two.ˇ»\n");
}

#[gpui::test]
async fn prefix_arguments_repeat_and_reverse(cx: &mut TestAppContext) {
    let mut cx = test_context(None, cx).await;
    cx.set_state("ˇOne. Two. Three. Four.");

    cx.dispatch_action(forward(Some(2)));
    cx.assert_editor_state("One. Two.ˇ Three. Four.");
    cx.dispatch_action(forward(Some(-1)));
    cx.assert_editor_state("One. ˇTwo. Three. Four.");
    cx.dispatch_action(backward(Some(-2)));
    cx.assert_editor_state("One. Two. Three.ˇ Four.");
    cx.dispatch_action(backward(Some(2)));
    cx.assert_editor_state("One. ˇTwo. Three. Four.");
    // Zero stays, and a large count stops at the buffer end.
    cx.dispatch_action(forward(Some(0)));
    cx.assert_editor_state("One. ˇTwo. Three. Four.");
    cx.dispatch_action(forward(Some(50)));
    cx.assert_editor_state("One. Two. Three. Four.ˇ");
}

#[gpui::test]
async fn kill_sentence_reaches_the_kill_ring_and_yank_restores_it(cx: &mut TestAppContext) {
    let mut cx = test_context(None, cx).await;
    cx.set_state("ˇÉté one. Two.");
    cx.dispatch_action(KillSentence { count: None });
    cx.assert_editor_state("ˇ Two.");
    cx.dispatch_action(Yank::default());
    cx.assert_editor_state("Été one.ˇ Two.");

    // A negative count kills back to the start of the sentence.
    cx.set_state("One. Two. Threeˇ.");
    cx.dispatch_action(KillSentence { count: Some(-1) });
    cx.assert_editor_state("One. Two. ˇ.");
    cx.dispatch_action(Yank::default());
    cx.assert_editor_state("One. Two. Threeˇ.");

    // Nothing to kill: nothing is deleted.
    cx.set_state("ˇ");
    cx.dispatch_action(KillSentence { count: None });
    cx.assert_editor_state("ˇ");
    cx.dispatch_action(forward(None));
    cx.assert_editor_state("ˇ");
}

#[gpui::test]
async fn consecutive_sentence_kills_append(cx: &mut TestAppContext) {
    let mut cx = test_context(None, cx).await;
    cx.set_state("ˇOne. Two. Three.");

    cx.dispatch_action(KillSentence { count: None });
    cx.dispatch_action(KillSentence { count: None });
    cx.assert_editor_state("ˇ Three.");
    cx.dispatch_action(Yank::default());
    cx.assert_editor_state("One. Two.ˇ Three.");
}
