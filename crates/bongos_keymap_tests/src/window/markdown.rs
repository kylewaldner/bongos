//! The markdown commands in the command palette, and a new markdown buffer opening in the live
//! view.

use std::sync::Arc;

use gpui::{Keymap, TestAppContext, VisualTestContext};
use language::{Buffer, Language, LanguageConfig, LanguageMatcher};
use settings::{BaseKeymap, MetaModifier};

use crate::harness;

#[gpui::test]
async fn the_commands_show_in_the_palette_with_their_bindings(cx: &mut TestAppContext) {
    use gpui::Action as _;

    harness::init(cx);
    cx.update(|cx| command_palette_hooks::init(cx));
    let actions = cx.update(|_| {
        [
            bongos_markdown::markdown::ToggleLiveView::name_for_type(),
            bongos_markdown::markdown::InsertBlock::name_for_type(),
            bongos_markdown::markdown::MoveBlockUp::name_for_type(),
            bongos_markdown::markdown::MoveBlockDown::name_for_type(),
            bongos_markdown::markdown::ToggleCheckbox::name_for_type(),
            bongos_markdown::markdown::NextTableCell::name_for_type(),
            bongos_markdown::markdown::PreviousTableCell::name_for_type(),
        ]
    });
    assert_eq!(actions.len(), bongos_markdown::action_types().len());
    for macos in [false, true] {
        let keymap = Keymap::new(cx.update(|cx| {
            settings::profile_key_bindings(BaseKeymap::Emacs, false, macos, MetaModifier::Alt, cx)
        }));
        cx.update(|cx| {
            let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the command palette filter is set");
            for name in actions {
                let action = cx.build_action(name, None).expect("a registered action");
                assert!(
                    !filter.is_hidden(action.as_ref()),
                    "macos={macos}: {name} is hidden from the command palette"
                );
                assert!(
                    keymap.bindings_for_action(action.as_ref()).next().is_some(),
                    "macos={macos}: {name} has no binding to show"
                );
            }
        });
    }
}

fn markdown_language() -> Arc<Language> {
    Arc::new(Language::new(
        LanguageConfig {
            name: "Markdown".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["md".to_string()],
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    ))
}

#[gpui::test]
async fn a_new_markdown_buffer_opens_live(cx: &mut TestAppContext) {
    use bongos_markdown::{Mode, is_attached, mode_for_buffer};
    use gpui::AppContext as _;

    harness::init(cx);
    cx.update(|cx| {
        editor::init(cx);
        command_palette_hooks::init(cx);
        bongos_prompts::init(cx);
        bongos_markdown::init(cx);
    });
    let buffer = cx.new(|cx| {
        let mut buffer = Buffer::local("# Title\n\nSome **bold** text.\n", cx);
        buffer.set_language(Some(markdown_language()), cx);
        buffer
    });
    let (editor, cx): (_, &mut VisualTestContext) =
        cx.add_window_view(|window, cx| editor::Editor::for_buffer(buffer, None, window, cx));
    cx.run_until_parked();
    editor.read_with(cx, |editor, cx| {
        assert!(is_attached(editor));
        assert!(
            editor.text_style_refinement().is_some(),
            "the live typography is on"
        );
        assert!(!editor.show_gutter());
        assert_eq!(
            editor
                .buffer()
                .read(cx)
                .as_singleton()
                .and_then(|buffer| mode_for_buffer(&buffer, cx)),
            Some(Mode::Live)
        );
    });
}
