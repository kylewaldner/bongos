//! Tests of starting a replace whose strings and range are handed over.

use bongos_isearch_model::CaseMode;
use std::cell::RefCell;
use std::rc::Rc;

use bongos_isearch::seams::{InteractiveFace, SearchRequest, set_interactive_face};
use bongos_isearch_model::Direction;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{SearchStyle, SettingsStore};

use crate::actions::{QueryReplace, QueryReplaceRegexp, ReplaceString};
use crate::commands_tests::{Scene, scene};
use crate::starters::{ScopedReplace, start_in_scope};

/// Replaces every whole-word match of `from` in the whole buffer.
fn replace_whole_words(from: &str, regexp: bool, to: &str, scene: &mut Scene) {
    let editor = scene.editor.clone();
    let (from, to) = (from.to_string(), to.to_string());
    scene.cx.update(|window, cx| {
        let snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
        let scope = snapshot.anchor_before(multi_buffer::MultiBufferOffset(0))
            ..snapshot.anchor_after(snapshot.len());
        start_in_scope(
            &editor,
            ScopedReplace {
                from,
                regexp,
                case: CaseMode::Smart,
                whole_word: true,
                scope,
                to,
                interactive: false,
            },
            window,
            cx,
        );
    });
    scene.cx.run_until_parked();
}

#[gpui::test]
async fn a_whole_word_regexp_is_wrapped_in_word_bounds_and_skips_a_substring(
    cx: &mut TestAppContext,
) {
    let mut scene = scene("cat catalog cut a.b a.bc axb\n", cx).await;

    replace_whole_words("c.t", true, "dog", &mut scene);
    assert_eq!(scene.text(), "dog catalog dog a.b a.bc axb\n");

    // A literal string stays literal: its `.` matches only a dot, `a.bc` is not a whole word,
    // and the backslash of its replacement is kept.
    replace_whole_words("a.b", false, r"x\y", &mut scene);
    assert_eq!(scene.text(), "dog catalog dog x\\y a.bc axb\n");
}

#[gpui::test]
async fn a_whole_word_with_punctuation_edges_matches_as_project_search_does(
    cx: &mut TestAppContext,
) {
    // Project search's rule for a literal: an edge that is a word character must not continue a
    // word, and an edge that is not one bounds nothing, so `a@x` matches and `@xy` does not.
    // The replacement stays literal.
    let mut literal = scene("@x a@x (@x) @xy\n", cx).await;
    replace_whole_words("@x", false, "$1", &mut literal);
    assert_eq!(literal.text(), "$1 a$1 ($1) @xy\n");

    // Its rule for a regexp: a word bound only on an edge that is a word character.
    let mut regexp = scene("@x a@x (@x) @xy\n", cx).await;
    replace_whole_words("@x", true, "Z", &mut regexp);
    assert_eq!(regexp.text(), "Z aZ (Z) @xy\n");
}

fn interactive(scene: &mut Scene) -> Rc<RefCell<Vec<SearchRequest>>> {
    let requests = Rc::new(RefCell::new(Vec::new()));
    scene.cx.update(|_, cx| {
        let requests = requests.clone();
        let face: InteractiveFace =
            Rc::new(move |_, request, _, _| requests.borrow_mut().push(request));
        set_interactive_face(face, cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.editor.search.get_or_insert_default().style =
                    Some(SearchStyle::Interactive);
            });
        });
    });
    requests
}

#[gpui::test]
async fn query_replace_hands_its_from_seed_to_the_interactive_face(cx: &mut TestAppContext) {
    let mut scene = scene("alpha beta\n", cx).await;
    let requests = interactive(&mut scene);
    // Point sits at the start of `alpha`, so the seed is the word under it.
    scene.cx.dispatch_action(QueryReplace);
    scene.cx.run_until_parked();
    scene.cx.dispatch_action(QueryReplaceRegexp);
    scene.cx.run_until_parked();
    let requests = requests.borrow();
    assert_eq!(requests.len(), 2);
    for (request, regexp) in requests.iter().zip([false, true]) {
        assert_eq!(request.direction, Direction::Forward);
        assert_eq!(request.regexp, regexp);
        let replace = request.replace.as_ref().expect("a replace request");
        assert_eq!(replace.from.as_deref(), Some("alpha"));
        assert_eq!(replace.scope, None);
    }
    assert_eq!(scene.text(), "alpha beta\n");
}

#[gpui::test]
async fn replace_string_stays_with_the_emacs_face(cx: &mut TestAppContext) {
    let mut scene = scene("alpha beta\n", cx).await;
    let requests = interactive(&mut scene);
    scene.cx.dispatch_action(ReplaceString);
    scene.cx.run_until_parked();
    assert!(requests.borrow().is_empty());
}
