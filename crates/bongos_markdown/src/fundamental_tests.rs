//! A markdown buffer made fundamental (plain text) leaves the live view.

use std::sync::Arc;

use editor::Editor;
use gpui::{
    AppContext as _, Focusable as _, TestAppContext, VisualContext as _, VisualTestContext,
    WindowHandle,
};
use language::{Buffer, Language, LanguageConfig};
use project::Project;
use workspace::{AppState, MultiWorkspace};

use crate::{Mode, is_attached, set_mode};

fn markdown_language() -> Arc<Language> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../grammars/src/markdown/config.toml"
    );
    let config = LanguageConfig::load(path).expect("the markdown config loads");
    Arc::new(Language::new(config, None))
}

#[gpui::test]
async fn test_fundamental_turns_the_live_view_off(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_prompts::init(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);

    let buffer = cx.new(|cx| {
        let mut buffer = Buffer::local("# Title\n\nSome **bold** text.\n", cx);
        buffer.set_language(Some(markdown_language()), cx);
        buffer
    });
    cx.update(|_, cx| set_mode(&buffer, Mode::Live, cx));
    let editor = cx.new_window_entity(|window, cx| {
        Editor::for_buffer(buffer.clone(), Some(project.clone()), window, cx)
    });
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let live = |cx: &mut VisualTestContext| {
        editor.read_with(cx, |editor, _| {
            is_attached(editor) && editor.text_style_refinement().is_some()
        })
    };
    assert!(live(&mut cx), "the markdown buffer opens in the live view");

    project.update(&mut cx, |project, cx| {
        project.set_fundamental(&buffer, true, cx)
    });
    cx.run_until_parked();
    assert!(buffer.read_with(&cx, |buffer, _| buffer.is_fundamental()));
    assert_eq!(
        buffer.read_with(&cx, |buffer, _| buffer
            .language()
            .map(|language| language.name())),
        Some("Plain Text".into())
    );
    assert!(
        editor.read_with(&cx, |editor, _| !is_attached(editor)
            && editor.text_style_refinement().is_none()),
        "the live view is off"
    );
}
