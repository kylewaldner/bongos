//! Tests of the hand-off to query replace: the starter receives the search and the session
//! closes; without one the echo area says so and the session stays.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use multi_buffer::ToOffset as _;

use bongos_isearch_model::{CaseMode, Direction};
use editor::EditorSettings;
use settings::{SearchStyle, Settings as _, SettingsStore};

use crate::actions::{
    Backward, BackwardRegexp, Forward, ForwardRegexp, QueryReplace, QueryReplaceRegexp,
};
use crate::seams::{
    Face, InteractiveFace, QueryReplaceSeed, SearchRequest, face, set_interactive_face,
    set_query_replace_starter,
};
use crate::session_tests::{
    cursor, input, keys, session_open, set_selections, start, text, type_slowly, workspace_text,
};

const TEXT: &str = "one Two\ntwo three\nTwo\n";

fn register(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<QueryReplaceSeed>>> {
    let seeds = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let seeds = seeds.clone();
        set_query_replace_starter(Rc::new(move |seed, _, _| seeds.borrow_mut().push(seed)), cx);
    });
    seeds
}

#[gpui::test]
async fn a_starter_receives_the_search_and_the_session_closes(cx: &mut TestAppContext) {
    let (workspace, editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    let seeds = register(cx);
    set_selections(&editor, vec![0..0], cx);
    start(Forward, &workspace, cx);
    type_slowly("Two", cx);
    cx.dispatch_action(QueryReplace);
    cx.run_until_parked();
    assert!(!session_open(&workspace, cx));
    let seeds = seeds.borrow();
    assert_eq!(seeds.len(), 1);
    let seed = &seeds[0];
    assert_eq!(seed.from, "Two");
    assert!(!seed.regexp);
    assert!(!seed.symbol);
    // An uppercase letter turns smart case into a case-sensitive search; the seed carries the
    // mode as chosen, which is smart case.
    assert_eq!(seed.case_sensitive, None);
    assert_eq!(seed.editor, editor.downgrade());
    // Point is at the match start, "Two" at offset 4.
    assert_eq!(cursor(&editor, cx), 4);
    let start = editor.read_with(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        seed.start.to_offset(&snapshot).0
    });
    assert_eq!(start, 4);
    assert_eq!(text(&editor, cx), TEXT);
}

#[gpui::test]
async fn the_regexp_action_asks_for_a_regexp(cx: &mut TestAppContext) {
    let (workspace, _editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    let seeds = register(cx);
    start(Forward, &workspace, cx);
    type_slowly("two", cx);
    cx.dispatch_action(QueryReplaceRegexp);
    cx.run_until_parked();
    assert!(!session_open(&workspace, cx));
    let seeds = seeds.borrow();
    assert_eq!(seeds.len(), 1);
    assert_eq!(seeds[0].from, "two");
    assert!(seeds[0].regexp);
}

#[gpui::test]
async fn without_a_starter_the_echo_area_says_so_and_the_session_stays(cx: &mut TestAppContext) {
    let (workspace, editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.default_global::<workspace::MinibufferRouting>()
            .set_routes(vec![
                crate::session::HOST.to_string(),
                bongos_minibuffer::MESSAGES.to_string(),
            ]);
    });
    start(Forward, &workspace, cx);
    type_slowly("two", cx);
    cx.dispatch_action(QueryReplace);
    cx.run_until_parked();
    assert!(session_open(&workspace, cx), "the session stays");
    assert_eq!(input(&workspace, cx), "two");
    let strip = cx
        .update(|window, cx| bongos_minibuffer::minibuffer_for_window(window.window_handle(), cx))
        .expect("a strip");
    let said: Vec<String> = strip.read_with(cx, |strip, _| {
        strip
            .messages()
            .into_iter()
            .map(|line| line.text.to_string())
            .collect()
    });
    assert!(
        said.iter()
            .any(|line| line == "Query replace is not available yet"),
        "{said:?}"
    );
    keys("ctrl-g", cx);
    keys("ctrl-g", cx);
    assert!(!session_open(&workspace, cx));
    let _: Entity<_> = editor;
}

/// Sets `search.style` as the user settings file would, `None` for a value the schema rejects.
fn set_style(style: Option<SearchStyle>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.editor.search.get_or_insert_default().style = style;
            });
        });
    });
}

fn set_user_text(text: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            let _ = store.set_user_settings(text, cx);
        });
    });
}

fn install_face(cx: &mut VisualTestContext) -> Rc<RefCell<Vec<SearchRequest>>> {
    let requests = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let requests = requests.clone();
        let face: InteractiveFace =
            Rc::new(move |_, request, _, _| requests.borrow_mut().push(request));
        set_interactive_face(face, cx);
    });
    requests
}

fn style(cx: &mut VisualTestContext) -> SearchStyle {
    cx.update(|_, cx| EditorSettings::get_global(cx).search.style)
}

#[gpui::test]
async fn the_style_setting_defaults_to_interactive_and_parses_both_values(cx: &mut TestAppContext) {
    let (_workspace, _editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    assert_eq!(style(cx), SearchStyle::Interactive);
    set_style(Some(SearchStyle::Interactive), cx);
    assert_eq!(style(cx), SearchStyle::Interactive);
    set_style(Some(SearchStyle::Emacs), cx);
    assert_eq!(style(cx), SearchStyle::Emacs);
    for (text, expected) in [
        (
            r#"{"search": {"style": "interactive"}}"#,
            SearchStyle::Interactive,
        ),
        (r#"{"search": {"style": "emacs"}}"#, SearchStyle::Emacs),
        (r#"{"search": {"button": false}}"#, SearchStyle::Interactive),
    ] {
        set_user_text(text, cx);
        assert_eq!(style(cx), expected, "{text}");
    }
}

#[gpui::test]
async fn an_unknown_style_falls_back_to_the_default(cx: &mut TestAppContext) {
    let (_workspace, _editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    set_user_text(r#"{"search": {"style": "interactive"}}"#, cx);
    assert_eq!(style(cx), SearchStyle::Interactive);
    set_user_text(r#"{"search": {"style": "sparkly", "button": false}}"#, cx);
    assert_eq!(style(cx), SearchStyle::Interactive);
    assert!(!cx.update(|_, cx| workspace::StatusBarSettings::get_global(cx).project_search_button));
}

#[gpui::test]
async fn an_installed_face_is_used_only_while_the_style_is_interactive(cx: &mut TestAppContext) {
    let (_workspace, _editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    set_style(Some(SearchStyle::Interactive), cx);
    assert_eq!(
        cx.update(|_, cx| face(cx)),
        Face::Emacs,
        "no face installed"
    );
    install_face(cx);
    assert_eq!(cx.update(|_, cx| face(cx)), Face::Interactive);
    set_style(Some(SearchStyle::Emacs), cx);
    assert_eq!(cx.update(|_, cx| face(cx)), Face::Emacs);
}

#[gpui::test]
async fn the_four_starters_hand_their_direction_and_regexp_to_the_interactive_face(
    cx: &mut TestAppContext,
) {
    let (workspace, _editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    let requests = install_face(cx);
    set_style(Some(SearchStyle::Interactive), cx);
    cx.dispatch_action(Forward);
    cx.dispatch_action(Backward);
    cx.dispatch_action(ForwardRegexp);
    cx.dispatch_action(BackwardRegexp);
    cx.run_until_parked();
    let expected = [
        (Direction::Forward, false),
        (Direction::Backward, false),
        (Direction::Forward, true),
        (Direction::Backward, true),
    ]
    .map(|(direction, regexp)| SearchRequest {
        direction,
        regexp,
        case: CaseMode::Smart,
        replace: None,
    });
    assert_eq!(*requests.borrow(), expected);
    assert!(!session_open(&workspace, cx), "no Emacs session opens");
}

#[gpui::test]
async fn with_no_face_installed_the_emacs_session_opens(cx: &mut TestAppContext) {
    let (workspace, _editor, mut cx) = workspace_text(TEXT, true, cx).await;
    let cx = &mut cx;
    set_style(Some(SearchStyle::Interactive), cx);
    start(Forward, &workspace, cx);
    assert!(session_open(&workspace, cx));
}
